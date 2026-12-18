//! Picks the backend for each process by the server's executable (`docs/09-server-backends.md`).
//!
//! - An **official build** hd2sm knows by its hash gets the [`LegacyBackend`]: nothing changes for it.
//! - **Any other build** is tried as a server that can be managed: it is launched with the management
//!   switches and asked over the management protocol ([`NativeBackend`]).
//! - A build that was tried and is not one: if no management server answers while the status query shows
//!   the server hosting, it is an official build hd2sm has no profile for (a patched exe, say). It is then
//!   managed through the legacy backend, with one warning, and launched without the switches from then on.
//!
//! Once a management server has answered for a process (even with a refusal), the choice stands until
//! that process is gone.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use hd2sm_core::host::{Build, DsProcess, LaunchRequest};
use hd2sm_query::{QueryResult, ServerStatus};
use tokio::task::spawn_blocking;

use super::{
    BackendEvent, Capabilities, LegacyBackend, NativeBackend, PlayerRead, SendError, ServerBackend,
    ServerCommand, Target,
};
use crate::probe::StatusProbe;

/// Says what an executable is. May read the file (it runs on the blocking pool).
pub type BuildCheck = Arc<dyn Fn(&Path) -> Build + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// No process, or one whose executable has not been looked at yet (taken over).
    Undecided,
    Legacy,
    /// `confirmed`: a management server has answered for this process.
    Native {
        confirmed: bool,
    },
}

/// The legacy or the native backend, whichever the server's executable calls for.
pub struct AutoBackend<P, Q> {
    legacy: LegacyBackend<P, Q>,
    native: NativeBackend,
    check: BuildCheck,
    mode: Mode,
    /// The executable of a process taken over, to be looked at before it is first talked to.
    unchecked_exe: Option<PathBuf>,
    /// What identifies the build of the process (`None`: an official one, or not looked at).
    build: Option<String>,
    /// An unknown build that turned out not to be a server that can be managed.
    not_native: Option<String>,
    warnings: Vec<String>,
}

impl<P, Q> AutoBackend<P, Q> {
    pub fn new(legacy: LegacyBackend<P, Q>, native: NativeBackend, check: BuildCheck) -> Self {
        Self {
            legacy,
            native,
            check,
            mode: Mode::Undecided,
            unchecked_exe: None,
            build: None,
            not_native: None,
            warnings: Vec::new(),
        }
    }

    /// The mode for a build, by what is known of it.
    fn mode_for(&mut self, build: Build) -> Mode {
        match build {
            Build::Official => {
                self.build = None;
                Mode::Legacy
            }
            Build::Unknown(id) => {
                let mode = if self.not_native.as_ref() == Some(&id) {
                    Mode::Legacy
                } else {
                    Mode::Native { confirmed: false }
                };
                self.build = Some(id);
                mode
            }
        }
    }

    /// Looks at an executable on the blocking pool. The future does not borrow the backend.
    fn check(&self, exe: PathBuf) -> impl Future<Output = Build> + Send + 'static {
        let check = self.check.clone();
        async move {
            // A check that fails to run says nothing: as before, the official server is assumed.
            spawn_blocking(move || check(&exe))
                .await
                .unwrap_or(Build::Official)
        }
    }

    /// Looks at the executable of a process taken over, if that is still to do.
    async fn decide(&mut self) {
        if self.mode == Mode::Undecided
            && let Some(exe) = self.unchecked_exe.take()
        {
            let build = self.check(exe).await;
            self.mode = self.mode_for(build);
        }
    }

    /// Whether the native backend's last call showed a management server: from then on the process is
    /// a native server's.
    fn confirm(&mut self) -> bool {
        let answered = self.native.answered();
        if answered {
            self.mode = Mode::Native { confirmed: true };
        }
        answered
    }

    /// The build is not a server that can be managed: the legacy backend from now on.
    fn give_up_on_native(&mut self) {
        self.mode = Mode::Legacy;
        self.not_native = self.build.clone();
        self.warnings.push(
            "this server build is not one hd2sm knows, and it does not answer management requests: \
             managing it as an official server, through its console window and the status query"
                .to_owned(),
        );
    }
}

impl<P: DsProcess, Q: StatusProbe> ServerBackend<P> for AutoBackend<P, Q> {
    fn capabilities(&self) -> Capabilities {
        match self.mode {
            Mode::Native { .. } => ServerBackend::<P>::capabilities(&self.native),
            Mode::Legacy | Mode::Undecided => self.legacy.capabilities(),
        }
    }

    async fn prepare_launch(
        &mut self,
        target: Target,
        request: &mut LaunchRequest,
    ) -> Result<(), String> {
        self.unchecked_exe = None;
        let build = self.check(request.exe_path()).await;
        self.mode = self.mode_for(build);
        match self.mode {
            Mode::Native { .. } => {
                ServerBackend::<P>::prepare_launch(&mut self.native, target, request).await
            }
            Mode::Legacy | Mode::Undecided => self.legacy.prepare_launch(target, request).await,
        }
    }

