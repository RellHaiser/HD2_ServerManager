//! Servers, profiles and process records.

use std::path::PathBuf;

use hd2sm_core::config::{Announcements, ServerSpec, WatchPolicy};
use hd2sm_core::console::Password;
use hd2sm_core::host::ProcessRecord;
use hd2sm_core::model::{DesiredState, ExeKind, GamePort, Profile, ProfileId, ServerId};
use hd2sm_core::schedule::RestartSchedule;
use hd2sm_core::secrets::Sealer;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::{Store, StoreError, enum_from, enum_text, from_json, millis, timestamp, to_json};

pub const SLUG_MAX: usize = 40;
pub const NAME_MAX: usize = 64;

/// A server's settings, as created or edited.
#[derive(Debug, Clone, PartialEq)]
pub struct NewServer {
    /// URL name (`/s/<slug>`): lower-case letters, digits and dashes.
    pub slug: String,
    pub name: String,
    pub port: GamePort,
    pub exe: ExeKind,
    pub game_dir: PathBuf,
    pub desired: DesiredState,
    pub policy: WatchPolicy,
    pub announcements: Announcements,
    pub schedules: Vec<RestartSchedule>,
    pub appeal_hint: Option<String>,
}

impl NewServer {
    /// A Sabre Squadron server, stopped, with default policy and no announcements or schedules.
    pub fn new(slug: &str, name: &str, port: GamePort, game_dir: PathBuf) -> Self {
        Self {
            slug: slug.to_owned(),
            name: name.to_owned(),
            port,
            exe: ExeKind::SabreSquadron,
            game_dir,
            desired: DesiredState::Stopped,
            policy: WatchPolicy::default(),
            announcements: Announcements::default(),
            schedules: Vec::new(),
            appeal_hint: None,
        }
    }

