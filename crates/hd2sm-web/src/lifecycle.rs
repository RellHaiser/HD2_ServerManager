//! Creating and deleting servers (`docs/02-plan.md` Phase 6e), shared by the admin site and the CLI.
//!
//! A server created here runs from its own instance: it is stored stopped, with its game folder where
//! the instance will be, the base install as its plan, and a first profile (its name as the session
//! name, Objectives, the base's first Objectives map); the caller then builds the instance. Deleting
//! removes a stopped server with everything stored for it (profiles, events, server bans, public
//! settings, maintenance, the plan and instance records) and its instance folder.

use std::net::UdpSocket;
use std::path::Path;

use hd2sm_core::console::{MapName, SessionName};
use hd2sm_core::instance::{BaseInstall, INSTANCE_GAME_DIR};
use hd2sm_core::maplist::parse_mpmaplist;
use hd2sm_core::model::{ExeKind, GamePort, Profile, Style};
use hd2sm_core::text::decode_cp1252;
use hd2sm_store::{NewServer, ServerRecord, Store, StoreError};
use jiff::Timestamp;

use crate::instances::{Builder, read_manifest, same_or_inside};

#[derive(Debug, thiserror::Error)]
pub enum LifecycleError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    NotFound(String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// What a new server is made of.
#[derive(Debug, Clone)]
pub struct ServerRequest {
    pub slug: String,
    pub name: String,
    pub port: u16,
    /// The base install it is built from.
    pub base: String,
    /// Which of the base's servers it runs; by default Sabre Squadron's if it is there, else the first it
    /// has.
    pub exe: Option<ExeKind>,
}

/// Which of a base's servers a new server runs (see [`ServerRequest::exe`]).
fn choose_exe(base: &BaseInstall, asked: Option<ExeKind>) -> Result<ExeKind, LifecycleError> {
    let has = |kind: &ExeKind| base.exes.iter().any(|found| found.kind == *kind);
    match asked {
        Some(kind) if !has(&kind) => {
            let files: Vec<&str> = base.exes.iter().map(|found| found.file.as_str()).collect();
            Err(LifecycleError::Invalid(format!(
                "{} has no {} (it has {})",
                base.name,
                kind.exe_file_name(),
                if files.is_empty() {
                    "no server hd2sm can run here".to_owned()
                } else {
                    files.join(", ")
                }
            )))
        }
        Some(kind) => Ok(kind),
        None => Ok(ExeKind::ALL.into_iter().find(has).unwrap_or_default()),
    }
}

/// The ports of the block that another program holds on this computer (UDP, as the server uses them).
pub fn ports_taken(port: GamePort) -> Vec<u16> {
    (port.get()..=port.query_port())
        .filter(|p| UdpSocket::bind(("0.0.0.0", *p)).is_err())
        .collect()
}

/// Refuses a port whose block another program holds.
pub fn check_host_ports(port: GamePort) -> Result<(), LifecycleError> {
    let taken = ports_taken(port);
    if taken.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = taken.iter().map(u16::to_string).collect();
    Err(LifecycleError::Conflict(format!(
        "UDP port {} is in use by another program on this computer: choose another port (each server \
         uses four in a row)",
        list.join(", ")
    )))
}

/// The first profile: the server's name as the session name (the template's when the game cannot show
/// it), Objectives, and the first Objectives map of the base's `mpmaplist.txt` (else Alps3). Also says
/// what it had to choose.
pub fn first_profile(name: &str, base: &Path) -> (Profile, Vec<String>) {
    let mut notes = Vec::new();
    let session = SessionName::new(name.trim()).unwrap_or_else(|_| {
        notes.push(format!(
            "the game cannot show {name:?} as the session name: the profile has \"My HD2 server\" until \
             you change it"
        ));
        SessionName::new("My HD2 server").unwrap_or_else(|_| unreachable!("a valid name"))
    });
    let map = std::fs::read(base.join("mpmaplist.txt"))
        .ok()
        .map(|bytes| parse_mpmaplist(&decode_cp1252(&bytes)))
        .and_then(|catalog| {
            catalog
                .maps(Style::Objectives)
                .iter()
                .find_map(|m| m.map_name().ok())
        });
    let map = map.unwrap_or_else(|| {
        notes.push(
            "the base install's mpmaplist.txt lists no Objectives map: the rotation has Alps3 until you \
             change it"
                .into(),
        );
        MapName::new("Alps3").unwrap_or_else(|_| unreachable!("a valid map name"))
    });
    (
        Profile::new("Main", session, Style::Objectives, vec![map]),
        notes,
    )
}

/// Stores a new stopped server to be built from a base install, with its plan and first profile; the
/// caller builds the instance. Undone if a later step fails. Returns the server and notes.
pub async fn create_server(
    store: &Store,
    builder: &Builder,
    request: ServerRequest,
    now: Timestamp,
) -> Result<(ServerRecord, Vec<String>), LifecycleError> {
    let port = GamePort::new(request.port).map_err(|e| LifecycleError::Invalid(e.to_string()))?;
    let base = match store.base_install(request.base.clone()).await {
        Ok(base) => base,
        Err(StoreError::NotFound(_)) => {
            return Err(LifecycleError::NotFound(format!(
                "no base install {:?} (register one with hd2sm base add)",
                request.base
            )));
        }
        Err(error) => return Err(error.into()),
    };
    let exe = choose_exe(&base, request.exe)?;
    check_host_ports(port)?;
    let game_dir = builder.instance_dir(&request.slug).join(INSTANCE_GAME_DIR);
    let record = store
        .create_server(NewServer {
            exe,
            ..NewServer::new(&request.slug, request.name.trim(), port, game_dir)
        })
        .await
        .map_err(|error| match error {
            StoreError::Conflict(text) => LifecycleError::Conflict(text),
            StoreError::Invalid(text) => LifecycleError::Invalid(text),
            other => other.into(),
        })?;
    let (profile, notes) = first_profile(&request.name, &base.path);
    let rest = async {
        store
            .set_instance_plan(record.id, base.id, Vec::new(), now)
            .await?;
        let profile = store.create_profile(record.id, profile).await?;
        store.set_active_profile(record.id, profile.id).await?;
        store.server(record.id).await
    };
    match rest.await {
        Ok(record) => Ok((record, notes)),
        Err(error) => {
            let _ = store.delete_server(record.id).await;
            Err(error.into())
        }
    }
}

/// Deletes a server the caller has checked is stopped, with its instance folder (only a folder inside
/// the instances folder whose `instance.json` names this server). The folder goes first: if a file in
/// it is open, nothing is deleted. Returns the folder deleted, if any.
pub async fn delete_server(
    store: &Store,
    builder: Option<&Builder>,
    server: &ServerRecord,
) -> Result<Option<std::path::PathBuf>, LifecycleError> {
    if server.settings.desired == hd2sm_core::model::DesiredState::Running {
        return Err(LifecycleError::Conflict(format!(
            "{} is set to run: stop it first",
            server.settings.slug
        )));
    }
    let mut removed = None;
    if let (Some(instance), Some(builder)) = (store.instance(server.id).await?, builder) {
        let dir = instance.path.clone();
        let root = std::path::absolute(builder.instances_dir())
            .unwrap_or_else(|_| builder.instances_dir().to_path_buf());
        let ours = same_or_inside(&dir, &root)
            && dir != root
            && read_manifest(&dir).is_ok_and(|m| m.server == server.settings.slug);
        if ours && dir.exists() {
            let target = dir.clone();
            tokio::task::spawn_blocking(move || hd2sm_win::instances::remove_tree(&target))
                .await
                .map_err(|e| LifecycleError::Conflict(format!("deleting the folder stopped: {e}")))?
                .map_err(|e| {
                    LifecycleError::Conflict(format!(
                        "cannot delete {}: {e}. Nothing was deleted: something has a file in it open \
                         (try again in a minute)",
                        dir.display()
                    ))
                })?;
            removed = Some(dir);
        }
    }
    store.delete_server(server.id).await?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use hd2sm_core::instance::ExeFound;

    use super::*;

    #[test]
    fn the_first_profile_takes_the_name_and_a_map_from_the_base() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mpmaplist.txt"),
            r#"<GAMESTYLE type="hd2multiplayer"><MAP name="Brest"></MAP></GAMESTYLE>"#,
        )
        .unwrap();
        let (profile, notes) = first_profile("Friday Ops", dir.path());
        assert_eq!(profile.session_name.as_str(), "Friday Ops");
        assert_eq!(profile.style, Style::Objectives);
        assert_eq!(profile.rotation.len(), 1);
        assert!(notes.is_empty(), "{notes:?}");

        let empty = tempfile::tempdir().unwrap();
        let (profile, notes) = first_profile("Friday Ops", empty.path());
        assert_eq!(profile.rotation[0].as_str(), "Alps3");
        assert_eq!(notes.len(), 1);
    }

    #[test]
    fn a_new_server_runs_what_its_base_has() {
        let base = |kinds: &[ExeKind]| BaseInstall {
            id: 1,
            name: "Vanilla".into(),
            path: "base".into(),
            exes: kinds
                .iter()
                .map(|kind| ExeFound {
                    kind: *kind,
                    file: kind.exe_file_name().into(),
                    sha256: String::new(),
                    build: None,
                })
                .collect(),
            files: 0,
            bytes: 0,
            protected: false,
            scanned_at: Timestamp::UNIX_EPOCH,
            created_at: Timestamp::UNIX_EPOCH,
        };
        use ExeKind::{Hd2, OpenHd2, SabreSquadron};
        let both = base(&[Hd2, OpenHd2, SabreSquadron]);
        assert_eq!(choose_exe(&both, None).unwrap(), SabreSquadron);
        assert_eq!(choose_exe(&both, Some(OpenHd2)).unwrap(), OpenHd2);
        assert_eq!(choose_exe(&base(&[Hd2, OpenHd2]), None).unwrap(), OpenHd2);
        assert_eq!(choose_exe(&base(&[]), None).unwrap(), SabreSquadron);
        let error = choose_exe(&base(&[SabreSquadron]), Some(Hd2)).unwrap_err();
        assert!(
            error.to_string().contains("Vanilla has no HD2DS.exe"),
            "{error}"
        );
    }

    #[test]
    fn a_port_held_by_another_program_is_refused() {
        let socket = UdpSocket::bind(("0.0.0.0", 0)).unwrap();
        let held = socket.local_addr().unwrap().port();
        let Ok(port) = GamePort::new(held.saturating_sub(1)) else {
            return;
        };
        assert!(
            ports_taken(port).contains(&held),
            "the one held here (others may be too)"
        );
        assert!(check_host_ports(port).is_err());
    }
}
