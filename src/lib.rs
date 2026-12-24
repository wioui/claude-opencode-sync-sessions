mod agent;
mod api;
mod claude;
mod config;
mod error;
mod git;
mod process;
mod restore;
mod storage;
mod sync;

pub use agent::{AGENT_LABEL, DEFAULT_INTERVAL_SECONDS, LaunchAgent};
pub use api::{OpenCode, SessionSource};
pub use claude::default_claude_projects_dir;
pub use config::{BackupConfig, CONFIG_FILE};
pub use error::{Result, SyncError};
pub use git::{Git, GitBackend, GitReport};
pub use process::{CommandOutput, CommandRunner, CommandSpec, ProcessRunner};
pub use restore::{RestoreAllOptions, RestoreOptions};
pub use storage::{Repository, StoredTranscript};
pub use sync::SyncOptions;

#[cfg(test)]
#[path = "../tests/unit/mod.rs"]
mod tests;