    fn validate(&self) -> Result<(), StoreError> {
        let slug_ok = !self.slug.is_empty()
            && self.slug.len() <= SLUG_MAX
            && self
                .slug
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && !self.slug.starts_with('-')
            && !self.slug.ends_with('-')
            // The slug names the server's instance folder.
            && !hd2sm_core::mods::is_device_name(&self.slug);
        if !slug_ok {
            return Err(StoreError::Invalid(format!(
                "the URL name must be 1–{SLUG_MAX} lower-case letters, digits or dashes"
            )));
        }
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > NAME_MAX {
            return Err(StoreError::Invalid(format!(
                "the name must be 1–{NAME_MAX} characters"
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerRecord {
    pub id: ServerId,
    pub settings: NewServer,
    pub active_profile: Option<ProfileId>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProfileRecord {
    pub id: ProfileId,
    pub server: ServerId,
    /// With its passwords.
    pub profile: Profile,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// The parts of a profile kept sealed.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Secrets {
    password: Option<String>,
    admin_pass: Option<String>,
}

const SERVER_COLUMNS: &str = "id, slug, name, port, exe, game_dir, desired, active_profile_id, policy, \
     announcements, schedules, appeal_hint, created_at, updated_at";

fn server_from_row(row: &Row<'_>) -> Result<ServerRecord, StoreError> {
    let port: i64 = row.get(3)?;
    Ok(ServerRecord {
        id: ServerId(row.get(0)?),
        settings: NewServer {
            slug: row.get(1)?,
            name: row.get(2)?,
            port: u16::try_from(port)
                .ok()
                .and_then(|p| GamePort::new(p).ok())
                .ok_or_else(|| StoreError::Corrupt(format!("bad port {port}")))?,
            exe: enum_from(row.get(4)?)?,
            game_dir: PathBuf::from(row.get::<_, String>(5)?),
            desired: enum_from(row.get(6)?)?,
            policy: from_json(&row.get::<_, String>(8)?)?,
            announcements: from_json(&row.get::<_, String>(9)?)?,
            schedules: from_json(&row.get::<_, String>(10)?)?,
            appeal_hint: row.get(11)?,
        },
        active_profile: row.get::<_, Option<i64>>(7)?.map(ProfileId),
        created_at: timestamp(row.get(12)?)?,
        updated_at: timestamp(row.get(13)?)?,
    })
}

fn load_server(c: &Connection, id: ServerId) -> Result<ServerRecord, StoreError> {
    let sql = format!("SELECT {SERVER_COLUMNS} FROM servers WHERE id = ?1");
    let mut statement = c.prepare(&sql)?;
    let mut rows = statement.query([id.0])?;
    match rows.next()? {
        Some(row) => server_from_row(row),
        None => Err(StoreError::NotFound(format!("server {}", id.0))),
    }
}

fn load_servers(
    c: &Connection,
    filter: &str,
    value: Option<&str>,
) -> Result<Vec<ServerRecord>, StoreError> {
    let sql = format!("SELECT {SERVER_COLUMNS} FROM servers {filter} ORDER BY name, id");
    let mut statement = c.prepare(&sql)?;
    let mut rows = match value {
        Some(value) => statement.query([value])?,
        None => statement.query([])?,
    };
    let mut servers = Vec::new();
    while let Some(row) = rows.next()? {
        servers.push(server_from_row(row)?);
    }
    Ok(servers)
}

/// Rejects a port range that overlaps another server's.
fn check_port(c: &Connection, port: GamePort, except: Option<ServerId>) -> Result<(), StoreError> {
    for other in load_servers(c, "", None)? {
        if Some(other.id) != except && other.settings.port.overlaps(port) {
            let theirs = other.settings.port;
            return Err(StoreError::Conflict(format!(
                "ports {}–{} overlap {:?} ({}–{})",
                port.get(),
                port.query_port(),
                other.settings.name,
                theirs.get(),
                theirs.query_port()
            )));
        }
    }
    Ok(())
}

fn write_server(
    c: &Connection,
    id: Option<ServerId>,
    s: &NewServer,
) -> Result<ServerId, StoreError> {
    s.validate()?;
    check_port(c, s.port, id)?;
    let now = millis(Timestamp::now());
    let values = (
        s.slug.clone(),
        s.name.trim().to_owned(),
        i64::from(s.port.get()),
        enum_text(&s.exe)?,
        s.game_dir.to_string_lossy().into_owned(),
        enum_text(&s.desired)?,
        to_json(&s.policy)?,
        to_json(&s.announcements)?,
        to_json(&s.schedules)?,
        s.appeal_hint.clone(),
    );
    match id {
        None => {
            c.execute(
                "INSERT INTO servers (slug, name, port, exe, game_dir, desired, policy, announcements, \
                 schedules, appeal_hint, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
                params![
                    values.0, values.1, values.2, values.3, values.4, values.5, values.6, values.7,
                    values.8, values.9, now
                ],
            )?;
            Ok(ServerId(c.last_insert_rowid()))
        }
        Some(id) => {
            let changed = c.execute(
                "UPDATE servers SET slug = ?1, name = ?2, port = ?3, exe = ?4, game_dir = ?5, \
                 desired = ?6, policy = ?7, announcements = ?8, schedules = ?9, appeal_hint = ?10, \
                 updated_at = ?11 WHERE id = ?12",
                params![
                    values.0, values.1, values.2, values.3, values.4, values.5, values.6, values.7,
                    values.8, values.9, now, id.0
                ],
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("server {}", id.0)));
            }
            Ok(id)
        }
    }
}

fn split_secrets(profile: &Profile) -> (Profile, Secrets) {
    let mut rules = profile.clone();
    let secrets = Secrets {
        password: rules.password.take().map(String::from),
        admin_pass: rules.admin_pass.take().map(String::from),
    };
    (rules, secrets)
}

fn seal_secrets(
    sealer: &dyn Sealer,
    secrets: &Secrets,
) -> Result<(Option<Vec<u8>>, Option<&'static str>), StoreError> {
    if secrets.password.is_none() && secrets.admin_pass.is_none() {
        return Ok((None, None));
    }
    let plain = to_json(secrets)?;
    Ok((Some(sealer.seal(plain.as_bytes())?), Some(sealer.scheme())))
}

fn open_secrets(
    sealer: &dyn Sealer,
    sealed: Option<Vec<u8>>,
    scheme: Option<String>,
) -> Result<Secrets, StoreError> {
    let Some(sealed) = sealed else {
        return Ok(Secrets::default());
    };
    let scheme = scheme.unwrap_or_default();
    if scheme != sealer.scheme() {
        return Err(StoreError::Corrupt(format!(
            "passwords were sealed with {scheme:?} but this hd2sm uses {:?}",
            sealer.scheme()
        )));
    }
    let plain = sealer.open(&sealed)?;
    let text = String::from_utf8(plain).map_err(|e| StoreError::Corrupt(e.to_string()))?;
    from_json(&text)
}

fn password(text: Option<String>) -> Result<Option<Password>, StoreError> {
    text.map(|t| Password::new(t).map_err(|e| StoreError::Corrupt(format!("stored password: {e}"))))
        .transpose()
}

const PROFILE_COLUMNS: &str =
    "id, server_id, rules, secrets, secrets_scheme, created_at, updated_at";

fn profile_from_row(row: &Row<'_>, sealer: &dyn Sealer) -> Result<ProfileRecord, StoreError> {
    let mut profile: Profile = from_json(&row.get::<_, String>(2)?)?;
    let secrets = open_secrets(sealer, row.get(3)?, row.get(4)?)?;
    profile.password = password(secrets.password)?;
    profile.admin_pass = password(secrets.admin_pass)?;
    Ok(ProfileRecord {
        id: ProfileId(row.get(0)?),
        server: ServerId(row.get(1)?),
        profile,
        created_at: timestamp(row.get(5)?)?,
        updated_at: timestamp(row.get(6)?)?,
    })
}

fn load_profile(
    c: &Connection,
    sealer: &dyn Sealer,
    id: ProfileId,
) -> Result<ProfileRecord, StoreError> {
    let sql = format!("SELECT {PROFILE_COLUMNS} FROM profiles WHERE id = ?1");
    let mut statement = c.prepare(&sql)?;
    let mut rows = statement.query([id.0])?;
    match rows.next()? {
        Some(row) => profile_from_row(row, sealer),
        None => Err(StoreError::NotFound(format!("profile {}", id.0))),
    }
}

/// Refuses a LAN profile as a server's active one while another server's active profile is LAN: a LAN server
/// hosts on a fixed port, so only one can run on a computer.
fn check_one_lan(c: &Connection, server: ServerId, rules_json: &str) -> Result<(), StoreError> {
    let lan: Option<String> = c
        .query_row("SELECT json_extract(?1, '$.domain')", [rules_json], |row| {
            row.get(0)
        })
        .optional()?
        .flatten();
    if lan.as_deref() != Some("local") {
        return Ok(());
    }
    let other: Option<String> = c
        .query_row(
            "SELECT s.slug FROM servers s JOIN profiles p ON p.id = s.active_profile_id \
             WHERE s.id != ?1 AND json_extract(p.rules, '$.domain') = 'local' LIMIT 1",
            [server.0],
            |row| row.get(0),
        )
        .optional()?;
    match other {
        Some(slug) => Err(StoreError::Conflict(format!(
            "{slug} already runs a LAN (domain local) profile; only one LAN server can run on a computer, \
             as it hosts on the fixed port 31567"
        ))),
        None => Ok(()),
    }
}

fn write_profile(
    c: &Connection,
    sealer: &dyn Sealer,
    server: ServerId,
    id: Option<ProfileId>,
    profile: &Profile,
) -> Result<ProfileId, StoreError> {
    let name = profile.name.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX {
        return Err(StoreError::Invalid(format!(
            "the profile name must be 1–{NAME_MAX} characters"
        )));
    }
    let (rules, secrets) = split_secrets(profile);
    let (sealed, scheme) = seal_secrets(sealer, &secrets)?;
    let rules = to_json(&rules)?;
    if let Some(id) = id {
        let active: Option<i64> = c
            .query_row(
                "SELECT id FROM servers WHERE id = ?1 AND active_profile_id = ?2",
                [server.0, id.0],
                |row| row.get(0),
            )
            .optional()?;
        if active.is_some() {
            check_one_lan(c, server, &rules)?;
        }
    }
    let now = millis(Timestamp::now());
    match id {
        None => {
            c.execute(
                "INSERT INTO profiles (server_id, name, rules, secrets, secrets_scheme, created_at, \
                 updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![server.0, name, rules, sealed, scheme, now],
            )?;
            Ok(ProfileId(c.last_insert_rowid()))
        }
        Some(id) => {
            let changed = c.execute(
                "UPDATE profiles SET name = ?1, rules = ?2, secrets = ?3, secrets_scheme = ?4, \
                 updated_at = ?5 WHERE id = ?6 AND server_id = ?7",
                params![name, rules, sealed, scheme, now, id.0, server.0],
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("profile {}", id.0)));
            }
            Ok(id)
        }
    }
}

impl Store {
    pub async fn create_server(&self, server: NewServer) -> Result<ServerRecord, StoreError> {
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            let id = write_server(&transaction, None, &server)?;
            let record = load_server(&transaction, id)?;
            transaction.commit()?;
            Ok(record)
        })
        .await
    }

    pub async fn update_server(
        &self,
        id: ServerId,
        server: NewServer,
    ) -> Result<ServerRecord, StoreError> {
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            write_server(&transaction, Some(id), &server)?;
            let record = load_server(&transaction, id)?;
            transaction.commit()?;
            Ok(record)
        })
        .await
    }

    pub async fn server(&self, id: ServerId) -> Result<ServerRecord, StoreError> {
        self.run(move |c, _| load_server(c, id)).await
    }

    pub async fn server_by_slug(&self, slug: String) -> Result<ServerRecord, StoreError> {
        self.run(move |c, _| {
            load_servers(c, "WHERE slug = ?1", Some(&slug))?
                .pop()
                .ok_or_else(|| StoreError::NotFound(format!("server {slug:?}")))
        })
        .await
    }

    /// The servers whose active profile is a LAN (`domain local`) one: at most one.
    pub async fn lan_servers(&self) -> Result<Vec<ServerId>, StoreError> {
        self.run(|c, _| {
            let mut statement = c.prepare(
                "SELECT s.id FROM servers s JOIN profiles p ON p.id = s.active_profile_id \
                 WHERE json_extract(p.rules, '$.domain') = 'local'",
            )?;
            let ids = statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<i64>, _>>()?;
            Ok(ids.into_iter().map(ServerId).collect())
        })
        .await
    }

    /// The servers whose active profile turns on the LAN relay. Only one relay runs per host (they share
    /// the fixed LAN ports), but more than one profile may ask for it.
    pub async fn relay_servers(&self) -> Result<Vec<ServerId>, StoreError> {
        self.run(|c, _| {
            let mut statement = c.prepare(
                "SELECT s.id FROM servers s JOIN profiles p ON p.id = s.active_profile_id \
                 WHERE json_extract(p.rules, '$.lan_relay') = 1",
            )?;
            let ids = statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<i64>, _>>()?;
            Ok(ids.into_iter().map(ServerId).collect())
        })
        .await
    }

    /// Every server, by name.
    pub async fn servers(&self) -> Result<Vec<ServerRecord>, StoreError> {
        self.run(|c, _| load_servers(c, "", None)).await
    }

    pub async fn set_desired(&self, id: ServerId, desired: DesiredState) -> Result<(), StoreError> {
        self.run(move |c, _| {
            let changed = c.execute(
                "UPDATE servers SET desired = ?1, updated_at = ?2 WHERE id = ?3",
                params![enum_text(&desired)?, millis(Timestamp::now()), id.0],
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("server {}", id.0)));
            }
            Ok(())
        })
        .await
    }

    /// Deletes a server with its profiles, process record, events and server bans.
    pub async fn delete_server(&self, id: ServerId) -> Result<(), StoreError> {
        self.run(move |c, _| {
            if c.execute("DELETE FROM servers WHERE id = ?1", [id.0])? == 0 {
                return Err(StoreError::NotFound(format!("server {}", id.0)));
            }
            // Ids can be given out again: a new server must not inherit this one's history.
            c.execute(
                "DELETE FROM metrics WHERE series = ?1",
                [format!("server:{}", id.0)],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn create_profile(
        &self,
        server: ServerId,
        profile: Profile,
    ) -> Result<ProfileRecord, StoreError> {
        self.run(move |c, sealer| {
            let transaction = c.transaction()?;
            load_server(&transaction, server)?;
            let id = write_profile(&transaction, sealer, server, None, &profile)?;
            let record = load_profile(&transaction, sealer, id)?;
            transaction.commit()?;
            Ok(record)
        })
        .await
    }

    pub async fn update_profile(
        &self,
        id: ProfileId,
        profile: Profile,
    ) -> Result<ProfileRecord, StoreError> {
        self.run(move |c, sealer| {
            let transaction = c.transaction()?;
            let server = load_profile(&transaction, sealer, id)?.server;
            write_profile(&transaction, sealer, server, Some(id), &profile)?;
            let record = load_profile(&transaction, sealer, id)?;
            transaction.commit()?;
            Ok(record)
        })
        .await
    }

    pub async fn profile(&self, id: ProfileId) -> Result<ProfileRecord, StoreError> {
        self.run(move |c, sealer| load_profile(c, sealer, id)).await
    }

    /// A server's profiles, by name.
    pub async fn profiles(&self, server: ServerId) -> Result<Vec<ProfileRecord>, StoreError> {
        self.run(move |c, sealer| {
            let sql = format!(
                "SELECT {PROFILE_COLUMNS} FROM profiles WHERE server_id = ?1 ORDER BY name, id"
            );
            let mut statement = c.prepare(&sql)?;
            let mut rows = statement.query([server.0])?;
            let mut profiles = Vec::new();
            while let Some(row) = rows.next()? {
                profiles.push(profile_from_row(row, sealer)?);
            }
            Ok(profiles)
        })
        .await
    }

    /// Deletes a profile that is not the server's active one.
    pub async fn delete_profile(&self, id: ProfileId) -> Result<(), StoreError> {
        self.run(move |c, _| {
            let active: Option<i64> = c
                .query_row(
                    "SELECT id FROM servers WHERE active_profile_id = ?1",
                    [id.0],
                    |row| row.get(0),
                )
                .optional()?;
            if active.is_some() {
                return Err(StoreError::Conflict(
                    "the active profile cannot be deleted; activate another one first".into(),
                ));
            }
            if c.execute("DELETE FROM profiles WHERE id = ?1", [id.0])? == 0 {
                return Err(StoreError::NotFound(format!("profile {}", id.0)));
            }
            Ok(())
        })
        .await
    }

    pub async fn set_active_profile(
        &self,
        server: ServerId,
        profile: ProfileId,
    ) -> Result<(), StoreError> {
        self.run(move |c, _| {
            let owner: Option<i64> = c
                .query_row(
                    "SELECT server_id FROM profiles WHERE id = ?1",
                    [profile.0],
                    |row| row.get(0),
                )
                .optional()?;
            match owner {
                None => return Err(StoreError::NotFound(format!("profile {}", profile.0))),
                Some(owner) if owner != server.0 => {
                    return Err(StoreError::Invalid(
                        "the profile belongs to another server".into(),
                    ));
                }
                Some(_) => {}
            }
            let rules: String = c.query_row(
                "SELECT rules FROM profiles WHERE id = ?1",
                [profile.0],
                |row| row.get(0),
            )?;
            check_one_lan(c, server, &rules)?;
            c.execute(
                "UPDATE servers SET active_profile_id = ?1, updated_at = ?2 WHERE id = ?3",
                params![profile.0, millis(Timestamp::now()), server.0],
            )?;
            Ok(())
        })
        .await
    }

    /// What the supervisor runs: the server's settings with its active profile.
    pub async fn server_spec(&self, id: ServerId) -> Result<ServerSpec, StoreError> {
        self.run(move |c, sealer| {
            let server = load_server(c, id)?;
            let profile_id = server.active_profile.ok_or_else(|| {
                StoreError::Invalid(format!(
                    "server {:?} has no active profile",
                    server.settings.name
                ))
            })?;
            let profile = load_profile(c, sealer, profile_id)?.profile;
            let whitelist = crate::whitelist::load_whitelist(c, id)?;
            let maintenance = crate::maintenance::load_maintenance(c, id)?
                .with(&crate::maintenance::load_global_maintenance(c)?);
            let s = server.settings;
            Ok(ServerSpec {
                id,
                name: s.name,
                port: s.port,
                exe: s.exe,
                game_dir: s.game_dir,
                profile,
                desired: s.desired,
                policy: s.policy,
                announcements: s.announcements,
                schedules: s.schedules,
                appeal_hint: s.appeal_hint,
                whitelist,
                maintenance,
            })
        })
        .await
    }

    /// Remembers the server's running process, to take it over after hd2sm restarts.
    pub async fn save_process(
        &self,
        server: ServerId,
        record: ProcessRecord,
    ) -> Result<(), StoreError> {
        self.run(move |c, _| {
            c.execute(
                "INSERT INTO process_records (server_id, pid, creation_time, exe_path, recorded_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT (server_id) DO UPDATE SET pid = excluded.pid, \
                 creation_time = excluded.creation_time, exe_path = excluded.exe_path, \
                 recorded_at = excluded.recorded_at",
                params![
                    server.0,
                    i64::from(record.pid),
                    i64::try_from(record.creation_time)
                        .map_err(|_| StoreError::Invalid("creation time out of range".into()))?,
                    record.exe_path.to_string_lossy().into_owned(),
                    millis(Timestamp::now())
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn process(&self, server: ServerId) -> Result<Option<ProcessRecord>, StoreError> {
        self.run(move |c, _| {
            c.query_row(
                "SELECT pid, creation_time, exe_path FROM process_records WHERE server_id = ?1",
                [server.0],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
            .map(|(pid, creation_time, exe_path)| {
                Ok(ProcessRecord {
                    pid: u32::try_from(pid).map_err(|_| StoreError::Corrupt("bad pid".into()))?,
                    creation_time: u64::try_from(creation_time)
                        .map_err(|_| StoreError::Corrupt("bad creation time".into()))?,
                    exe_path: PathBuf::from(exe_path),
                })
            })
            .transpose()
        })
        .await
    }

    pub async fn clear_process(&self, server: ServerId) -> Result<(), StoreError> {
        self.run(move |c, _| {
            c.execute(
                "DELETE FROM process_records WHERE server_id = ?1",
                [server.0],
            )?;
            Ok(())
        })
        .await
    }
}
