# Claude Code + OpenCode Session Sync

A small Rust CLI to **back up your OpenCode V2 and Claude Code conversations to Git and restore them on another computer**. Includes messages, archived sessions and sub-sessions—not your project files or OpenCode configuration.

> **This repository is public code + synthetic examples only. Keep real backups in your own private repository.** Transcripts can contain prompts, source code, file paths and secrets. They are not redacted or encrypted.

## 1. Install

Requires **[Rust 1.100.1+ / Cargo](https://rustup.rs/)**, **Git**, and **[OpenCode V2](https://opencode.ai/docs/)** in your `PATH`. Works on macOS and Linux.

```sh
cargo install --git https://github.com/wioui/claude-opencode-sync-sessions.git --locked
opencode-sync --help
```

## 2. Set up your private backup

Create an **empty, private Git repository** on GitHub (or your Git host). Configure Git authentication and your commit name/email first. Replace the URL below with **your own** repository:

```sh
export OPENCODE_SYNC_REPO="$HOME/opencode-session-backup"
opencode-sync init --remote git@github.com:YOUR_USER/YOUR_PRIVATE_REPO.git --private
opencode-sync sync
```

`init` creates the local backup folder and pins its remote; it does not export conversations. `--private` acknowledges that **you checked the repository's visibility**—the CLI does not verify visibility automatically. HTTPS URLs work too; use Git's credential helper, never a token in the URL.

`sync` exports only new/changed sessions, commits and pushes. Deleting a session in OpenCode does **not** delete its backup. No automatic pull or force-push.

```sh
opencode-sync status
opencode-sync list --search "project"
opencode-sync sync --no-push  # Local commit only
```

Add the `export` line to your shell profile, or pass `--repo /path/to/backup` to any command. For an entirely offline backup, use `init --local-only`, then `sync --no-push`.

### Optional: daily backups on macOS

After a successful push, run `opencode-sync install-agent`. It checks daily and at login while the Mac is awake; daily deduplication uses UTC dates. Disable with `opencode-sync uninstall-agent`. Logs are in your backup's `logs/` folder.

If macOS blocks access under Documents, grant the installed binary **Full Disk Access** and reinstall the job. Keep the binary at its installed path.

### Claude Code sessions

`sync` also backs up **Claude Code** sessions: every `~/.claude/projects/<project>/<session>.jsonl` (and sub-agent transcripts in `<session>/subagents/*.jsonl`) is copied verbatim into `claude-sessions/`, with its own `claude-index.json`, in the same commit and push. `tool-results/` files are not backed up.

- Incremental: a session is copied again only when its content (SHA-256) changed.
- Deleting a session in Claude Code does **not** delete its backup (`present_locally: false`).
- `--claude-dir <path>` (or `OPENCODE_SYNC_CLAUDE_DIR`) changes the source; default `$CLAUDE_CONFIG_DIR/projects` or `~/.claude/projects`.
- `--no-claude` skips Claude Code sessions. `status` reports `claude_total_backed_up`.
- Restore: copy a file from `claude-sessions/<project>/` back to `~/.claude/projects/<project>/`, then run `claude --resume` in that project folder.

## 3. Restore on another computer

Install the CLI and OpenCode there, clone **your private backup**, and clone/copy your project files separately:

```sh
git clone git@github.com:YOUR_USER/YOUR_PRIVATE_REPO.git "$HOME/opencode-session-backup"
export OPENCODE_SYNC_REPO="$HOME/opencode-session-backup"
mkdir -p "$HOME/restored-sessions"

# Preview all missing sessions: keep existing original folders, otherwise use the fallback
opencode-sync restore --all --fallback-directory "$HOME/restored-sessions"

# Import the same selection
opencode-sync restore --all --fallback-directory "$HOME/restored-sessions" --apply
```

**Restore is always a preview until `--apply`.** Parents import before children. `--all` skips existing IDs so you can rerun it after an interruption; it never overwrites or merges a conversation. Saved session permissions are stripped before import, without editing your backups.

To restore one project conversation instead:

```sh
opencode-sync list --search "project"
opencode-sync restore ses_ID --directory /path/to/project --children
opencode-sync restore ses_ID --directory /path/to/project --children --apply
```

Target folders must exist. `--all` alone uses original folders; `--all --directory /path` sends **every** session to that one folder. Choose the correct project before continuing a restored conversation. Single-session restore refuses existing IDs, including parents.

On a previously cloned backup, run `git -C "$OPENCODE_SYNC_REPO" pull --ff-only` first. Avoid simultaneous backups from multiple computers. Import errors return a nonzero exit code; independent session trees can still succeed.

## Try the synthetic example

No real conversations or credentials are included. From a clone of **this public project**:

```sh
mkdir -p "$HOME/opencode-demo"
opencode-sync --repo ./examples/backup list
opencode-sync --repo ./examples/backup restore --all --directory "$HOME/opencode-demo"
```

Append `--apply` to import the fictional example and its child session. Never use this source checkout as your personal backup—the CLI refuses to sync into it.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked -- --test-threads=1
```

Tests use synthetic data, a fake OpenCode CLI and local Git remotes. CI runs on macOS and Linux without repository credentials or third-party actions; compilation and tests run offline in a network-isolated environment. See [maintenance guidance](docs/maintaining.md) for repository controls and dependency checks.

Exports use OpenCode's experimental V2 API; future API changes may require an update.
