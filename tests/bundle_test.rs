//! `rb bundle <entry.rb> -o <out>`: resolve local module imports into one
//! self-contained artifact that runs with the original module files removed.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = project_root().join("target/tmp/bundle-test").join(name);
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

fn write_module(dir: &Path, name: &str, body: &str) {
    let modules = dir.join("modules");
    fs::create_dir_all(&modules).expect("modules dir should be creatable");
    fs::write(modules.join(format!("{name}.rb")), body).expect("module should be writable");
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .output()
        .expect("rb should be runnable")
}

fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("rb should be runnable")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn bundle_runs_identically_with_sibling_modules_removed() {
    let dir = scratch_dir("roundtrip");
    write_module(
        &dir,
        "Greeter",
        "module Greeter\n    to greet(name)\n        give back \"Hello, \" + name\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Greeter\nsay Greeter.greet(\"World\")\n").expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle did not run without its modules: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "Hello, World\n",
        "the bundle must execute exactly as the original program did"
    );
}

#[test]
fn edge_bundle_resolves_transitive_module_imports() {
    let dir = scratch_dir("transitive");
    write_module(
        &dir,
        "Base",
        "module Base\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
    );
    write_module(
        &dir,
        "Middle",
        "module Middle\n    import Base\n    to doubled()\n        give back Base.answer() * 2\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Middle\nsay Middle.doubled()\n").expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a transitive import: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the transitive bundle did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "84\n",
        "the transitive import must resolve"
    );
}

#[test]
fn edge_bundle_preserves_a_module_files_bare_set_and_constant_names() {
    let dir = scratch_dir("bare-set-and-constant");
    write_module(
        &dir,
        "Values",
        "set ANSWER to 42\nconstant LABEL to \"data\"\nset FIRST, SECOND to 1, 2\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "import Values\nsay ANSWER\nsay LABEL\nsay FIRST + SECOND\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on bare module declarations: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle lost the module's bare names: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "42\ndata\n3\n",
        "a module's set and constant names must stay bound bare after bundling"
    );
}

/// A local file whose name is also a builtin namespace is the one `rb run`
/// loads, so the bundle has to embed it rather than leave a bare import that
/// switches to the stdlib once the sibling `modules/` directory is gone.
#[test]
fn edge_bundle_embeds_a_local_module_that_shares_a_stdlib_name() {
    let dir = scratch_dir("stdlib-name-collision");
    write_module(
        &dir,
        "time",
        "module time\n    to origin()\n        give back \"file\"\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import time\nsay time.origin()\n").expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a file named after a stdlib module: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle fell back to the stdlib module: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "file\n",
        "a local file must win over a stdlib module of the same name after bundling"
    );
}

#[test]
fn edge_bundle_missing_module_names_the_dependency() {
    let dir = scratch_dir("missing-module");
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Nope\nsay \"unreachable\"\n").expect("entry writable");
    let bundled = dir.join("bundle.rb");

    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        !built.status.success(),
        "bundling an import with no module file must fail"
    );
    let message = stderr_of(&built);
    assert!(
        message.contains("Cannot find module 'Nope'"),
        "the failure must name the missing dependency, got: {message}"
    );
    assert!(
        !bundled.exists(),
        "a failed bundle must not leave an artifact behind"
    );
}

#[test]
fn edge_bundle_circular_import_fails_cleanly() {
    let dir = scratch_dir("circular");
    write_module(
        &dir,
        "A",
        "module A\n    import B\n    to a()\n        give back B.b()\n    end\n    export all\nend\n",
    );
    write_module(
        &dir,
        "B",
        "module B\n    import A\n    to b()\n        give back A.a()\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import A\nsay A.a()\n").expect("entry writable");
    let bundled = dir.join("bundle.rb");

    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        !built.status.success(),
        "a circular import must be refused at bundle time"
    );
    let message = stderr_of(&built);
    assert!(
        message.contains("Circular import of module"),
        "the failure must be a named dependency error, got: {message}"
    );
    assert!(
        !message.contains("panicked"),
        "a circular import must never panic: {message}"
    );
    assert!(
        !bundled.exists(),
        "a failed bundle must not leave an artifact behind"
    );
}

