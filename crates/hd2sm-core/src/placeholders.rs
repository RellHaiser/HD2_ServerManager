//! Placeholders in announcements and the welcome message (`docs/02-plan.md` §6.3, Phase 6d):
//! `{server}`, `{map}`, `{next_map}`, `{players}` and `{max_players}`, filled from the last status reply
//! and the rotation, and in the welcome message `{name}`, the joining player. A placeholder whose value
//! is not known (no status reply yet, a map outside the rotation) is left out; the spaces around it are
//! joined when the text is split into `asay` lines. Admins' texts are checked for unknown placeholders
//! when saved, so `{mpa}` is refused rather than shown in game.
//!
//! `{br}` starts a new chat message there, even when the text would fit in one line: it is filled with
//! [`BREAK`], where [`split_asay`](crate::console::split_asay) breaks the text.

use crate::console::MapName;

/// What `{br}` is filled with: a character no value can carry (it is taken out of values), where
/// [`split_asay`](crate::console::split_asay) starts a new line.
pub const BREAK: char = '\u{1e}';

/// Placeholders announcements may use.
pub const ANNOUNCEMENT_PLACEHOLDERS: [&str; 6] =
    ["server", "map", "next_map", "players", "max_players", "br"];

/// Placeholders the welcome message may use.
pub const WELCOME_PLACEHOLDERS: [&str; 7] = [
    "server",
    "map",
    "next_map",
    "players",
    "max_players",
    "name",
    "br",
];

/// What the placeholders stand for right now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Values {
    pub server: String,
    pub map: String,
    pub next_map: String,
    pub players: Option<u32>,
    pub max_players: Option<u32>,
    /// The joining player (welcome message only).
    pub name: String,
}

impl Values {
    fn get(&self, key: &str) -> Option<String> {
        Some(
            match key {
                "server" => self.server.clone(),
                "map" => self.map.clone(),
                "next_map" => self.next_map.clone(),
                "players" => self.players.map(|n| n.to_string()).unwrap_or_default(),
                "max_players" => self.max_players.map(|n| n.to_string()).unwrap_or_default(),
                "name" => self.name.clone(),
                "br" => return Some(BREAK.to_string()),
                _ => return None,
            }
            .replace(BREAK, ""),
        )
    }
}

/// A `{key}` at the start of `text`: the key and the length taken.
fn placeholder(text: &str) -> Option<(&str, usize)> {
    let rest = text.strip_prefix('{')?;
    let end = rest.find('}')?;
    let key = &rest[..end];
    let valid = !key.is_empty() && key.chars().all(|c| c.is_ascii_lowercase() || c == '_');
    valid.then_some((key, end + 2))
}

