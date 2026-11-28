//! A test rig for the admin API: an in-memory store, a stand-in backend with a settable clock and two
//! running servers (`alpha`, `bravo`), and helpers to send requests the way a browser would.

#![allow(dead_code)]

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode, header};
use hd2sm_core::bans::{
    Ban, BanDraft, BanLength, BanScope, BanSource, Combine, IpRange, NameMatcher, NameMode,
};
use hd2sm_core::console::{MapName, SessionName};
use hd2sm_core::host::SlotPlayer;
use hd2sm_core::model::{Actor, DesiredState, GamePort, Profile, ServerId, Style, UserId};
use hd2sm_core::rbac::Assignment;
use hd2sm_core::schedule::{RestartSchedule, ScheduleRule};
use hd2sm_core::secrets::PlainSealer;
use hd2sm_store::{NewEvent, NewServer, NewSession, SessionStage, Store};
use hd2sm_supervisor::{Command, ServerSnapshot, ServerState, SupervisorError};
use hd2sm_web::admin::session::{COOKIE, CSRF_HEADER};
use hd2sm_web::admin::{self, Admin, AdminConfig};
use hd2sm_web::auth::{TotpKey, hash_password, new_token, token_hash};
use hd2sm_web::{Backend, BoxFuture};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use tower::ServiceExt;

pub const PASSWORD: &str = "correct horse battery";
pub const CLIENT: [u8; 4] = [192, 0, 2, 10];
pub const PLAYER_IP: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 7);

pub struct Fake {
    store: Store,
    now: Mutex<Timestamp>,
    snapshots: Mutex<HashMap<ServerId, ServerSnapshot>>,
    pub sent: Mutex<Vec<(ServerId, String)>>,
    pub servers_changed: AtomicUsize,
    pub bans_changed: AtomicUsize,
}

impl Fake {
    /// Changes a server's snapshot.
    pub fn with_snapshot(&self, id: ServerId, change: impl FnOnce(&mut ServerSnapshot)) {
        if let Some(snapshot) = self.snapshots.lock().unwrap().get_mut(&id) {
            change(snapshot);
        }
    }

    /// Commands sent and changes signalled: anything a refused request must not have caused.
    pub fn effects(&self) -> usize {
        self.sent.lock().unwrap().len()
            + self.servers_changed.load(Ordering::SeqCst)
            + self.bans_changed.load(Ordering::SeqCst)
    }
}

impl Backend for Fake {
    fn store(&self) -> &Store {
        &self.store
    }

    fn now(&self) -> Timestamp {
        *self.now.lock().unwrap()
    }

    fn snapshots(&self) -> BoxFuture<'_, Vec<ServerSnapshot>> {
        let all = self.snapshots.lock().unwrap().values().cloned().collect();
        Box::pin(async move { all })
    }

    fn snapshot(&self, id: ServerId) -> BoxFuture<'_, Option<ServerSnapshot>> {
        let one = self.snapshots.lock().unwrap().get(&id).cloned();
        Box::pin(async move { one })
    }

    fn send(&self, id: ServerId, command: Command) -> BoxFuture<'_, Result<(), SupervisorError>> {
        self.sent.lock().unwrap().push((id, format!("{command:?}")));
        Box::pin(async { Ok(()) })
    }

    fn servers_changed(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        self.servers_changed.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }

    fn bans_changed(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        self.bans_changed.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

/// A session as a browser holds it: the cookie's token and the CSRF token.
#[derive(Debug, Clone)]
pub struct Session {
    pub token: String,
    pub csrf: String,
}

#[derive(Debug)]
pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub json: Value,
}

impl Reply {
    /// The session this reply set (cookie plus `csrf_token`).
    pub fn session(&self) -> Option<Session> {
        let cookie = self.headers.get(header::SET_COOKIE)?.to_str().ok()?;
        let token = cookie
            .strip_prefix(&format!("{COOKIE}="))?
            .split(';')
            .next()?
            .to_owned();
        if token.is_empty() {
            return None;
        }
        Some(Session {
            token,
            csrf: self.json["csrf_token"].as_str()?.to_owned(),
        })
    }