#[test]
fn edge_bundle_widens_exports_like_loading_a_module_file() {
    let dir = scratch_dir("exports");
    write_module(
        &dir,
        "Subset",
        "module Subset\n    to secret()\n        give back 7\n    end\n    to open()\n        give back 1\n    end\n    export open\nend\n",
    );
    write_module(
        &dir,
        "NoExport",
        "module NoExport\n    to hidden()\n        give back 5\n    end\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "import Subset\nimport NoExport\nsay Subset.secret() + NoExport.hidden()\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle must publish what loading a module file publishes: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "12\n",
        "a module file publishes every declaration, whatever its export says"
    );
}

/// A module whose closing `end` carries a trailing comment is still closed by
/// that line, not by the first nested `end` above it. The bundle's inserted
/// `export all` has to land before the declaration's real end, or the module
/// publishes nothing.
#[test]
fn edge_bundle_export_widening_uses_the_modules_real_closing_line() {
    let dir = scratch_dir("export-trailing-comment");
    write_module(
        &dir,
        "Commented",
        "module Commented\n    to hidden()\n        give back 5\n    end\nend // the module closes here\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Commented\nsay Commented.hidden()\n").expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a commented closing line: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle did not publish the module whose closing line has a comment: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "5\n",
        "a trailing comment on the module's closing line must not hide its export"
    );
}

/// Compact source can close a nested block and the module on the same line
/// (`end end`). The inserted `export all` must go before the module's closing
/// `end`, not before the nested block's, or it lands inside the function and
/// the module publishes nothing.
#[test]
fn edge_bundle_export_widening_handles_a_shared_closing_line() {
    let dir = scratch_dir("export-shared-closing-line");
    write_module(
        &dir,
        "Compact",
        "module Compact\n    to hidden()\n        give back 5\n    end end\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Compact\nsay Compact.hidden()\n").expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a shared closing line: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle did not publish the module whose closing line also closes its body: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "5\n",
        "a module whose closing end shares a line with a nested end must still publish its members"
    );
}

/// Compact source can put the module's export and its closing `end` on the
/// same line (`export all end`). Widening the export must replace only the
/// export statement, leaving the closing `end` (and any code after it) so the
/// emitted module is still terminated.
#[test]
fn edge_bundle_export_widening_preserves_a_compact_closing_end() {
    let dir = scratch_dir("export-compact-closing-end");
    write_module(
        &dir,
        "CompactExport",
        "module CompactExport\n    to first()\n        give back 5\n    end\n    to second()\n        give back 6\n    end\n    export first end\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "import CompactExport\nsay CompactExport.first()\nsay CompactExport.second()\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on an export sharing its line with the closing end: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle did not preserve the closing end after widening the export: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "5\n6\n",
        "widening the export must keep the module terminated and publish every declaration"
    );
}

