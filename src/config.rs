use std::fs;

use serde_json::json;

use crate::storage::{atomic_write, json_bytes, read_json};
use crate::{Repository, Result, SyncError};

pub const CONFIG_FILE: &str = "opencode-sync.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupConfig {
    pub remote: Option<String>,
}

impl BackupConfig {
    pub fn load(repo: &Repository) -> Result<Self> {
        let path = repo.root().join(CONFIG_FILE);
        if !path.exists() {
            return Err(SyncError::new(
                "Backup not configured. Run init with --repo pointing to a separate backup folder.",
            ));
        }
        if fs::symlink_metadata(&path)?.file_type().is_symlink() {
            return Err(SyncError::new(
                "Backup configuration must not be a symlink.",
            ));
        }
        let value = read_json(&path)?;
        if value["format"].as_str() != Some("opencode-sync-config")
            || value["version"].as_u64() != Some(1)
        {
            return Err(SyncError::new(
                "Invalid or incompatible backup configuration.",
            ));
        }
        let remote = match value.get("remote") {
            Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(remote))
                if value["private_backup_acknowledged"].as_bool() == Some(true) =>
            {
                validate_remote(remote)?;
                Some(remote.clone())
            }
            _ => {
                return Err(SyncError::new(
                    "Invalid backup destination or privacy acknowledgement.",
                ));
            }
        };
        Ok(Self { remote })
    }

    pub(crate) fn save(&self, repo: &Repository) -> Result<()> {
        if let Some(remote) = &self.remote {
            validate_remote(remote)?;
        }
        let path = repo.root().join(CONFIG_FILE);
        if let Ok(metadata) = fs::symlink_metadata(&path)
            && metadata.file_type().is_symlink()
        {
            return Err(SyncError::new(
                "Backup configuration must not be a symlink.",
            ));
        }
        atomic_write(
            &path,
            &json_bytes(&json!({
                "format": "opencode-sync-config",
                "version": 1,
                "remote": self.remote,
                "private_backup_acknowledged": self.remote.is_some(),
            }))?,
        )
    }
}

pub(crate) fn ensure_backup_folder(repo: &Repository) -> Result<()> {
    if repo.root().join("Cargo.toml").exists() || repo.root().join("src").exists() {
        return Err(SyncError::new(
            "Refusing to back up sessions into a source checkout. Choose a separate private backup folder with --repo.",
        ));
    }
    Ok(())
}

pub(crate) fn validate_remote(remote: &str) -> Result<()> {
    let invalid = || {
        SyncError::new(
            "Use a credential-free HTTPS or SSH Git URL (no passwords, tokens, query strings, or local paths).",
        )
    };
    if remote.is_empty()
        || !remote.is_ascii()
        || remote
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        || remote.contains(['?', '#', '%', '\\'])
    {
        return Err(invalid());
    }
    let (host, path) = if let Some(rest) = remote.strip_prefix("https://") {
        rest.split_once('/').ok_or_else(invalid)?
    } else if let Some(rest) = remote.strip_prefix("ssh://git@") {
        rest.split_once('/').ok_or_else(invalid)?
    } else if let Some(rest) = remote.strip_prefix("git@") {
        rest.split_once(':').ok_or_else(invalid)?
    } else {
        return Err(invalid());
    };
    let (hostname, port) = host
        .split_once(':')
        .map_or((host, None), |(host, port)| (host, Some(port)));
    if hostname.is_empty()
        || !hostname
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        || port.is_some_and(|port| port.parse::<u16>().ok().filter(|port| *port > 0).is_none())
        || path.split('/').any(|part| {
            part.is_empty()
                || matches!(part, "." | "..")
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
    {
        return Err(invalid());
    }
    if hostname.eq_ignore_ascii_case("github.com")
        && [
            "wioui/opencode-sync-sessions",
            "wioui/claude-opencode-sync-sessions",
        ]
        .iter()
        .any(|public| path.trim_end_matches(".git").eq_ignore_ascii_case(public))
    {
        return Err(SyncError::new(
            "The public project repository is not a backup destination. Create your own private repository.",
        ));
    }
    Ok(())
}