    pub fn code(&self) -> &str {
        self.json["code"].as_str().unwrap_or("")
    }
}

pub struct Rig {
    pub fake: Arc<Fake>,
    pub admin: Arc<Admin>,
    pub router: Router,
    pub alpha: ServerId,
    pub bravo: ServerId,
}

impl Rig {
    pub async fn new(config: AdminConfig) -> Self {
        let store = Store::open_in_memory(Arc::new(PlainSealer)).await.unwrap();
        let mut ids = Vec::new();
        for (slug, name, port) in [("alpha", "Alpha", 11001), ("bravo", "Bravo", 11011)] {
            let server = NewServer::new(
                slug,
                name,
                GamePort::new(port).unwrap(),
                std::path::PathBuf::from("C:/game"),
            );
            ids.push(store.create_server(server).await.unwrap().id);
        }
        let (alpha, bravo) = (ids[0], ids[1]);
        let mut snapshots = HashMap::new();
        for (id, name) in [(alpha, "Alpha"), (bravo, "Bravo")] {
            let mut snapshot = ServerSnapshot::new(id, name.into(), DesiredState::Running);
            snapshot.state = ServerState::Running;
            snapshot.cpu_percent = Some(12.5);
            snapshot.slots = Some(vec![SlotPlayer {
                slot: 3,
                name: "Player1".into(),
                ip: Some(PLAYER_IP),
                in_game: true,
            }]);
            snapshots.insert(id, snapshot);
        }
        let fake = Arc::new(Fake {
            store,
            now: Mutex::new("2026-11-11T12:00:00Z".parse().unwrap()),
            snapshots: Mutex::new(snapshots),
            sent: Mutex::new(Vec::new()),
            servers_changed: AtomicUsize::new(0),
            bans_changed: AtomicUsize::new(0),
        });
        Self::with_doctor(fake, config, None, alpha, bravo)
    }

    fn with_doctor(
        fake: Arc<Fake>,
        config: AdminConfig,
        doctor: Option<Arc<dyn hd2sm_web::Doctor>>,
        alpha: ServerId,
        bravo: ServerId,
    ) -> Self {
        let admin = Admin::with_doctor(fake.clone(), config, doctor);
        let router = admin::router(admin.clone());
        Self {
            fake,
            admin,
            router,
            alpha,
            bravo,
        }
    }

