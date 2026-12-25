//! Package lifecycle CLI: `rb install`, `rb add`, `rb remove`, `rb update`,
//! `rb search`, `rb tree`, `rb publish` and their `rb pkg` aliases.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_rb")
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/package-cli-test")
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

fn publish_module(registry: &Path, name: &str, version: &str, source: &str) {
    let dir = registry.join("modules").join(name).join(version);
    write(&dir.join(format!("{name}.rb")), source);
}

fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(binary())
        .args(args)
        .current_dir(dir)
        .env("RB_CACHE_DIR", dir.join("target-cache"))
        .output()
        .expect("rb should start")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn lock_digest(lock: &str, name: &str) -> String {
    lock.lines()
        .find(|line| line.starts_with(&format!("module {name} ")))
        .and_then(|line| line.split_whitespace().last())
        .expect("lock line should carry a digest")
        .to_string()
}

#[test]
fn install_unknown_package_is_a_named_error_not_the_usage_banner() {
    let dir = scratch("install-unknown");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    publish_module(&dir, "Known", "1.0.0", "module Known\nend\n");

    let output = run_in(&dir, &["install", "Missing"]);
    assert!(
        !output.status.success(),
        "`rb install Missing` must fail, stdout:\n{}",
        stdout(&output)
    );
    let err = stderr(&output);
    assert!(
        err.contains("Missing") && err.contains("published"),
        "the failure must name the missing package and why, got:\n{err}"
    );
    assert!(
        !err.contains("Usage:") && !stdout(&output).contains("Usage:"),
        "an install failure must not fall through to the usage banner:\n{err}"
    );
}

const FOO_V1: &str = r#"module Foo
    to answer()
        give back 42
    end

    export all
end
"#;

fn module_source(version: &str) -> String {
    format!(
        "module Foo\n    to answer()\n        give back \"{version}\"\n    end\n\n    export all\nend\n"
    )
}

#[test]
fn add_and_remove_rewrite_manifest_and_lock_deterministically_and_hydrate_cache() {
    let dir = scratch("add-remove");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);

    let first = run_in(&dir, &["add", "Foo"]);
    assert!(
        first.status.success(),
        "rb add Foo failed: {}",
        stderr(&first)
    );
    assert!(
        stdout(&first).contains("Added Foo *"),
        "add should report what it changed, got: {}",
        stdout(&first)
    );

    let manifest_bytes = fs::read(dir.join("redblue.manifest")).expect("manifest should exist");
    let manifest_text = String::from_utf8(manifest_bytes.clone()).unwrap();
    assert_eq!(
        manifest_text, "name app\nversion 0.1.0\ndependency Foo *\n",
        "add must rewrite the manifest canonically"
    );

    let lock_bytes = fs::read(dir.join("redblue.lock")).expect("lock should be written");
    let lock_text = String::from_utf8(lock_bytes.clone()).unwrap();
    assert!(
        lock_text.contains("module Foo 1.0.0 modules/Foo/1.0.0/Foo.rb sha256:"),
        "lock must record the resolved module and its digest:\n{lock_text}"
    );
    let digest = lock_text
        .lines()
        .find(|line| line.starts_with("module Foo "))
        .and_then(|line| line.split_whitespace().last())
        .expect("lock line should carry a digest");
    let hex = digest
        .strip_prefix("sha256:")
        .expect("digest should be sha256-prefixed");
    let cached = dir.join("target-cache").join(hex).join("Foo.rb");
    assert!(
        cached.is_file(),
        "the content-addressed cache entry should be hydrated at {}",
        cached.display()
    );
    assert_eq!(
        fs::read(&cached).unwrap(),
        FOO_V1.as_bytes(),
        "cached bytes must match the published module"
    );

    let second = run_in(&dir, &["add", "Foo"]);
    assert!(
        second.status.success(),
        "second add should be a no-op success: {}",
        stderr(&second)
    );
    assert_eq!(
        fs::read(dir.join("redblue.manifest")).unwrap(),
        manifest_bytes,
        "a second add must not change the manifest"
    );
    assert_eq!(
        fs::read(dir.join("redblue.lock")).unwrap(),
        lock_bytes,
        "a second add must not change the lockfile"
    );

    write(&dir.join("main.rb"), "import Foo\nsay Foo.answer()\n");
    let ran = run_in(&dir, &["run", "main.rb"]);
    assert!(
        ran.status.success(),
        "the installed package should run through the lock: {}",
        stderr(&ran)
    );
    assert_eq!(stdout(&ran), "42\n");

    let removed = run_in(&dir, &["remove", "Foo"]);
    assert!(
        removed.status.success(),
        "rb remove Foo failed: {}",
        stderr(&removed)
    );
    assert_eq!(
        fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
        "name app\nversion 0.1.0\n",
        "remove must rewrite the manifest without the dependency"
    );
    assert!(
        !dir.join("redblue.lock").exists(),
        "removing the last dependency must remove the stale lockfile"
    );

    let manifest_after = fs::read(dir.join("redblue.manifest")).unwrap();
    let removed_again = run_in(&dir, &["remove", "Foo"]);
    assert!(
        removed_again.status.success(),
        "a second remove should be a no-op success: {}",
        stderr(&removed_again)
    );
    assert_eq!(
        fs::read(dir.join("redblue.manifest")).unwrap(),
        manifest_after,
        "a second remove must not change the manifest"
    );
    assert!(!dir.join("redblue.lock").exists());
}

#[test]
fn edge_add_and_remove_preserve_manifest_comments_blank_lines_and_order() {
    let dir = scratch("manifest-comments");
    let original = concat!(
        "# project manifest\n",
        "name app\n",
        "\n",
        "version 0.1.0\n",
        "# keep this comment\n",
        "dependency Foo =1.0.0\n",
    );
    write(&dir.join("redblue.manifest"), original);
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);
    publish_module(&dir, "Bar", "1.0.0", "module Bar\nend\n");

    let added = run_in(&dir, &["add", "Bar"]);
    assert!(added.status.success(), "add Bar failed: {}", stderr(&added));
    assert_eq!(
        fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
        format!("{original}dependency Bar *\n"),
        "add must append only the new dependency line and keep comments, blank lines and order"
    );

    let removed = run_in(&dir, &["remove", "Foo"]);
    assert!(
        removed.status.success(),
        "remove Foo failed: {}",
        stderr(&removed)
    );
    assert_eq!(
        fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
        concat!(
            "# project manifest\n",
            "name app\n",
            "\n",
            "version 0.1.0\n",
            "# keep this comment\n",
            "dependency Bar *\n",
        ),
        "remove must delete only the removed dependency line and keep every other line"
    );
}

#[test]
fn edge_add_and_remove_preserve_crlf_manifest_line_endings() {
    let dir = scratch("manifest-crlf");
    let original = "name app\r\nversion 0.1.0\r\ndependency Foo =1.0.0\r\n";
    write(&dir.join("redblue.manifest"), original);
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);
    publish_module(&dir, "Bar", "1.0.0", "module Bar\nend\n");

    let added = run_in(&dir, &["add", "Bar"]);
    assert!(added.status.success(), "add Bar failed: {}", stderr(&added));
    assert_eq!(
        fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
        "name app\r\nversion 0.1.0\r\ndependency Foo =1.0.0\r\ndependency Bar *\r\n",
        "add must keep CRLF line endings for existing and appended lines"
    );

    let removed = run_in(&dir, &["remove", "Foo"]);
    assert!(
        removed.status.success(),
        "remove Foo failed: {}",
        stderr(&removed)
    );
    assert_eq!(
        fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
        "name app\r\nversion 0.1.0\r\ndependency Bar *\r\n",
        "remove must delete only Foo's line and keep the remaining CRLF bytes"
    );

    let tree = run_in(&dir, &["tree"]);
    assert!(
        tree.status.success(),
        "the rewritten CRLF manifest must still parse cleanly: {}",
        stderr(&tree)
    );
    assert!(
        stdout(&tree).contains("app 0.1.0") && stdout(&tree).contains("Bar 1.0.0"),
        "tree should read the CRLF manifest and its dependency:\n{}",
        stdout(&tree)
    );
}

