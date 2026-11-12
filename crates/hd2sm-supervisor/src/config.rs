//! The server configuration types now live in `hd2sm-core` (the store saves them too); re-exported here so
//! supervisor users keep one import path.

pub use hd2sm_core::config::{
    AnnounceMode, Announcements, CpuRunaway, CrashLoopLimit, ServerSpec, WatchPolicy,
};
