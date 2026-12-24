mod agent;
mod api;
mod claude;
mod compatibility;
mod config;
mod git;
mod process;
mod restore;
mod storage;
mod sync;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::TempDir;

const TEST_REMOTE_URL: &str = "https://github.com/example/private-session-backup.git";

use crate::storage::{atomic_write, json_bytes, read_json};
use crate::{
    CommandOutput, CommandRunner, CommandSpec, GitBackend, GitReport, Repository, Result,
    SessionSource, SyncError,
};

struct Fixture {
    repo: Repository,
    _temporary: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let temporary = tempfile::Builder::new()
            .prefix("opencode-sync-test-")
            .tempdir()
            .unwrap();
        let repo = Repository::new(temporary.path()).unwrap();
        crate::BackupConfig {
            remote: Some(TEST_REMOTE_URL.to_owned()),
        }
        .save(&repo)
        .unwrap();
        Self {
            repo,
            _temporary: temporary,
        }
    }

    fn backup(&self, values: &[Value]) {
        for value in values {
            self.repo
                .write_transcript(value["info"]["id"].as_str().unwrap(), value)
                .unwrap();
        }
        self.repo
            .save_index(&self.repo.load_index().unwrap())
            .unwrap();
    }
}

fn transcript(sid: &str) -> Value {
    json!({
        "info": {"id": sid, "title": "Test", "projectID": "project-test",
            "location": {"directory": "/test"}, "time": {"created": 100, "updated": 123}},
        "messages": [{"type": "user", "text": "Contexte synthétique"}],
    })
}

fn child(sid: &str, parent: &str) -> Value {
    let mut value = transcript(sid);
    value["info"]["parentID"] = json!(parent);
    value
}

type Exporter<'a> = Box<dyn Fn(&str) -> Result<Value> + 'a>;
type Importer<'a> = Box<dyn Fn(&Value, &Path) -> Result<()> + 'a>;

struct MockSource<'a> {
    values: Vec<Value>,
    exports: RefCell<Vec<String>>,
    imports: RefCell<Vec<(Value, PathBuf)>>,
    exporter: Option<Exporter<'a>>,
    importer: Option<Importer<'a>>,
    list_error: bool,
    import_error: bool,
}

impl MockSource<'_> {
    fn new(values: Vec<Value>) -> Self {
        Self {
            values,
            exports: RefCell::new(Vec::new()),
            imports: RefCell::new(Vec::new()),
            exporter: None,
            importer: None,
            list_error: false,
            import_error: false,
        }
    }
}

impl SessionSource for MockSource<'_> {
    fn list_sessions(&self) -> Result<Vec<Value>> {
        if self.list_error {
            return Err(SyncError::new("Liste échouée."));
        }
        Ok(self
            .values
            .iter()
            .map(|value| value["info"].clone())
            .collect())
    }

    fn export_session(&self, sid: &str) -> Result<Value> {
        self.exports.borrow_mut().push(sid.into());
        if let Some(exporter) = &self.exporter {
            return exporter(sid);
        }
        self.values
            .iter()
            .find(|value| value["info"]["id"] == sid)
            .cloned()
            .ok_or_else(|| SyncError::new("Session absente du fixture."))
    }

    fn import_session(&self, file: &Path, directory: &Path) -> Result<()> {
        if self.import_error {
            return Err(SyncError::new("Import échoué."));
        }
        let value = read_json(file)?;
        if let Some(importer) = &self.importer {
            importer(&value, directory)?;
        }
        self.imports
            .borrow_mut()
            .push((value, directory.to_path_buf()));
        Ok(())
    }
}

struct MockGit {
    calls: Cell<usize>,
    fail: bool,
    pushed: bool,
}

impl Default for MockGit {
    fn default() -> Self {
        Self {
            calls: Cell::new(0),
            fail: false,
            pushed: true,
        }
    }
}

impl GitBackend for MockGit {
    fn commit_and_push(&self, _: &Repository, push: bool) -> Result<GitReport> {
        self.calls.set(self.calls.get() + 1);
        if self.fail {
            return Err(SyncError::new("Push échoué."));
        }
        Ok(GitReport {
            committed: true,
            pushed: push && self.pushed,
        })
    }
}

struct FakeRunner<F>(F);

impl<F: Fn(&CommandSpec) -> Result<CommandOutput>> CommandRunner for FakeRunner<F> {
    fn run(&self, command: &CommandSpec) -> Result<CommandOutput> {
        (self.0)(command)
    }
}

fn args(command: &CommandSpec) -> Vec<String> {
    command
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn git_response(command: &CommandSpec) -> CommandOutput {
    let args = args(command);
    let stdout = if args == ["remote"] {
        "origin\n"
    } else if args.starts_with(&["remote".into(), "get-url".into()]) {
        TEST_REMOTE_URL
    } else if args == ["symbolic-ref", "--short", "HEAD"] {
        "main\n"
    } else if args == ["rev-parse", "--show-toplevel"] {
        return CommandOutput::success(command.cwd.to_string_lossy().as_bytes());
    } else {
        ""
    };
    CommandOutput::success(stdout.as_bytes())
}
