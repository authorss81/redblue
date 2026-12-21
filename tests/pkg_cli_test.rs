//! Phase 204 — the package lifecycle CLI (`rb install`/`add`/`remove`/
//! `update`/`search`/`tree`/`publish` and their `rb pkg` aliases).
//!
//! Every test drives the real `rb` binary against a scratch project and a
//! local directory registry so the manifest, lockfile, and error surface are
//! exercised exactly as a user sees them.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_rb")
}

fn project(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("tmp")
        .join("phase204")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch project should be creatable");
    dir
}

fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(binary())
        .arg("pkg")
        .args(args)
        .current_dir(dir)
        .env("REDBLUE_CACHE_DIR", dir.join("target-cache"))
        .env_remove("REDBLUE_REGISTRY")
        .output()
        .expect("the rb binary should start")
}

fn run_pkg(dir: &Path, args: &[&str]) -> Output {
    let mut all = vec!["pkg"];
    all.extend_from_slice(args);
    Command::new(binary())
        .args(&all)
        .current_dir(dir)
        .env("REDBLUE_CACHE_DIR", dir.join("target-cache"))
        .env_remove("REDBLUE_REGISTRY")
        .output()
        .expect("the rb binary should start")
}

fn run_direct(dir: &Path, args: &[&str]) -> Output {
    Command::new(binary())
        .args(args)
        .current_dir(dir)
        .env("REDBLUE_CACHE_DIR", dir.join("target-cache"))
        .env_remove("REDBLUE_REGISTRY")
        .output()
        .expect("the rb binary should start")
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn publish(registry: &Path, name: &str, version: &str, source: &str) {
    let dir = registry.join("modules").join(name).join(version);
    fs::create_dir_all(&dir).expect("the registry version directory should be creatable");
    fs::write(dir.join(format!("{name}.rb")), source)
        .expect("the published module should be written");
}

fn publish_manifest(registry: &Path, name: &str, version: &str, manifest: &str) {
    let dir = registry.join("modules").join(name).join(version);
    fs::create_dir_all(&dir).expect("the registry version directory should be creatable");
    fs::write(dir.join("redblue.manifest"), manifest)
        .expect("the published module manifest should be written");
}

#[test]
fn edge_install_unknown_package_exits_nonzero_with_a_named_error() {
    let root = project("unknown_install");
    fs::write(root.join("redblue.manifest"), "").expect("an empty manifest");
    fs::create_dir_all(root.join("modules")).expect("an empty registry modules directory");

    let output = run_in(&root, &["install", "MissingPkg"]);

    assert!(
        !output.status.success(),
        "`rb pkg install MissingPkg` must exit non-zero, stdout:\n{}",
        stdout_of(&output)
    );
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("MissingPkg"),
        "the failure must name the missing package, stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("Usage:")
            && !stdout_of(&output).contains("Usage:"),
        "a failed install must report a named error, not the usage banner, stdout:\n{}\nstderr:\n{stderr}",
        stdout_of(&output)
    );
}

#[test]
fn edge_add_and_remove_rewrite_manifest_and_lock_idempotently() {
    let root = project("add_remove_idempotent");
    fs::write(root.join("redblue.manifest"), "").expect("an empty manifest");
    publish(&root, "Foo", "1.0.0", "set VALUE to 1\n");

    let added = run_direct(&root, &["add", "Foo"]);
    assert!(
        added.status.success(),
        "`rb add Foo` should succeed, stderr:\n{}",
        stderr_of(&added)
    );
    let manifest_after_add =
        fs::read_to_string(root.join("redblue.manifest")).expect("the manifest should be readable");
    assert_eq!(
        manifest_after_add, "dependency Foo *\n",
        "the manifest must contain one canonical dependency line"
    );
    let lock_path = root.join("redblue.lock");
    let lock_after_add =
        fs::read_to_string(&lock_path).expect("a successful add writes redblue.lock");
    assert!(
        lock_after_add.contains("module Foo 1.0.0 modules/Foo/1.0.0/Foo.rb sha256:"),
        "the lockfile must pin the resolved module and digest, got:\n{lock_after_add}"
    );
    assert!(
        root.join("target-cache").join("packages").is_dir(),
        "the content-addressed cache must be hydrated for a resolved module"
    );

    let added_again = run_direct(&root, &["add", "Foo"]);
    assert!(
        added_again.status.success(),
        "a second identical add must be a no-op success, stderr:\n{}",
        stderr_of(&added_again)
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        manifest_after_add,
        "a second add must not change manifest bytes"
    );
    assert_eq!(
        fs::read_to_string(&lock_path).expect("lock readable"),
        lock_after_add,
        "a second add must not change lockfile bytes"
    );

    let removed = run_direct(&root, &["remove", "Foo"]);
    assert!(
        removed.status.success(),
        "`rb remove Foo` should succeed, stderr:\n{}",
        stderr_of(&removed)
    );
    let manifest_after_remove =
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable");
    assert_eq!(
        manifest_after_remove, "",
        "removing the only dependency must leave an empty canonical manifest"
    );
    assert!(
        !lock_path.exists(),
        "removing the last dependency must remove stale lockfile entries"
    );

    let removed_again = run_direct(&root, &["remove", "Foo"]);
    assert!(
        removed_again.status.success(),
        "a second remove must be an idempotent no-op, stderr:\n{}",
        stderr_of(&removed_again)
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        manifest_after_remove
    );
    assert!(!lock_path.exists());
}

