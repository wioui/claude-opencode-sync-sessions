//! Claude Code session backups (`~/.claude/projects/**/*.jsonl`).
//!
//! Claude Code transcripts are plain JSONL files: they are copied verbatim
//! into `claude-sessions/<project>/…`, with their own index
//! (`claude-index.json`) so the existing OpenCode index format is unchanged.
//! As with OpenCode, a session deleted locally is never removed from the
//! backup.

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use flate2::{Compression, GzBuilder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::storage::{
    GITHUB_MAX_FILE_BYTES, GZIP_THRESHOLD_BYTES, atomic_write, format_timestamp, json_bytes,
    read_json, utc_now,
};
use crate::{Repository, Result, SyncError};

pub(crate) const CLAUDE_DIR: &str = "claude-sessions";
pub(crate) const CLAUDE_INDEX: &str = "claude-index.json";
const CLAUDE_FORMAT: &str = "claude-code-git-sync";

/// Claude Code `projects` folder: `$CLAUDE_CONFIG_DIR/projects`, otherwise
/// `~/.claude/projects`.
pub fn default_claude_projects_dir() -> Option<PathBuf> {
    if let Some(config) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(config).join("projects"));
    }
    dirs::home_dir().map(|home| home.join(".claude").join("projects"))
}

fn valid_segment(segment: &str) -> bool {
    (1..=255).contains(&segment.len())
        && !segment.starts_with('.')
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Session key (path relative to `projects/`, without `.gz`):
/// `<project>/<session>.jsonl` or `<project>/<session>/subagents/<agent>.jsonl`.
pub(crate) fn valid_claude_key(key: &str) -> Option<&str> {
    let parts: Vec<&str> = key.split('/').collect();
    let file_ok = |name: &str| name.strip_suffix(".jsonl").is_some_and(valid_segment);
    let ok = match parts.as_slice() {
        [project, file] => valid_segment(project) && file_ok(file),
        [project, session, "subagents", file] => {
            valid_segment(project) && valid_segment(session) && file_ok(file)
        }
        _ => false,
    };
    ok.then_some(key)
}

/// Key for a backup path `claude-sessions/<key>[.gz]`.
pub(crate) fn claude_file_key(name: &str) -> Option<&str> {
    let relative = name.strip_prefix("claude-sessions/")?;
    valid_claude_key(relative.strip_suffix(".gz").unwrap_or(relative))
}

#[derive(Default)]
pub(crate) struct ClaudeReport {
    pub scanned: usize,
    pub exported: usize,
    pub errors: Vec<String>,
}

impl Repository {
    pub(crate) fn claude_index_path(&self) -> PathBuf {
        self.root().join(CLAUDE_INDEX)
    }

    /// Path of a Claude backup file, refusing symlinks.
    pub(crate) fn claude_path(&self, relative: &str) -> Result<PathBuf> {
        if claude_file_key(relative).is_none() {
            return Err(SyncError::new("Invalid Claude transcript path."));
        }
        let mut current = self.root().to_path_buf();
        for component in Path::new(relative).components() {
            let Component::Normal(part) = component else {
                return Err(SyncError::new("Invalid Claude transcript path."));
            };
            current.push(part);
            match fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(SyncError::new(
                        "Claude transcript escapes the backup folder (symlink refused).",
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(current)
    }

    pub fn load_claude_index(&self) -> Result<Value> {
        let path = self.claude_index_path();
        let index = if path.is_file() {
            read_json(&path)?
        } else {
            json!({"format": CLAUDE_FORMAT, "version": 1, "sessions": {}})
        };
        if index.get("format").and_then(Value::as_str) != Some(CLAUDE_FORMAT)
            || index.get("version").and_then(Value::as_u64) != Some(1)
            || !index.get("sessions").is_some_and(Value::is_object)
        {
            return Err(SyncError::new(
                "claude-index.json is invalid or incompatible; it has not been overwritten.",
            ));
        }
        for (key, record) in index["sessions"].as_object().expect("validated index") {
            let file = record
                .get("file")
                .and_then(Value::as_str)
                .ok_or_else(|| SyncError::new("Invalid Claude index entry."))?;
            if valid_claude_key(key).is_none() || claude_file_key(file) != Some(key.as_str()) {
                return Err(SyncError::new(
                    "Claude index file does not match its session.",
                ));
            }
            self.claude_path(file)?;
        }
        Ok(index)
    }

    pub(crate) fn save_claude_index(&self, index: &Value) -> Result<()> {
        atomic_write(&self.claude_index_path(), &json_bytes(index)?)
    }

    /// Copies new or changed Claude Code transcripts.
    pub(crate) fn sync_claude(&self, projects: &Path, force: bool) -> Result<ClaudeReport> {
        let mut index = self.load_claude_index()?;
        let mut report = ClaudeReport::default();
        let mut live = std::collections::HashSet::new();
        let sources = if projects.is_dir() {
            collect_claude_sources(projects)?
        } else {
            Vec::new()
        };
        for (key, source) in sources {
            report.scanned += 1;
            live.insert(key.clone());
            let result: Result<bool> = (|| {
                let mut raw = Vec::new();
                fs::File::open(&source)?.read_to_end(&mut raw)?;
                let sha256 = format!("{:x}", Sha256::digest(&raw));
                let existing = index["sessions"].get(&key);
                let unchanged = existing.is_some_and(|record| {
                    record["sha256"].as_str() == Some(sha256.as_str())
                        && record["file"]
                            .as_str()
                            .and_then(|file| self.claude_path(file).ok())
                            .is_some_and(|path| path.is_file())
                });
                if unchanged && !force {
                    index["sessions"][&key]["present_locally"] = json!(true);
                    return Ok(false);
                }
                let file = self.write_claude_transcript(&key, &raw)?;
                let modified = format_timestamp(fs::metadata(&source)?.modified()?.into())?;
                index["sessions"][&key] = json!({
                    "file": file,
                    "project": key.split('/').next(),
                    "sha256": sha256,
                    "bytes": raw.len(),
                    "updated": modified,
                    "backed_up_at": utc_now(),
                    "present_locally": true,
                });
                Ok(true)
            })();
            match result {
                Ok(true) => {
                    report.exported += 1;
                    self.save_claude_index(&index)?;
                }
                Ok(false) => {}
                Err(error) if error.recoverable_export_error() => {
                    report.errors.push(format!("claude:{key}: {error}"));
                }
                Err(error) => return Err(error),
            }
        }
        for (key, record) in index["sessions"].as_object_mut().expect("validated index") {
            record["present_locally"] = json!(live.contains(key));
        }
        self.save_claude_index(&index)?;
        Ok(report)
    }

    fn write_claude_transcript(&self, key: &str, raw: &[u8]) -> Result<String> {
        let plain = format!("{CLAUDE_DIR}/{key}");
        let compressed = format!("{plain}.gz");
        let plain_path = self.claude_path(&plain)?;
        let compressed_path = self.claude_path(&compressed)?;
        let (file, obsolete) = if raw.len() >= GZIP_THRESHOLD_BYTES {
            let mut encoder = GzBuilder::new()
                .mtime(0)
                .write(Vec::new(), Compression::new(6));
            encoder.write_all(raw)?;
            let bytes = encoder.finish()?;
            if bytes.len() >= GITHUB_MAX_FILE_BYTES {
                return Err(SyncError::new(format!(
                    "Claude session {key} exceeds the GitHub 100 MiB limit, even compressed."
                )));
            }
            atomic_write(&compressed_path, &bytes)?;
            (compressed, plain_path)
        } else {
            atomic_write(&plain_path, raw)?;
            (plain, compressed_path)
        };
        if obsolete.exists() {
            fs::remove_file(obsolete)?;
        }
        Ok(file)
    }
}

/// Sorted `(key, path)` list of transcripts, without following symlinks.
fn collect_claude_sources(projects: &Path) -> Result<Vec<(String, PathBuf)>> {
    fn entries(directory: &Path) -> Result<Vec<fs::DirEntry>> {
        let mut entries = fs::read_dir(directory)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(fs::DirEntry::file_name);
        Ok(entries)
    }
    let mut found = Vec::new();
    for project in entries(projects)? {
        if !project.file_type()?.is_dir() {
            continue;
        }
        let project_name = project.file_name().to_string_lossy().into_owned();
        for entry in entries(&project.path())? {
            let kind = entry.file_type()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_file() {
                let key = format!("{project_name}/{name}");
                if valid_claude_key(&key).is_some() {
                    found.push((key, entry.path()));
                }
            } else if kind.is_dir() {
                let subagents = entry.path().join("subagents");
                if !fs::symlink_metadata(&subagents).is_ok_and(|meta| meta.is_dir()) {
                    continue;
                }
                for agent in entries(&subagents)? {
                    if !agent.file_type()?.is_file() {
                        continue;
                    }
                    let key = format!(
                        "{project_name}/{name}/subagents/{}",
                        agent.file_name().to_string_lossy()
                    );
                    if valid_claude_key(&key).is_some() {
                        found.push((key, agent.path()));
                    }
                }
            }
        }
    }
    Ok(found)
}
