//! Contract test: `DatabaseBackup` runs the tools Python's runs, with the
//! same arguments and `PGPASSWORD`, writes the same files with the same
//! modes, and fails with the same messages.
//!
//! `tests/fixtures/backup.json` is recorded by
//! `scripts/python_backup_fixtures.py` against fake `pg_dump`,
//! `pg_restore`, `psql` and `docker` scripts. Each step needs its own
//! working directory and `PATH`, so the test runs every step in a child
//! process of this test binary (`backup_step_child`) instead of changing
//! the environment of the test process.
#![cfg(all(feature = "db", unix))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Map, Value, json};
use tempest_rust_sdk::db::DatabaseBackup;

const FIXTURES: &str = include_str!("fixtures/backup.json");

fn scratch(name: &str) -> PathBuf {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("tempest-backup-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn stamp_free(text: &str) -> String {
    let bytes: &[u8] = text.as_bytes();
    let mut out: String = String::new();
    let mut index: usize = 0;
    while index < bytes.len() {
        let window: Option<&[u8]> = bytes.get(index..index + 15);
        let is_stamp: bool = window.is_some_and(|window| {
            window[..8].iter().all(u8::is_ascii_digit)
                && window[8] == b'-'
                && window[9..].iter().all(u8::is_ascii_digit)
        });
        if is_stamp {
            out.push_str("<stamp>");
            index += 15;
        } else {
            out.push(char::from(bytes[index]));
            index += 1;
        }
    }
    out
}

fn mode(path: &Path) -> String {
    format!(
        "0o{:o}",
        fs::metadata(path).expect("meta").permissions().mode() & 0o777
    )
}

fn walk(root: &Path, dir: &Path, files: &mut Map<String, Value>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| entry.expect("entry").path())
        .collect();
    entries.sort();
    for path in entries {
        let relative: String = path
            .strip_prefix(root)
            .expect("under root")
            .to_string_lossy()
            .into_owned();
        if path.is_dir() {
            if matches!(
                path.file_name().and_then(|name| name.to_str()),
                Some("backups" | "out")
            ) {
                files.insert(format!("{relative}/"), json!({"mode": mode(&path)}));
            }
            walk(root, &path, files);
        } else if path.file_name().is_some_and(|name| name != "fake.log") {
            files.insert(
                stamp_free(&relative),
                json!({"content": fs::read_to_string(&path).expect("read"), "mode": mode(&path)}),
            );
        }
    }
}

fn calls(log: &Path, bin: &Path) -> Value {
    let Ok(text) = fs::read_to_string(log) else {
        return json!([]);
    };
    let text: String = stamp_free(&text.replace(&bin.to_string_lossy().into_owned(), "<bin>"));
    let lines: Vec<&str> = text.split('\n').collect();
    let mut found: Vec<Value> = Vec::new();
    let mut index: usize = 0;
    while index + 2 < lines.len() {
        let argv: Vec<&str> = lines[index].split('\t').collect();
        found
            .push(json!({"argv": argv, "pgpassword": lines[index + 1], "stdin": lines[index + 2]}));
        index += 3;
    }
    Value::Array(found)
}

#[test]
fn backup_step_child() {
    let Ok(raw) = std::env::var("TEMPEST_BACKUP_STEP") else {
        return;
    };
    let step: Value = serde_json::from_str(&raw).expect("step");
    let backup = DatabaseBackup::new(
        step["url"].as_str().expect("url"),
        step["docker"].as_str().map(str::to_owned),
    );
    let outcome: Result<Value, tempest_rust_sdk::db::BackupError> = if step["op"] == "backup" {
        backup
            .backup(
                step["output"].as_str().map(Path::new),
                step["plain"].as_bool(),
            )
            .map(|written| json!(stamp_free(&written.to_string_lossy())))
    } else {
        backup
            .restore(
                Path::new(step["source"].as_str().expect("source")),
                step["clean"].as_bool().unwrap_or(true),
            )
            .map(|()| Value::Null)
    };
    let result: Value = outcome.unwrap_or_else(
        |error| json!({"error": error.python_name(), "message": error.to_string()}),
    );
    fs::write(
        std::env::var("TEMPEST_BACKUP_RESULT").expect("result path"),
        result.to_string(),
    )
    .expect("write result");
}

#[test]
fn backups_match_python() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let bin: PathBuf = scratch("bin");
    for tool in ["pg_dump", "pg_restore", "psql", "docker"] {
        let path: PathBuf = bin.join(tool);
        fs::write(&path, fixtures["fake_tool"].as_str().expect("tool")).expect("tool");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let steps = fixtures["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 26);
    for expected in steps {
        let name: &str = expected["name"].as_str().expect("name");
        let root: PathBuf = scratch(name);
        for (file, content) in fixtures["seed_files"].as_object().expect("seed") {
            let path: PathBuf = root.join(file);
            fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            fs::write(&path, content.as_str().expect("content")).expect("seed");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");
        }
        let replay: &Value = &expected["input"];
        let result_path: PathBuf = root.with_extension("result");
        let mut child = Command::new(std::env::current_exe().expect("test binary"));
        child
            .args(["--exact", "backup_step_child", "--test-threads=1", "-q"])
            .current_dir(&root)
            .stdout(Stdio::null())
            .env("TEMPEST_BACKUP_STEP", replay.to_string())
            .env("TEMPEST_BACKUP_RESULT", &result_path)
            .env("FAKE_LOG", root.join("fake.log"))
            .env_remove("PGPASSWORD")
            .env_remove("FAKE_FAIL");
        if replay["tools"] == json!(false) {
            child.env("PATH", root.join("empty"));
        } else {
            child.env("PATH", &bin);
        }
        if replay["fail"] == json!(true) {
            child.env("FAKE_FAIL", "1");
        }
        let status = child.status().expect("child runs");
        assert!(status.success(), "step {name}: child failed");
        let result: Value =
            serde_json::from_str(&fs::read_to_string(&result_path).expect("result")).expect("json");
        fs::remove_file(&result_path).expect("cleanup");
        let mut files: Map<String, Value> = Map::new();
        walk(&root, &root, &mut files);
        let got: Value = json!({
            "name": name,
            "input": replay,
            "result": result,
            "calls": calls(&root.join("fake.log"), &bin),
            "files": files,
        });
        assert_eq!(&got, expected, "step {name}");
        fs::remove_dir_all(&root).expect("cleanup");
    }
    fs::remove_dir_all(&bin).expect("cleanup");
}
