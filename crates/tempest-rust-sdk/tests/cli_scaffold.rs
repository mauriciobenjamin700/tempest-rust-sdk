//! `tempest new` and `tempest generate`: the files are fixed by snapshot,
//! and the generated service compiles and passes its own smoke test.
//!
//! The scaffold is the translation of the Python one to a Cargo project
//! (D45), so there is no Python fixture to compare with: the snapshots in
//! `tests/snapshots/` are the contract. `TEMPEST_UPDATE_SNAPSHOTS=1`
//! rewrites them after a deliberate change.
#![cfg(all(feature = "cli", feature = "settings"))]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempest_rust_sdk::cli::{CliIo, ScaffoldFile, ScaffoldOptions, Tempest, scaffold_files};

/// The extras each snapshot is rendered with, by snapshot name.
const VARIANTS: [(&str, &str); 2] = [("plain", ""), ("full", "auth,cache,queue,minio,email")];

fn render(files: &[ScaffoldFile]) -> String {
    let mut rendered: String = String::new();
    for file in files {
        rendered.push_str("=== ");
        rendered.push_str(&file.path);
        rendered.push_str(" ===\n");
        rendered.push_str(&file.content);
    }
    rendered
}

fn options(extras: &str, sdk_path: Option<PathBuf>) -> ScaffoldOptions {
    ScaffoldOptions {
        name: "shop-api".to_owned(),
        extras: extras.to_owned(),
        sdk_path,
        ..ScaffoldOptions::default()
    }
}

#[test]
fn scaffold_matches_the_snapshots() {
    let directory: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots");
    for (name, extras) in VARIANTS {
        let path: PathBuf = directory.join(format!("scaffold-{name}.txt"));
        let rendered: String = render(&scaffold_files(&options(extras, None)));
        if std::env::var_os("TEMPEST_UPDATE_SNAPSHOTS").is_some() {
            fs::create_dir_all(&directory).expect("creates");
            fs::write(&path, &rendered).expect("writes");
        }
        let snapshot: String =
            fs::read_to_string(&path).expect("snapshot: run with TEMPEST_UPDATE_SNAPSHOTS=1");
        assert_eq!(rendered, snapshot, "{name}");
    }
}

#[test]
fn scaffold_without_auth_has_no_user_table() {
    let plain: Vec<ScaffoldFile> = scaffold_files(&options("", None));
    assert!(
        plain
            .iter()
            .all(|file| file.path != "src/db/models/user.rs")
    );
    let manifest: &ScaffoldFile = plain
        .iter()
        .find(|file| file.path == "Cargo.toml")
        .expect("manifest");
    assert!(
        manifest
            .content
            .contains("features = [\"api\", \"cli\", \"postgres\", \"settings\", \"sqlite\"]")
    );
    let admin: Vec<ScaffoldFile> = scaffold_files(&options("admin", None));
    assert!(
        admin
            .iter()
            .any(|file| file.path == "src/db/models/user.rs")
    );
}

struct Run {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

fn tempest(args: &[&str], cwd: &Path) -> Run {
    let mut input: &[u8] = b"";
    let (mut stdout, mut stderr): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let mut io: CliIo<'_> = CliIo {
        cwd: cwd.to_path_buf(),
        env: BTreeMap::new(),
        stdin: &mut input,
        stdin_interactive: false,
        stdout: &mut stdout,
        stderr: &mut stderr,
    };
    let exit_code: i32 = Tempest::new().run_with(
        std::iter::once("tempest").chain(args.iter().copied()),
        &mut io,
    );
    Run {
        stdout: String::from_utf8(stdout).expect("utf-8"),
        stderr: String::from_utf8(stderr).expect("utf-8"),
        exit_code,
    }
}

