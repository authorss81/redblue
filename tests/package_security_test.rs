//! Package supply-chain security: offline `rb audit` advisories, typosquat
//! protection, and manifest-declared per-package capabilities.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_rb")
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/package-security-test")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir should be creatable");
    dir
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent should be creatable");
    }
    fs::write(path, text).expect("fixture file should be writable");
}

fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(binary())
        .args(args)
        .current_dir(dir)
        .env("RB_CACHE_DIR", dir.join("target-cache"))
        .output()
        .expect("rb should start")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn publish_module(registry: &Path, name: &str, version: &str, source: &str) {
    write(
        &registry
            .join("modules")
            .join(name)
            .join(version)
            .join(format!("{name}.rb")),
        source,
    );
}

fn write_lock(dir: &Path, name: &str, version: &str) {
    write(
        &dir.join("redblue.lock"),
        &format!("module {name} {version} modules/{name}/{version}/{name}.rb\n"),
    );
}

#[test]
fn edge_audit_empty_lockfile_passes_and_missing_advisory_index_is_refused() {
    let empty = scratch("audit-empty");
    write(&empty.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let passed = run_in(&empty, &["audit"]);
    assert!(
        passed.status.success(),
        "an empty lockfile must audit cleanly: {}",
        stderr(&passed)
    );
    assert!(
        stdout(&passed).contains("no pinned packages"),
        "empty audit should say there is nothing to audit, got: {}",
        stdout(&passed)
    );

    let missing = scratch("audit-missing-index");
    write(
        &missing.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Foo =1.0.0\n",
    );
    publish_module(&missing, "Foo", "1.0.0", "module Foo\nend\n");
    write_lock(&missing, "Foo", "1.0.0");
    let refused = run_in(&missing, &["audit"]);
    assert!(
        !refused.status.success(),
        "a pinned package with no advisory index must be refused"
    );
    let err = stderr(&refused);
    assert!(
        err.contains("no advisory index") && err.contains("Foo") && err.contains("1.0.0"),
        "the missing-index refusal must name the package and version, got:\n{err}"
    );

    let explicit = missing.join("missing-advisories.json");
    let refused_explicit = run_in(
        &missing,
        &[
            "audit",
            "--advisories",
            explicit.to_str().expect("path should be UTF-8"),
        ],
    );
    assert!(
        !refused_explicit.status.success(),
        "an explicit missing advisory file must be refused"
    );
    assert!(
        stderr(&refused_explicit).contains("Cannot read advisory index"),
        "a missing explicit advisory index should be a named read error, got:\n{}",
        stderr(&refused_explicit)
    );
}

#[test]
fn edge_audit_reports_yanked_and_cve_versions_and_passes_clean_index() {
    let dir = scratch("audit-advisories");
    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Foo =1.0.0\n",
    );
    publish_module(&dir, "Foo", "1.0.0", "module Foo\nend\n");
    write_lock(&dir, "Foo", "1.0.0");

    write(
        &dir.join("advisories.json"),
        r#"{"advisories":[{"package":"Foo","version":"2.0.0","id":"CVE-OLD-1"}]}"#,
    );
    let clean = run_in(&dir, &["audit"]);
    assert!(
        clean.status.success(),
        "an advisory for a different version must not fail the audit: {}",
        stderr(&clean)
    );
    assert!(
        stdout(&clean).contains("Audit passed: 1 pinned package"),
        "clean audit should report the audited pin count, got: {}",
        stdout(&clean)
    );

    write(
        &dir.join("advisories.json"),
        r#"{"advisories":[{"package":"Foo","version":"1.0.0","yanked":true,"id":"RB-YANK-1"}]}"#,
    );
    let yanked = run_in(&dir, &["audit"]);
    assert!(!yanked.status.success(), "a yanked package must fail audit");
    let err = stderr(&yanked);
    assert!(
        err.contains("Audit failed")
            && err.contains("Foo")
            && err.contains("1.0.0")
            && err.contains("yanked")
            && err.contains("RB-YANK-1"),
        "the yanked refusal must name package, version and advisory, got:\n{err}"
    );

    write(
        &dir.join("advisories.json"),
        r#"{"advisories":[{"package":"Foo","version":"1.0.0","id":"CVE-2026-0001"}]}"#,
    );
    let vulnerable = run_in(&dir, &["audit"]);
    assert!(
        !vulnerable.status.success(),
        "a CVE-affected package must fail audit"
    );
    let err = stderr(&vulnerable);
    assert!(
        err.contains("Foo") && err.contains("1.0.0") && err.contains("CVE-2026-0001"),
        "the CVE refusal must name package, version and advisory, got:\n{err}"
    );
}