#[test]
fn edge_empty_manifest_resolves_to_nothing_and_install_is_a_noop() {
    let root = project("empty_manifest_install");
    fs::write(root.join("redblue.manifest"), "").expect("an empty manifest");

    let installed = run_direct(&root, &["install"]);
    assert!(
        installed.status.success(),
        "`rb install` with an empty manifest should succeed, stderr:\n{}",
        stderr_of(&installed)
    );
    assert!(
        stdout_of(&installed).contains("0 package"),
        "the empty install must report zero packages, stdout:\n{}",
        stdout_of(&installed)
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "",
        "an empty manifest must stay empty"
    );
    assert!(
        !root.join("redblue.lock").exists(),
        "an empty resolution must not create a lockfile"
    );

    let tree = run_direct(&root, &["tree"]);
    assert!(tree.status.success(), "stderr:\n{}", stderr_of(&tree));
    assert!(
        stdout_of(&tree).contains("No dependencies"),
        "an empty tree must say there are no dependencies, stdout:\n{}",
        stdout_of(&tree)
    );
}

#[test]
fn edge_missing_registry_is_a_named_error_without_mutating_the_manifest() {
    let root = project("missing_registry");
    fs::write(root.join("redblue.manifest"), "").expect("an empty manifest");
    let missing = root.join("does-not-exist");

    for args in [
        vec!["search", "Foo", "--registry", "does-not-exist"],
        vec!["add", "Foo", "--registry", "does-not-exist"],
        vec!["tree", "--registry", "does-not-exist"],
    ] {
        let output = run_direct(&root, &args);
        assert!(
            !output.status.success(),
            "`rb {}` must fail for a missing registry",
            args.join(" ")
        );
        let stderr = stderr_of(&output);
        assert!(
            stderr.contains("registry") && stderr.contains("does-not-exist"),
            "the failure must name the missing registry, stderr:\n{stderr}"
        );
    }

    assert!(!missing.is_dir());
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "",
        "a failed install must not write the manifest"
    );
    assert!(!root.join("redblue.lock").exists());
}

#[test]
fn edge_duplicate_dependency_is_collapsed_not_repeated() {
    let root = project("duplicate_dependency");
    fs::write(
        root.join("redblue.manifest"),
        "name app\nversion 1.0.0\ndependency Foo *\ndependency Foo =1.0.0\n",
    )
    .expect("a manifest with a duplicate dependency");
    publish(&root, "Foo", "1.0.0", "set VALUE to 1\n");

    let output = run_direct(&root, &["add", "Foo@1.0.0"]);
    assert!(
        output.status.success(),
        "resolving after collapsing a duplicate must succeed, stderr:\n{}",
        stderr_of(&output)
    );
    let manifest = fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable");
    let count = manifest
        .lines()
        .filter(|line| line.starts_with("dependency Foo "))
        .count();
    assert_eq!(
        count, 1,
        "a duplicate dependency must be collateralized to one line, got:\n{manifest}"
    );
    assert!(
        manifest.contains("dependency Foo =1.0.0"),
        "the requested requirement must win, got:\n{manifest}"
    );
    assert!(
        manifest.contains("name app") && manifest.contains("version 1.0.0"),
        "rewriting must preserve the package self-description, got:\n{manifest}"
    );

    let again = run_direct(&root, &["add", "Foo@1.0.0"]);
    assert!(again.status.success(), "stderr:\n{}", stderr_of(&again));
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        manifest,
        "the second run must be byte-identical"
    );
}

#[test]
fn edge_malformed_version_is_refused_and_leaves_the_manifest_untouched() {
    let root = project("malformed_version");
    fs::write(root.join("redblue.manifest"), "name app\n").expect("a manifest");
    publish(&root, "Foo", "1.0.0", "set VALUE to 1\n");

    for args in [
        vec!["add", "Foo@1.0"],
        vec!["add", "Foo=1.0"],
        vec!["add", "Foo", "1.0"],
        vec!["add", "Foo@01.0.0"],
    ] {
        let output = run_direct(&root, &args);
        assert!(
            !output.status.success(),
            "`rb {}` must refuse a malformed version",
            args.join(" ")
        );
        let stderr = stderr_of(&output);
        assert!(
            stderr.contains("not a version"),
            "the refusal must say the version is malformed, stderr:\n{stderr}"
        );
    }

    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "name app\n",
        "a malformed version must not mutate the manifest"
    );
    assert!(!root.join("redblue.lock").exists());
}

#[test]
fn edge_path_traversal_package_name_is_refused() {
    let root = project("path_traversal");
    fs::write(root.join("redblue.manifest"), "").expect("an empty manifest");

    for name in [
        "../Evil",
        "Foo/../../Bar",
        "..",
        "/etc/passwd",
        "Foo\\\\Bar",
    ] {
        for command in ["add", "remove"] {
            let output = run_direct(&root, &[command, name]);
            assert!(
                !output.status.success(),
                "`rb {command} {name}` must refuse a path-traversal name"
            );
            let stderr = stderr_of(&output);
            assert!(
                stderr.contains("not a package name"),
                "the refusal must name the bad package name, stderr:\n{stderr}"
            );
        }
    }
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "",
        "a refused package name must not mutate the manifest"
    );
    assert!(!root.join("redblue.lock").exists());
}