#[test]
fn edge_bundle_missing_entry_file_names_the_path() {
    let dir = scratch_dir("missing-entry");
    let missing = dir.join("does_not_exist.rb");
    let bundled = dir.join("bundle.rb");

    let built = run(&[
        "bundle",
        missing.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        !built.status.success(),
        "bundling a missing entry file must fail"
    );
    let message = stderr_of(&built);
    assert!(
        message.contains("does_not_exist.rb"),
        "the failure must name the missing entry file, got: {message}"
    );
}

#[test]
fn bundle_can_emit_runnable_bytecode() {
    let dir = scratch_dir("bytecode");
    write_module(
        &dir,
        "Greeter",
        "module Greeter\n    to greet(name)\n        give back \"Hi \" + name\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Greeter\nsay Greeter.greet(\"Redblue\")\n").expect("entry writable");

    let bundled = dir.join("bundle.rbc");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed to emit bytecode: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run_in(&dir, &["vm", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundled bytecode did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(stdout_of(&ran), "Hi Redblue\n");
}

/// The `.rbc` path compiles the same wrapper through the bytecode VM, where a
/// module body's `constant` and bare `set` names must surface exactly as they
/// do on the tree-walking path — including every target of a multiple
/// assignment and the getter members the bare bindings read.
#[test]
fn edge_bundle_bytecode_preserves_a_module_files_bare_set_and_constant_names() {
    let dir = scratch_dir("bytecode-bare-set-and-constant");
    write_module(
        &dir,
        "Values",
        "module Values\n    constant LABEL to \"data\"\n    set ANSWER to 42\n    set FIRST, SECOND to 1, 2\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "import Values\nsay ANSWER\nsay LABEL\nsay FIRST + SECOND\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rbc");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a module with bare names in bytecode: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run_in(&dir, &["vm", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundled bytecode lost the module's bare names: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "42\ndata\n3\n",
        "bytecode must bind a module's constant, set and multiple-assignment names bare"
    );
}

#[test]
fn edge_bundle_entry_declared_module_is_visible_to_a_module_file() {
    let dir = scratch_dir("entry-declared");
    write_module(
        &dir,
        "User",
        "module User\n    import Shared\n    to fetch()\n        give back Shared.value()\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "module Shared\n    to value()\n        give back 5\n    end\n    export all\nend\nimport User\nsay User.fetch()\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on an entry-declared module: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "a module file could not reach the entry's module: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "5\n",
        "the entry-declared module must be declared before the inlined file runs"
    );
}

#[test]
fn edge_bundle_module_declared_inside_a_module_file_is_importable() {
    let dir = scratch_dir("nested-declared");
    write_module(
        &dir,
        "Outer",
        "module Outer\n    module Inner\n        to value()\n            give back 9\n        end\n        export all\n    end\n    export all\nend\n",
    );
    write_module(
        &dir,
        "User",
        "module User\n    import Inner\n    to fetch()\n        give back Inner.value()\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Outer\nimport User\nsay User.fetch()\n").expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a nested module declaration: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "a nested module declaration was not importable: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "9\n",
        "a module declared inside an inlined module must be importable"
    );
}

#[test]
fn edge_bundle_bare_module_file_is_wrapped() {
    let dir = scratch_dir("bare-module");
    write_module(
        &dir,
        "Greeter",
        "to greet(name)\n    give back \"Hey \" + name\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Greeter\nsay Greeter.greet(\"Bare\")\n").expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a bare module file: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the wrapped bare module did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "Hey Bare\n",
        "a bare module file must publish its declarations"
    );
}

#[test]
fn edge_bundle_empty_module_file_is_wrapped() {
    let dir = scratch_dir("empty-module");
    write_module(&dir, "Empty", "");
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Empty\nsay \"ok\"\n").expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on an empty module file: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the empty module did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(stdout_of(&ran), "ok\n", "an empty module publishes nothing");
}

#[test]
fn edge_bundle_mixed_module_file_is_refused_cleanly() {
    let dir = scratch_dir("mixed-module");
    write_module(
        &dir,
        "Mixed",
        "module Mixed\n    to f()\n        give back 1\n    end\n    export all\nend\nset extra to 2\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Mixed\nsay Mixed.f()\n").expect("entry writable");
    let bundled = dir.join("bundle.rb");

    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        !built.status.success(),
        "a mixed module file must be refused at bundle time"
    );
    let message = stderr_of(&built);
    assert!(
        message.contains("mixes a module declaration with top-level statements"),
        "the failure must name the mixed shape, got: {message}"
    );
    assert!(
        !message.contains("panicked"),
        "a mixed module file must never panic: {message}"
    );
    assert!(
        !bundled.exists(),
        "a failed bundle must not leave an artifact behind"
    );
}

