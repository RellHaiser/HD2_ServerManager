//! The native backend against a stand-in server in the test's own process, over real TCP.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use hd2sm_core::console::{ConsoleCmd, Password};
use hd2sm_core::host::LaunchRequest;
use hd2sm_core::management::{Request, Response, error_code};
use hd2sm_core::model::{ExeKind, GamePort};
use hd2sm_core::rules::NumericSetting;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use super::*;

#[derive(Default)]
pub(crate) struct World {
    pub(crate) token: String,
    capabilities: Vec<String>,
    pub(crate) hosting: bool,
    players: Vec<wire::Player>,
    /// Every request after `hello`, in order.
    pub(crate) calls: Vec<(String, Value)>,
    /// Events to push just before the next response, with their parameters.
    push: Vec<(String, Value)>,
    pub(crate) hellos: u32,
}

#[derive(Clone)]
pub(crate) struct StandIn {
    pub(crate) address: SocketAddr,
    world: Arc<Mutex<World>>,
}

impl StandIn {
    pub(crate) async fn start(token: &str) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let world = Arc::new(Mutex::new(World {
            token: token.to_owned(),
            capabilities: vec!["events".into(), "slots".into(), "addresses".into()],
            hosting: true,
            ..World::default()
        }));
        let shared = world.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, shared.clone()));
            }
        });
        Self { address, world }
    }

    pub(crate) fn with<T>(&self, f: impl FnOnce(&mut World) -> T) -> T {
        f(&mut self.world.lock().unwrap())
    }

    pub(crate) fn calls(&self) -> Vec<String> {
        self.with(|w| w.calls.iter().map(|(method, _)| method.clone()).collect())
    }

    pub(crate) fn config(&self) -> NativeConfig {
        NativeConfig {
            port: Some(self.address.port()),
            timeout: Duration::from_secs(2),
            ..NativeConfig::local()
        }
    }
}

async fn serve(stream: tokio::net::TcpStream, world: Arc<Mutex<World>>) {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let mut greeted = false;
    while let Ok(Some(line)) = lines.next_line().await {
        let request: Request = serde_json::from_str(&line).unwrap();
        let id = request.id.clone().unwrap();
        let (pushed, response, close) = {
            let mut world = world.lock().unwrap();
            let pushed = std::mem::take(&mut world.push);
            let (response, close) = answer(&mut world, &mut greeted, &request, id);
            (pushed, response, close)
        };
        let mut out = String::new();
        for (event, params) in pushed {
            let note = Request::notification(&format!("event.{event}"), params);
            out += &serde_json::to_string(&note).unwrap();
            out.push('\n');
        }
        out += &serde_json::to_string(&response).unwrap();
        out.push('\n');
        if write.write_all(out.as_bytes()).await.is_err() || close {
            return;
        }
    }
}

fn answer(world: &mut World, greeted: &mut bool, request: &Request, id: Value) -> (Response, bool) {
    if request.method == method::HELLO {
        world.hellos += 1;
        let hello: wire::HelloParams = serde_json::from_value(request.params.clone()).unwrap();
        if hello.token != world.token {
            let refused = Response::error(id, error_code::UNAUTHORIZED, "unauthorized");
            return (refused, true);
        }
        *greeted = true;
        let result = wire::HelloResult {
            protocol: PROTOCOL,
            server: "stand-in".into(),
            game: "sabresquadron".into(),
            capabilities: world.capabilities.clone(),
            game_port: None,
        };
        return (Response::ok(id, json!(result)), false);
    }
    if !*greeted {
        let refused = Response::error(id, error_code::HELLO_REQUIRED, "hello first");
        return (refused, false);
    }
    world
        .calls
        .push((request.method.clone(), request.params.clone()));
    let response = match request.method.as_str() {
        method::STATUS_GET => Response::ok(
            id,
            json!(wire::Status {
                hosting: world.hosting,
                hostname: "Stand-in".into(),
                version: "1.12".into(),
                map: "Alps3".into(),
                game_type: "objectives".into(),
                num_players: world.players.len() as u16,
                max_players: 32,
                players: world.players.clone(),
                ..wire::Status::default()
            }),
        ),
        method::PLAYERS_LIST => Response::ok(
            id,
            json!(wire::PlayerList {
                players: world.players.clone()
            }),
        ),
        method::PLAYERS_KICK => {
            let kick: wire::KickParams = serde_json::from_value(request.params.clone()).unwrap();
            let before = world.players.len();
            world.players.retain(|p| p.name != kick.name);
            if world.players.len() == before {
                Response::error(id, error_code::NO_SUCH_PLAYER, "no such player")
            } else {
                Response::ok(id, json!({}))
            }
        }
        method::EVENTS_SUBSCRIBE => Response::ok(id, request.params.clone()),
        method::SERVER_QUIT => return (Response::ok(id, json!({})), true),
        _ => Response::ok(id, json!({})),
    };
    (response, false)
}