#[test]
fn edge_publish_search_tree_and_pkg_aliases_work_on_a_local_registry() {
    let package_root = project("publish_source");
    fs::write(
        package_root.join("redblue.manifest"),
        "name Demo\nversion 1.2.3\n",
    )
    .expect("a package manifest");
    fs::create_dir_all(package_root.join("src")).expect("a src directory");
    fs::write(
        package_root.join("src").join("Demo.rb"),
        "set VALUE to 42\n",
    )
    .expect("a package source");

    let registry = project("local_registry");
    let published = run_direct(
        &package_root,
        &[
            "publish",
            "--registry",
            registry.to_str().expect("utf8 path"),
        ],
    );
    assert!(
        published.status.success(),
        "`rb publish` should succeed, stderr:\n{}",
        stderr_of(&published)
    );
    let module_file = registry.join("modules/Demo/1.2.3/Demo.rb");
    assert_eq!(
        fs::read_to_string(&module_file).expect("the published module should exist"),
        "set VALUE to 42\n"
    );
    assert!(
        registry
            .join("modules/Demo/1.2.3/redblue.manifest")
            .is_file(),
        "publish must also store the module manifest"
    );

    let registry_arg = registry.to_str().expect("utf8 path");
    let search = run_pkg(
        &package_root,
        &["search", "dem", "--registry", registry_arg],
    );
    assert!(
        search.status.success(),
        "`rb pkg search` should succeed, stderr:\n{}",
        stderr_of(&search)
    );
    let search_out = stdout_of(&search);
    assert!(
        search_out.contains("Demo") && search_out.contains("1.2.3"),
        "search must list the published package and version, stdout:\n{search_out}"
    );

    let app = project("consumer_app");
    fs::write(app.join("redblue.manifest"), "").expect("an empty app manifest");
    let installed = run_pkg(&app, &["install", "Demo", "--registry", registry_arg]);
    assert!(
        installed.status.success(),
        "`rb pkg install Demo` should succeed, stderr:\n{}",
        stderr_of(&installed)
    );
    assert!(
        app.join("modules/Demo/1.2.3/Demo.rb").is_file(),
        "install must hydrate the module into the project modules tree"
    );
    let lock = fs::read_to_string(app.join("redblue.lock")).expect("a lockfile");
    assert!(
        lock.contains("module Demo 1.2.3 modules/Demo/1.2.3/Demo.rb sha256:"),
        "the lockfile must pin the installed module, got:\n{lock}"
    );

    let tree = run_pkg(&app, &["tree", "--registry", registry_arg]);
    assert!(
        tree.status.success(),
        "`rb pkg tree` should succeed, stderr:\n{}",
        stderr_of(&tree)
    );
    let tree_out = stdout_of(&tree);
    assert!(
        tree_out.contains("Demo 1.2.3"),
        "the tree must name the resolved package and version, stdout:\n{tree_out}"
    );

    let removed = run_pkg(&app, &["remove", "Demo", "--registry", registry_arg]);
    assert!(
        removed.status.success(),
        "`rb pkg remove` should succeed, stderr:\n{}",
        stderr_of(&removed)
    );
}

#[test]
fn edge_update_rewrites_the_lock_to_the_newest_matching_version() {
    let root = project("update_lock");
    fs::write(root.join("redblue.manifest"), "").expect("an empty manifest");
    let registry = project("update_registry");
    publish(&registry, "Foo", "1.0.0", "set VALUE to 1\n");
    let registry_arg = registry.to_str().expect("utf8 path");

    let added = run_direct(&root, &["add", "Foo", "--registry", registry_arg]);
    assert!(added.status.success(), "stderr:\n{}", stderr_of(&added));
    let first_lock = fs::read_to_string(root.join("redblue.lock")).expect("a lockfile");
    assert!(
        first_lock.contains("module Foo 1.0.0 "),
        "the first resolve must lock 1.0.0, got:\n{first_lock}"
    );

    publish(&registry, "Foo", "2.0.0", "set VALUE to 2\n");
    let updated = run_direct(&root, &["update", "--packages", "--registry", registry_arg]);
    assert!(
        updated.status.success(),
        "`rb update --packages` must update package locks, stderr:\n{}",
        stderr_of(&updated)
    );
    let second_lock = fs::read_to_string(root.join("redblue.lock")).expect("a lockfile");
    assert!(
        second_lock.contains("module Foo 2.0.0 "),
        "update must move `*` to the newest published version, got:\n{second_lock}"
    );
    assert!(
        !second_lock.contains("module Foo 1.0.0 "),
        "update must replace the stale lock entry, got:\n{second_lock}"
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "dependency Foo *\n",
        "update must not rewrite the manifest requirement"
    );

    let again = run_pkg(&root, &["update", "--registry", registry_arg]);
    assert!(again.status.success(), "stderr:\n{}", stderr_of(&again));
    assert_eq!(
        fs::read_to_string(root.join("redblue.lock")).expect("lock readable"),
        second_lock,
        "a second update must be byte-identical"
    );
}

