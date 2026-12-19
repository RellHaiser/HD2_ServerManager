//! The host `hd2sm run` starts and finds the game servers with: `WinHost` on Windows, `UnixHost` on Linux,
//! FreeBSD and macOS (the port's server only).
//!
//! [`NoHost`] stands in on any other system so that the rest of `run` is still built there; `run` stops
//! with an error.

use std::sync::Arc;

use hd2sm_win::ExeProfiles;

#[cfg(windows)]
pub type Host = hd2sm_win::WinHost;

#[cfg(windows)]
pub fn host(profiles: ExeProfiles) -> anyhow::Result<Arc<Host>> {
    Ok(Arc::new(hd2sm_win::WinHost::new(profiles)))
}

/// The official servers are Windows programs: the profiles' builds never run here, and a build that
/// is not one of them is tried as a server that speaks the management protocol (`AutoBackend`).
#[cfg(unix)]
pub type Host = hd2sm_unix::UnixHost;

#[cfg(unix)]
pub fn host(_profiles: ExeProfiles) -> anyhow::Result<Arc<Host>> {
    Ok(Arc::new(hd2sm_unix::UnixHost::new()))
}

#[cfg(not(any(windows, unix)))]
pub type Host = NoHost;

#[cfg(not(any(windows, unix)))]
pub fn host(_profiles: ExeProfiles) -> anyhow::Result<Arc<Host>> {
    anyhow::bail!("hd2sm run has no way to start game servers on this system")
}

/// No host: it cannot be made, so none of its methods can be called.
#[cfg(not(any(windows, unix)))]
pub enum NoHost {}

#[cfg(not(any(windows, unix)))]
mod no_host {
    use hd2sm_core::console::ConsoleLine;
    use hd2sm_core::host::{
        ConsoleSink, DsHost, DsProcess, ExitInfo, HostError, LaunchRequest, PlayerTable,
        ProcessRecord, ProcessSample,
    };

    use super::NoHost;

    impl DsHost for NoHost {
        type Process = NoHost;

        fn launch(&self, _request: &LaunchRequest) -> Result<NoHost, HostError> {
            match *self {}
        }

        fn adopt(&self, _record: &ProcessRecord) -> Result<Option<NoHost>, HostError> {
            match *self {}
        }
    }

    impl DsProcess for NoHost {
        type Console = NoHost;

        fn record(&self) -> &ProcessRecord {
            match *self {}
        }

        fn console(&mut self) -> Result<NoHost, HostError> {
            match *self {}
        }

        fn poll_exit(&mut self) -> Option<ExitInfo> {
            match *self {}
        }

        fn players(&mut self) -> Result<PlayerTable, HostError> {
            match *self {}
        }

        fn sample(&mut self) -> Result<ProcessSample, HostError> {
            match *self {}
        }

        fn window_responding(&mut self) -> Option<bool> {
            match *self {}
        }

        fn udp_ports(&mut self) -> Result<Vec<u16>, HostError> {
            match *self {}
        }

        fn coop_limit_lifted(&mut self) -> Result<bool, String> {
            match *self {}
        }

        fn cdkey_check_skipped(&mut self) -> Result<bool, String> {
            match *self {}
        }

        fn terminate(&mut self) -> Result<(), HostError> {
            match *self {}
        }
    }

    impl ConsoleSink for NoHost {
        fn type_line(&mut self, _line: &ConsoleLine) -> Result<(), HostError> {
            match *self {}
        }
    }
}
