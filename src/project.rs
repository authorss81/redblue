//! Projects: `rb new`, walk-up root discovery, and a project's own tests.
//!
//! A Redblue program is a file; a Redblue *project* is a directory carrying a
//! `redblue.manifest` (the schema phase-044 owns), an entry point under `src/`,
//! and its tests under `tests/`. This module is the three things that turn one
//! into the other: [`create_project`] writes the layout, [`find_project_root`]
//! finds it from anywhere inside it, and [`check_manifest`] refuses a manifest
//! that does not parse before a command acts on the project.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::error::{Error, Result};
use crate::manifest::{is_module_name, Manifest, LANGUAGE_VERSION, MANIFEST_FILE};
use crate::value::{Value, ValueKind};

/// The directory holding a project's entry point.
pub const SOURCE_DIR: &str = "src";

/// The directory holding a project's tests.
pub const TESTS_DIR: &str = "tests";

/// The entry point `rb new` writes.
pub const ENTRY_FILE: &str = "src/main.rb";

/// The test file `rb new` writes.
pub const TEST_FILE: &str = "tests/main_test.rb";

/// The version `rb new` gives a fresh project.
pub const DEFAULT_VERSION: &str = "0.1.0";

/// The root of the project containing `start`, or `None` when there is none.
///
/// A project root is the nearest directory at or above `start` holding a
/// `redblue.manifest` entry. The walk follows every ancestor to the filesystem
/// root, so a directory nested inside a project finds that project. A directory
/// is outside every project only when neither it nor any ancestor is a project
/// root; then the answer is `None`.
///
/// Discovery stops at any manifest entry even when it is a symlink or a
/// directory: walking past it would silently run an ancestor project's suite
/// instead, so [`check_manifest`] is left to refuse an unusable one. A package
/// marker (`rb.toml` / `package.json`) does not by itself make a project root
/// here: package lifecycle commands and the `rb update` switch require the
/// manifest this function names. Test-root discovery uses [`find_test_root`],
/// which also recognizes a package layout.
///
/// `start` may be a directory or a file; a relative `start` is resolved against
/// the working directory and the path is canonicalised (or lexically cleaned
/// when it does not exist), so `..` components walk toward the parent rather
/// than being treated as a child.
pub fn find_project_root(start: &Path) -> Option<PathBuf> {
    walk_up(start, has_manifest)
}

/// The root a test file belongs to.
///
/// Test-file root discovery recognizes the nearest `redblue.manifest` or the
/// nearest Redblue package or application root: a directory carrying a regular
/// `rb.toml` with a top-level `[package]` or `[app]` table beside a `src/` or
/// `tests/` directory, or a regular `package.json` beside a `src/` or `tests/`
/// directory holding Redblue `.rbl`/`.redblue` source. Packages and applications
/// published by the registry carry that marker beside `src/` and `tests/`
/// instead of `redblue.manifest`; walking past the root to an enclosing
/// checkout's manifest would make the test's `import <name>` look under
/// `tests/`. A manifest at the same directory still takes precedence and is
/// validated by [`check_project_root`].
pub fn find_test_root(start: &Path) -> Option<PathBuf> {
    walk_up(start, has_test_root_marker)
}

