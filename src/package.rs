//! Package lifecycle commands: `rb install`, `rb add`, `rb remove`,
//! `rb update`, `rb search`, `rb tree`, `rb publish` and their `rb pkg`
//! aliases.
//!
//! The resolver and lockfile writer live in [`crate::manifest`]. This module
//! exposes them as commands that mutate `redblue.manifest` and `redblue.lock`
//! deterministically, hydrate the content-addressed package cache, and fail
//! with a named error rather than a panic or the usage banner.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result, Span};
use crate::manifest::{
    self, check_lockfile, check_lockfile_remaining, parse_lockfile, Dependency, DirRegistry,
    Manifest, Registry, Requirement, Resolution, ResolvedModule, Version, LOCKFILE, MANIFEST_FILE,
};
use crate::project::find_project_root;

/// The commands this module owns, in the order the package help lists them.
pub const COMMANDS: &[&str] = &[
    "install", "add", "remove", "update", "search", "tree", "publish",
];

/// The package lifecycle help text, shared by `rb pkg --help` and the direct
/// subcommand `--help` surfaces.
pub fn help_text() -> String {
    let mut out = String::new();
    out.push_str("Package lifecycle commands:\n");
    out.push_str("  rb install <name> [version]  Add and install a package dependency\n");
    out.push_str(
        "  rb add <name> [version]      Add a dependency to redblue.manifest and redblue.lock\n",
    );
    out.push_str("  rb remove <name>             Remove a dependency and re-resolve the lock\n");
    out.push_str("  rb update                    Re-resolve dependencies against the registry\n");
    out.push_str("  rb search <term>             Search the local registry directory\n");
    out.push_str("  rb tree                      Print the dependency tree\n");
    out.push_str("  rb publish                   Publish this project to the local registry\n");
    out.push_str("  rb pkg <command>             Alias for every package command above\n");
    out.push('\n');
    out.push_str("Options:\n");
    out.push_str(
        "  --registry <dir>             Directory containing modules/<name>/<version>/<name>.rb\n",
    );
    out.push_str(
        "  --cache <dir>                Content-addressed cache directory (default: ~/.rb/cache)\n",
    );
    out.push_str("  --help                       Show this help\n");
    out
}

#[derive(Debug, Default)]
struct Options {
    registry: Option<PathBuf>,
    cache: Option<PathBuf>,
    help: bool,
    positionals: Vec<String>,
}

/// Runs one package command. `args[0]` is the subcommand; the remaining
/// arguments are its flags and positionals. The returned text is what the CLI
/// prints on success.
pub fn run(args: &[String]) -> std::result::Result<String, String> {
    let Some((command, rest)) = args.split_first() else {
        return Err(
            "`rb pkg` needs a command: install, add, remove, update, search, tree or publish"
                .to_string(),
        );
    };
    if matches!(command.as_str(), "help" | "--help" | "-h") {
        return Ok(help_text());
    }
    if !COMMANDS.contains(&command.as_str()) {
        return Err(format!(
            "Unknown package command '{}'; expected one of: {}",
            command,
            COMMANDS.join(", ")
        ));
    }
    let options = parse_options(command, rest).map_err(|error| error.to_string())?;
    if options.help {
        return Ok(help_text());
    }
    let outcome = match command.as_str() {
        "install" | "add" => cmd_add(command, &options),
        "remove" => cmd_remove(&options),
        "update" => cmd_update(&options),
        "search" => cmd_search(&options),
        "tree" => cmd_tree(&options),
        "publish" => cmd_publish(&options),
        _ => unreachable!("every command in COMMANDS is dispatched above"),
    };
    outcome.map_err(|error| error.to_string())
}

fn parse_options(command: &str, rest: &[String]) -> Result<Options> {
    let mut options = Options::default();
    let mut index = 0;
    while index < rest.len() {
        let token = &rest[index];
        if token == "--" {
            options
                .positionals
                .extend(rest[index + 1..].iter().cloned());
            break;
        }
        if token == "--help" || token == "-h" {
            options.help = true;
            index += 1;
            continue;
        }
        if token == "--registry" || token == "--cache" {
            let value = rest.get(index + 1).ok_or_else(|| {
                Error::Runtime(
                    format!("rb {command} {token} needs a directory"),
                    Span::unknown(),
                )
            })?;
            if value.is_empty() {
                return Err(Error::Runtime(
                    format!("rb {command} {token} needs a non-empty directory"),
                    Span::unknown(),
                ));
            }
            if token == "--registry" {
                options.registry = Some(PathBuf::from(value));
            } else {
                options.cache = Some(PathBuf::from(value));
            }
            index += 2;
            continue;
        }
        if let Some(value) = token.strip_prefix("--registry=") {
            if value.is_empty() {
                return Err(Error::Runtime(
                    format!("rb {command} --registry needs a non-empty directory"),
                    Span::unknown(),
                ));
            }
            options.registry = Some(PathBuf::from(value));
            index += 1;
            continue;
        }
        if let Some(value) = token.strip_prefix("--cache=") {
            if value.is_empty() {
                return Err(Error::Runtime(
                    format!("rb {command} --cache needs a non-empty directory"),
                    Span::unknown(),
                ));
            }
            options.cache = Some(PathBuf::from(value));
            index += 1;
            continue;
        }
        if token.starts_with('-') && token != "-" {
            return Err(Error::Runtime(
                format!("rb {command} does not take {token}"),
                Span::unknown(),
            ));
        }
        options.positionals.push(token.clone());
        index += 1;
    }
    Ok(options)
}

