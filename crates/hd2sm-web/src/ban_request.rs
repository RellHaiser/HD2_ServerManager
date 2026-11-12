//! A ban as asked for on the command line or through the API, turned into a [`BanDraft`].

use anyhow::{Context, bail};
use hd2sm_core::bans::{
    BanDraft, BanLength, BanScope, BanSource, Combine, IpRange, NameMatcher, NameMode,
};
use hd2sm_store::Store;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BanRequest {
    /// Address, CIDR range or trailing wildcard (`198.51.100.*`).
    pub ip: Option<String>,
    pub name: Option<String>,
    /// Match names containing `name` instead of the whole name.
    #[serde(default)]
    pub contains: bool,
    /// With both a name and an IP: require both instead of either.
    #[serde(default)]
    pub match_all: bool,
    pub reason: String,
    /// Length in minutes; none (and no `until`) means permanent.
    pub minutes: Option<i64>,
    /// The end of the ban: an RFC 3339 time, or a local date and time of the host (`2026-11-13T18:00`,
    /// as a browser's date-time field sends it). Given, it wins over `minutes`.
    pub until: Option<String>,
    /// A server's URL name, for a ban on that server only.
    pub server: Option<String>,
}

/// An RFC 3339 time, or a date and time in the host's time zone.
pub fn parse_until(text: &str) -> anyhow::Result<Timestamp> {
    let text = text.trim();
    if let Ok(at) = text.parse::<Timestamp>() {
        return Ok(at);
    }
    let local: jiff::civil::DateTime = text
        .parse()
        .with_context(|| format!("{text:?} is not a date and time"))?;
    Ok(local.to_zoned(TimeZone::system())?.timestamp())
}

impl BanRequest {
    pub async fn into_draft(self, store: &Store) -> anyhow::Result<BanDraft> {
        let ip = self
            .ip
            .as_deref()
            .map(str::parse::<IpRange>)
            .transpose()
            .context("invalid IP")?;
        let mode = if self.contains {
            NameMode::Contains
        } else {
            NameMode::Exact
        };
        let name = self
            .name
            .map(|n| NameMatcher::new(mode, n))
            .transpose()
            .context("invalid name")?;
        if self.contains && name.is_none() {
            bail!("`contains` needs a name");
        }
        let scope = match self.server {
            Some(slug) => BanScope::Server(
                store
                    .server_by_slug(slug.clone())
                    .await
                    .with_context(|| format!("unknown server {slug:?}"))?
                    .id,
            ),
            None => BanScope::Global,
        };
        Ok(BanDraft {
            scope,
            name,
            ip,
            combine: if self.match_all {
                Combine::All
            } else {
                Combine::Any
            },
            reason: self.reason,
            length: match (
                self.until.as_deref().filter(|u| !u.trim().is_empty()),
                self.minutes,
            ) {
                (Some(until), _) => BanLength::Until(parse_until(until)?),
                (None, Some(minutes)) => BanLength::For(SignedDuration::from_mins(minutes)),
                (None, None) => BanLength::Permanent,
            },
            source: BanSource::Manual,
        })
    }
}
