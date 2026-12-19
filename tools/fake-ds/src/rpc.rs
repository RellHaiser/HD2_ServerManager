//! fake-ds as a server that can be managed: the management protocol (`docs/10-management-protocol.md`)
//! on the address given with `-rpc`, with the token from `-rpctokenfile`. Requests act on the same fake
//! server the console window does, mostly by running the console line that does the same, so the log
//! shows what happened either way. Every request is logged as `RPC: <method>`.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hd2sm_core::console::Keyword;
use hd2sm_core::management::{
    self as wire, MAX_LINE, PROTOCOL, Request, Response, capability, error_code, event, method,
};
use serde_json::{Value, json};

use crate::fake::{self, After, lock};

/// Set by `fake_hang`: no request is answered any more.
pub static HUNG: AtomicBool = AtomicBool::new(false);

struct Subscriber {
    writer: Arc<Mutex<TcpStream>>,
    events: HashSet<String>,
}

static SUBSCRIBERS: Mutex<Vec<Subscriber>> = Mutex::new(Vec::new());

/// Listens on `address` and serves every connection on a thread of its own.
pub fn start(address: SocketAddr, token: String) -> std::io::Result<()> {
    let listener = TcpListener::bind(address)?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let token = token.clone();
            std::thread::spawn(move || serve(stream, &token));
        }
    });
    Ok(())
}

/// Sends an event to every connection that subscribed to it.
pub fn broadcast(name: &str, params: Value) {
    let note = Request::notification(&format!("{}{name}", event::PREFIX), params);
    let Ok(mut line) = serde_json::to_string(&note) else {
        return;
    };
    line.push('\n');
    lock(&SUBSCRIBERS).retain(|subscriber| {
        !subscriber.events.contains(name)
            || lock(&subscriber.writer).write_all(line.as_bytes()).is_ok()
    });
}

fn write(writer: &Mutex<TcpStream>, response: &Response) -> bool {
    let Ok(mut line) = serde_json::to_string(response) else {
        return false;
    };
    line.push('\n');
    lock(writer).write_all(line.as_bytes()).is_ok()
}

type Failure = (i64, String);

fn bad_params(error: serde_json::Error) -> Failure {
    (error_code::BAD_PARAMS, error.to_string())
}

fn params<T: serde::de::DeserializeOwned>(request: &Request) -> Result<T, Failure> {
    let value = match &request.params {
        Value::Null => json!({}),
        other => other.clone(),
    };
    serde_json::from_value(value).map_err(bad_params)
}

/// Runs a console line; what must happen once the answer is out.
fn run(line: &str) -> After {
    fake::handle(line)
}

fn serve(stream: TcpStream, token: &str) {
    let _ = stream.set_nodelay(true);
    let Ok(read) = stream.try_clone() else {
        return;
    };
    let writer = Arc::new(Mutex::new(stream));
    let mut reader = BufReader::new(read);
    let mut greeted = false;
    let mut subscribed: HashSet<String> = HashSet::new();
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(length) if length > MAX_LINE => break,
            Ok(_) => {}
        }
        while HUNG.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(3600));
        }
        let request: Request = match serde_json::from_str(line.trim_end()) {
            Ok(request) => request,
            Err(error) => {
                let refused = Response::error(Value::Null, error_code::PARSE, error.to_string());
                if !write(&writer, &refused) {
                    break;
                }
                continue;
            }
        };
        let Some(id) = request.id.clone() else {
            continue;
        };
        fake::log(&format!("RPC: {}", request.method));
        if request.method == method::HELLO {
            let answer = hello(&request, token);
            greeted = answer.is_ok();
            let response = match answer {
                Ok(result) => Response::ok(id, result),
                Err((code, message)) => Response::error(id, code, message),
            };
            if !write(&writer, &response) || !greeted {
                break;
            }
            continue;
        }
        if !greeted {
            let refused = Response::error(id, error_code::HELLO_REQUIRED, "say hello first");
            if !write(&writer, &refused) {
                break;
            }
            continue;
        }
        let mut after = After::Continue;
        let answer = dispatch(&request, &writer, &mut subscribed, &mut after);
        let response = match answer {
            Ok(result) => Response::ok(id, result),
            Err((code, message)) => Response::error(id, code, message),
        };
        let written = write(&writer, &response);
        match after {
            After::Continue => {}
            After::Quit => std::process::exit(0),
            After::Crash => std::process::exit(3),
            After::Hang => fake::hang(),
        }
        if !written {
            break;
        }
    }
    lock(&SUBSCRIBERS).retain(|subscriber| !Arc::ptr_eq(&subscriber.writer, &writer));
}

