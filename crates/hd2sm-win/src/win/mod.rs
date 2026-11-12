//! The Win32 implementation of the host interface. Every `unsafe` block says why it is sound.

mod console;
mod dpapi;
mod memory;
mod metrics;
mod process;
pub(crate) mod system;
mod util;
mod window;

pub use console::WinConsole;
pub use dpapi::DpapiSealer;
pub use process::{WinHost, WinProcess};
