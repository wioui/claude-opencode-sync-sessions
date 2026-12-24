use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use opencode_sync::{
    DEFAULT_INTERVAL_SECONDS, Git, LaunchAgent, OpenCode, ProcessRunner, Repository,
    RestoreAllOptions, RestoreOptions, Result, SyncError, SyncOptions, default_claude_projects_dir,
};
use serde_json::{Value, json};

#[derive(Parser)]
#[command(
    version,
    about = "Back up and restore OpenCode V2 sessions using your own private Git repository."
)]
struct Cli {
    #[arg(
        long,
        global = true,
        env = "OPENCODE_SYNC_REPO",
        help = "Backup folder (or OPENCODE_SYNC_REPO); separate from the source checkout"
    )]
    repo: Option<PathBuf>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    #[command(about = "Initialize a separate backup folder; no conversations are exported")]
    Init {
        #[arg(
            long,
            required_unless_present = "local_only",
            requires = "private",
            help = "HTTPS or SSH URL of your own private Git repository"
        )]
        remote: Option<String>,
        #[arg(
            long,
            requires = "remote",
            help = "Confirm you have checked that the remote is private (not automatically verified)"
        )]
        private: bool,
        #[arg(long, conflicts_with_all = ["remote", "private"], help = "Keep backups on this device without a remote")]
        local_only: bool,
    },
    #[command(
        about = "Export new/changed sessions, then commit and push to your configured remote"
    )]
    Sync {
        #[arg(long, help = "Re-export every local session")]
        force: bool,
        #[arg(long, help = "Commit locally without contacting the remote")]
        no_push: bool,
        #[arg(long, help = "Skip if a full remote backup already succeeded today")]
        scheduled: bool,
        #[arg(long, help = "Do not back up Claude Code sessions")]
        no_claude: bool,
        #[arg(
            long,
            env = "OPENCODE_SYNC_CLAUDE_DIR",
            conflicts_with = "no_claude",
            help = "Claude Code projects folder (default: $CLAUDE_CONFIG_DIR/projects or ~/.claude/projects)"
        )]
        claude_dir: Option<PathBuf>,
    },
    #[command(about = "Show backup and automatic scheduling status")]
    Status,
    #[command(about = "List backed-up sessions")]
    List {
        #[arg(long, help = "Filter by title, ID, or original directory")]
        search: Option<String>,
    },
    #[command(about = "Restore one or all sessions into OpenCode (preview by default)")]
    Restore {
        #[arg(
            required_unless_present = "all",
            conflicts_with = "all",
            help = "Session ID (omit with --all)"
        )]
        session_id: Option<String>,
        #[arg(
            long,
            help = "Restore every backed-up session, skipping IDs already in OpenCode"
        )]
        all: bool,
        #[arg(
            long,
            help = "Target project directory (current directory for one session; overrides all with --all)"
        )]
        directory: Option<PathBuf>,
        #[arg(
            long,
            requires = "all",
            conflicts_with = "directory",
            help = "With --all: use this existing directory when an original directory is missing"
        )]
        fallback_directory: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with = "all",
            help = "Include descendants (already included with --all)"
        )]
        children: bool,
        #[arg(long, help = "Import sessions instead of only previewing")]
        apply: bool,
    },
    #[command(about = "Enable daily automatic backups on macOS after a successful remote backup")]
    InstallAgent {
        #[arg(long, default_value_t = DEFAULT_INTERVAL_SECONDS)]
        interval: u64,
    },
    #[command(about = "Disable the macOS automatic backup job")]
    UninstallAgent,
}

fn discover_repo(explicit: Option<PathBuf>) -> Result<Repository> {
    if let Some(root) = explicit {
        return Repository::new(root);
    }
    let executable = std::env::current_exe()?;
    let cwd = std::env::current_dir()?;
    for starting in [executable.parent().unwrap_or(&executable), cwd.as_path()] {
        if let Some(root) = starting.ancestors().find(|root| is_backup_repo(root)) {
            return Repository::new(root);
        }
    }
    Err(SyncError::new(
        "Backup repository not found; set --repo /path/to/backup or OPENCODE_SYNC_REPO.",
    ))
}

