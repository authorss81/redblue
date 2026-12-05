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