#[test]
fn edge_bundle_embedded_declaration_wins_over_a_sibling_file() {
    let dir = scratch_dir("hermetic");
    write_module(
        &dir,
        "Greeter",
        "module Greeter\n    to greet(name)\n        give back \"Hello, \" + name\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Greeter\nsay Greeter.greet(\"World\")\n").expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed: {}",
        stderr_of(&built)
    );

    // The sibling now answers differently. A self-contained bundle must keep
    // running the code it embedded rather than preferring the changed file.
    write_module(
        &dir,
        "Greeter",
        "module Greeter\n    to greet(name)\n        give back \"Sibling, \" + name\n    end\n    export all\nend\n",
    );
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle did not run beside a sibling module: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "Hello, World\n",
        "the embedded declaration must win over a same-named sibling file"
    );
}

#[test]
fn edge_bundle_empty_output_path_is_a_usage_error() {
    let dir = scratch_dir("empty-output");
    let entry = dir.join("main.rb");
    fs::write(&entry, "say \"hi\"\n").expect("entry writable");

    let built = run(&["bundle", entry.to_str().unwrap(), "--output="]);
    assert!(
        !built.status.success(),
        "an empty --output= value must be a usage error"
    );
    let message = stderr_of(&built);
    assert!(
        message.contains("needs an output file"),
        "the failure must say an output file is needed, got: {message}"
    );
}

#[test]
fn edge_bundle_entry_declaration_after_an_import_is_an_ordering_error() {
    let dir = scratch_dir("entry-declared-after");
    write_module(
        &dir,
        "User",
        "module User\n    import Greeter\n    to fetch()\n        give back Greeter.value()\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "import User\nsay User.fetch()\nmodule Greeter\n    to value()\n        give back 5\n    end\n    export all\nend\n",
    )
    .expect("entry writable");
    let bundled = dir.join("bundle.rb");

    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        !built.status.success(),
        "a module declared after the import that needs it must not be bundled as if it were already live"
    );
    let message = stderr_of(&built);
    assert!(
        message.contains("Greeter"),
        "the failure must name the module declared too late, got: {message}"
    );
    assert!(
        message.contains("declared after the import"),
        "the failure must name the ordering problem, got: {message}"
    );
    assert!(
        !message.contains("panicked"),
        "an ordering problem must never panic: {message}"
    );
    assert!(
        !bundled.exists(),
        "a failed bundle must not leave an artifact behind"
    );
}

#[test]
fn edge_bundle_nested_module_is_not_live_before_its_outer_module_runs() {
    let dir = scratch_dir("nested-declared-after");
    write_module(
        &dir,
        "Outer",
        "module Outer\n    import Helper\n    module Inner\n        to value()\n            give back 9\n        end\n        export all\n    end\n    export all\nend\n",
    );
    write_module(
        &dir,
        "Helper",
        "module Helper\n    import Inner\n    to doubled()\n        give back Inner.value() * 2\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Outer\nsay Outer.doubled()\n").expect("entry writable");
    let bundled = dir.join("bundle.rb");

    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        !built.status.success(),
        "a nested module must not be treated as live before its outer module has run"
    );
    let message = stderr_of(&built);
    assert!(
        message.contains("Inner"),
        "the failure must name the nested module reached too early, got: {message}"
    );
    assert!(
        message.contains("declared after the import"),
        "the failure must name the ordering problem, got: {message}"
    );
    assert!(
        !message.contains("panicked"),
        "an ordering problem must never panic: {message}"
    );
    assert!(
        !bundled.exists(),
        "a failed bundle must not leave an artifact behind"
    );
}

#[test]
fn edge_bundle_nested_module_declared_before_an_import_is_live_for_its_dependency() {
    let dir = scratch_dir("nested-declared-before");
    write_module(
        &dir,
        "Outer",
        "module Outer\n    module Inner\n        to value()\n            give back 9\n        end\n        export all\n    end\n    import Helper\n    to doubled()\n        give back Helper.doubled()\n    end\n    export all\nend\n",
    );
    write_module(
        &dir,
        "Helper",
        "module Helper\n    import Inner\n    to doubled()\n        give back Inner.value() * 2\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Outer\nsay Outer.doubled()\n").expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle refused a nested module declared before the import that needs it: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle with an ordered nested module did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "18\n",
        "a module declared earlier in the body must satisfy the import that follows it"
    );
}