pub(crate) fn target() -> Target {
    Target {
        port: GamePort::new(11001).unwrap(),
        lan: false,
    }
}

fn player(name: &str, slot: u8, in_game: bool) -> wire::Player {
    wire::Player {
        name: name.into(),
        slot: Some(slot),
        address: Some(Ipv4Addr::new(198, 51, 100, slot).into()),
        in_game,
        team: Some(1),
        ..wire::Player::default()
    }
}

async fn send(backend: &mut NativeBackend, command: ServerCommand) -> Result<(), SendError> {
    ServerBackend::<()>::send(backend, command).await
}

type Process = Arc<Mutex<()>>;

fn process() -> Process {
    Arc::new(Mutex::new(()))
}

pub(crate) const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// A backend attached to a server that holds `TOKEN`, set by hand.
fn attached(server: &StandIn) -> NativeBackend {
    let mut backend = NativeBackend::new(NativeConfig {
        token: Some(TOKEN.into()),
        ..server.config()
    });
    ServerBackend::attach(&mut backend, process(), &PathBuf::from("unused"), target());
    backend
}

#[tokio::test]
async fn a_launch_hands_over_a_token_and_the_server_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut request =
        LaunchRequest::with_start_script(dir.path().to_path_buf(), ExeKind::SabreSquadron, "Test");
    let mut backend = NativeBackend::new(NativeConfig::local());
    ServerBackend::<()>::prepare_launch(&mut backend, target(), &mut request)
        .await
        .unwrap();
    assert_eq!(
        request.args[3..],
        ["-rpc", "127.0.0.1:11001", "-rpctokenfile", TOKEN_FILE]
    );
    let token = std::fs::read_to_string(dir.path().join(TOKEN_FILE)).unwrap();
    let token = token.trim();
    assert!(wire::is_token(token), "{token}");

    // The server that was "launched": it holds the token from the file.
    let server = StandIn::start(token).await;
    server.with(|w| w.players = vec![player("Bob", 3, true), player("Al", 1, false)]);
    backend.config.port = Some(server.address.port());
    ServerBackend::attach(&mut backend, process(), dir.path(), target());
    assert_eq!(
        ServerBackend::<()>::capabilities(&backend),
        NativeBackend::BASE_CAPABILITIES
    );

    let result = ServerBackend::<()>::status(&mut backend, target())
        .await
        .unwrap()
        .expect("a native server gives a status");
    assert_eq!(result.status.hostname, "Stand-in");
    assert_eq!(result.status.map, "Alps3");
    assert!(result.status.is_hosting());
    assert_eq!(result.status.players.len(), 2);
    let capabilities = ServerBackend::<()>::capabilities(&backend);
    assert!(capabilities.native_events && capabilities.player_slots && capabilities.player_ips);
    assert!(!capabilities.chat_events && !capabilities.server_side_bans);

    let read = ServerBackend::<()>::players(&mut backend, Some(&result.status)).await;
    let slots = read.slots.unwrap();
    assert_eq!(
        slots
            .iter()
            .map(|p| (p.slot, p.name.as_str(), p.in_game))
            .collect::<Vec<_>>(),
        [(1, "Al", false), (3, "Bob", true)],
        "ordered by slot"
    );
    assert_eq!(slots[1].ip, Some(Ipv4Addr::new(198, 51, 100, 3)));
    assert_eq!(read.players.len(), 2);
    assert_eq!(read.players[0].team, Some(1));
    assert_eq!(
        server.calls(),
        ["events.subscribe", "status.get", "players.list"],
        "one connection, subscribed once"
    );
    assert_eq!(server.with(|w| w.hellos), 1);
}