    fn attach(&mut self, process: Arc<Mutex<P>>, game_dir: &Path, target: Target) {
        if self.mode == Mode::Undecided {
            let exe = process
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .record()
                .exe_path
                .clone();
            self.unchecked_exe = Some(exe);
        }
        self.legacy.attach(process.clone(), game_dir, target);
        self.native.attach(process, game_dir, target);
    }

    fn detach(&mut self) {
        self.legacy.detach();
        ServerBackend::<P>::detach(&mut self.native);
        self.mode = Mode::Undecided;
        self.unchecked_exe = None;
    }

    async fn status(&mut self, target: Target) -> Result<Option<QueryResult>, String> {
        self.decide().await;
        match self.mode {
            // Without a process: a status taken on demand, by the status query.
            Mode::Legacy | Mode::Undecided => self.legacy.status(target).await,
            Mode::Native { confirmed: true } => {
                ServerBackend::<P>::status(&mut self.native, target).await
            }
            Mode::Native { confirmed: false } => {
                let asked = ServerBackend::<P>::status(&mut self.native, target).await;
                if self.confirm() {
                    return asked;
                }
                // No management server answered. Is the server up all the same?
                let Ok(hosting) = self.legacy.status(target).await else {
                    return asked;
                };
                // It is. Once more, in case its management side came up in between.
                let again = ServerBackend::<P>::status(&mut self.native, target).await;
                if self.confirm() {
                    return again;
                }
                self.give_up_on_native();
                Ok(hosting)
            }
        }
    }

    async fn players(&mut self, status: Option<&ServerStatus>) -> PlayerRead {
        self.decide().await;
        match self.mode {
            Mode::Native { .. } => ServerBackend::<P>::players(&mut self.native, status).await,
            Mode::Legacy | Mode::Undecided => self.legacy.players(status).await,
        }
    }

    async fn send(&mut self, command: ServerCommand) -> Result<(), SendError> {
        self.decide().await;
        match self.mode {
            Mode::Legacy | Mode::Undecided => self.legacy.send(command).await,
            Mode::Native { confirmed: true } => {
                ServerBackend::<P>::send(&mut self.native, command).await
            }
            Mode::Native { confirmed: false } => {
                let sent = ServerBackend::<P>::send(&mut self.native, command.clone()).await;
                if self.confirm() || sent != Err(SendError::Unreachable) {
                    return sent;
                }
                // Not known to be a native server yet (a `quit` while it starts, say): it may be
                // an official build after all, which takes the command at its console.
                self.legacy.send(command).await
            }
        }
    }

    fn take_events(&mut self) -> Vec<BackendEvent> {
        match self.mode {
            Mode::Native { .. } => ServerBackend::<P>::take_events(&mut self.native),
            Mode::Legacy | Mode::Undecided => Vec::new(),
        }
    }