fn current_project_root() -> Result<PathBuf> {
    let cwd = env::current_dir()
        .map_err(|error| Error::Io(format!("Cannot read the working directory: {error}")))?;
    find_project_root(&cwd).ok_or_else(|| {
        Error::Io(format!(
            "No Redblue project found at or above '{}': redblue.manifest is required",
            cwd.display()
        ))
    })
}

fn optional_project_root() -> Option<PathBuf> {
    let cwd = env::current_dir().ok()?;
    find_project_root(&cwd)
}

fn env_path(keys: &[&str]) -> Option<PathBuf> {
    for key in keys {
        if let Some(value) = env::var_os(key) {
            if !value.is_empty() {
                return Some(PathBuf::from(value));
            }
        }
    }
    None
}

fn registry_root(project: Option<&Path>, options: &Options) -> Result<PathBuf> {
    let root = options
        .registry
        .clone()
        .or_else(|| env_path(&["RB_REGISTRY", "REDBLUE_REGISTRY", "RB_PKG_REGISTRY"]))
        .or_else(|| project.map(Path::to_path_buf))
        .ok_or_else(|| {
            Error::Io(
                "No registry directory: run inside a Redblue project or pass --registry <dir>"
                    .to_string(),
            )
        })?;
    let metadata = fs::metadata(&root).map_err(|error| {
        Error::Io(format!(
            "Registry directory '{}' cannot be read: {error}",
            root.display()
        ))
    })?;
    if !metadata.is_dir() {
        return Err(Error::Io(format!(
            "Registry directory '{}' is not a directory",
            root.display()
        )));
    }
    Ok(root)
}

fn cache_root(project: &Path, options: &Options) -> Result<PathBuf> {
    if let Some(path) = &options.cache {
        return Ok(path.clone());
    }
    if let Some(path) = env_path(&["RB_CACHE_DIR", "RB_PACKAGE_CACHE"]) {
        return Ok(path);
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            Error::Io(format!(
                "Cannot locate the package cache for '{}': set RB_CACHE_DIR to a writable directory",
                project.display()
            ))
        })?;
    Ok(PathBuf::from(home).join(".rb").join("cache"))
}

fn load_manifest(root: &Path) -> Result<(Manifest, String)> {
    let path = root.join(MANIFEST_FILE);
    let text = fs::read_to_string(&path)
        .map_err(|error| Error::Io(format!("Cannot read '{}': {error}", path.display())))?;
    let manifest = manifest::parse_manifest(&text)?;
    let mut seen = BTreeSet::new();
    for dependency in &manifest.dependencies {
        if !seen.insert(dependency.name.as_str()) {
            return Err(Error::Runtime(
                format!(
                    "{MANIFEST_FILE} line {}: dependency '{}' is declared twice; a manifest \
                     names each dependency once",
                    dependency.line, dependency.name
                ),
                Span::unknown(),
            ));
        }
    }
    Ok((manifest, text))
}

/// The versions the current `redblue.lock` pins, read before a command that
/// should not move an already-locked package.
fn locked_versions(root: &Path) -> Result<BTreeMap<String, Version>> {
    let path = root.join(LOCKFILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => {
            return Err(Error::Io(format!(
                "Cannot read '{}': {error}",
                path.display()
            )))
        }
    };
    let mut pins = BTreeMap::new();
    for module in parse_lockfile(&text)? {
        if pins.insert(module.name.clone(), module.version).is_some() {
            return Err(Error::Runtime(
                format!(
                    "{LOCKFILE}: module '{}' is locked more than once; one module has one pin",
                    module.name
                ),
                Span::unknown(),
            ));
        }
    }
    Ok(pins)
}

/// A registry view that keeps an already-locked module at its locked version.
///
/// `rb install`, `rb add`, `rb remove` and `rb tree` read the lock; only
/// `rb update` is allowed to move a `*` or transitive pin to a newly published
/// version. Filtering the versions offered to the resolver keeps that promise
/// for transitive pins too, which a top-level manifest cannot express.
struct PinnedRegistry<'a, R: Registry> {
    inner: &'a R,
    pins: &'a BTreeMap<String, Version>,
}

