use std::collections::HashSet;
use std::path::Path;

use serde_json::{Value, json};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use crate::storage::{info_id, session_meta, utc_now};
use crate::{GitBackend, Repository, Result, SessionSource};

#[derive(Clone, Copy, Debug)]
pub struct SyncOptions {
    pub force: bool,
    pub push: bool,
    pub scheduled: bool,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            force: false,
            push: true,
            scheduled: false,
        }
    }
}

impl Repository {
    pub fn sync(
        &self,
        source: &impl SessionSource,
        git: &impl GitBackend,
        options: SyncOptions,
    ) -> Result<Value> {
        self.sync_with_claude(source, git, options, None)
    }

    /// Like `sync`, and also backs up the Claude Code sessions found in
    /// `claude_projects` (`~/.claude/projects`) when it is given.
    pub fn sync_with_claude(
        &self,
        source: &impl SessionSource,
        git: &impl GitBackend,
        options: SyncOptions,
        claude_projects: Option<&Path>,
    ) -> Result<Value> {
        let _lock = self.lock()?;
        if options.scheduled
            && let Some(last_success) = self.load_state()?["last_success_at"].as_str()
            && same_utc_day(last_success, OffsetDateTime::now_utc())?
        {
            return Ok(
                json!({"skipped": true, "reason": "A complete remote backup already succeeded today (UTC)."}),
            );
        }
        git.prepare(self, options.push)?;
        self.save_state(json!({"last_attempt_at": utc_now(), "phase": "export"}))?;
        let result = self.sync_inner(source, git, options, claude_projects);
        if let Err(error) = &result {
            let _ = self.save_state(json!({"phase": "error", "last_error": error.to_string(), "last_error_at": utc_now()}));
        }
        result
    }

    fn sync_inner(
        &self,
        source: &impl SessionSource,
        git: &impl GitBackend,
        options: SyncOptions,
        claude_projects: Option<&Path>,
    ) -> Result<Value> {
        let mut index = self.load_index()?;
        let live_sessions = source.list_sessions()?;
        let mut live_ids = HashSet::new();
        let mut exported = 0;
        let mut errors = Vec::new();
        self.save_index(&index)?;

        for (position, info) in live_sessions.iter().enumerate() {
            let sid = info_id(info)?;
            live_ids.insert(sid.to_owned());
            let existing = index["sessions"].get(sid);
            if !options.force && !self.needs_export(info, existing)? {
                index["sessions"][sid]["present_locally"] = json!(true);
            } else {
                let export: Result<Value> = (|| {
                    let transcript = source.export_session(sid)?;
                    let mut record = session_meta(&transcript["info"])?;
                    let stored = self.write_transcript(sid, &transcript)?;
                    record.extend(json!({
                        "present_locally": true, "file": stored.file,
                        "sha256": stored.sha256, "bytes": stored.bytes, "backed_up_at": utc_now(),
                    }).as_object().expect("objet JSON").clone());
                    Ok(Value::Object(record))
                })();
                match export {
                    Ok(record) => {
                        index["sessions"][sid] = record;
                        exported += 1;
                        self.save_index(&index)?;
                    }
                    Err(error) if error.recoverable_export_error() => {
                        errors.push(format!("{sid}: {error}"))
                    }
                    Err(error) => return Err(error),
                }
            }
            self.save_state(json!({"progress": {
                "processed": position + 1, "scanned": live_sessions.len(),
                "exported": exported, "errors": errors.len(),
            }}))?;
        }

        let records = index["sessions"].as_object_mut().expect("validated index");
        for (sid, record) in records.iter_mut() {
            record["present_locally"] = json!(live_ids.contains(sid));
        }
        let total = records.len();
        self.save_index(&index)?;

        let claude = match claude_projects {
            Some(projects) => {
                self.save_state(json!({"phase": "claude-export"}))?;
                let claude = self.sync_claude(projects, options.force)?;
                errors.extend(claude.errors.iter().cloned());
                let total = self.load_claude_index()?["sessions"]
                    .as_object()
                    .expect("validated index")
                    .len();
                Some(json!({
                    "scanned": claude.scanned, "exported": claude.exported,
                    "total_backed_up": total,
                }))
            }
            None => None,
        };
        self.save_state(json!({"phase": if options.push { "git-push" } else { "git-commit" }}))?;
        let git_report = git.commit_and_push(self, options.push)?;
        let mut report = json!({
            "scanned": live_sessions.len(), "exported": exported, "total_backed_up": total,
            "committed": git_report.committed, "pushed": git_report.pushed,
            "errors": errors, "synced_at": utc_now(),
        });
        if let Some(claude) = claude {
            report["claude"] = claude;
        }
        let mut state_update = json!({
            "phase": if errors.is_empty() { "done" } else { "partial" },
            "last_report": report, "last_error": errors.first(),
        });
        if errors.is_empty() {
            state_update["last_local_success_at"] = report["synced_at"].clone();
            if options.push {
                state_update["last_success_at"] = report["synced_at"].clone();
            }
        }
        self.save_state(state_update)?;
        Ok(report)
    }
}

pub(crate) fn same_utc_day(last_success: &str, now: OffsetDateTime) -> Result<bool> {
    let last_success = OffsetDateTime::parse(last_success, &Rfc3339)
        .map_err(|_| crate::SyncError::new("Invalid last-backup timestamp."))?;
    Ok(last_success.to_offset(UtcOffset::UTC).date() == now.to_offset(UtcOffset::UTC).date())
}
