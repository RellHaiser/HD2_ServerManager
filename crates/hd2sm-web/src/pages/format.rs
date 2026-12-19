//! Turning values into text for the pages.

use std::collections::HashMap;

use hd2sm_core::model::{Actor, ServerId, UserId};
use hd2sm_core::rbac::{Assignment, Scope};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

/// Local time of the host, to the minute.
pub fn when(at: Timestamp) -> String {
    at.to_zoned(TimeZone::system())
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

/// Local time of the host, to the second.
pub fn when_exact(at: Timestamp) -> String {
    at.to_zoned(TimeZone::system())
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// "2 d 3 h", "3 h 12 min", "4 min", "12 s".
pub fn duration(span: SignedDuration) -> String {
    let seconds = span.as_secs().max(0);
    let (days, hours, minutes) = (seconds / 86_400, seconds / 3600 % 24, seconds / 60 % 60);
    if days > 0 {
        format!("{days} d {hours} h")
    } else if hours > 0 {
        format!("{hours} h {minutes} min")
    } else if minutes > 0 {
        format!("{minutes} min")
    } else {
        format!("{seconds} s")
    }
}

/// "512 MB", "1.2 GB".
pub fn bytes(n: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = n as f64 / MB;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{mb:.0} MB")
    }
}

/// Who did something, by name where known.
pub fn actor(actor: &Actor, names: &HashMap<UserId, String>) -> String {
    match actor {
        Actor::User(id) => names
            .get(id)
            .cloned()
            .unwrap_or_else(|| format!("user #{}", id.0)),
        Actor::Public => "a visitor".into(),
        Actor::System => "hd2sm".into(),
        Actor::Host => "the host (CLI)".into(),
    }
}

/// A role assignment for people: "Server admin · Alpha".
pub fn assignment(assignment: Assignment, names: &HashMap<ServerId, String>) -> String {
    let role = crate::roles::role_label(assignment.role());
    match assignment.scope() {
        Scope::Installation => role.to_owned(),
        Scope::AllServers => format!("{role} · all servers"),
        Scope::Server(id) => match names.get(&id) {
            Some(name) => format!("{role} · {name}"),
            None => format!("{role} · server #{}", id.0),
        },
    }
}

/// An event or audit detail object as `key: value, …`.
pub fn detail(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => String::new(),
        serde_json::Value::Object(fields) => fields
            .iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| format!("{k}: {}", scalar(v)))
            .collect::<Vec<_>>()
            .join(", "),
        other => scalar(other),
    }
}

/// One value of a detail object. Nested objects the supervisor sends get a short form: a state
/// (`starting (attempt 2)`), a process (`pid 1234`), a team's score (`Axis 2`), a list of them
/// (`Axis 2, Allies 1`); others stay JSON.
fn scalar(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(fields) => {
            if let Some(state) = fields.get("state").and_then(|s| s.as_str()) {
                match fields.get("attempt").and_then(serde_json::Value::as_u64) {
                    Some(attempt) => format!("{state} (attempt {attempt})"),
                    None => state.to_owned(),
                }
            } else if let Some(pid) = fields.get("pid").and_then(serde_json::Value::as_u64) {
                format!("pid {pid}")
            } else if let (Some(name), Some(score)) = (
                fields.get("name").and_then(|n| n.as_str()),
                fields.get("score").and_then(serde_json::Value::as_i64),
            ) {
                format!("{name} {score}")
            } else {
                value.to_string()
            }
        }
        serde_json::Value::Array(items) => items.iter().map(scalar).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

/// `path?key=value&…`, values percent-encoded, empty values left out.
pub fn link(path: &str, params: &[(&str, &str)]) -> String {
    let query: Vec<String> = params
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| format!("{key}={}", encode(value)))
        .collect();
    if query.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{}", query.join("&"))
    }
}

/// Percent-encodes everything but unreserved characters (RFC 3986).
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The bans page with its form filled in: a name, an IP (empty when unknown or hidden) and the server's
/// URL name (empty: let the user choose).
pub fn ban_link(name: &str, ip: &str, server: &str) -> String {
    link(
        "/admin/bans",
        &[("ban_name", name), ("ban_ip", ip), ("ban_server", server)],
    )
}

/// `player_kicked` → "player kicked".
pub fn words(snake: &str) -> String {
    snake.replace(['_', '.'], " ")
}

/// A QR code as inline SVG (for authenticator apps), or `None` if the text is too long.
pub fn qr_svg(text: &str) -> Option<String> {
    let qr = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).ok()?;
    const BORDER: i32 = 4;
    let mut path = String::new();
    for y in 0..qr.size() {
        for x in 0..qr.size() {
            if qr.get_module(x, y) {
                path.push_str(&format!("M{},{}h1v1h-1z", x + BORDER, y + BORDER));
            }
        }
    }
    let side = qr.size() + 2 * BORDER;
    Some(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {side} {side}" class="qr" role="img" aria-label="QR code to scan with an authenticator app" shape-rendering="crispEdges"><rect width="{side}" height="{side}" fill="#ffffff"/><path d="{path}" fill="#000000"/></svg>"##
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_sizes() {
        assert_eq!(duration(SignedDuration::from_secs(12)), "12 s");
        assert_eq!(duration(SignedDuration::from_secs(4 * 60 + 5)), "4 min");
        assert_eq!(
            duration(SignedDuration::from_secs(3 * 3600 + 12 * 60)),
            "3 h 12 min"
        );
        assert_eq!(duration(SignedDuration::from_hours(51)), "2 d 3 h");
        assert_eq!(bytes(512 * 1024 * 1024), "512 MB");
        assert_eq!(bytes(1288 * 1024 * 1024), "1.3 GB");
        assert_eq!(
            detail(&serde_json::json!({ "slot": 3, "name": "Player1", "ip": null })),
            "name: Player1, slot: 3"
        );
        assert_eq!(words("player_kicked"), "player kicked");
        assert_eq!(
            ban_link("[TAG] Ace & co", "192.0.2.1", "alpha"),
            "/admin/bans?ban_name=%5BTAG%5D%20Ace%20%26%20co&ban_ip=192.0.2.1&ban_server=alpha"
        );
        assert_eq!(link("/admin/players", &[("search", "")]), "/admin/players");
        assert_eq!(
            detail(&serde_json::json!({
                "from": { "state": "stopped" },
                "to": { "state": "starting", "attempt": 1 },
            })),
            "from: stopped, to: starting (attempt 1)"
        );
        assert_eq!(
            detail(&serde_json::json!({ "record": { "pid": 42, "exe_path": "C:\\x.exe" } })),
            "record: pid 42"
        );
        assert_eq!(
            detail(&serde_json::json!({
                "teams": [{ "name": "Axis", "score": 2 }, { "name": "Allies", "score": 1 }]
            })),
            "teams: Axis 2, Allies 1"
        );
    }

    #[test]
    fn qr_codes_are_svg() {
        let svg = qr_svg("otpauth://totp/hd2sm:alice?secret=ABC&issuer=hd2sm").unwrap();
        assert!(svg.starts_with("<svg") && svg.contains("<path d=\"M"));
        assert!(!svg.contains("style="));
    }
}
