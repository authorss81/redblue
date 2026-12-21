//! The package lifecycle CLI: `rb install`, `rb add`, `rb remove`,
//! `rb update`, `rb search`, `rb tree`, `rb publish`, and their `rb pkg`
//! aliases.
//!
//! These commands sit on top of the manifest schema, resolver, and lockfile in
//! [`crate::manifest`]. They mutate `redblue.manifest` and `redblue.lock`
//! deterministically, hydrate the local `modules/` tree and content-addressed
//! cache from a local registry directory, and return a named error on every
//! failure instead of falling through to the usage banner.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::manifest::{
    self, is_module_name, Dependency, DirRegistry, LockedModule, Manifest, Registry, Requirement,
    Resolution, Version, LOCKFILE, MANIFEST_FILE,
};

/// The package subcommands accepted directly after `rb` and after `rb pkg`.
pub const COMMANDS: &[&str] = &[
    "install", "add", "remove", "update", "search", "tree", "publish",
];

/// Whether `command` is one of the package subcommands.
pub fn is_command(command: &str) -> bool {
    COMMANDS.contains(&command)
}

/// The help text for the package subcommands, also included in `rb --help`.
pub fn help_text() -> String {
    [
        "Package commands:",
        "  rb install [name]...       Install packages and record them in redblue.manifest",
        "  rb add <name>[@version]... Add a dependency and update redblue.lock",
        "  rb remove <name>...        Remove a dependency and update redblue.lock",
        "  rb update --packages       Re-resolve dependencies and rewrite redblue.lock",
        "  rb update [--check|--version|--help]  Self-update rb from GitHub Releases",
        "  rb search <term>           Search the local registry for packages",
        "  rb tree                    Print the resolved dependency tree",
        "  rb publish                 Publish the current package to the local registry",
        "  rb pkg <command> ...       Run any package command through the pkg alias",
        "",
        "Package options:",
        "  --registry <dir>           Use <dir> as the local registry (default: project root)",
        "  --root <dir>               Use <dir> as the project root (default: working directory)",
        "  --help, -h                 Show this help",
    ]
    .join("\n")
}

/// Runs a package command. `args` are the arguments after the subcommand name.
///
/// A successful command returns the line(s) to print; a failed command returns
/// a named error message that the CLI prints to stderr and exits 1 for.
pub fn run(command: &str, args: &[String]) -> Result<String, String> {
    if !is_command(command) {
        return Err(format!(
            "'{command}' is not a package command; expected one of {}",
            COMMANDS.join(", ")
        ));
    }
    let parsed = parse_options(command, args)?;
    if parsed.help {
        return Ok(help_text());
    }

    let cwd = env::current_dir()
        .map_err(|error| format!("Cannot read the working directory: {error}"))?;
    let root = absolute_from(&cwd, parsed.root.unwrap_or_else(|| PathBuf::from(".")));
    let registry = match parsed.registry {
        Some(path) => absolute_from(&cwd, path),
        None => match env::var_os("REDBLUE_REGISTRY") {
            Some(path) if !path.is_empty() => absolute_from(&cwd, PathBuf::from(path)),
            _ => root.clone(),
        },
    };
    validate_registry(&registry)?;

    match command {
        "add" => add_or_install(&root, &registry, &parsed.positionals, true),
        "install" => add_or_install(&root, &registry, &parsed.positionals, false),
        "remove" => remove(&root, &registry, &parsed.positionals),
        "update" => update(&root, &registry, &parsed.positionals),
        "search" => search(&registry, &parsed.positionals),
        "tree" => tree(&root, &registry, &parsed.positionals),
        "publish" => publish(&root, &registry, &parsed.positionals),
        _ => Err(format!(
            "'{command}' is not a package command; expected one of {}",
            COMMANDS.join(", ")
        )),
    }
}

struct Options {
    registry: Option<PathBuf>,
    root: Option<PathBuf>,
    help: bool,
    positionals: Vec<String>,
}

fn parse_options(command: &str, args: &[String]) -> Result<Options, String> {
    let mut options = Options {
        registry: None,
        root: None,
        help: false,
        positionals: Vec::new(),
    };
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        if argument == "--help" || argument == "-h" {
            options.help = true;
        } else if argument == "--registry" {
            index += 1;
            let value = args
                .get(index)
                .ok_or_else(|| format!("rb {command} --registry needs a directory"))?;
            if value.is_empty() {
                return Err(format!("rb {command} --registry needs a directory"));
            }
            options.registry = Some(PathBuf::from(value));
        } else if let Some(value) = argument.strip_prefix("--registry=") {
            if value.is_empty() {
                return Err(format!("rb {command} --registry needs a directory"));
            }
            options.registry = Some(PathBuf::from(value));
        } else if argument == "--root" {
            index += 1;
            let value = args
                .get(index)
                .ok_or_else(|| format!("rb {command} --root needs a directory"))?;
            if value.is_empty() {
                return Err(format!("rb {command} --root needs a directory"));
            }
            options.root = Some(PathBuf::from(value));
        } else if let Some(value) = argument.strip_prefix("--root=") {
            if value.is_empty() {
                return Err(format!("rb {command} --root needs a directory"));
            }
            options.root = Some(PathBuf::from(value));
        } else if argument.starts_with('-') && argument != "-" {
            return Err(format!("rb {command} does not take '{argument}'"));
        } else {
            options.positionals.push(argument.clone());
        }
        index += 1;
    }
    Ok(options)
}