/// Walks from `start` (or its containing directory for a file) upward until
/// `is_root` accepts a directory.
///
/// `start` may be relative to the working directory; the path is canonicalised
/// when it exists and lexically cleaned otherwise, so `..` walks toward the
/// parent rather than being treated as a child name.
fn walk_up(start: &Path, is_root: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let absolute = if start.is_absolute() {
        start.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(start)
    };
    let start = fs::canonicalize(&absolute).unwrap_or_else(|_| clean_path(&absolute));
    let mut current = if start.is_file() {
        start.parent()?.to_path_buf()
    } else {
        start
    };
    loop {
        if is_root(&current) {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

/// Whether `dir` holds an entry named like a manifest.
///
/// Discovery must not decide whether that entry is usable: a symlink or a
/// directory named `redblue.manifest` is still the nearest project marker, and
/// walking past it would silently run an *ancestor* project's suite. Stop here
/// and let [`check_manifest`] classify the entry and refuse it with a message
/// naming the manifest.
fn has_manifest(dir: &Path) -> bool {
    match fs::symlink_metadata(dir.join(MANIFEST_FILE)) {
        Ok(_) => true,
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

/// Whether `dir` is either a manifest project or a package-layout root, the
/// marker rule [`find_test_root`] applies.
fn has_test_root_marker(dir: &Path) -> bool {
    has_manifest(dir) || has_package_marker(dir)
}

/// Whether `dir` carries a registry package marker beside a plausible Redblue
/// package layout (`src/` or `tests/`) and the marker itself identifies a
/// Redblue package.
///
/// A regular `rb.toml` carrying a top-level `[package]` or `[app]` table is an
/// explicit Redblue package or application descriptor, so it qualifies over the
/// `src/`/`tests/` layout regardless of the source extension — legacy `.rb`
/// modules are valid Redblue source (the package publishing path itself expects
/// `src/<name>.rb`).
///
/// A bare `package.json` in an unrelated directory — a JavaScript or
/// TypeScript project with its own `src/`, say — is not a Redblue package and
/// must not become the root for a test file on its way up to an enclosing
/// `redblue.manifest`. Because `package.json` is ambiguous, it additionally
/// requires a `src/` or `tests/` directory holding a `.rbl`/`.redblue` source
/// module; bare `.rb` is deliberately not counted there because it is also
/// Ruby's extension. The marker must also resolve to a regular file: a
/// directory, dangling symlink or unreadable entry named `rb.toml`/
/// `package.json` is not a package descriptor and must not make the directory a
/// valid package root.
fn has_package_marker(dir: &Path) -> bool {
    if !has_package_layout(dir) {
        return false;
    }
    has_redblue_toml_marker(&dir.join("rb.toml"))
        || (is_regular_file(&dir.join("package.json")) && has_redblue_source_module(dir))
}

/// Whether `dir` has the package layout every marker form requires: a `src/`
/// or `tests/` directory.
fn has_package_layout(dir: &Path) -> bool {
    dir.join(SOURCE_DIR).is_dir() || dir.join(TESTS_DIR).is_dir()
}

/// Whether `path` is a regular file whose `rb.toml` parses as TOML and carries
/// a top-level `[package]` or `[app]` table, the schema a Redblue package or
/// application descriptor uses.
fn has_redblue_toml_marker(path: &Path) -> bool {
    if !is_regular_file(path) {
        return false;
    }
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(document) = crate::formats::toml_parse(&text) else {
        return false;
    };
    match document.kind() {
        ValueKind::Record(fields) => ["package", "app"].iter().any(|key| {
            matches!(
                fields.get(*key).map(Value::kind),
                Some(ValueKind::Record(_))
            )
        }),
        _ => false,
    }
}

/// Whether `path` resolves to a regular file.
fn is_regular_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

/// How deep [`has_redblue_source_module`] descends before giving up.
const MAX_PACKAGE_SCAN_DEPTH: usize = 64;

/// How many filesystem entries [`has_redblue_source_module`] inspects before
/// giving up.
const MAX_PACKAGE_SCAN_ENTRIES: usize = 100_000;

/// Whether `dir` holds a Redblue source module (`.rbl` or `.redblue`) under
/// its `src/` or `tests/` directory.
///
/// Bare `.rb` is deliberately not counted here: it is also Ruby's extension,
/// so a `package.json` beside Ruby sources must not turn an unrelated
/// directory into a Redblue package root.
///
/// The walk uses an explicit worklist bounded by both a depth and an entry
/// budget, and never descends through a symlinked directory, so an untrusted
/// tree cannot overflow the stack or make discovery hang. A symlink to a
/// regular `.rbl`/`.redblue` file is still recognized.
fn has_redblue_source_module(dir: &Path) -> bool {
    let mut stack: Vec<(PathBuf, usize)> = [SOURCE_DIR, TESTS_DIR]
        .into_iter()
        .map(|name| (dir.join(name), 0))
        .filter(|(path, _)| path.is_dir())
        .collect();
    let mut visited = 0usize;
    while let Some((current, depth)) = stack.pop() {
        if depth > MAX_PACKAGE_SCAN_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_PACKAGE_SCAN_ENTRIES {
                return false;
            }
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            let file_type = metadata.file_type();
            if file_type.is_dir() {
                stack.push((path, depth + 1));
            } else if file_type.is_symlink() {
                let Ok(target) = fs::metadata(&path) else {
                    continue;
                };
                if target.is_file() && is_redblue_source_path(&path) {
                    return true;
                }
            } else if file_type.is_file() && is_redblue_source_path(&path) {
                return true;
            }
        }
    }
    false
}

/// Whether `path` names a Redblue source module by extension.
fn is_redblue_source_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("rbl" | "redblue")
    )
}

/// Removes `.` and resolves `..` in `path` without touching the filesystem.
///
/// [`find_project_root`] prefers [`fs::canonicalize`]; this is the fallback for
/// a path that does not exist yet, where `PathBuf::pop` would otherwise remove
/// `..` as if it were a child directory name.
fn clean_path(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => clean.push(prefix.as_os_str()),
            Component::RootDir => clean.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !clean.pop() && !path.is_absolute() {
                    clean.push("..");
                }
            }
            Component::Normal(part) => clean.push(part),
        }
    }
    clean
}