impl<R: Registry> Registry for PinnedRegistry<'_, R> {
    fn versions(&self, name: &str) -> Vec<Version> {
        let available = self.inner.versions(name);
        match self.pins.get(name) {
            Some(pinned) if available.contains(pinned) => vec![*pinned],
            Some(_) => Vec::new(),
            None => available,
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

fn resolve_pinned(
    manifest: &Manifest,
    registry: &DirRegistry,
    pins: &BTreeMap<String, Version>,
) -> Result<Resolution> {
    let pinned = PinnedRegistry {
        inner: registry,
        pins,
    };
    manifest::resolve(manifest, &pinned)
}

fn requirement_text(requirement: &Requirement) -> String {
    match requirement {
        Requirement::Any => "*".to_string(),
        Requirement::Exact(version) => format!("={version}"),
    }
}

/// Appends one manifest line without rewriting the lines already in `text`.
///
/// A user-authored manifest may carry comments, blank lines and a chosen
/// dependency order. Rewriting it from the parsed fields would silently drop
/// all of those, so only the affected line is appended.
fn append_manifest_line(text: &str, line: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(text.len() + line.len() + newline.len() + 1);
    out.push_str(text);
    let needs_newline = {
        let body = out.strip_prefix('\u{feff}').unwrap_or(&out);
        !body.is_empty() && !body.ends_with('\n')
    };
    if needs_newline {
        out.push_str(newline);
    }
    out.push_str(line);
    out.push_str(newline);
    out
}

/// Removes the 1-based `line` from `text`, leaving every other byte — including
/// comments, blank lines, line endings and ordering — untouched.
fn remove_manifest_line(text: &str, line: usize) -> Option<String> {
    if line == 0 {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut removed = false;
    for (index, raw) in text.split_inclusive('\n').enumerate() {
        if index + 1 == line {
            removed = true;
            continue;
        }
        out.push_str(raw);
    }
    removed.then_some(out)
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<bool> {
    match fs::read(path) {
        Ok(existing) => {
            if existing == bytes {
                return Ok(false);
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => match fs::symlink_metadata(path) {
            Ok(_) => {
                return Err(Error::Io(format!(
                    "Cannot read '{}' before writing: path exists but its contents are \
                     unavailable (for example a dangling symlink)",
                    path.display()
                )))
            }
            Err(metadata_error) if metadata_error.kind() == ErrorKind::NotFound => {}
            Err(metadata_error) => {
                return Err(Error::Io(format!(
                    "Cannot inspect '{}' before writing: {metadata_error}",
                    path.display()
                )))
            }
        },
        Err(error) => {
            return Err(Error::Io(format!(
                "Cannot read '{}' before writing: {error}",
                path.display()
            )))
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            Error::Io(format!(
                "Cannot create directory '{}': {error}",
                parent.display()
            ))
        })?;
    }
    fs::write(path, bytes)
        .map_err(|error| Error::Io(format!("Cannot write '{}': {error}", path.display())))?;
    Ok(true)
}

/// Captures the bytes of every file a write transaction touches so a failed
/// manifest write can restore the lockfile and hydrated project modules too.
struct WriteBackup {
    files: Vec<(PathBuf, Option<Vec<u8>>)>,
}

impl WriteBackup {
    fn new() -> Self {
        Self { files: Vec::new() }
    }

    fn snapshot(&mut self, path: &Path) -> Result<()> {
        if self.files.iter().any(|(saved, _)| saved == path) {
            return Ok(());
        }
        let previous = match fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == ErrorKind::NotFound => match fs::symlink_metadata(path) {
                Ok(_) => {
                    return Err(Error::Io(format!(
                        "Cannot read '{}' before updating the project: path exists but its \
                         contents are unavailable (for example a dangling symlink)",
                        path.display()
                    )))
                }
                Err(metadata_error) if metadata_error.kind() == ErrorKind::NotFound => None,
                Err(metadata_error) => {
                    return Err(Error::Io(format!(
                        "Cannot inspect '{}' before updating the project: {metadata_error}",
                        path.display()
                    )))
                }
            },
            Err(error) => {
                return Err(Error::Io(format!(
                    "Cannot read '{}' before updating the project: {error}",
                    path.display()
                )))
            }
        };
        self.files.push((path.to_path_buf(), previous));
        Ok(())
    }

    fn snapshot_project_files(&mut self, root: &Path, resolution: &Resolution) -> Result<()> {
        for module in resolution.modules() {
            let target = root.join(&module.path);
            self.snapshot(&target)?;
            if let Some(parent) = target.parent() {
                self.snapshot(&parent.join(MANIFEST_FILE))?;
            }
        }
        Ok(())
    }

    fn rollback(self, original: Error) -> Error {
        let mut failures = Vec::new();
        for (path, previous) in self.files.into_iter().rev() {
            let outcome = match previous {
                Some(bytes) => {
                    if fs::read(&path)
                        .map(|current| current == bytes)
                        .unwrap_or(false)
                    {
                        Ok(())
                    } else {
                        fs::write(&path, bytes)
                    }
                }
                None => match fs::remove_file(&path) {
                    Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                    other => other,
                },
            };
            if let Err(error) = outcome {
                failures.push(format!("'{}': {error}", path.display()));
            }
        }
        if failures.is_empty() {
            original
        } else {
            Error::Io(format!(
                "{original}; rollback also failed for {}",
                failures.join(", ")
            ))
        }
    }
}

fn write_lockfile(root: &Path, resolution: &Resolution) -> Result<bool> {
    let path = root.join(LOCKFILE);
    if resolution.modules().next().is_none() {
        return match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(Error::Io(format!(
                "Cannot remove '{}': {error}",
                path.display()
            ))),
        };
    }
    write_if_changed(&path, resolution.lockfile().as_bytes())
}

fn check_package_name(name: &str) -> Result<()> {
    if manifest::is_module_name(name) {
        return Ok(());
    }
    Err(Error::Runtime(
        format!(
            "'{name}' is not a package name: a package name starts with a letter or underscore, \
             holds only letters, digits and underscores, and has no path separator"
        ),
        Span::unknown(),
    ))
}

fn parse_requirement_arg(text: &str) -> Result<Requirement> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(Error::Runtime(
            "a dependency version cannot be empty; write * or a version such as 1.2.3".to_string(),
            Span::unknown(),
        ));
    }
    if trimmed == "*" {
        return Ok(Requirement::Any);
    }
    let version_text = trimmed.strip_prefix('=').unwrap_or(trimmed);
    let version = Version::parse(version_text).map_err(|error| {
        Error::Runtime(
            format!(
                "Cannot use version '{text}' for a dependency: {}",
                error.message()
            ),
            Span::unknown(),
        )
    })?;
    Ok(Requirement::Exact(version))
}

fn parse_package_spec(command: &str, positionals: &[String]) -> Result<(String, Requirement)> {
    if positionals.is_empty() {
        return Err(Error::Runtime(
            format!(
                "rb {command} needs a package name, as in `rb {command} Foo` or `rb {command} Foo 1.2.3`"
            ),
            Span::unknown(),
        ));
    }
    if positionals.len() > 2 {
        return Err(Error::Runtime(
            format!("rb {command} takes one package name and at most one version"),
            Span::unknown(),
        ));
    }
    let first = &positionals[0];
    let (name, inline_version) = if let Some((name, version)) = first.split_once('@') {
        (name, Some(version))
    } else if let Some((name, version)) = first.split_once('=') {
        (name, Some(version))
    } else {
        (first.as_str(), None)
    };
    if inline_version.is_some() && positionals.len() > 1 {
        return Err(Error::Runtime(
            format!(
                "rb {command} was given a version twice: both in '{first}' and in '{}'",
                positionals[1]
            ),
            Span::unknown(),
        ));
    }
    check_package_name(name)?;
    let version_text = match (inline_version, positionals.get(1)) {
        (Some(version), _) => Some(version),
        (None, Some(version)) => Some(version.as_str()),
        (None, None) => None,
    };
    let requirement = match version_text {
        Some(text) => parse_requirement_arg(text)?,
        None => Requirement::Any,
    };
    Ok((name.to_string(), requirement))
}

fn module_manifest_path(registry_root: &Path, name: &str, version: &Version) -> PathBuf {
    registry_root
        .join("modules")
        .join(name)
        .join(version.to_string())
        .join(MANIFEST_FILE)
}

fn verify_existing_cache_file(path: &Path, bytes: &[u8], digest: &str, name: &str) -> Result<()> {
    match fs::read(path) {
        Ok(existing) => {
            if existing != bytes {
                return Err(Error::Runtime(
                    format!(
                        "Cache entry '{}' for module '{name}' does not match its content address \
                         {digest}",
                        path.display()
                    ),
                    Span::unknown(),
                ));
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => match fs::symlink_metadata(path) {
            Ok(_) => {
                return Err(Error::Io(format!(
                    "Cannot read cache entry '{}' for module '{name}': path exists but its \
                     contents are unavailable (for example a dangling symlink)",
                    path.display()
                )))
            }
            Err(metadata_error) if metadata_error.kind() == ErrorKind::NotFound => {}
            Err(metadata_error) => {
                return Err(Error::Io(format!(
                    "Cannot inspect cache entry '{}' for module '{name}': {metadata_error}",
                    path.display()
                )))
            }
        },
        Err(error) => {
            return Err(Error::Io(format!(
                "Cannot read cache entry '{}' for module '{name}': {error}",
                path.display()
            )))
        }
    }
    Ok(())
}

fn ensure_cache_file(path: &Path, bytes: &[u8], digest: &str, name: &str) -> Result<()> {
    verify_existing_cache_file(path, bytes, digest, name)?;
    write_if_changed(path, bytes)?;
    Ok(())
}

fn same_directory(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

struct StagedModule<'a> {
    module: &'a ResolvedModule,
    bytes: Vec<u8>,
    manifest: Option<Vec<u8>>,
    cache_hex: Option<String>,
}

fn hydrate(
    project_root: &Path,
    registry_root: &Path,
    resolution: &Resolution,
    cache: &Path,
) -> Result<()> {
    let registry_is_project = same_directory(registry_root, project_root);
    // Read and validate every module (and its manifest) before touching the
    // cache or the project tree. A tampered cache entry must refuse the
    // command without writing anything, including cache entries for earlier
    // modules in the same resolution.
    let mut staged: Vec<StagedModule<'_>> = Vec::new();
    for module in resolution.modules() {
        let source = registry_root.join(&module.path);
        let bytes = fs::read(&source).map_err(|error| {
            Error::Io(format!(
                "Cannot read module '{}' at '{}': {error}",
                module.name,
                source.display()
            ))
        })?;
        let source_manifest = module_manifest_path(registry_root, &module.name, &module.version);
        let manifest_bytes = if module.manifest.is_some() {
            Some(fs::read(&source_manifest).map_err(|error| {
                Error::Io(format!(
                    "Cannot read manifest '{}' for module '{}': {error}",
                    source_manifest.display(),
                    module.name
                ))
            })?)
        } else {
            None
        };
        let cache_hex = match &module.digest {
            Some(digest) => Some(
                digest
                    .strip_prefix("sha256:")
                    .ok_or_else(|| {
                        Error::Runtime(
                            format!(
                                "Resolved module '{}' has malformed content digest '{digest}'",
                                module.name
                            ),
                            Span::unknown(),
                        )
                    })?
                    .to_string(),
            ),
            None => None,
        };
        staged.push(StagedModule {
            module,
            bytes,
            manifest: manifest_bytes,
            cache_hex,
        });
    }

    // Validate every existing cache entry before creating or writing any
    // missing one, so a tampered later entry cannot leave earlier entries
    // behind after a refused command.
    for staged_module in &staged {
        let (Some(hex), Some(digest)) = (&staged_module.cache_hex, &staged_module.module.digest)
        else {
            continue;
        };
        let entry_dir = cache.join(hex);
        verify_existing_cache_file(
            &entry_dir.join(format!("{}.rb", staged_module.module.name)),
            &staged_module.bytes,
            digest,
            &staged_module.module.name,
        )?;
        if let Some(manifest_bytes) = &staged_module.manifest {
            verify_existing_cache_file(
                &entry_dir.join(MANIFEST_FILE),
                manifest_bytes,
                digest,
                &staged_module.module.name,
            )?;
        }
    }

    for staged_module in &staged {
        let (Some(hex), Some(digest)) = (&staged_module.cache_hex, &staged_module.module.digest)
        else {
            continue;
        };
        let entry_dir = cache.join(hex);
        fs::create_dir_all(&entry_dir).map_err(|error| {
            Error::Io(format!(
                "Cannot create cache directory '{}': {error}",
                entry_dir.display()
            ))
        })?;
        ensure_cache_file(
            &entry_dir.join(format!("{}.rb", staged_module.module.name)),
            &staged_module.bytes,
            digest,
            &staged_module.module.name,
        )?;
        if let Some(manifest_bytes) = &staged_module.manifest {
            ensure_cache_file(
                &entry_dir.join(MANIFEST_FILE),
                manifest_bytes,
                digest,
                &staged_module.module.name,
            )?;
        }
    }

    if registry_is_project {
        return Ok(());
    }

    // When resolving against a registry outside the project, the lockfile
    // paths are relative to the project root and the runtime reads them
    // there, so install the resolved files into the project too.
    for StagedModule {
        module,
        bytes,
        manifest,
        cache_hex: _,
    } in staged
    {
        let target = project_root.join(&module.path);
        write_if_changed(&target, &bytes)?;
        let target_manifest = target
            .parent()
            .map(|parent| parent.join(MANIFEST_FILE))
            .ok_or_else(|| {
                Error::Io(format!(
                    "Module path '{}' has no parent directory",
                    module.path
                ))
            })?;
        if let Some(manifest_bytes) = manifest {
            write_if_changed(&target_manifest, &manifest_bytes)?;
        } else {
            match fs::remove_file(&target_manifest) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(Error::Io(format!(
                        "Cannot remove stale module manifest '{}': {error}",
                        target_manifest.display()
                    )))
                }
            }
        }
    }
    Ok(())
}

fn cmd_add(command: &str, options: &Options) -> Result<String> {
    let root = current_project_root()?;
    let (mut manifest, manifest_text) = load_manifest(&root)?;
    let (name, requirement) = parse_package_spec(command, &options.positionals)?;
    let registry_root = registry_root(Some(&root), options)?;
    let registry = DirRegistry::new(&registry_root);
    let pins = locked_versions(&root)?;

    // Honour the existing lock for the graph already declared before adding a
    // new pin, so an add cannot silently re-bless changed module bytes and
    // cannot move an unrelated locked dependency to a newly published version.
    let existing_resolution = resolve_pinned(&manifest, &registry, &pins)?;
    check_lockfile(&root, &existing_resolution)?;

    let existing_requirement = manifest
        .dependencies
        .iter()
        .find(|dependency| dependency.name == name)
        .map(|dependency| dependency.requirement.clone());
    let existed = existing_requirement.is_some();
    let mut changed = false;
    if let Some(existing_requirement) = existing_requirement {
        if existing_requirement != requirement {
            return Err(Error::Runtime(
                format!(
                    "Dependency '{name}' is already declared in {MANIFEST_FILE} as {}; remove \
                     it with `rb remove {name}` before choosing {}",
                    requirement_text(&existing_requirement),
                    requirement_text(&requirement)
                ),
                Span::unknown(),
            ));
        }
    } else {
        let line = manifest
            .dependencies
            .iter()
            .map(|dependency| dependency.line)
            .max()
            .unwrap_or(0)
            + 1;
        manifest.dependencies.push(Dependency {
            name: name.clone(),
            requirement: requirement.clone(),
            line,
        });
        changed = true;
    }

    let resolution = resolve_pinned(&manifest, &registry, &pins)?;
    let cache = cache_root(&root, options)?;
    let updated_manifest = if changed {
        Some(append_manifest_line(
            &manifest_text,
            &format!("dependency {name} {}", requirement_text(&requirement)),
        ))
    } else {
        None
    };
    let mut backup = WriteBackup::new();
    let write = (|| -> Result<()> {
        backup.snapshot_project_files(&root, &resolution)?;
        backup.snapshot(&root.join(LOCKFILE))?;
        if updated_manifest.is_some() {
            backup.snapshot(&root.join(MANIFEST_FILE))?;
        }
        hydrate(&root, &registry_root, &resolution, &cache)?;
        write_lockfile(&root, &resolution)?;
        if let Some(text) = &updated_manifest {
            write_if_changed(&root.join(MANIFEST_FILE), text.as_bytes())?;
        }
        Ok(())
    })();
    if let Err(error) = write {
        return Err(backup.rollback(error));
    }

    let verb = if existed {
        "Already installed"
    } else if command == "add" {
        "Added"
    } else {
        "Installed"
    };
    Ok(format!(
        "{verb} {name} {}\n",
        requirement_text(&requirement)
    ))
}

fn cmd_remove(options: &Options) -> Result<String> {
    let root = current_project_root()?;
    let (mut manifest, manifest_text) = load_manifest(&root)?;
    if options.positionals.len() != 1 {
        return Err(Error::Runtime(
            "rb remove needs exactly one package name, as in `rb remove Foo`".to_string(),
            Span::unknown(),
        ));
    }
    let name = &options.positionals[0];
    check_package_name(name)?;
    let Some(removed_line) = manifest
        .dependencies
        .iter()
        .find(|dependency| dependency.name.as_str() == name.as_str())
        .map(|dependency| dependency.line)
    else {
        return Ok(format!(
            "Dependency {name} is not declared in {MANIFEST_FILE}; nothing to remove\n"
        ));
    };
    let registry_root = registry_root(Some(&root), options)?;
    let registry = DirRegistry::new(&registry_root);
    let pins = locked_versions(&root)?;
    manifest
        .dependencies
        .retain(|dependency| dependency.name.as_str() != name.as_str());

    let resolution = if manifest.dependencies.is_empty() {
        Resolution::default()
    } else {
        resolve_pinned(&manifest, &registry, &pins)?
    };
    check_lockfile_remaining(&root, &resolution)?;
    let rendered = remove_manifest_line(&manifest_text, removed_line).ok_or_else(|| {
        Error::Runtime(
            format!(
                "Cannot rewrite {MANIFEST_FILE}: dependency '{name}' was declared on line \
                 {removed_line}, which is not present in the file"
            ),
            Span::unknown(),
        )
    })?;
    let cache = cache_root(&root, options)?;
    let mut backup = WriteBackup::new();
    let write = (|| -> Result<()> {
        backup.snapshot_project_files(&root, &resolution)?;
        backup.snapshot(&root.join(LOCKFILE))?;
        backup.snapshot(&root.join(MANIFEST_FILE))?;
        if !manifest.dependencies.is_empty() {
            hydrate(&root, &registry_root, &resolution, &cache)?;
        }
        write_lockfile(&root, &resolution)?;
        write_if_changed(&root.join(MANIFEST_FILE), rendered.as_bytes())?;
        Ok(())
    })();
    if let Err(error) = write {
        return Err(backup.rollback(error));
    }
    Ok(format!("Removed {name}\n"))
}

fn cmd_update(options: &Options) -> Result<String> {
    if !options.positionals.is_empty() {
        return Err(Error::Runtime(
            "rb update takes no package names; it re-resolves every declared dependency"
                .to_string(),
            Span::unknown(),
        ));
    }
    let root = current_project_root()?;
    let (manifest, _) = load_manifest(&root)?;
    let mut registry_root_for_hydrate = None;
    let resolution = if manifest.dependencies.is_empty() {
        Resolution::default()
    } else {
        let registry_root = registry_root(Some(&root), options)?;
        let registry = DirRegistry::new(&registry_root);
        // Update is the one command allowed to move a `*` or transitive pin
        // to a newly published version.
        let resolution = manifest::resolve(&manifest, &registry)?;
        registry_root_for_hydrate = Some(registry_root);
        resolution
    };
    let cache = if registry_root_for_hydrate.is_some() {
        Some(cache_root(&root, options)?)
    } else {
        None
    };
    let mut backup = WriteBackup::new();
    let write = (|| -> Result<bool> {
        backup.snapshot(&root.join(LOCKFILE))?;
        backup.snapshot_project_files(&root, &resolution)?;
        if let (Some(registry_root), Some(cache)) = (&registry_root_for_hydrate, &cache) {
            hydrate(&root, registry_root, &resolution, cache)?;
        }
        write_lockfile(&root, &resolution)
    })();
    let changed = match write {
        Ok(changed) => changed,
        Err(error) => return Err(backup.rollback(error)),
    };
    let count = resolution.modules().count();
    if changed {
        Ok(format!("Updated {count} module(s)\n"))
    } else {
        Ok(format!("Already up to date: {count} module(s)\n"))
    }
}

fn cmd_search(options: &Options) -> Result<String> {
    if options.positionals.len() != 1 {
        return Err(Error::Runtime(
            "rb search needs exactly one search term, as in `rb search json`".to_string(),
            Span::unknown(),
        ));
    }
    let term = &options.positionals[0];
    let project = optional_project_root();
    let root = registry_root(project.as_deref(), options)?;
    let modules_dir = root.join("modules");
    let registry = DirRegistry::new(&root);
    let lower_term = term.to_lowercase();
    let mut names = Vec::new();
    match fs::read_dir(&modules_dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|error| {
                    Error::Io(format!(
                        "Cannot read registry directory '{}': {error}",
                        modules_dir.display()
                    ))
                })?;
                if !entry.path().is_dir() {
                    continue;
                }
                let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                if manifest::is_module_name(&name) && name.to_lowercase().contains(&lower_term) {
                    names.push(name);
                }
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            return Err(Error::Io(format!(
                "Cannot read registry modules directory '{}': {error}",
                modules_dir.display()
            )))
        }
    }
    names.sort();
    names.dedup();
    if names.is_empty() {
        return Ok(format!("No packages matching '{term}'\n"));
    }
    let mut out = String::new();
    for name in names {
        let versions = registry.versions(&name);
        let labels: Vec<String> = versions.iter().map(Version::to_string).collect();
        if labels.is_empty() {
            out.push_str(&format!("{name}\n"));
        } else {
            out.push_str(&format!("{name} {}\n", labels.join(", ")));
        }
    }
    Ok(out)
}