#[test]
fn edge_bundle_module_declared_inside_a_conditional_is_importable() {
    let dir = scratch_dir("conditional-declared");
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "if 1 is 1 then\n    module Inner\n        to value()\n            give back 7\n        end\n        export all\n    end\n    import Inner\n    say Inner.value()\nend\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle refused a module declared inside a conditional: {}",
        stderr_of(&built)
    );

    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle with a conditional module did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "7\n",
        "a module declared earlier in the same conditional body must satisfy the import"
    );
}

/// A declaration in the branch that is not taken is not live, so the bundle
/// must carry the same-named file the import loads when the program runs.
#[test]
fn edge_bundle_module_declared_in_an_untaken_else_uses_the_file() {
    let dir = scratch_dir("conditional-untaken-else");
    write_module(
        &dir,
        "Inner",
        "module Inner\n    to value()\n        give back 11\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "if 1 is 1 then\n    say \"then\"\nelse\n    module Inner\n        to value()\n            give back 7\n        end\n        export all\n    end\nend\nimport Inner\nsay Inner.value()\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle refused a module declared only in an untaken else: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle with an untaken else declaration did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "then\n11\n",
        "the untaken else declaration must not replace the file the import loads"
    );
}

/// A declaration in a skipped `unless` body is not live, so the file answers
/// the import.
#[test]
fn edge_bundle_module_declared_in_a_skipped_unless_uses_the_file() {
    let dir = scratch_dir("conditional-skipped-unless");
    write_module(
        &dir,
        "Inner",
        "module Inner\n    to value()\n        give back 13\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "unless 1 is 1 then\n    module Inner\n        to value()\n            give back 7\n        end\n        export all\n    end\nend\nimport Inner\nsay Inner.value()\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle refused a module declared only in a skipped unless: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle with a skipped unless declaration did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "13\n",
        "the skipped unless declaration must not replace the file the import loads"
    );
}

/// A declaration in a loop that runs zero times is not live, so the file
/// answers the import.
#[test]
fn edge_bundle_module_declared_in_a_skipped_loop_uses_the_file() {
    let dir = scratch_dir("conditional-skipped-loop");
    write_module(
        &dir,
        "Inner",
        "module Inner\n    to value()\n        give back 17\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "repeat 0 times\n    module Inner\n        to value()\n            give back 7\n        end\n        export all\n    end\nend\nimport Inner\nsay Inner.value()\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle refused a module declared only in an unrun loop: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle with an unrun loop declaration did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "17\n",
        "the unrun loop declaration must not replace the file the import loads"
    );
}

/// A declaration in a function that is never called is not live, so the file
/// answers the import.
#[test]
fn edge_bundle_module_declared_in_an_uncalled_function_uses_the_file() {
    let dir = scratch_dir("conditional-uncalled-function");
    write_module(
        &dir,
        "Inner",
        "module Inner\n    to value()\n        give back 19\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "to make_inner()\n    module Inner\n        to value()\n            give back 7\n        end\n        export all\n    end\nend\nimport Inner\nsay Inner.value()\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle refused a module declared only in an uncalled function: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle with an uncalled function declaration did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "19\n",
        "the uncalled function declaration must not replace the file the import loads"
    );
}

/// A file emitted under a fresh name must not change which module a later
/// same-named declaration publishes: the bundle must resolve the aliases the
/// way `rb run` does, with the later declaration winning.
#[test]
fn edge_bundle_renamed_file_is_not_live_before_its_later_declaration() {
    let dir = scratch_dir("renamed-file-not-live");
    write_module(
        &dir,
        "Name",
        "module Name\n    to which()\n        give back \"file\"\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "import Name\nimport Name\nmodule Name\n    to which()\n        give back \"declared\"\n    end\n    export all\nend\nsay Name.which()\n",
    )
    .expect("entry writable");

    let original = run(&["run", entry.to_str().unwrap()]);
    assert!(
        original.status.success(),
        "the original program did not run: {}",
        stderr_of(&original)
    );

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a renamed module file: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundled program did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        stdout_of(&original),
        "bundling must preserve the later declaration winning over the file it renamed"
    );
}

