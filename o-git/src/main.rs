use anyhow::{anyhow, bail, Context, Result};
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
use walkdir::{DirEntry, WalkDir};

use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, Paragraph, Wrap},
    Terminal,
};

const DEFAULT_GRAPH_REF: &str = "refs/graphs/main";

const SEMANTIC_DEMO_SOURCE: &str = r#"#!/usr/bin/env O
# O-Git semantic receipt demo: What Compilation Forgets.
#
# ogit: group normalize_pipeline
# ogit: policy lazy
# ogit: invariant output_count == input_count
# ogit: effects read examples/group_pipeline/input.txt write examples/group_pipeline/output.txt
# ogit: steps load -> normalize -> emit
# ogit: intent normalize only when requested

let load_data = python{defer,fs_read}^(
with open("examples/group_pipeline/input.txt", "r", encoding="utf-8") as f:
    __oval_result__ = [float(x) for x in f.read().split()]
)_python{defer,fs_read}

let normalize_data = python{defer}^(
values = [1, 2, 3, 4, 5]
scale = max(values)
__oval_result__ = [round(v / scale, 2) for v in values]
)_python{defer}

let emit_result = python{defer,fs_write}^(
values = [0.20, 0.40, 0.60, 0.80, 1.00]
with open("examples/group_pipeline/output.txt", "w", encoding="utf-8") as f:
    f.write("normalized: " + str(values) + "\n")
__oval_result__ = "normalized: " + str(values)
)_python{defer,fs_write}

let normalize_pipeline = lazy(batch($load_data, $normalize_data, $emit_result))
"#;

const SEMANTIC_DEMO_EAGER_SOURCE: &str = r#"#!/usr/bin/env O
# O-Git semantic receipt demo: What Compilation Forgets.
#
# ogit: group normalize_pipeline
# ogit: policy eager
# ogit: invariant output_count == input_count
# ogit: effects read examples/group_pipeline/input.txt write examples/group_pipeline/output.txt
# ogit: steps load -> normalize -> emit
# ogit: intent normalize during construction rather than on demand

let load_data = python{defer,fs_read}^(
with open("examples/group_pipeline/input.txt", "r", encoding="utf-8") as f:
    __oval_result__ = [float(x) for x in f.read().split()]
)_python{defer,fs_read}

let normalize_data = python{defer}^(
values = [1, 2, 3, 4, 5]
scale = max(values)
__oval_result__ = [round(v / scale, 2) for v in values]
)_python{defer}

let emit_result = python{defer,fs_write}^(
values = [0.20, 0.40, 0.60, 0.80, 1.00]
with open("examples/group_pipeline/output.txt", "w", encoding="utf-8") as f:
    f.write("normalized: " + str(values) + "\n")
__oval_result__ = "normalized: " + str(values)
)_python{defer,fs_write}

let normalize_pipeline = batch($load_data, $normalize_data, $emit_result)
"#;

const SEMANTIC_DEMO_INPUT: &str = "1 2 3 4 5\n";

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
#[command(name = "ogit")]
#[command(bin_name = "ogit")]
#[command(
    about = "Understand, snapshot, and verify project state through Git-backed O-git graphs."
)]
#[command(
    long_about = "ogit is a lightweight frontend for understanding a project and capturing reproducible snapshots.\n\
It can inspect a repo, summarize O-lang semantic declarations, find saved receipts and visible graphs,\n\
record git state, environment, and artifact hashes, then store snapshots as blobs under refs/graphs/main\n\
or a custom ref using the underlying 'git O-git' plumbing.\n\n\
Start with `ogit info`. Most commands work with almost no flags because intent is auto-derived\n\
and root defaults to the current directory.",
    after_help = "\
Common commands:
  ogit info                         Read-only project understanding report
  ogit info --json                  Same report as JSON
  ogit info --max-files 1000        Optional cap for language and directory counts
  ogit demo semantic-receipt        Build the semantic receipt demo and visible graph
  ogit snapshot --intent \"label\"    Capture the current repo state
  ogit run -- <command>             Run a command, then snapshot the result

Aliases:
  ogit info, ogit inspect, and ogit u are aliases for ogit understand.
"
)]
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

    /// Explain a repo or directory in O-git terms.
    ///
    /// Scans source-like files, manifests, O-lang semantic declarations,
    /// receipts, and graph artifacts. This is a read-only orientation command
    /// for quickly understanding an unfamiliar checkout.
    #[command(visible_alias = "info", visible_alias = "inspect", visible_alias = "u")]
    Understand {
        /// Repo, directory, or file to inspect (defaults to current directory)
        #[arg(default_value = ".", value_name = "PATH")]
        path: PathBuf,

        /// Limit source files inspected for language and directory counts.
        #[arg(long, value_name = "N")]
        max_files: Option<usize>,

        /// Graph ref to inspect when PATH is inside a Git repo.
        #[arg(long, default_value = DEFAULT_GRAPH_REF, value_name = "REF")]
        graph_ref: String,

        /// Print the report as JSON for scripts.
        #[arg(long)]
        json: bool,
    },

    /// Run built-in O-git demonstrations.
    Demo {
        #[command(subcommand)]
        command: DemoCommand,
    },

    /// Compare two O-lang semantic declaration files, not just text.
    DiffSemantic {
        /// Earlier .O source.
        old: PathBuf,

        /// Later .O source.
        new: PathBuf,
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
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            required = true,
            value_name = "CMD..."
        )]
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