fn absolute_from(cwd: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

fn validate_registry(registry: &Path) -> Result<(), String> {
    let metadata = fs::metadata(registry)
        .map_err(|error| format!("Cannot use registry '{}': {error}", registry.display()))?;
    if !metadata.is_dir() {
        return Err(format!(
            "Cannot use registry '{}': it is not a directory",
            registry.display()
        ));
    }
    Ok(())
}

fn manifest_path(root: &Path) -> PathBuf {
    root.join(MANIFEST_FILE)
}

/// A parsed manifest together with the exact text it came from.
///
/// The text is kept because a rewrite must not silently delete the lines the
/// user wrote that are not fields: a `# why this pin` comment is part of the
/// manifest, and dropping it is a change nobody asked for. See
/// [`rewrite_manifest_text`].
struct LoadedManifest {
    manifest: Manifest,
    text: String,
}

fn load_manifest(root: &Path) -> Result<LoadedManifest, String> {
    let path = manifest_path(root);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let manifest =
                manifest::parse_manifest(&text).map_err(|error| error.message().to_string())?;
            Ok(LoadedManifest { manifest, text })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(LoadedManifest {
            manifest: Manifest::default(),
            text: String::new(),
        }),
        Err(error) => Err(format!("Cannot read '{}': {error}", path.display())),
    }
}

fn requirement_text(requirement: &Requirement) -> String {
    match requirement {
        Requirement::Any => "*".to_string(),
        Requirement::Exact(version) => format!("={version}"),
    }
}

/// The canonical text of a manifest: stable field order and one dependency per
/// line, so rewriting the manifest twice produces identical bytes.
pub fn manifest_text(manifest: &Manifest) -> String {
    let mut text = String::new();
    if let Some(name) = &manifest.name {
        text.push_str(&format!("name {name}\n"));
    }
    if let Some(version) = &manifest.version {
        text.push_str(&format!("version {version}\n"));
    }
    if let Some(language) = &manifest.language {
        text.push_str(&format!("language {language}\n"));
    }
    for dependency in &manifest.dependencies {
        text.push_str(&format!(
            "dependency {} {}\n",
            dependency.name,
            requirement_text(&dependency.requirement)
        ));
    }
    text
}

/// The dominant line ending of a manifest text: CRLF when its first newline is
/// CRLF, LF otherwise (and when it has no newline yet).
fn preferred_line_ending(original: &str) -> &'static str {
    match original.find('\n') {
        Some(index) if index > 0 && original.as_bytes()[index - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

/// Splits `text` into lines while keeping each line's original terminator, so a
/// CRLF manifest stays CRLF instead of being silently converted to LF.
fn split_lines_preserving_endings(text: &str) -> Vec<(&str, &str)> {
    let mut lines = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        match rest.find('\n') {
            Some(index) => {
                let (line, ending) = if index > 0 && rest.as_bytes()[index - 1] == b'\r' {
                    (&rest[..index - 1], &rest[index - 1..=index])
                } else {
                    (&rest[..index], &rest[index..=index])
                };
                lines.push((line, ending));
                rest = &rest[index + 1..];
            }
            None => {
                lines.push((rest, ""));
                rest = "";
            }
        }
    }
    lines
}

/// The text of `manifest` rewritten onto `original`, keeping every comment,
/// blank line, and line ending where the user wrote it.
///
/// A package command is not allowed to delete a line it did not parse as a
/// field: `# pinned for the release` is part of the file a human maintains, and
/// a silent deletion on the first `rb add` is data loss with no message. Field
/// lines are re-emitted in canonical form at the position they already held, a
/// `dependency` line whose package is no longer declared disappears, and a
/// dependency the model gained is appended. Rewriting the result again produces
/// identical bytes, so the canonical form stays a fixed point.
pub fn rewrite_manifest_text(original: &str, manifest: &Manifest) -> String {
    let canonical = manifest_text(manifest);
    let mut pending: Vec<&str> = canonical.lines().collect();
    let ending = preferred_line_ending(original);
    let mut text = String::new();
    for (line, line_ending) in split_lines_preserving_endings(original) {
        let has_bom = line.starts_with('\u{feff}');
        let parse_line = line.strip_prefix('\u{feff}').unwrap_or(line);
        let trimmed = parse_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            text.push_str(line);
            text.push_str(line_ending);
            continue;
        }
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        let wanted = match fields.first().copied() {
            Some(field @ ("name" | "version" | "language")) => pending.iter().position(|line| {
                line.strip_prefix(field)
                    .is_some_and(|rest| rest.starts_with(' '))
            }),
            Some("dependency") => fields.get(1).and_then(|name| {
                let prefix = format!("dependency {name} ");
                pending.iter().position(|line| line.starts_with(&prefix))
            }),
            _ => None,
        };
        if let Some(position) = wanted {
            if has_bom {
                text.push('\u{feff}');
            }
            text.push_str(pending.remove(position));
            text.push_str(line_ending);
        }
    }
    if !pending.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push_str(ending);
        }
        for line in pending {
            text.push_str(line);
            text.push_str(ending);
        }
    }
    text
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<bool, String> {
    if fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Cannot create '{}': {error}", parent.display()))?;
    }
    fs::write(path, bytes)
        .map_err(|error| format!("Cannot write '{}': {error}", path.display()))?;
    Ok(true)
}

