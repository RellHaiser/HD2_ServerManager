//! Self-service actions (`docs/02-plan.md` §11.1, Phase 5d): visitors may restart a hung or crashed
//! server, and load the next map on an empty one, where the server's admins switched that on.
//!
//! | Route | |
//! |---|---|
//! | `POST /s/{slug}/actions/restart` · `POST /s/{slug}/actions/next-map` | form field `token` from the page; always answered with a 303 back to the page and a fixed result code |
//!
//! Every gate is checked again when the request comes in, never taken from the page: the server's state
//! and desired state, a status query taken for the request (next map), the player table, the cooldowns,
//! and the visitor's actions in the last hour. The form token is an HMAC over the server, the action and
//! the time it was issued, good for [`TOKEN_FOR`]; it keeps the actions to people who loaded the page,
//! and the `Sec-Fetch-Site` or `Origin` check keeps other sites from posting the form. Actions are kept
//! in the store with the visitor's address only as a keyed hash whose key changes every day (UTC), so
//! yesterday's rows cannot be linked to an address any more. What was done is also in the audit log, as
//! the `public` actor.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hd2sm_core::model::{Actor, DesiredState, ServerId};
use hd2sm_core::public::{
    Condition, NextMapFacts, PublicAction, Refusal, RestartFacts, SelfService, next_map_gate,
    restart_gate,
};
use hd2sm_store::{NewAudit, Outcome, ServerRecord, StoreError};
use hd2sm_supervisor::{Command, ServerSnapshot, ServerState};
use hmac::{Hmac, KeyInit, Mac};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use super::{Public, Visitor, missing_page, too_many, unavailable};

type HmacSha256 = Hmac<Sha256>;

/// How long a form token is good for.
pub const TOKEN_FOR: Duration = Duration::from_secs(10 * 60);

/// Tries (done or not) one address may make per minute: refusals are stored too, so this keeps a
/// flood out of the table.
const TRIES_PER_MINUTE: u32 = 10;

const FORM_KEY: &str = "public.form_key";
const IP_SALT: &str = "public.ip_salt";

/// The form key and today's address salt, once read.
#[derive(Default)]
pub(super) struct Keys {
    form: Option<[u8; 32]>,
    salt: Option<(Date, [u8; 32])>,
}

#[derive(Serialize, Deserialize)]
struct DailySalt {
    day: String,
    salt: String,
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

fn key32(text: &str) -> Option<[u8; 32]> {
    from_hex(text)?.try_into().ok()
}

fn random32() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    bytes
}

fn mac(key: &[u8], text: &str) -> Option<HmacSha256> {
    let mut mac = HmacSha256::new_from_slice(key).ok()?;
    mac.update(text.as_bytes());
    Some(mac)
}

fn token_text(server: ServerId, action: PublicAction, issued: i64) -> String {
    format!("{}|{}|{issued}", server.0, action.keyword())
}

/// The path segment of an action's form.
pub fn action_path(action: PublicAction) -> &'static str {
    match action {
        PublicAction::Restart => "restart",
        PublicAction::NextMap => "next-map",
    }
}

fn seconds_between(from: Timestamp, to: Timestamp) -> u64 {
    u64::try_from(to.duration_since(from).as_secs()).unwrap_or(0)
}

/// Seconds of maintenance left, as the snapshot says (`None`: not under maintenance).
fn maintenance_left(snapshot: Option<&ServerSnapshot>, now: Timestamp) -> Option<u64> {
    snapshot
        .and_then(|s| s.maintenance_until)
        .filter(|until| *until > now)
        .map(|until| seconds_between(now, until).max(1))
}

pub(super) fn condition(state: ServerState) -> Condition {
    match state {
        ServerState::Running => Condition::Running,
        ServerState::Unresponsive => Condition::Unresponsive,
        ServerState::Crashed => Condition::Crashed,
        ServerState::Failed => Condition::Failed,
        ServerState::Starting { .. } => Condition::Starting,
        ServerState::Stopping => Condition::Stopping,
        ServerState::Stopped => Condition::Stopped,
    }
}

