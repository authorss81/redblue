use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn rbl_and_redblue_files_run_and_import_modules() {
    let dir = TempDir::new("rb_rbl_mod");
    let modules = dir.path().join("modules");
    fs::create_dir_all(&modules).expect("modules dir");
    fs::write(
        modules.join("Greeter.rbl"),
        "to greet(name)\n    give back \"Hello, \" + name\nend\n",
    )
    .expect("write Greeter.rbl");

    let entry = dir.path().join("main.rbl");
    fs::write(&entry, "import Greeter\nsay Greeter.greet(\"Redblue\")\n").expect("write main.rbl");

    let rb = env!("CARGO_BIN_EXE_rb");
    let out = Command::new(rb)
        .args(["run", entry.to_str().unwrap()])
        .output()
        .expect("run rb");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "Hello, Redblue"
    );
}

#[test]
fn rbl_test_discovery_collects_rbl_and_redblue_tests() {
    let dir = TempDir::new("rb_rbl_test");
    fs::write(
        dir.path().join("redblue.manifest"),
        "name sample\nversion 0.1.0\n",
    )
    .expect("write redblue.manifest");
    let tests_dir = dir.path().join("tests");
    fs::create_dir_all(&tests_dir).expect("tests dir");
    fs::write(
        tests_dir.join("sample_test.rbl"),
        "test \"rbl works\"\n    expect 2 + 2 to be 4\nend\n",
    )
    .expect("write sample_test.rbl");
    fs::write(
        tests_dir.join("other_test.redblue"),
        "test \"redblue works\"\n    expect 3 * 3 to be 9\nend\n",
    )
    .expect("write other_test.redblue");

    let rb = env!("CARGO_BIN_EXE_rb");
    let out = Command::new(rb)
        .args(["test"])
        .current_dir(dir.path())
        .output()
        .expect("run rb test");
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Tests run: 2"), "stdout: {stdout}");
    assert!(stdout.contains("Passed: 2"), "stdout: {stdout}");
    assert!(stdout.contains("Failed: 0"), "stdout: {stdout}");
}

#[test]
fn edge_disasm_rejects_unknown_extension() {
    let dir = TempDir::new("rb_rbl_disasm");
    let bad = dir.path().join("notes.txt");
    fs::write(&bad, "say 1\n").expect("write notes.txt");

    let rb = env!("CARGO_BIN_EXE_rb");
    let out = Command::new(rb)
        .args(["disasm", bad.to_str().unwrap()])
        .output()
        .expect("run rb disasm");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(".rbl/.redblue/.rb"), "stderr: {stderr}");
}