    /// A relaxed rig whose doctor answers with these checks.
    pub async fn with_checks(checks: Vec<hd2sm_core::doctor::Check>) -> Self {
        struct Fixed(Vec<hd2sm_core::doctor::Check>);
        impl hd2sm_web::Doctor for Fixed {
            fn run(&self) -> BoxFuture<'_, Vec<hd2sm_core::doctor::Check>> {
                let checks = self.0.clone();
                Box::pin(async move { checks })
            }
        }
        let rig = Self::relaxed().await;
        let config = AdminConfig {
            require_totp_for_admins: false,
            min_password_length: hd2sm_web::auth::PASSWORD_MIN,
            ..AdminConfig::default()
        };
        Self::with_doctor(
            rig.fake,
            config,
            Some(Arc::new(Fixed(checks))),
            rig.alpha,
            rig.bravo,
        )
    }

    /// Records one metric sample at the rig's time: the host's values and every server's snapshot.
    pub async fn sample(&self, host: &[(&str, f64)]) {
        let snapshots: Vec<ServerSnapshot> = self
            .fake
            .snapshots
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        let host = host.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect();
        self.admin
            .live()
            .record(self.store(), self.now(), Some(host), &snapshots)
            .await
            .unwrap();
    }

    /// TOTP not required, so plain sessions work everywhere.
    pub async fn relaxed() -> Self {
        Self::new(AdminConfig {
            require_totp_for_admins: false,
            min_password_length: hd2sm_web::auth::PASSWORD_MIN,
            ..AdminConfig::default()
        })
        .await
    }

    pub fn store(&self) -> &Store {
        &self.fake.store
    }

    pub fn now(&self) -> Timestamp {
        self.fake.now()
    }

    pub fn advance(&self, by: SignedDuration) {
        let mut now = self.fake.now.lock().unwrap();
        *now = now.checked_add(by).unwrap();
    }

    pub async fn user(&self, name: &str, roles: Vec<Assignment>) -> UserId {
        self.store()
            .create_user(name.into(), roles, self.now())
            .await
            .unwrap()
            .id
    }

    pub async fn set_password(&self, user: UserId) {
        let hash = hash_password(PASSWORD).unwrap();
        self.store()
            .set_password_hash(user, hash, false, self.now())
            .await
            .unwrap();
    }

    /// Turns on TOTP for the user and returns their key.
    pub async fn set_totp(&self, user: UserId, name: &str) -> TotpKey {
        let secret = TotpKey::generate();
        self.store()
            .set_totp_secret(user, Some(secret.clone()), self.now())
            .await
            .unwrap();
        TotpKey::new(secret, name, "hd2sm").unwrap()
    }

    /// A session waiting for its TOTP code, made directly in the store.
    pub async fn waiting_session(&self, user: UserId) -> Session {
        self.session_at(user, SessionStage::AwaitingTotp, false)
            .await
    }

    /// A full session made directly in the store (no sign-in), optionally re-authenticated.
    pub async fn session(&self, user: UserId, sudo: bool) -> Session {
        self.session_at(user, SessionStage::Full, sudo).await
    }

    async fn session_at(&self, user: UserId, stage: SessionStage, sudo: bool) -> Session {
        let token = new_token();
        let csrf = new_token();
        let now = self.now();
        self.store()
            .create_session(NewSession {
                id_hash: token_hash(&token),
                user,
                stage,
                csrf_token: csrf.clone(),
                created_at: now,
                expires_at: now.checked_add(SignedDuration::from_hours(12)).unwrap(),
                ip: None,
                user_agent: None,
            })
            .await
            .unwrap();
        if sudo {
            self.store()
                .set_session_sudo(
                    token_hash(&token),
                    now.checked_add(SignedDuration::from_mins(10)).unwrap(),
                )
                .await
                .unwrap();
        }
        Session { token, csrf }
    }

    pub async fn ban(&self, scope: BanScope) -> Ban {
        let draft = BanDraft {
            scope,
            name: Some(NameMatcher::new(NameMode::Exact, "Cheater").unwrap()),
            ip: Some("203.0.113.0/24".parse::<IpRange>().unwrap()),
            combine: Combine::Any,
            reason: "Testing".into(),
            length: BanLength::Permanent,
            source: BanSource::Manual,
        };
        self.store()
            .create_ban(draft, Actor::System, self.now())
            .await
            .unwrap()
    }

    /// A 7-day ban of "Timed" in that scope.
    pub async fn timed_ban(&self, scope: BanScope) -> Ban {
        let draft = BanDraft {
            scope,
            name: Some(NameMatcher::new(NameMode::Exact, "Timed").unwrap()),
            ip: None,
            combine: Combine::Any,
            reason: "Testing".into(),
            length: BanLength::For(SignedDuration::from_hours(24 * 7)),
            source: BanSource::Manual,
        };
        self.store()
            .create_ban(draft, Actor::System, self.now())
            .await
            .unwrap()
    }

    /// A valid profile for the server; the first one becomes active.
    pub async fn add_profile(&self, server: ServerId, name: &str) -> i64 {
        let profile = Profile::new(
            name,
            SessionName::new("Test server").unwrap(),
            Style::Objectives,
            vec![MapName::new("Alps3").unwrap()],
        );
        let record = self.store().create_profile(server, profile).await.unwrap();
        if self
            .store()
            .server(server)
            .await
            .unwrap()
            .active_profile
            .is_none()
        {
            self.store()
                .set_active_profile(server, record.id)
                .await
                .unwrap();
        }
        record.id.0
    }

    /// One restart schedule (every 6 hours) on the server.
    pub async fn add_schedule(&self, server: ServerId) {
        let mut record = self.store().server(server).await.unwrap();
        record.settings.schedules.push(RestartSchedule {
            rule: ScheduleRule::Every { hours: 6 },
            wait_for_empty_minutes: None,
            announce: true,
        });
        self.store()
            .update_server(server, record.settings)
            .await
            .unwrap();
    }

    pub async fn player_event(&self, server: ServerId) {
        self.store()
            .append_events(vec![NewEvent {
                server: Some(server),
                at: self.now(),
                kind: "player_joined".into(),
                data: json!({ "slot": 3, "name": "Player1", "ip": PLAYER_IP }),
            }])
            .await
            .unwrap();
    }

    /// Sends a request as the admin site's own page would: `Host: admin.test`, the session cookie, the
    /// CSRF token on anything but GET, from 192.0.2.10. `headers` are added (or override).
    pub async fn call_with(
        &self,
        method: &str,
        path: &str,
        session: Option<&Session>,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> Reply {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .body(match &body {
                Some(body) => Body::from(body.to_string()),
                None => Body::empty(),
            })
            .unwrap();
        let map = request.headers_mut();
        map.insert(header::HOST, "admin.test".parse().unwrap());
        if body.is_some() {
            map.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        }
        if let Some(session) = session {
            map.insert(
                header::COOKIE,
                format!("{COOKIE}={}", session.token).parse().unwrap(),
            );
            if method != "GET" {
                map.insert(CSRF_HEADER, session.csrf.parse().unwrap());
            }
        }
        for (name, value) in headers {
            let name = axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap();
            map.insert(name, value.parse().unwrap());
        }
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((CLIENT, 50_000))));
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        Reply {
            status,
            headers,
            json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    /// A request whose answer is text (a page): status and body.
    pub async fn raw(&self, method: &str, path: &str, session: Option<&Session>) -> (u16, String) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let map = request.headers_mut();
        map.insert(header::HOST, "admin.test".parse().unwrap());
        if let Some(session) = session {
            map.insert(
                header::COOKIE,
                format!("{COOKIE}={}", session.token).parse().unwrap(),
            );
        }
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((CLIENT, 50_000))));
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    pub async fn call(
        &self,
        method: &str,
        path: &str,
        session: Option<&Session>,
        body: Option<Value>,
    ) -> Reply {
        self.call_with(method, path, session, body, &[]).await
    }

    /// A request with a raw body (an upload).
    pub async fn call_raw(&self, path: &str, session: &Session, body: Vec<u8>) -> Reply {
        let mut request = Request::builder()
            .method("POST")
            .uri(path)
            .body(Body::from(body))
            .unwrap();
        let map = request.headers_mut();
        map.insert(header::HOST, "admin.test".parse().unwrap());
        map.insert(header::CONTENT_TYPE, "application/zip".parse().unwrap());
        map.insert(
            header::COOKIE,
            format!("{COOKIE}={}", session.token).parse().unwrap(),
        );
        map.insert(CSRF_HEADER, session.csrf.parse().unwrap());
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((CLIENT, 50_000))));
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        Reply {
            status,
            headers,
            json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    pub async fn login(&self, username: &str, password: &str) -> Reply {
        self.call(
            "POST",
            "/admin/api/login",
            None,
            Some(json!({ "username": username, "password": password })),
        )
        .await
    }

    pub async fn audit_actions(&self) -> Vec<String> {
        self.store()
            .audit(hd2sm_store::AuditQuery {
                limit: 1000,
                ..Default::default()
            })
            .await
            .unwrap()
            .into_iter()
            .rev()
            .map(|a| a.action)
            .collect()
    }
}