/// What the restart gate needs, from the stored server and its snapshot. A server meant to run is one
/// both the store and the supervisor say so of; one that is not supervised is never meant to run.
pub(super) fn restart_facts(
    server: &ServerRecord,
    snapshot: Option<&ServerSnapshot>,
    last: Option<Timestamp>,
    now: Timestamp,
) -> RestartFacts {
    RestartFacts {
        maintenance: maintenance_left(snapshot, now),
        desired_running: server.settings.desired == DesiredState::Running
            && snapshot.is_some_and(|s| s.desired == DesiredState::Running),
        condition: snapshot.map_or(Condition::Stopped, |s| condition(s.state)),
        unresponsive_for: snapshot
            .and_then(|s| s.status_at.or(s.process_started_at))
            .map_or(0, |at| seconds_between(at, now)),
        since_last: last.map(|at| seconds_between(at, now)),
    }
}

/// What the next-map gate needs; `players_now` is a status query's count (`None`: no answer).
pub(super) fn next_map_facts(
    snapshot: Option<&ServerSnapshot>,
    players_now: Option<u32>,
    last: Option<Timestamp>,
    now: Timestamp,
) -> NextMapFacts {
    NextMapFacts {
        maintenance: maintenance_left(snapshot, now),
        condition: snapshot.map_or(Condition::Stopped, |s| condition(s.state)),
        players_now,
        players_in_table: snapshot
            .and_then(|s| s.slots.as_ref())
            .map(|slots| u32::try_from(slots.len()).unwrap_or(u32::MAX)),
        map_for: snapshot
            .and_then(|s| s.map_since)
            .map(|at| seconds_between(at, now)),
        since_last: last.map(|at| seconds_between(at, now)),
    }
}

/// How a request ended, as the page is told it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ActionResult {
    Restarting,
    /// The map changed while the request waited.
    MapLoaded,
    /// The command went in; the map had not changed yet when the request stopped waiting.
    MapAsked,
    Refused(Refusal),
    /// The token was missing, wrong or too old.
    Expired,
    /// The supervisor did not take the command.
    Failed,
}

impl ActionResult {
    /// The query string of the page link.
    fn query(&self) -> String {
        match self {
            Self::Restarting => "result=restarting".into(),
            Self::MapLoaded => "result=map_loaded".into(),
            Self::MapAsked => "result=map_asked".into(),
            Self::Expired => "result=expired".into(),
            Self::Failed => "result=failed".into(),
            Self::Refused(refusal) => match refusal.number() {
                Some(n) => format!("result={}&n={n}", refusal.code()),
                None => format!("result={}", refusal.code()),
            },
        }
    }
}

/// The note at the top of the actions, from a result link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultNote {
    /// `ok`, `warn` or `bad` (the page's class).
    pub kind: &'static str,
    pub text: String,
}

/// The note for a result link's `result` and `n`; `None` for anything this site does not send.
pub fn result_note(result: &str, n: Option<u64>) -> Option<ResultNote> {
    let note = |kind, text: &str| {
        Some(ResultNote {
            kind,
            text: text.to_owned(),
        })
    };
    match result {
        "restarting" => note(
            "ok",
            "The server is restarting: it should be back within a minute or two.",
        ),
        "map_loaded" => note("ok", "The next map is loading."),
        "map_asked" => note(
            "ok",
            "The server was asked to load the next map: it may take a moment.",
        ),
        "expired" => note(
            "warn",
            "The page had been open too long: please try once more.",
        ),
        "failed" => note("bad", "That did not work: please try again later."),
        code => Refusal::from_code(code, n).map(|refusal| ResultNote {
            kind: "warn",
            text: format!("Not done. {}", refusal.message()),
        }),
    }
}

/// A browser's form post from this site: `Sec-Fetch-Site: same-origin`, or else an `Origin` naming the
/// host the request was sent to (or the one a proxy says it was). Clients that send neither are not
/// browsers, so another site cannot have made them post; the token and the limits still apply.
pub(super) fn same_site(headers: &HeaderMap) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        return site.as_bytes() == b"same-origin";
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Some(authority) = origin.to_str().ok().and_then(|o| {
        o.strip_prefix("https://")
            .or_else(|| o.strip_prefix("http://"))
    }) else {
        // Including "null".
        return false;
    };
    [header::HOST.as_str(), "x-forwarded-host"]
        .iter()
        .filter_map(|name| headers.get(*name)?.to_str().ok())
        .filter_map(|value| value.split(',').next())
        .any(|host| host.trim().eq_ignore_ascii_case(authority))
}