#[tokio::test]
async fn a_server_taken_over_is_reached_with_the_token_in_its_folder() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(TOKEN_FILE), format!("{TOKEN}\n")).unwrap();
    let server = StandIn::start(TOKEN).await;
    let mut backend = NativeBackend::new(server.config());
    ServerBackend::attach(&mut backend, process(), dir.path(), target());
    assert!(
        ServerBackend::<()>::status(&mut backend, target())
            .await
            .is_ok()
    );

    // Another token in the folder than the server's: refused.
    std::fs::write(
        dir.path().join(TOKEN_FILE),
        "ffffffffffffffffffffffffffffffff\n",
    )
    .unwrap();
    let mut stranger = NativeBackend::new(server.config());
    ServerBackend::attach(&mut stranger, process(), dir.path(), target());
    let error = ServerBackend::<()>::status(&mut stranger, target())
        .await
        .unwrap_err();
    assert!(error.contains("unauthorized"), "{error}");

    // No token at all.
    let empty = tempfile::tempdir().unwrap();
    let mut lost = NativeBackend::new(server.config());
    ServerBackend::attach(&mut lost, process(), empty.path(), target());
    let error = ServerBackend::<()>::status(&mut lost, target())
        .await
        .unwrap_err();
    assert!(
        error.contains("cannot read the management token"),
        "{error}"
    );
}