fn render_dependencies(
    dependencies: &[Dependency],
    resolution: &Resolution,
    prefix: &str,
    seen: &mut BTreeSet<String>,
    rendered: &mut BTreeSet<String>,
    out: &mut String,
) -> Result<()> {
    let mut sorted: Vec<&Dependency> = dependencies.iter().collect();
    sorted.sort_by(|left, right| left.name.cmp(&right.name));
    let count = sorted.len();
    for (index, dependency) in sorted.iter().enumerate() {
        let last = index + 1 == count;
        let connector = if last { "└── " } else { "├── " };
        if seen.contains(&dependency.name) {
            out.push_str(&format!("{prefix}{connector}{} (cycle)\n", dependency.name));
            continue;
        }
        let Some(module) = resolution.module(&dependency.name) else {
            return Err(Error::Runtime(
                format!(
                    "Dependency '{}' is declared but unresolved: no resolution entry records \
                     it; re-resolve the project against the registry",
                    dependency.name
                ),
                Span::unknown(),
            ));
        };
        if rendered.contains(&module.name) {
            out.push_str(&format!(
                "{prefix}{connector}{} {} (already shown)\n",
                module.name, module.version
            ));
            continue;
        }
        out.push_str(&format!(
            "{prefix}{connector}{} {}\n",
            module.name, module.version
        ));
        let child_prefix = format!("{prefix}{}", if last { "    " } else { "│   " });
        seen.insert(module.name.clone());
        if let Some(manifest) = &module.manifest {
            render_dependencies(
                &manifest.dependencies,
                resolution,
                &child_prefix,
                seen,
                rendered,
                out,
            )?;
        }
        seen.remove(&module.name);
        rendered.insert(module.name.clone());
    }
    Ok(())
}