impl Public {
    /// The key form tokens are signed with; made on first use and kept in the store.
    async fn form_key(&self) -> Result<[u8; 32], StoreError> {
        let mut keys = self.keys.lock().await;
        if let Some(key) = keys.form {
            return Ok(key);
        }
        let store = self.backend.store();
        let key = match store
            .setting::<String>(FORM_KEY)
            .await?
            .and_then(|hex| key32(&hex))
        {
            Some(key) => key,
            None => {
                let key = random32();
                store.set_setting(FORM_KEY, &to_hex(&key)).await?;
                key
            }
        };
        keys.form = Some(key);
        Ok(key)
    }

    /// The visitor's address as stored: a keyed hash whose key is replaced every day (UTC).
    async fn ip_hash(&self, ip: Option<IpAddr>, now: Timestamp) -> Result<String, StoreError> {
        let today = now.to_zoned(TimeZone::UTC).date();
        let mut keys = self.keys.lock().await;
        let salt = match keys.salt {
            Some((day, salt)) if day == today => salt,
            _ => {
                let store = self.backend.store();
                let stored = store
                    .setting::<DailySalt>(IP_SALT)
                    .await?
                    .filter(|s| s.day == today.to_string())
                    .and_then(|s| key32(&s.salt));
                let salt = match stored {
                    Some(salt) => salt,
                    None => {
                        let salt = random32();
                        store
                            .set_setting(
                                IP_SALT,
                                &DailySalt {
                                    day: today.to_string(),
                                    salt: to_hex(&salt),
                                },
                            )
                            .await?;
                        salt
                    }
                };
                keys.salt = Some((today, salt));
                salt
            }
        };
        let text = ip.map_or_else(|| "unknown".to_owned(), |ip| ip.to_canonical().to_string());
        let digest = mac(&salt, &text)
            .map(|m| m.finalize().into_bytes().to_vec())
            .unwrap_or_default();
        Ok(to_hex(&digest[..digest.len().min(16)]))
    }

    /// A form token for the action, issued now.
    pub(super) async fn token(
        &self,
        server: ServerId,
        action: PublicAction,
        now: Timestamp,
    ) -> Result<String, StoreError> {
        let key = self.form_key().await?;
        let issued = now.as_second();
        let tag = mac(&key, &token_text(server, action, issued))
            .map(|m| to_hex(&m.finalize().into_bytes()))
            .unwrap_or_default();
        Ok(format!("{issued}.{tag}"))
    }

    async fn token_ok(
        &self,
        token: &str,
        server: ServerId,
        action: PublicAction,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let Some((issued, tag)) = token.trim().split_once('.') else {
            return Ok(false);
        };
        let (Ok(issued), Some(tag)) = (issued.parse::<i64>(), from_hex(tag)) else {
            return Ok(false);
        };
        let age = now.as_second().saturating_sub(issued);
        if !(-60..=TOKEN_FOR.as_secs() as i64).contains(&age) {
            return Ok(false);
        }
        let key = self.form_key().await?;
        Ok(mac(&key, &token_text(server, action, issued))
            .is_some_and(|m| m.verify_slice(&tag).is_ok()))
    }

    /// The visitor's limit across servers: `Err` with the seconds until one more is allowed.
    async fn within_limit(
        &self,
        ip_hash: &str,
        per_hour: u32,
        now: Timestamp,
    ) -> Result<Result<(), u64>, StoreError> {
        let hour = jiff::SignedDuration::from_hours(1);
        let since = now.checked_sub(hour).unwrap_or(now);
        let done = self
            .backend
            .store()
            .public_actions_by(ip_hash.to_owned(), since)
            .await?;
        let per_hour = per_hour.max(1) as usize;
        if done.len() < per_hour {
            return Ok(Ok(()));
        }
        // One more is allowed once the action that makes the count too high is an hour old.
        let freeing = done[done.len() - per_hour];
        let at = freeing.checked_add(hour).unwrap_or(now);
        Ok(Err(seconds_between(now, at).max(1)))
    }