#[test]
fn edge_publish_refuses_a_package_without_a_manifest_or_source() {
    let root = project("publish_refusals");
    let registry = project("publish_refusal_registry");
    let registry_arg = registry.to_str().expect("utf8 path");

    let missing_manifest = run_direct(&root, &["publish", "--registry", registry_arg]);
    assert!(
        !missing_manifest.status.success(),
        "publish without a manifest must fail"
    );
    assert!(
        stderr_of(&missing_manifest).contains("Cannot read"),
        "the refusal must name the manifest read failure, stderr:\n{}",
        stderr_of(&missing_manifest)
    );

    fs::write(root.join("redblue.manifest"), "name Demo\nversion 1.0.0\n").expect("a manifest");
    let missing_source = run_direct(&root, &["publish", "--registry", registry_arg]);
    assert!(
        !missing_source.status.success(),
        "publish without a source file must fail"
    );
    assert!(
        stderr_of(&missing_source).contains("no source file"),
        "the refusal must name the missing source file, stderr:\n{}",
        stderr_of(&missing_source)
    );

    fs::write(root.join("redblue.manifest"), "name Demo\n").expect("a versionless manifest");
    fs::write(root.join("main.rb"), "set VALUE to 1\n").expect("a source file");
    let missing_version = run_direct(&root, &["publish", "--registry", registry_arg]);
    assert!(
        !missing_version.status.success(),
        "publish without a version must fail"
    );
    assert!(
        stderr_of(&missing_version).contains("version"),
        "the refusal must name the missing version, stderr:\n{}",
        stderr_of(&missing_version)
    );
}

#[test]
fn edge_help_lists_every_package_subcommand() {
    let root = project("help");
    let help = run_direct(&root, &["--help"]);
    assert!(help.status.success(), "`rb --help` must succeed");
    let text = stdout_of(&help);
    for command in [
        "rb install",
        "rb add",
        "rb remove",
        "rb update",
        "rb search",
        "rb tree",
        "rb publish",
        "rb pkg",
    ] {
        assert!(
            text.contains(command),
            "`rb --help` must list `{command}`, got:\n{text}"
        );
    }

    let upgrade_help = run_direct(&root, &["update", "--help"]);
    assert!(
        upgrade_help.status.success(),
        "`rb update --help` keeps the upgrade alias working"
    );
    assert!(
        stdout_of(&upgrade_help).contains("--check"),
        "the upgrade alias help must still document --check"
    );

    let package_help = run_pkg(&root, &["--help"]);
    assert!(
        package_help.status.success(),
        "`rb pkg --help` must succeed, stderr:\n{}",
        stderr_of(&package_help)
    );
    let package_text = stdout_of(&package_help);
    assert!(
        package_text.contains("rb update --packages"),
        "the package help must name the explicit package update spelling, got:\n{package_text}"
    );
    assert!(
        package_text.contains("Self-update") && package_text.contains("--check"),
        "the package help must document that `rb update --check|--version|--help` self-updates, got:\n{package_text}"
    );
    assert!(
        text.contains("Self-update") && text.contains("rb update --packages"),
        "`rb --help` and package help must agree about `rb update`, got:\n{text}"
    );
}

#[test]
fn edge_add_existing_pinned_dependency_keeps_its_pin() {
    let root = project("add_keeps_pin");
    fs::write(root.join("redblue.manifest"), "dependency Foo =1.0.0\n")
        .expect("a manifest with an exact pin");
    publish(&root, "Foo", "1.0.0", "set VALUE to 1\n");
    publish(&root, "Foo", "2.0.0", "set VALUE to 2\n");

    let added = run_direct(&root, &["add", "Foo"]);
    assert!(
        added.status.success(),
        "re-adding a pinned dependency must succeed, stderr:\n{}",
        stderr_of(&added)
    );
    let manifest = fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable");
    assert!(
        manifest.contains("dependency Foo =1.0.0"),
        "bare re-add must preserve the exact pin, got:\n{manifest}"
    );
    assert!(
        !manifest.contains("dependency Foo *"),
        "bare re-add must not widen the pin to *, got:\n{manifest}"
    );
    let lock = fs::read_to_string(root.join("redblue.lock")).expect("a lockfile");
    assert!(
        lock.contains("module Foo 1.0.0 "),
        "the preserved pin must lock 1.0.0, got:\n{lock}"
    );
    assert!(
        !lock.contains("module Foo 2.0.0 "),
        "the preserved pin must not jump to 2.0.0, got:\n{lock}"
    );

    let repinned = run_direct(&root, &["add", "Foo@2.0.0"]);
    assert!(
        repinned.status.success(),
        "an explicit version must be allowed to change the pin, stderr:\n{}",
        stderr_of(&repinned)
    );
    let manifest = fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable");
    assert!(
        manifest.contains("dependency Foo =2.0.0"),
        "an explicit @version must move the pin, got:\n{manifest}"
    );
}

#[test]
fn edge_tree_marks_a_dependency_cycle() {
    let root = project("tree_cycle");
    fs::write(root.join("redblue.manifest"), "dependency A *\n").expect("a manifest naming A");
    publish(&root, "A", "1.0.0", "set A to 1\n");
    publish_manifest(&root, "A", "1.0.0", "dependency B *\n");
    publish(&root, "B", "1.0.0", "set B to 1\n");
    publish_manifest(&root, "B", "1.0.0", "dependency A *\n");

    let tree = run_direct(&root, &["tree"]);
    assert!(
        tree.status.success(),
        "`rb tree` must render a cyclic registry, stderr:\n{}",
        stderr_of(&tree)
    );
    let out = stdout_of(&tree);
    assert!(
        out.contains("A 1.0.0") && out.contains("B 1.0.0"),
        "the tree must list both modules in the cycle, stdout:\n{out}"
    );
    assert!(
        out.contains("(cycle)"),
        "a dependency cycle must be marked, stdout:\n{out}"
    );
}