#[test]
fn edge_add_and_remove_preserve_bom_prefixed_manifest() {
    let dir = scratch("manifest-bom");
    let original = "\u{feff}name app\nversion 0.1.0\ndependency Foo =1.0.0";
    write(&dir.join("redblue.manifest"), original);
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);
    publish_module(&dir, "Bar", "1.0.0", "module Bar\nend\n");

    let added = run_in(&dir, &["add", "Bar"]);
    assert!(added.status.success(), "add Bar failed: {}", stderr(&added));
    assert_eq!(
        fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
        "\u{feff}name app\nversion 0.1.0\ndependency Foo =1.0.0\ndependency Bar *\n",
        "add must keep the leading BOM and insert a newline before appending to a \
         manifest with no trailing newline"
    );

    let removed = run_in(&dir, &["remove", "Foo"]);
    assert!(
        removed.status.success(),
        "remove Foo failed: {}",
        stderr(&removed)
    );
    assert_eq!(
        fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
        "\u{feff}name app\nversion 0.1.0\ndependency Bar *\n",
        "remove must delete only Foo's line and keep the leading BOM"
    );

    let tree = run_in(&dir, &["tree"]);
    assert!(
        tree.status.success(),
        "the rewritten BOM manifest must still parse cleanly: {}",
        stderr(&tree)
    );
    assert!(
        stdout(&tree).contains("app 0.1.0") && stdout(&tree).contains("Bar 1.0.0"),
        "tree should read the BOM manifest and its dependency:\n{}",
        stdout(&tree)
    );
}

#[test]
fn edge_tree_refuses_lockfile_disagreement_with_manifest_pin() {
    let dir = scratch("tree-lock-mismatch");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);
    let added = run_in(&dir, &["add", "Foo"]);
    assert!(added.status.success(), "add failed: {}", stderr(&added));
    publish_module(&dir, "Foo", "2.0.0", &module_source("2.0.0"));
    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Foo =2.0.0\n",
    );

    let tree = run_in(&dir, &["tree"]);
    assert!(
        !tree.status.success(),
        "tree must refuse when the manifest pin disagrees with redblue.lock, stdout:\n{}",
        stdout(&tree)
    );
    let err = stderr(&tree);
    assert!(
        err.contains("redblue.lock")
            && err.contains("Foo")
            && err.contains("1.0.0")
            && err.contains("2.0.0"),
        "the refusal must name the lockfile and both disagreeing versions, got:\n{err}"
    );
    assert!(
        !stdout(&tree).contains("Foo 2.0.0"),
        "tree must not print a version the lockfile refuses:\n{}",
        stdout(&tree)
    );
}

#[test]
fn edge_publish_versions_with_identical_source_and_different_manifests_cache_separately() {
    let base = scratch("manifest-only-version");
    let registry = base.join("registry");
    fs::create_dir_all(&registry).unwrap();
    let registry_text = registry.to_str().unwrap();
    let publisher = base.join("publisher");
    let manifest_v1 = "name Foo\nversion 1.0.0\nlanguage 0.2.0 to 0.2.0\n";
    let manifest_v2 = "name Foo\nversion 1.0.1\nlanguage 0.2.0 to 0.2.0\n";
    write(&publisher.join("redblue.manifest"), manifest_v1);
    write(&publisher.join("src/Foo.rb"), FOO_V1);

    let first = run_in(&publisher, &["publish", "--registry", registry_text]);
    assert!(
        first.status.success(),
        "publish 1.0.0 failed: {}",
        stderr(&first)
    );
    write(&publisher.join("redblue.manifest"), manifest_v2);
    let second = run_in(&publisher, &["publish", "--registry", registry_text]);
    assert!(
        second.status.success(),
        "publishing a new version whose source bytes are unchanged and whose manifest differs \
         must succeed: {}",
        stderr(&second)
    );
    assert_eq!(
        fs::read(registry.join("modules/Foo/1.0.0/Foo.rb")).unwrap(),
        FOO_V1.as_bytes()
    );
    assert_eq!(
        fs::read(registry.join("modules/Foo/1.0.1/Foo.rb")).unwrap(),
        FOO_V1.as_bytes(),
        "both published versions must share identical source bytes"
    );

    let consumer = base.join("consumer");
    write(
        &consumer.join("redblue.manifest"),
        "name app\nversion 0.1.0\n",
    );

    let added_latest = run_in(&consumer, &["add", "Foo", "--registry", registry_text]);
    assert!(
        added_latest.status.success(),
        "add Foo (newest 1.0.1) failed: {}",
        stderr(&added_latest)
    );
    let lock_v2 = fs::read_to_string(consumer.join("redblue.lock")).unwrap();
    let digest_v2 = lock_digest(&lock_v2, "Foo");
    let cache_v2 = consumer
        .join("target-cache")
        .join(digest_v2.strip_prefix("sha256:").unwrap());
    assert_eq!(
        fs::read_to_string(cache_v2.join("redblue.manifest")).unwrap(),
        manifest_v2,
        "cache entry for 1.0.1 must carry its own manifest"
    );

    let removed = run_in(&consumer, &["remove", "Foo"]);
    assert!(
        removed.status.success(),
        "remove Foo failed: {}",
        stderr(&removed)
    );

    let added_old = run_in(
        &consumer,
        &["add", "Foo", "1.0.0", "--registry", registry_text],
    );
    assert!(
        added_old.status.success(),
        "adding Foo 1.0.0 with the same source but a different manifest must not collide with \
         the cache entry for 1.0.1: {}",
        stderr(&added_old)
    );
    let lock_v1 = fs::read_to_string(consumer.join("redblue.lock")).unwrap();
    let digest_v1 = lock_digest(&lock_v1, "Foo");
    assert_ne!(
        digest_v1, digest_v2,
        "the content address must cover the manifest as well as the source bytes"
    );
    let cache_v1 = consumer
        .join("target-cache")
        .join(digest_v1.strip_prefix("sha256:").unwrap());
    assert_eq!(
        fs::read_to_string(cache_v1.join("redblue.manifest")).unwrap(),
        manifest_v1,
        "both manifest-only versions must keep separate valid cache entries"
    );
}

#[test]
fn edge_empty_manifest_supports_install_update_tree_and_pkg_aliases() {
    let dir = scratch("empty-manifest");
    write(&dir.join("redblue.manifest"), "");
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);

    let empty_update = run_in(&dir, &["update"]);
    assert!(
        empty_update.status.success(),
        "update on an empty manifest should succeed: {}",
        stderr(&empty_update)
    );
    assert!(!dir.join("redblue.lock").exists());

    let empty_tree = run_in(&dir, &["pkg", "tree"]);
    assert!(
        empty_tree.status.success(),
        "tree failed: {}",
        stderr(&empty_tree)
    );
    assert_eq!(stdout(&empty_tree), "project\n");

    let installed = run_in(&dir, &["install", "Foo"]);
    assert!(
        installed.status.success(),
        "install into an empty manifest failed: {}",
        stderr(&installed)
    );
    assert_eq!(
        fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
        "dependency Foo *\n",
        "install should write only the dependency line into an empty manifest"
    );
    let lock_text = fs::read_to_string(dir.join("redblue.lock")).unwrap();
    assert!(
        lock_text.contains("module Foo 1.0.0 "),
        "lock:\n{lock_text}"
    );

    let pkg_update = run_in(&dir, &["pkg", "update"]);
    assert!(
        pkg_update.status.success(),
        "pkg update failed: {}",
        stderr(&pkg_update)
    );
    assert!(
        stdout(&pkg_update).contains("Already up to date"),
        "a second update should be a no-op: {}",
        stdout(&pkg_update)
    );

    let tree = run_in(&dir, &["pkg", "tree"]);
    assert!(tree.status.success(), "pkg tree failed: {}", stderr(&tree));
    assert!(
        stdout(&tree).contains("Foo 1.0.0"),
        "tree should show the resolved dependency:\n{}",
        stdout(&tree)
    );

    let removed = run_in(&dir, &["pkg", "remove", "Foo"]);
    assert!(
        removed.status.success(),
        "pkg remove failed: {}",
        stderr(&removed)
    );
    assert_eq!(
        fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
        "",
        "removing the only dependency leaves the empty manifest empty"
    );
    assert!(!dir.join("redblue.lock").exists());
}