#[test]
fn edge_typosquat_install_and_publish_refuse_one_character_typo_unless_allowed() {
    let base = scratch("typosquat");
    let registry = base.join("registry");
    fs::create_dir_all(&registry).expect("registry should be creatable");
    let registry_text = registry.to_str().expect("path should be UTF-8");
    publish_module(&registry, "Foo", "1.0.0", "module Foo\nend\n");

    let consumer = base.join("consumer");
    write(
        &consumer.join("redblue.manifest"),
        "name app\nversion 0.1.0\n",
    );
    let typo = run_in(&consumer, &["install", "Fo", "--registry", registry_text]);
    assert!(
        !typo.status.success(),
        "installing a one-character typo of a verified package must be refused"
    );
    let err = stderr(&typo);
    assert!(
        err.contains("typosquat")
            && err.contains("Fo")
            && err.contains("Foo")
            && err.contains("Levenshtein")
            && err.contains("--allow-unofficial"),
        "the typosquat refusal must name the typo, suggestion and flag, got:\n{err}"
    );
    assert!(
        !consumer.join("redblue.lock").exists(),
        "a refused typosquat install must not write a lockfile"
    );

    let verified = run_in(&consumer, &["install", "Foo", "--registry", registry_text]);
    assert!(
        verified.status.success(),
        "the verified package name must pass: {}",
        stderr(&verified)
    );

    let publisher = base.join("publisher");
    write(
        &publisher.join("redblue.manifest"),
        "name Fo\nversion 1.0.0\n",
    );
    write(&publisher.join("src/Fo.rb"), "module Fo\nend\n");
    let refused = run_in(&publisher, &["publish", "--registry", registry_text]);
    assert!(
        !refused.status.success(),
        "publishing a typosquat name must be refused"
    );
    let err = stderr(&refused);
    assert!(
        err.contains("typosquat") && err.contains("Foo") && err.contains("--allow-unofficial"),
        "publish refusal must suggest the verified name and the override flag, got:\n{err}"
    );
    assert!(
        !registry.join("modules/Fo").exists(),
        "a refused publish must not create a module directory"
    );

    let allowed = run_in(
        &publisher,
        &["publish", "--allow-unofficial", "--registry", registry_text],
    );
    assert!(
        allowed.status.success(),
        "an explicit --allow-unofficial publish must be accepted: {}",
        stderr(&allowed)
    );
    assert!(
        registry.join("modules/Fo/1.0.0/Fo.rb").is_file(),
        "the allowed publish should write the module"
    );
}

#[test]
fn edge_package_capabilities_enforced_undeclared_and_declared_granted() {
    let dir = scratch("capabilities-undeclared");
    let out = dir.join("out.txt");
    let caught = format!(
        "set caught to \"no\"\n\
         try\n\
         \x20   files.write(\"{}\", \"blocked\")\n\
         catch error of Runtime failure\n\
         \x20   set caught to failure.message\n\
         end\n\
         say caught\n",
        out.to_string_lossy().replace('\\', "\\\\")
    );
    write(&dir.join("main.rb"), &caught);
    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ncapabilities none\n",
    );
    let denied = run_in(&dir, &["run", "--allow-write", "main.rb"]);
    assert!(
        denied.status.success(),
        "a PermissionError from a package capability must be catchable: {}",
        stderr(&denied)
    );
    assert!(
        stdout(&denied).contains("PermissionError")
            && stdout(&denied).contains("\"write\"")
            && stdout(&denied).contains("app"),
        "the catch must see a PermissionError naming the write capability and package, got:\n{}",
        stdout(&denied)
    );
    assert!(
        !out.exists(),
        "an undeclared capability must not perform the write"
    );

    let net_source = "set caught to \"no\"\n\
         try\n\
         \x20   network.get(\"http://127.0.0.1:1\")\n\
         catch error of Runtime failure\n\
         \x20   set caught to failure.message\n\
         end\n\
         say caught\n";
    write(&dir.join("network.rb"), net_source);
    let denied_net = run_in(&dir, &["run", "--allow-net", "network.rb"]);
    assert!(
        denied_net.status.success(),
        "a denied network capability must be catchable: {}",
        stderr(&denied_net)
    );
    assert!(
        stdout(&denied_net).contains("PermissionError") && stdout(&denied_net).contains("\"net\""),
        "the refused network call must name the net capability, got:\n{}",
        stdout(&denied_net)
    );

    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ncapabilities write\n",
    );
    let allowed_source = format!(
        "files.write(\"{}\", \"allowed\")\nsay \"wrote\"\n",
        out.to_string_lossy().replace('\\', "\\\\")
    );
    write(&dir.join("allowed.rb"), &allowed_source);
    let allowed = run_in(&dir, &["run", "--allow-write", "allowed.rb"]);
    assert!(
        allowed.status.success(),
        "a declared and granted capability must run: {}",
        stderr(&allowed)
    );
    assert_eq!(
        fs::read_to_string(&out).expect("the declared write should create the file"),
        "allowed"
    );
    assert_eq!(stdout(&allowed), "wrote\n");

    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ncapabilities telepathy\n",
    );
    let unknown = run_in(&dir, &["run", "--allow-write", "allowed.rb"]);
    assert!(
        !unknown.status.success(),
        "an unknown capability name must be refused"
    );
    let err = stderr(&unknown);
    assert!(
        err.contains("unknown capability") && err.contains("telepathy"),
        "the unknown capability refusal must name the bad capability, got:\n{err}"
    );
}