#[test]
fn edge_tree_dedupes_a_diamond_graph_bounded_output() {
    let root = project("tree_diamond");
    // Fifteen two-module layers where every module depends on both modules of
    // the next layer. A path walk without deduplication would render 2^14
    // lines; expanding each module once keeps the output bounded.
    let layers = 15;
    for layer in 0..layers {
        for side in ["a", "b"] {
            let name = format!("M{layer}{side}");
            publish(&root, &name, "1.0.0", &format!("set VALUE to {layer}\n"));
            if layer + 1 < layers {
                let next_a = format!("M{}a", layer + 1);
                let next_b = format!("M{}b", layer + 1);
                publish_manifest(
                    &root,
                    &name,
                    "1.0.0",
                    &format!("dependency {next_a} *\ndependency {next_b} *\n"),
                );
            }
        }
    }
    fs::write(root.join("redblue.manifest"), "dependency M0a *\n").expect("a manifest naming M0a");

    let tree = run_direct(&root, &["tree"]);
    assert!(
        tree.status.success(),
        "`rb tree` must render a diamond graph, stderr:\n{}",
        stderr_of(&tree)
    );
    let out = stdout_of(&tree);
    let line_count = out.lines().count();
    assert!(
        line_count <= 100,
        "a 30-module diamond must render bounded output, got {line_count} lines:\n{out}"
    );
    assert!(
        out.contains("M0a 1.0.0"),
        "the tree must name the root module, stdout:\n{out}"
    );
    assert!(
        out.contains("(already listed)"),
        "a repeated diamond branch must be deduplicated, stdout:\n{out}"
    );
    assert!(
        !out.contains("(cycle)"),
        "a diamond is not a cycle, stdout:\n{out}"
    );
}

#[test]
fn edge_failed_hydration_rolls_back_module_files() {
    let root = project("hydration_rollback");
    let registry = project("hydration_rollback_registry");
    fs::write(root.join("redblue.manifest"), "name app\n").expect("a manifest");
    publish(&registry, "Foo", "1.0.0", "set VALUE to 1\n");
    let cache_blocker = root.join("cache-blocker");
    fs::write(&cache_blocker, "not a directory\n").expect("a blocking cache path");
    let registry_arg = registry.to_str().expect("utf8 path");

    let output = Command::new(binary())
        .args(["add", "Foo", "--registry", registry_arg])
        .current_dir(&root)
        .env("REDBLUE_CACHE_DIR", &cache_blocker)
        .env_remove("REDBLUE_REGISTRY")
        .output()
        .expect("the rb binary should start");

    assert!(
        !output.status.success(),
        "a cache write failure must fail the add, stdout:\n{}",
        stdout_of(&output)
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "name app\n",
        "a failed hydration must not mutate the manifest"
    );
    assert!(
        !root.join("modules/Foo/1.0.0/Foo.rb").exists(),
        "a failed hydration must roll back the module file it wrote"
    );
    assert!(
        !root.join("modules/Foo/1.0.0").exists() && !root.join("modules/Foo").exists(),
        "a failed hydration must remove the module directories it created"
    );
    assert!(
        !root.join("redblue.lock").exists(),
        "a failed hydration must not write a lockfile"
    );
}

#[test]
fn edge_package_command_refusal_is_an_err_result() {
    let root = project("refusal_err_result");
    let root_text = root.to_str().expect("utf8 scratch path").to_string();
    let args = vec![
        "--root".to_string(),
        root_text.clone(),
        "--registry".to_string(),
        root_text,
        "../Evil".to_string(),
    ];

    let result = redblue::pkg::run("add", &args);

    assert!(
        result.is_err(),
        "a path-traversal package name must be returned as an error, got {result:?}"
    );
    let message = result.expect_err("the refusal must be an Err");
    assert!(
        message.contains("not a package name"),
        "the Err must name the refusal, got: {message}"
    );
    assert!(
        !root.join("redblue.manifest").exists(),
        "a refused add must not create a manifest"
    );
}

#[test]
fn edge_manifest_comments_and_blank_lines_survive_a_rewrite() {
    let root = project("manifest_comments_preserved");
    let original = "# top comment\nname app\n\n# pin note\ndependency Old *\n";
    fs::write(root.join("redblue.manifest"), original).expect("a commented manifest");
    publish(&root, "Old", "1.0.0", "set OLD to 1\n");
    publish(&root, "Foo", "1.0.0", "set VALUE to 1\n");

    let added = run_direct(&root, &["add", "Foo"]);
    assert!(
        added.status.success(),
        "`rb add Foo` should succeed next to comments, stderr:\n{}",
        stderr_of(&added)
    );
    let after_add =
        fs::read_to_string(root.join("redblue.manifest")).expect("the manifest should be readable");
    assert_eq!(
        after_add, "# top comment\nname app\n\n# pin note\ndependency Old *\ndependency Foo *\n",
        "a rewrite must keep every comment and blank line and append the new dependency"
    );

    let added_again = run_direct(&root, &["add", "Foo"]);
    assert!(
        added_again.status.success(),
        "a second add must succeed, stderr:\n{}",
        stderr_of(&added_again)
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        after_add,
        "rewriting a rewritten manifest must be a fixed point"
    );

    let removed = run_direct(&root, &["remove", "Old"]);
    assert!(
        removed.status.success(),
        "`rb remove Old` should succeed next to comments, stderr:\n{}",
        stderr_of(&removed)
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "# top comment\nname app\n\n# pin note\ndependency Foo *\n",
        "removing a dependency must keep the comments and drop only its line"
    );
}

