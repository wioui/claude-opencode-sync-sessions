use super::*;
use crate::claude::{claude_file_key, valid_claude_key};
use crate::{Git, SyncOptions};

fn claude_projects(root: &Path) -> PathBuf {
    let projects = root.join("claude-projects");
    for (name, body) in [
        ("-Users-me-proj/aaaa-1111.jsonl", "{\"type\":\"user\"}\n"),
        (
            "-Users-me-proj/aaaa-1111/subagents/agent-x.jsonl",
            "{\"type\":\"assistant\"}\n",
        ),
        ("-Users-me-proj/aaaa-1111/tool-results/out.txt", "ignored\n"),
        ("-Users-me-proj/notes.txt", "ignored\n"),
        ("-Users-me-other/bbbb-2222.jsonl", "{}\n"),
    ] {
        atomic_write(&projects.join(name), body.as_bytes()).unwrap();
    }
    projects
}

#[test]
fn claude_keys_reject_traversal_and_unexpected_layouts() {
    assert!(valid_claude_key("-Users-me/abc-1.jsonl").is_some());
    assert!(valid_claude_key("-Users-me/abc/subagents/agent-1.jsonl").is_some());
    for key in [
        "../x.jsonl",
        "-Users-me/../x.jsonl",
        "-Users-me/.hidden.jsonl",
        "-Users-me/abc.txt",
        "-Users-me/abc/tool-results/x.jsonl",
        "x.jsonl",
    ] {
        assert!(valid_claude_key(key).is_none(), "{key}");
    }
    assert_eq!(
        claude_file_key("claude-sessions/-Users-me/abc.jsonl.gz"),
        Some("-Users-me/abc.jsonl")
    );
    assert!(claude_file_key("sessions/-Users-me/abc.jsonl").is_none());
}

#[test]
fn claude_sessions_are_copied_incrementally_and_never_deleted() {
    let fixture = Fixture::new();
    let temporary = tempfile::tempdir().unwrap();
    let projects = claude_projects(temporary.path());
    let source = MockSource::new(vec![transcript("ses_test")]);

    let report = fixture
        .repo
        .sync_with_claude(
            &source,
            &MockGit::default(),
            SyncOptions::default(),
            Some(&projects),
        )
        .unwrap();
    assert_eq!(report["claude"]["scanned"], 3);
    assert_eq!(report["claude"]["exported"], 3);
    assert_eq!(report["claude"]["total_backed_up"], 3);
    let copied = fixture
        .repo
        .root()
        .join("claude-sessions/-Users-me-proj/aaaa-1111/subagents/agent-x.jsonl");
    assert_eq!(
        std::fs::read_to_string(copied).unwrap(),
        "{\"type\":\"assistant\"}\n"
    );
    assert!(
        !fixture
            .repo
            .root()
            .join("claude-sessions/-Users-me-proj/notes.txt")
            .exists()
    );

    // Unchanged: nothing is copied again.
    let report = fixture
        .repo
        .sync_with_claude(
            &source,
            &MockGit::default(),
            SyncOptions::default(),
            Some(&projects),
        )
        .unwrap();
    assert_eq!(report["claude"]["exported"], 0);

    // Changed, then deleted: copied again, then kept in the backup.
    atomic_write(
        &projects.join("-Users-me-other/bbbb-2222.jsonl"),
        b"{}\n{}\n",
    )
    .unwrap();
    std::fs::remove_file(projects.join("-Users-me-proj/aaaa-1111.jsonl")).unwrap();
    let report = fixture
        .repo
        .sync_with_claude(
            &source,
            &MockGit::default(),
            SyncOptions::default(),
            Some(&projects),
        )
        .unwrap();
    assert_eq!(report["claude"]["exported"], 1);
    assert_eq!(report["claude"]["total_backed_up"], 3);
    let index = fixture.repo.load_claude_index().unwrap();
    assert_eq!(
        index["sessions"]["-Users-me-proj/aaaa-1111.jsonl"]["present_locally"],
        false
    );
    assert!(
        fixture
            .repo
            .root()
            .join("claude-sessions/-Users-me-proj/aaaa-1111.jsonl")
            .is_file()
    );
}

#[test]
fn plain_sync_does_not_touch_claude_sessions() {
    let fixture = Fixture::new();
    let report = fixture
        .repo
        .sync(
            &MockSource::new(vec![transcript("ses_test")]),
            &MockGit::default(),
            SyncOptions::default(),
        )
        .unwrap();
    assert!(report.get("claude").is_none());
    assert!(!fixture.repo.claude_index_path().exists());
}

#[test]
fn git_add_includes_claude_transcripts_and_index() {
    let fixture = Fixture::new();
    let temporary = tempfile::tempdir().unwrap();
    let projects = claude_projects(temporary.path());
    fixture.repo.sync_claude(&projects, false).unwrap();
    let selected = RefCell::new(Vec::new());
    let runner = FakeRunner(|command: &CommandSpec| {
        for arg in args(command) {
            if let Some(path) = arg.strip_prefix("--pathspec-from-file=") {
                selected.borrow_mut().extend(
                    std::fs::read_to_string(path)
                        .unwrap()
                        .split('\0')
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned),
                );
            }
        }
        Ok(git_response(command))
    });
    Git::new(&runner)
        .commit_and_push(&fixture.repo, false)
        .unwrap();
    let selected = selected.borrow();
    for name in [
        "claude-index.json",
        "claude-sessions/-Users-me-proj/aaaa-1111.jsonl",
        "claude-sessions/-Users-me-proj/aaaa-1111/subagents/agent-x.jsonl",
        "claude-sessions/-Users-me-other/bbbb-2222.jsonl",
    ] {
        assert!(selected.contains(&name.into()), "{name}");
    }
}

#[test]
fn missing_claude_backup_cannot_publish_a_deletion() {
    let fixture = Fixture::new();
    let temporary = tempfile::tempdir().unwrap();
    fixture
        .repo
        .sync_claude(&claude_projects(temporary.path()), false)
        .unwrap();
    std::fs::remove_file(
        fixture
            .repo
            .root()
            .join("claude-sessions/-Users-me-other/bbbb-2222.jsonl"),
    )
    .unwrap();
    let runner = FakeRunner(|command: &CommandSpec| Ok(git_response(command)));
    let error = Git::new(&runner)
        .commit_and_push(&fixture.repo, false)
        .unwrap_err();
    assert!(error.to_string().contains("Claude"));
}
