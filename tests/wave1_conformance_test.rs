//! Wave 1 ecosystem readiness, exercised the way a package author runs it.
//!
//! A Wave 1 package is not one feature: it is a `rb.toml` manifest read with
//! `toml.parse`, a record enumerated with `keys`/`values`, text cut with
//! `text.slice`, and a module reached through `import ... as ...`. Each is
//! tested on its own elsewhere; this suite pins them *together* and proves both
//! engines (`rb run` and `rb vm`) accept the same package and print the same
//! answer. It also checks the CLI can discover the feature set it claims.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use redblue::cli::wave1_features;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_rb")
}

fn crate_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// A throwaway package rooted under `target/tmp`. The path is inside the
/// checkout so no test writes outside the project; the label keeps the
/// per-test trees apart so parallel tests cannot race on one directory.
struct Package {
    dir: PathBuf,
}

impl Package {
    fn new(label: &str) -> Package {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("wave1-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("modules")).expect("the package tree should be creatable");
        Package { dir }
    }

    fn write(&self, name: &str, contents: &str) {
        let path = self.dir.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("the program's directory should be creatable");
        }
        fs::write(&path, contents).expect("the package file should be writable");
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(binary())
            .args(args)
            .current_dir(&self.dir)
            .env_remove("NO_COLOR")
            .env_remove("REDBLUE_COLOR")
            .output()
            .expect("the rb binary should start")
    }

    fn stdout_of(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "`rb {}` should succeed, stderr:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("stdout should be UTF-8")
    }

    /// `Ok(())` when the command succeeds, `Err(stderr)` when it fails. A
    /// refusal test asserts on the `Err` arm so a clean failure is the subject
    /// of the test, not an accident of an ignored exit status.
    fn refusal_of(&self, args: &[&str]) -> Result<(), String> {
        let output = self.run(args);
        if output.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }
}

const MANIFEST: &str = r#"name = "wave-probe"
version = "1.0.0"
features = ["records", "text"]
"#;

const LIBRARY: &str = r#"module WaveLib
    to greet(name)
        give back "hello " + name
    end

    export all
end
"#;

/// A program manifest that pins one exact version of `WaveLib`. The two
/// published versions greet differently, so an import that ignored the pin
/// would answer with the other greeting and be visible in the output.
const PINNED_MANIFEST: &str = r#"name waveprobe
version 1.0.0
dependency WaveLib =1.0.0
"#;

const PINNED_LIBRARY_V1: &str = r#"module WaveLib
    to greet(name)
        give back "pinned " + name
    end

    export all
end
"#;

const PINNED_LIBRARY_V2: &str = r#"module WaveLib
    to greet(name)
        give back "newest " + name
    end

    export all
end
"#;

const MAIN: &str = r#"import WaveLib as W
import text
set package to toml.parse(files.read("rb.toml"))
set names to keys(package)
say text.slice(package.name, 0, 4)
say join(names, ",")
say W.greet("wave")
"#;

/// The manifest fields, in the order `rb.toml` writes them, after `keys` has
/// enumerated the parsed record.
const EXPECTED: &str = "wave\nname,version,features\nhello wave\n";

#[test]
fn wave1_cli_discovers_version_and_features() {
    let package = Package::new("cli");

    let version = package.stdout_of(&["version"]);
    assert!(
        version.contains(&format!("Redblue v{}", crate_version())),
        "`rb version` must name the crate version:\n{version}"
    );

    let features = package.stdout_of(&["features"]);
    let advertised: Vec<&str> = features.lines().map(str::trim).collect();
    assert_eq!(
        advertised,
        wave1_features(),
        "`rb features` must advertise exactly the capabilities `wave1_features()` declares, got:\n{features}"
    );
}

/// The headline claim: one package using the manifest, record enumeration,
/// text slicing and an aliased module import runs through `rb run` and `rb vm`
/// and both print the same answer.
#[test]
fn wave1_package_runs_identically_on_both_engines() {
    let package = Package::new("headline");
    package.write("rb.toml", MANIFEST);
    package.write("modules/WaveLib.rb", LIBRARY);
    package.write("main.rb", MAIN);

    let run = package.stdout_of(&["run", "main.rb"]);
    package.stdout_of(&["compile", "main.rb", "-o", "main.rbc"]);
    let vm = package.stdout_of(&["vm", "main.rbc"]);

    assert_eq!(
        run, vm,
        "`rb run` and `rb vm` must print the same package output"
    );
    assert_eq!(run, EXPECTED, "the package output drifted from the fixture");
}

