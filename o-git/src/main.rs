use anyhow::{Context, Result, anyhow, bail};
use chrono::{SecondsFormat, Utc};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use walkdir::WalkDir;

use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
    Terminal,
};

const DEFAULT_GRAPH_REF: &str = "refs/graphs/main";

// Pure CLI frontend aesthetic: "Copper Ledger Terminal"
// Dark archival lab instrument. Precise, tactile, high contrast.
// No web. All in terminal with Unicode, color, and layout.
const THEME_BG: Color = Color::Rgb(10, 10, 11);
const THEME_FG: Color = Color::Rgb(230, 226, 214);
const THEME_COPPER: Color = Color::Rgb(196, 138, 90);
const THEME_STEEL: Color = Color::Rgb(63, 92, 107);
const THEME_VERMILION: Color = Color::Rgb(140, 47, 35);
const THEME_VERDANT: Color = Color::Rgb(61, 95, 74);
const THEME_MUTED: Color = Color::Rgb(156, 151, 136);
// (THEME_RULE reserved for future ruled-line styling)

#[derive(Parser)]
#[command(name = "O-git")]
#[command(bin_name = "O-git")]
#[command(about = "Capture rich project snapshots and store them through git O-git.")]
#[command(long_about = "O-git is a lightweight frontend for capturing reproducible experiment snapshots.\n\
It records git state, environment, and artifact hashes, then stores them as blobs\n\
under refs/graphs/main (or a custom ref) using the underlying 'git O-git' plumbing.\n\n\
Most commands work with almost no flags because intent is auto-derived and root\n\
defaults to the current directory.")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Verify that the current directory is a Git repo and show graph ref state.
    ///
    /// Prints the git-dir and the current tip of the graph ref (if any).
    /// Useful as a quick sanity check before capturing snapshots.
    Init {
        /// Root of the Git repository (defaults to current directory)
        #[arg(long, default_value = ".", value_name = "DIR")]
        root: PathBuf,

        /// Graph ref to inspect (defaults to refs/graphs/main)
        #[arg(long, default_value = DEFAULT_GRAPH_REF, value_name = "REF")]
        graph_ref: String,
    },

    /// Compute O-git's content hash for a single path (file, dir, or symlink).
    ///
    /// This is the same deterministic hash used inside snapshots for inputs/outputs.
    /// Mainly useful for debugging or scripting.
    HashPath {
        /// Path to hash (file, directory, or symlink)
        #[arg(value_name = "PATH")]
        path: PathBuf,
    },

    /// Capture a rich snapshot of the current project state.
    ///
    /// Records git state, environment, and hashes of declared inputs/outputs.
    /// Stored as a blob; the graph ref is moved forward (see --no-update-ref).
    ///
    /// When --intent is omitted, O-git uses the last commit subject
    /// (appending " (dirty)" when the working tree has uncommitted changes)
    /// or falls back to a timestamp.
    Snapshot {
        /// Root of the Git repository (defaults to current directory)
        #[arg(long, default_value = ".", value_name = "DIR")]
        root: PathBuf,

        /// Graph ref to read parent from and (usually) update
        #[arg(long, default_value = DEFAULT_GRAPH_REF, value_name = "REF")]
        graph_ref: String,

        /// Human-readable intent or experiment label for this snapshot.
        ///
        /// If omitted, O-git derives one from the latest commit subject
        /// (or a timestamp). You can still override it explicitly.
        #[arg(long, value_name = "TEXT")]
        intent: Option<String>,

        /// Declare an input artifact to be hashed and recorded.
        ///
        /// Can be given multiple times. Directories are hashed recursively.
        /// Paths are made relative to --root.
        #[arg(long = "input", value_name = "PATH", action = clap::ArgAction::Append)]
        inputs: Vec<PathBuf>,

        /// Declare an output artifact to be hashed and recorded.
        ///
        /// Can be given multiple times. Same hashing rules as --input.
        #[arg(long = "output", value_name = "PATH", action = clap::ArgAction::Append)]
        outputs: Vec<PathBuf>,

        /// Manually record the command that produced this snapshot.
        ///
        /// Only needed when using `snapshot` directly instead of `run`.
        #[arg(long, value_name = "CMD")]
        command: Option<String>,

        /// Manually record the exit code of the command.
        ///
        /// Only useful together with --command.
        #[arg(long, value_name = "N")]
        exit_code: Option<i32>,

        /// Explicit parent snapshot object id (instead of following the graph ref).
        #[arg(long, value_name = "OID")]
        parent: Option<String>,

        /// Do not advance the graph ref after writing the snapshot.
        #[arg(long)]
        no_update_ref: bool,
    },

    /// Run a command, capture its exit code, then snapshot the project.
    ///
    /// Everything after the `--` separator is treated as the command to run.
    /// The resulting snapshot records the exact command line and exit code.
    /// A failing command still produces a snapshot, then O-git exits with
    /// the child's status.
    #[command(override_usage = "O-git run [OPTIONS] -- <COMMAND>...")]
    Run {
        /// Root of the Git repository (defaults to current directory)
        #[arg(long, default_value = ".", value_name = "DIR")]
        root: PathBuf,

        /// Graph ref to read parent from and update
        #[arg(long, default_value = DEFAULT_GRAPH_REF, value_name = "REF")]
        graph_ref: String,

        /// Optional intent label. If omitted, the command line is used.
        #[arg(long, value_name = "TEXT")]
        intent: Option<String>,

        /// Declare input artifact(s) (can be repeated)
        #[arg(long = "input", value_name = "PATH", action = clap::ArgAction::Append)]
        inputs: Vec<PathBuf>,

        /// Declare output artifact(s) (can be repeated)
        #[arg(long = "output", value_name = "PATH", action = clap::ArgAction::Append)]
        outputs: Vec<PathBuf>,

        /// Command and arguments to execute (everything after `--`)
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true, value_name = "CMD...")]
        command: Vec<OsString>,
    },

    /// Print a snapshot as TOML.
    ///
    /// Target may be an object ID (full or short), the literal word "main",
    /// or a filesystem path to a previously saved TOML snapshot.
    /// If omitted, follows the current graph ref.
    Show {
        /// Snapshot target (OID, "main", or path to TOML file)
        target: Option<String>,

        /// Root of the Git repository
        #[arg(long, default_value = ".", value_name = "DIR")]
        root: PathBuf,

        /// Graph ref to follow when no target is given
        #[arg(long, default_value = DEFAULT_GRAPH_REF, value_name = "REF")]
        graph_ref: String,
    },

    /// Structural diff between two snapshots.
    ///
    /// Shows what changed between two snapshots (ignores timestamps and the
    /// internal self-hash field). Both sides can be object IDs or paths to
    /// .toml files.
    Diff {
        /// Older snapshot (OID or path)
        #[arg(value_name = "OLD")]
        old: String,

        /// Newer snapshot (OID or path)
        #[arg(value_name = "NEW")]
        new: String,

        /// Root of the Git repository
        #[arg(long, default_value = ".", value_name = "DIR")]
        root: PathBuf,

        /// Graph ref (only used when resolving bare OIDs)
        #[arg(long, default_value = DEFAULT_GRAPH_REF, value_name = "REF")]
        graph_ref: String,
    },

    /// Verify a snapshot (self-hash + parent reachability + artifact hashes).
    ///
    /// Exits non-zero on hard errors. Artifacts that are missing on disk
    /// (but were declared) are shown as warnings only.
    Fsck {
        /// Snapshot to check (OID, "main", or path to TOML). Defaults to HEAD of graph ref.
        target: Option<String>,

        /// Root of the Git repository
        #[arg(long, default_value = ".", value_name = "DIR")]
        root: PathBuf,

        /// Graph ref to follow when no explicit target
        #[arg(long, default_value = DEFAULT_GRAPH_REF, value_name = "REF")]
        graph_ref: String,
    },

    /// Launch the interactive "Copper Ledger" TUI for browsing the snapshot chain.
    ///
    /// Inside the TUI:  ↑/k ↓/j = navigate,  f = fsck,  d = diff,  r = reload,  q/Esc = quit.
    Tui {
        /// Root of the Git repository
        #[arg(long, default_value = ".", value_name = "DIR")]
        root: PathBuf,

        /// Graph ref containing the snapshot chain
        #[arg(long, default_value = DEFAULT_GRAPH_REF, value_name = "REF")]
        graph_ref: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct SnapshotRecord {
    snapshot: SnapshotMeta,
    source: SourceState,
    environment: EnvironmentState,
    #[serde(default)]
    inputs: Vec<ArtifactRecord>,
    run: RunRecord,
    #[serde(default)]
    outputs: Vec<ArtifactRecord>,
    graph: GraphState,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct SnapshotMeta {
    schema_version: String,
    timestamp: String,
    intent: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct SourceState {
    root: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    git_commit: Option<String>,
    git_dirty: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    git_status_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    git_diff_hash: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct EnvironmentState {
    cwd: String,
    system: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    shell: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nix_flake_lock_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cargo_lock_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    python_executable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    python_version: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ArtifactRecord {
    path: String,
    kind: ArtifactKind,
    hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    size_bytes: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ArtifactKind {
    File,
    Directory,
    Symlink,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct RunRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct GraphState {
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_snapshot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    this_snapshot: Option<String>,
}

fn main() {
    if let Err(err) = run_cli() {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

fn run_cli() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Init { root, graph_ref } => {
            let root = normalize_root(&root)?;
            let git_dir = git_output(&root, &["rev-parse", "--git-dir"])
                .context("verifying Git repository")?;
            println!("git_dir {git_dir}");
            match current_graph_oid(&root, &graph_ref)? {
                Some(oid) => println!("{oid} {graph_ref}"),
                None => println!("no graph ref yet: {graph_ref}"),
            }
        }
        Commands::HashPath { path } => {
            println!("{}", hash_path(&path)?);
        }
        Commands::Snapshot {
            root,
            graph_ref,
            intent,
            inputs,
            outputs,
            command,
            exit_code,
            parent,
            no_update_ref,
        } => {
            let root = normalize_root(&root)?;
            let snapshot = capture_snapshot(
                &root, &graph_ref, intent, inputs, outputs, command, exit_code, parent,
            )?;
            let object_id = write_snapshot_to_git(&root, &graph_ref, !no_update_ref, &snapshot)?;
            println!("{object_id}");
        }
        Commands::Run {
            root,
            graph_ref,
            intent,
            inputs,
            outputs,
            command,
        } => {
            let root = normalize_root(&root)?;
            let rendered = render_command(&command);
            let exit_code = run_child(&root, &command)?;
            let snapshot = capture_snapshot(
                &root,
                &graph_ref,
                intent,
                inputs,
                outputs,
                Some(rendered),
                Some(exit_code),
                None,
            )?;
            let object_id = write_snapshot_to_git(&root, &graph_ref, true, &snapshot)?;
            println!("{object_id}");
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
        }
        Commands::Show {
            target,
            root,
            graph_ref,
        } => {
            let root = normalize_root(&root)?;
            print!(
                "{}",
                load_snapshot_raw(&root, &graph_ref, target.as_deref())?
            );
        }
        Commands::Diff {
            old,
            new,
            root,
            graph_ref,
        } => {
            let root = normalize_root(&root)?;
            let old_snapshot = load_snapshot(&root, &graph_ref, Some(&old))?;
            let new_snapshot = load_snapshot(&root, &graph_ref, Some(&new))?;
            print_diff(&old_snapshot, &new_snapshot)?;
        }
        Commands::Fsck {
            target,
            root,
            graph_ref,
        } => {
            let root = normalize_root(&root)?;
            let snapshot = load_snapshot(&root, &graph_ref, target.as_deref())?;
            fsck_snapshot(&root, &snapshot)?;
        }
        Commands::Tui { root, graph_ref } => {
            let root = normalize_root(&root)?;
            run_tui(&root, &graph_ref)?;
        }
    }

    Ok(())
}

fn normalize_root(root: &Path) -> Result<PathBuf> {
    if root.exists() {
        fs::canonicalize(root).with_context(|| format!("canonicalizing {}", root.display()))
    } else {
        bail!("root does not exist: {}", root.display());
    }
}

fn capture_snapshot(
    root: &Path,
    graph_ref: &str,
    intent: Option<String>,
    inputs: Vec<PathBuf>,
    outputs: Vec<PathBuf>,
    command: Option<String>,
    exit_code: Option<i32>,
    parent: Option<String>,
) -> Result<SnapshotRecord> {
    let parent_snapshot = match parent {
        Some(parent) => Some(parent),
        None => current_graph_oid(root, graph_ref)?,
    };

    let effective_intent = intent
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            command.as_ref().and_then(|c| {
                let t = c.trim();
                if t.is_empty() { None } else { Some(t.to_string()) }
            })
        })
        .or_else(|| {
            // derive from last commit subject (+ dirty marker)
            git_output(root, &["log", "-1", "--pretty=%s"]).ok().and_then(|s| {
                let subj = s.trim();
                if subj.is_empty() { return None; }
                let status = git_output(root, git_filtered_args(&["status", "--porcelain=v1"]).as_slice()).unwrap_or_default();
                let dirty = if status.trim().is_empty() { "" } else { " (dirty)" };
                Some(format!("{}{}", subj, dirty))
            })
        })
        .unwrap_or_else(|| {
            Utc::now().format("snapshot %Y-%m-%d %H:%M:%S").to_string()
        });

    let mut snapshot = SnapshotRecord {
        snapshot: SnapshotMeta {
            schema_version: "0.2".to_string(),
            timestamp: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            intent: effective_intent,
        },
        source: capture_source(root)?,
        environment: capture_environment(root)?,
        inputs: artifact_records(root, inputs)?,
        run: RunRecord { command, exit_code },
        outputs: artifact_records(root, outputs)?,
        graph: GraphState {
            parent_snapshot,
            this_snapshot: None,
        },
    };

    let hash = snapshot_hash_value(&snapshot)?;
    snapshot.graph.this_snapshot = Some(hash);
    Ok(snapshot)
}

fn capture_source(root: &Path) -> Result<SourceState> {
    let git_commit = git_output(root, &["rev-parse", "HEAD"]).ok();
    let status = git_output(
        root,
        git_filtered_args(&["status", "--porcelain=v1"]).as_slice(),
    )
    .unwrap_or_default();
    let git_dirty = !status.trim().is_empty();
    let git_status_hash = if git_dirty {
        Some(hash_bytes(status.as_bytes()))
    } else {
        None
    };
    let git_diff_hash = if git_dirty {
        let mut diff_bytes = Vec::new();
        if let Ok(cached) = git_output_bytes(
            root,
            git_filtered_args(&["diff", "--binary", "--cached"]).as_slice(),
        ) {
            diff_bytes.extend_from_slice(b"cached\0");
            diff_bytes.extend_from_slice(&cached);
        }
        if let Ok(worktree) =
            git_output_bytes(root, git_filtered_args(&["diff", "--binary"]).as_slice())
        {
            diff_bytes.extend_from_slice(b"worktree\0");
            diff_bytes.extend_from_slice(&worktree);
        }
        if diff_bytes.is_empty() {
            None
        } else {
            Some(hash_bytes(&diff_bytes))
        }
    } else {
        None
    };

    Ok(SourceState {
        root: root.display().to_string(),
        git_commit,
        git_dirty,
        git_status_hash,
        git_diff_hash,
    })
}

fn git_filtered_args(base: &[&'static str]) -> Vec<&'static str> {
    let mut args = Vec::with_capacity(base.len() + 4);
    args.extend(base.iter().copied());
    args.push("--");
    args.push(".");
    args.push(":(exclude).o-git");
    args.push(":(exclude)O-git.lock");
    args
}

fn capture_environment(root: &Path) -> Result<EnvironmentState> {
    let cwd = env::current_dir()
        .context("reading current directory")?
        .display()
        .to_string();
    let system = format!("{}-{}", env::consts::OS, env::consts::ARCH);
    let shell = env::var("SHELL").ok();
    let nix_flake_lock_hash = optional_path_hash(root, "flake.lock")?;
    let cargo_lock_hash = optional_path_hash(root, "Cargo.lock")?;
    let (python_executable, python_version) = python_info(root);

    Ok(EnvironmentState {
        cwd,
        system,
        shell,
        nix_flake_lock_hash,
        cargo_lock_hash,
        python_executable,
        python_version,
    })
}

fn optional_path_hash(root: &Path, name: &str) -> Result<Option<String>> {
    let path = root.join(name);
    if path.exists() {
        Ok(Some(hash_path(&path)?))
    } else {
        Ok(None)
    }
}

fn python_info(root: &Path) -> (Option<String>, Option<String>) {
    let executable = gitless_command("python3")
        .arg("-c")
        .arg("import sys; print(sys.executable)")
        .current_dir(root)
        .output()
        .ok()
        .and_then(|out| {
            if out.status.success() {
                String::from_utf8(out.stdout).ok()
            } else {
                None
            }
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let version = gitless_command("python3")
        .arg("--version")
        .current_dir(root)
        .output()
        .ok()
        .and_then(|out| {
            if out.status.success() {
                if out.stdout.is_empty() {
                    String::from_utf8(out.stderr).ok()
                } else {
                    String::from_utf8(out.stdout).ok()
                }
            } else {
                None
            }
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    (executable, version)
}

fn artifact_records(root: &Path, paths: Vec<PathBuf>) -> Result<Vec<ArtifactRecord>> {
    paths
        .iter()
        .map(|path| artifact_record(root, path))
        .collect::<Result<Vec<_>>>()
}

fn artifact_record(root: &Path, path: &Path) -> Result<ArtifactRecord> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    if !absolute.exists() {
        bail!("artifact path does not exist: {}", path.display());
    }
    let metadata = fs::symlink_metadata(&absolute)
        .with_context(|| format!("reading metadata for {}", absolute.display()))?;
    let kind = if metadata.file_type().is_symlink() {
        ArtifactKind::Symlink
    } else if metadata.is_dir() {
        ArtifactKind::Directory
    } else if metadata.is_file() {
        ArtifactKind::File
    } else {
        bail!("unsupported artifact kind: {}", absolute.display());
    };
    let size_bytes = if metadata.is_file() {
        Some(metadata.len())
    } else {
        None
    };
    let relative = display_path(root, &absolute);

    Ok(ArtifactRecord {
        path: relative,
        kind,
        hash: hash_path(&absolute)?,
        size_bytes,
    })
}

fn display_path(root: &Path, absolute: &Path) -> String {
    absolute
        .strip_prefix(root)
        .unwrap_or(absolute)
        .display()
        .to_string()
}

fn hash_path(path: &Path) -> Result<String> {
    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if metadata.file_type().is_symlink() {
        let target =
            fs::read_link(path).with_context(|| format!("reading symlink {}", path.display()))?;
        return Ok(hash_bytes(
            format!("symlink\0{}\0", target.display()).as_bytes(),
        ));
    }
    if metadata.is_file() {
        let mut file =
            fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut hasher = Sha256::new();
        hasher.update(b"file\0");
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = file
                .read(&mut buf)
                .with_context(|| format!("reading {}", path.display()))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        return Ok(format_digest(&hasher.finalize()));
    }
    if metadata.is_dir() {
        return hash_directory(path);
    }
    bail!("unsupported path kind: {}", path.display())
}

fn hash_directory(path: &Path) -> Result<String> {
    let mut entries = Vec::new();
    for entry in WalkDir::new(path).follow_links(false).min_depth(1) {
        let entry = entry.with_context(|| format!("walking {}", path.display()))?;
        let entry_path = entry.path().to_path_buf();
        let relative = entry_path
            .strip_prefix(path)
            .with_context(|| format!("relativizing {}", entry_path.display()))?
            .display()
            .to_string();
        entries.push((relative, entry_path));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    hasher.update(b"dir\0");
    for (relative, entry_path) in entries {
        let metadata = fs::symlink_metadata(&entry_path)
            .with_context(|| format!("reading {}", entry_path.display()))?;
        if metadata.file_type().is_symlink() {
            let target = fs::read_link(&entry_path)
                .with_context(|| format!("reading symlink {}", entry_path.display()))?;
            hasher.update(b"symlink\0");
            hasher.update(relative.as_bytes());
            hasher.update(b"\0");
            hasher.update(target.display().to_string().as_bytes());
            hasher.update(b"\0");
        } else if metadata.is_dir() {
            hasher.update(b"dir\0");
            hasher.update(relative.as_bytes());
            hasher.update(b"\0");
        } else if metadata.is_file() {
            hasher.update(b"file\0");
            hasher.update(relative.as_bytes());
            hasher.update(b"\0");
            let digest = hash_path(&entry_path)?;
            hasher.update(digest.as_bytes());
            hasher.update(b"\0");
        }
    }
    Ok(format_digest(&hasher.finalize()))
}

fn hash_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format_digest(&hasher.finalize())
}

fn format_digest(digest: &[u8]) -> String {
    format!("sha256:{}", hex::encode(digest))
}

fn snapshot_hash_value(snapshot: &SnapshotRecord) -> Result<String> {
    let mut canonical = snapshot.clone();
    canonical.graph.this_snapshot = None;
    let bytes = serde_json::to_vec(&canonical).context("serializing canonical snapshot body")?;
    Ok(hash_bytes(&bytes))
}

fn write_snapshot_to_git(
    root: &Path,
    graph_ref: &str,
    update_ref: bool,
    snapshot: &SnapshotRecord,
) -> Result<String> {
    let hash = snapshot_hash_value(snapshot)?;
    let stored_hash = snapshot
        .graph
        .this_snapshot
        .as_deref()
        .ok_or_else(|| anyhow!("snapshot is missing graph.this_snapshot"))?;
    if stored_hash != hash {
        bail!("snapshot hash mismatch before write: expected {hash}, found {stored_hash}");
    }

    let payload = toml::to_string_pretty(snapshot).context("serializing snapshot TOML")?;
    git_o_git_snapshot_stdin(root, graph_ref, update_ref, payload.as_bytes())
}

fn git_o_git_snapshot_stdin(
    root: &Path,
    graph_ref: &str,
    update_ref: bool,
    payload: &[u8],
) -> Result<String> {
    let mut cmd = git_command(root);
    cmd.args(["O-git", "snapshot", "--stdin", "--ref", graph_ref]);
    if !update_ref {
        cmd.arg("--no-update-ref");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running git O-git snapshot --stdin")?;
    child
        .stdin
        .as_mut()
        .ok_or_else(|| anyhow!("missing stdin pipe"))?
        .write_all(payload)
        .context("writing graph payload to git O-git")?;
    let output = child
        .wait_with_output()
        .context("waiting for git O-git snapshot")?;
    if !output.status.success() {
        bail!(
            "git O-git snapshot failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn load_snapshot(root: &Path, graph_ref: &str, target: Option<&str>) -> Result<SnapshotRecord> {
    let raw = load_snapshot_raw(root, graph_ref, target)?;
    toml::from_str(&raw).context("graph object is not a rich O-git TOML snapshot")
}

fn load_snapshot_raw(root: &Path, graph_ref: &str, target: Option<&str>) -> Result<String> {
    if let Some(target) = target {
        let path = PathBuf::from(target);
        if path.exists() {
            return fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()));
        }
        if target == "main" {
            return git_o_git_show(root, graph_ref, None);
        }
        return git_o_git_show(root, graph_ref, Some(target));
    }
    git_o_git_show(root, graph_ref, None)
}

fn git_o_git_show(root: &Path, graph_ref: &str, target: Option<&str>) -> Result<String> {
    let mut cmd = git_command(root);
    cmd.args(["O-git", "show", "--ref", graph_ref]);
    if let Some(target) = target {
        cmd.arg(target);
    }
    let output = cmd.output().context("running git O-git show")?;
    if !output.status.success() {
        bail!(
            "git O-git show failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn current_graph_oid(root: &Path, graph_ref: &str) -> Result<Option<String>> {
    let mut cmd = git_command(root);
    cmd.args(["O-git", "list", "--ref", graph_ref]);
    let output = cmd.output().context("running git O-git list")?;
    if !output.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.split_whitespace().next().map(str::to_string))
}

fn print_diff(old: &SnapshotRecord, new: &SnapshotRecord) -> Result<()> {
    let old_value = serde_json::to_value(old)?;
    let new_value = serde_json::to_value(new)?;
    let mut old_flat = BTreeMap::new();
    let mut new_flat = BTreeMap::new();
    flatten_json("", &old_value, &mut old_flat);
    flatten_json("", &new_value, &mut new_flat);

    let mut changes = 0usize;
    let keys = old_flat
        .keys()
        .chain(new_flat.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    for key in keys {
        if diff_ignored_field(&key) {
            continue;
        }
        let old_value = old_flat.get(&key);
        let new_value = new_flat.get(&key);
        if old_value == new_value {
            continue;
        }
        changes += 1;
        match (old_value, new_value) {
            (Some(old), Some(new)) => println!("~ {key}: {old} -> {new}"),
            (Some(old), None) => println!("- {key}: {old}"),
            (None, Some(new)) => println!("+ {key}: {new}"),
            (None, None) => {}
        }
    }

    if changes == 0 {
        println!("no structural changes");
    }
    Ok(())
}

fn diff_ignored_field(key: &str) -> bool {
    matches!(key, "graph.this_snapshot" | "snapshot.timestamp")
}

fn flatten_json(prefix: &str, value: &Value, out: &mut BTreeMap<String, String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                let next = if prefix.is_empty() {
                    key.to_string()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten_json(&next, value, out);
            }
        }
        Value::Array(values) => {
            for (idx, value) in values.iter().enumerate() {
                flatten_json(&format!("{prefix}[{idx}]"), value, out);
            }
        }
        Value::String(s) => {
            out.insert(prefix.to_string(), s.to_string());
        }
        Value::Number(n) => {
            out.insert(prefix.to_string(), n.to_string());
        }
        Value::Bool(b) => {
            out.insert(prefix.to_string(), b.to_string());
        }
        Value::Null => {
            out.insert(prefix.to_string(), "null".to_string());
        }
    }
}

fn fsck_snapshot(root: &Path, snapshot: &SnapshotRecord) -> Result<()> {
    let expected = snapshot_hash_value(snapshot)?;
    let found = snapshot
        .graph
        .this_snapshot
        .as_deref()
        .ok_or_else(|| anyhow!("snapshot is missing graph.this_snapshot"))?;
    let mut errors = 0usize;
    let mut warnings = 0usize;

    if expected == found {
        println!("ok self-hash {found}");
    } else {
        errors += 1;
        eprintln!("error self-hash mismatch: expected {expected}, found {found}");
    }

    if let Some(parent) = snapshot.graph.parent_snapshot.as_deref() {
        if git_cat_file_exists(root, parent) {
            println!("ok parent {parent}");
        } else {
            warnings += 1;
            eprintln!("warning parent graph object not present locally: {parent}");
        }
    }

    for artifact in snapshot.inputs.iter().chain(snapshot.outputs.iter()) {
        let path = root.join(&artifact.path);
        if !path.exists() {
            warnings += 1;
            eprintln!("warning artifact not present locally: {}", artifact.path);
            continue;
        }
        let current_hash = hash_path(&path)?;
        if current_hash == artifact.hash {
            println!("ok artifact {} {}", artifact.path, artifact.hash);
        } else {
            errors += 1;
            eprintln!(
                "error artifact hash mismatch: {} expected {}, found {}",
                artifact.path, artifact.hash, current_hash
            );
        }
    }

    if errors > 0 {
        bail!("fsck failed with {errors} error(s) and {warnings} warning(s)");
    }
    println!("fsck passed with {warnings} warning(s)");
    Ok(())
}

fn git_cat_file_exists(root: &Path, object: &str) -> bool {
    git_command(root)
        .args(["cat-file", "-e", object])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn git_output(root: &Path, args: &[&str]) -> Result<String> {
    let bytes = git_output_bytes(root, args)?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}

fn git_output_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = git_command(root)
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

fn git_command(root: &Path) -> Command {
    let mut command = Command::new(git_program());
    command.current_dir(root);
    command
}

fn git_program() -> OsString {
    if let Some(path) = env::var_os("OGIT_GIT") {
        return path;
    }
    if let Some(path) = nearby_git_wrapper() {
        return path.into_os_string();
    }
    OsString::from("git")
}

fn nearby_git_wrapper() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let git_root = exe.parent()?.parent()?.parent()?.parent()?;
    let wrapper = git_root.join("bin-wrappers").join("git");
    if wrapper.exists() {
        Some(wrapper)
    } else {
        None
    }
}

fn gitless_command(program: &str) -> Command {
    Command::new(program)
}

fn render_command(command: &[OsString]) -> String {
    command
        .iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

fn run_child(root: &Path, command: &[OsString]) -> Result<i32> {
    let (program, args) = command
        .split_first()
        .ok_or_else(|| anyhow!("missing command to run"))?;
    let status = Command::new(program)
        .args(args)
        .current_dir(root)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .with_context(|| format!("running {}", program.to_string_lossy()))?;
    Ok(status.code().unwrap_or(1))
}

// ============================================================================
// Pure CLI TUI Frontend - "Copper Ledger"
// Bold, distinctive terminal UI for exploring O-git snapshot graphs.
// Keyboard driven. No web. Matches the "debug past runs" + scale goals.
// ============================================================================

fn run_tui(root: &Path, graph_ref: &str) -> Result<()> {
    // Load full chain once (follows parent_snapshot links)
    let mut chain: Vec<(String, SnapshotRecord)> = Vec::new();
    if let Some(mut oid) = current_graph_oid(root, graph_ref)? {
        let mut seen = std::collections::HashSet::new();
        while seen.insert(oid.clone()) {
            let snap = load_snapshot(root, graph_ref, Some(&oid))?;
            chain.push((oid.clone(), snap.clone()));
            if let Some(p) = &snap.graph.parent_snapshot {
                oid = p.clone();
            } else {
                break;
            }
            if chain.len() > 512 {
                break;
            }
        }
    }
    chain.reverse(); // oldest first

    if chain.is_empty() {
        println!("No graph ref yet: {}", graph_ref);
        return Ok(());
    }

    // Setup raw terminal
    enable_raw_mode().context("enabling raw mode")?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen).context("entering alternate screen")?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).context("creating terminal")?;

    // App state
    let mut selected: usize = chain.len().saturating_sub(1); // start at tip (newest)
    let mut compare_idx: Option<usize> = None;
    let mut fsck_log: Vec<String> = vec![];
    let mut show_diff: bool = false;
    let mut status_msg: String = "↑↓ navigate  f:fsck  d:diff  q:quit  enter:detail".to_string();

    // Main loop
    loop {
        // Draw
        terminal.draw(|f| {
            let area = f.area();
            let chunks = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
                .split(area);

            // Left: chain list (ledger)
            let list_items: Vec<ListItem> = chain
                .iter()
                .enumerate()
                .map(|(i, (oid, snap))| {
                    let is_sel = i == selected;
                    let is_cmp = compare_idx == Some(i);
                    let prefix = if is_sel { "▶ " } else if is_cmp { "◀ " } else { "  " };
                    let dirty = if snap.source.git_dirty { " ●" } else { "" };
                    let exit = match snap.run.exit_code {
                        Some(0) => " ✓",
                        Some(c) => " ✕",
                        None => "",
                    };
                    let line = format!(
                        "{}{}  {}",
                        prefix,
                        &oid[..7.min(oid.len())],
                        snap.snapshot.intent
                    );
                    let style = if is_sel {
                        Style::default().fg(THEME_COPPER).add_modifier(Modifier::BOLD)
                    } else if is_cmp {
                        Style::default().fg(THEME_STEEL)
                    } else {
                        Style::default().fg(THEME_FG)
                    };
                    ListItem::new(line).style(style)
                })
                .collect();

            let list = List::new(list_items)
                .block(
                    Block::default()
                        .title(" CHAIN OF CUSTODY ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(THEME_COPPER))
                        .style(Style::default().bg(THEME_BG).fg(THEME_FG)),
                )
                .highlight_style(Style::default().fg(THEME_COPPER));

            f.render_widget(list, chunks[0]);

            // Right: detail view
            let (oid, snap) = &chain[selected];
            let mut detail_lines: Vec<Line> = vec![];

            // If we have fsck output, surface the most recent results (pure CLI feedback)
            if !fsck_log.is_empty() {
                detail_lines.push(Line::from(Span::styled("FSCK RESULTS", Style::default().fg(THEME_COPPER).add_modifier(Modifier::BOLD))));
                for line in fsck_log.iter().rev().take(8).rev() {
                    let style = if line.contains("error") || line.contains("mismatch") {
                        Style::default().fg(THEME_VERMILION)
                    } else if line.contains("ok") {
                        Style::default().fg(THEME_VERDANT)
                    } else {
                        Style::default().fg(THEME_MUTED)
                    };
                    detail_lines.push(Line::from(Span::styled(line.clone(), style)));
                }
                detail_lines.push(Line::from(""));
            }

            // Header
            detail_lines.push(Line::from(vec![
                Span::styled("SPECIMEN ", Style::default().fg(THEME_MUTED)),
                Span::styled(&oid[..7.min(oid.len())], Style::default().fg(THEME_COPPER).add_modifier(Modifier::BOLD)),
            ]));
            detail_lines.push(Line::from(Span::styled(
                &snap.snapshot.intent,
                Style::default().fg(THEME_FG).add_modifier(Modifier::BOLD),
            )));
            detail_lines.push(Line::from(Span::styled(
                &snap.snapshot.timestamp,
                Style::default().fg(THEME_MUTED),
            )));
            detail_lines.push(Line::from(""));

            // Source
            detail_lines.push(Line::from(Span::styled("SOURCE", Style::default().fg(THEME_STEEL))));
            detail_lines.push(Line::from(format!("  commit  {}", snap.source.git_commit.as_deref().unwrap_or("—"))));
            detail_lines.push(Line::from(format!("  dirty   {}", snap.source.git_dirty)));
            if let Some(h) = &snap.source.git_status_hash {
                detail_lines.push(Line::from(format!("  status  {}", &h[..16])));
            }
            detail_lines.push(Line::from(""));

            // Run
            detail_lines.push(Line::from(Span::styled("RUN", Style::default().fg(THEME_STEEL))));
            if let Some(cmd) = &snap.run.command {
                detail_lines.push(Line::from(format!("  $ {}", cmd)));
            }
            if let Some(code) = snap.run.exit_code {
                let cstyle = if code == 0 { Style::default().fg(THEME_VERDANT) } else { Style::default().fg(THEME_VERMILION) };
                detail_lines.push(Line::from(vec![Span::raw("  exit "), Span::styled(code.to_string(), cstyle)]));
            }
            detail_lines.push(Line::from(""));

            // Artifacts (inputs + outputs)
            detail_lines.push(Line::from(Span::styled("ARTIFACTS", Style::default().fg(THEME_STEEL))));
            for art in snap.inputs.iter().chain(snap.outputs.iter()) {
                let icon = match art.kind {
                    ArtifactKind::Directory => "◫",
                    ArtifactKind::Symlink => "↗",
                    ArtifactKind::File => "•",
                };
                detail_lines.push(Line::from(format!(
                    "  {} {}  {}",
                    icon,
                    art.path,
                    &art.hash[..min(art.hash.len(), 18)]
                )));
            }
            if snap.inputs.is_empty() && snap.outputs.is_empty() {
                detail_lines.push(Line::from("  (none)"));
            }

            let detail = Paragraph::new(detail_lines)
                .block(
                    Block::default()
                        .title(" EXAMINATION ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(THEME_COPPER))
                        .style(Style::default().bg(THEME_BG).fg(THEME_FG)),
                )
                .wrap(Wrap { trim: true });

            f.render_widget(detail, chunks[1]);

            // Bottom status
            let status_area = Rect {
                x: area.x,
                y: area.height.saturating_sub(1),
                width: area.width,
                height: 1,
            };
            let status = Paragraph::new(status_msg.clone())
                .style(Style::default().fg(THEME_MUTED).bg(THEME_BG));
            f.render_widget(status, status_area);
        })?;

        // Event handling
        if event::poll(std::time::Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Esc => break,
                        KeyCode::Up | KeyCode::Char('k') => {
                            if selected > 0 {
                                selected -= 1;
                            }
                            fsck_log.clear();
                            show_diff = false;
                            status_msg = "↑↓ navigate  f:fsck  d:diff  q:quit".into();
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            if selected + 1 < chain.len() {
                                selected += 1;
                            }
                            fsck_log.clear();
                            show_diff = false;
                            status_msg = "↑↓ navigate  f:fsck  d:diff  q:quit".into();
                        }
                        KeyCode::Char('f') => {
                            // Run fsck with visual feedback (parallel where possible)
                            let (oid, snap) = &chain[selected];
                            fsck_log.clear();
                            fsck_log.push(format!("verifying {}", &oid[..7]));
                            status_msg = "running fsck (parallel artifacts)...".into();

                            // Perform verification using rayon for artifacts (scale)
                            let expected = snapshot_hash_value(snap).unwrap_or_default();
                            let found = snap.graph.this_snapshot.as_deref().unwrap_or("");
                            if expected == found {
                                fsck_log.push("ok self-hash".to_string());
                            } else {
                                fsck_log.push("error self-hash mismatch".to_string());
                            }

                            if let Some(parent) = &snap.graph.parent_snapshot {
                                // cheap parent check
                                fsck_log.push(format!("parent {}", &parent[..7]));
                            }

                            // Parallel artifact re-hash
                            use rayon::prelude::*;
                            let artifacts: Vec<_> = snap.inputs.iter().chain(snap.outputs.iter()).collect();
                            let results: Vec<_> = artifacts.par_iter().map(|art| {
                                let p = root.join(&art.path);
                                if !p.exists() {
                                    (art.path.clone(), "missing".to_string())
                                } else {
                                    match hash_path(&p) {
                                        Ok(h) if h == art.hash => (art.path.clone(), "ok".to_string()),
                                        Ok(h) => (art.path.clone(), format!("mismatch {}", &h[..12])),
                                        Err(e) => (art.path.clone(), format!("error {}", e)),
                                    }
                                }
                            }).collect();

                            for (path, res) in results {
                                fsck_log.push(format!("  {} {}", path, res));
                            }

                            status_msg = "fsck complete — any key to dismiss log".into();
                        }
                        KeyCode::Char('d') => {
                            if let Some(c) = compare_idx {
                                if c != selected {
                                    // perform diff
                                    let old = &chain[c].1;
                                    let new = &chain[selected].1;
                                    // reuse the diff logic
                                    let mut out = String::new();
                                    // simplified: use existing print_diff but capture? For now basic
                                    out.push_str(&format!("diff {} -> {}\n", &chain[c].0[..7], &chain[selected].0[..7]));
                                    // quick structural
                                    if old.snapshot.intent != new.snapshot.intent {
                                        out.push_str(&format!("  intent: {} -> {}\n", old.snapshot.intent, new.snapshot.intent));
                                    }
                                    if old.source.git_dirty != new.source.git_dirty {
                                        out.push_str(&format!("  dirty: {} -> {}\n", old.source.git_dirty, new.source.git_dirty));
                                    }
                                    status_msg = out.lines().next().unwrap_or("diff ready").to_string();
                                    show_diff = true;
                                }
                            } else {
                                compare_idx = Some(selected);
                                status_msg = "compare target set — press d on another to diff".into();
                            }
                        }
                        KeyCode::Enter => {
                            // just focus detail (already shown)
                            status_msg = format!("viewing {}", &chain[selected].0[..7]);
                        }
                        KeyCode::Char('r') => {
                            // reload chain
                            // simplistic: just re-walk
                            chain.clear();
                            if let Some(mut oid) = current_graph_oid(root, graph_ref)? {
                                let mut seen = std::collections::HashSet::new();
                                while seen.insert(oid.clone()) {
                                    if let Ok(snap) = load_snapshot(root, graph_ref, Some(&oid)) {
                                        chain.push((oid.clone(), snap.clone()));
                                        if let Some(p) = &snap.graph.parent_snapshot {
                                            oid = p.clone();
                                        } else { break; }
                                    } else { break; }
                                }
                            }
                            chain.reverse();
                            selected = chain.len().saturating_sub(1);
                            status_msg = "refreshed".into();
                        }
                        _ => {}
                    }
                }
            }
        }

        // If fsck log is active, wait for key to clear? For simplicity we keep it in status.
        // In real TUI we'd draw a popup on fsck, but this keeps code contained.
    }

    // Restore terminal
    disable_raw_mode().ok();
    execute!(terminal.backend_mut(), LeaveAlternateScreen).ok();
    terminal.show_cursor().ok();

    Ok(())
}

fn min(a: usize, b: usize) -> usize {
    if a < b { a } else { b }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot(this_snapshot: Option<&str>) -> SnapshotRecord {
        SnapshotRecord {
            snapshot: SnapshotMeta {
                schema_version: "0.2".to_string(),
                timestamp: "2026-06-29T12:00:00Z".to_string(),
                intent: "test".to_string(),
            },
            source: SourceState {
                root: "/tmp/project".to_string(),
                git_commit: Some("abc".to_string()),
                git_dirty: false,
                git_status_hash: None,
                git_diff_hash: None,
            },
            environment: EnvironmentState {
                cwd: "/tmp/project".to_string(),
                system: "test".to_string(),
                shell: None,
                nix_flake_lock_hash: None,
                cargo_lock_hash: None,
                python_executable: None,
                python_version: None,
            },
            inputs: Vec::new(),
            run: RunRecord {
                command: None,
                exit_code: None,
            },
            outputs: Vec::new(),
            graph: GraphState {
                parent_snapshot: None,
                this_snapshot: this_snapshot.map(str::to_string),
            },
        }
    }

    #[test]
    fn snapshot_hash_ignores_this_snapshot() {
        let a = sample_snapshot(None);
        let b = sample_snapshot(Some("sha256:not-the-real-hash"));
        assert_eq!(
            snapshot_hash_value(&a).unwrap(),
            snapshot_hash_value(&b).unwrap()
        );
    }

    #[test]
    fn flatten_json_records_nested_values() {
        let value = serde_json::json!({"a": {"b": [1, true, "x"]}});
        let mut flat = BTreeMap::new();
        flatten_json("", &value, &mut flat);
        assert_eq!(flat.get("a.b[0]").unwrap(), "1");
        assert_eq!(flat.get("a.b[1]").unwrap(), "true");
        assert_eq!(flat.get("a.b[2]").unwrap(), "x");
    }
}