#[test]
fn edge_missing_registry_is_a_named_error() {
    let dir = scratch("missing-registry");
    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Foo =1.0.0\n",
    );
    let missing = dir.join("no-such-registry");
    let missing_text = missing.to_str().unwrap();

    for args in [
        vec!["add", "Foo", "--registry", missing_text],
        vec!["tree", "--registry", missing_text],
        vec!["search", "Foo", "--registry", missing_text],
    ] {
        let output = run_in(&dir, &args);
        assert!(
            !output.status.success(),
            "`rb {}` with a missing registry must fail",
            args.join(" ")
        );
        let err = stderr(&output);
        assert!(
            err.contains("Registry directory") && err.contains("no-such-registry"),
            "the failure should name the missing registry, got:\n{err}"
        );
        assert!(
            !err.contains("Usage:") && !stdout(&output).contains("Usage:"),
            "it must not fall through to the usage banner:\n{err}"
        );
    }
}

#[test]
fn edge_duplicate_dependency_is_refused() {
    let dir = scratch("duplicate-dependency");
    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Foo =1.0.0\n",
    );
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);
    publish_module(&dir, "Foo", "2.0.0", &module_source("2.0.0"));

    let conflicting = run_in(&dir, &["add", "Foo", "2.0.0"]);
    assert!(
        !conflicting.status.success(),
        "adding a conflicting duplicate version must fail"
    );
    let err = stderr(&conflicting);
    assert!(
        err.contains("already declared") && err.contains("Foo"),
        "the failure should name the duplicate dependency, got:\n{err}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
        "name app\nversion 0.1.0\ndependency Foo =1.0.0\n",
        "a refused add must leave the manifest untouched"
    );

    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Foo =1.0.0\ndependency Foo =2.0.0\n",
    );
    let twice = run_in(&dir, &["tree"]);
    assert!(
        !twice.status.success(),
        "a manifest declaring Foo twice must fail"
    );
    let err = stderr(&twice);
    assert!(
        err.contains("declared twice") && err.contains("Foo"),
        "the failure should name the repeated dependency line, got:\n{err}"
    );
}

#[test]
fn edge_malformed_version_is_refused() {
    let dir = scratch("malformed-version");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);

    for spec in [
        vec!["add", "Foo", "1.2"],
        vec!["add", "Foo@not-a-version"],
        vec!["install", "Foo", "01.0.0"],
    ] {
        let output = run_in(&dir, &spec);
        assert!(
            !output.status.success(),
            "`rb {}` with a malformed version must fail",
            spec.join(" ")
        );
        let err = stderr(&output);
        assert!(
            err.contains("not a version") && !err.contains("redblue.manifest"),
            "the failure should explain the malformed version, got:\n{err}"
        );
    }

    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Foo =1.2\n",
    );
    let malformed_manifest = run_in(&dir, &["update"]);
    assert!(!malformed_manifest.status.success());
    let err = stderr(&malformed_manifest);
    assert!(
        err.contains("redblue.manifest line 3") && err.contains("not a version"),
        "a malformed manifest pin should name the file and line, got:\n{err}"
    );
}

#[test]
fn edge_path_traversal_package_name_is_refused() {
    let dir = scratch("path-traversal");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let escaped = dir.parent().unwrap().join("Escape.rb");

    for name in ["../Escape", "Foo/Bar", "..", "café"] {
        let output = run_in(&dir, &["add", name]);
        assert!(
            !output.status.success(),
            "package name {name:?} must be refused"
        );
        let err = stderr(&output);
        assert!(
            err.contains("not a package name"),
            "the refusal should name the rule for {name:?}, got:\n{err}"
        );
        assert_eq!(
            fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
            "name app\nversion 0.1.0\n",
            "a refused package name must not rewrite the manifest"
        );
        assert!(
            !escaped.exists(),
            "no file may be written outside the project"
        );
    }

    let install = run_in(&dir, &["install", "../Escape"]);
    assert!(
        !install.status.success(),
        "install must refuse traversal too"
    );
    assert!(stderr(&install).contains("not a package name"));
}

#[test]
fn edge_tampered_locked_module_is_refused_before_add_rewrites_the_lock() {
    let dir = scratch("tamper");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);
    publish_module(&dir, "Bar", "1.0.0", "module Bar\nend\n");

    let added = run_in(&dir, &["add", "Foo"]);
    assert!(
        added.status.success(),
        "initial add failed: {}",
        stderr(&added)
    );
    let lock_before = fs::read(dir.join("redblue.lock")).unwrap();

    let module_file = dir.join("modules/Foo/1.0.0/Foo.rb");
    write(
        &module_file,
        "module Foo\n    to answer()\n        give back 999\n    end\n\n    export all\nend\n",
    );

    let add_other = run_in(&dir, &["add", "Bar"]);
    assert!(
        !add_other.status.success(),
        "adding another package must not re-bless a tampered locked module"
    );
    let err = stderr(&add_other);
    assert!(
        err.contains("redblue.lock") && err.contains("Foo"),
        "the refusal should name the lock and the changed module, got:\n{err}"
    );
    assert_eq!(
        fs::read(dir.join("redblue.lock")).unwrap(),
        lock_before,
        "a refused add must leave the lockfile unchanged"
    );
}

#[test]
fn edge_help_lists_every_package_subcommand() {
    let dir = scratch("help");
    let top = run_in(&dir, &["--help"]);
    assert!(top.status.success(), "rb --help failed: {}", stderr(&top));
    let top_out = stdout(&top);
    for command in [
        "install", "add", "remove", "update", "search", "tree", "publish", "pkg",
    ] {
        assert!(
            top_out.contains(&format!("rb {command}")),
            "rb --help must list `rb {command}`:\n{top_out}"
        );
    }

    let pkg_help = run_in(&dir, &["pkg", "--help"]);
    assert!(pkg_help.status.success(), "rb pkg --help failed");
    let pkg_out = stdout(&pkg_help);
    for command in [
        "install", "add", "remove", "update", "search", "tree", "publish",
    ] {
        assert!(
            pkg_out.contains(command),
            "rb pkg --help must mention {command}:\n{pkg_out}"
        );
    }
}