/// `text` with every known placeholder replaced, in one pass (a value is never read as a placeholder
/// itself, so a player called `{map}` stays `{map}`). Unknown placeholders and other braces stay as
/// written.
pub fn fill(text: &str, values: &Values) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match placeholder(rest).and_then(|(key, taken)| Some((values.get(key)?, taken))) {
            Some((value, taken)) => {
                out.push_str(&value);
                rest = &rest[taken..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The placeholders in `text` that are not `allowed`, as written (`{mpa}`).
pub fn unknown(text: &str, allowed: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        rest = &rest[at..];
        match placeholder(rest) {
            Some((key, taken)) => {
                if !allowed.contains(&key) {
                    found.push(format!("{{{key}}}"));
                }
                rest = &rest[taken..];
            }
            None => rest = &rest[1..],
        }
    }
    found
}

/// The map after `current` in the rotation (after the last comes the first); empty when `current` is
/// not in it.
pub fn next_in_rotation(rotation: &[MapName], current: &str) -> String {
    rotation
        .iter()
        .position(|m| m.as_str().eq_ignore_ascii_case(current))
        .map(|i| rotation[(i + 1) % rotation.len()].as_str().to_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::split_asay;

    fn values() -> Values {
        Values {
            server: "Friday Night Ops".into(),
            map: "Alps3".into(),
            next_map: "Africa1".into(),
            players: Some(7),
            max_players: Some(32),
            name: String::new(),
        }
    }

    #[test]
    fn placeholders_are_filled_once() {
        assert_eq!(
            fill(
                "{server}: {players}/{max_players} on {map}, next {next_map}",
                &values()
            ),
            "Friday Night Ops: 7/32 on Alps3, next Africa1"
        );
        let player = Values {
            name: "{map} \"Bob\" the  Builder".into(),
            ..values()
        };
        assert_eq!(
            fill("Welcome {name}!", &player),
            "Welcome {map} \"Bob\" the  Builder!",
            "a value is never filled again"
        );
        assert_eq!(
            fill("{mpa} {Map} { map } {", &values()),
            "{mpa} {Map} { map } {"
        );
        assert_eq!(fill("{{map}}", &values()), "{Alps3}");
    }

    #[test]
    fn unknown_values_are_left_out_and_lines_split_after_filling() {
        let early = Values {
            server: "Ops".into(),
            ..Values::default()
        };
        let filled = fill("Now on {map} ({players} playing). Next: {next_map}", &early);
        let lines: Vec<String> = split_asay(&filled)
            .into_iter()
            .map(|l| l.as_str().to_owned())
            .collect();
        assert_eq!(lines, ["Now on ( playing). Next:"]);
        let long = fill(
            "Welcome to {server}, {name}! Be nice and have fun on {map}.",
            &Values {
                name: "A Very Long Player Name".into(),
                ..values()
            },
        );
        let lines = split_asay(&long);
        assert!(lines.len() > 1);
        assert!(
            lines
                .iter()
                .all(|l| l.as_str().len() <= crate::console::ASAY_MAX_LEN)
        );
    }

    #[test]
    fn br_starts_a_new_line() {
        let lines: Vec<String> = split_asay(&fill(
            "Welcome {name}!{br}Have fun on {map}.",
            &Values {
                name: "Bob".into(),
                ..values()
            },
        ))
        .into_iter()
        .map(|l| l.as_str().to_owned())
        .collect();
        assert_eq!(lines, ["Welcome Bob!", "Have fun on Alps3."]);
        // Spaces around it do not matter; empty parts make no empty lines.
        let lines = split_asay(&fill("{br}One {br} {br}Two{br}", &values()));
        assert_eq!(
            lines.iter().map(|l| l.as_str()).collect::<Vec<_>>(),
            ["One", "Two"]
        );
        // A long part still wraps at 43 characters.
        let long = split_asay(&fill(
            &format!("Short{{br}}{}", "word ".repeat(12)),
            &values(),
        ));
        assert_eq!(long[0].as_str(), "Short");
        assert!(long.len() > 2);
        // A player cannot bring a break in with their name.
        let sneaky = Values {
            name: format!("Bob{BREAK}Admin"),
            ..values()
        };
        assert_eq!(split_asay(&fill("Hi {name}", &sneaky)).len(), 1);
        assert!(unknown("a{br}b", &ANNOUNCEMENT_PLACEHOLDERS).is_empty());
        assert!(unknown("a{br}b", &WELCOME_PLACEHOLDERS).is_empty());
    }

    #[test]
    fn unknown_placeholders_are_found() {
        assert_eq!(
            unknown(
                "Hi {name} on {map}, {mpa} {Map} {x y}",
                &ANNOUNCEMENT_PLACEHOLDERS
            ),
            ["{name}", "{mpa}"]
        );
        assert!(unknown("Hi {name} on {map}", &WELCOME_PLACEHOLDERS).is_empty());
    }

    #[test]
    fn the_next_map_wraps_around() {
        let rotation: Vec<MapName> = ["Alps3", "Africa1", "Brest"]
            .iter()
            .map(|m| MapName::new(*m).unwrap())
            .collect();
        assert_eq!(next_in_rotation(&rotation, "brest"), "Alps3");
        assert_eq!(next_in_rotation(&rotation, "Alps3"), "Africa1");
        assert_eq!(next_in_rotation(&rotation, "Elsewhere"), "");
        assert_eq!(next_in_rotation(&[], "Alps3"), "");
    }
}