#[test]
fn edge_add_preserves_unrelated_locked_dependency_when_registry_publishes_newer() {
    let root = project("lock_preserves_unrelated");
    let registry = project("lock_preserves_unrelated_registry");
    let registry_arg = registry.to_str().expect("utf8 path");
    fs::write(root.join("redblue.manifest"), "").expect("an empty manifest");
    publish(&registry, "Foo", "1.0.0", "set FOO to 1\n");
    publish_manifest(&registry, "Foo", "1.0.0", "dependency Bar *\n");
    publish(&registry, "Bar", "1.0.0", "set BAR to 1\n");

    let added = run_direct(&root, &["add", "Foo", "--registry", registry_arg]);
    assert!(
        added.status.success(),
        "`rb add Foo` should lock both Foo and its dependency Bar, stderr:\n{}",
        stderr_of(&added)
    );
    let lock_before = fs::read_to_string(root.join("redblue.lock")).expect("a lockfile");
    let bar_line = lock_before
        .lines()
        .find(|line| line.starts_with("module Bar "))
        .expect("the lockfile must contain the Bar module line")
        .to_string();
    assert!(
        bar_line.contains("module Bar 1.0.0 "),
        "Bar must start locked at 1.0.0, got:\n{lock_before}"
    );
    let bar_file = root.join("modules/Bar/1.0.0/Bar.rb");
    assert_eq!(
        fs::read_to_string(&bar_file).expect("hydrated Bar"),
        "set BAR to 1\n"
    );

    publish(&registry, "Bar", "2.0.0", "set BAR to 2\n");
    let again = run_direct(&root, &["add", "Foo", "--registry", registry_arg]);
    assert!(
        again.status.success(),
        "`rb add Foo` after Bar 2.0.0 is published must still succeed, stderr:\n{}",
        stderr_of(&again)
    );
    let lock_after = fs::read_to_string(root.join("redblue.lock")).expect("a lockfile");
    assert_eq!(
        lock_after, lock_before,
        "re-adding Foo must not move the unrelated Bar pin"
    );
    assert!(
        lock_after.contains(&bar_line),
        "the Bar lock line must remain untouched, got:\n{lock_after}"
    );
    assert_eq!(
        fs::read_to_string(&bar_file).expect("hydrated Bar should still exist"),
        "set BAR to 1\n",
        "the hydrated Bar module must stay at 1.0.0"
    );
    assert!(
        !root.join("modules/Bar/2.0.0").exists(),
        "a newer Bar must not be hydrated by an add that did not ask for it"
    );

    let tree = run_direct(&root, &["tree", "--registry", registry_arg]);
    assert!(tree.status.success(), "stderr:\n{}", stderr_of(&tree));
    let tree_out = stdout_of(&tree);
    assert!(
        tree_out.contains("Bar 1.0.0") && !tree_out.contains("Bar 2.0.0"),
        "`rb tree` must show the locked Bar version, stdout:\n{tree_out}"
    );
}

#[test]
fn edge_publish_refuses_to_overwrite_an_existing_version() {
    let root = project("publish_immutable");
    let registry = project("publish_immutable_registry");
    let registry_arg = registry.to_str().expect("utf8 path");
    fs::write(root.join("redblue.manifest"), "name Demo\nversion 1.0.0\n")
        .expect("a package manifest");
    fs::create_dir_all(root.join("src")).expect("a src directory");
    fs::write(root.join("src/Demo.rb"), "set VALUE to 1\n").expect("a package source");

    let first = run_direct(&root, &["publish", "--registry", registry_arg]);
    assert!(
        first.status.success(),
        "the first publish must succeed, stderr:\n{}",
        stderr_of(&first)
    );
    let identical = run_direct(&root, &["publish", "--registry", registry_arg]);
    assert!(
        identical.status.success(),
        "republishing identical bytes at the same version should be idempotent, stderr:\n{}",
        stderr_of(&identical)
    );

    let source_path = registry.join("modules/Demo/1.0.0/Demo.rb");
    let manifest_path = registry.join("modules/Demo/1.0.0/redblue.manifest");
    fs::write(root.join("src/Demo.rb"), "set VALUE to 2\n").expect("changed source");
    let changed_source = run_direct(&root, &["publish", "--registry", registry_arg]);
    assert!(
        !changed_source.status.success(),
        "republishing a version with changed source must be refused"
    );
    let source_error = stderr_of(&changed_source);
    assert!(
        source_error.contains("already published") && source_error.contains("bump the version"),
        "the refusal must tell the author to bump the version, stderr:\n{source_error}"
    );
    assert_eq!(
        fs::read_to_string(&source_path).expect("the published source"),
        "set VALUE to 1\n",
        "a refused publish must not overwrite the published source"
    );

    fs::write(root.join("src/Demo.rb"), "set VALUE to 1\n").expect("restored source");
    fs::write(
        root.join("redblue.manifest"),
        "name Demo\nversion 1.0.0\ndependency Foo *\n",
    )
    .expect("changed manifest");
    let changed_manifest = run_direct(&root, &["publish", "--registry", registry_arg]);
    assert!(
        !changed_manifest.status.success(),
        "republishing a version with a changed manifest must be refused"
    );
    assert_eq!(
        fs::read_to_string(&manifest_path).expect("the published manifest"),
        "name Demo\nversion 1.0.0\n",
        "a refused publish must not overwrite the published manifest"
    );
}