fn remove_if_present(path: &Path) -> Result<bool, String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("Cannot remove '{}': {error}", path.display())),
    }
}

/// The pending write that makes `redblue.lock` match `resolution`: the lockfile
/// bytes when something is locked, and a removal when nothing is, so a
/// dependency graph that became empty does not leave a stale lock behind.
fn lockfile_write(root: &Path, resolution: &Resolution) -> PendingWrite {
    let path = root.join(LOCKFILE);
    if resolution.modules().count() == 0 {
        PendingWrite::remove(path)
    } else {
        PendingWrite::write(path, resolution.lockfile().into_bytes())
    }
}

fn cache_root(root: &Path) -> PathBuf {
    match env::var_os("REDBLUE_CACHE_DIR").or_else(|| env::var_os("RB_CACHE_DIR")) {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => root.join(".rb").join("cache"),
    }
}

/// One file a package command will write, together with the bytes it will hold.
///
/// `bytes` is `None` for a file the command removes, which is how an emptied
/// dependency graph deletes `redblue.lock` inside the same transaction as the
/// module writes instead of as a separate step that can fail on its own.
struct PendingWrite {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl PendingWrite {
    fn write(path: PathBuf, bytes: Vec<u8>) -> PendingWrite {
        PendingWrite {
            path,
            bytes: Some(bytes),
        }
    }

    fn remove(path: PathBuf) -> PendingWrite {
        PendingWrite { path, bytes: None }
    }

    /// Whether the file already holds what the plan wants, so nothing is written.
    fn is_satisfied_by(&self, current: Option<&[u8]>) -> bool {
        match (&self.bytes, current) {
            (Some(bytes), Some(current)) => bytes.as_slice() == current,
            (None, None) => true,
            _ => false,
        }
    }

    fn apply(&self) -> Result<(), String> {
        match &self.bytes {
            Some(bytes) => fs::write(&self.path, bytes)
                .map_err(|error| format!("Cannot write '{}': {error}", self.path.display())),
            None => remove_if_present(&self.path).map(|_| ()),
        }
    }
}

/// Reads every module and manifest before writing anything, so a missing or
/// unreadable module fails before the working tree is touched.
fn plan_hydration(
    root: &Path,
    registry: &Path,
    resolution: &Resolution,
) -> Result<Vec<PendingWrite>, String> {
    let cache = cache_root(root);
    let mut writes = Vec::new();
    for module in resolution.modules() {
        let source = registry.join(&module.path);
        let bytes = fs::read(&source)
            .map_err(|error| format!("Cannot read module '{}': {error}", source.display()))?;
        // A module manifest that exists but cannot be read is a failure, not an
        // absence: the resolver hashed those bytes into the locked digest, so
        // treating them as missing would hydrate a module whose contents no
        // longer match the lock. Only `NotFound` means "this module has none".
        let module_manifest = match source.parent().map(|parent| parent.join(MANIFEST_FILE)) {
            Some(path) => match fs::read(&path) {
                Ok(manifest_bytes) => Some(manifest_bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(format!(
                        "Cannot read module manifest '{}': {error}",
                        path.display()
                    ))
                }
            },
            None => None,
        };

        let destination = root.join(&module.path);
        if source != destination {
            if let Some(destination_parent) = destination.parent() {
                if let Some(manifest_bytes) = &module_manifest {
                    writes.push(PendingWrite::write(
                        destination_parent.join(MANIFEST_FILE),
                        manifest_bytes.clone(),
                    ));
                }
            }
            writes.push(PendingWrite::write(destination, bytes.clone()));
        }

        if let Some(digest) = &module.digest {
            let key = digest.strip_prefix("sha256:").unwrap_or(digest);
            let entry_dir = cache.join("packages").join(key);
            if let Some(manifest_bytes) = &module_manifest {
                writes.push(PendingWrite::write(
                    entry_dir.join(MANIFEST_FILE),
                    manifest_bytes.clone(),
                ));
            }
            writes.push(PendingWrite::write(
                entry_dir.join(format!("{}.rb", module.name)),
                bytes,
            ));
        }
    }
    Ok(writes)
}

/// Creates the missing parent directories of `path`, recording each one it
/// created so a failed transaction can remove them again.
fn ensure_parent_directories(path: &Path, created: &mut Vec<PathBuf>) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() || parent.is_dir() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut current = parent.to_path_buf();
    loop {
        if current.exists() {
            break;
        }
        missing.push(current.clone());
        match current.parent() {
            Some(up) if up != current => current = up.to_path_buf(),
            _ => break,
        }
    }
    for directory in missing.into_iter().rev() {
        match fs::create_dir(&directory) {
            Ok(()) => created.push(directory),
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists && directory.is_dir() => {}
            Err(error) => {
                return Err(format!("Cannot create '{}': {error}", directory.display()));
            }
        }
    }
    Ok(())
}

