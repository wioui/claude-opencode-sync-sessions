use super::*;
use crate::config::validate_remote;
use crate::{BackupConfig, CONFIG_FILE, Git};

#[test]
fn remote_urls_are_explicit_and_credential_free() {
    for remote in [
        "https://github.com/example/private-backup.git",
        "git@github.com:example/private-backup.git",
        "ssh://git@git.example.org:2222/group/private-backup.git",
        "https://git.example.org/group/subgroup/private-backup",
    ] {
        assert!(validate_remote(remote).is_ok(), "{remote}");
    }
    for remote in [
        "",
        "/local/repo",
        "../other",
        "--upload-pack=SECRET",
        "ext::SECRET",
        "http://github.com/example/backup.git",
        "https://SECRET@github.com/example/backup.git",
        "https://user:SECRET@github.com/example/backup.git",
        "https://github.com/example/backup.git?token=SECRET",
        "https://github.com/example/backup.git#SECRET",
        "https://github.com/example/../backup.git",
        "https://github.com/example/%2e%2e/backup.git",
        "https://github.com/example/backup.git\nSECRET",
        "git@github.com:example/backup.git;SECRET",
    ] {
        let error = validate_remote(remote).unwrap_err();
        assert!(!error.to_string().contains("SECRET"));
    }
}

#[test]
fn public_project_remote_is_not_a_backup_destination() {
    for remote in [
        "https://github.com/wioui/opencode-sync-sessions.git",
        "https://github.com/wioui/opencode-sync-sessions",
        "git@github.com:wioui/opencode-sync-sessions.git",
        "ssh://git@github.com/wioui/opencode-sync-sessions.git",
        "https://github.com/wioui/claude-opencode-sync-sessions.git",
        "git@github.com:wioui/claude-opencode-sync-sessions.git",
    ] {
        assert!(
            validate_remote(remote)
                .unwrap_err()
                .to_string()
                .contains("public project")
        );
    }
}

#[test]
fn initialization_requires_privacy_acknowledgement_before_running_git() {
    let fixture = Fixture::new();
    let runner = FakeRunner(|_: &CommandSpec| -> Result<CommandOutput> {
        panic!("must not run Git before acknowledgement")
    });
    assert!(
        Git::new(&runner)
            .initialize(&fixture.repo, Some(TEST_REMOTE_URL), false)
            .unwrap_err()
            .to_string()
            .contains("--private")
    );
}

#[test]
fn initialization_never_changes_an_existing_destination() {
    let fixture = Fixture::new();
    let before = std::fs::read(fixture.repo.root().join(CONFIG_FILE)).unwrap();
    let runner = FakeRunner(|_: &CommandSpec| -> Result<CommandOutput> {
        panic!("must not run Git when reconfiguring a destination")
    });
    assert!(
        Git::new(&runner)
            .initialize(
                &fixture.repo,
                Some("https://git.example.org/other/backup.git"),
                true
            )
            .is_err()
    );
    assert_eq!(
        std::fs::read(fixture.repo.root().join(CONFIG_FILE)).unwrap(),
        before
    );
}

#[test]
fn source_checkout_is_rejected_before_any_session_is_read() {
    let fixture = Fixture::new();
    atomic_write(
        &fixture.repo.root().join("Cargo.toml"),
        b"[package]\nname = \"example\"\n",
    )
    .unwrap();
    let source = MockSource {
        list_error: true,
        ..MockSource::new(vec![transcript("ses_test")])
    };
    let runner = FakeRunner(|_: &CommandSpec| -> Result<CommandOutput> {
        panic!("must not run Git in a source checkout")
    });
    let error = fixture
        .repo
        .sync(&source, &Git::new(&runner), crate::SyncOptions::default())
        .unwrap_err();
    assert!(error.to_string().contains("source checkout"));
    assert!(source.exports.borrow().is_empty());
    assert!(!fixture.repo.sessions_dir().exists());
    assert!(!fixture.repo.state_path().exists());
}

#[test]
fn missing_configuration_and_changed_push_url_block_export() {
    let fixture = Fixture::new();
    let source = MockSource {
        list_error: true,
        ..MockSource::new(vec![transcript("ses_test")])
    };
    let runner = FakeRunner(|command: &CommandSpec| {
        if args(command) == ["remote", "get-url", "--push", "--all", "origin"] {
            return Ok(CommandOutput::success(
                b"https://SECRET@git.example.org/other/backup.git\n".as_slice(),
            ));
        }
        Ok(git_response(command))
    });
    let error = fixture
        .repo
        .sync(&source, &Git::new(&runner), crate::SyncOptions::default())
        .unwrap_err();
    assert!(error.to_string().contains("Remote origin"));
    assert!(!error.to_string().contains("SECRET"));
    assert!(source.exports.borrow().is_empty());
    assert!(!fixture.repo.sessions_dir().exists());

    std::fs::remove_file(fixture.repo.root().join(CONFIG_FILE)).unwrap();
    let error = fixture
        .repo
        .sync(&source, &Git::new(&runner), crate::SyncOptions::default())
        .unwrap_err();
    assert!(error.to_string().contains("not configured"));
    assert!(!fixture.repo.state_path().exists());
}

#[cfg(unix)]
#[test]
fn configuration_symlinks_and_missing_privacy_acknowledgement_are_rejected() {
    let fixture = Fixture::new();
    let config = fixture.repo.root().join(CONFIG_FILE);
    let outside = fixture.repo.root().join("outside.json");
    std::fs::rename(&config, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &config).unwrap();
    assert!(BackupConfig::load(&fixture.repo).is_err());
    std::fs::remove_file(&config).unwrap();
    atomic_write(
        &config,
        &json_bytes(&json!({
            "format": "opencode-sync-config", "version": 1,
            "remote": TEST_REMOTE_URL, "private_backup_acknowledged": false,
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(BackupConfig::load(&fixture.repo).is_err());
}