/// The same module imported inside a conditional and again unconditionally is
/// emitted twice, so both declarations must sit behind the runtime guard and
/// the body must run once rather than declaring the module twice.
#[test]
fn edge_bundle_conditional_then_unconditional_import_runs_the_body_once() {
    let dir = scratch_dir("conditional-then-unconditional");
    write_module(
        &dir,
        "Counter",
        "module Counter\n    to bump(n)\n        give back n + 1\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "if 1 is 1 then\n    import Counter\nend\nimport Counter\nsay Counter.bump(41)\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a conditional then unconditional import: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the re-emitted module body did not run cleanly: {}",
        stderr_of(&ran)
    );
    assert!(
        !stderr_of(&ran).contains("already declared"),
        "the re-emission guard must suppress the second declaration: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "42\n",
        "the guarded module must still publish its function"
    );
}

/// A guarded module whose body fails partway through must not count as loaded:
/// a later import has to try again, exactly as loading the file again would.
/// If the failed attempt recorded its key first, the later import would skip a
/// module that was never declared.
#[test]
fn edge_bundle_guarded_module_that_fails_is_retried_by_a_later_import() {
    let dir = scratch_dir("guarded-failure-retry");
    let gate = dir.join("gate.txt");
    let gate = gate.display().to_string().replace('\\', "\\\\");
    write_module(
        &dir,
        "Fragile",
        &format!(
            "module Fragile\n    set content to files.read(\"{gate}\")\n    to value()\n        give back content\n    end\n    export all\nend\n"
        ),
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        format!(
            "try\n    import Fragile\ncatch error\n    say \"caught\"\nend\nfiles.write(\"{gate}\", \"ok\")\nimport Fragile\nsay Fragile.value()\n"
        ),
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a guarded module that fails on its first import: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the later import did not retry the module that failed: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "caught\nok\n",
        "a guarded module that failed must be declared by the retry"
    );
}

/// A guarded module that fails and is never retried still fails the program:
/// the guard must not swallow the failure when it stops recording the key.
#[test]
fn edge_bundle_guarded_module_failure_surfaces_when_no_later_import_retries() {
    let dir = scratch_dir("guarded-failure-surfaces");
    write_module(
        &dir,
        "Broken",
        "module Broken\n    set content to 1 / 0\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "if 1 is 1 then\n    import Broken\nend\nsay \"unreachable\"\n",
    )
    .expect("entry writable");

    let source = redblue::bundle::bundle_source(&entry).expect("the guard itself should bundle");
    let error = redblue::run_source_in(&source, &dir)
        .expect_err("a guarded module that fails must fail the program");

    assert!(
        error.to_string().contains("Division by zero"),
        "the failure must be the module body's, got: {error:?}"
    );
}

/// With no file to stand in for it, a declaration that only runs on a path the
/// bundle cannot prove is a named ordering error rather than a dropped module.
#[test]
fn edge_bundle_conditional_module_without_a_file_names_the_ordering_error() {
    let dir = scratch_dir("conditional-no-file");
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "if 1 is 2 then\n    module Inner\n        to value()\n            give back 7\n        end\n        export all\n    end\nend\nimport Inner\nsay Inner.value()\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        !built.status.success(),
        "a conditional module with no file cannot be bundled as if it ran"
    );
    let message = stderr_of(&built);
    assert!(
        message.contains("Inner"),
        "the failure must name the conditional module, got: {message}"
    );
    assert!(
        message.contains("declared after the import"),
        "the failure must name the ordering problem, got: {message}"
    );
    assert!(
        !bundled.exists(),
        "a failed bundle must not leave an artifact behind"
    );
}