fn remove_created_directories(created: Vec<PathBuf>) -> Result<(), String> {
    let mut failures = Vec::new();
    for directory in created.into_iter().rev() {
        match fs::remove_dir(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => failures.push(format!(
                "cannot remove created directory '{}': {error}",
                directory.display()
            )),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// Restores every file a failed transaction touched, in reverse order.
/// Returns a message naming every path that could not be restored, so a failed
/// rollback is never reported as if the original error were the only problem.
fn rollback(applied: Vec<(PathBuf, Option<Vec<u8>>)>) -> Result<(), String> {
    let mut failures = Vec::new();
    for (path, previous) in applied.into_iter().rev() {
        let result = match previous {
            Some(bytes) => fs::write(&path, bytes)
                .map_err(|error| format!("cannot restore '{}': {error}", path.display())),
            None => match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(format!("cannot remove '{}': {error}", path.display())),
            },
        };
        if let Err(failure) = result {
            failures.push(failure);
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// Rolls back a failed transaction and folds any rollback failure into the
/// reported error so the caller can never mistake a partial restore for a
/// clean one.
fn rollback_failure(
    error: String,
    applied: Vec<(PathBuf, Option<Vec<u8>>)>,
    created_directories: Vec<PathBuf>,
) -> String {
    let mut failures = Vec::new();
    if let Err(failure) = rollback(applied) {
        failures.push(failure);
    }
    if let Err(failure) = remove_created_directories(created_directories) {
        failures.push(failure);
    }
    if failures.is_empty() {
        error
    } else {
        format!("{error}; rollback also failed: {}", failures.join("; "))
    }
}

/// Applies a plan. If any step fails, every file already written is restored to
/// its previous bytes (or removed when it did not exist) and every directory
/// the transaction created is removed again if empty, so a failed command
/// cannot leave orphaned module files, empty module directories, a rewritten
/// manifest, or a lock that disagrees with the tree behind.
fn apply_writes(writes: &[PendingWrite]) -> Result<usize, String> {
    let mut applied: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    let mut created_directories: Vec<PathBuf> = Vec::new();
    let mut changed = 0;
    for pending in writes {
        let previous = match fs::read(&pending.path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                let error = format!("Cannot read '{}': {error}", pending.path.display());
                return Err(rollback_failure(error, applied, created_directories));
            }
        };
        if pending.is_satisfied_by(previous.as_deref()) {
            continue;
        }
        if pending.bytes.is_some() {
            if let Err(error) = ensure_parent_directories(&pending.path, &mut created_directories) {
                return Err(rollback_failure(error, applied, created_directories));
            }
        }
        // The target is recorded *before* the write is attempted: `fs::write`
        // truncates the destination first, so a write that fails midway leaves
        // that very path damaged and it too has to be restored.
        applied.push((pending.path.clone(), previous));
        if let Err(error) = pending.apply() {
            return Err(rollback_failure(error, applied, created_directories));
        }
        changed += 1;
    }
    Ok(changed)
}

fn resolve(registry: &Path, manifest: &Manifest) -> Result<Resolution, String> {
    let registry_impl = DirRegistry::new(registry);
    manifest::resolve(manifest, &registry_impl).map_err(|error| error.message().to_string())
}

fn read_lockfile_entries(root: &Path) -> Result<Option<Vec<LockedModule>>, String> {
    let path = root.join(LOCKFILE);
    match fs::read_to_string(&path) {
        Ok(text) => manifest::parse_lockfile(&text)
            .map(Some)
            .map_err(|error| error.message().to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Cannot read '{}': {error}", path.display())),
    }
}

/// A registry view that offers only the locked version of a module when that
/// version is still published, so `*` keeps a pin the lockfile already holds
/// instead of jumping to a newer publication. An exact requirement can still
/// select a different version: the resolver uses the exact version directly,
/// which is what lets an explicit `rb add Foo@2.0.0` move that package's pin.
struct PinnedRegistry<'a> {
    inner: &'a DirRegistry,
    pins: &'a BTreeMap<String, Version>,
}

impl Registry for PinnedRegistry<'_> {
    fn versions(&self, name: &str) -> Vec<Version> {
        let available = self.inner.versions(name);
        match self.pins.get(name) {
            Some(pin) if available.contains(pin) => vec![*pin],
            _ => available,
        }
    }

    fn module_path(&self, name: &str, version: &Version) -> Option<String> {
        self.inner.module_path(name, version)
    }

    fn module_manifest(&self, name: &str, version: &Version) -> Option<String> {
        self.inner.module_manifest(name, version)
    }

    fn module_contents(&self, name: &str, version: &Version) -> Option<Vec<u8>> {
        self.inner.module_contents(name, version)
    }

    fn malformed_versions(&self, name: &str) -> Vec<String> {
        self.inner.malformed_versions(name)
    }
}

fn verify_locked_entries(
    locked: &[LockedModule],
    resolution: &Resolution,
    changed_names: &BTreeSet<String>,
) -> Result<(), String> {
    for entry in locked {
        let Some(module) = resolution.module(&entry.name) else {
            continue;
        };
        if module.version != entry.version {
            if changed_names.contains(&entry.name) {
                continue;
            }
            return Err(format!(
                "Cannot honour '{LOCKFILE}': module '{}' is locked at {} but this command \
                 resolved it to {}. Run `rb update --packages` to re-resolve the lock \
                 deliberately",
                entry.name, entry.version, module.version
            ));
        }
        if module.path != entry.path {
            return Err(format!(
                "Cannot honour '{LOCKFILE}': module '{}' is locked at path '{}' but this \
                 command resolved it to '{}'. A locked path cannot point somewhere else",
                entry.name, entry.path, module.path
            ));
        }
        match (&entry.digest, &module.digest) {
            (Some(locked_digest), Some(actual_digest)) => {
                if locked_digest != actual_digest {
                    return Err(format!(
                        "Cannot honour '{LOCKFILE}': module '{}' failed its integrity check — \
                         the lock records {locked_digest}, but the module's contents now hash \
                         to {actual_digest}. The package was modified after it was locked; \
                         delete '{LOCKFILE}' to resolve again only after confirming the change",
                        entry.name
                    ));
                }
            }
            (Some(locked_digest), None) => {
                return Err(format!(
                    "Cannot honour '{LOCKFILE}': cannot verify contents of module '{}' — the \
                     lock records {locked_digest}, but the module's contents could not be read \
                     to check it. Refusing to use unverified code",
                    entry.name
                ));
            }
            (None, Some(actual_digest)) => {
                return Err(format!(
                    "Cannot honour '{LOCKFILE}': module '{}' has no content digest in the lock, \
                     so its contents cannot be verified against the address this resolve \
                     computed ({actual_digest})",
                    entry.name
                ));
            }
            (None, None) => {}
        }
    }
    Ok(())
}

fn resolve_preserving_lock(
    registry: &Path,
    manifest: &Manifest,
    locked: Option<&[LockedModule]>,
    changed_names: &BTreeSet<String>,
) -> Result<Resolution, String> {
    let registry_impl = DirRegistry::new(registry);
    let resolution = match locked {
        None => manifest::resolve(manifest, &registry_impl),
        Some([]) => manifest::resolve(manifest, &registry_impl),
        Some(entries) => {
            let pins: BTreeMap<String, Version> = entries
                .iter()
                .map(|entry| (entry.name.clone(), entry.version))
                .collect();
            let pinned = PinnedRegistry {
                inner: &registry_impl,
                pins: &pins,
            };
            manifest::resolve(manifest, &pinned)
        }
    }
    .map_err(|error| error.message().to_string())?;
    if let Some(entries) = locked {
        verify_locked_entries(entries, &resolution, changed_names)?;
    }
    Ok(resolution)
}

/// Plans removal of files left behind by modules the new resolution no longer
/// uses at the same coordinate, together with directories to prune if they end
/// up empty. Removal happens inside the same transaction as the hydration
/// writes, so a failed command restores the old files too.
fn plan_stale_module_removals(
    root: &Path,
    locked: &[LockedModule],
    resolution: &Resolution,
) -> (Vec<PendingWrite>, Vec<PathBuf>) {
    let cache = cache_root(root);
    let new_digests: BTreeSet<&str> = resolution
        .modules()
        .filter_map(|module| module.digest.as_deref())
        .collect();
    let mut writes = Vec::new();
    let mut directories = BTreeSet::new();
    for entry in locked {
        let still_present = resolution
            .module(&entry.name)
            .is_some_and(|module| module.version == entry.version && module.path == entry.path);
        if still_present {
            continue;
        }
        let module_path = root.join(&entry.path);
        if let Some(parent) = module_path.parent() {
            if parent != root {
                writes.push(PendingWrite::remove(parent.join(MANIFEST_FILE)));
                directories.insert(parent.to_path_buf());
                if let Some(grandparent) = parent.parent() {
                    if grandparent != root && grandparent.starts_with(root) {
                        directories.insert(grandparent.to_path_buf());
                    }
                }
            }
        }
        writes.push(PendingWrite::remove(module_path));
        if let Some(digest) = &entry.digest {
            if !new_digests.contains(digest.as_str()) {
                let key = digest.strip_prefix("sha256:").unwrap_or(digest);
                let entry_dir = cache.join("packages").join(key);
                writes.push(PendingWrite::remove(
                    entry_dir.join(format!("{}.rb", entry.name)),
                ));
                writes.push(PendingWrite::remove(entry_dir.join(MANIFEST_FILE)));
                directories.insert(entry_dir);
            }
        }
    }
    let mut directories: Vec<PathBuf> = directories.into_iter().collect();
    directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    (writes, directories)
}

/// Removes empty directories left behind by stale-module pruning. A directory
/// that cannot be removed is reported as a warning instead of being discarded,
/// so the user learns why the old empty path survived.
fn prune_empty_directories(directories: Vec<PathBuf>) -> Vec<String> {
    let mut warnings = Vec::new();
    for directory in directories {
        match fs::remove_dir(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => warnings.push(format!(
                "warning: cannot remove empty directory '{}': {error}",
                directory.display()
            )),
        }
    }
    warnings
}

fn append_warnings(message: &mut String, warnings: Vec<String>) {
    for warning in warnings {
        if !message.is_empty() && !message.ends_with('\n') {
            message.push('\n');
        }
        message.push_str(&warning);
    }
}

/// Resolves `manifest`, then commits the whole result — the hydrated modules,
/// the content-addressed cache, the rewritten manifest, and the lockfile — as
/// one transaction.
///
/// The manifest and the lock are part of that transaction rather than two
/// writes after it, because a command that hydrated `modules/` and then failed
/// to write the lock would leave a tree that no manifest explains. A failure
/// anywhere restores every file the command touched, so `modules/`,
/// `redblue.manifest` and `redblue.lock` never disagree with each other.
///
/// Unless `preserve_lock` is false (only `rb update` re-resolves from scratch),
/// existing lockfile pins are offered to the resolver so commands such as
/// `rb add` and `rb install` keep unrelated locked modules where they are.
fn resolve_and_commit(
    root: &Path,
    registry: &Path,
    manifest: &Manifest,
    manifest_bytes: Option<&str>,
    changed_names: &BTreeSet<String>,
    preserve_lock: bool,
) -> Result<(Resolution, Vec<String>), String> {
    let locked = read_lockfile_entries(root)?;
    let resolution = if preserve_lock {
        resolve_preserving_lock(registry, manifest, locked.as_deref(), changed_names)?
    } else {
        resolve(registry, manifest)?
    };
    let mut writes = plan_hydration(root, registry, &resolution)?;
    if let Some(text) = manifest_bytes {
        let path = manifest_path(root);
        if !(text.is_empty() && !path.exists()) {
            writes.push(PendingWrite::write(path, text.as_bytes().to_vec()));
        }
    }
    writes.push(lockfile_write(root, &resolution));
    let mut directories_to_prune = Vec::new();
    if let Some(entries) = &locked {
        let (stale_writes, stale_directories) =
            plan_stale_module_removals(root, entries, &resolution);
        writes.extend(stale_writes);
        directories_to_prune = stale_directories;
    }
    apply_writes(&writes)?;
    let warnings = prune_empty_directories(directories_to_prune);
    Ok((resolution, warnings))
}

fn check_package_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.starts_with('.')
    {
        return Err(format!(
            "'{name}' is not a package name: a package name may not contain path \
             separators or '..' and must start with a letter or underscore"
        ));
    }
    if !is_module_name(name) {
        return Err(format!(
            "'{name}' is not a package name: a package name starts with a letter or \
             underscore and holds only letters, digits and underscores"
        ));
    }
    Ok(())
}

fn parse_requirement_text(text: &str) -> Result<Requirement, String> {
    match text {
        "*" => Ok(Requirement::Any),
        "" => Err("a version requirement may not be empty".to_string()),
        other => {
            let version_text = other.strip_prefix('=').unwrap_or(other);
            let version =
                Version::parse(version_text).map_err(|error| error.message().to_string())?;
            Ok(Requirement::Exact(version))
        }
    }
}

fn parse_spec(spec: &str) -> Result<(String, Requirement), String> {
    let (name, requirement) = if let Some((name, version)) = spec.split_once('@') {
        (name, Some(version))
    } else if let Some((name, version)) = spec.split_once('=') {
        (name, Some(version))
    } else {
        (spec, None)
    };
    check_package_name(name)?;
    let requirement = match requirement {
        None => Requirement::Any,
        Some(text) => parse_requirement_text(text)?,
    };
    Ok((name.to_string(), requirement))
}

fn looks_like_requirement(text: &str) -> bool {
    text == "*"
        || text.starts_with('=')
        || text
            .chars()
            .next()
            .map(|character| character.is_ascii_digit())
            .unwrap_or(false)
}

fn parse_specs(positionals: &[String]) -> Result<Vec<(String, Requirement)>, String> {
    if positionals.len() == 2
        && !positionals[0].contains('@')
        && !positionals[0].contains('=')
        && looks_like_requirement(&positionals[1])
    {
        let (name, _) = parse_spec(&positionals[0])?;
        let requirement = parse_requirement_text(&positionals[1])?;
        return Ok(vec![(name, requirement)]);
    }
    positionals.iter().map(|spec| parse_spec(spec)).collect()
}

fn upsert_dependency(manifest: &mut Manifest, name: String, requirement: Requirement) {
    let mut found = false;
    let mut dependencies = Vec::with_capacity(manifest.dependencies.len() + 1);
    for dependency in manifest.dependencies.drain(..) {
        if dependency.name == name {
            if !found {
                // Re-adding a package without an explicit version must not widen
                // a pin the user already wrote: only `name@version`/`name=version`
                // may change an exact requirement.
                let effective = match (&requirement, &dependency.requirement) {
                    (Requirement::Any, Requirement::Exact(_)) => dependency.requirement.clone(),
                    _ => requirement.clone(),
                };
                dependencies.push(Dependency {
                    name: name.clone(),
                    requirement: effective,
                    line: dependency.line,
                });
                found = true;
            }
        } else {
            dependencies.push(dependency);
        }
    }
    if !found {
        dependencies.push(Dependency {
            name,
            requirement,
            line: 0,
        });
    }
    manifest.dependencies = dependencies;
}

fn add_or_install(
    root: &Path,
    registry: &Path,
    positionals: &[String],
    is_add: bool,
) -> Result<String, String> {
    if is_add && positionals.is_empty() {
        return Err("rb add needs a package name, as in `rb add Foo`".to_string());
    }
    let loaded = load_manifest(root)?;
    let mut manifest = loaded.manifest;
    let previous_requirements: BTreeMap<String, Requirement> = manifest
        .dependencies
        .iter()
        .map(|dependency| (dependency.name.clone(), dependency.requirement.clone()))
        .collect();
    let specs = parse_specs(positionals)?;
    for (name, requirement) in &specs {
        upsert_dependency(&mut manifest, name.clone(), requirement.clone());
    }
    let mut changed_names = BTreeSet::new();
    for (name, _) in &specs {
        let after = manifest
            .dependencies
            .iter()
            .find(|dependency| &dependency.name == name)
            .map(|dependency| dependency.requirement.clone());
        if previous_requirements.get(name).cloned() != after {
            changed_names.insert(name.clone());
        }
    }
    let manifest_bytes = rewrite_manifest_text(&loaded.text, &manifest);
    let (resolution, warnings) = resolve_and_commit(
        root,
        registry,
        &manifest,
        Some(&manifest_bytes),
        &changed_names,
        true,
    )?;

    let mut message = String::new();
    if specs.is_empty() {
        let count = resolution.modules().count();
        message.push_str(&format!(
            "Installed {count} package(s) from redblue.manifest\n"
        ));
    } else {
        for (name, _) in &specs {
            let effective = manifest
                .dependencies
                .iter()
                .find(|dependency| &dependency.name == name)
                .map(|dependency| dependency.requirement.clone())
                .unwrap_or(Requirement::Any);
            message.push_str(&format!(
                "Installed {name} {}\n",
                requirement_text(&effective)
            ));
        }
    }
    append_warnings(&mut message, warnings);
    Ok(message.trim_end().to_string())
}

fn remove(root: &Path, registry: &Path, positionals: &[String]) -> Result<String, String> {
    if positionals.is_empty() {
        return Err("rb remove needs a package name, as in `rb remove Foo`".to_string());
    }
    let mut names = BTreeSet::new();
    for name in positionals {
        check_package_name(name)?;
        names.insert(name.clone());
    }
    let loaded = load_manifest(root)?;
    let mut manifest = loaded.manifest;
    if manifest.dependencies.is_empty() {
        return Ok(format!(
            "No dependencies to remove: {}",
            names.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    let present: BTreeSet<&str> = manifest
        .dependencies
        .iter()
        .map(|dependency| dependency.name.as_str())
        .collect();
    let missing: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|name| !present.contains(*name))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "Cannot remove {}: no matching dependency in '{MANIFEST_FILE}'",
            missing.join(", ")
        ));
    }
    manifest
        .dependencies
        .retain(|dependency| !names.contains(&dependency.name));
    let manifest_bytes = rewrite_manifest_text(&loaded.text, &manifest);
    let changed_names = BTreeSet::new();
    let (_, warnings) = resolve_and_commit(
        root,
        registry,
        &manifest,
        Some(&manifest_bytes),
        &changed_names,
        true,
    )?;
    let mut message = format!(
        "Removed {}",
        names.into_iter().collect::<Vec<_>>().join(", ")
    );
    append_warnings(&mut message, warnings);
    Ok(message)
}

fn update(root: &Path, registry: &Path, positionals: &[String]) -> Result<String, String> {
    if !positionals.is_empty() {
        return Err(format!(
            "rb update takes no package names, got '{}'",
            positionals.join(" ")
        ));
    }
    let loaded = load_manifest(root)?;
    let manifest = loaded.manifest;
    let changed_names = BTreeSet::new();
    let (resolution, warnings) =
        resolve_and_commit(root, registry, &manifest, None, &changed_names, false)?;
    let mut message = format!("Updated {} locked package(s)", resolution.modules().count());
    append_warnings(&mut message, warnings);
    Ok(message)
}

fn search(registry: &Path, positionals: &[String]) -> Result<String, String> {
    if positionals.len() != 1 {
        return Err("rb search needs one search term, as in `rb search Math`".to_string());
    }
    let term = positionals[0].to_lowercase();
    let modules_dir = registry.join("modules");
    let registry_impl = DirRegistry::new(registry);
    let mut matches = Vec::new();
    let entries = match fs::read_dir(&modules_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(format!("No packages matching '{term}'"));
        }
        Err(error) => {
            return Err(format!(
                "Cannot read registry modules directory '{}': {error}",
                modules_dir.display()
            ))
        }
    };
    use manifest::Registry;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "Cannot read registry modules directory '{}': {error}",
                modules_dir.display()
            )
        })?;
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name().into_string().map_err(|_| {
            format!(
                "Cannot search registry entry '{}': its name is not valid UTF-8",
                entry.path().display()
            )
        })?;
        if name.to_lowercase().contains(&term) {
            names.push(name);
        }
    }
    names.sort();
    for name in names {
        for version in registry_impl.versions(&name) {
            matches.push(format!("{name} {version}"));
        }
    }
    if matches.is_empty() {
        Ok(format!("No packages matching '{term}'"))
    } else {
        Ok(matches.join("\n"))
    }
}