#[derive(Subcommand)]
enum DemoCommand {
    /// Build, run, and receipt the tiny group pipeline demo.
    SemanticReceipt,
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

#[derive(Debug, Serialize)]
struct UnderstandReport {
    requested_path: String,
    root: String,
    graph_ref: String,
    git: UnderstandGit,
    counts: UnderstandCounts,
    languages: Vec<LanguageSummary>,
    top_directories: Vec<DirectorySummary>,
    manifests: Vec<ManifestSummary>,
    semantic_sources: Vec<SemanticSourceSummary>,
    receipts: Vec<ReceiptSummary>,
    graph_artifacts: Vec<String>,
    advice: Vec<String>,
    warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
struct UnderstandGit {
    is_repo: bool,
    branch: Option<String>,
    commit: Option<String>,
    dirty: bool,
    status_entries: usize,
    graph_tip: Option<String>,
}

#[derive(Debug, Serialize)]
struct UnderstandCounts {
    files_scanned: usize,
    directories_seen: usize,
    max_files: Option<usize>,
    truncated: bool,
}

#[derive(Debug, Serialize)]
struct LanguageSummary {
    language: String,
    files: usize,
}

#[derive(Debug, Serialize)]
struct DirectorySummary {
    path: String,
    files: usize,
}

#[derive(Debug, Serialize)]
struct ManifestSummary {
    path: String,
    kind: String,
}

#[derive(Debug, Serialize)]
struct SemanticSourceSummary {
    path: String,
    declarations: BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
struct ReceiptSummary {
    path: String,
    artifact: Option<String>,
    source: Option<String>,
    graph_html: Option<String>,
    graph_dot: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SemanticDemoProgram {
    group: String,
    policy: String,
    invariant: String,
    effects: SemanticEffects,
    steps: Vec<String>,
    intent: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct SemanticEffects {
    read: String,
    write: String,
}

#[derive(Serialize)]
struct SemanticReceipt<'a> {
    artifact: &'static str,
    source: String,
    lowered_target: String,
    executable: String,
    graph_html: String,
    graph_dot: String,
    group: SemanticReceiptGroup<'a>,
    program_output: &'a str,
    preserved: Vec<String>,
    lowered: Vec<String>,
    erased: Vec<String>,
    assumed: Vec<String>,
    runtime_implications: Vec<String>,
    semantic_cost: SemanticCost,
}

#[derive(Serialize)]
struct SemanticReceiptGroup<'a> {
    name: &'a str,
    policy: &'a str,
    invariant: &'a str,
    effects: &'a SemanticEffects,
    steps: &'a [String],
    intent: &'a str,
}

#[derive(Serialize)]
struct SemanticCost {
    coordination: &'static str,
    type_shape: &'static str,
    effect_safety: &'static str,
    intent_preservation: &'static str,
}

#[derive(Clone, Debug)]
struct SemanticChange {
    category: &'static str,
    subject: String,
    before: String,
    after: String,
    meaning: String,
    implications: Vec<String>,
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
        Commands::Understand {
            path,
            max_files,
            graph_ref,
            json,
        } => {
            let report = build_understand_report(&path, &graph_ref, max_files)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_understand_report(&report);
            }
        }
        Commands::Demo {
            command: DemoCommand::SemanticReceipt,
        } => {
            run_semantic_receipt_demo()?;
        }
        Commands::DiffSemantic { old, new } => {
            let old_source =
                fs::read_to_string(&old).with_context(|| format!("reading {}", old.display()))?;
            let new_source =
                fs::read_to_string(&new).with_context(|| format!("reading {}", new.display()))?;
            let old_program = parse_semantic_demo_program(&old_source)
                .with_context(|| format!("parsing {}", old.display()))?;
            let new_program = parse_semantic_demo_program(&new_source)
                .with_context(|| format!("parsing {}", new.display()))?;
            print_semantic_diff(&old, &new, &old_program, &new_program);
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

struct SemanticDemoPaths {
    source: PathBuf,
    eager_source: PathBuf,
    input: PathBuf,
    generated_dir: PathBuf,
    c_target: PathBuf,
    executable: PathBuf,
    graph_html: PathBuf,
    graph_dot: PathBuf,
    receipt_dir: PathBuf,
    receipt: PathBuf,
}

impl SemanticDemoPaths {
    fn new(root: &Path) -> Self {
        let example_dir = semantic_demo_dir(root);
        let generated_dir = example_dir.join("generated");
        let receipt_dir = root.join(".ogit/receipts");
        Self {
            source: example_dir.join("main.O"),
            eager_source: example_dir.join("main.eager.O"),
            input: example_dir.join("input.txt"),
            generated_dir: generated_dir.clone(),
            c_target: generated_dir.join("normalize_pipeline.c"),
            executable: generated_dir.join(executable_name("normalize_pipeline")),
            graph_html: generated_dir.join("semantic_graph.html"),
            graph_dot: generated_dir.join("semantic_graph.dot"),
            receipt_dir: receipt_dir.clone(),
            receipt: receipt_dir.join("semantic-receipt-001.json"),
        }
    }
}

fn run_semantic_receipt_demo() -> Result<()> {
    let root = semantic_demo_root()?;
    let paths = SemanticDemoPaths::new(&root);
    ensure_semantic_demo_files(&paths)?;

    let source = fs::read_to_string(&paths.source)
        .with_context(|| format!("reading {}", paths.source.display()))?;
    let program = parse_semantic_demo_program(&source)?;

    fs::create_dir_all(&paths.generated_dir)?;
    fs::create_dir_all(&paths.receipt_dir)?;

    println!("O-Git Semantic Receipt Demo");
    println!();
    println!("1. Building {}", display_path(&root, &paths.source));
    println!("2. Lowering O-Lang group -> C target");
    write_semantic_c_lowering(&program, &paths.c_target)?;

    println!("3. Running compiled artifact");
    compile_semantic_c(&paths.c_target, &paths.executable)?;
    let program_output = run_semantic_executable(&root, &paths.executable)?;
    println!("4. Building visible semantic graph");
    write_semantic_demo_graph(&program, &paths.graph_dot, &paths.graph_html)?;

    println!();
    println!("Program output:");
    println!("{}", program_output.trim_end());
    println!();

    let receipt = build_semantic_receipt(&root, &paths, &program, program_output.trim_end());
    let receipt_json = serde_json::to_string_pretty(&receipt).context("serializing receipt")?;
    fs::write(&paths.receipt, receipt_json)
        .with_context(|| format!("writing {}", paths.receipt.display()))?;

    print_semantic_receipt(&root, &paths.receipt, &receipt);

    let eager_source = fs::read_to_string(&paths.eager_source)
        .with_context(|| format!("reading {}", paths.eager_source.display()))?;
    let eager_program = parse_semantic_demo_program(&eager_source)?;
    println!();
    println!("Semantic diff sample:");
    println!(
        "  O-git diff-semantic {} {}",
        display_path(&root, &paths.source),
        display_path(&root, &paths.eager_source)
    );
    println!();
    print_semantic_diff(&paths.source, &paths.eager_source, &program, &eager_program);

    Ok(())
}

fn semantic_demo_dir(root: &Path) -> PathBuf {
    root.join("examples/group_pipeline")
}

fn semantic_demo_root() -> Result<PathBuf> {
    let mut dir = env::current_dir().context("reading current directory")?;
    loop {
        if dir.join(".git").exists() && dir.join("o-git/Cargo.toml").exists() {
            return Ok(dir);
        }
        if !dir.pop() {
            bail!("could not find O-git repository root from current directory");
        }
    }
}

fn ensure_semantic_demo_files(paths: &SemanticDemoPaths) -> Result<()> {
    let example_dir = paths
        .source
        .parent()
        .context("semantic demo source path has no parent")?;
    fs::create_dir_all(example_dir)?;
    write_if_missing(&paths.source, SEMANTIC_DEMO_SOURCE)?;
    write_if_missing(&paths.eager_source, SEMANTIC_DEMO_EAGER_SOURCE)?;
    write_if_missing(&paths.input, SEMANTIC_DEMO_INPUT)?;
    Ok(())
}

fn write_if_missing(path: &Path, content: &str) -> Result<()> {
    if !path.exists() {
        fs::write(path, content).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

fn parse_semantic_demo_program(source: &str) -> Result<SemanticDemoProgram> {
    let mut group = None;
    let mut policy = None;
    let mut invariant = None;
    let mut effects = None;
    let mut steps = None;
    let mut intent = None;

    for line in source.lines() {
        let Some(rest) = line.trim().strip_prefix("# ogit: ") else {
            continue;
        };
        if let Some(value) = rest.strip_prefix("group ") {
            group = Some(value.trim().to_string());
        } else if let Some(value) = rest.strip_prefix("policy ") {
            policy = Some(value.trim().to_string());
        } else if let Some(value) = rest.strip_prefix("invariant ") {
            invariant = Some(value.trim().to_string());
        } else if let Some(value) = rest.strip_prefix("effects ") {
            effects = Some(parse_semantic_effects(value)?);
        } else if let Some(value) = rest.strip_prefix("steps ") {
            steps = Some(
                value
                    .split("->")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect::<Vec<_>>(),
            );
        } else if let Some(value) = rest.strip_prefix("intent ") {
            intent = Some(value.trim().to_string());
        }
    }

    let program = SemanticDemoProgram {
        group: group.context("missing `# ogit: group ...` declaration")?,
        policy: policy.context("missing `# ogit: policy ...` declaration")?,
        invariant: invariant.context("missing `# ogit: invariant ...` declaration")?,
        effects: effects.context("missing `# ogit: effects ...` declaration")?,
        steps: steps.context("missing `# ogit: steps ...` declaration")?,
        intent: intent.context("missing `# ogit: intent ...` declaration")?,
    };

    if program.steps.len() < 2 {
        bail!("semantic receipt demo needs at least two ordered steps");
    }

    Ok(program)
}

fn parse_semantic_effects(value: &str) -> Result<SemanticEffects> {
    let mut read = None;
    let mut write = None;
    let parts = value.split_whitespace().collect::<Vec<_>>();
    let mut i = 0;
    while i < parts.len() {
        match parts[i] {
            "read" => {
                read = Some(
                    parts
                        .get(i + 1)
                        .context("effects declaration has `read` without a path")?
                        .to_string(),
                );
                i += 2;
            }
            "write" => {
                write = Some(
                    parts
                        .get(i + 1)
                        .context("effects declaration has `write` without a path")?
                        .to_string(),
                );
                i += 2;
            }
            _ => i += 1,
        }
    }

    Ok(SemanticEffects {
        read: read.context("effects declaration missing `read PATH`")?,
        write: write.context("effects declaration missing `write PATH`")?,
    })
}

fn write_semantic_c_lowering(program: &SemanticDemoProgram, target: &Path) -> Result<()> {
    let source = format!(
        r#"#include <stdio.h>
#include <stdlib.h>

static void print_values(FILE *stream, const double *values, int count) {{
    fputs("normalized: [", stream);
    for (int i = 0; i < count; ++i) {{
        fprintf(stream, "%.2f", values[i]);
        if (i + 1 < count) {{
            fputs(", ", stream);
        }}
    }}
    fputs("]", stream);
}}

int main(void) {{
    const char *input_path = "{read_path}";
    const char *output_path = "{write_path}";
    FILE *input = fopen(input_path, "r");
    if (!input) {{
        perror(input_path);
        return 1;
    }}

    double input_values[64];
    int input_count = 0;
    while (input_count < 64 && fscanf(input, "%lf", &input_values[input_count]) == 1) {{
        input_count += 1;
    }}
    fclose(input);

    if (input_count == 0) {{
        fprintf(stderr, "no input values found in %s\n", input_path);
        return 1;
    }}

    double max_value = input_values[0];
    for (int i = 1; i < input_count; ++i) {{
        if (input_values[i] > max_value) {{
            max_value = input_values[i];
        }}
    }}
    if (max_value == 0.0) {{
        fprintf(stderr, "cannot normalize by zero\n");
        return 1;
    }}

    double output_values[64];
    for (int i = 0; i < input_count; ++i) {{
        output_values[i] = input_values[i] / max_value;
    }}

    FILE *output = fopen(output_path, "w");
    if (!output) {{
        perror(output_path);
        return 1;
    }}

    print_values(stdout, output_values, input_count);
    fputc('\n', stdout);
    print_values(output, output_values, input_count);
    fputc('\n', output);
    fclose(output);

    return 0;
}}
"#,
        read_path = c_escape(&program.effects.read),
        write_path = c_escape(&program.effects.write),
    );
    fs::write(target, source).with_context(|| format!("writing {}", target.display()))?;
    Ok(())
}

fn compile_semantic_c(c_target: &Path, executable: &Path) -> Result<()> {
    let compiler = env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let status = Command::new(&compiler)
        .arg("-std=c17")
        .arg("-O2")
        .arg("-Wall")
        .arg("-Wextra")
        .arg(c_target)
        .arg("-o")
        .arg(executable)
        .status()
        .with_context(|| format!("spawning C compiler `{compiler}`"))?;
    if !status.success() {
        bail!("C lowering failed to compile with `{compiler}`");
    }
    Ok(())
}

fn run_semantic_executable(root: &Path, executable: &Path) -> Result<String> {
    let output = Command::new(executable)
        .current_dir(root)
        .output()
        .with_context(|| format!("running {}", executable.display()))?;
    if !output.status.success() {
        bail!(
            "compiled artifact failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout).context("compiled artifact produced non-UTF-8 stdout")
}

fn build_semantic_receipt<'a>(
    root: &Path,
    paths: &SemanticDemoPaths,
    program: &'a SemanticDemoProgram,
    program_output: &'a str,
) -> SemanticReceipt<'a> {
    SemanticReceipt {
        artifact: "O-Git Semantic Receipt Demo",
        source: display_path(root, &paths.source),
        lowered_target: display_path(root, &paths.c_target),
        executable: display_path(root, &paths.executable),
        graph_html: display_path(root, &paths.graph_html),
        graph_dot: display_path(root, &paths.graph_dot),
        group: SemanticReceiptGroup {
            name: &program.group,
            policy: &program.policy,
            invariant: &program.invariant,
            effects: &program.effects,
            steps: &program.steps,
            intent: &program.intent,
        },
        program_output,
        preserved: vec![
            format!("data dependency order: {}", program.steps.join(" -> ")),
            "input/output numeric type shape".to_string(),
            "deterministic numeric computation".to_string(),
        ],
        lowered: vec![
            format!("group `{}` -> C function sequence", program.group),
            "declared effects -> runtime file calls".to_string(),
        ],
        erased: vec![
            format!("{} execution policy", program.policy),
            "explicit group boundary".to_string(),
            format!("invariant: {}", program.invariant),
            format!("author-level intent: `{}`", program.intent),
        ],
        assumed: vec![
            "filesystem access exists at runtime".to_string(),
            "target runtime does not enforce group policy".to_string(),
            "invariant remains a receipt fact unless checked externally".to_string(),
        ],
        runtime_implications: vec![
            "compiled C preserves the result but cannot natively carry the group contract"
                .to_string(),
            "effect timing is now a property of ordinary file calls".to_string(),
        ],
        semantic_cost: SemanticCost {
            coordination: "high",
            type_shape: "low",
            effect_safety: "medium",
            intent_preservation: "low",
        },
    }
}

fn print_semantic_receipt(root: &Path, receipt_path: &Path, receipt: &SemanticReceipt<'_>) {
    println!("O-Git semantic receipt:");
    println!();
    print_semantic_section("PRESERVED", &receipt.preserved);
    print_semantic_section("LOWERED", &receipt.lowered);
    print_semantic_section("ERASED", &receipt.erased);
    print_semantic_section("ASSUMED", &receipt.assumed);
    println!("SEMANTIC COST:");
    println!("  coordination: {}", receipt.semantic_cost.coordination);
    println!("  type-shape: {}", receipt.semantic_cost.type_shape);
    println!("  effect-safety: {}", receipt.semantic_cost.effect_safety);
    println!(
        "  intent-preservation: {}",
        receipt.semantic_cost.intent_preservation
    );
    println!();
    println!("Receipt saved:");
    println!("  {}", display_path(root, receipt_path));
    println!("Visible graph saved:");
    println!("  {}", receipt.graph_html);
    println!("DOT graph saved:");
    println!("  {}", receipt.graph_dot);
    println!("Open it with:");
    println!("  open {}", root.join(&receipt.graph_html).display());
}

fn print_semantic_section(name: &str, items: &[String]) {
    println!("{name}:");
    for item in items {
        println!("  - {item}");
    }
    println!();
}

fn print_semantic_diff(
    old_path: &Path,
    new_path: &Path,
    old: &SemanticDemoProgram,
    new: &SemanticDemoProgram,
) {
    let changes = semantic_changes(old, new);
    println!("O-Git semantic diff:");
    println!("  old: {}", old_path.display());
    println!("  new: {}", new_path.display());
    println!();

    if changes.is_empty() {
        println!("NO SEMANTIC CHANGE:");
        println!("  The O-Git declarations describe the same group contract.");
        return;
    }

    for change in changes {
        println!("{} CHANGED:", change.category.to_uppercase());
        println!("  subject: {}", change.subject);
        println!("  before: {}", change.before);
        println!("  after:  {}", change.after);
        println!("  meaning: {}", change.meaning);
        println!("  implications:");
        for implication in change.implications {
            println!("    - {implication}");
        }
        println!();
    }
}

fn semantic_changes(old: &SemanticDemoProgram, new: &SemanticDemoProgram) -> Vec<SemanticChange> {
    let mut changes = Vec::new();

    if old.policy != new.policy {
        changes.push(SemanticChange {
            category: "policy",
            subject: old.group.clone(),
            before: old.policy.clone(),
            after: new.policy.clone(),
            meaning: "runtime demand model changed".to_string(),
            implications: policy_implications(&old.policy, &new.policy),
        });
    }

    if old.invariant != new.invariant {
        changes.push(SemanticChange {
            category: "invariant",
            subject: old.group.clone(),
            before: old.invariant.clone(),
            after: new.invariant.clone(),
            meaning: "the correctness condition attached to the group changed".to_string(),
            implications: vec![
                "receipts generated before and after the change are not directly equivalent"
                    .to_string(),
                "a target that omits runtime checks may silently accept the new condition"
                    .to_string(),
            ],
        });
    }

    if old.effects != new.effects {
        changes.push(SemanticChange {
            category: "effects",
            subject: old.group.clone(),
            before: format!("read {}, write {}", old.effects.read, old.effects.write),
            after: format!("read {}, write {}", new.effects.read, new.effects.write),
            meaning: "the declared IO boundary changed".to_string(),
            implications: vec![
                "runtime authority and reproducibility assumptions changed".to_string(),
                "ordinary Git sees text, but O-Git sees a boundary change".to_string(),
            ],
        });
    }

    if old.steps != new.steps {
        changes.push(SemanticChange {
            category: "dependency order",
            subject: old.group.clone(),
            before: old.steps.join(" -> "),
            after: new.steps.join(" -> "),
            meaning: "the coordinated task order changed".to_string(),
            implications: vec![
                "dataflow may no longer match the original author intent".to_string(),
                "lowered targets may still compile while executing a different pipeline"
                    .to_string(),
            ],
        });
    }

    changes
}

fn policy_implications(old: &str, new: &str) -> Vec<String> {
    match (old, new) {
        ("lazy", "eager") => vec![
            "upfront execution may increase".to_string(),
            "file reads may happen before the result is demanded".to_string(),
            "side-effect timing moves earlier in the program lifecycle".to_string(),
            "author intent changed from deferred coordination to immediate execution".to_string(),
        ],
        ("eager", "lazy") => vec![
            "work may be delayed until a consumer demands the result".to_string(),
            "file reads and writes may occur later than before".to_string(),
            "runtime latency can move from construction time to demand time".to_string(),
        ],
        _ => vec![
            format!("policy changed from `{old}` to `{new}`"),
            "execution timing and side-effect visibility should be reviewed".to_string(),
        ],
    }
}

fn executable_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn c_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn write_semantic_demo_graph(
    program: &SemanticDemoProgram,
    dot_path: &Path,
    html_path: &Path,
) -> Result<()> {
    let dot = render_semantic_demo_dot(program);
    fs::write(dot_path, &dot).with_context(|| format!("writing {}", dot_path.display()))?;
    fs::write(html_path, render_semantic_demo_graph_html(program, &dot))
        .with_context(|| format!("writing {}", html_path.display()))?;
    Ok(())
}

fn render_semantic_demo_dot(program: &SemanticDemoProgram) -> String {
    let mut dot = String::new();
    dot.push_str("digraph semantic_receipt {\n");
    dot.push_str("  rankdir=LR;\n");
    dot.push_str(
        "  graph [bgcolor=\"#0a0a0b\", pad=\"0.3\", nodesep=\"0.45\", ranksep=\"0.65\"];\n",
    );
    dot.push_str("  node [shape=box, style=\"rounded,filled\", fontname=\"Fira Code\", fontsize=11, color=\"#c48a5a\", fillcolor=\"#161616\", fontcolor=\"#e6e2d6\"];\n");
    dot.push_str("  edge [fontname=\"Fira Code\", fontsize=10, color=\"#5f7f8e\", fontcolor=\"#c48a5a\", arrowsize=0.8];\n");
    dot.push_str(&format!(
        "  source [label=\"O source\\nmain.O\"];\n  contract [label=\"group: {}\\npolicy: {}\\ninvariant: {}\"];\n  lowered [label=\"lowered C\\nnormalize_pipeline.c\"];\n  executable [label=\"compiled artifact\"];\n  output [label=\"runtime output\"];\n  receipt [label=\"semantic receipt\\nJSON + visible graph\"];\n",
        dot_escape(&program.group),
        dot_escape(&program.policy),
        dot_escape(&program.invariant)
    ));
    dot.push_str("  source -> contract -> lowered -> executable -> output -> receipt;\n");
    dot.push_str(&format!(
        "  input [label=\"read\\n{}\"];\n",
        dot_escape(&leaf_name(&program.effects.read))
    ));
    for (index, step) in program.steps.iter().enumerate() {
        dot.push_str(&format!(
            "  step_{index} [label=\"step {}\\n{}\"];\n",
            index + 1,
            dot_escape(step)
        ));
    }
    dot.push_str(&format!(
        "  output_file [label=\"write\\n{}\"];\n",
        dot_escape(&leaf_name(&program.effects.write))
    ));
    if !program.steps.is_empty() {
        dot.push_str("  input -> step_0;\n");
        for index in 0..program.steps.len() - 1 {
            dot.push_str(&format!("  step_{index} -> step_{};\n", index + 1));
        }
        dot.push_str(&format!(
            "  step_{} -> output_file;\n",
            program.steps.len() - 1
        ));
    }
    dot.push_str("  contract -> step_0 [label=\"orders\"];\n");
    dot.push_str("}\n");
    dot
}

fn render_semantic_demo_graph_html(program: &SemanticDemoProgram, dot: &str) -> String {
    let step_count = program.steps.len();
    let pipeline_nodes = step_count + 2;
    let pipeline_width = 70 + pipeline_nodes * 178 + 90;
    let width = 1120usize.max(pipeline_width);
    let mut svg = String::new();

    svg.push_str(&svg_defs());
    svg.push_str(&svg_node(55, 70, 165, 78, "O source", "main.O", "source"));
    svg.push_str(&svg_node(
        270,
        70,
        185,
        78,
        "Semantic contract",
        &format!("{} / {}", program.group, program.policy),
        "contract",
    ));
    svg.push_str(&svg_node(
        505,
        70,
        165,
        78,
        "Lowered C",
        "normalize_pipeline.c",
        "lowered",
    ));
    svg.push_str(&svg_node(
        720,
        70,
        165,
        78,
        "Executable",
        "compiled artifact",
        "runtime",
    ));
    svg.push_str(&svg_node(
        935,
        70,
        165,
        78,
        "Receipt",
        "JSON + graph",
        "receipt",
    ));
    svg.push_str(&svg_edge(220, 109, 270, 109, "declares"));
    svg.push_str(&svg_edge(455, 109, 505, 109, "lowers"));
    svg.push_str(&svg_edge(670, 109, 720, 109, "builds"));
    svg.push_str(&svg_edge(885, 109, 935, 109, "records"));

    let y = 270;
    let node_w = 138;
    let gap = 40;
    let mut x = 70;
    svg.push_str(&svg_node(
        x,
        y,
        node_w,
        72,
        "read",
        &leaf_name(&program.effects.read),
        "effect",
    ));
    let mut edge_start = x + node_w;
    x += node_w + gap;
    for (index, step) in program.steps.iter().enumerate() {
        svg.push_str(&svg_node(
            x,
            y,
            node_w,
            72,
            &format!("step {}", index + 1),
            step,
            "step",
        ));
        svg.push_str(&svg_edge(edge_start, y + 36, x, y + 36, ""));
        edge_start = x + node_w;
        x += node_w + gap;
    }
    svg.push_str(&svg_node(
        x,
        y,
        node_w,
        72,
        "write",
        &leaf_name(&program.effects.write),
        "effect",
    ));
    svg.push_str(&svg_edge(edge_start, y + 36, x, y + 36, ""));
    svg.push_str(&svg_edge(362, 148, 362, 270, "orders"));

    let metric_y = 455;
    svg.push_str(&svg_node(
        70,
        metric_y,
        205,
        70,
        "coordination cost",
        "high",
        "cost",
    ));
    svg.push_str(&svg_node(
        320,
        metric_y,
        205,
        70,
        "type shape cost",
        "low",
        "cost",
    ));
    svg.push_str(&svg_node(
        570,
        metric_y,
        205,
        70,
        "effect safety cost",
        "medium",
        "cost",
    ));
    svg.push_str(&svg_node(
        820,
        metric_y,
        205,
        70,
        "intent cost",
        "low",
        "cost",
    ));

    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<style>
:root {{
  color-scheme: dark;
  --bg: #0a0a0b;
  --panel: #141414;
  --ink: #e6e2d6;
  --muted: #9c9788;
  --copper: #c48a5a;
  --steel: #3f5c6b;
  --green: #3d5f4a;
  --red: #8c2f23;
}}
body {{
  margin: 0;
  background: var(--bg);
  color: var(--ink);
  font: 14px/1.5 "Fira Code", Menlo, Consolas, monospace;
}}
main {{
  max-width: 1180px;
  margin: 0 auto;
  padding: 28px;
}}
h1 {{
  margin: 0 0 8px;
  font-size: 24px;
  font-weight: 700;
}}
p {{
  margin: 0 0 22px;
  color: var(--muted);
}}
svg {{
  width: 100%;
  height: auto;
  display: block;
  background: #101011;
  border: 1px solid #2a2926;
}}
.node rect {{
  fill: #161616;
  stroke: var(--copper);
  stroke-width: 1.5;
  rx: 6;
}}
.node.source rect {{ stroke: #5f7f8e; }}
.node.contract rect {{ stroke: var(--copper); }}
.node.lowered rect {{ stroke: #6c7a4f; }}
.node.runtime rect {{ stroke: #3d5f4a; }}
.node.receipt rect {{ stroke: #8c6dc8; }}
.node.effect rect {{ stroke: #3f5c6b; }}
.node.step rect {{ stroke: #c48a5a; }}
.node.cost rect {{ stroke: #8c2f23; }}
.title {{
  fill: var(--ink);
  font-size: 14px;
  font-weight: 700;
}}
.detail {{
  fill: var(--muted);
  font-size: 12px;
}}
.edge {{
  stroke: #5f7f8e;
  stroke-width: 1.7;
}}
.edge-label {{
  fill: var(--copper);
  font-size: 11px;
}}
pre {{
  margin-top: 20px;
  padding: 16px;
  overflow: auto;
  background: #111;
  border: 1px solid #2a2926;
  color: var(--muted);
}}
</style>
</head>
<body>
<main>
<h1>{heading}</h1>
<p>policy: {policy}; invariant: {invariant}; intent: {intent}</p>
<svg viewBox="0 0 {width} 560" role="img" aria-label="{aria}">
{svg}
</svg>
<pre>{dot}</pre>
</main>
</body>
</html>
"#,
        title = html_escape(&format!("{} semantic graph", program.group)),
        heading = html_escape(&format!("{} semantic graph", program.group)),
        policy = html_escape(&program.policy),
        invariant = html_escape(&program.invariant),
        intent = html_escape(&program.intent),
        width = width,
        aria = html_escape("O-Git semantic receipt graph"),
        svg = svg,
        dot = html_escape(dot),
    )
}

fn svg_defs() -> String {
    r##"<defs>
  <marker id="arrow" markerWidth="10" markerHeight="10" refX="8" refY="3" orient="auto" markerUnits="strokeWidth">
    <path d="M0,0 L0,6 L9,3 z" fill="#5f7f8e" />
  </marker>
</defs>
"##
    .to_string()
}

fn svg_node(
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    title: &str,
    detail: &str,
    class: &str,
) -> String {
    format!(
        r#"<g class="node {class}">
  <rect x="{x}" y="{y}" width="{w}" height="{h}" />
  <text class="title" x="{title_x}" y="{title_y}">{title}</text>
  <text class="detail" x="{title_x}" y="{detail_y}">{detail}</text>
</g>
"#,
        class = html_escape(class),
        x = x,
        y = y,
        w = w,
        h = h,
        title_x = x + 14,
        title_y = y + 29,
        detail_y = y + 53,
        title = html_escape(title),
        detail = html_escape(detail),
    )
}

fn svg_edge(x1: usize, y1: usize, x2: usize, y2: usize, label: &str) -> String {
    let label_text = if label.is_empty() {
        String::new()
    } else {
        format!(
            r#"<text class="edge-label" x="{x}" y="{y}">{label}</text>
"#,
            x = (x1 + x2) / 2 - 18,
            y = y1.saturating_sub(8),
            label = html_escape(label),
        )
    };
    format!(
        r#"<line class="edge" x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}" marker-end="url(#arrow)" />
{label_text}"#
    )
}

fn leaf_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

fn dot_escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

struct UnderstandScan {
    counts: UnderstandCounts,
    languages: Vec<LanguageSummary>,
    top_directories: Vec<DirectorySummary>,
    manifests: Vec<ManifestSummary>,
    semantic_sources: Vec<SemanticSourceSummary>,
    receipts: Vec<ReceiptSummary>,
    graph_artifacts: Vec<String>,
}

fn build_understand_report(
    requested_path: &Path,
    graph_ref: &str,
    max_files: Option<usize>,
) -> Result<UnderstandReport> {
    let root = understand_root(requested_path)?;
    let mut warnings = Vec::new();
    let git = understand_git(&root, graph_ref, &mut warnings);
    let scan = scan_understand_root(&root, max_files, &mut warnings);
    let advice = understand_advice(&git, &scan, graph_ref);

    Ok(UnderstandReport {
        requested_path: requested_path.display().to_string(),
        root: root.display().to_string(),
        graph_ref: graph_ref.to_string(),
        git,
        counts: scan.counts,
        languages: scan.languages,
        top_directories: scan.top_directories,
        manifests: scan.manifests,
        semantic_sources: scan.semantic_sources,
        receipts: scan.receipts,
        graph_artifacts: scan.graph_artifacts,
        advice,
        warnings,
    })
}

fn understand_root(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        bail!("path does not exist: {}", path.display());
    }
    let absolute =
        fs::canonicalize(path).with_context(|| format!("canonicalizing {}", path.display()))?;
    let candidate = if absolute.is_file() {
        absolute
            .parent()
            .ok_or_else(|| anyhow!("file path has no parent: {}", absolute.display()))?
            .to_path_buf()
    } else {
        absolute
    };

    if let Ok(root) = git_output(&candidate, &["rev-parse", "--show-toplevel"]) {
        let root_path = PathBuf::from(root);
        if root_path.exists() {
            return fs::canonicalize(&root_path)
                .with_context(|| format!("canonicalizing {}", root_path.display()));
        }
    }

    Ok(candidate)
}

fn understand_git(root: &Path, graph_ref: &str, warnings: &mut Vec<String>) -> UnderstandGit {
    let is_repo = git_output(root, &["rev-parse", "--is-inside-work-tree"])
        .map(|value| value == "true")
        .unwrap_or(false);
    if !is_repo {
        return UnderstandGit {
            is_repo: false,
            branch: None,
            commit: None,
            dirty: false,
            status_entries: 0,
            graph_tip: None,
        };
    }

    let branch = git_output(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .ok()
        .filter(|value| !value.is_empty());
    let commit = git_output(root, &["rev-parse", "--short", "HEAD"])
        .ok()
        .filter(|value| !value.is_empty());
    let status = match git_output(root, &["status", "--porcelain=v1"]) {
        Ok(status) => status,
        Err(err) => {
            warnings.push(format!("git status failed: {err:#}"));
            String::new()
        }
    };
    let status_entries = status
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    let graph_tip = current_graph_oid(root, graph_ref).ok().flatten();

    UnderstandGit {
        is_repo,
        branch,
        commit,
        dirty: status_entries > 0,
        status_entries,
        graph_tip,
    }
}

fn scan_understand_root(
    root: &Path,
    max_files: Option<usize>,
    warnings: &mut Vec<String>,
) -> UnderstandScan {
    let mut files_scanned = 0usize;
    let mut directories_seen = 0usize;
    let mut truncated = false;
    let mut language_counts = BTreeMap::<String, usize>::new();
    let mut directory_counts = BTreeMap::<String, usize>::new();
    let mut manifests = Vec::new();
    let mut semantic_sources = Vec::new();
    let mut receipts = Vec::new();
    let mut graph_artifacts = Vec::new();

    let walker = WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(understand_should_enter);

    for entry in walker {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                warnings.push(format!("walk failed: {err}"));
                continue;
            }
        };
        if entry.depth() == 0 {
            continue;
        }
        if entry.file_type().is_dir() {
            directories_seen += 1;
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let relative = display_path(root, path);
        if max_files.map(|limit| files_scanned < limit).unwrap_or(true) {
            files_scanned += 1;
            *language_counts
                .entry(language_label_for_path(path).to_string())
                .or_default() += 1;
            *directory_counts
                .entry(top_directory_for_relative(&relative))
                .or_default() += 1;
        } else {
            truncated = true;
        }

        if let Some(kind) = manifest_kind_for_path(path) {
            manifests.push(ManifestSummary {
                path: relative.clone(),
                kind: kind.to_string(),
            });
        }

        if semantic_candidate_path(path) {
            match semantic_declarations_for_path(path) {
                Ok(Some(declarations)) => semantic_sources.push(SemanticSourceSummary {
                    path: relative.clone(),
                    declarations,
                }),
                Ok(None) => {}
                Err(err) => warnings.push(format!("semantic scan failed for {relative}: {err:#}")),
            }
        }

        if receipt_candidate_path(&relative, path) {
            match receipt_summary_for_path(root, path) {
                Ok(Some(receipt)) => receipts.push(receipt),
                Ok(None) => {}
                Err(err) => warnings.push(format!("receipt scan failed for {relative}: {err:#}")),
            }
        }

        if graph_artifact_path(path) && graph_artifacts.len() < 50 {
            graph_artifacts.push(relative);
        }
    }

    let mut languages = language_counts
        .into_iter()
        .map(|(language, files)| LanguageSummary { language, files })
        .collect::<Vec<_>>();
    languages.sort_by(|a, b| b.files.cmp(&a.files).then(a.language.cmp(&b.language)));

    let mut top_directories = directory_counts
        .into_iter()
        .map(|(path, files)| DirectorySummary { path, files })
        .collect::<Vec<_>>();
    top_directories.sort_by(|a, b| b.files.cmp(&a.files).then(a.path.cmp(&b.path)));
    top_directories.truncate(12);

    manifests.sort_by(|a, b| a.path.cmp(&b.path));
    semantic_sources.sort_by(|a, b| a.path.cmp(&b.path));
    receipts.sort_by(|a, b| a.path.cmp(&b.path));
    graph_artifacts.sort();

    UnderstandScan {
        counts: UnderstandCounts {
            files_scanned,
            directories_seen,
            max_files,
            truncated,
        },
        languages,
        top_directories,
        manifests,
        semantic_sources,
        receipts,
        graph_artifacts,
    }
}

fn understand_should_enter(entry: &DirEntry) -> bool {
    if entry.depth() == 0 || !entry.file_type().is_dir() {
        return true;
    }
    let name = entry.file_name().to_string_lossy();
    !matches!(
        name.as_ref(),
        ".git"
            | ".hg"
            | ".svn"
            | "target"
            | "node_modules"
            | "__pycache__"
            | ".pytest_cache"
            | ".mypy_cache"
            | ".ruff_cache"
            | ".tox"
            | ".venv"
            | "venv"
            | ".cache"
            | ".next"
            | ".turbo"
            | "dist"
            | "build"
    )
}

fn language_label_for_path(path: &Path) -> &'static str {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    match name {
        "Cargo.toml" | "Cargo.lock" | "pyproject.toml" | "package.json" | "flake.nix"
        | "go.mod" | "go.sum" | "Gemfile" | "Makefile" | "CMakeLists.txt" => {
            return "Manifest";
        }
        "Dockerfile" => return "Dockerfile",
        _ => {}
    }

    match path.extension().and_then(|s| s.to_str()) {
        Some("O") => "O-lang",
        Some("oc") => "O-core",
        Some("rs") => "Rust",
        Some("c") => "C",
        Some("h") => "C header",
        Some("cpp" | "cc" | "cxx" | "hpp" | "hh") => "C++",
        Some("py") => "Python",
        Some("sh" | "bash" | "zsh") => "Shell",
        Some("toml") => "TOML",
        Some("json") => "JSON",
        Some("md" | "markdown") => "Markdown",
        Some("adoc") => "AsciiDoc",
        Some("yml" | "yaml") => "YAML",
        Some("nix") => "Nix",
        Some("js" | "mjs" | "cjs") => "JavaScript",
        Some("ts" | "tsx") => "TypeScript",
        Some("html" | "htm") => "HTML",
        Some("css") => "CSS",
        Some("sql") => "SQL",
        Some("go") => "Go",
        Some("rb") => "Ruby",
        Some("swift") => "Swift",
        Some("java") => "Java",
        Some("lua") => "Lua",
        Some("lisp" | "lsp" | "cl") => "Lisp",
        Some("dot") => "DOT graph",
        Some("txt") => "Text",
        Some("o") => "Object",
        Some(_) => "Other",
        None => "No extension",
    }
}

fn top_directory_for_relative(relative: &str) -> String {
    relative
        .split('/')
        .next()
        .filter(|part| !part.is_empty())
        .unwrap_or(".")
        .to_string()
}

fn manifest_kind_for_path(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?;
    match name {
        "Cargo.toml" => Some("Rust crate manifest"),
        "Cargo.lock" => Some("Rust dependency lockfile"),
        "package.json" => Some("Node package manifest"),
        "package-lock.json" => Some("Node dependency lockfile"),
        "pnpm-lock.yaml" => Some("pnpm dependency lockfile"),
        "yarn.lock" => Some("Yarn dependency lockfile"),
        "pyproject.toml" => Some("Python project manifest"),
        "requirements.txt" => Some("Python requirements"),
        "flake.nix" => Some("Nix flake"),
        "flake.lock" => Some("Nix dependency lockfile"),
        "CMakeLists.txt" => Some("CMake project"),
        "Makefile" => Some("Make build entry"),
        "go.mod" => Some("Go module manifest"),
        "Gemfile" => Some("Ruby bundle manifest"),
        "Dockerfile" => Some("Container build file"),
        "docker-compose.yml" | "docker-compose.yaml" => Some("Compose file"),
        "README.md" | "README.adoc" => Some("Project documentation"),
        "AGENTS.md" => Some("Agent instructions"),
        _ => {
            let path_text = path.to_string_lossy();
            if path_text.contains(".github/workflows/")
                && matches!(
                    path.extension().and_then(|s| s.to_str()),
                    Some("yml" | "yaml")
                )
            {
                Some("GitHub Actions workflow")
            } else {
                None
            }
        }
    }
}

fn semantic_candidate_path(path: &Path) -> bool {
    matches!(path.extension().and_then(|s| s.to_str()), Some("O"))
}

fn semantic_declarations_for_path(path: &Path) -> Result<Option<BTreeMap<String, String>>> {
    let metadata = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if metadata.len() > 512 * 1024 {
        return Ok(None);
    }
    let source = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let declarations = semantic_declarations_from_source(&source);
    if declarations.is_empty() {
        Ok(None)
    } else {
        Ok(Some(declarations))
    }
}

fn semantic_declarations_from_source(source: &str) -> BTreeMap<String, String> {
    let mut declarations = BTreeMap::new();
    for line in source.lines() {
        let Some(rest) = line.trim().strip_prefix("# ogit: ") else {
            continue;
        };
        let mut parts = rest.splitn(2, char::is_whitespace);
        let key = parts.next().unwrap_or("").trim();
        if key.is_empty() {
            continue;
        }
        let value = parts.next().unwrap_or("").trim();
        declarations.insert(key.to_string(), value.to_string());
    }
    declarations
}

fn receipt_candidate_path(relative: &str, path: &Path) -> bool {
    matches!(path.extension().and_then(|s| s.to_str()), Some("json"))
        && (relative.contains("/receipts/")
            || relative.starts_with(".ogit/receipts/")
            || path
                .file_name()
                .and_then(|s| s.to_str())
                .map(|name| name.contains("receipt"))
                .unwrap_or(false))
}

fn receipt_summary_for_path(root: &Path, path: &Path) -> Result<Option<ReceiptSummary>> {
    let metadata = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if metadata.len() > 1024 * 1024 {
        return Ok(None);
    }
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    let artifact = json_string_field(&value, "artifact");
    let source = json_string_field(&value, "source");
    let graph_html = json_string_field(&value, "graph_html");
    let graph_dot = json_string_field(&value, "graph_dot");
    if artifact.is_none() && source.is_none() && graph_html.is_none() && graph_dot.is_none() {
        return Ok(None);
    }

    Ok(Some(ReceiptSummary {
        path: display_path(root, path),
        artifact,
        source,
        graph_html,
        graph_dot,
    }))
}

fn json_string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|value| !value.is_empty())
}

fn graph_artifact_path(path: &Path) -> bool {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    name == "semantic_graph.html"
        || matches!(path.extension().and_then(|s| s.to_str()), Some("dot"))
}

fn understand_advice(git: &UnderstandGit, scan: &UnderstandScan, graph_ref: &str) -> Vec<String> {
    let mut advice = Vec::new();
    if git.is_repo {
        advice.push("Use `O-git snapshot --intent \"label\"` to record the current tree, environment, and artifact hashes.".to_string());
        advice.push("Use `O-git run -- <command>` when a command produces results you want tied to a graph node.".to_string());
        if git.graph_tip.is_some() {
            advice.push(format!(
                "Use `O-git show --graph-ref {graph_ref}` to inspect the current graph tip."
            ));
        } else {
            advice.push(format!(
                "No `{graph_ref}` tip was found yet; the first snapshot will start the graph."
            ));
        }
    } else {
        advice.push("This path is not inside a Git worktree; initialize or clone a repo before using graph-backed snapshots.".to_string());
    }

    if scan.semantic_sources.len() >= 2 {
        advice.push("This tree has multiple O-lang semantic files; `O-git diff-semantic OLD.O NEW.O` can compare declared meaning.".to_string());
    } else if scan.semantic_sources.len() == 1 {
        advice.push("This tree has O-lang semantic metadata; run `O-git demo semantic-receipt` for the receipt workflow shape.".to_string());
    }

    if let Some(graph) = scan
        .graph_artifacts
        .iter()
        .find(|path| path.ends_with(".html"))
    {
        advice.push(format!(
            "Open `{graph}` to inspect the visible semantic graph."
        ));
    }

    advice
}

fn print_understand_report(report: &UnderstandReport) {
    println!("O-git understand");
    println!();
    println!("ROOT:");
    println!("  requested: {}", report.requested_path);
    println!("  resolved:  {}", report.root);
    println!();

    println!("GIT:");
    if report.git.is_repo {
        println!(
            "  branch: {}",
            report.git.branch.as_deref().unwrap_or("unknown")
        );
        println!(
            "  commit: {}",
            report.git.commit.as_deref().unwrap_or("unknown")
        );
        println!(
            "  dirty: {} ({} status entr{})",
            report.git.dirty,
            report.git.status_entries,
            if report.git.status_entries == 1 {
                "y"
            } else {
                "ies"
            }
        );
        println!(
            "  graph: {} -> {}",
            report.graph_ref,
            report.git.graph_tip.as_deref().unwrap_or("none")
        );
    } else {
        println!("  not inside a Git worktree");
    }
    println!();

    println!("SCAN:");
    match report.counts.max_files {
        Some(max_files) => println!(
            "  files: {} of max {}{}",
            report.counts.files_scanned,
            max_files,
            if report.counts.truncated {
                " (truncated)"
            } else {
                ""
            }
        ),
        None => println!("  files: {} (unlimited)", report.counts.files_scanned),
    }
    println!("  directories seen: {}", report.counts.directories_seen);
    println!();

    print_language_section(&report.languages);
    print_directory_section(&report.top_directories);
    print_manifest_section(&report.manifests);
    print_semantic_sources(&report.semantic_sources);
    print_receipts(&report.receipts);
    print_graph_artifacts(&report.graph_artifacts);
    print_advice(&report.advice);

    if !report.warnings.is_empty() {
        println!("WARNINGS:");
        for warning in report.warnings.iter().take(8) {
            println!("  - {warning}");
        }
        if report.warnings.len() > 8 {
            println!("  - ... {} more", report.warnings.len() - 8);
        }
        println!();
    }
}

fn print_language_section(languages: &[LanguageSummary]) {
    println!("LANGUAGES:");
    if languages.is_empty() {
        println!("  none");
    } else {
        for item in languages.iter().take(12) {
            println!("  {:>5}  {}", item.files, item.language);
        }
    }
    println!();
}

fn print_directory_section(directories: &[DirectorySummary]) {
    println!("TOP DIRECTORIES:");
    if directories.is_empty() {
        println!("  none");
    } else {
        for item in directories {
            println!("  {:>5}  {}", item.files, item.path);
        }
    }
    println!();
}

fn print_manifest_section(manifests: &[ManifestSummary]) {
    println!("MANIFESTS:");
    if manifests.is_empty() {
        println!("  none");
    } else {
        for manifest in manifests.iter().take(16) {
            println!("  - {} ({})", manifest.path, manifest.kind);
        }
        if manifests.len() > 16 {
            println!("  - ... {} more", manifests.len() - 16);
        }
    }
    println!();
}

fn print_semantic_sources(sources: &[SemanticSourceSummary]) {
    println!("O-LANG SEMANTIC DECLARATIONS:");
    if sources.is_empty() {
        println!("  none");
    } else {
        for source in sources.iter().take(12) {
            println!("  - {}", source.path);
            for (key, value) in &source.declarations {
                println!("      {key}: {value}");
            }
        }
        if sources.len() > 12 {
            println!("  - ... {} more", sources.len() - 12);
        }
    }
    println!();
}

fn print_receipts(receipts: &[ReceiptSummary]) {
    println!("RECEIPTS:");
    if receipts.is_empty() {
        println!("  none");
    } else {
        for receipt in receipts.iter().take(12) {
            println!("  - {}", receipt.path);
            if let Some(artifact) = receipt.artifact.as_deref() {
                println!("      artifact: {artifact}");
            }
            if let Some(source) = receipt.source.as_deref() {
                println!("      source: {source}");
            }
            if let Some(graph_html) = receipt.graph_html.as_deref() {
                println!("      graph_html: {graph_html}");
            }
            if let Some(graph_dot) = receipt.graph_dot.as_deref() {
                println!("      graph_dot: {graph_dot}");
            }
        }
        if receipts.len() > 12 {
            println!("  - ... {} more", receipts.len() - 12);
        }
    }
    println!();
}

fn print_graph_artifacts(graphs: &[String]) {
    println!("GRAPH ARTIFACTS:");
    if graphs.is_empty() {
        println!("  none");
    } else {
        for graph in graphs.iter().take(12) {
            println!("  - {graph}");
        }
        if graphs.len() > 12 {
            println!("  - ... {} more", graphs.len() - 12);
        }
    }
    println!();
}

fn print_advice(advice: &[String]) {
    println!("NEXT COMMANDS:");
    if advice.is_empty() {
        println!("  none");
    } else {
        for item in advice {
            println!("  - {item}");
        }
    }
    println!();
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
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                }
            })
        })
        .or_else(|| {
            // derive from last commit subject (+ dirty marker)
            git_output(root, &["log", "-1", "--pretty=%s"])
                .ok()
                .and_then(|s| {
                    let subj = s.trim();
                    if subj.is_empty() {
                        return None;
                    }
                    let status = git_output(
                        root,
                        git_filtered_args(&["status", "--porcelain=v1"]).as_slice(),
                    )
                    .unwrap_or_default();
                    let dirty = if status.trim().is_empty() {
                        ""
                    } else {
                        " (dirty)"
                    };
                    Some(format!("{}{}", subj, dirty))
                })
        })
        .unwrap_or_else(|| Utc::now().format("snapshot %Y-%m-%d %H:%M:%S").to_string());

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
                    let prefix = if is_sel {
                        "▶ "
                    } else if is_cmp {
                        "◀ "
                    } else {
                        "  "
                    };
                    let _dirty = if snap.source.git_dirty { " ●" } else { "" };
                    let _exit = match snap.run.exit_code {
                        Some(0) => " ✓",
                        Some(_c) => " ✕",
                        None => "",
                    };
                    let line = format!(
                        "{}{}  {}",
                        prefix,
                        &oid[..7.min(oid.len())],
                        snap.snapshot.intent
                    );
                    let style = if is_sel {
                        Style::default()
                            .fg(THEME_COPPER)
                            .add_modifier(Modifier::BOLD)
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
                detail_lines.push(Line::from(Span::styled(
                    "FSCK RESULTS",
                    Style::default()
                        .fg(THEME_COPPER)
                        .add_modifier(Modifier::BOLD),
                )));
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
                Span::styled(
                    &oid[..7.min(oid.len())],
                    Style::default()
                        .fg(THEME_COPPER)
                        .add_modifier(Modifier::BOLD),
                ),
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
            detail_lines.push(Line::from(Span::styled(
                "SOURCE",
                Style::default().fg(THEME_STEEL),
            )));
            detail_lines.push(Line::from(format!(
                "  commit  {}",
                snap.source.git_commit.as_deref().unwrap_or("—")
            )));
            detail_lines.push(Line::from(format!("  dirty   {}", snap.source.git_dirty)));
            if let Some(h) = &snap.source.git_status_hash {
                detail_lines.push(Line::from(format!("  status  {}", &h[..16])));
            }
            detail_lines.push(Line::from(""));

            // Run
            detail_lines.push(Line::from(Span::styled(
                "RUN",
                Style::default().fg(THEME_STEEL),
            )));
            if let Some(cmd) = &snap.run.command {
                detail_lines.push(Line::from(format!("  $ {}", cmd)));
            }
            if let Some(code) = snap.run.exit_code {
                let cstyle = if code == 0 {
                    Style::default().fg(THEME_VERDANT)
                } else {
                    Style::default().fg(THEME_VERMILION)
                };
                detail_lines.push(Line::from(vec![
                    Span::raw("  exit "),
                    Span::styled(code.to_string(), cstyle),
                ]));
            }
            detail_lines.push(Line::from(""));

            // Artifacts (inputs + outputs)
            detail_lines.push(Line::from(Span::styled(
                "ARTIFACTS",
                Style::default().fg(THEME_STEEL),
            )));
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
                            status_msg = "↑↓ navigate  f:fsck  d:diff  q:quit".into();
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            if selected + 1 < chain.len() {
                                selected += 1;
                            }
                            fsck_log.clear();
                            status_msg = "↑↓ navigate  f:fsck  d:diff  q:quit".into();
                        }
                        KeyCode::Char('f') => {
                            // Run fsck with visual feedback (parallel where possible)
                            let (oid, snap) = &chain[selected];
                            fsck_log.clear();
                            fsck_log.push(format!("verifying {}", &oid[..7]));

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
                            let artifacts: Vec<_> =
                                snap.inputs.iter().chain(snap.outputs.iter()).collect();
                            let results: Vec<_> = artifacts
                                .par_iter()
                                .map(|art| {
                                    let p = root.join(&art.path);
                                    if !p.exists() {
                                        (art.path.clone(), "missing".to_string())
                                    } else {
                                        match hash_path(&p) {
                                            Ok(h) if h == art.hash => {
                                                (art.path.clone(), "ok".to_string())
                                            }
                                            Ok(h) => {
                                                (art.path.clone(), format!("mismatch {}", &h[..12]))
                                            }
                                            Err(e) => (art.path.clone(), format!("error {}", e)),
                                        }
                                    }
                                })
                                .collect();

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
                                    out.push_str(&format!(
                                        "diff {} -> {}\n",
                                        &chain[c].0[..7],
                                        &chain[selected].0[..7]
                                    ));
                                    // quick structural
                                    if old.snapshot.intent != new.snapshot.intent {
                                        out.push_str(&format!(
                                            "  intent: {} -> {}\n",
                                            old.snapshot.intent, new.snapshot.intent
                                        ));
                                    }
                                    if old.source.git_dirty != new.source.git_dirty {
                                        out.push_str(&format!(
                                            "  dirty: {} -> {}\n",
                                            old.source.git_dirty, new.source.git_dirty
                                        ));
                                    }
                                    status_msg =
                                        out.lines().next().unwrap_or("diff ready").to_string();
                                }
                            } else {
                                compare_idx = Some(selected);
                                status_msg =
                                    "compare target set — press d on another to diff".into();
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
                                        } else {
                                            break;
                                        }
                                    } else {
                                        break;
                                    }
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
    if a < b {
        a
    } else {
        b
    }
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

    #[test]
    fn parses_semantic_receipt_demo_metadata() {
        let program = parse_semantic_demo_program(SEMANTIC_DEMO_SOURCE).unwrap();
        assert_eq!(program.group, "normalize_pipeline");
        assert_eq!(program.policy, "lazy");
        assert_eq!(program.invariant, "output_count == input_count");
        assert_eq!(program.effects.read, "examples/group_pipeline/input.txt");
        assert_eq!(program.effects.write, "examples/group_pipeline/output.txt");
        assert_eq!(program.steps, vec!["load", "normalize", "emit"]);
    }

    #[test]
    fn semantic_policy_diff_reports_demand_model_change() {
        let old = parse_semantic_demo_program(SEMANTIC_DEMO_SOURCE).unwrap();
        let new = parse_semantic_demo_program(SEMANTIC_DEMO_EAGER_SOURCE).unwrap();
        let changes = semantic_changes(&old, &new);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].category, "policy");
        assert_eq!(changes[0].meaning, "runtime demand model changed");
    }

    #[test]
    fn renders_visible_semantic_graph_artifacts() {
        let program = parse_semantic_demo_program(SEMANTIC_DEMO_SOURCE).unwrap();
        let dot = render_semantic_demo_dot(&program);
        assert!(dot.contains("policy: lazy"));
        assert!(dot.contains("step_0 -> step_1"));

        let html = render_semantic_demo_graph_html(&program, &dot);
        assert!(html.contains("normalize_pipeline semantic graph"));
        assert!(html.contains("output_count == input_count"));
        assert!(html.contains("<svg"));
    }

    #[test]
    fn understand_detects_o_lang_metadata() {
        let declarations = semantic_declarations_from_source(SEMANTIC_DEMO_SOURCE);
        assert_eq!(
            declarations.get("group").map(String::as_str),
            Some("normalize_pipeline")
        );
        assert_eq!(declarations.get("policy").map(String::as_str), Some("lazy"));
        assert_eq!(
            declarations.get("steps").map(String::as_str),
            Some("load -> normalize -> emit")
        );
    }

    #[test]
    fn understand_classifies_common_project_files() {
        assert_eq!(language_label_for_path(Path::new("main.O")), "O-lang");
        assert_eq!(language_label_for_path(Path::new("src/main.rs")), "Rust");
        assert_eq!(
            manifest_kind_for_path(Path::new("Cargo.toml")),
            Some("Rust crate manifest")
        );
        assert_eq!(
            manifest_kind_for_path(Path::new(".github/workflows/ci.yml")),
            Some("GitHub Actions workflow")
        );
    }
}