#[test]
fn edge_install_without_a_manifest_does_not_create_one() {
    let root = project("install_without_manifest");
    let installed = run_direct(&root, &["install"]);
    assert!(
        installed.status.success(),
        "`rb install` with no manifest should resolve to nothing and succeed, stderr:\n{}",
        stderr_of(&installed)
    );
    assert!(
        stdout_of(&installed).contains("0 package"),
        "the empty install must report zero packages, stdout:\n{}",
        stdout_of(&installed)
    );
    assert!(
        !root.join("redblue.manifest").exists(),
        "an install with no manifest must not create an empty redblue.manifest"
    );
    assert!(
        !root.join("redblue.lock").exists(),
        "an install with no manifest must not create redblue.lock"
    );
}

#[test]
fn edge_crlf_manifest_preserves_line_endings_and_comments() {
    let root = project("crlf_manifest");
    let registry = project("crlf_manifest_registry");
    let registry_arg = registry.to_str().expect("utf8 path");
    fs::write(
        root.join("redblue.manifest"),
        "# top comment\r\nname app\r\n\r\n# pin note\r\ndependency Old *\r\n",
    )
    .expect("a CRLF manifest");
    publish(&registry, "Old", "1.0.0", "set OLD to 1\n");
    publish(&registry, "Foo", "1.0.0", "set VALUE to 1\n");

    let added = run_direct(&root, &["add", "Foo", "--registry", registry_arg]);
    assert!(
        added.status.success(),
        "`rb add Foo` should succeed on a CRLF manifest, stderr:\n{}",
        stderr_of(&added)
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "# top comment\r\nname app\r\n\r\n# pin note\r\ndependency Old *\r\n\
         dependency Foo *\r\n",
        "rewriting a CRLF manifest must keep CRLF endings, comments and blank lines"
    );

    let removed = run_direct(&root, &["remove", "Old", "--registry", registry_arg]);
    assert!(
        removed.status.success(),
        "`rb remove Old` should succeed on a CRLF manifest, stderr:\n{}",
        stderr_of(&removed)
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "# top comment\r\nname app\r\n\r\n# pin note\r\ndependency Foo *\r\n",
        "removing from a CRLF manifest must keep every remaining CRLF line"
    );
}

#[test]
fn edge_remove_prunes_hydrated_module_and_cache() {
    let root = project("remove_prunes");
    let registry = project("remove_prunes_registry");
    let registry_arg = registry.to_str().expect("utf8 path");
    fs::write(root.join("redblue.manifest"), "").expect("an empty manifest");
    publish(&registry, "Foo", "1.0.0", "set VALUE to 1\n");

    let added = run_direct(&root, &["add", "Foo", "--registry", registry_arg]);
    assert!(
        added.status.success(),
        "`rb add Foo` should succeed, stderr:\n{}",
        stderr_of(&added)
    );
    let module_file = root.join("modules/Foo/1.0.0/Foo.rb");
    assert!(module_file.is_file(), "add must hydrate Foo.rb");
    assert!(
        any_file_named(&root.join("target-cache"), "Foo.rb"),
        "add must hydrate the cache entry"
    );

    let removed = run_direct(&root, &["remove", "Foo", "--registry", registry_arg]);
    assert!(
        removed.status.success(),
        "`rb remove Foo` should succeed, stderr:\n{}",
        stderr_of(&removed)
    );
    assert!(
        !module_file.exists(),
        "remove must delete the hydrated module file"
    );
    assert!(
        !root.join("modules/Foo/1.0.0").exists() && !root.join("modules/Foo").exists(),
        "remove must prune the emptied module version and package directories"
    );
    assert!(
        !any_file_named(&root.join("target-cache"), "Foo.rb"),
        "remove must delete the module's content-addressed cache entry"
    );
    assert!(!root.join("redblue.lock").exists());
}

fn any_file_named(dir: &Path, name: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if any_file_named(&path, name) {
                return true;
            }
        } else if path.file_name().and_then(|file| file.to_str()) == Some(name) {
            return true;
        }
    }
    false
}

#[test]
fn edge_failed_lockfile_commit_rolls_back_hydration_and_manifest() {
    let root = project("lock_write_rollback");
    let registry = project("lock_write_rollback_registry");
    fs::write(root.join("redblue.manifest"), "name app\n").expect("a manifest");
    publish(&registry, "Foo", "1.0.0", "set VALUE to 1\n");
    // A directory where the lockfile belongs makes the last commit step fail
    // after the module tree, the cache, and the manifest have been written.
    fs::create_dir(root.join("redblue.lock")).expect("a blocking lockfile path");
    let registry_arg = registry.to_str().expect("utf8 path");

    let output = run_direct(&root, &["add", "Foo", "--registry", registry_arg]);

    assert!(
        !output.status.success(),
        "a lockfile write failure must fail the add, stdout:\n{}",
        stdout_of(&output)
    );
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("redblue.lock"),
        "the failure must name the lockfile it could not write, stderr:\n{stderr}"
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "name app\n",
        "a failed lockfile commit must roll the manifest back"
    );
    assert!(
        !root.join("modules/Foo/1.0.0/Foo.rb").exists(),
        "a failed lockfile commit must roll the hydrated module file back"
    );
    assert!(
        !root.join("modules/Foo").exists(),
        "a failed lockfile commit must remove the module directories it created"
    );
    assert!(
        !any_file_named(&root.join("target-cache"), "Foo.rb"),
        "a failed lockfile commit must roll the hydrated cache file back"
    );
    assert!(
        !root.join("target-cache/packages").exists(),
        "a failed lockfile commit must remove the cache directories it created"
    );
    assert!(
        root.join("redblue.lock").is_dir(),
        "the blocking lockfile path must be left untouched"
    );
}

