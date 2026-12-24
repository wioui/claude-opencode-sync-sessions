use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::claude::claude_file_key;
use crate::config::{ensure_backup_folder, validate_remote};
use crate::process::checked;
use crate::storage::{atomic_write, session_file_id};
use crate::{BackupConfig, CONFIG_FILE, CommandRunner, CommandSpec, Repository, Result, SyncError};

const BACKUP_FILES: &[&str] = &[
    ".gitignore",
    ".gitattributes",
    CONFIG_FILE,
    "index.json",
    "claude-index.json",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GitReport {
    pub committed: bool,
    pub pushed: bool,
}

pub trait GitBackend {
    fn prepare(&self, _repo: &Repository, _push: bool) -> Result<()> {
        Ok(())
    }

    fn commit_and_push(&self, repo: &Repository, push: bool) -> Result<GitReport>;
}

pub struct Git<'a, R> {
    runner: &'a R,
}

impl<'a, R: CommandRunner> Git<'a, R> {
    pub fn new(runner: &'a R) -> Self {
        Self { runner }
    }

    fn command(&self, repo: &Repository, args: &[&str], timeout: u64) -> Result<Vec<u8>> {
        Ok(checked(
            self.runner,
            &CommandSpec::new("git", args.iter().copied(), repo.root()).timeout(timeout),
        )?
        .stdout)
    }

    pub fn initialize(
        &self,
        repo: &Repository,
        remote: Option<&str>,
        private_acknowledged: bool,
    ) -> Result<Value> {
        ensure_backup_folder(repo)?;
        if let Some(remote) = remote {
            validate_remote(remote)?;
            if !private_acknowledged {
                return Err(SyncError::new(
                    "Confirm that the destination is private with --private. Sessions may contain secrets; privacy is not verified automatically.",
                ));
            }
        }
        let _lock = repo.lock()?;
        let config = BackupConfig {
            remote: remote.map(str::to_owned),
        };
        if repo.root().join(CONFIG_FILE).exists() && BackupConfig::load(repo)? != config {
            return Err(SyncError::new(
                "Backup destination is already configured differently; it has not been changed.",
            ));
        }
        if !repo.root().join(".git").exists() {
            self.command(repo, &["init", "-b", "main"], 300)?;
        }
        self.ensure_git_root(repo)?;
        let remotes = self.command(repo, &["remote"], 300)?;
        if let Some(remote) = remote {
            if !text(&remotes)?.lines().any(|remote| remote == "origin") {
                self.command(repo, &["remote", "add", "origin", remote], 300)?;
            }
            self.check_remote(repo, remote)?;
        } else if text(&remotes)?.lines().any(|remote| remote == "origin") {
            return Err(SyncError::new(
                "Local-only initialization refuses an existing origin; use a separate folder or configure that private remote explicitly.",
            ));
        }
        for (name, bytes) in [
            (
                ".gitignore",
                include_bytes!("../templates/backup.gitignore").as_slice(),
            ),
            (
                ".gitattributes",
                include_bytes!("../templates/backup.gitattributes").as_slice(),
            ),
        ] {
            let path = repo.root().join(name);
            reject_symlink(&path)?;
            if !path.exists() {
                atomic_write(&path, bytes)?;
            }
        }
        let index = repo.load_index()?;
        repo.save_index(&index)?;
        config.save(repo)?;
        Ok(
            json!({"repo": repo.root(), "initialized": true, "remote": remote, "local_only": remote.is_none()}),
        )
    }

    fn ensure_git_root(&self, repo: &Repository) -> Result<()> {
        let root = self.command(repo, &["rev-parse", "--show-toplevel"], 300)?;
        if Path::new(text(&root)?.trim()).canonicalize()? != repo.root() {
            return Err(SyncError::new(
                "The backup folder must be its own Git repository.",
            ));
        }
        let branch = self.command(repo, &["symbolic-ref", "--short", "HEAD"], 300)?;
        if text(&branch)?.trim() != "main" {
            return Err(SyncError::new(
                "Backups must run on main; no other branch has been changed.",
            ));
        }
        Ok(())
    }