/// A declaration in the branch that runs owns its name at run time, so a later
/// same-named import must use the declaration rather than loading the sibling
/// file. The bundle cannot know the branch ran, so its file emission has to be
/// guarded by the declaration the branch recorded.
#[test]
fn edge_bundle_module_declared_in_a_taken_branch_wins_over_the_file() {
    let dir = scratch_dir("conditional-taken-declaration");
    write_module(
        &dir,
        "Inner",
        "module Inner\n    to value()\n        give back 11\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "if 1 is 1 then\n    module Inner\n        to value()\n            give back 7\n        end\n        export all\n    end\nend\nimport Inner\nsay Inner.value()\n",
    )
    .expect("entry writable");

    let original = run(&["run", entry.to_str().unwrap()]);
    assert!(
        original.status.success(),
        "the original program did not run: {}",
        stderr_of(&original)
    );

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a taken conditional declaration: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle with a taken conditional declaration did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        stdout_of(&original),
        "a declaration that ran in the branch must win over the file the import names"
    );
}

/// A nested declaration inside a conditionally imported file runs only when the
/// file does, so it must not count as definitely live. If the branch ran, the
/// nested declaration wins later; if it did not, the later file answers.
#[test]
fn edge_bundle_nested_declaration_in_a_taken_conditional_file_wins_over_the_file() {
    let dir = scratch_dir("conditional-file-nested-declaration");
    write_module(
        &dir,
        "Outer",
        "module Outer\n    module Inner\n        to value()\n            give back 7\n        end\n        export all\n    end\n    export all\nend\n",
    );
    write_module(
        &dir,
        "Inner",
        "module Inner\n    to value()\n        give back 11\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "if 1 is 1 then\n    import Outer\nend\nimport Inner\nsay Inner.value()\n",
    )
    .expect("entry writable");

    let original = run(&["run", entry.to_str().unwrap()]);
    assert!(
        original.status.success(),
        "the original program did not run: {}",
        stderr_of(&original)
    );

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a nested declaration in a conditional file: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle with a nested conditional declaration did not run: {}",
        stderr_of(&ran)
    );
    assert!(
        !stderr_of(&ran).contains("already declared"),
        "the later file emission must be guarded by the nested declaration: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "7\n",
        "a nested declaration in the file the branch imported must win over the later same-named file"
    );
}

/// The guard list the bundle injects must not overwrite a name the program
/// already uses, even when the program binds the obvious identifier.
#[test]
fn edge_bundle_guard_sentinel_does_not_clobber_a_program_binding() {
    let dir = scratch_dir("guard-sentinel");
    write_module(
        &dir,
        "Counter",
        "module Counter\n    to bump(n)\n        give back n + 1\n    end\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(
        &entry,
        "set __rb_bundle_loaded_modules to \"mine\"\nif 1 is 1 then\n    import Counter\nend\nimport Counter\nsay __rb_bundle_loaded_modules\nsay Counter.bump(41)\n",
    )
    .expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a program using the guard identifier: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle clobbered the program's guard-named binding: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "mine\n42\n",
        "the bundle prologue must use an unused sentinel rather than the program's name"
    );
}

/// A real carriage return inside a string literal is part of the value, so
/// rewriting source line by line must not turn it into a newline.
#[test]
fn edge_bundle_preserves_a_carriage_return_inside_a_string_literal() {
    let dir = scratch_dir("carriage-return-literal");
    let entry = dir.join("main.rb");
    fs::write(&entry, "say \"before\rafter\"\n").expect("entry writable");

    let original = run(&["run", entry.to_str().unwrap()]);
    assert!(
        original.status.success(),
        "the original program did not run: {}",
        stderr_of(&original)
    );
    assert!(
        stdout_of(&original).contains('\r'),
        "the original program must keep the carriage return: {:?}",
        stdout_of(&original)
    );

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a carriage return in a literal: {}",
        stderr_of(&built)
    );

    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundled program did not run: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        stdout_of(&original),
        "a carriage return inside a literal must survive bundling"
    );
}