fn tree(root: &Path, registry: &Path, positionals: &[String]) -> Result<String, String> {
    if !positionals.is_empty() {
        return Err(format!(
            "rb tree takes no arguments, got '{}'",
            positionals.join(" ")
        ));
    }
    let manifest = load_manifest(root)?.manifest;
    let locked = read_lockfile_entries(root)?;
    let changed_names = BTreeSet::new();
    let resolution =
        resolve_preserving_lock(registry, &manifest, locked.as_deref(), &changed_names)?;
    if manifest.dependencies.is_empty() {
        return Ok("No dependencies.".to_string());
    }
    let mut lines = Vec::new();
    let mut stack = BTreeSet::new();
    let mut rendered = BTreeSet::new();
    for dependency in &manifest.dependencies {
        render_tree_module(
            &resolution,
            &dependency.name,
            0,
            &mut stack,
            &mut rendered,
            &mut lines,
        );
    }
    Ok(lines.join("\n"))
}

/// Deepest dependency nesting `rb tree` expands before truncating, so a
/// pathological registry chain cannot exhaust the stack.
const MAX_TREE_DEPTH: usize = 48;

fn render_tree_module(
    resolution: &Resolution,
    name: &str,
    depth: usize,
    stack: &mut BTreeSet<String>,
    rendered: &mut BTreeSet<String>,
    lines: &mut Vec<String>,
) {
    if depth >= MAX_TREE_DEPTH {
        lines.push(format!(
            "{}{} (truncated at depth {MAX_TREE_DEPTH})",
            "  ".repeat(depth),
            name
        ));
        return;
    }
    let Some(module) = resolution.module(name) else {
        lines.push(format!("{}{} (unresolved)", "  ".repeat(depth), name));
        return;
    };
    let indent = "  ".repeat(depth);
    if stack.contains(name) {
        lines.push(format!(
            "{indent}{} {} (cycle)",
            module.name, module.version
        ));
        return;
    }
    // A diamond graph reaches one module along many paths; expanding it only
    // once keeps `rb tree` linear in the graph rather than exponential in its
    // depth.
    if !rendered.insert(name.to_string()) {
        lines.push(format!(
            "{indent}{} {} (already listed)",
            module.name, module.version
        ));
        return;
    }
    lines.push(format!("{indent}{} {}", module.name, module.version));
    stack.insert(name.to_string());
    if let Some(manifest) = &module.manifest {
        for dependency in &manifest.dependencies {
            render_tree_module(
                resolution,
                &dependency.name,
                depth + 1,
                stack,
                rendered,
                lines,
            );
        }
    }
    stack.remove(name);
}

