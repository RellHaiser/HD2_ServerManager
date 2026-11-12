//! What the public site shows of a server and lets visitors do (`docs/02-plan.md` §11, Phase 5).
//!
//! Every server is **hidden** until an admin lists it: the public site shows nothing an admin did not
//! choose to show. Self-service actions are off until switched on per server, and their thresholds follow
//! §11.1.

use serde::{Deserialize, Serialize};

pub const PUBLIC_DESCRIPTION_MAX: usize = 4000;

/// Whether the public site shows a server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Listing {
    /// On the overview and at its own page.
    Listed,
    /// Only at its own page, for those who have the link.
    Unlisted,
    /// Not at all.
    #[default]
    Hidden,
}

impl Listing {
    pub fn label(self) -> &'static str {
        match self {
            Self::Listed => "listed",
            Self::Unlisted => "unlisted (page by link only)",
            Self::Hidden => "hidden",
        }
    }

    /// The server has a public page.
    pub fn has_page(self) -> bool {
        !matches!(self, Self::Hidden)
    }
}

/// What visitors may do, and when (§11.1). The backend checks every condition again at request time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelfService {
    /// "Restart server": only for a server meant to run that is unresponsive or has crashed.
    pub restart: bool,
    /// "Load next map": only on an empty server.
    pub next_map: bool,
    /// How long the server must have been unresponsive before visitors may restart it.
    pub unresponsive_seconds: u32,
    /// Between two public restarts of the server.
    pub restart_cooldown_minutes: u32,
    /// Between two public map changes of the server.
    pub next_map_cooldown_minutes: u32,
    /// How long the current map must have run before visitors may skip it.
    pub min_map_seconds: u32,
    /// Public actions one address may take per hour (across servers).
    pub per_ip_per_hour: u32,
}

impl Default for SelfService {
    fn default() -> Self {
        Self {
            restart: false,
            next_map: false,
            unresponsive_seconds: 60,
            restart_cooldown_minutes: 15,
            next_map_cooldown_minutes: 2,
            min_map_seconds: 60,
            per_ip_per_hour: 3,
        }
    }
}

/// A server's public page settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PublicSettings {
    pub listing: Listing,
    /// Plain text: paragraphs are separated by blank lines, `https://` links become links.
    pub description: String,
    pub self_service: SelfService,
}

impl PublicSettings {
    /// Trims the description and checks the ranges.
    pub fn checked(mut self) -> Result<Self, String> {
        self.description = self.description.trim().replace("\r\n", "\n");
        if self.description.chars().count() > PUBLIC_DESCRIPTION_MAX {
            return Err(format!(
                "the description is at most {PUBLIC_DESCRIPTION_MAX} characters"
            ));
        }
        let s = &self.self_service;
        for (value, range, what) in [
            (
                s.unresponsive_seconds,
                30..=600,
                "unresponsive time (seconds)",
            ),
            (
                s.restart_cooldown_minutes,
                1..=1440,
                "restart cooldown (minutes)",
            ),
            (
                s.next_map_cooldown_minutes,
                1..=120,
                "next-map cooldown (minutes)",
            ),
            (
                s.min_map_seconds,
                0..=3600,
                "time a map must have run (seconds)",
            ),
            (s.per_ip_per_hour, 1..=60, "actions per address per hour"),
        ] {
            if !range.contains(&value) {
                return Err(format!(
                    "the {what} must be {}–{}",
                    range.start(),
                    range.end()
                ));
            }
        }
        Ok(self)
    }
}

/// One paragraph of a description: text runs and links, never markup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Paragraph {
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Part {
    Text { text: String },
    Link { url: String },
    LineBreak,
}

/// Splits a description into paragraphs (blank lines), line breaks and `https://` links. Nothing in it is
/// ever taken as HTML: the page escapes every text part.
pub fn paragraphs(description: &str) -> Vec<Paragraph> {
    let normalized = description.replace("\r\n", "\n");
    normalized
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|paragraph| {
            let mut parts = Vec::new();
            for (n, line) in paragraph.lines().enumerate() {
                if n > 0 {
                    parts.push(Part::LineBreak);
                }
                let mut rest = line;
                while let Some(at) = rest.find("https://") {
                    if at > 0 {
                        parts.push(Part::Text {
                            text: rest[..at].to_owned(),
                        });
                    }
                    let tail = &rest[at..];
                    let end = tail
                        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
                        .unwrap_or(tail.len());
                    let mut url = &tail[..end];
                    // A sentence's full stop or closing bracket is not part of the link.
                    while url.ends_with(['.', ',', ')', ';', ':', '!', '?']) {
                        url = &url[..url.len() - 1];
                    }
                    if crate::mods::check_https_url(url).is_ok() {
                        parts.push(Part::Link {
                            url: url.to_owned(),
                        });
                    } else {
                        parts.push(Part::Text {
                            text: url.to_owned(),
                        });
                    }
                    rest = &tail[url.len()..];
                }
                if !rest.is_empty() {
                    parts.push(Part::Text {
                        text: rest.to_owned(),
                    });
                }
            }
            Paragraph { parts }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_and_off_until_said_otherwise() {
        let settings = PublicSettings::default();
        assert_eq!(settings.listing, Listing::Hidden);
        assert!(!settings.listing.has_page());
        assert!(!settings.self_service.restart && !settings.self_service.next_map);
        let partial: PublicSettings = serde_json::from_str(r#"{"listing":"listed"}"#).unwrap();
        assert_eq!(partial.self_service, SelfService::default());
        assert!(Listing::Unlisted.has_page());
    }

    #[test]
    fn checks_ranges_and_length() {
        let mut settings = PublicSettings {
            description: "  Welcome!\r\n".into(),
            ..PublicSettings::default()
        };
        assert_eq!(settings.clone().checked().unwrap().description, "Welcome!");
        settings.self_service.per_ip_per_hour = 0;
        assert!(
            settings
                .clone()
                .checked()
                .unwrap_err()
                .contains("per address")
        );
        settings.self_service.per_ip_per_hour = 3;
        settings.self_service.unresponsive_seconds = 5;
        assert!(settings.clone().checked().is_err());
        settings.self_service.unresponsive_seconds = 60;
        settings.description = "x".repeat(PUBLIC_DESCRIPTION_MAX + 1);
        assert!(settings.checked().is_err());
    }

    #[test]
    fn descriptions_become_paragraphs_with_links_only() {
        let text = "Welcome to <b>our</b> server.\nRules: https://example.org/rules.\n\n\nDiscord (https://discord.example/x) or http://plain.example";
        let parsed = paragraphs(text);
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed[0].parts,
            [
                Part::Text {
                    text: "Welcome to <b>our</b> server.".into()
                },
                Part::LineBreak,
                Part::Text {
                    text: "Rules: ".into()
                },
                Part::Link {
                    url: "https://example.org/rules".into()
                },
                Part::Text { text: ".".into() },
            ]
        );
        assert_eq!(
            parsed[1].parts,
            [
                Part::Text {
                    text: "Discord (".into()
                },
                Part::Link {
                    url: "https://discord.example/x".into()
                },
                Part::Text {
                    text: ") or http://plain.example".into()
                },
            ]
        );
        assert!(paragraphs("  \n\n ").is_empty());
    }
}