#[test]
fn edge_unreadable_module_manifest_is_a_named_error() {
    let root = project("unreadable_module_manifest");
    let registry = project("unreadable_module_manifest_registry");
    fs::write(root.join("redblue.manifest"), "name app\n").expect("a manifest");
    publish(&registry, "Foo", "1.0.0", "set VALUE to 1\n");
    // A directory where the module's manifest belongs: the path exists but
    // cannot be read, which is not the same as a module that publishes none.
    fs::create_dir_all(registry.join("modules/Foo/1.0.0/redblue.manifest"))
        .expect("a blocking module manifest path");
    let registry_arg = registry.to_str().expect("utf8 path");

    let output = run_direct(&root, &["add", "Foo", "--registry", registry_arg]);

    assert!(
        !output.status.success(),
        "an unreadable module manifest must fail the add, stdout:\n{}",
        stdout_of(&output)
    );
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("Cannot read module manifest"),
        "an unreadable module manifest must be a named error, stderr:\n{stderr}"
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "name app\n",
        "an unreadable module manifest must leave the manifest untouched"
    );
    assert!(
        !root.join("modules/Foo/1.0.0/Foo.rb").exists(),
        "an unreadable module manifest must not hydrate the module"
    );
}

#[cfg(unix)]
#[test]
fn edge_search_reports_a_non_utf8_registry_entry() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let root = project("search_non_utf8_entry");
    let registry = project("search_non_utf8_entry_registry");
    let modules = registry.join("modules");
    fs::create_dir_all(&modules).expect("registry modules directory");
    publish(&registry, "Good", "1.0.0", "set GOOD to 1\n");
    fs::create_dir_all(modules.join(OsStr::from_bytes(b"Bad\xffName")))
        .expect("a non-UTF-8 registry directory");
    let registry_arg = registry.to_str().expect("utf8 path");

    let output = run_direct(&root, &["search", "Good", "--registry", registry_arg]);

    assert!(
        !output.status.success(),
        "a non-UTF-8 registry entry must fail the search, stdout:\n{}",
        stdout_of(&output)
    );
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("not valid UTF-8"),
        "a non-UTF-8 registry entry must be a named error, stderr:\n{stderr}"
    );
}

#[test]
fn edge_remove_missing_dependency_is_a_named_error() {
    let root = project("remove_missing_dependency");
    fs::write(root.join("redblue.manifest"), "dependency Foo *\n").expect("a manifest");

    let removed = run_direct(&root, &["remove", "Missing"]);

    assert!(
        !removed.status.success(),
        "removing a dependency that is not declared must fail, stdout:\n{}",
        stdout_of(&removed)
    );
    let stderr = stderr_of(&removed);
    assert!(
        stderr.contains("Missing") && stderr.contains("no matching dependency"),
        "the error must name the missing package, stderr:\n{stderr}"
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "dependency Foo *\n",
        "a refused remove must leave the manifest untouched"
    );
}

#[test]
fn edge_remove_unreadable_stale_module_target_is_an_error_not_a_skip() {
    let root = project("remove_unreadable_target");
    fs::write(root.join("redblue.manifest"), "").expect("an empty manifest");
    publish(&root, "Foo", "1.0.0", "set VALUE to 1\n");

    let added = run_direct(&root, &["add", "Foo"]);
    assert!(
        added.status.success(),
        "`rb add Foo` should succeed, stderr:\n{}",
        stderr_of(&added)
    );
    let module_file = root.join("modules/Foo/1.0.0/Foo.rb");
    fs::remove_file(&module_file).expect("replace the hydrated module file");
    fs::create_dir(&module_file).expect("block the stale module file path with a directory");

    let removed = run_direct(&root, &["remove", "Foo"]);

    assert!(
        !removed.status.success(),
        "an unreadable stale module target must fail the remove, stdout:\n{}",
        stdout_of(&removed)
    );
    let stderr = stderr_of(&removed);
    assert!(
        stderr.contains("Cannot read") && stderr.contains("Foo.rb"),
        "the failure must name the unreadable path, stderr:\n{stderr}"
    );
    assert_eq!(
        fs::read_to_string(root.join("redblue.manifest")).expect("manifest readable"),
        "dependency Foo *\n",
        "a failed remove must roll the manifest back"
    );
    assert!(
        root.join("redblue.lock").is_file(),
        "a failed remove must roll the lockfile back"
    );
}

#[test]
fn edge_tree_truncates_a_very_deep_dependency_chain() {
    let root = project("tree_deep_chain");
    for leaf in 0..=55 {
        let name = format!("M{leaf}");
        publish(&root, &name, "1.0.0", &format!("set VALUE to {leaf}\n"));
        if leaf < 55 {
            publish_manifest(
                &root,
                &name,
                "1.0.0",
                &format!("dependency M{} *\n", leaf + 1),
            );
        }
    }
    fs::write(root.join("redblue.manifest"), "dependency M0 *\n").expect("a manifest");

    let tree = run_direct(&root, &["tree"]);

    assert!(
        tree.status.success(),
        "`rb tree` must truncate a deep registry chain instead of overflowing, stderr:\n{}",
        stderr_of(&tree)
    );
    let out = stdout_of(&tree);
    assert!(
        out.contains("(truncated at depth 48)"),
        "a deep chain must emit a truncation marker, stdout:\n{out}"
    );
}