#[test]
fn publish_search_tree_and_update_work_against_a_local_registry_directory() {
    let base = scratch("lifecycle");
    let registry = base.join("registry");
    fs::create_dir_all(&registry).unwrap();
    let registry_text = registry.to_str().unwrap();

    let publisher = base.join("publisher");
    write(
        &publisher.join("redblue.manifest"),
        "name Foo\nversion 1.0.0\nlanguage 0.2.0 to 0.2.0\n",
    );
    write(&publisher.join("src/Foo.rb"), FOO_V1);

    let published = run_in(&publisher, &["pkg", "publish", "--registry", registry_text]);
    assert!(
        published.status.success(),
        "publish failed: {}",
        stderr(&published)
    );
    assert!(
        registry.join("modules/Foo/1.0.0/Foo.rb").is_file(),
        "publish must write modules/<name>/<version>/<name>.rb"
    );
    let published_again = run_in(&publisher, &["publish", "--registry", registry_text]);
    assert!(
        published_again.status.success(),
        "republishing identical bytes should be a no-op: {}",
        stderr(&published_again)
    );
    assert!(stdout(&published_again).contains("Already published"));

    let consumer = base.join("consumer");
    write(
        &consumer.join("redblue.manifest"),
        "name app\nversion 0.1.0\n",
    );
    let added = run_in(
        &consumer,
        &["pkg", "add", "Foo", "--registry", registry_text],
    );
    assert!(added.status.success(), "pkg add failed: {}", stderr(&added));
    let lock_v1 = fs::read_to_string(consumer.join("redblue.lock")).unwrap();
    assert!(
        lock_v1.contains("module Foo 1.0.0 "),
        "consumer lock should resolve Foo 1.0.0:\n{lock_v1}"
    );
    assert!(
        consumer.join("modules/Foo/1.0.0/Foo.rb").is_file(),
        "an external registry install hydrates the project modules directory"
    );
    let tree_v1 = run_in(&consumer, &["tree", "--registry", registry_text]);
    assert!(
        tree_v1.status.success(),
        "tree failed: {}",
        stderr(&tree_v1)
    );
    assert!(stdout(&tree_v1).contains("app 0.1.0"));
    assert!(stdout(&tree_v1).contains("Foo 1.0.0"));

    write(
        &publisher.join("redblue.manifest"),
        "name Foo\nversion 2.0.0\nlanguage 0.2.0 to 0.2.0\n",
    );
    write(&publisher.join("src/Foo.rb"), &module_source("2.0.0"));
    let published_v2 = run_in(&publisher, &["publish", "--registry", registry_text]);
    assert!(
        published_v2.status.success(),
        "publish v2 failed: {}",
        stderr(&published_v2)
    );

    let search = run_in(&base, &["pkg", "search", "fo", "--registry", registry_text]);
    assert!(
        search.status.success(),
        "search failed: {}",
        stderr(&search)
    );
    assert_eq!(
        stdout(&search),
        "Foo 1.0.0, 2.0.0\n",
        "search should list matching packages and versions deterministically"
    );

    let updated = run_in(&consumer, &["update", "--registry", registry_text]);
    assert!(
        updated.status.success(),
        "bare rb update failed: {}",
        stderr(&updated)
    );
    let lock_v2 = fs::read_to_string(consumer.join("redblue.lock")).unwrap();
    assert!(
        lock_v2.contains("module Foo 2.0.0 "),
        "rb update should resolve the newer published version:\n{lock_v2}"
    );
    assert_ne!(
        lock_v2, lock_v1,
        "the lock should change when the package updated"
    );
    assert!(
        consumer.join("modules/Foo/2.0.0/Foo.rb").is_file(),
        "update should hydrate the new version into the project"
    );

    let steady = run_in(&consumer, &["pkg", "update", "--registry", registry_text]);
    assert!(steady.status.success());
    assert!(stdout(&steady).contains("Already up to date"));
    assert_eq!(
        fs::read_to_string(consumer.join("redblue.lock")).unwrap(),
        lock_v2,
        "a second update must leave the lock byte-identical"
    );
    let tree_v2 = run_in(&consumer, &["pkg", "tree", "--registry", registry_text]);
    assert!(tree_v2.status.success());
    assert!(
        stdout(&tree_v2).contains("Foo 2.0.0"),
        "tree should show the updated version:\n{}",
        stdout(&tree_v2)
    );
}

#[test]
fn edge_add_preserves_locked_direct_and_transitive_pins_until_update() {
    let dir = scratch("lock-pins");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);
    write(
        &dir.join("modules/Foo/1.0.0/redblue.manifest"),
        "name Foo\nversion 1.0.0\ndependency Baz *\n",
    );
    publish_module(&dir, "Baz", "1.0.0", "module Baz\nend\n");
    publish_module(&dir, "Bar", "1.0.0", "module Bar\nend\n");

    let added = run_in(&dir, &["add", "Foo"]);
    assert!(
        added.status.success(),
        "initial add failed: {}",
        stderr(&added)
    );
    let lock_initial = fs::read_to_string(dir.join("redblue.lock")).unwrap();
    assert!(lock_initial.contains("module Foo 1.0.0 "), "{lock_initial}");
    assert!(lock_initial.contains("module Baz 1.0.0 "), "{lock_initial}");

    // Publish newer versions of both the direct pin and its transitive pin.
    publish_module(&dir, "Foo", "2.0.0", "module Foo\nend\n");
    write(
        &dir.join("modules/Foo/2.0.0/redblue.manifest"),
        "name Foo\nversion 2.0.0\ndependency Baz *\n",
    );
    publish_module(&dir, "Baz", "2.0.0", "module Baz\nend\n");

    let tree_before_add = run_in(&dir, &["tree"]);
    assert!(tree_before_add.status.success());
    assert!(
        stdout(&tree_before_add).contains("Foo 1.0.0")
            && stdout(&tree_before_add).contains("Baz 1.0.0"),
        "tree must reflect the lock, not newer published versions:\n{}",
        stdout(&tree_before_add)
    );

    let add_bar = run_in(&dir, &["add", "Bar"]);
    assert!(
        add_bar.status.success(),
        "add Bar failed: {}",
        stderr(&add_bar)
    );
    let lock_after_add = fs::read_to_string(dir.join("redblue.lock")).unwrap();
    assert!(
        lock_after_add.contains("module Foo 1.0.0 ")
            && lock_after_add.contains("module Baz 1.0.0 "),
        "adding another package must not move locked Foo/Baz pins:\n{lock_after_add}"
    );
    assert!(
        lock_after_add.contains("module Bar 1.0.0 "),
        "the newly added package should resolve:\n{lock_after_add}"
    );

    let updated = run_in(&dir, &["update"]);
    assert!(
        updated.status.success(),
        "update failed: {}",
        stderr(&updated)
    );
    let lock_after_update = fs::read_to_string(dir.join("redblue.lock")).unwrap();
    assert!(
        lock_after_update.contains("module Foo 2.0.0 ")
            && lock_after_update.contains("module Baz 2.0.0 "),
        "update must resolve the newer published direct and transitive versions:\n{lock_after_update}"
    );
}

#[test]
fn edge_remove_makes_package_unimportable() {
    let dir = scratch("remove-import");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);
    write(&dir.join("main.rb"), "import Foo\nsay Foo.answer()\n");

    let added = run_in(&dir, &["add", "Foo"]);
    assert!(added.status.success(), "add failed: {}", stderr(&added));
    let ran = run_in(&dir, &["run", "main.rb"]);
    assert!(
        ran.status.success(),
        "the installed package should run through the lock: {}",
        stderr(&ran)
    );
    assert_eq!(stdout(&ran), "42\n");

    let removed = run_in(&dir, &["remove", "Foo"]);
    assert!(
        removed.status.success(),
        "remove failed: {}",
        stderr(&removed)
    );
    assert!(!dir.join("redblue.lock").exists());

    let after = run_in(&dir, &["run", "main.rb"]);
    assert!(
        !after.status.success(),
        "a removed package must no longer import, stdout:\n{}",
        stdout(&after)
    );
    let err = stderr(&after);
    assert!(
        err.contains("Cannot find module 'Foo'"),
        "the import after removal should fail with a clean resolution error, got:\n{err}"
    );
    assert!(
        !err.contains("panicked") && !err.contains("Usage:"),
        "the refusal should not panic or fall through to usage:\n{err}"
    );
}

#[test]
fn edge_argument_shape_refusals_leave_manifest_and_lock_untouched() {
    let dir = scratch("argument-shapes");
    let manifest = "name app\nversion 0.1.0\ndependency Foo =1.0.0\n";
    let lock = "module Foo 1.0.0 modules/Foo/1.0.0/Foo.rb";
    write(&dir.join("redblue.manifest"), manifest);
    write(&dir.join("redblue.lock"), lock);

    let cases: &[(&[&str], &str)] = &[
        (
            &["update", "--registry", "unused", "Foo"],
            "rb update takes no package names",
        ),
        (&["remove"], "rb remove needs exactly one package name"),
        (
            &["remove", "Foo", "Bar"],
            "rb remove needs exactly one package name",
        ),
        (&["search"], "rb search needs exactly one search term"),
        (
            &["search", "foo", "bar"],
            "rb search needs exactly one search term",
        ),
        (&["tree", "Foo"], "rb tree takes no package names"),
        (&["publish", "Foo"], "rb publish takes no package name"),
        (&["install"], "rb install needs a package name"),
        (
            &["install", "Foo", "1.0.0", "extra"],
            "rb install takes one package name and at most one version",
        ),
        (&["add"], "rb add needs a package name"),
        (
            &["add", "Foo", "1.0.0", "extra"],
            "rb add takes one package name and at most one version",
        ),
    ];

    for (args, expected) in cases {
        let output = run_in(&dir, args);
        let rendered_args = args.join(" ");
        assert!(
            !output.status.success(),
            "`rb {rendered_args}` must fail, stdout:\n{}",
            stdout(&output)
        );
        let err = stderr(&output);
        assert!(
            err.contains(expected),
            "`rb {rendered_args}` should report '{expected}', got:\n{err}"
        );
        assert!(
            !err.contains("Usage:") && !stdout(&output).contains("Usage:"),
            "`rb {rendered_args}` must not fall through to the usage banner:\n{err}"
        );
        assert_eq!(
            fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
            manifest,
            "`rb {rendered_args}` must leave the manifest untouched"
        );
        assert_eq!(
            fs::read_to_string(dir.join("redblue.lock")).unwrap(),
            lock,
            "`rb {rendered_args}` must leave the lockfile untouched"
        );
    }
}