/// Creates a project named `name` under `parent` and returns its root.
///
/// The name is the directory and the manifest's `name`, so it must be an
/// identifier the manifest accepts: a name carrying a path separator would
/// create a directory somewhere other than `parent`, which is never what
/// `rb new` was asked for.
///
/// An existing directory is refused when it already holds anything. Writing
/// into occupied ground would either overwrite a file the user owns or merge a
/// second project into a directory that is not empty, and neither is something
/// a scaffold should do silently. An existing *empty* directory is accepted: it
/// is not occupied ground.
///
/// A symbolic link in the project's place is always refused, even when it
/// points at an empty directory or at nothing at all. Following it would write
/// the scaffold somewhere other than `parent`, which is the same escape a path
/// separator would allow and is never what `rb new` was asked for.
///
/// The manifest states the range of language versions the scaffold targets —
/// the version of Redblue running `rb new` — rather than leaving the language
/// out. The package's own `version` stays a separate number: it names a release
/// of this package, while `language` names the Redblue releases that can run
/// it. A fresh package therefore says what it needs in the place the resolver
/// reads, instead of encoding the language in its version or in a comment.
pub fn create_project(parent: &Path, name: &str) -> Result<PathBuf> {
    check_project_name(name)?;

    let root = parent.join(name);
    let root_metadata = match fs::symlink_metadata(&root) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => {
            return Err(Error::Io(format!(
                "Cannot inspect '{}': {}",
                root.display(),
                error
            )))
        }
    };
    let root_existed = root_metadata.is_some();
    if let Some(metadata) = root_metadata {
        if metadata.file_type().is_symlink() {
            return Err(Error::Io(format!(
                "Cannot create project '{}': {} already exists and is a symbolic link",
                name,
                root.display()
            )));
        }
        if !metadata.is_dir() {
            return Err(Error::Io(format!(
                "Cannot create project '{}': {} already exists and is not a directory",
                name,
                root.display()
            )));
        }
        let mut entries = fs::read_dir(&root)
            .map_err(|error| Error::Io(format!("Cannot read '{}': {}", root.display(), error)))?;
        if entries.next().is_some() {
            return Err(Error::Io(format!(
                "Cannot create project '{}': {} already exists and is not empty",
                name,
                root.display()
            )));
        }
    }

    let source = root.join(SOURCE_DIR);
    let tests = root.join(TESTS_DIR);

    let result = (|| -> Result<()> {
        fs::create_dir_all(&source).map_err(|error| {
            Error::Io(format!("Cannot create '{}': {}", source.display(), error))
        })?;
        fs::create_dir_all(&tests).map_err(|error| {
            Error::Io(format!("Cannot create '{}': {}", tests.display(), error))
        })?;

        // The manifest is written last: a discovery walk finds a project by its
        // manifest, so a half-written layout must not become one.
        write(
            &root.join(ENTRY_FILE),
            &format!("say \"Hello from {name}\"\n"),
        )?;
        write(
            &root.join(TEST_FILE),
            &format!("test \"{name}\"\n    expect 1 + 1 to be 2\nend\n"),
        )?;
        write(
            &root.join(MANIFEST_FILE),
            &format!(
                "name {name}\nversion {DEFAULT_VERSION}\nlanguage {LANGUAGE_VERSION} to {LANGUAGE_VERSION}\n"
            ),
        )?;

        Ok(())
    })();

    if let Err(error) = result {
        // A failed write must not leave a partial layout behind. The next
        // `rb new` refuses a non-empty directory, so leftover `src/` or
        // `tests/` would turn a transient failure into a permanent one.
        cleanup_scaffold(&root, root_existed);
        return Err(error);
    }

    Ok(root)
}

/// Removes what [`create_project`] wrote before a failure.
///
/// When the project directory already existed (and was empty), only the entries
/// this call created are removed, leaving the caller's empty directory in place
/// so a retry is accepted. When this call created the directory too, removing it
/// whole is what makes the retry possible.
fn cleanup_scaffold(root: &Path, root_existed: bool) {
    if root_existed {
        let _ = fs::remove_file(root.join(MANIFEST_FILE));
        let _ = fs::remove_dir_all(root.join(SOURCE_DIR));
        let _ = fs::remove_dir_all(root.join(TESTS_DIR));
    } else {
        let _ = fs::remove_dir_all(root);
    }
}