/// The `manifest` capability is not `toml.parse` reading `rb.toml`: it is a
/// `redblue.manifest` that pins a version, and the import opening the file that
/// version names under `modules/<name>/<version>/`.
///
/// Both versions are published and the newer one greets differently, so a loader
/// that ignored the pin would answer with `newest` and fail this test. The
/// lockfile is checked too: it must record the pinned file, not the newest one.
#[test]
fn edge_manifest_pin_selects_the_imported_version_on_both_engines() {
    let package = Package::new("pinned");
    package.write("redblue.manifest", PINNED_MANIFEST);
    package.write("modules/WaveLib/1.0.0/WaveLib.rb", PINNED_LIBRARY_V1);
    package.write("modules/WaveLib/2.0.0/WaveLib.rb", PINNED_LIBRARY_V2);
    package.write("main.rb", "import WaveLib as W\nsay W.greet(\"wave\")\n");

    let run = package.stdout_of(&["run", "main.rb"]);
    package.stdout_of(&["compile", "main.rb", "-o", "main.rbc"]);
    let vm = package.stdout_of(&["vm", "main.rbc"]);

    assert_eq!(
        run, "pinned wave\n",
        "the manifest pin, not the newest published version, must answer the import"
    );
    assert_eq!(run, vm, "the engines disagree about the pinned version");

    let lockfile = fs::read_to_string(package.dir.join("redblue.lock"))
        .expect("resolving the manifest writes redblue.lock beside it");
    assert!(
        lockfile.contains("module WaveLib 1.0.0 modules/WaveLib/1.0.0/WaveLib.rb"),
        "the lockfile must record the pinned file, got:\n{lockfile}"
    );
    assert!(
        !lockfile.contains("2.0.0"),
        "the lockfile must not record the version the manifest did not pin, got:\n{lockfile}"
    );
}

/// An alias names the module and the module's own name keeps working. Both
/// engines answer through both spellings.
#[test]
fn edge_module_alias_resolution_on_both_engines() {
    let package = Package::new("alias");
    package.write("modules/WaveLib.rb", LIBRARY);
    package.write(
        "alias.rb",
        r#"import WaveLib as Alias
say Alias.greet("moon")
import WaveLib
say WaveLib.greet("sun")
"#,
    );

    let run = package.stdout_of(&["run", "alias.rb"]);
    package.stdout_of(&["compile", "alias.rb", "-o", "alias.rbc"]);
    let vm = package.stdout_of(&["vm", "alias.rbc"]);

    assert_eq!(run, vm, "the engines disagree about alias resolution");
    assert_eq!(run, "hello moon\nhello sun\n");
}

/// `keys` and `values` enumerate a parsed `rb.toml` in the order it writes its
/// fields, on both engines, including the empty manifest.
#[test]
fn edge_record_keys_values_iteration_order_on_both_engines() {
    let package = Package::new("records");
    package.write(
        "records.rb",
        r#"set empty to toml.parse("")
say join(keys(empty), ",")
say length(values(empty))
set package to toml.parse(files.read("rb.toml"))
say join(keys(package), ",")
say join(values(package), "|")
"#,
    );
    package.write("rb.toml", MANIFEST);

    let run = package.stdout_of(&["run", "records.rb"]);
    package.stdout_of(&["compile", "records.rb", "-o", "records.rbc"]);
    let vm = package.stdout_of(&["vm", "records.rbc"]);

    assert_eq!(run, vm, "the engines disagree about record enumeration");
    assert_eq!(
        run,
        "\n0\nname,version,features\nwave-probe|1.0.0|[records, text]\n"
    );
}

/// A missing module is a clean, named error on both engines, never a panic and
/// never a silent success.
#[test]
fn edge_missing_module_is_a_clean_error_on_both_engines() {
    let package = Package::new("missing");
    package.write(
        "missing.rb",
        "import NoSuchWaveModule\nsay \"unreachable\"\n",
    );

    let run_refusal = package.refusal_of(&["run", "missing.rb"]);
    assert!(
        run_refusal.is_err(),
        "`rb run` must refuse a missing module"
    );
    let run_err = run_refusal.expect_err("the tree-walker should have failed");
    assert!(
        run_err.contains("Cannot find module 'NoSuchWaveModule'"),
        "the tree-walker must name the missing module, got:\n{run_err}"
    );
    assert!(
        !run_err.contains("panicked"),
        "a missing module must not panic, got:\n{run_err}"
    );

    package.stdout_of(&["compile", "missing.rb", "-o", "missing.rbc"]);
    let vm_refusal = package.refusal_of(&["vm", "missing.rbc"]);
    assert!(vm_refusal.is_err(), "`rb vm` must refuse a missing module");
    let vm_err = vm_refusal.expect_err("the bytecode VM should have failed");
    assert!(
        vm_err.contains("Cannot find module 'NoSuchWaveModule'"),
        "the bytecode VM must name the missing module, got:\n{vm_err}"
    );
    assert!(
        !vm_err.contains("panicked"),
        "a missing module must not panic, got:\n{vm_err}"
    );
}

/// The boundary rows the fixture reaches: a zero-length slice, the full slice,
/// and a start at the last character. Both engines agree.
#[test]
fn edge_text_slice_boundaries_on_both_engines() {
    let package = Package::new("slice");
    package.write(
        "slice.rb",
        r#"set name to "wave"
say "[" + text.slice(name, 0, 0) + "]"
say text.slice(name, 0, length(name))
say text.slice(name, length(name) - 1, 1)
"#,
    );

    let run = package.stdout_of(&["run", "slice.rb"]);
    package.stdout_of(&["compile", "slice.rb", "-o", "slice.rbc"]);
    let vm = package.stdout_of(&["vm", "slice.rbc"]);

    assert_eq!(run, vm, "the engines disagree about text slicing");
    assert_eq!(run, "[]\nwave\ne\n");
}