#[test]
fn edge_publish_refuses_changed_contents_at_same_version() {
    let base = scratch("publish-conflict");
    let registry = base.join("registry");
    fs::create_dir_all(&registry).unwrap();
    let registry_text = registry.to_str().unwrap();
    let publisher = base.join("publisher");
    let manifest_text = "name Foo\nversion 1.0.0\nlanguage 0.2.0 to 0.2.0\n";
    write(&publisher.join("redblue.manifest"), manifest_text);
    write(&publisher.join("src/Foo.rb"), FOO_V1);

    let published = run_in(&publisher, &["pkg", "publish", "--registry", registry_text]);
    assert!(
        published.status.success(),
        "publish failed: {}",
        stderr(&published)
    );
    let target_file = registry.join("modules/Foo/1.0.0/Foo.rb");
    let target_manifest = registry.join("modules/Foo/1.0.0/redblue.manifest");
    assert_eq!(fs::read(&target_file).unwrap(), FOO_V1.as_bytes());
    let published_manifest = fs::read(&target_manifest).unwrap();

    write(&publisher.join("src/Foo.rb"), &module_source("changed"));
    let conflict = run_in(&publisher, &["pkg", "publish", "--registry", registry_text]);
    assert!(
        !conflict.status.success(),
        "republishing changed contents at the same version must fail"
    );
    let err = stderr(&conflict);
    assert!(
        err.contains("already published with different contents")
            && err.contains("bump the package version"),
        "the refusal should explain the version bump requirement, got:\n{err}"
    );
    assert_eq!(
        fs::read(&target_file).unwrap(),
        FOO_V1.as_bytes(),
        "a refused publish must leave the published source untouched"
    );
    assert_eq!(
        fs::read(&target_manifest).unwrap(),
        published_manifest,
        "a refused publish must leave the published manifest untouched"
    );
}

#[test]
fn edge_tampered_cache_entry_is_refused_without_overwrite() {
    let dir = scratch("cache-tamper");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);

    let added = run_in(&dir, &["add", "Foo"]);
    assert!(added.status.success(), "add failed: {}", stderr(&added));
    let manifest_before = fs::read(dir.join("redblue.manifest")).unwrap();
    let lock_before = fs::read(dir.join("redblue.lock")).unwrap();
    let lock_text = String::from_utf8(lock_before.clone()).unwrap();
    let digest = lock_text
        .lines()
        .find(|line| line.starts_with("module Foo "))
        .and_then(|line| line.split_whitespace().last())
        .expect("lock line should carry a digest");
    let hex = digest
        .strip_prefix("sha256:")
        .expect("digest should be sha256-prefixed");
    let cached = dir.join("target-cache").join(hex).join("Foo.rb");
    assert_eq!(fs::read(&cached).unwrap(), FOO_V1.as_bytes());

    let altered = b"module Foo\nend\n";
    fs::write(&cached, altered).unwrap();

    let refused = run_in(&dir, &["install", "Foo"]);
    assert!(
        !refused.status.success(),
        "installing over a tampered cache entry must fail"
    );
    let err = stderr(&refused);
    assert!(
        err.contains("Cache entry")
            && err.contains("does not match its content address")
            && err.contains(cached.to_str().unwrap()),
        "the refusal should name the mismatched cache entry, got:\n{err}"
    );
    assert_eq!(
        fs::read(&cached).unwrap(),
        altered,
        "a refused install must not silently overwrite the cache entry"
    );
    assert_eq!(
        fs::read(dir.join("redblue.manifest")).unwrap(),
        manifest_before,
        "a refused install must leave the manifest untouched"
    );
    assert_eq!(
        fs::read(dir.join("redblue.lock")).unwrap(),
        lock_before,
        "a refused install must leave the lockfile untouched"
    );
}

#[cfg(unix)]
#[test]
fn edge_unreadable_cache_entry_is_refused_without_overwrite() {
    use std::os::unix::fs::PermissionsExt;

    let dir = scratch("cache-unreadable");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);

    let added = run_in(&dir, &["add", "Foo"]);
    assert!(added.status.success(), "add failed: {}", stderr(&added));
    let manifest_before = fs::read(dir.join("redblue.manifest")).unwrap();
    let lock_before = fs::read(dir.join("redblue.lock")).unwrap();
    let lock_text = String::from_utf8(lock_before.clone()).unwrap();
    let hex = lock_digest(&lock_text, "Foo");
    let hex = hex
        .strip_prefix("sha256:")
        .expect("digest should be sha256-prefixed");
    let cached = dir.join("target-cache").join(hex).join("Foo.rb");
    let altered = b"module Foo\nend\n";
    fs::write(&cached, altered).unwrap();
    fs::set_permissions(&cached, fs::Permissions::from_mode(0o200))
        .expect("cache entry should become write-only");

    let refused = run_in(&dir, &["install", "Foo"]);
    fs::set_permissions(&cached, fs::Permissions::from_mode(0o644))
        .expect("cache entry permissions should be restored");
    assert!(
        !refused.status.success(),
        "installing over an unreadable cache entry must fail"
    );
    let err = stderr(&refused);
    assert!(
        err.contains("Cannot read cache entry") && err.contains(cached.to_str().unwrap()),
        "the refusal should name the unreadable cache entry, got:\n{err}"
    );
    assert_eq!(
        fs::read(&cached).unwrap(),
        altered,
        "a refused install must not overwrite an unreadable cache entry"
    );
    assert_eq!(
        fs::read(dir.join("redblue.manifest")).unwrap(),
        manifest_before,
        "a refused install must leave the manifest untouched"
    );
    assert_eq!(
        fs::read(dir.join("redblue.lock")).unwrap(),
        lock_before,
        "a refused install must leave the lockfile untouched"
    );
}

#[cfg(unix)]
#[test]
fn edge_dangling_symlink_cache_entry_is_refused_without_creating_target() {
    use std::os::unix::fs::symlink;

    let dir = scratch("cache-dangling-symlink");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);

    let added = run_in(&dir, &["add", "Foo"]);
    assert!(added.status.success(), "add failed: {}", stderr(&added));
    let manifest_before = fs::read(dir.join("redblue.manifest")).unwrap();
    let lock_before = fs::read(dir.join("redblue.lock")).unwrap();
    let lock_text = String::from_utf8(lock_before.clone()).unwrap();
    let hex = lock_digest(&lock_text, "Foo");
    let hex = hex
        .strip_prefix("sha256:")
        .expect("digest should be sha256-prefixed");
    let cached = dir.join("target-cache").join(hex).join("Foo.rb");
    let escaped = dir.join("escaped-cache-target.rb");
    fs::remove_file(&cached).expect("cache entry should be removable");
    symlink(&escaped, &cached).expect("dangling symlink should be creatable");
    assert!(!escaped.exists());

    let refused = run_in(&dir, &["install", "Foo"]);
    assert!(
        !refused.status.success(),
        "installing over a dangling symlink cache entry must fail"
    );
    let err = stderr(&refused);
    assert!(
        err.contains("Cannot read cache entry") && err.contains(cached.to_str().unwrap()),
        "the refusal should name the unreadable cache entry, got:\n{err}"
    );
    assert!(
        !escaped.exists(),
        "a refused install must not create a file through the dangling symlink"
    );
    assert!(
        fs::symlink_metadata(&cached)
            .expect("cache path should still exist")
            .file_type()
            .is_symlink(),
        "a refused install must not replace the symlink cache entry"
    );
    assert_eq!(
        fs::read(dir.join("redblue.manifest")).unwrap(),
        manifest_before,
        "a refused install must leave the manifest untouched"
    );
    assert_eq!(
        fs::read(dir.join("redblue.lock")).unwrap(),
        lock_before,
        "a refused install must leave the lockfile untouched"
    );
}

