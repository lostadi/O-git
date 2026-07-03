use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn git_wrapper() -> PathBuf {
    std::env::var_os("OGIT_TEST_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bin-wrappers/git"))
}

fn o_git_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_O-git"))
}

fn temp_repo() -> PathBuf {
    let mut path = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    path.push(format!(
        "o-git-deep-integration-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

fn run<I, S>(program: &Path, args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(program).args(args).output().unwrap()
}

fn run_ok<I, S>(program: &Path, args: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = run(program, args);
    assert!(
        output.status.success(),
        "command failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn o_git_ok<I, S>(root: &Path, args: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = Command::new(o_git_bin())
        .args(args)
        .env("OGIT_GIT", git_wrapper())
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "O-git failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn rust_frontend_persists_through_git_o_git() {
    let root = temp_repo();
    let git = git_wrapper();
    let root_s = root.to_string_lossy().to_string();

    run_ok(&git, ["-C", &root_s, "init", "-q"]);
    run_ok(
        &git,
        ["-C", &root_s, "config", "user.email", "smoke@example.local"],
    );
    run_ok(&git, ["-C", &root_s, "config", "user.name", "Smoke"]);

    fs::create_dir_all(root.join("configs")).unwrap();
    fs::create_dir_all(root.join("results")).unwrap();
    fs::write(root.join("configs/config.txt"), "lr=0.001\n").unwrap();
    fs::write(root.join("results/metrics.json"), "{\"loss\":0.42}\n").unwrap();
    run_ok(&git, ["-C", &root_s, "add", "configs", "results"]);
    run_ok(&git, ["-C", &root_s, "commit", "-qm", "baseline"]);

    let first = o_git_ok(
        &root,
        [
            "snapshot",
            "--root",
            &root_s,
            "--intent",
            "baseline",
            "--input",
            "configs/config.txt",
            "--output",
            "results/metrics.json",
        ],
    );

    assert!(!root.join(".o-git").exists());
    assert!(!root.join("O-git.lock").exists());
    assert_eq!(
        run_ok(&git, ["-C", &root_s, "cat-file", "-t", &first]),
        "graph"
    );
    assert_eq!(
        run_ok(&git, ["-C", &root_s, "O-git", "list"]),
        format!("{first} refs/graphs/main")
    );

    let first_payload = run_ok(&git, ["-C", &root_s, "O-git", "show", &first]);
    assert!(first_payload.contains("[snapshot]"));
    assert!(first_payload.contains("intent = \"baseline\""));

    fs::write(root.join("configs/config.txt"), "lr=0.002\n").unwrap();
    fs::write(root.join("results/metrics.json"), "{\"loss\":0.37}\n").unwrap();

    let second = o_git_ok(
        &root,
        [
            "snapshot",
            "--root",
            &root_s,
            "--intent",
            "changed",
            "--input",
            "configs/config.txt",
            "--output",
            "results/metrics.json",
        ],
    );

    assert_ne!(first, second);
    assert_eq!(
        run_ok(&git, ["-C", &root_s, "O-git", "list"]),
        format!("{second} refs/graphs/main")
    );
    assert_eq!(
        run_ok(&git, ["-C", &root_s, "cat-file", "-t", &second]),
        "graph"
    );

    let second_payload = run_ok(&git, ["-C", &root_s, "O-git", "show", &second]);
    assert!(second_payload.contains("intent = \"changed\""));
    assert!(second_payload.contains(&format!("parent_snapshot = \"{first}\"")));

    let diff = o_git_ok(&root, ["diff", "--root", &root_s, &first, &second]);
    assert!(diff.contains("snapshot.intent: baseline -> changed"));
    assert!(diff.contains("source.git_dirty: false -> true"));
    assert!(diff.contains("inputs[0].hash"));
    assert!(diff.contains("outputs[0].hash"));

    let fsck = o_git_ok(&root, ["fsck", "--root", &root_s, &second]);
    assert!(fsck.contains("ok self-hash"));
    assert!(fsck.contains("ok parent"));
    assert!(fsck.contains("fsck passed with 0 warning(s)"));

    fs::write(root.join("results/metrics.json"), "{\"loss\":999}\n").unwrap();
    let failed = Command::new(o_git_bin())
        .args(["fsck", "--root", &root_s, &second])
        .env("OGIT_GIT", &git)
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("artifact hash mismatch"));

    fs::remove_dir_all(root).unwrap();
}