fn hello(request: &Request, token: &str) -> Result<Value, Failure> {
    let hello: wire::HelloParams = params(request)?;
    if hello.token != token {
        return Err((error_code::UNAUTHORIZED, "unauthorized".to_owned()));
    }
    if hello.protocol < PROTOCOL {
        return Err((
            error_code::UNSUPPORTED_PROTOCOL,
            format!("this server speaks protocol {PROTOCOL}"),
        ));
    }
    Ok(json!(wire::HelloResult {
        protocol: PROTOCOL,
        server: "fake-ds".to_owned(),
        game: "sabresquadron".to_owned(),
        capabilities: [
            capability::EVENTS,
            capability::CHAT,
            capability::SLOTS,
            capability::ADDRESSES,
        ]
        .map(str::to_owned)
        .to_vec(),
        game_port: fake::game_port(),
    }))
}

fn dispatch(
    request: &Request,
    writer: &Arc<Mutex<TcpStream>>,
    subscribed: &mut HashSet<String>,
    after: &mut After,
) -> Result<Value, Failure> {
    let done = json!({});
    match request.method.as_str() {
        method::PING => Ok(done),
        method::STATUS_GET => Ok(json!(fake::status())),
        method::PLAYERS_LIST => Ok(json!(wire::PlayerList {
            players: fake::players(),
        })),
        method::PLAYERS_KICK => {
            let kick: wire::KickParams = params(request)?;
            let players = fake::players();
            let found = players
                .iter()
                .find(|p| kick.slot.is_some() && p.slot == kick.slot && p.name == kick.name)
                .or_else(|| players.iter().find(|p| p.name == kick.name));
            match found.and_then(|p| p.slot) {
                Some(slot) => {
                    *after = run(&format!("kickplayer {slot}"));
                    Ok(done)
                }
                None => Err((
                    error_code::NO_SUCH_PLAYER,
                    format!("no player named {}", kick.name),
                )),
            }
        }
        method::CHAT_SAY => {
            let say: wire::SayParams = params(request)?;
            for line in say.text.split('\n').filter(|line| !line.trim().is_empty()) {
                run(&format!("asay {line}"));
            }
            Ok(done)
        }
        method::MAP_NEXT => {
            let next: wire::NextMapParams = params(request)?;
            match next.map {
                Some(map) => run(&format!("nextmap {map}")),
                None => run("nextmap"),
            };
            Ok(done)
        }
        method::ROUND_RESTART => {
            run("restart");
            Ok(done)
        }
        method::SERVER_QUIT => {
            *after = After::Quit;
            Ok(done)
        }
        method::SETTINGS_SET => {
            let setting: wire::SettingParams = params(request)?;
            if Keyword::lookup(&setting.name).is_none() {
                return Err((
                    error_code::UNKNOWN_SETTING,
                    format!("no setting named {}", setting.name),
                ));
            }
            match &setting.value {
                Value::Number(number) => run(&format!("{} {number}", setting.name)),
                Value::String(text) => run(&format!("{} \"{text}\"", setting.name)),
                _ => {
                    return Err((error_code::INVALID_VALUE, "a number or a string".to_owned()));
                }
            };
            Ok(done)
        }
        method::MAPS_ADD => {
            let map: wire::MapParams = params(request)?;
            run(&format!("mapname {}", map.map));
            Ok(done)
        }
        method::MAPS_REMOVE => {
            let map: wire::MapParams = params(request)?;
            run(&format!("removemap {}", map.map));
            Ok(done)
        }
        method::CONSOLE_EXEC => {
            let console: wire::ConsoleParams = params(request)?;
            *after = run(&console.line);
            Ok(json!(wire::ConsoleResult::default()))
        }
        method::EVENTS_SUBSCRIBE | method::EVENTS_UNSUBSCRIBE => {
            let wanted: wire::Events = params(request)?;
            const KNOWN: [&str; 6] = [
                event::PLAYER_JOINED,
                event::PLAYER_IN_GAME,
                event::PLAYER_LEFT,
                event::MAP_CHANGED,
                event::CHAT,
                event::ROUND_ENDED,
            ];
            for name in wanted.events {
                if request.method == method::EVENTS_UNSUBSCRIBE {
                    subscribed.remove(&name);
                } else if KNOWN.contains(&name.as_str()) {
                    subscribed.insert(name);
                }
            }
            let mut subscribers = lock(&SUBSCRIBERS);
            subscribers.retain(|subscriber| !Arc::ptr_eq(&subscriber.writer, writer));
            subscribers.push(Subscriber {
                writer: writer.clone(),
                events: subscribed.clone(),
            });
            let mut events: Vec<String> = subscribed.iter().cloned().collect();
            events.sort();
            Ok(json!(wire::Events { events }))
        }
        other => Err((
            error_code::UNKNOWN_METHOD,
            format!("no method named {other}"),
        )),
    }
}