fn publish(root: &Path, registry: &Path, positionals: &[String]) -> Result<String, String> {
    if !positionals.is_empty() {
        return Err(format!(
            "rb publish takes no arguments, got '{}'",
            positionals.join(" ")
        ));
    }
    let path = manifest_path(root);
    let text = fs::read_to_string(&path)
        .map_err(|error| format!("Cannot read '{}': {error}", path.display()))?;
    let manifest = manifest::parse_manifest(&text).map_err(|error| error.message().to_string())?;
    let name = manifest
        .name
        .clone()
        .ok_or_else(|| "Cannot publish: redblue.manifest has no 'name' line".to_string())?;
    check_package_name(&name)?;
    let version = manifest
        .version
        .ok_or_else(|| "Cannot publish: redblue.manifest has no 'version' line".to_string())?;

    let candidates = [
        root.join("src").join(format!("{name}.rb")),
        root.join("src").join("main.rb"),
        root.join(format!("{name}.rb")),
        root.join("main.rb"),
        root.join("modules").join(format!("{name}.rb")),
    ];
    let source = candidates
        .iter()
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            format!(
                "Cannot publish '{name}': no source file found (looked for \
                 src/{name}.rb, src/main.rb, {name}.rb and main.rb)"
            )
        })?;
    let bytes =
        fs::read(source).map_err(|error| format!("Cannot read '{}': {error}", source.display()))?;

    let destination_dir = registry
        .join("modules")
        .join(&name)
        .join(version.to_string());
    let source_destination = destination_dir.join(format!("{name}.rb"));
    let manifest_bytes = manifest_text(&manifest);
    let manifest_destination = destination_dir.join(MANIFEST_FILE);
    if destination_dir.exists() {
        let same_source = fs::read(&source_destination).ok().as_deref() == Some(bytes.as_slice());
        let same_manifest =
            fs::read(&manifest_destination).ok().as_deref() == Some(manifest_bytes.as_bytes());
        if !same_source || !same_manifest {
            return Err(format!(
                "Cannot publish {name} {version}: version {version} is already published at \
                 '{}' with different contents; bump the version in redblue.manifest to \
                 publish a change",
                destination_dir.display()
            ));
        }
    }
    fs::create_dir_all(&destination_dir).map_err(|error| {
        format!(
            "Cannot create registry directory '{}': {error}",
            destination_dir.display()
        )
    })?;
    write_if_changed(&source_destination, &bytes)?;
    write_if_changed(&manifest_destination, manifest_bytes.as_bytes())?;
    Ok(format!(
        "Published {name} {version} to {}",
        registry.display()
    ))
}