fn is_backup_repo(root: &Path) -> bool {
    if std::fs::read_to_string(root.join("Cargo.toml")).is_ok_and(|manifest| {
        manifest
            .lines()
            .any(|line| line.trim() == "name = \"opencode-sync\"")
    }) {
        return true;
    }
    std::fs::read(root.join("index.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .is_some_and(|index| index["format"].as_str() == Some("opencode-git-sync"))
}

fn run(cli: Cli) -> Result<Value> {
    if let Commands::Init {
        remote, private, ..
    } = &cli.command
    {
        let root = cli.repo.as_ref().ok_or_else(|| {
            SyncError::new(
                "For init, set --repo or OPENCODE_SYNC_REPO to a separate backup folder.",
            )
        })?;
        std::fs::create_dir_all(root)?;
        let repo = Repository::new(root)?;
        let runner = ProcessRunner::new(repo.tmp_dir());
        return Git::new(&runner).initialize(&repo, remote.as_deref(), *private);
    }
    let repo = discover_repo(cli.repo)?;
    let runner = ProcessRunner::new(repo.tmp_dir());
    match cli.command {
        Commands::Init { .. } => unreachable!("init handled before repository discovery"),
        Commands::Sync {
            force,
            no_push,
            scheduled,
            no_claude,
            claude_dir,
        } => {
            let claude_dir = if no_claude {
                None
            } else {
                claude_dir.or_else(default_claude_projects_dir)
            };
            repo.sync_with_claude(
                &OpenCode::new(&repo, &runner)?,
                &Git::new(&runner),
                SyncOptions {
                    force,
                    push: !no_push,
                    scheduled,
                },
                claude_dir.as_deref(),
            )
        }
        Commands::Status => {
            let index = repo.load_index()?;
            let mut result = repo.load_state()?;
            let agent = LaunchAgent::new(&repo, &runner)?.status()?;
            result["repo"] = json!(repo.root());
            result["total_backed_up"] = json!(
                index["sessions"]
                    .as_object()
                    .expect("validated index")
                    .len()
            );
            result["claude_total_backed_up"] = json!(
                repo.load_claude_index()?["sessions"]
                    .as_object()
                    .expect("validated index")
                    .len()
            );
            result["launch_agent_installed"] = agent["installed"].clone();
            result["launch_agent"] = agent;
            Ok(result)
        }
        Commands::List { search } => repo.list(search.as_deref()),
        Commands::Restore {
            session_id,
            all,
            directory,
            fallback_directory,
            children,
            apply,
        } => {
            let opencode = OpenCode::new(&repo, &runner)?;
            if all {
                repo.restore_all(
                    &opencode,
                    RestoreAllOptions {
                        directory,
                        fallback_directory,
                        apply,
                    },
                )
            } else {
                let session_id =
                    session_id.ok_or_else(|| SyncError::new("Provide a session ID or --all."))?;
                repo.restore(
                    &opencode,
                    &session_id,
                    RestoreOptions {
                        directory: match directory {
                            Some(directory) => directory,
                            None => std::env::current_dir()?,
                        },
                        children,
                        apply,
                    },
                )
            }
        }
        Commands::InstallAgent { interval } => LaunchAgent::new(&repo, &runner)?.install(interval),
        Commands::UninstallAgent => LaunchAgent::new(&repo, &runner)?.uninstall(),
    }
}

fn execute(cli: Cli) -> Result<u8> {
    let result = run(cli)?;
    let failed = result
        .get("errors")
        .and_then(Value::as_array)
        .is_some_and(|errors| !errors.is_empty());
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &result)?;
    writeln!(stdout)?;
    Ok(u8::from(failed))
}

fn main() -> ExitCode {
    #[cfg(unix)]
    unsafe {
        libc::umask(0o077);
    }
    match execute(Cli::parse()) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("{}", json!({"error": error.to_string()}));
            ExitCode::FAILURE
        }
    }
}