#[test]
fn edge_tampered_cache_entry_with_external_registry_leaves_project_modules_untouched() {
    let base = scratch("external-cache-tamper");
    let registry = base.join("registry");
    fs::create_dir_all(&registry).unwrap();
    let registry_text = registry.to_str().unwrap();
    let consumer = base.join("consumer");
    write(
        &consumer.join("redblue.manifest"),
        "name app\nversion 0.1.0\n",
    );
    publish_module(&registry, "Foo", "1.0.0", FOO_V1);

    let added = run_in(&consumer, &["add", "Foo", "--registry", registry_text]);
    assert!(added.status.success(), "add failed: {}", stderr(&added));
    let lock_before = fs::read(consumer.join("redblue.lock")).unwrap();
    let manifest_before = fs::read(consumer.join("redblue.manifest")).unwrap();
    let lock_text = String::from_utf8(lock_before.clone()).unwrap();
    let digest = lock_text
        .lines()
        .find(|line| line.starts_with("module Foo "))
        .and_then(|line| line.split_whitespace().last())
        .expect("lock line should carry a digest");
    let hex = digest
        .strip_prefix("sha256:")
        .expect("digest should be sha256-prefixed");
    let cached = consumer.join("target-cache").join(hex).join("Foo.rb");
    assert_eq!(fs::read(&cached).unwrap(), FOO_V1.as_bytes());

    let altered = b"module Foo\nend\n";
    fs::write(&cached, altered).unwrap();
    // Remove the hydrated copy so the test detects any project write made
    // before cache validation fails.
    fs::remove_dir_all(consumer.join("modules")).expect("hydrated modules directory should exist");

    let refused = run_in(&consumer, &["update", "--registry", registry_text]);
    assert!(
        !refused.status.success(),
        "updating against a tampered cache entry must fail"
    );
    let err = stderr(&refused);
    assert!(
        err.contains("Cache entry")
            && err.contains("does not match its content address")
            && err.contains(cached.to_str().unwrap()),
        "the refusal should name the mismatched cache entry, got:\n{err}"
    );
    assert!(
        !consumer.join("modules").exists(),
        "a refused external install must not copy modules into the project before cache validation"
    );
    assert_eq!(
        fs::read(&cached).unwrap(),
        altered,
        "a refused install must not overwrite the tampered cache entry"
    );
    assert_eq!(
        fs::read(consumer.join("redblue.manifest")).unwrap(),
        manifest_before,
        "a refused update must leave the manifest untouched"
    );
    assert_eq!(
        fs::read(consumer.join("redblue.lock")).unwrap(),
        lock_before,
        "a refused update must leave the lockfile untouched"
    );
}

#[test]
fn edge_publish_without_source_lists_all_candidate_paths() {
    let dir = scratch("publish-missing-source");
    write(&dir.join("redblue.manifest"), "name Foo\nversion 1.0.0\n");

    let output = run_in(&dir, &["publish"]);
    assert!(
        !output.status.success(),
        "publish without any source file must fail"
    );
    let err = stderr(&output);
    for candidate in ["src/Foo.rb", "src/main.rb", "Foo.rb", "main.rb"] {
        assert!(
            err.contains(candidate),
            "the missing-source message should list '{candidate}', got:\n{err}"
        );
    }
}

#[test]
fn edge_remove_succeeds_when_removed_locked_module_is_missing_or_tampered() {
    let tampered = scratch("remove-tampered");
    write(
        &tampered.join("redblue.manifest"),
        "name app\nversion 0.1.0\n",
    );
    publish_module(&tampered, "Foo", "1.0.0", FOO_V1);
    let added = run_in(&tampered, &["add", "Foo"]);
    assert!(added.status.success(), "add failed: {}", stderr(&added));
    write(
        &tampered.join("modules/Foo/1.0.0/Foo.rb"),
        "module Foo\n    to answer()\n        give back 999\n    end\n\n    export all\nend\n",
    );

    let removed = run_in(&tampered, &["remove", "Foo"]);
    assert!(
        removed.status.success(),
        "removing a tampered locked dependency must succeed: {}",
        stderr(&removed)
    );
    assert_eq!(
        fs::read_to_string(tampered.join("redblue.manifest")).unwrap(),
        "name app\nversion 0.1.0\n",
        "remove must delete the dependency from the manifest"
    );
    assert!(
        !tampered.join("redblue.lock").exists(),
        "removing the last dependency must remove the stale lockfile"
    );

    let missing = scratch("remove-missing");
    write(
        &missing.join("redblue.manifest"),
        "name app\nversion 0.1.0\n",
    );
    publish_module(&missing, "Foo", "1.0.0", FOO_V1);
    let added = run_in(&missing, &["add", "Foo"]);
    assert!(added.status.success(), "add failed: {}", stderr(&added));
    fs::remove_dir_all(missing.join("modules/Foo")).expect("registry module should be removable");

    let removed = run_in(&missing, &["remove", "Foo"]);
    assert!(
        removed.status.success(),
        "removing a locked dependency whose registry entry disappeared must succeed: {}",
        stderr(&removed)
    );
    assert_eq!(
        fs::read_to_string(missing.join("redblue.manifest")).unwrap(),
        "name app\nversion 0.1.0\n",
        "remove must delete the dependency from the manifest"
    );
    assert!(
        !missing.join("redblue.lock").exists(),
        "removing the last dependency must remove the stale lockfile"
    );

    let remaining = scratch("remove-remaining-tampered");
    write(
        &remaining.join("redblue.manifest"),
        "name app\nversion 0.1.0\n",
    );
    publish_module(&remaining, "Foo", "1.0.0", FOO_V1);
    publish_module(&remaining, "Bar", "1.0.0", "module Bar\nend\n");
    let added = run_in(&remaining, &["add", "Foo"]);
    assert!(added.status.success(), "add Foo failed: {}", stderr(&added));
    let added = run_in(&remaining, &["add", "Bar"]);
    assert!(added.status.success(), "add Bar failed: {}", stderr(&added));
    let manifest_before = fs::read(remaining.join("redblue.manifest")).unwrap();
    let lock_before = fs::read(remaining.join("redblue.lock")).unwrap();
    write(
        &remaining.join("modules/Bar/1.0.0/Bar.rb"),
        "module Bar\n    to value()\n        give back 999\n    end\nend\n",
    );

    let refused = run_in(&remaining, &["remove", "Foo"]);
    assert!(
        !refused.status.success(),
        "removing one dependency must still refuse a tampered remaining module"
    );
    let err = stderr(&refused);
    assert!(
        err.contains("redblue.lock") && err.contains("Bar"),
        "the refusal should name the lock and the remaining tampered module, got:\n{err}"
    );
    assert_eq!(
        fs::read(remaining.join("redblue.manifest")).unwrap(),
        manifest_before,
        "a refused remove must leave the manifest unchanged"
    );
    assert_eq!(
        fs::read(remaining.join("redblue.lock")).unwrap(),
        lock_before,
        "a refused remove must leave the lockfile unchanged"
    );
}

#[test]
fn edge_tree_diamond_dependency_output_is_bounded() {
    let dir = scratch("tree-diamond");
    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency A0 *\ndependency B0 *\n",
    );
    let depth = 12;
    for level in 0..depth {
        for branch in ["A", "B"] {
            let name = format!("{branch}{level}");
            publish_module(&dir, &name, "1.0.0", &format!("module {name}\nend\n"));
            if level + 1 < depth {
                write(
                    &dir.join(format!("modules/{name}/1.0.0/redblue.manifest")),
                    &format!(
                        "name {name}\nversion 1.0.0\ndependency A{} *\ndependency B{} *\n",
                        level + 1,
                        level + 1
                    ),
                );
            }
        }
    }

    let tree = run_in(&dir, &["tree"]);
    assert!(tree.status.success(), "tree failed: {}", stderr(&tree));
    let out = stdout(&tree);
    assert!(
        out.contains("A0 1.0.0") && out.contains("B11 1.0.0"),
        "tree should show every layer of the diamond:\n{out}"
    );
    assert!(
        out.contains("(already shown)"),
        "shared subgraphs should be marked instead of expanded again:\n{out}"
    );
    let lines = out.lines().count();
    assert!(
        lines <= 120,
        "a diamond of {depth} layers must render bounded output, got {lines} lines:\n{out}"
    );
}