/// A fresh directory outside the workspace, which would otherwise claim
/// the generated package as a member.
fn fresh(name: &str) -> PathBuf {
    let directory: PathBuf =
        std::env::temp_dir().join(format!("trs-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).expect("creates");
    directory
}

#[test]
fn new_writes_the_scaffold_and_refuses_to_overwrite() {
    let parent: PathBuf = fresh("cli-new");
    let run: Run = tempest(&["new", "shop-api", "--extras", "auth"], &parent);
    assert_eq!(run.exit_code, 0, "{}", run.stderr);
    let files: Vec<ScaffoldFile> = scaffold_files(&options("auth", None));
    assert!(run.stdout.starts_with(&format!(
        "Scaffolded {} files in {}\n",
        files.len(),
        parent.join("shop-api").display()
    )));
    for file in &files {
        let written: String =
            fs::read_to_string(parent.join("shop-api").join(&file.path)).expect("written");
        assert_eq!(written, file.content, "{}", file.path);
    }
    let again: Run = tempest(&["new", "shop-api"], &parent);
    assert_eq!(again.exit_code, 1);
    assert!(
        again
            .stderr
            .contains("already exists. Pass --force to overwrite.")
    );
    let bad: Run = tempest(&["new", "Shop"], &parent);
    assert_eq!(bad.exit_code, 2);
    assert!(bad.stderr.starts_with("error: project name must match"));
}

#[test]
fn generate_reads_the_pinned_features_back() {
    let parent: PathBuf = fresh("cli-generate");
    assert_eq!(
        tempest(&["new", "shop-api", "--extras", "cache"], &parent).exit_code,
        0
    );
    let project: PathBuf = parent.join("shop-api");
    let original: String =
        fs::read_to_string(project.join("docker-compose.yaml")).expect("compose");
    let nothing: Run = tempest(&["generate"], &project);
    assert_eq!(nothing.exit_code, 2);
    let refused: Run = tempest(&["generate", "--docker"], &project);
    assert_eq!(refused.exit_code, 1);
    let run: Run = tempest(
        &["generate", "--docker", "--dockerfile", "--force"],
        &project,
    );
    assert_eq!(run.exit_code, 0, "{}", run.stderr);
    assert!(run.stdout.contains("(extras: cache)"), "{}", run.stdout);
    assert_eq!(
        fs::read_to_string(project.join("docker-compose.yaml")).expect("compose"),
        original
    );
    let example: String = fs::read_to_string(project.join(".env.example")).expect("example");
    assert_eq!(
        example.matches("# Postgres container credentials").count(),
        1
    );
    assert!(example.contains("REDIS_URL=redis://localhost:6379/0"));
}

fn cargo(project: &Path, args: &[&str]) -> Output {
    Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(args)
        .current_dir(project)
        .env(
            "CARGO_TARGET_DIR",
            Path::new(env!("CARGO_TARGET_TMPDIR")).join("scaffold-target"),
        )
        .env_remove("RUSTFLAGS")
        .output()
        .expect("cargo runs")
}

fn assert_success(output: &Output, what: &str) -> String {
    let stdout: String = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{what}\n--- stdout\n{stdout}\n--- stderr\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

/// Generate `extras` next to the SDK checkout, build it offline against
/// the workspace's lock file and run its tests.
fn build(name: &str, extras: &str) -> PathBuf {
    let project: PathBuf = fresh(&format!("scaffold-{name}"));
    let sdk: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for file in scaffold_files(&options(extras, Some(sdk.clone()))) {
        let path: PathBuf = project.join(&file.path);
        fs::create_dir_all(path.parent().expect("parent")).expect("creates");
        fs::write(&path, file.content).expect("writes");
    }
    fs::copy(sdk.join("../../Cargo.lock"), project.join("Cargo.lock"))
        .expect("copies the lock file");
    assert_success(
        &cargo(&project, &["test", "--offline", "--quiet"]),
        "cargo test",
    );
    project
}

#[test]
fn scaffolded_services_build_and_pass_their_smoke_test() {
    build("plain", "");
    let project: PathBuf = build("full", "auth,cache,queue,minio,email");
    fs::copy(project.join(".env.example"), project.join(".env")).expect("copies .env");
    let tool = |args: &[&str]| -> Output {
        let mut full: Vec<&str> = vec!["run", "--offline", "--quiet", "--bin", "tempest", "--"];
        full.extend_from_slice(args);
        cargo(&project, &full)
    };
    assert_eq!(
        assert_success(&tool(&["sync-schema"]), "sync-schema"),
        "Schema in sync.\n"
    );
    let created: String = assert_success(
        &tool(&[
            "user",
            "create",
            "-e",
            "ana@example.com",
            "-p",
            "Sup3r-secret",
            "--admin",
        ]),
        "user create",
    );
    assert!(
        created.starts_with("Created admin: ana@example.com (id="),
        "{created}"
    );
    let listed: String = assert_success(&tool(&["user", "list"]), "user list");
    assert!(
        listed.contains("  ana@example.com  +admin  active"),
        "{listed}"
    );
    let checked: Output = tool(&["check-config"]);
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
}