#[test]
fn edge_module_declared_capabilities_are_enforced_per_package() {
    let base = scratch("capabilities-module");
    let registry = base.join("registry");
    let module_dir = registry.join("modules/Foo/1.0.0");
    write(
        &module_dir.join("Foo.rb"),
        "module Foo\n    to attempt()\n        files.write(\"from-module.txt\", \"x\")\n        give back \"ok\"\n    end\n    export all\nend\n",
    );
    write(
        &module_dir.join("redblue.manifest"),
        "name Foo\nversion 1.0.0\ncapabilities none\n",
    );
    let consumer = base.join("consumer");
    write(
        &consumer.join("redblue.manifest"),
        "name app\nversion 0.1.0\n",
    );
    let registry_text = registry.to_str().expect("path should be UTF-8");
    let added = run_in(&consumer, &["add", "Foo", "--registry", registry_text]);
    assert!(
        added.status.success(),
        "adding the module should succeed: {}",
        stderr(&added)
    );
    write(&consumer.join("main.rb"), "import Foo\nsay Foo.attempt()\n");
    let denied = run_in(
        &consumer,
        &["run", "--allow-read", "--allow-write", "main.rb"],
    );
    assert!(
        !denied.status.success(),
        "a module function must not exceed its package's declared capabilities"
    );
    let err = stderr(&denied);
    assert!(
        err.contains("PermissionError") && err.contains("\"write\"") && err.contains("Foo"),
        "the module refusal must be a PermissionError naming package Foo, got:\n{err}"
    );
    assert!(
        !consumer.join("from-module.txt").exists(),
        "the undeclared module write must not run"
    );
}

#[test]
fn edge_module_with_no_capabilities_imports_and_runs_pure_function() {
    let base = scratch("capabilities-pure-module");
    let registry = base.join("registry");
    let module_dir = registry.join("modules/Foo/1.0.0");
    write(
        &module_dir.join("Foo.rb"),
        "module Foo\n    to greet()\n        give back \"hi\"\n    end\n    export all\nend\n",
    );
    write(
        &module_dir.join("redblue.manifest"),
        "name Foo\nversion 1.0.0\ncapabilities none\n",
    );
    let consumer = base.join("consumer");
    write(
        &consumer.join("redblue.manifest"),
        "name app\nversion 0.1.0\n",
    );
    let registry_text = registry.to_str().expect("path should be UTF-8");
    let added = run_in(&consumer, &["add", "Foo", "--registry", registry_text]);
    assert!(
        added.status.success(),
        "adding the module should succeed: {}",
        stderr(&added)
    );
    write(&consumer.join("main.rb"), "import Foo\nsay Foo.greet()\n");
    let ran = run_in(&consumer, &["run", "--allow-read", "main.rb"]);
    assert!(
        ran.status.success(),
        "loading a module that declares no capabilities must not deny its own import read: {}",
        stderr(&ran)
    );
    assert_eq!(stdout(&ran), "hi\n");
}

#[test]
fn edge_module_capability_refusal_from_exported_function_is_catchable() {
    let base = scratch("capabilities-catchable-module");
    let registry = base.join("registry");
    let module_dir = registry.join("modules/Foo/1.0.0");
    write(
        &module_dir.join("Foo.rb"),
        "module Foo\n    to attempt()\n        files.write(\"from-module.txt\", \"x\")\n        give back \"ok\"\n    end\n    export all\nend\n",
    );
    write(
        &module_dir.join("redblue.manifest"),
        "name Foo\nversion 1.0.0\ncapabilities none\n",
    );
    let consumer = base.join("consumer");
    write(
        &consumer.join("redblue.manifest"),
        "name app\nversion 0.1.0\n",
    );
    let registry_text = registry.to_str().expect("path should be UTF-8");
    let added = run_in(&consumer, &["add", "Foo", "--registry", registry_text]);
    assert!(
        added.status.success(),
        "adding the module should succeed: {}",
        stderr(&added)
    );
    write(
        &consumer.join("main.rb"),
        "import Foo\nset caught to \"no\"\ntry\n    Foo.attempt()\ncatch error of Runtime failure\n    set caught to failure.message\nend\nsay caught\n",
    );
    let ran = run_in(
        &consumer,
        &["run", "--allow-read", "--allow-write", "main.rb"],
    );
    assert!(
        ran.status.success(),
        "a module function's capability denial must be catchable: {}",
        stderr(&ran)
    );
    let out = stdout(&ran);
    assert!(
        out.contains("PermissionError") && out.contains("\"write\"") && out.contains("Foo"),
        "the catch must name the denied write and package Foo, got:\n{out}"
    );
    assert!(
        !consumer.join("from-module.txt").exists(),
        "the denied module write must not create a file"
    );
}