    fn take_warnings(&mut self) -> Vec<String> {
        let mut warnings = std::mem::take(&mut self.warnings);
        warnings.extend(self.legacy.take_warnings());
        warnings.extend(ServerBackend::<P>::take_warnings(&mut self.native));
        warnings
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use hd2sm_core::host::DsHost;
    use hd2sm_core::management::{ARG_LISTEN, TOKEN_FILE};
    use hd2sm_core::model::{ExeKind, GamePort};
    use hd2sm_query::QueryError;
    use hd2sm_win::mock::{MockHost, MockProcess};

    use super::*;
    use crate::backend::NativeConfig;
    use crate::backend::native::tests::{StandIn, target};

    /// A status query that answers like a hosting server, or not at all.
    struct Probe(bool);

    impl StatusProbe for Probe {
        async fn query(&mut self, _port: GamePort) -> Result<QueryResult, QueryError> {
            if !self.0 {
                return Err(QueryError::Unreachable);
            }
            Ok(QueryResult {
                status: ServerStatus {
                    hostname: "Query".into(),
                    version: "1.1".into(),
                    map: "Alps3".into(),
                    game_type: "objectives".into(),
                    ..ServerStatus::default()
                },
                rtt: Duration::from_millis(1),
            })
        }
    }

    type Auto = AutoBackend<MockProcess, Probe>;

    fn auto(query_answers: bool, native: NativeConfig, build: Build) -> Auto {
        AutoBackend::new(
            LegacyBackend::new(Probe(query_answers)),
            NativeBackend::new(native),
            Arc::new(move |_| build.clone()),
        )
    }

    fn unknown() -> Build {
        Build::Unknown("abc123".into())
    }

    /// Nothing listens here.
    fn closed() -> NativeConfig {
        NativeConfig {
            port: Some(1),
            timeout: Duration::from_millis(300),
            ..NativeConfig::local()
        }
    }

    fn request(dir: &Path) -> LaunchRequest {
        LaunchRequest::with_start_script(dir.to_path_buf(), ExeKind::SabreSquadron, "Test")
    }

    /// Launches on the mock host as the actor does: prepare, launch, attach.
    async fn launch(backend: &mut Auto, host: &MockHost, dir: &Path) -> LaunchRequest {
        let mut request = request(dir);
        backend
            .prepare_launch(target(), &mut request)
            .await
            .unwrap();
        let process = host.launch(&request).unwrap();
        backend.attach(Arc::new(Mutex::new(process)), dir, target());
        request
    }

    #[tokio::test]
    async fn an_official_build_is_managed_as_before() {
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::new();
        let mut backend = auto(true, closed(), Build::Official);
        let request = launch(&mut backend, &host, dir.path()).await;
        assert_eq!(
            request.args.len(),
            3,
            "only the start script: {:?}",
            request.args
        );
        assert!(!dir.path().join(TOKEN_FILE).exists());
        let status = backend.status(target()).await.unwrap().unwrap();
        assert_eq!(status.status.hostname, "Query");
        assert_eq!(
            backend.capabilities(),
            LegacyBackend::<MockProcess, Probe>::CAPABILITIES
        );
        backend.send(ServerCommand::NextMap).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(host.server(host.pids()[0]).unwrap().typed, ["nextmap"]);
        assert!(backend.take_warnings().is_empty());
    }

    #[tokio::test]
    async fn an_unknown_build_that_answers_is_a_native_server() {
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::new();
        // The status query answers too, as a native server's does: the management side wins.
        let mut backend = auto(true, NativeConfig::local(), unknown());
        let mut request = request(dir.path());
        backend
            .prepare_launch(target(), &mut request)
            .await
            .unwrap();
        assert!(
            request.args.iter().any(|a| a == ARG_LISTEN),
            "{:?}",
            request.args
        );
        let token = std::fs::read_to_string(dir.path().join(TOKEN_FILE)).unwrap();
        let server = StandIn::start(token.trim()).await;
        backend.native = NativeBackend::new(server.config());
        let process = host.launch(&request).unwrap();
        backend.attach(Arc::new(Mutex::new(process)), dir.path(), target());

        let status = backend.status(target()).await.unwrap().unwrap();
        assert_eq!(status.status.hostname, "Stand-in");
        assert_eq!(backend.mode, Mode::Native { confirmed: true });
        assert!(backend.capabilities().structured_commands);
        backend.send(ServerCommand::NextMap).await.unwrap();
        assert!(server.calls().contains(&"map.next".to_owned()));
        assert!(host.server(host.pids()[0]).unwrap().typed.is_empty());
        assert!(backend.take_warnings().is_empty());

        // A refusal is an answer too: a native server with another token is not taken for an
        // official one.
        backend.detach();
        server.with(|w| w.token = "ffffffffffffffffffffffffffffffff".into());
        let process = host.launch(&request).unwrap();
        backend.attach(Arc::new(Mutex::new(process)), dir.path(), target());
        let error = backend.status(target()).await.unwrap_err();
        assert!(error.contains("unauthorized"), "{error}");
        assert_eq!(backend.mode, Mode::Native { confirmed: true });
    }

    #[tokio::test]
    async fn an_unknown_build_that_does_not_answer_is_managed_as_official() {
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::new();
        let mut backend = auto(true, closed(), unknown());
        let request = launch(&mut backend, &host, dir.path()).await;
        assert!(
            request.args.iter().any(|a| a == ARG_LISTEN),
            "tried as native"
        );

        let status = backend.status(target()).await.unwrap().unwrap();
        assert_eq!(status.status.hostname, "Query", "the status query's answer");
        assert_eq!(backend.mode, Mode::Legacy);
        let warnings = backend.take_warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("does not answer management requests"));
        backend.send(ServerCommand::NextMap).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(host.server(host.pids()[0]).unwrap().typed, ["nextmap"]);

        // The next launch of the same build does not try again.
        backend.detach();
        let again = launch(&mut backend, &host, dir.path()).await;
        assert_eq!(again.args.len(), 3, "{:?}", again.args);
        assert_eq!(backend.mode, Mode::Legacy);
        backend.status(target()).await.unwrap();
        assert!(backend.take_warnings().is_empty(), "warned once");
    }

    #[tokio::test]
    async fn an_unknown_build_that_is_not_up_yet_stays_undecided() {
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::new();
        let mut backend = auto(false, closed(), unknown());
        launch(&mut backend, &host, dir.path()).await;
        assert!(backend.status(target()).await.is_err());
        assert_eq!(backend.mode, Mode::Native { confirmed: false });
        assert!(backend.take_warnings().is_empty());
        // A `quit` while it starts reaches an official build's console.
        backend.send(ServerCommand::Quit).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(host.server(host.pids()[0]).unwrap().typed, ["quit"]);
    }

    #[tokio::test]
    async fn a_process_taken_over_is_looked_at_before_it_is_talked_to() {
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::new();
        let process = host.launch(&request(dir.path())).unwrap();
        let mut backend = auto(true, closed(), Build::Official);
        backend.attach(Arc::new(Mutex::new(process)), dir.path(), target());
        assert_eq!(backend.mode, Mode::Undecided);
        backend.send(ServerCommand::Quit).await.unwrap();
        assert_eq!(backend.mode, Mode::Legacy);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(host.server(host.pids()[0]).unwrap().typed, ["quit"]);
    }
}