/// Parses the manifest of the project in `root`, naming the file and line when
/// it does not parse.
///
/// Discovery only proves the file is there. A command about to run a project's
/// tests has to know the project is one it can read, and the manifest's own
/// parser is the single authority on that schema. A directory with no manifest
/// is refused too: it is not a project, so treating it as one would be a silent
/// success for a caller that never checked for the file.
pub fn check_manifest(root: &Path) -> Result<()> {
    let path = root.join(MANIFEST_FILE);
    // Discovery stops at any entry named like a manifest, including a link or
    // a directory, so this is where it is classified. A caller can also reach
    // this function with a root of its own. Inspect the entry itself rather
    // than letting `read_to_string` follow a link out of the project.
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| Error::Io(format!("Cannot inspect '{}': {}", path.display(), error)))?;
    if metadata.file_type().is_symlink() {
        return Err(Error::Io(format!(
            "Cannot read '{}': it is a symbolic link, not a regular file",
            path.display()
        )));
    }
    if !metadata.file_type().is_file() {
        return Err(Error::Io(format!(
            "Cannot read '{}': it is not a regular file",
            path.display()
        )));
    }
    let text = fs::read_to_string(&path)
        .map_err(|error| Error::Io(format!("Cannot read '{}': {}", path.display(), error)))?;
    Manifest::parse(&text, &path.display().to_string()).map(|_| ())
}

/// Validates a root returned by [`find_project_root`] or [`find_test_root`].
///
/// A directory holding a `redblue.manifest` has that manifest parsed and
/// refused if unusable, exactly as [`check_manifest`] does; a same-directory
/// manifest takes precedence over a package marker. A package root carrying
/// only a valid `rb.toml`/`package.json` Redblue marker beside `src/`/`tests/`
/// has no Redblue manifest to parse, so the layout, marker-schema and
/// regular-file guards in discovery are its validation.
pub fn check_project_root(root: &Path) -> Result<()> {
    if has_manifest(root) || !has_package_marker(root) {
        check_manifest(root)
    } else {
        Ok(())
    }
}

/// The `tests/` directory of the project in `root`.
pub fn tests_dir(root: &Path) -> PathBuf {
    root.join(TESTS_DIR)
}

/// Refuses a name that is not a manifest module name.
fn check_project_name(name: &str) -> Result<()> {
    if is_module_name(name) {
        return Ok(());
    }
    Err(Error::Runtime(
        format!(
            "'{name}' is not a project name: a project name starts with a letter or an \
             underscore and holds only letters, digits and underscores, with no path \
             separator"
        ),
        crate::error::Span::unknown(),
    ))
}

fn write(path: &Path, contents: &str) -> Result<()> {
    fs::write(path, contents)
        .map_err(|error| Error::Io(format!("Cannot write '{}': {}", path.display(), error)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp/project-cleanup-test")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("cleanup scratch dir should be creatable");
        dir
    }

    /// A failure after this call created the project directory must remove the
    /// whole partial layout, so a retry does not find it occupying the name.
    #[test]
    fn cleanup_scaffold_removes_a_root_created_by_the_failed_attempt() {
        let parent = scratch("created-root");
        let root = parent.join("hello");
        fs::create_dir_all(root.join(SOURCE_DIR)).expect("fixture src");
        fs::create_dir_all(root.join(TESTS_DIR)).expect("fixture tests");
        fs::write(root.join(SOURCE_DIR).join("main.rb"), "partial").expect("fixture entry");
        fs::write(root.join(MANIFEST_FILE), "partial").expect("fixture manifest");

        cleanup_scaffold(&root, false);

        assert!(
            !root.exists(),
            "a project directory created by the failed scaffold must be removed: {}",
            root.display()
        );
    }

    /// A pre-existing empty directory must survive cleanup and be left empty,
    /// which is what lets the caller retry the scaffold in the same place.
    #[test]
    fn cleanup_scaffold_leaves_a_pre_existing_directory_empty() {
        let parent = scratch("existing-root");
        let root = parent.join("hello");
        fs::create_dir_all(&root).expect("fixture root");
        fs::create_dir_all(root.join(SOURCE_DIR)).expect("fixture src");
        fs::create_dir_all(root.join(TESTS_DIR)).expect("fixture tests");
        fs::write(root.join(SOURCE_DIR).join("main.rb"), "partial").expect("fixture entry");
        fs::write(root.join(MANIFEST_FILE), "partial").expect("fixture manifest");

        cleanup_scaffold(&root, true);

        assert!(
            root.is_dir(),
            "the pre-existing directory must not be removed: {}",
            root.display()
        );
        assert_eq!(
            fs::read_dir(&root).expect("fixture root").count(),
            0,
            "cleanup must remove every entry the failed scaffold wrote"
        );
    }
}
