//! A ban as asked for on the command line or through the API, turned into a [`BanDraft`].

use anyhow::{Context, bail};
use hd2sm_core::bans::{
    BanDraft, BanLength, BanScope, BanSource, Combine, IpRange, NameMatcher, NameMode,
};
use hd2sm_store::Store;
use jiff::SignedDuration;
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
    /// Length in minutes; none means permanent.
    pub minutes: Option<i64>,
    /// A server's URL name, for a ban on that server only.
    pub server: Option<String>,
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
            length: match self.minutes {
                Some(minutes) => BanLength::For(SignedDuration::from_mins(minutes)),
                None => BanLength::Permanent,
            },
            source: BanSource::Manual,
        })
    }
}