#[test]
#[cfg(unix)]
fn edge_failed_add_and_remove_leave_manifest_and_lock_consistent() {
    use std::os::unix::fs::PermissionsExt;

    let base = scratch("write-rollback");
    let registry = base.join("registry");
    fs::create_dir_all(&registry).unwrap();
    let registry_text = registry.to_str().unwrap();
    let dir = base.join("project");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    publish_module(&registry, "Foo", "1.0.0", FOO_V1);
    publish_module(&registry, "Bar", "1.0.0", "module Bar\nend\n");
    let added = run_in(&dir, &["add", "Foo", "--registry", registry_text]);
    assert!(added.status.success(), "add Foo failed: {}", stderr(&added));
    let manifest_before = fs::read(dir.join("redblue.manifest")).unwrap();
    let lock_before = fs::read(dir.join("redblue.lock")).unwrap();
    let manifest_path = dir.join("redblue.manifest");

    fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o444))
        .expect("manifest should become read-only");
    let failed_add = run_in(&dir, &["add", "Bar", "--registry", registry_text]);
    fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o644))
        .expect("manifest permissions should be restored");
    assert!(
        !failed_add.status.success(),
        "adding with a read-only manifest must fail"
    );
    assert_eq!(
        fs::read(&manifest_path).unwrap(),
        manifest_before,
        "a failed add must leave the manifest unchanged"
    );
    assert_eq!(
        fs::read(dir.join("redblue.lock")).unwrap(),
        lock_before,
        "a failed add must roll the lockfile back so it matches the manifest"
    );
    assert!(
        !dir.join("modules/Bar/1.0.0/Bar.rb").exists(),
        "a failed add must roll back the hydrated module copy"
    );

    fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o444))
        .expect("manifest should become read-only");
    let failed_remove = run_in(&dir, &["remove", "Foo", "--registry", registry_text]);
    fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o644))
        .expect("manifest permissions should be restored");
    assert!(
        !failed_remove.status.success(),
        "removing with a read-only manifest must fail"
    );
    assert_eq!(
        fs::read(&manifest_path).unwrap(),
        manifest_before,
        "a failed remove must leave the manifest unchanged"
    );
    assert_eq!(
        fs::read(dir.join("redblue.lock")).unwrap(),
        lock_before,
        "a failed remove must restore the lockfile it removed"
    );
}

#[test]
fn edge_tampered_later_cache_entry_leaves_earlier_cache_entry_unwritten() {
    let base = scratch("cache-batch-validation");
    let registry = base.join("registry");
    fs::create_dir_all(&registry).unwrap();
    let registry_text = registry.to_str().unwrap();
    let consumer = base.join("consumer");
    write(
        &consumer.join("redblue.manifest"),
        "name app\nversion 0.1.0\n",
    );
    publish_module(&registry, "Alpha", "1.0.0", "module Alpha\nend\n");
    publish_module(
        &registry,
        "Zeta",
        "1.0.0",
        "module Zeta\n    to answer()\n        give back 1\n    end\n\n    export all\nend\n",
    );
    let added_alpha = run_in(&consumer, &["add", "Alpha", "--registry", registry_text]);
    assert!(
        added_alpha.status.success(),
        "add Alpha failed: {}",
        stderr(&added_alpha)
    );
    let added_zeta = run_in(&consumer, &["add", "Zeta", "--registry", registry_text]);
    assert!(
        added_zeta.status.success(),
        "add Zeta failed: {}",
        stderr(&added_zeta)
    );

    let lock_before = fs::read(consumer.join("redblue.lock")).unwrap();
    let manifest_before = fs::read(consumer.join("redblue.manifest")).unwrap();
    let lock_text = String::from_utf8(lock_before.clone()).unwrap();
    let alpha_hex = lock_digest(&lock_text, "Alpha");
    let alpha_hex = alpha_hex.strip_prefix("sha256:").unwrap();
    let zeta_hex = lock_digest(&lock_text, "Zeta");
    let zeta_hex = zeta_hex.strip_prefix("sha256:").unwrap();

    let alpha_cached = consumer
        .join("target-cache")
        .join(alpha_hex)
        .join("Alpha.rb");
    assert!(alpha_cached.is_file(), "Alpha cache entry should exist");
    fs::remove_dir_all(alpha_cached.parent().unwrap())
        .expect("Alpha cache directory should be removable");

    let zeta_cached = consumer.join("target-cache").join(zeta_hex).join("Zeta.rb");
    assert!(zeta_cached.is_file(), "Zeta cache entry should exist");
    let altered = b"module Zeta\nend\n";
    fs::write(&zeta_cached, altered).expect("Zeta cache entry should be mutable");

    let refused = run_in(&consumer, &["update", "--registry", registry_text]);
    assert!(
        !refused.status.success(),
        "update over a tampered later cache entry must fail"
    );
    let err = stderr(&refused);
    assert!(
        err.contains("Cache entry") && err.contains("does not match its content address"),
        "the refusal should name the cache mismatch, got:\n{err}"
    );
    assert!(
        !alpha_cached.exists(),
        "a refused update must validate every cache entry before writing the earlier \
         module's missing entry"
    );
    assert_eq!(
        fs::read(&zeta_cached).unwrap(),
        altered,
        "the tampered later cache entry must not be overwritten"
    );
    assert_eq!(
        fs::read(consumer.join("redblue.lock")).unwrap(),
        lock_before,
        "a refused update must leave the lockfile unchanged"
    );
    assert_eq!(
        fs::read(consumer.join("redblue.manifest")).unwrap(),
        manifest_before,
        "a refused update must leave the manifest unchanged"
    );
}

#[test]
fn edge_publish_reports_incomplete_version_directory_by_path() {
    let base = scratch("publish-incomplete");
    let registry = base.join("registry");
    fs::create_dir_all(&registry).unwrap();
    let registry_text = registry.to_str().unwrap();
    let publisher = base.join("publisher");
    let manifest = "name Foo\nversion 1.0.0\nlanguage 0.2.0 to 0.2.0\n";
    write(&publisher.join("redblue.manifest"), manifest);
    write(&publisher.join("src/Foo.rb"), FOO_V1);
    let target_dir = registry.join("modules").join("Foo").join("1.0.0");
    write(&target_dir.join("Foo.rb"), FOO_V1);

    for source in [FOO_V1.to_string(), module_source("2.0.0")] {
        write(&publisher.join("src/Foo.rb"), &source);
        let output = run_in(&publisher, &["publish", "--registry", registry_text]);
        assert!(
            !output.status.success(),
            "publishing beside a wedged version directory must fail, stdout:\n{}",
            stdout(&output)
        );
        let err = stderr(&output);
        let target_manifest = target_dir.join("redblue.manifest");
        assert!(
            err.contains("incomplete")
                && err.contains("Foo")
                && err.contains(target_manifest.to_str().unwrap()),
            "the refusal must name the incomplete directory's manifest path, got:\n{err}"
        );
        assert!(
            !err.contains("Cannot read published manifest"),
            "the refusal must not surface an unrelated read error:\n{err}"
        );
    }
}

#[cfg(unix)]
#[test]
fn edge_failed_publish_second_write_rolls_back_version_file() {
    use std::os::unix::fs::PermissionsExt;

    let base = scratch("publish-rollback");
    let registry = base.join("registry");
    fs::create_dir_all(&registry).unwrap();
    let registry_text = registry.to_str().unwrap();
    let publisher = base.join("publisher");
    let manifest = "name Foo\nversion 1.0.0\nlanguage 0.2.0 to 0.2.0\n";
    write(&publisher.join("redblue.manifest"), manifest);
    write(&publisher.join("src/Foo.rb"), FOO_V1);
    let target_dir = registry.join("modules").join("Foo").join("1.0.0");
    let target_file = target_dir.join("Foo.rb");
    let target_manifest = target_dir.join("redblue.manifest");
    let old_manifest = "name Foo\nversion 1.0.0\n";
    write(&target_manifest, old_manifest);
    fs::set_permissions(&target_manifest, fs::Permissions::from_mode(0o444))
        .expect("published manifest should become read-only");

    let failed = run_in(&publisher, &["publish", "--registry", registry_text]);
    fs::set_permissions(&target_manifest, fs::Permissions::from_mode(0o644))
        .expect("published manifest permissions should be restored");
    assert!(
        !failed.status.success(),
        "publish with an unwritable target manifest must fail"
    );
    assert!(
        !target_file.exists(),
        "a failed publish must roll back the module file written before the manifest failed"
    );
    assert_eq!(
        fs::read_to_string(&target_manifest).unwrap(),
        old_manifest,
        "a failed publish must leave the existing manifest untouched"
    );

    fs::remove_file(&target_manifest).expect("old manifest should be removable");
    let published = run_in(&publisher, &["publish", "--registry", registry_text]);
    assert!(
        published.status.success(),
        "publish should succeed once the wedged manifest is removed: {}",
        stderr(&published)
    );
    assert!(target_file.is_file());
    assert_eq!(fs::read_to_string(&target_manifest).unwrap(), manifest);
}