    /// Checks everything and acts. `Ok(None)`: no such server on the public site.
    async fn take_action(
        &self,
        slug: &str,
        action: PublicAction,
        ip: Option<IpAddr>,
        token: &str,
    ) -> Result<Option<ActionResult>, StoreError> {
        let store = self.backend.store();
        let server = match store.server_by_slug(slug.to_owned()).await {
            Ok(server) => server,
            Err(StoreError::NotFound(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let settings = store.public_settings(server.id).await?;
        if !settings.listing.has_page() {
            return Ok(None);
        }
        let now = self.backend.now();
        if !self.token_ok(token, server.id, action, now).await? {
            return Ok(Some(ActionResult::Expired));
        }
        let ip_hash = self.ip_hash(ip, now).await?;
        // One action at a time, so two visitors cannot both get past a cooldown.
        let turn = self.acting.lock().await;
        let checked = self
            .check(&server, &settings.self_service, action, &ip_hash, now)
            .await?;
        let (command, detail, old_map) = match checked {
            Err(refusal) => {
                store
                    .record_public_action(
                        server.id,
                        action,
                        ip_hash,
                        Outcome::Refused(refusal.code()),
                        refusal.message(),
                        now,
                    )
                    .await?;
                return Ok(Some(ActionResult::Refused(refusal)));
            }
            Ok(go) => go,
        };
        if let Err(error) = self.backend.send(server.id, command).await {
            tracing::warn!(
                "public {} on {slug}: the supervisor refused: {error}",
                action.keyword()
            );
            return Ok(Some(ActionResult::Failed));
        }
        store
            .record_public_action(
                server.id,
                action,
                ip_hash.clone(),
                Outcome::Done,
                detail.clone(),
                now,
            )
            .await?;
        drop(turn);
        let entry = NewAudit::new(now, Actor::Public, &format!("public.{}", action.keyword()))
            .on(format!("server:{}", server.settings.slug))
            .with(serde_json::json!({ "visitor": ip_hash, "detail": detail }));
        if let Err(error) = store.append_audit(entry).await {
            tracing::error!("writing the audit log failed: {error}");
        }
        self.cache().pages.remove(slug);
        Ok(Some(match old_map {
            None => ActionResult::Restarting,
            Some(old) => {
                if self.map_changed(server.id, &old).await {
                    self.cache().pages.remove(slug);
                    ActionResult::MapLoaded
                } else {
                    ActionResult::MapAsked
                }
            }
        }))
    }

    /// The gates, then the visitor's limit. `Ok` carries the command, the stored detail, and for next
    /// map the map it replaces.
    async fn check(
        &self,
        server: &ServerRecord,
        settings: &SelfService,
        action: PublicAction,
        ip_hash: &str,
        now: Timestamp,
    ) -> Result<Result<(Command, String, Option<String>), Refusal>, StoreError> {
        let store = self.backend.store();
        let snapshot = self.backend.snapshot(server.id).await;
        let last = store.last_public_action(server.id, action).await?;
        let go = match action {
            PublicAction::Restart => {
                let facts = restart_facts(server, snapshot.as_ref(), last, now);
                restart_gate(settings, &facts).map(|()| {
                    let state = snapshot.as_ref().map_or("stopped", |s| s.state.name());
                    (Command::PublicRestart, format!("was {state}"), None)
                })
            }
            PublicAction::NextMap => {
                let running = snapshot
                    .as_ref()
                    .is_some_and(|s| s.state == ServerState::Running);
                let fresh = if settings.next_map && running {
                    self.backend.query_now(server.id).await
                } else {
                    None
                };
                let facts = next_map_facts(
                    snapshot.as_ref(),
                    fresh.as_ref().map(|f| f.players),
                    last,
                    now,
                );
                next_map_gate(settings, &facts).map(|()| {
                    let map = fresh.map(|f| f.map).unwrap_or_default();
                    (Command::NextMap, format!("from {map}"), Some(map))
                })
            }
        };
        if go.is_err() {
            return Ok(go);
        }
        if let Err(seconds_left) = self
            .within_limit(ip_hash, settings.per_ip_per_hour, now)
            .await?
        {
            return Ok(Err(Refusal::Limit { seconds_left }));
        }
        Ok(go)
    }

    /// Waits up to [`super::PublicConfig::action_wait`] for the server to show another map.
    async fn map_changed(&self, id: ServerId, old: &str) -> bool {
        let until = Instant::now() + self.config.action_wait;
        loop {
            let map = self
                .backend
                .snapshot(id)
                .await
                .and_then(|s| s.status)
                .map(|s| s.map);
            if map.is_some_and(|map| !map.eq_ignore_ascii_case(old)) {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

#[derive(Deserialize)]
pub(super) struct ActionForm {
    #[serde(default)]
    token: String,
}

pub(super) async fn act(
    State(public): State<Arc<Public>>,
    Path((slug, action)): Path<(String, String)>,
    axum::Extension(visitor): axum::Extension<Visitor>,
    headers: HeaderMap,
    Form(form): Form<ActionForm>,
) -> Response {
    let Some(action) = PublicAction::from_keyword(&action) else {
        return missing_page(&public);
    };
    if !same_site(&headers) {
        return (
            StatusCode::FORBIDDEN,
            "Please use the buttons on the server's page.",
        )
            .into_response();
    }
    if let Visitor(Some(ip)) = visitor
        && let Err(wait) = public.tries.take_within(
            ip,
            TRIES_PER_MINUTE,
            Duration::from_secs(60),
            Instant::now(),
        )
    {
        return too_many(wait, "Too many tries: please wait a moment.");
    }
    match public
        .take_action(&slug, action, visitor.0, &form.token)
        .await
    {
        Ok(Some(result)) => {
            let location = format!("/s/{slug}?{}#actions", result.query());
            let mut response = StatusCode::SEE_OTHER.into_response();
            if let Ok(value) = HeaderValue::from_str(&location) {
                response.headers_mut().insert(header::LOCATION, value);
            }
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Ok(None) => missing_page(&public),
        Err(error) => {
            tracing::error!("public {} on {slug}: {error}", action.keyword());
            unavailable()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_site_posts_only() {
        let headers = |pairs: &[(&'static str, &str)]| {
            let mut map = HeaderMap::new();
            for (name, value) in pairs {
                map.insert(*name, value.parse().unwrap());
            }
            map
        };
        assert!(same_site(&headers(&[("sec-fetch-site", "same-origin")])));
        assert!(!same_site(&headers(&[
            ("sec-fetch-site", "cross-site"),
            ("origin", "https://hd2.example.org"),
            ("host", "hd2.example.org"),
        ])));
        assert!(same_site(&headers(&[
            ("origin", "https://hd2.example.org"),
            ("host", "HD2.example.org"),
        ])));
        assert!(same_site(&headers(&[
            ("origin", "https://hd2.example.org"),
            ("host", "127.0.0.1:8080"),
            ("x-forwarded-host", "hd2.example.org"),
        ])));
        assert!(!same_site(&headers(&[
            ("origin", "https://evil.example.com"),
            ("host", "hd2.example.org"),
        ])));
        assert!(!same_site(&headers(&[
            ("origin", "null"),
            ("host", "hd2.example.org"),
        ])));
        assert!(same_site(&headers(&[])), "not a browser");
    }

    #[test]
    fn result_links_only_say_fixed_things() {
        let refused = ActionResult::Refused(Refusal::Cooldown { seconds_left: 90 });
        assert_eq!(refused.query(), "result=cooldown&n=90");
        assert_eq!(
            result_note("cooldown", Some(90)).unwrap().text,
            "Not done. This was done recently: try again in 90 seconds."
        );
        assert_eq!(result_note("restarting", None).unwrap().kind, "ok");
        assert_eq!(result_note("<script>", None), None);
        assert_eq!(from_hex("0aff"), Some(vec![10, 255]));
        assert_eq!(from_hex("0g"), None);
        assert_eq!(from_hex("abc"), None);
    }
}