/// A module's bare `set` name may itself look like the bundle's generated
/// getter. The getter must step aside so the real value is still read and the
/// module does not shadow the member it is meant to expose.
#[test]
fn edge_bundle_bare_set_name_that_looks_like_a_getter_is_preserved() {
    let dir = scratch_dir("bare-getter-collision");
    write_module(
        &dir,
        "Collide",
        "module Collide\n    set __rb_bundle_value_0 to 7\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Collide\nsay __rb_bundle_value_0\n").expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed when a set name looked like its getter: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle lost the value whose name looked like a getter: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "7\n",
        "a getter name collision must not shadow the module's set value"
    );
}

/// A module's multiple assignment binds every target bare when the file is
/// loaded, so the bundle has to publish every target, not just the first.
#[test]
fn edge_bundle_preserves_every_bare_multiple_assignment_target() {
    let dir = scratch_dir("bare-multiple-targets");
    write_module(
        &dir,
        "Pair",
        "module Pair\n    set LEFT, RIGHT, THIRD to 3, 4, 5\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Pair\nsay LEFT\nsay RIGHT\nsay THIRD\n").expect("entry writable");

    let bundled = dir.join("bundle.rb");
    let built = run(&[
        "bundle",
        entry.to_str().unwrap(),
        "-o",
        bundled.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "rb bundle failed on a multiple assignment: {}",
        stderr_of(&built)
    );

    fs::remove_dir_all(dir.join("modules")).expect("the sibling modules are removed");
    let ran = run(&["run", bundled.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "the bundle did not bound every multiple-assignment target: {}",
        stderr_of(&ran)
    );
    assert_eq!(
        stdout_of(&ran),
        "3\n4\n5\n",
        "every target of a module's multiple assignment must stay bound bare"
    );
}

/// A missing module reached through another module is still a named dependency
/// error, and it is reported before any artifact is written.
#[test]
fn edge_bundle_transitive_missing_module_is_an_error() {
    let dir = scratch_dir("transitive-missing");
    write_module(
        &dir,
        "Outer",
        "module Outer\n    import Missing\n    export all\nend\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Outer\n").expect("entry writable");

    let result = redblue::bundle::bundle_source(&entry);

    assert!(
        result.is_err(),
        "a transitively missing module must be an error"
    );
    let message = result.unwrap_err();
    assert!(
        message.contains("Cannot find module 'Missing'"),
        "the failure must name the transitive dependency, got: {message}"
    );
}

/// A module whose manifest declares capabilities must not be folded into a
/// bundle, because an inline `module ... end` declaration carries no manifest
/// and would silently run with ambient authority.
#[test]
fn edge_bundle_refuses_a_module_whose_manifest_declares_capabilities() {
    let dir = scratch_dir("capabilities-manifest");
    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Greeter =1.0.0\n",
    );
    write(
        &dir.join("modules/Greeter/1.0.0/Greeter.rb"),
        "module Greeter\n    to greet()\n        give back \"hi\"\n    end\n    export all\nend\n",
    );
    write(
        &dir.join("modules/Greeter/1.0.0/redblue.manifest"),
        "name Greeter\nversion 1.0.0\ncapabilities none\n",
    );
    let entry = dir.join("main.rb");
    fs::write(&entry, "import Greeter\nsay Greeter.greet()\n").expect("entry writable");
    let bundled = dir.join("bundle.rb");
    let built = run_in(
        &dir,
        &[
            "bundle",
            entry.to_str().unwrap(),
            "-o",
            bundled.to_str().unwrap(),
        ],
    );
    assert!(
        !built.status.success(),
        "bundling a capability-restricted module must be refused"
    );
    let err = stderr_of(&built);
    assert!(
        err.contains("Cannot bundle module 'Greeter'")
            && err.contains("capabilities")
            && err.contains("none"),
        "the bundle refusal must name the module and its declared capabilities, got:\n{err}"
    );
    assert!(
        !bundled.exists(),
        "a refused bundle must not leave an artifact behind"
    );
}