#[cfg(unix)]
#[test]
fn edge_failed_update_rolls_back_hydrated_modules_and_lock() {
    use std::os::unix::fs::PermissionsExt;

    let base = scratch("update-rollback");
    let registry = base.join("registry");
    fs::create_dir_all(&registry).unwrap();
    let registry_text = registry.to_str().unwrap();
    let consumer = base.join("consumer");
    write(
        &consumer.join("redblue.manifest"),
        "name app\nversion 0.1.0\n",
    );
    publish_module(&registry, "Foo", "1.0.0", FOO_V1);
    let added = run_in(&consumer, &["add", "Foo", "--registry", registry_text]);
    assert!(added.status.success(), "add Foo failed: {}", stderr(&added));
    let manifest_before = fs::read(consumer.join("redblue.manifest")).unwrap();
    let lock_path = consumer.join("redblue.lock");
    let lock_before = fs::read(&lock_path).unwrap();
    publish_module(&registry, "Foo", "2.0.0", &module_source("2.0.0"));

    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o444))
        .expect("lockfile should become read-only");
    let failed = run_in(&consumer, &["update", "--registry", registry_text]);
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644))
        .expect("lockfile permissions should be restored");

    assert!(
        !failed.status.success(),
        "update with an unwritable lockfile must fail"
    );
    assert_eq!(
        fs::read(&lock_path).unwrap(),
        lock_before,
        "a failed update must leave the old lockfile pin intact"
    );
    assert_eq!(
        fs::read(consumer.join("redblue.manifest")).unwrap(),
        manifest_before,
        "a failed update must leave the manifest untouched"
    );
    assert!(
        !consumer.join("modules/Foo/2.0.0/Foo.rb").exists(),
        "a failed update must roll back the newly hydrated module copy"
    );
}

#[test]
fn edge_publish_refuses_writable_manifest_without_module_file() {
    let base = scratch("publish-manifest-only");
    let registry = base.join("registry");
    fs::create_dir_all(&registry).unwrap();
    let registry_text = registry.to_str().unwrap();
    let publisher = base.join("publisher");
    let manifest = "name Foo\nversion 1.0.0\nlanguage 0.2.0 to 0.2.0\n";
    write(&publisher.join("redblue.manifest"), manifest);
    write(&publisher.join("src/Foo.rb"), FOO_V1);
    let target_dir = registry.join("modules").join("Foo").join("1.0.0");
    let target_file = target_dir.join("Foo.rb");
    let target_manifest = target_dir.join("redblue.manifest");
    let old_manifest = "name Foo\nversion 1.0.0\n";
    write(&target_manifest, old_manifest);

    let refused = run_in(&publisher, &["publish", "--registry", registry_text]);
    assert!(
        !refused.status.success(),
        "publishing beside a writable manifest with no module file must fail, stdout:\n{}",
        stdout(&refused)
    );
    let err = stderr(&refused);
    assert!(
        err.contains("incomplete")
            && err.contains("Foo")
            && err.contains(target_file.to_str().unwrap()),
        "the refusal must name the incomplete version's missing module path, got:\n{err}"
    );
    assert_eq!(
        fs::read_to_string(&target_manifest).unwrap(),
        old_manifest,
        "publishing into a half-present version directory must not rewrite its manifest"
    );
    assert!(
        !target_file.exists(),
        "a refused publish must not create the missing module file"
    );
}

#[cfg(unix)]
#[test]
fn edge_dangling_symlink_lockfile_survives_failed_add() {
    use std::os::unix::fs::symlink;

    let dir = scratch("lock-dangling-symlink");
    let manifest_before = "name app\nversion 0.1.0\n";
    write(&dir.join("redblue.manifest"), manifest_before);
    publish_module(&dir, "Foo", "1.0.0", FOO_V1);
    let escaped = dir.join("escaped-lock-target");
    let lock = dir.join("redblue.lock");
    symlink(&escaped, &lock).expect("dangling lockfile symlink should be creatable");
    assert!(!escaped.exists());

    let refused = run_in(&dir, &["add", "Foo"]);
    assert!(
        !refused.status.success(),
        "adding beside a dangling-symlink lockfile must fail, stdout:\n{}",
        stdout(&refused)
    );
    let err = stderr(&refused);
    assert!(
        err.contains("unavailable") && err.contains(lock.to_str().unwrap()),
        "the refusal should name the unreadable lockfile path, got:\n{err}"
    );
    assert!(
        fs::symlink_metadata(&lock)
            .expect("lockfile path should still exist")
            .file_type()
            .is_symlink(),
        "a failed add must not delete a pre-existing dangling lockfile symlink"
    );
    assert!(
        !escaped.exists(),
        "a failed add must not create a file through the dangling lockfile symlink"
    );
    assert_eq!(
        fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
        manifest_before,
        "a failed add must leave the manifest untouched"
    );
}

#[test]
fn edge_range_requirement_arguments_are_accepted_and_invalid_ranges_refused() {
    for (index, (spec, expected_line, expected_version)) in [
        ("^1.0.0", "^1.0.0", "1.2.0"),
        ("~1.0.0", "~1.0.0", "1.0.0"),
        (">=1.0.0 <2.0.0", ">=1.0.0 <2.0.0", "1.2.0"),
        ("=1.2.0", "=1.2.0", "1.2.0"),
        ("1.2.0", "=1.2.0", "1.2.0"),
    ]
    .iter()
    .enumerate()
    {
        let dir = scratch(&format!("range-requirements-{index}"));
        write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
        publish_module(&dir, "Foo", "1.0.0", &module_source("1.0.0"));
        publish_module(&dir, "Foo", "1.2.0", &module_source("1.2.0"));
        publish_module(&dir, "Foo", "2.0.0", &module_source("2.0.0"));

        let added = run_in(&dir, &["add", "Foo", spec]);
        assert!(
            added.status.success(),
            "`rb add Foo {spec}` should accept the range: {}",
            stderr(&added)
        );
        assert_eq!(
            stdout(&added),
            format!("Added Foo {expected_line}\n"),
            "the command reports the normalized requirement for {spec}"
        );
        assert_eq!(
            fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
            format!("name app\nversion 0.1.0\ndependency Foo {expected_line}\n"),
            "the manifest records the range requirement for {spec}"
        );
        let lock = fs::read_to_string(dir.join("redblue.lock")).unwrap();
        assert!(
            lock.contains(&format!("module Foo {expected_version} ")),
            "`rb add Foo {spec}` should lock Foo {expected_version}, got:\n{lock}"
        );
    }

    let dir = scratch("range-requirements-refused");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    publish_module(&dir, "Foo", "1.0.0", &module_source("1.0.0"));

    let malformed = run_in(&dir, &["add", "Foo", "^"]);
    assert!(
        !malformed.status.success(),
        "`rb add Foo ^` must refuse an empty range"
    );
    let err = stderr(&malformed);
    assert!(
        err.contains("is not a requirement"),
        "the refusal explains the malformed range, got:\n{err}"
    );

    let unsatisfied = run_in(&dir, &["add", "Foo", ">=2.0.0 <3.0.0"]);
    assert!(
        !unsatisfied.status.success(),
        "`rb add Foo >=2.0.0 <3.0.0` must refuse when no published version matches"
    );
    let err = stderr(&unsatisfied);
    assert!(
        err.contains(">=2.0.0 <3.0.0") && err.contains("no published version satisfies it"),
        "the refusal names the unsatisfied range, got:\n{err}"
    );
}