#[tokio::test]
async fn commands_become_requests() {
    let server = StandIn::start(TOKEN).await;
    server.with(|w| w.players = vec![player("Bob", 3, true)]);
    let mut backend = attached(&server);
    ServerBackend::<()>::status(&mut backend, target())
        .await
        .unwrap();

    let say = ServerCommand::Say(format!("Welcome{BREAK}Rules: none"));
    send(&mut backend, say).await.unwrap();
    let kick = |name: &str| ServerCommand::Kick {
        slot: Some(3),
        name: name.to_owned(),
    };
    send(&mut backend, kick("Bob")).await.unwrap();
    assert_eq!(
        send(&mut backend, kick("Bob")).await,
        Err(SendError::Refused("no such player".into())),
        "the server's refusal, and the connection stays"
    );
    send(&mut backend, ServerCommand::NextMap).await.unwrap();
    send(&mut backend, ServerCommand::RestartRound)
        .await
        .unwrap();
    let max = ServerCommand::Setting(ConsoleCmd::Set(NumericSetting::MaxClients, 16));
    send(&mut backend, max).await.unwrap();
    let secret = ServerCommand::Setting(ConsoleCmd::Password(Password::new("hunter2").unwrap()));
    send(&mut backend, secret).await.unwrap();
    send(&mut backend, ServerCommand::Quit).await.unwrap();

    let calls = server.with(|w| w.calls.clone());
    let sent: Vec<(&str, String)> = calls
        .iter()
        .skip(2)
        .map(|(method, params)| (method.as_str(), params.to_string()))
        .collect();
    assert_eq!(
        sent,
        [
            ("chat.say", r#"{"text":"Welcome\nRules: none"}"#.to_owned()),
            ("players.kick", r#"{"name":"Bob","slot":3}"#.to_owned()),
            ("players.kick", r#"{"name":"Bob","slot":3}"#.to_owned()),
            ("map.next", "{}".to_owned()),
            ("round.restart", "{}".to_owned()),
            (
                "settings.set",
                r#"{"name":"maxclients","value":16}"#.to_owned()
            ),
            (
                "settings.set",
                r#"{"name":"password","value":"hunter2"}"#.to_owned()
            ),
            ("server.quit", "{}".to_owned()),
        ]
    );
    assert_eq!(server.with(|w| w.hellos), 1, "all on one connection");
}

#[tokio::test]
async fn pushed_events_ask_for_a_fresh_look() {
    let server = StandIn::start(TOKEN).await;
    let mut backend = attached(&server);
    ServerBackend::<()>::status(&mut backend, target())
        .await
        .unwrap();
    assert!(ServerBackend::<()>::take_events(&mut backend).is_empty());

    server.with(|w| {
        w.push = vec![
            ("player_joined".into(), json!({})),
            (
                "chat".into(),
                json!({"name": "Bob", "text": "gg", "team_only": false}),
            ),
            ("player_in_game".into(), json!({})),
            (
                "chat".into(),
                json!({"name": "Bob", "text": "gg", "team_only": true}),
            ),
            ("chat".into(), json!({"text": "no name"})),
            (
                "round_ended".into(),
                json!({"teams": [{"name": "Axis", "score": 3}, {"name": "Allies", "score": 1}]}),
            ),
            ("shutdown".into(), json!({})),
        ];
    });
    ServerBackend::<()>::status(&mut backend, target())
        .await
        .unwrap();
    let chat = |team_only| BackendEvent::Chat {
        name: "Bob".into(),
        text: "gg".into(),
        team_only,
    };
    assert_eq!(
        ServerBackend::<()>::take_events(&mut backend),
        [
            BackendEvent::PlayersChanged,
            chat(false),
            chat(true),
            BackendEvent::RoundEnded {
                teams: vec![
                    hd2sm_core::management::Team {
                        name: "Axis".into(),
                        score: 3
                    },
                    hd2sm_core::management::Team {
                        name: "Allies".into(),
                        score: 1
                    },
                ]
            },
        ],
        "one fresh look however many players moved; every chat line, unreadable ones dropped"
    );
    server.with(|w| w.push = vec![("map_changed".into(), json!({}))]);
    ServerBackend::<()>::players(&mut backend, None).await;
    assert_eq!(
        ServerBackend::<()>::take_events(&mut backend),
        [BackendEvent::StatusChanged]
    );
}

#[tokio::test]
async fn a_lost_connection_is_made_again() {
    let server = StandIn::start(TOKEN).await;
    let mut backend = attached(&server);
    ServerBackend::<()>::status(&mut backend, target())
        .await
        .unwrap();

    // Not hosting is not a status.
    server.with(|w| w.hosting = false);
    let error = ServerBackend::<()>::status(&mut backend, target())
        .await
        .unwrap_err();
    assert!(error.contains("not hosting"), "{error}");
    server.with(|w| w.hosting = true);

    // The server ends the connection after answering `server.quit`; the next request connects anew.
    ServerBackend::<()>::send(&mut backend, ServerCommand::Quit)
        .await
        .unwrap();
    ServerBackend::<()>::status(&mut backend, target())
        .await
        .unwrap();
    assert_eq!(server.with(|w| w.hellos), 2);

    // Without the last status's names when the list cannot be had.
    ServerBackend::<()>::detach(&mut backend);
    let mut nowhere = NativeBackend::new(NativeConfig {
        token: Some(TOKEN.into()),
        port: Some(1),
        timeout: Duration::from_millis(300),
        ..NativeConfig::local()
    });
    ServerBackend::attach(&mut nowhere, process(), &PathBuf::from("unused"), target());
    assert!(
        ServerBackend::<()>::status(&mut nowhere, target())
            .await
            .is_err()
    );
    let read = ServerBackend::<()>::players(&mut nowhere, None).await;
    assert!(read.players.is_empty());
    assert!(read.slots.is_err());
}