    fn check_remote(&self, repo: &Repository, expected: &str) -> Result<()> {
        for args in [
            vec!["remote", "get-url", "--all", "origin"],
            vec!["remote", "get-url", "--push", "--all", "origin"],
        ] {
            let urls = self.command(repo, &args, 300)?;
            let urls = text(&urls)?;
            let urls: Vec<_> = urls.lines().collect();
            if urls != [expected] {
                return Err(SyncError::new(
                    "Remote origin does not match the configured backup destination; no sessions have been sent.",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn ensure_repo(&self, repo: &Repository, push: bool) -> Result<()> {
        ensure_backup_folder(repo)?;
        let config = BackupConfig::load(repo)?;
        self.ensure_git_root(repo)?;
        if let Some(remote) = &config.remote {
            self.check_remote(repo, remote)?;
        } else if push {
            return Err(SyncError::new(
                "This is a local-only backup; run sync --no-push.",
            ));
        }
        Ok(())
    }
}

impl<R: CommandRunner> GitBackend for Git<'_, R> {
    fn prepare(&self, repo: &Repository, push: bool) -> Result<()> {
        self.ensure_repo(repo, push)
    }

    fn commit_and_push(&self, repo: &Repository, push: bool) -> Result<GitReport> {
        self.ensure_repo(repo, push)?;
        let allowed = |name: &str| {
            BACKUP_FILES.contains(&name)
                || session_file_id(name).is_some()
                || claude_file_key(name).is_some()
        };
        let staged = self.command(repo, &["diff", "--cached", "--name-only", "-z"], 300)?;
        let staged_names = nul_names(&staged)?;
        if staged_names.iter().any(|name| !allowed(name)) {
            return Err(SyncError::new(
                "Unrelated files are already staged in Git; they have not been included in the backup.",
            ));
        }

        let index = repo.load_index()?;
        let records = index["sessions"].as_object().expect("validated index");
        let mut files = BTreeSet::new();
        for name in BACKUP_FILES {
            if repo.root().join(name).is_file() {
                reject_symlink(&repo.root().join(name))?;
                files.insert((*name).to_owned());
            }
        }
        for record in records.values() {
            let file = record["file"].as_str().expect("validated entry");
            if !repo.session_path(file)?.is_file() {
                return Err(SyncError::new(
                    "An indexed transcript is missing on disk; no backup deletion has been published.",
                ));
            }
            files.insert(file.to_owned());
        }
        let claude_index = repo.load_claude_index()?;
        let claude_records = claude_index["sessions"]
            .as_object()
            .expect("validated index");
        for record in claude_records.values() {
            let file = record["file"].as_str().expect("validated entry");
            if !repo.claude_path(file)?.is_file() {
                return Err(SyncError::new(
                    "An indexed Claude transcript is missing on disk; no backup deletion has been published.",
                ));
            }
            files.insert(file.to_owned());
        }

        let tracked = self.command(repo, &["ls-files", "-z"], 300)?;
        for name in nul_names(&tracked)?.into_iter().chain(staged_names) {
            if let Some(sid) = session_file_id(name) {
                if !repo.session_path(name)?.is_file() {
                    let replacement = records.get(sid).and_then(|record| record["file"].as_str());
                    if !replacement
                        .is_some_and(|file| file != name && repo.root().join(file).is_file())
                    {
                        return Err(SyncError::new(
                            "A tracked transcript is missing on disk; no backup deletion has been published.",
                        ));
                    }
                }
                files.insert(name.to_owned());
            } else if let Some(key) = claude_file_key(name) {
                // Same rule: only a JSONL/gzip transition may remove a backed-up
                // Claude transcript.
                if !repo.claude_path(name)?.is_file() {
                    let replacement = claude_records
                        .get(key)
                        .and_then(|record| record["file"].as_str());
                    if !replacement
                        .is_some_and(|file| file != name && repo.root().join(file).is_file())
                    {
                        return Err(SyncError::new(
                            "A tracked Claude transcript is missing on disk; no backup deletion has been published.",
                        ));
                    }
                }
                files.insert(name.to_owned());
            } else if allowed(name) {
                files.insert(name.to_owned());
            }
        }

        fs::create_dir_all(repo.tmp_dir())?;
        let mut pathspec = tempfile::NamedTempFile::new_in(repo.tmp_dir())?;
        for name in files {
            pathspec.write_all(name.as_bytes())?;
            pathspec.write_all(b"\0")?;
        }
        pathspec.flush()?;
        let mut pathspec_arg = OsString::from("--pathspec-from-file=");
        pathspec_arg.push(pathspec.path());
        checked(
            self.runner,
            &CommandSpec::new(
                "git",
                [
                    OsString::from("--literal-pathspecs"),
                    OsString::from("add"),
                    pathspec_arg,
                    OsString::from("--pathspec-file-nul"),
                ],
                repo.root(),
            ),
        )?;

        let diff = self.runner.run(&CommandSpec::new(
            "git",
            ["diff", "--cached", "--quiet"],
            repo.root(),
        ))?;
        let committed = match diff.code {
            Some(0) => false,
            Some(1) => {
                let now = OffsetDateTime::now_utc();
                let timestamp = format!("{} {:02}:{:02} UTC", now.date(), now.hour(), now.minute());
                self.command(
                    repo,
                    &[
                        "commit",
                        "-m",
                        &format!("chore(backup): sync sessions ({timestamp})"),
                    ],
                    300,
                )?;
                true
            }
            _ => {
                return Err(SyncError::new("Cannot check staged Git changes."));
            }
        };

        let mut pushed = false;
        if push {
            let remote = self.command(
                repo,
                &["ls-remote", "--heads", "origin", "refs/heads/main"],
                60,
            )?;
            let remote_head = text(&remote)?.split_whitespace().next();
            let head = self.command(repo, &["rev-parse", "HEAD"], 300)?;
            let head = text(&head)?.trim();
            if remote_head != Some(head) {
                self.ensure_repo(repo, true)?;
                self.command(repo, &["push", "-u", "origin", "main"], 1800)?;
                pushed = true;
                let confirmed = self.command(
                    repo,
                    &["ls-remote", "--heads", "origin", "refs/heads/main"],
                    60,
                )?;
                if text(&confirmed)?.split_whitespace().next() != Some(head) {
                    return Err(SyncError::new(
                        "Remote commit does not match the local commit; upload is not confirmed.",
                    ));
                }
            }
        }
        Ok(GitReport { committed, pushed })
    }
}

fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| SyncError::new("Invalid Git response."))
}

fn nul_names(bytes: &[u8]) -> Result<Vec<&str>> {
    Ok(text(bytes)?
        .split('\0')
        .filter(|name| !name.is_empty())
        .collect())
}

fn reject_symlink(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(SyncError::new(
            "Symlinks are not allowed in backup configuration files.",
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}