fn cmd_tree(options: &Options) -> Result<String> {
    if !options.positionals.is_empty() {
        return Err(Error::Runtime(
            "rb tree takes no package names; it prints the current project's dependency tree"
                .to_string(),
            Span::unknown(),
        ));
    }
    let root = current_project_root()?;
    let (manifest, _) = load_manifest(&root)?;
    let resolution = if manifest.dependencies.is_empty() {
        Resolution::default()
    } else {
        let registry_root = registry_root(Some(&root), options)?;
        let registry = DirRegistry::new(&registry_root);
        let pins = locked_versions(&root)?;
        resolve_pinned(&manifest, &registry, &pins)?
    };
    check_lockfile(&root, &resolution)?;
    let label = match (&manifest.name, &manifest.version) {
        (Some(name), Some(version)) => format!("{name} {version}"),
        (Some(name), None) => name.clone(),
        (None, Some(version)) => format!("project {version}"),
        (None, None) => "project".to_string(),
    };
    let mut out = format!("{label}\n");
    let mut seen = BTreeSet::new();
    let mut rendered = BTreeSet::new();
    render_dependencies(
        &manifest.dependencies,
        &resolution,
        "",
        &mut seen,
        &mut rendered,
        &mut out,
    )?;
    Ok(out)
}

fn cmd_publish(options: &Options) -> Result<String> {
    if !options.positionals.is_empty() {
        return Err(Error::Runtime(
            "rb publish takes no package name; it publishes the current project".to_string(),
            Span::unknown(),
        ));
    }
    let root = current_project_root()?;
    let (manifest, manifest_text) = load_manifest(&root)?;
    let name = manifest.name.clone().ok_or_else(|| {
        Error::Runtime(
            format!("Cannot publish: {MANIFEST_FILE} declares no name"),
            Span::unknown(),
        )
    })?;
    let version = *manifest.version.as_ref().ok_or_else(|| {
        Error::Runtime(
            format!("Cannot publish: {MANIFEST_FILE} declares no version"),
            Span::unknown(),
        )
    })?;
    let candidates = [
        root.join("src").join(format!("{name}.rb")),
        root.join("src").join("main.rb"),
        root.join(format!("{name}.rb")),
        root.join("main.rb"),
    ];
    let source = candidates
        .iter()
        .find(|path| path.is_file())
        .ok_or_else(|| {
            Error::Runtime(
                format!(
                    "Cannot publish '{name}': no source file at 'src/{name}.rb', \
                     'src/main.rb', '{name}.rb' or 'main.rb'"
                ),
                Span::unknown(),
            )
        })?;
    let source_bytes = fs::read(source)
        .map_err(|error| Error::Io(format!("Cannot read '{}': {error}", source.display())))?;
    let registry_root = registry_root(Some(&root), options)?;
    let target_dir = registry_root
        .join("modules")
        .join(&name)
        .join(version.to_string());
    let target_file = target_dir.join(format!("{name}.rb"));
    let target_manifest = target_dir.join(MANIFEST_FILE);
    let module_present = match fs::symlink_metadata(&target_file) {
        Ok(_) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => {
            return Err(Error::Io(format!(
                "Cannot inspect published module '{}': {error}",
                target_file.display()
            )))
        }
    };
    let manifest_present = match fs::symlink_metadata(&target_manifest) {
        Ok(_) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => {
            return Err(Error::Io(format!(
                "Cannot inspect published manifest '{}': {error}",
                target_manifest.display()
            )))
        }
    };
    if module_present || manifest_present {
        if !module_present {
            return Err(Error::Runtime(
                format!(
                    "Cannot publish '{name}' {version}: '{}' exists but its module '{}' is \
                     missing; the published version directory is incomplete — remove it before \
                     publishing again",
                    target_manifest.display(),
                    target_file.display()
                ),
                Span::unknown(),
            ));
        }
        if !manifest_present {
            return Err(Error::Runtime(
                format!(
                    "Cannot publish '{name}' {version}: '{}' exists but its manifest '{}' is \
                     missing; the published version directory is incomplete — remove it before \
                     publishing again",
                    target_file.display(),
                    target_manifest.display()
                ),
                Span::unknown(),
            ));
        }
        let existing = fs::read(&target_file).map_err(|error| {
            Error::Io(format!(
                "Cannot read published module '{}': {error}",
                target_file.display()
            ))
        })?;
        let existing_manifest = fs::read(&target_manifest).map_err(|error| {
            Error::Io(format!(
                "Cannot read published manifest '{}': {error}",
                target_manifest.display()
            ))
        })?;
        if existing == source_bytes && existing_manifest == manifest_text.as_bytes() {
            return Ok(format!("Already published {name} {version}\n"));
        }
        return Err(Error::Runtime(
            format!(
                "Cannot publish '{name}' {version}: '{}' is already published with different \
                 contents; bump the package version",
                target_dir.display()
            ),
            Span::unknown(),
        ));
    }
    let mut backup = WriteBackup::new();
    let write = (|| -> Result<()> {
        backup.snapshot(&target_file)?;
        backup.snapshot(&target_manifest)?;
        write_if_changed(&target_file, &source_bytes)?;
        write_if_changed(&target_manifest, manifest_text.as_bytes())?;
        Ok(())
    })();
    if let Err(error) = write {
        return Err(backup.rollback(error));
    }
    Ok(format!(
        "Published {name} {version} to {}\n",
        target_dir.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_tree_reports_declared_dependency_missing_from_resolution() {
        let dependencies = vec![Dependency {
            name: "Foo".to_string(),
            requirement: Requirement::Any,
            line: 1,
        }];
        let mut seen = BTreeSet::new();
        let mut rendered = BTreeSet::new();
        let mut out = String::new();
        let error = render_dependencies(
            &dependencies,
            &Resolution::default(),
            "",
            &mut seen,
            &mut rendered,
            &mut out,
        )
        .expect_err("a declared dependency with no resolution entry must be refused");
        let message = error.to_string();
        assert!(
            message.contains("Foo") && message.contains("unresolved"),
            "the refusal should name the unresolved dependency, got: {message}"
        );
    }
}
