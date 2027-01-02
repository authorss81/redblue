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
    LockedModule, Manifest, Registry, Requirement, Resolution, ResolvedModule, Version, LOCKFILE,
    MANIFEST_FILE,
};
use crate::project::find_project_root;
use crate::registry::{self, RemoteRegistry, TrustedKeys};
use crate::value::{Fields, Value, ValueKind};

/// The commands this module owns, in the order the package help lists them.
pub const COMMANDS: &[&str] = &[
    "install", "add", "remove", "update", "search", "list", "info", "tree", "publish", "audit",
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
    out.push_str(
        "  rb search --category <domain> List packages in a domain (data, web, net, crypto, math, sys, cli, ai, media)\n",
    );
    out.push_str("  rb pkg list --kind <domain>  Alias for category discovery\n");
    out.push_str("  rb pkg info <name> [--version V] Show versions, dependencies and provenance\n");
    out.push_str("  rb tree                      Print the dependency tree\n");
    out.push_str("  rb publish                   Publish this project to the local registry\n");
    out.push_str(
        "  rb audit                     Check redblue.lock against yanked/CVE advisories\n",
    );
    out.push_str("  rb pkg <command>             Alias for every package command above\n");
    out.push('\n');
    out.push_str("Options:\n");
    out.push_str(
        "  --registry <dir>             Directory containing modules/<name>/<version>/<name>.rb\n",
    );
    out.push_str(
        "  --cache <dir>                Content-addressed cache directory (default: ~/.rb/cache)\n",
    );
    out.push_str(
        "  --offline                    Resolve only from the local cache; never touch the network\n",
    );
    out.push_str(
        "  --frozen                     Require redblue.lock to match exactly; implies --offline\n",
    );
    out.push_str(
        "  --allow-unofficial            Allow a package name close to a verified package\n",
    );
    out.push_str("  --advisories <path>           Advisory index file/directory for `rb audit`\n");
    out.push_str("  --category <domain>           Filter package discovery by domain\n");
    out.push_str("  --kind <domain>               Domain filter for `rb pkg list`\n");
    out.push_str("  --limit <n>                   Limit package discovery results\n");
    out.push_str("  --version <v>                 Select a package version for `rb pkg info`\n");
    out.push_str("  --json                        Emit deterministic machine-readable JSON\n");
    out.push_str(
        "  --trusted-key <key|file>      Pin an Ed25519 provenance public key (repeatable; also RB_TRUSTED_KEYS or redblue.trust)\n",
    );
    out.push_str("  --help                       Show this help\n");
    out
}

#[derive(Debug, Default)]
struct Options {
    registry: Option<PathBuf>,
    cache: Option<PathBuf>,
    offline: bool,
    frozen: bool,
    allow_unofficial: bool,
    advisories: Option<PathBuf>,
    trusted_keys: Vec<String>,
    category: Option<String>,
    json: bool,
    limit: Option<usize>,
    version: Option<String>,
    help: bool,
    positionals: Vec<String>,
}

/// Runs one package command. `args[0]` is the subcommand; the remaining
/// arguments are its flags and positionals. The returned text is what the CLI
/// prints on success.
pub fn run(args: &[String]) -> std::result::Result<String, String> {
    let Some((command, rest)) = args.split_first() else {
        return Err(
            "`rb pkg` needs a command: install, add, remove, update, search, list, info, tree, \
             publish or audit"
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
        "list" => cmd_list(&options),
        "info" => cmd_info(&options),
        "tree" => cmd_tree(&options),
        "publish" => cmd_publish(&options),
        "audit" => cmd_audit(&options),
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
        if token == "--offline" {
            options.offline = true;
            index += 1;
            continue;
        }
        if token == "--frozen" {
            options.frozen = true;
            index += 1;
            continue;
        }
        if token == "--allow-unofficial" {
            options.allow_unofficial = true;
            index += 1;
            continue;
        }
        if token == "--json" {
            if !matches!(command, "search" | "list" | "info") {
                return Err(Error::Runtime(
                    format!("rb {command} does not take --json"),
                    Span::unknown(),
                ));
            }
            options.json = true;
            index += 1;
            continue;
        }
        if matches!(token.as_str(), "--category" | "--kind") {
            if !matches!(command, "search" | "list") {
                return Err(Error::Runtime(
                    format!("rb {command} does not take {token}"),
                    Span::unknown(),
                ));
            }
            let value = rest.get(index + 1).ok_or_else(|| {
                Error::Runtime(
                    format!("rb {command} {token} needs a package domain"),
                    Span::unknown(),
                )
            })?;
            if value.is_empty() || value.starts_with('-') {
                return Err(Error::Runtime(
                    format!("rb {command} {token} needs a non-empty package domain"),
                    Span::unknown(),
                ));
            }
            options.category = Some(value.to_ascii_lowercase());
            index += 2;
            continue;
        }
        if let Some(value) = token
            .strip_prefix("--category=")
            .or_else(|| token.strip_prefix("--kind="))
        {
            if !matches!(command, "search" | "list") {
                let flag = if token.starts_with("--kind") {
                    "--kind"
                } else {
                    "--category"
                };
                return Err(Error::Runtime(
                    format!("rb {command} does not take {flag}"),
                    Span::unknown(),
                ));
            }
            if value.is_empty() || value.starts_with('-') {
                return Err(Error::Runtime(
                    format!("rb {command} {token} needs a non-empty package domain"),
                    Span::unknown(),
                ));
            }
            options.category = Some(value.to_ascii_lowercase());
            index += 1;
            continue;
        }
        if token == "--limit" || token.starts_with("--limit=") {
            if !matches!(command, "search" | "list") {
                return Err(Error::Runtime(
                    format!("rb {command} does not take --limit"),
                    Span::unknown(),
                ));
            }
            let value = if let Some(value) = token.strip_prefix("--limit=") {
                value.to_string()
            } else {
                let value = rest.get(index + 1).ok_or_else(|| {
                    Error::Runtime(
                        format!("rb {command} --limit needs a non-negative number"),
                        Span::unknown(),
                    )
                })?;
                index += 1;
                value.clone()
            };
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(Error::Runtime(
                    format!("rb {command} --limit '{value}' is not a non-negative number"),
                    Span::unknown(),
                ));
            }
            options.limit = Some(value.parse::<usize>().map_err(|_| {
                Error::Runtime(
                    format!("rb {command} --limit '{value}' is out of range"),
                    Span::unknown(),
                )
            })?);
            index += 1;
            continue;
        }
        if token == "--version" || token.starts_with("--version=") {
            if command != "info" {
                return Err(Error::Runtime(
                    format!("rb {command} does not take --version"),
                    Span::unknown(),
                ));
            }
            let value = if let Some(value) = token.strip_prefix("--version=") {
                value.to_string()
            } else {
                let value = rest.get(index + 1).ok_or_else(|| {
                    Error::Runtime(
                        format!("rb {command} --version needs a version such as 1.0.0"),
                        Span::unknown(),
                    )
                })?;
                index += 1;
                value.clone()
            };
            if value.is_empty() || value.starts_with('-') {
                return Err(Error::Runtime(
                    format!("rb {command} --version needs a non-empty version"),
                    Span::unknown(),
                ));
            }
            options.version = Some(value);
            index += 1;
            continue;
        }
        if token == "--advisories" || token == "--advisory-index" {
            let value = rest.get(index + 1).ok_or_else(|| {
                Error::Runtime(
                    format!("rb {command} {token} needs a path"),
                    Span::unknown(),
                )
            })?;
            if value.is_empty() {
                return Err(Error::Runtime(
                    format!("rb {command} {token} needs a non-empty path"),
                    Span::unknown(),
                ));
            }
            options.advisories = Some(PathBuf::from(value));
            index += 2;
            continue;
        }
        if let Some(value) = token
            .strip_prefix("--advisories=")
            .or_else(|| token.strip_prefix("--advisory-index="))
        {
            if value.is_empty() {
                return Err(Error::Runtime(
                    format!("rb {command} {token} needs a non-empty path"),
                    Span::unknown(),
                ));
            }
            options.advisories = Some(PathBuf::from(value));
            index += 1;
            continue;
        }
        if matches!(
            token.as_str(),
            "--trusted-key" | "--trust-key" | "--trusted-keys" | "--trusted-keys-file"
        ) {
            let value = rest.get(index + 1).ok_or_else(|| {
                Error::Runtime(
                    format!("rb {command} {token} needs a public key or key file"),
                    Span::unknown(),
                )
            })?;
            if value.is_empty() {
                return Err(Error::Runtime(
                    format!("rb {command} {token} needs a non-empty key or key file"),
                    Span::unknown(),
                ));
            }
            options.trusted_keys.push(value.clone());
            index += 2;
            continue;
        }
        if let Some(value) = token
            .strip_prefix("--trusted-key=")
            .or_else(|| token.strip_prefix("--trust-key="))
            .or_else(|| token.strip_prefix("--trusted-keys="))
            .or_else(|| token.strip_prefix("--trusted-keys-file="))
        {
            if value.is_empty() {
                return Err(Error::Runtime(
                    format!("rb {command} {token} needs a non-empty key or key file"),
                    Span::unknown(),
                ));
            }
            options.trusted_keys.push(value.to_string());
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
    project_root_in(&cwd)
}

/// The project root for package commands: only a `redblue.manifest` marks the
/// root here, never a bare package marker such as an unrelated JavaScript
/// directory's `package.json`.
fn project_root_in(cwd: &Path) -> Result<PathBuf> {
    find_project_root(cwd).ok_or_else(|| {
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

enum RegistryLocation {
    Directory(PathBuf),
    Remote(String),
}

fn registry_location(project: Option<&Path>, options: &Options) -> Result<RegistryLocation> {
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
    let text = root.to_string_lossy();
    if text.starts_with("https://") || text.starts_with("http://") {
        return Ok(RegistryLocation::Remote(text.into_owned()));
    }
    if text.contains("://") {
        return Err(Error::Runtime(
            format!(
                "Registry URL '{text}' is unsupported: use https:// (or http:// for a local                  mirror or test server)"
            ),
            Span::unknown(),
        ));
    }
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
    Ok(RegistryLocation::Directory(root))
}

fn registry_root(project: Option<&Path>, options: &Options) -> Result<PathBuf> {
    match registry_location(project, options)? {
        RegistryLocation::Directory(root) => Ok(root),
        RegistryLocation::Remote(url) => Err(Error::Runtime(
            format!("This command needs a local registry directory, not the remote URL '{url}'"),
            Span::unknown(),
        )),
    }
}

enum CliRegistry {
    Directory {
        registry: DirRegistry,
        is_project: bool,
    },
    Remote(Box<RemoteRegistry>),
}

impl CliRegistry {
    fn is_project(&self) -> bool {
        match self {
            CliRegistry::Directory { is_project, .. } => *is_project,
            CliRegistry::Remote(_) => false,
        }
    }
}

impl Registry for CliRegistry {
    fn versions(&self, name: &str) -> Vec<Version> {
        match self {
            CliRegistry::Directory { registry, .. } => registry.versions(name),
            CliRegistry::Remote(registry) => registry.versions(name),
        }
    }

    fn module_path(&self, name: &str, version: &Version) -> Option<String> {
        match self {
            CliRegistry::Directory { registry, .. } => registry.module_path(name, version),
            CliRegistry::Remote(registry) => registry.module_path(name, version),
        }
    }

    fn module_manifest(&self, name: &str, version: &Version) -> Option<String> {
        match self {
            CliRegistry::Directory { registry, .. } => registry.module_manifest(name, version),
            CliRegistry::Remote(registry) => registry.module_manifest(name, version),
        }
    }

    fn module_contents(&self, name: &str, version: &Version) -> Option<Vec<u8>> {
        match self {
            CliRegistry::Directory { registry, .. } => registry.module_contents(name, version),
            CliRegistry::Remote(registry) => registry.module_contents(name, version),
        }
    }

    fn malformed_versions(&self, name: &str) -> Vec<String> {
        match self {
            CliRegistry::Directory { registry, .. } => registry.malformed_versions(name),
            CliRegistry::Remote(registry) => registry.malformed_versions(name),
        }
    }

    fn registry_error(&self) -> Option<Error> {
        match self {
            CliRegistry::Directory { .. } => None,
            CliRegistry::Remote(registry) => registry.registry_error(),
        }
    }
}

fn add_trusted_key_source(keys: &mut TrustedKeys, source: &str, label: &str) -> Result<()> {
    let path = Path::new(source);
    if path.is_file() {
        let loaded = TrustedKeys::from_file(path)
            .map_err(|detail| Error::Runtime(detail, Span::unknown()))?;
        keys.merge(loaded);
        return Ok(());
    }
    if path.is_dir() {
        return Err(Error::Runtime(
            format!("{label} '{source}' is a directory, not a trusted key file or public key"),
            Span::unknown(),
        ));
    }
    keys.add_text(source).map_err(|detail| {
        Error::Runtime(
            format!("{label} '{source}' is not a valid trusted key: {detail}"),
            Span::unknown(),
        )
    })
}

fn load_trusted_keys(project: Option<&Path>, options: &Options) -> Result<TrustedKeys> {
    let mut keys = TrustedKeys::new();
    for source in &options.trusted_keys {
        add_trusted_key_source(&mut keys, source, "trusted key")?;
    }
    for env_key in [
        "RB_TRUSTED_KEYS",
        "REDBLUE_TRUSTED_KEYS",
        "RB_TRUSTED_KEY",
        "RB_PROVENANCE_KEYS",
    ] {
        if let Ok(value) = env::var(env_key) {
            let value = value.trim();
            if !value.is_empty() {
                add_trusted_key_source(&mut keys, value, env_key)?;
            }
        }
    }
    if let Some(project) = project {
        for name in [
            "redblue.trust",
            "trusted_keys.json",
            "trusted-keys.json",
            "redblue.trusted_keys",
        ] {
            let path = project.join(name);
            if path.is_file() {
                let loaded = TrustedKeys::from_file(&path)
                    .map_err(|detail| Error::Runtime(detail, Span::unknown()))?;
                keys.merge(loaded);
            }
        }
    }
    Ok(keys)
}

fn build_registry(
    project: Option<&Path>,
    cache_base: &Path,
    locked: &[LockedModule],
    options: &Options,
) -> Result<CliRegistry> {
    match registry_location(project, options)? {
        RegistryLocation::Directory(path) => {
            let is_project = project
                .map(|project| same_directory(&path, project))
                .unwrap_or(false);
            Ok(CliRegistry::Directory {
                registry: DirRegistry::new(path),
                is_project,
            })
        }
        RegistryLocation::Remote(url) => {
            let cache = cache_root(cache_base, options)?;
            let offline = options.offline || options.frozen;
            let trusted_keys = load_trusted_keys(project, options)?;
            let mut registry = RemoteRegistry::new(url, cache, offline)?;
            registry.set_trusted_keys(trusted_keys);
            registry.set_locked_modules(locked);
            Ok(CliRegistry::Remote(Box::new(registry)))
        }
    }
}

fn read_locked_modules(root: &Path) -> Result<Vec<LockedModule>> {
    let path = root.join(LOCKFILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(Error::Io(format!(
                "Cannot read '{}': {error}",
                path.display()
            )))
        }
    };
    let modules = parse_lockfile(&text)?;
    let mut seen = BTreeSet::new();
    for module in &modules {
        if !seen.insert(module.name.clone()) {
            return Err(Error::Runtime(
                format!(
                    "{LOCKFILE}: module '{}' is locked more than once; one module has one pin",
                    module.name
                ),
                Span::unknown(),
            ));
        }
    }
    Ok(modules)
}

fn pins_from_locked(modules: &[LockedModule]) -> BTreeMap<String, Version> {
    modules
        .iter()
        .map(|module| (module.name.clone(), module.version))
        .collect()
}

/// Refuses a manifest/lock disagreement before `--frozen` resolves anything.
///
/// The full byte-for-byte lock check still runs after resolution. This earlier
/// check catches the common drift a user creates by editing the manifest or
/// lock without touching the registry, so `--frozen` names itself and never
/// reaches for the network merely to discover that the two files disagree.
fn check_frozen_manifest_pins(
    manifest: &Manifest,
    locked: &[LockedModule],
    action: &str,
) -> Result<()> {
    for dependency in &manifest.dependencies {
        let Some(entry) = locked.iter().find(|module| module.name == dependency.name) else {
            return Err(Error::Runtime(
                format!(
                    "Cannot honour --frozen: {MANIFEST_FILE} declares dependency '{}' but \
                     {LOCKFILE} has no entry for it ({action} refused because the manifest \
                     and lock have drifted)",
                    dependency.name
                ),
                Span::unknown(),
            ));
        };
        if !dependency.requirement.matches(&entry.version) {
            return Err(Error::Runtime(
                format!(
                    "Cannot honour --frozen: {MANIFEST_FILE} pins '{}' to {}, but \
                     {LOCKFILE} records {}. The manifest and lock have drifted",
                    dependency.name,
                    dependency.requirement.describe(),
                    entry.version
                ),
                Span::unknown(),
            ));
        }
    }
    if manifest.dependencies.is_empty() && !locked.is_empty() {
        return Err(Error::Runtime(
            format!(
                "Cannot honour --frozen: {MANIFEST_FILE} declares no dependencies but {LOCKFILE} \
                 still records {}. The manifest and lock have drifted",
                locked.len()
            ),
            Span::unknown(),
        ));
    }
    Ok(())
}

fn check_frozen_lock(root: &Path, resolution: &Resolution) -> Result<()> {
    let path = root.join(LOCKFILE);
    let expected = resolution.lockfile();
    let actual = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if resolution.modules().next().is_none() {
                return Ok(());
            }
            return Err(Error::Runtime(
                format!(
                    "Cannot honour --frozen: '{}' is missing, so resolving would write a new \
                     lockfile. Run without --frozen to create it",
                    path.display()
                ),
                Span::unknown(),
            ));
        }
        Err(error) => {
            return Err(Error::Io(format!(
                "Cannot read '{}': {error}",
                path.display()
            )))
        }
    };
    if actual != expected {
        return Err(Error::Runtime(
            format!(
                "Cannot honour --frozen: '{}' does not match this resolution and would change. \
                 Run without --frozen (or delete the lockfile deliberately) to update it",
                path.display()
            ),
            Span::unknown(),
        ));
    }
    Ok(())
}

fn cache_root(project: &Path, options: &Options) -> Result<PathBuf> {
    if let Some(path) = &options.cache {
        if path.is_absolute() {
            return Ok(path.clone());
        }
        let cwd = env::current_dir()
            .map_err(|error| Error::Io(format!("Cannot read the working directory: {error}")))?;
        return Ok(cwd.join(path));
    }
    if let Some(path) = manifest::project_cache_dir(project) {
        return Ok(path);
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

    fn registry_error(&self) -> Option<Error> {
        self.inner.registry_error()
    }
}

fn resolve_pinned<R: Registry>(
    manifest: &Manifest,
    registry: &R,
    pins: &BTreeMap<String, Version>,
) -> Result<Resolution> {
    let pinned = PinnedRegistry {
        inner: registry,
        pins,
    };
    manifest::resolve(manifest, &pinned)
}

fn requirement_text(requirement: &Requirement) -> String {
    requirement.to_string()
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

fn write_cache_pointer(root: &Path, cache: &Path) -> Result<bool> {
    let path = root.join(manifest::CACHE_FILE);
    let text = cache.to_string_lossy().replace('\\', "/");
    write_if_changed(&path, text.as_bytes())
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
    if !matches!(
        trimmed.as_bytes().first(),
        Some(b'*' | b'^' | b'~' | b'<' | b'>' | b'=')
    ) {
        // The CLI positional forms `rb add Foo 1.2.3`, `rb add Foo@1.2.3` and
        // `rb add Foo=1.2.3` name one exact version without the `=` that a
        // manifest line requires. A malformed bare version keeps the version
        // error rather than being reported as an unknown requirement operator.
        return Version::parse(trimmed)
            .map(Requirement::Exact)
            .map_err(|error| {
                Error::Runtime(
                    format!(
                        "Cannot use version '{text}' for a dependency: {}",
                        error.message()
                    ),
                    Span::unknown(),
                )
            });
    }
    Requirement::parse(trimmed)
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
    registry: &impl Registry,
    registry_is_project: bool,
    resolution: &Resolution,
    cache: &Path,
) -> Result<()> {
    // Read and validate every module (and its manifest) before touching the
    // cache or the project tree. A tampered cache entry must refuse the
    // command without writing anything, including cache entries for earlier
    // modules in the same resolution.
    let mut staged: Vec<StagedModule<'_>> = Vec::new();
    for module in resolution.modules() {
        if let Some(error) = registry.registry_error() {
            return Err(error);
        }
        let bytes = registry
            .module_contents(&module.name, &module.version)
            .ok_or_else(|| {
                registry.registry_error().unwrap_or_else(|| {
                    Error::Io(format!(
                        "Cannot read module '{}' at '{}'",
                        module.name, module.path
                    ))
                })
            })?;
        if let Some(error) = registry.registry_error() {
            return Err(error);
        }
        let manifest_bytes = if module.manifest.is_some() {
            let text = registry
                .module_manifest(&module.name, &module.version)
                .ok_or_else(|| {
                    registry.registry_error().unwrap_or_else(|| {
                        Error::Io(format!(
                            "Cannot read manifest for module '{}' at '{}'",
                            module.name, module.path
                        ))
                    })
                })?;
            if let Some(error) = registry.registry_error() {
                return Err(error);
            }
            Some(text.into_bytes())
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

/// Package names already present in a `modules/` directory, sorted for a
/// deterministic suggestion.
fn module_names_in(dir: &Path) -> Vec<String> {
    let mut names = BTreeSet::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if path.is_dir() {
            if manifest::is_module_name(&file_name) {
                names.insert(file_name);
            }
        } else if path.is_file() {
            let stem = file_name
                .strip_suffix(".redblue")
                .or_else(|| file_name.strip_suffix(".rbl"))
                .or_else(|| file_name.strip_suffix(".rb"))
                .unwrap_or("");
            if !stem.is_empty() && manifest::is_module_name(stem) {
                names.insert(stem.to_string());
            }
        }
    }
    names.into_iter().collect()
}

/// The known package names in the registry `registry`, used by the typosquat
/// guard. A local registry enumerates its `modules/` directory; a remote sparse
/// index has no list endpoint, so it checks the target and its one-edit
/// neighbours through the index.
fn registry_package_names(registry: &CliRegistry, target: &str) -> Vec<String> {
    match registry {
        CliRegistry::Directory { registry, .. } => module_names_in(&registry.full_path("modules")),
        CliRegistry::Remote(registry) => registry.typosquat_known_names(target),
    }
}

/// The edit distance between two package names, in characters, when it is at
/// most one. Longer distances return `None` rather than doing needless work.
fn levenshtein_within_one(left: &str, right: &str) -> Option<usize> {
    let left: Vec<char> = left.to_lowercase().chars().collect();
    let right: Vec<char> = right.to_lowercase().chars().collect();
    if left == right {
        return Some(0);
    }
    if left.len().abs_diff(right.len()) > 1 {
        return None;
    }
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    for (i, &lc) in left.iter().enumerate() {
        let mut current = vec![i + 1; right.len() + 1];
        for (j, &rc) in right.iter().enumerate() {
            let cost = usize::from(lc != rc);
            current[j + 1] = (previous[j + 1] + 1)
                .min(current[j] + 1)
                .min(previous[j] + cost);
        }
        previous = current;
    }
    let distance = previous[right.len()];
    (distance <= 1).then_some(distance)
}

fn check_typosquat(known: &[String], target: &str, action: &str, options: &Options) -> Result<()> {
    if options.allow_unofficial
        || known
            .iter()
            .any(|name| name.to_lowercase() == target.to_lowercase())
    {
        return Ok(());
    }
    let mut suggestion: Option<(usize, &String)> = None;
    for name in known {
        if let Some(distance) = levenshtein_within_one(target, name) {
            if distance == 0 {
                // The case-insensitive exact-name check above already allows
                // the target; never report a name as a distance-0 typosquat of
                // a differently-cased verified package.
                return Ok(());
            }
            let better = match suggestion {
                None => true,
                Some((best, best_name)) => {
                    distance < best || (distance == best && name.as_str() < best_name.as_str())
                }
            };
            if better {
                suggestion = Some((distance, name));
            }
        }
    }
    let Some((distance, name)) = suggestion else {
        return Ok(());
    };
    Err(Error::Runtime(
        format!(
            "{action} refused: '{target}' is a typosquat of verified package '{name}' \
             (Levenshtein distance {distance}); use '{name}' instead, or pass \
             --allow-unofficial to allow an unofficial package name"
        ),
        Span::unknown(),
    ))
}

#[derive(Debug, Clone)]
struct Advisory {
    package: Option<String>,
    ids: Vec<String>,
    versions: Vec<Version>,
    range: Option<Requirement>,
    yanked: bool,
    yanked_versions: Vec<Version>,
}

fn advisory_text_list(
    value: &crate::value::Value,
    label: &str,
    field: &str,
) -> Result<Vec<String>> {
    use crate::value::ValueKind;
    match value.kind() {
        ValueKind::Text(text) => Ok(vec![text.as_str().to_string()]),
        ValueKind::List(items) => {
            let mut texts = Vec::with_capacity(items.as_slice().len());
            for item in items.as_slice() {
                let ValueKind::Text(text) = item.kind() else {
                    return Err(Error::Runtime(
                        format!(
                            "Advisory index '{label}' field '{field}' holds a value that is not \
                             a string"
                        ),
                        Span::unknown(),
                    ));
                };
                texts.push(text.as_str().to_string());
            }
            Ok(texts)
        }
        _ => Err(Error::Runtime(
            format!(
                "Advisory index '{label}' field '{field}' must be a string or a list of strings"
            ),
            Span::unknown(),
        )),
    }
}

fn advisory_text_field(
    fields: &crate::value::Fields,
    key: &str,
    label: &str,
) -> Result<Option<String>> {
    let Some(value) = fields.get(key) else {
        return Ok(None);
    };
    match value.kind() {
        crate::value::ValueKind::Text(text) => Ok(Some(text.as_str().to_string())),
        _ => Err(Error::Runtime(
            format!("Advisory index '{label}' field '{key}' must be a string"),
            Span::unknown(),
        )),
    }
}

fn advisory_yanked_field(fields: &crate::value::Fields, label: &str) -> Result<Option<bool>> {
    use crate::value::ValueKind;
    let Some(value) = fields.get("yanked") else {
        return Ok(None);
    };
    match value.kind() {
        ValueKind::YesNo(flag) => Ok(Some(flag)),
        ValueKind::Text(text) => Ok(Some(
            text.eq_ignore_ascii_case("true") || text.eq_ignore_ascii_case("yanked"),
        )),
        _ => Err(Error::Runtime(
            format!("Advisory index '{label}' field 'yanked' must be a yes/no value or a string"),
            Span::unknown(),
        )),
    }
}

fn push_versions(
    out: &mut Vec<Version>,
    texts: Vec<String>,
    label: &str,
    field: &str,
) -> Result<()> {
    for text in texts {
        let version = Version::parse(&text).map_err(|error| {
            Error::Runtime(
                format!(
                    "Advisory index '{label}' field '{field}' has invalid version '{text}': {}",
                    error.message()
                ),
                Span::unknown(),
            )
        })?;
        out.push(version);
    }
    Ok(())
}

fn parse_advisory_record(
    fields: &crate::value::Fields,
    default_package: Option<&str>,
    label: &str,
    out: &mut Vec<Advisory>,
) -> Result<()> {
    use crate::value::ValueKind;
    let package = match advisory_text_field(fields, "package", label)? {
        Some(package) => Some(package),
        None => match advisory_text_field(fields, "module", label)? {
            Some(module) => Some(module),
            None => default_package.map(str::to_string),
        },
    };
    let mut ids = Vec::new();
    for key in ["id", "advisory", "cve", "ghsa", "identifier", "advisory_id"] {
        if let Some(value) = fields.get(key) {
            ids.extend(advisory_text_list(value, label, key)?);
        }
    }
    let status = advisory_text_field(fields, "status", label)?;
    let yanked = advisory_yanked_field(fields, label)?.unwrap_or(false)
        || status
            .as_deref()
            .is_some_and(|text| text.eq_ignore_ascii_case("yanked"));
    let mut versions = Vec::new();
    if let Some(text) = advisory_text_field(fields, "version", label)? {
        push_versions(&mut versions, vec![text], label, "version")?;
    }
    for key in ["versions", "affected_versions", "vulnerable_versions"] {
        if let Some(value) = fields.get(key) {
            let texts = advisory_text_list(value, label, key)?;
            push_versions(&mut versions, texts, label, key)?;
        }
    }
    let mut yanked_versions = Vec::new();
    if let Some(value) = fields.get("yanked_versions") {
        let texts = advisory_text_list(value, label, "yanked_versions")?;
        push_versions(&mut yanked_versions, texts, label, "yanked_versions")?;
    }
    let mut range = None;
    for key in ["range", "requirement", "affected_range"] {
        if let Some(text) = advisory_text_field(fields, key, label)? {
            let requirement = Requirement::parse(&text).map_err(|error| {
                Error::Runtime(
                    format!(
                        "Advisory index '{label}' field '{key}' has invalid version range \
                         '{text}': {}",
                        error.message()
                    ),
                    Span::unknown(),
                )
            })?;
            range = Some(requirement);
            break;
        }
    }
    if let Some(value) = fields.get("affected") {
        match value.kind() {
            ValueKind::Text(text) => {
                let raw = text.as_str().to_string();
                match Requirement::parse(&raw) {
                    Ok(requirement) => {
                        if range.is_none() {
                            range = Some(requirement);
                        }
                    }
                    Err(requirement_error) => match Version::parse(&raw) {
                        Ok(version) => versions.push(version),
                        Err(version_error) => {
                            return Err(Error::Runtime(
                                format!(
                                    "Advisory index '{label}' field 'affected' has invalid \
                                     version or version range '{raw}': {}; {}",
                                    version_error.message(),
                                    requirement_error.message()
                                ),
                                Span::unknown(),
                            ))
                        }
                    },
                }
            }
            ValueKind::List(items) => {
                for item in items.as_slice() {
                    let ValueKind::Text(text) = item.kind() else {
                        return Err(Error::Runtime(
                            format!(
                                "Advisory index '{label}' field 'affected' holds a value that \
                                 is not a version string"
                            ),
                            Span::unknown(),
                        ));
                    };
                    let raw = text.as_str().to_string();
                    let version = Version::parse(&raw).map_err(|error| {
                        Error::Runtime(
                            format!(
                                "Advisory index '{label}' field 'affected' has invalid version \
                                 '{raw}': {}",
                                error.message()
                            ),
                            Span::unknown(),
                        )
                    })?;
                    versions.push(version);
                }
            }
            _ => {
                return Err(Error::Runtime(
                    format!(
                        "Advisory index '{label}' field 'affected' must be a version, version \
                         range or list of versions"
                    ),
                    Span::unknown(),
                ))
            }
        }
    }
    if ids.is_empty() {
        ids.push(if yanked { "YANKED" } else { "advisory" }.to_string());
    }
    out.push(Advisory {
        package,
        ids,
        versions,
        range,
        yanked,
        yanked_versions,
    });
    Ok(())
}

fn collect_advisories(
    value: &crate::value::Value,
    default_package: Option<&str>,
    label: &str,
    out: &mut Vec<Advisory>,
) -> Result<()> {
    use crate::value::ValueKind;
    match value.kind() {
        ValueKind::List(items) => {
            for item in items.as_slice() {
                collect_advisories(item, default_package, label, out)?;
            }
            Ok(())
        }
        ValueKind::Record(fields) => {
            if let Some(advisories) = fields.get("advisories") {
                let package = match advisory_text_field(&fields, "package", label)? {
                    Some(package) => Some(package),
                    None => match advisory_text_field(&fields, "module", label)? {
                        Some(module) => Some(module),
                        None => default_package.map(str::to_string),
                    },
                };
                return collect_advisories(advisories, package.as_deref(), label, out);
            }
            if let Some(packages) = fields.get("packages") {
                if let ValueKind::Record(map) = packages.kind() {
                    for (package, item) in map.iter() {
                        collect_advisories(item, Some(package), label, out)?;
                    }
                    return Ok(());
                }
                return collect_advisories(packages, default_package, label, out);
            }
            let looks_like_record = [
                "id",
                "advisory",
                "cve",
                "ghsa",
                "identifier",
                "advisory_id",
                "yanked",
                "yanked_versions",
                "affected",
                "affected_versions",
                "vulnerable_versions",
                "range",
                "requirement",
                "affected_range",
                "versions",
                "version",
                "status",
            ]
            .iter()
            .any(|key| fields.contains_key(*key))
                && (default_package.is_some()
                    || fields.contains_key("package")
                    || fields.contains_key("module")
                    || fields.contains_key("id")
                    || fields.contains_key("advisory")
                    || fields.contains_key("cve")
                    || fields.contains_key("yanked")
                    || fields.contains_key("advisory_id"));
            if looks_like_record {
                return parse_advisory_record(&fields, default_package, label, out);
            }
            let mut parsed_any = false;
            for (package, item) in fields.iter() {
                let mut nested = Vec::new();
                collect_advisories(item, Some(package), label, &mut nested)?;
                out.extend(nested);
                parsed_any = true;
            }
            if !parsed_any {
                return Ok(());
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn parse_advisory_text(text: &str, label: &str) -> Result<Vec<Advisory>> {
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text).trim();
    let mut out = Vec::new();
    if trimmed.is_empty() {
        return Ok(out);
    }
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let document = crate::runtime::parse_json_document(trimmed).map_err(|message| {
            Error::Runtime(
                format!("Advisory index '{label}' is not valid JSON: {message}"),
                Span::unknown(),
            )
        })?;
        collect_advisories(&document, None, label, &mut out)?;
        return Ok(out);
    }
    for (index, raw) in trimmed.lines().enumerate() {
        let number = index + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (yanked, rest) = if fields[0].eq_ignore_ascii_case("yanked") {
            (true, &fields[1..])
        } else if fields[0].eq_ignore_ascii_case("advisory") {
            (false, &fields[1..])
        } else {
            (false, &fields[..])
        };
        if rest.len() < 2 {
            return Err(Error::Runtime(
                format!(
                    "Advisory index '{label}' line {number}: '{line}' needs a package and a \
                     version or range"
                ),
                Span::unknown(),
            ));
        }
        let id = rest
            .get(2)
            .map(|value| (*value).to_string())
            .unwrap_or_else(|| if yanked { "YANKED" } else { "advisory" }.to_string());
        let mut advisory = Advisory {
            package: Some(rest[0].to_string()),
            ids: vec![id],
            versions: Vec::new(),
            range: None,
            yanked,
            yanked_versions: Vec::new(),
        };
        if let Ok(version) = Version::parse(rest[1]) {
            if yanked {
                advisory.yanked_versions.push(version);
            } else {
                advisory.versions.push(version);
            }
        } else if let Ok(requirement) = Requirement::parse(rest[1]) {
            advisory.range = Some(requirement);
        } else {
            return Err(Error::Runtime(
                format!(
                    "Advisory index '{label}' line {number}: '{}' is not a version or version \
                     range",
                    rest[1]
                ),
                Span::unknown(),
            ));
        }
        out.push(advisory);
    }
    Ok(out)
}

fn read_advisory_file(path: &Path) -> Result<Vec<Advisory>> {
    let text = fs::read_to_string(path).map_err(|error| {
        Error::Io(format!(
            "Cannot read advisory index '{}': {error}",
            path.display()
        ))
    })?;
    parse_advisory_text(&text, &path.display().to_string())
}

fn advisory_env_path() -> Option<PathBuf> {
    env_path(&["RB_ADVISORIES", "REDBLUE_ADVISORIES", "RB_ADVISORY_INDEX"])
}

fn find_global_advisory_file(root: &Path) -> Option<PathBuf> {
    [
        root.join("advisories.json"),
        root.join("advisories").join("index.json"),
        root.join("redblue.advisories.json"),
        root.join("advisories").join("advisories.json"),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

fn per_package_advisory_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let candidates = [
        dir.join(format!("{name}.json")),
        dir.join(format!("{}.json", name.to_lowercase())),
        dir.join(format!("{name}.txt")),
        dir.join(format!("{}.txt", name.to_lowercase())),
    ];
    candidates.into_iter().find(|path| path.is_file())
}

fn find_per_package_advisory_file(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter()
        .find_map(|dir| per_package_advisory_file(dir, name))
}

fn cmd_audit(options: &Options) -> Result<String> {
    if !options.positionals.is_empty() {
        return Err(Error::Runtime(
            "rb audit takes no package names; it audits redblue.lock against advisory records"
                .to_string(),
            Span::unknown(),
        ));
    }
    let root = current_project_root()?;
    let _ = load_manifest(&root)?;
    let locked = read_locked_modules(&root)?;
    if locked.is_empty() {
        return Ok("Audit passed: no pinned packages to audit\n".to_string());
    }

    let explicit = options.advisories.clone().or_else(advisory_env_path);
    let mut advisories = Vec::new();
    if let Some(path) = explicit {
        if path.is_dir() {
            let global = find_global_advisory_file(&path);
            if let Some(file) = &global {
                advisories.extend(read_advisory_file(file)?);
            }
            let dirs = vec![path.clone(), path.join("advisories")];
            for module in &locked {
                if let Some(file) = find_per_package_advisory_file(&dirs, &module.name) {
                    advisories.extend(read_advisory_file(&file)?);
                } else if global.is_none() {
                    return Err(Error::Runtime(
                        format!(
                            "Audit failed: no advisory index found for package '{}' \
                             version {} under '{}'",
                            module.name,
                            module.version,
                            path.display()
                        ),
                        Span::unknown(),
                    ));
                }
            }
        } else {
            advisories.extend(read_advisory_file(&path)?);
        }
    } else {
        let global = find_global_advisory_file(&root);
        if let Some(file) = &global {
            advisories.extend(read_advisory_file(file)?);
        }
        let directory = root.join("advisories");
        let dirs = vec![directory];
        for module in &locked {
            if let Some(file) = find_per_package_advisory_file(&dirs, &module.name) {
                advisories.extend(read_advisory_file(&file)?);
            } else if global.is_none() {
                return Err(Error::Runtime(
                    format!(
                        "Audit failed: no advisory index found for package '{}' version {} \
                         (looked for advisories.json, advisories/index.json and \
                         advisories/{}.json in '{}')",
                        module.name,
                        module.version,
                        module.name,
                        root.display()
                    ),
                    Span::unknown(),
                ));
            }
        }
    }

    let mut findings = BTreeSet::new();
    for module in &locked {
        for advisory in &advisories {
            if let Some(package) = &advisory.package {
                if !package.eq_ignore_ascii_case(&module.name) {
                    continue;
                }
            }
            let has_version_constraint = !advisory.versions.is_empty()
                || advisory.range.is_some()
                || !advisory.yanked_versions.is_empty();
            let matches_version = advisory.versions.contains(&module.version)
                || advisory.yanked_versions.contains(&module.version)
                || advisory
                    .range
                    .as_ref()
                    .is_some_and(|range| range.matches(&module.version));
            let affects = if matches_version {
                true
            } else if has_version_constraint {
                false
            } else {
                // An advisory with no version constraint is package-wide for
                // the named package. Without a package name it is ambiguous
                // metadata rather than a silent clean result.
                if advisory.package.is_none() {
                    return Err(Error::Runtime(
                        format!(
                            "Audit failed: advisory {} has no package and no version \
                             constraint; refusing an ambiguous advisory record",
                            advisory.ids.join(", ")
                        ),
                        Span::unknown(),
                    ));
                }
                true
            };
            if !affects {
                continue;
            }
            let is_yanked = advisory.yanked || advisory.yanked_versions.contains(&module.version);
            let ids = advisory.ids.join(", ");
            if is_yanked {
                findings.insert(format!(
                    "package '{}' version {} is yanked (advisory {})",
                    module.name, module.version, ids
                ));
            } else {
                findings.insert(format!(
                    "package '{}' version {} is affected by advisory {}",
                    module.name, module.version, ids
                ));
            }
        }
    }
    if findings.is_empty() {
        return Ok(format!(
            "Audit passed: {} pinned package(s) have no yanked or advisory records\n",
            locked.len()
        ));
    }
    let detail = findings.into_iter().collect::<Vec<_>>().join("; ");
    Err(Error::Runtime(
        format!("Audit failed: {detail}"),
        Span::unknown(),
    ))
}

fn cmd_add(command: &str, options: &Options) -> Result<String> {
    let root = current_project_root()?;
    let (mut manifest, manifest_text) = load_manifest(&root)?;
    let (name, requirement) = parse_package_spec(command, &options.positionals)?;
    let locked = read_locked_modules(&root)?;
    if options.frozen {
        check_frozen_manifest_pins(&manifest, &locked, &format!("rb {command} {name}"))?;
        let existing_requirement = manifest
            .dependencies
            .iter()
            .find(|dependency| dependency.name == name)
            .map(|dependency| &dependency.requirement);
        match existing_requirement {
            None => {
                return Err(Error::Runtime(
                    format!(
                        "Cannot honour --frozen: rb {command} {name} would add a dependency to \
                         {MANIFEST_FILE} and {LOCKFILE}. Run without --frozen to add it \
                         deliberately"
                    ),
                    Span::unknown(),
                ))
            }
            Some(existing) if *existing != requirement => {
                return Err(Error::Runtime(
                    format!(
                        "Cannot honour --frozen: '{}' is locked as {} and rb {command} {name} \
                         asked for {}. The manifest/lock pin cannot change under --frozen",
                        name,
                        requirement_text(existing),
                        requirement_text(&requirement)
                    ),
                    Span::unknown(),
                ))
            }
            Some(_) => {}
        }
    }
    let pins = pins_from_locked(&locked);
    let registry = build_registry(Some(&root), &root, &locked, options)?;
    let known = registry_package_names(&registry, &name);
    check_typosquat(&known, &name, &format!("rb {command} {name}"), options)?;

    // Honour the existing lock for the graph already declared before adding a
    // new pin, so an add cannot silently re-bless changed module bytes and
    // cannot move an unrelated locked dependency to a newly published version.
    let existing_resolution = resolve_pinned(&manifest, &registry, &pins)?;
    if options.frozen {
        check_frozen_lock(&root, &existing_resolution)?;
    }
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
            optional: false,
        });
        changed = true;
    }

    let resolution = resolve_pinned(&manifest, &registry, &pins)?;
    if options.frozen {
        if changed {
            return Err(Error::Runtime(
                "Cannot honour --frozen: this command would change redblue.manifest and \
                 redblue.lock. Run without --frozen to add the dependency deliberately"
                    .to_string(),
                Span::unknown(),
            ));
        }
        check_frozen_lock(&root, &resolution)?;
    }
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
        if options.cache.is_some() {
            backup.snapshot(&root.join(manifest::CACHE_FILE))?;
        }
        if updated_manifest.is_some() {
            backup.snapshot(&root.join(MANIFEST_FILE))?;
        }
        hydrate(&root, &registry, registry.is_project(), &resolution, &cache)?;
        if options.cache.is_some() {
            write_cache_pointer(&root, &cache)?;
        }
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
    if options.frozen {
        return Err(Error::Runtime(
            format!(
                "Cannot honour --frozen: rb remove {name} would change redblue.manifest and \
                 redblue.lock. Run without --frozen to remove the dependency deliberately"
            ),
            Span::unknown(),
        ));
    }
    let locked = read_locked_modules(&root)?;
    let pins = pins_from_locked(&locked);
    let registry = build_registry(Some(&root), &root, &locked, options)?;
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
        if options.cache.is_some() {
            backup.snapshot(&root.join(manifest::CACHE_FILE))?;
        }
        backup.snapshot(&root.join(MANIFEST_FILE))?;
        if !manifest.dependencies.is_empty() {
            hydrate(&root, &registry, registry.is_project(), &resolution, &cache)?;
        }
        if options.cache.is_some() {
            write_cache_pointer(&root, &cache)?;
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
    let mut registry_for_hydrate = None;
    let resolution = if manifest.dependencies.is_empty() {
        Resolution::default()
    } else {
        let locked = read_locked_modules(&root)?;
        if options.frozen {
            check_frozen_manifest_pins(&manifest, &locked, "rb update")?;
        }
        let registry = build_registry(Some(&root), &root, &locked, options)?;
        // Update is the one command allowed to move a `*` or transitive pin
        // to a newly published version.
        let resolution = manifest::resolve(&manifest, &registry)?;
        registry_for_hydrate = Some(registry);
        resolution
    };
    if options.frozen {
        check_frozen_lock(&root, &resolution)?;
    }
    let cache = if registry_for_hydrate.is_some() || options.cache.is_some() {
        Some(cache_root(&root, options)?)
    } else {
        None
    };
    let mut backup = WriteBackup::new();
    let write = (|| -> Result<bool> {
        backup.snapshot(&root.join(LOCKFILE))?;
        backup.snapshot_project_files(&root, &resolution)?;
        if options.cache.is_some() {
            backup.snapshot(&root.join(manifest::CACHE_FILE))?;
        }
        if let (Some(registry), Some(cache)) = (&registry_for_hydrate, &cache) {
            hydrate(&root, registry, registry.is_project(), &resolution, cache)?;
        }
        if options.cache.is_some() {
            if let Some(cache) = &cache {
                write_cache_pointer(&root, cache)?;
            }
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

/// The nine standard package domains published by the global registry.
pub const STANDARD_DOMAINS: &[&str] = &[
    "data", "web", "net", "crypto", "math", "sys", "cli", "ai", "media",
];

fn domain_taxonomy_hint(domain: &str) -> Option<&'static str> {
    match domain {
        "sys" => Some("posix"),
        "web" => Some("http"),
        "net" => Some("protocols"),
        "data" => Some("formats"),
        "math" => Some("linear_algebra"),
        "ai" => Some("inference"),
        "crypto" => Some("primitives"),
        "media" => Some("graphics"),
        "cli" => Some("terminal"),
        _ => None,
    }
}

fn validate_domain(domain: &str) -> Result<()> {
    if STANDARD_DOMAINS.contains(&domain) {
        return Ok(());
    }
    Err(Error::Runtime(
        format!(
            "'{domain}' is not a package domain; expected one of: {}",
            STANDARD_DOMAINS.join(", ")
        ),
        Span::unknown(),
    ))
}

fn validate_discovery_relative(relative: &str) -> Result<()> {
    if relative.is_empty()
        || relative.starts_with('/')
        || relative.contains('\\')
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || relative.contains("://")
    {
        return Err(Error::Runtime(
            format!("Registry document path '{relative}' is not a safe relative path"),
            Span::unknown(),
        ));
    }
    Ok(())
}

enum DiscoverySource {
    Directory(PathBuf),
    Remote(Box<RemoteRegistry>),
}

impl DiscoverySource {
    fn open(project: Option<&Path>, cache_base: &Path, options: &Options) -> Result<Self> {
        match registry_location(project, options)? {
            RegistryLocation::Directory(root) => Ok(DiscoverySource::Directory(root)),
            RegistryLocation::Remote(url) => {
                let cache = cache_root(cache_base, options)?;
                let offline = options.offline || options.frozen;
                Ok(DiscoverySource::Remote(Box::new(RemoteRegistry::new(
                    url, cache, offline,
                )?)))
            }
        }
    }

    fn directory_root(&self) -> Option<&Path> {
        match self {
            DiscoverySource::Directory(root) => Some(root),
            DiscoverySource::Remote(_) => None,
        }
    }

    fn is_remote_offline(&self) -> bool {
        match self {
            DiscoverySource::Directory(_) => false,
            DiscoverySource::Remote(registry) => registry.is_offline(),
        }
    }

    fn read_document(&self, relative: &str) -> Result<Option<String>> {
        validate_discovery_relative(relative)?;
        match self {
            DiscoverySource::Directory(root) => {
                let path = root.join(relative);
                match fs::read_to_string(&path) {
                    Ok(text) => Ok(Some(text)),
                    Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(Error::Io(format!(
                        "Cannot read registry document '{}': {error}",
                        path.display()
                    ))),
                }
            }
            DiscoverySource::Remote(registry) => registry.document_optional(relative),
        }
    }
}

/// Maximum number of taxonomy concept hints accepted for one discovery
/// command. A registry taxonomy is untrusted input (up to `MAX_INDEX_BYTES`),
/// so discovery must stop with a named error instead of walking an unbounded
/// concept list and issuing one network request per entry.
const MAX_DISCOVERY_HINTS: usize = 128;

/// Maximum number of candidate packages collected for one discovery command.
const MAX_DISCOVERY_CANDIDATES: usize = 256;

/// Maximum number of registry documents fetched while resolving one discovery
/// command (capability documents plus package index documents).
const MAX_DISCOVERY_DOCUMENTS: usize = 256;

/// Counts registry document requests issued by a single discovery operation.
#[derive(Debug, Default)]
struct DiscoveryBudget {
    documents: usize,
}

impl DiscoveryBudget {
    fn consume(&mut self, what: &str) -> Result<()> {
        self.documents += 1;
        if self.documents > MAX_DISCOVERY_DOCUMENTS {
            return Err(Error::Runtime(
                format!(
                    "Registry discovery exceeded the limit of {MAX_DISCOVERY_DOCUMENTS} \
                     document requests while reading {what}; narrow the requested domain or \
                     taxonomy"
                ),
                Span::unknown(),
            ));
        }
        Ok(())
    }
}

fn push_concept_hint(out: &mut Vec<ConceptHint>, hint: ConceptHint) -> Result<()> {
    if out.len() >= MAX_DISCOVERY_HINTS {
        return Err(Error::Runtime(
            format!(
                "Registry taxonomy exceeds the discovery limit of {MAX_DISCOVERY_HINTS} \
                 concept hints; split the taxonomy into smaller category documents"
            ),
            Span::unknown(),
        ));
    }
    out.push(hint);
    Ok(())
}

#[derive(Debug, Clone, Default)]
struct ConceptHint {
    id: Option<String>,
    name: Option<String>,
    title: Option<String>,
    category: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct CapabilityDetails {
    packages: Vec<String>,
    capabilities: Vec<String>,
    verified: Option<bool>,
}

#[derive(Debug, Clone, Default)]
struct DiscoveryContext {
    domain: Option<String>,
    categories: Vec<String>,
    summary: Option<String>,
    capabilities: Vec<String>,
    concept_id: Option<String>,
    verified: Option<bool>,
}

#[derive(Debug, Clone, Default)]
struct RawProvenance {
    publisher: String,
    public_key: Option<String>,
    signature: Option<String>,
    manifest: Option<String>,
    manifest_sha256: Option<String>,
    manifest_url: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct VersionRecord {
    version: Option<Version>,
    sha256: Option<String>,
    url: Option<String>,
    dependencies: Vec<String>,
    capabilities: Vec<String>,
    license: Option<String>,
    summary: Option<String>,
    domain: Option<String>,
    categories: Vec<String>,
    provenance: Option<RawProvenance>,
    explicit_verified: Option<bool>,
}

#[derive(Debug, Clone, Default)]
struct DiscoveryPackage {
    name: String,
    domain: Option<String>,
    categories: Vec<String>,
    summary: Option<String>,
    license: Option<String>,
    dependencies: Vec<String>,
    capabilities: Vec<String>,
    concept_id: Option<String>,
    explicit_verified: Option<bool>,
    provenance: Option<RawProvenance>,
    versions: Vec<VersionRecord>,
}

#[derive(Debug, Clone)]
struct ResolvedPackage {
    name: String,
    latest_version: Version,
    version: Version,
    versions: Vec<Version>,
    license: Option<String>,
    summary: Option<String>,
    domain: Option<String>,
    categories: Vec<String>,
    verified: bool,
    provenance: String,
    publisher: Option<String>,
    sha256: Option<String>,
    dependencies: Vec<String>,
    capabilities: Vec<String>,
}

fn value_as_text(value: &Value) -> Option<String> {
    match value.kind() {
        ValueKind::Text(text) => {
            let trimmed = text.as_str().trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        _ => None,
    }
}

fn fields_text(fields: &Fields, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = fields.get(*key) {
            if let Some(text) = value_as_text(value) {
                return Some(text);
            }
        }
    }
    None
}

fn fields_bool(fields: &Fields, keys: &[&str]) -> Option<bool> {
    for key in keys {
        if let Some(value) = fields.get(*key) {
            match value.kind() {
                ValueKind::YesNo(flag) => return Some(flag),
                ValueKind::Text(text) => {
                    let lower = text.as_str().to_ascii_lowercase();
                    if matches!(lower.as_str(), "true" | "yes" | "verified") {
                        return Some(true);
                    }
                    if matches!(lower.as_str(), "false" | "no" | "unverified") {
                        return Some(false);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn normalize_string_list(values: &mut Vec<String>) {
    values.retain(|value| !value.trim().is_empty());
    for value in values.iter_mut() {
        *value = value.trim().to_string();
    }
    values.sort();
    values.dedup();
}

fn collect_dependency_names(value: &Value, out: &mut Vec<String>) {
    match value.kind() {
        ValueKind::Text(text) => {
            let trimmed = text.as_str().trim();
            if let Some(name) = trimmed.split_whitespace().next() {
                if !name.is_empty() {
                    out.push(name.to_string());
                }
            }
        }
        ValueKind::List(items) => {
            for item in items.as_slice() {
                collect_dependency_names(item, out);
            }
        }
        ValueKind::Record(fields) => {
            if let Some(name) = fields_text(&fields, &["name", "package", "module", "id"]) {
                out.push(name);
            } else {
                for (key, _) in fields.iter() {
                    if !key.trim().is_empty() {
                        out.push(key.clone());
                    }
                }
            }
        }
        _ => {}
    }
}

fn collect_named_strings(value: &Value, out: &mut Vec<String>) {
    match value.kind() {
        ValueKind::Text(text) => {
            let trimmed = text.as_str().trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
        ValueKind::List(items) => {
            for item in items.as_slice() {
                collect_named_strings(item, out);
            }
        }
        ValueKind::Record(fields) => {
            let mut found = false;
            for key in [
                "id",
                "concept_id",
                "conceptId",
                "capability",
                "capabilities",
                "name",
                "package",
                "package_name",
                "canonical_name",
                "title",
            ] {
                if let Some(value) = fields.get(key) {
                    if let Some(text) = value_as_text(value) {
                        out.push(text);
                        found = true;
                    }
                }
            }
            if !found {
                for (key, value) in fields.iter() {
                    if let Some(text) = value_as_text(value) {
                        out.push(text);
                    } else if let ValueKind::YesNo(true) = value.kind() {
                        out.push(key.clone());
                    }
                }
            }
        }
        _ => {}
    }
}

fn collect_field_strings(fields: &Fields, keys: &[&str], out: &mut Vec<String>) {
    for key in keys {
        if let Some(value) = fields.get(*key) {
            collect_named_strings(value, out);
        }
    }
}

fn parse_discovery_sha(text: &str, name: &str, version: Version) -> Result<String> {
    let raw = text.strip_prefix("sha256:").unwrap_or(text);
    if raw.len() != 64 || !raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::Runtime(
            format!(
                "Package index for '{name}' version {version} has malformed SHA-256 '{text}': \
                 expected 64 hexadecimal characters, optionally prefixed with 'sha256:'"
            ),
            Span::unknown(),
        ));
    }
    Ok(format!("sha256:{}", raw.to_ascii_lowercase()))
}

fn parse_raw_provenance(fields: &Fields) -> Option<RawProvenance> {
    let mut object: &Fields = fields;
    let mut present = false;
    if let Some(value) = fields.get("provenance") {
        if let Some(ValueKind::Record(inner)) = value.kind_ref() {
            object = inner;
            present = true;
        } else if !matches!(value.kind(), ValueKind::Nothing) {
            present = true;
        }
    }
    let signature = fields_text(object, &["signature", "sig", "value"])
        .or_else(|| fields_text(fields, &["signature", "sig"]));
    let public_key = fields_text(
        object,
        &["public_key", "publicKey", "verification_key", "key"],
    )
    .or_else(|| fields_text(fields, &["public_key", "publicKey", "key"]));
    let publisher = fields_text(object, &["publisher", "signed_by", "signer"])
        .or_else(|| fields_text(fields, &["publisher", "signed_by", "signer"]))
        .unwrap_or_default();
    if signature.is_some() || public_key.is_some() || !publisher.is_empty() {
        present = true;
    }
    if !present {
        return None;
    }
    Some(RawProvenance {
        publisher,
        public_key,
        signature,
        manifest: fields_text(fields, &["manifest"]),
        manifest_sha256: fields_text(fields, &["manifest_sha256"]),
        manifest_url: fields_text(fields, &["manifest_url"]),
    })
}

fn parse_version_record(
    default_version: Option<&str>,
    value: &Value,
    name: &str,
) -> Result<VersionRecord> {
    let ValueKind::Record(fields) = value.kind() else {
        return Err(Error::Runtime(
            format!("Package index for '{name}' holds a version entry that is not a JSON object"),
            Span::unknown(),
        ));
    };
    let version_text = fields_text(&fields, &["version"])
        .or_else(|| default_version.map(str::to_string))
        .ok_or_else(|| {
            Error::Runtime(
                format!("Package index for '{name}' has a version entry without a 'version'"),
                Span::unknown(),
            )
        })?;
    let version = Version::parse(&version_text).map_err(|error| {
        Error::Runtime(
            format!(
                "Package index for '{name}' has an invalid version '{version_text}': {}",
                error.message()
            ),
            Span::unknown(),
        )
    })?;
    let sha256 = match fields_text(&fields, &["sha256", "checksum", "digest"]) {
        Some(text) => Some(parse_discovery_sha(&text, name, version)?),
        None => None,
    };
    let mut dependencies = Vec::new();
    for key in ["dependencies", "deps", "requires"] {
        if let Some(value) = fields.get(key) {
            collect_dependency_names(value, &mut dependencies);
        }
    }
    normalize_string_list(&mut dependencies);
    let mut capabilities = Vec::new();
    collect_field_strings(
        &fields,
        &[
            "capabilities",
            "capability",
            "concepts",
            "concept_id",
            "conceptId",
        ],
        &mut capabilities,
    );
    normalize_string_list(&mut capabilities);
    let domain = fields_text(&fields, &["domain", "kind", "category", "sector"])
        .map(|text| text.to_ascii_lowercase());
    let mut categories = Vec::new();
    collect_field_strings(
        &fields,
        &["category", "categories", "tags", "topics"],
        &mut categories,
    );
    for category in categories.iter_mut() {
        *category = category.to_ascii_lowercase();
    }
    if let Some(domain) = &domain {
        categories.push(domain.clone());
    }
    normalize_string_list(&mut categories);
    Ok(VersionRecord {
        version: Some(version),
        sha256,
        url: fields_text(&fields, &["url", "download", "download_url"]),
        dependencies,
        capabilities,
        license: fields_text(&fields, &["license", "license_id", "spdx"]),
        summary: fields_text(&fields, &["summary", "description", "title"]),
        domain,
        categories,
        provenance: parse_raw_provenance(&fields),
        explicit_verified: fields_bool(&fields, &["verified", "is_verified", "trusted"]),
    })
}

fn fill_package_metadata(fields: &Fields, pkg: &mut DiscoveryPackage) {
    if let Some(name) = fields_text(fields, &["name", "package", "module", "canonical_name"])
        .filter(|name| manifest::is_module_name(name))
    {
        pkg.name = name;
    }
    pkg.domain = fields_text(fields, &["domain", "kind", "category", "sector"])
        .map(|text| text.to_ascii_lowercase())
        .or(pkg.domain.take());
    let mut categories = Vec::new();
    collect_field_strings(
        fields,
        &["category", "categories", "tags", "topics"],
        &mut categories,
    );
    for category in categories.iter_mut() {
        *category = category.to_ascii_lowercase();
    }
    if let Some(domain) = &pkg.domain {
        categories.push(domain.clone());
    }
    pkg.categories.extend(categories);
    normalize_string_list(&mut pkg.categories);
    if pkg.summary.is_none() {
        pkg.summary = fields_text(fields, &["summary", "description", "title"]);
    }
    if pkg.license.is_none() {
        pkg.license = fields_text(fields, &["license", "license_id", "spdx"]);
    }
    for key in ["dependencies", "deps", "requires"] {
        if let Some(value) = fields.get(key) {
            collect_dependency_names(value, &mut pkg.dependencies);
        }
    }
    normalize_string_list(&mut pkg.dependencies);
    collect_field_strings(
        fields,
        &[
            "capabilities",
            "capability",
            "concepts",
            "concept_id",
            "conceptId",
        ],
        &mut pkg.capabilities,
    );
    if pkg.concept_id.is_none() {
        pkg.concept_id = fields_text(fields, &["concept_id", "conceptId"]);
    }
    if let Some(id) = &pkg.concept_id {
        pkg.capabilities.push(id.clone());
    }
    normalize_string_list(&mut pkg.capabilities);
    if pkg.explicit_verified.is_none() {
        pkg.explicit_verified = fields_bool(fields, &["verified", "is_verified", "trusted"]);
    }
    if pkg.provenance.is_none() {
        pkg.provenance = parse_raw_provenance(fields);
    }
}

fn parse_package_document(fallback_name: &str, text: &str) -> Result<DiscoveryPackage> {
    let document = crate::runtime::parse_json_document(text).map_err(|message| {
        Error::Runtime(
            format!("Package index for '{fallback_name}' is not valid JSON: {message}"),
            Span::unknown(),
        )
    })?;
    let mut pkg = DiscoveryPackage {
        name: fallback_name.to_string(),
        ..DiscoveryPackage::default()
    };
    match document.kind() {
        ValueKind::Record(fields) => {
            fill_package_metadata(&fields, &mut pkg);
            if let Some(versions) = fields.get("versions") {
                match versions.kind() {
                    ValueKind::List(items) => {
                        for item in items.as_slice() {
                            pkg.versions
                                .push(parse_version_record(None, item, &pkg.name)?);
                        }
                    }
                    ValueKind::Record(map) => {
                        for (version_text, item) in map.iter() {
                            pkg.versions.push(parse_version_record(
                                Some(version_text),
                                item,
                                &pkg.name,
                            )?);
                        }
                    }
                    _ => {
                        return Err(Error::Runtime(
                            format!(
                                "Package index for '{}' has a 'versions' field that is not a \
                                 JSON array or object",
                                pkg.name
                            ),
                            Span::unknown(),
                        ))
                    }
                }
            } else if fields.contains_key("version") {
                let record = parse_version_record(None, &document, &pkg.name)?;
                pkg.versions.push(record);
            }
        }
        ValueKind::List(items) => {
            for item in items.as_slice() {
                pkg.versions
                    .push(parse_version_record(None, item, &pkg.name)?);
            }
        }
        _ => {
            return Err(Error::Runtime(
                format!("Package index for '{fallback_name}' must be a JSON object"),
                Span::unknown(),
            ))
        }
    }
    pkg.versions.sort_by(|left, right| {
        left.version
            .cmp(&right.version)
            .then_with(|| left.sha256.cmp(&right.sha256))
    });
    Ok(pkg)
}

fn parse_capability_document(text: &str) -> Result<CapabilityDetails> {
    let document = crate::runtime::parse_json_document(text).map_err(|message| {
        Error::Runtime(
            format!("Registry capability document is not valid JSON: {message}"),
            Span::unknown(),
        )
    })?;
    let mut details = CapabilityDetails::default();
    match document.kind() {
        ValueKind::Record(fields) => {
            collect_field_strings(
                &fields,
                &[
                    "package",
                    "package_name",
                    "provided_by",
                    "implemented_by",
                    "owner_package",
                    "canonical_name",
                    "providers",
                    "packages",
                ],
                &mut details.packages,
            );
            if let Some(name) = fields_text(&fields, &["name"]) {
                if manifest::is_module_name(&name) && !name.contains('.') {
                    details.packages.push(name);
                }
            }
            collect_field_strings(
                &fields,
                &[
                    "capabilities",
                    "capability",
                    "concept_id",
                    "conceptId",
                    "id",
                ],
                &mut details.capabilities,
            );
            details.verified = fields_bool(&fields, &["verified", "trusted"]);
        }
        ValueKind::List(items) => {
            for item in items.as_slice() {
                collect_named_strings(item, &mut details.capabilities);
            }
        }
        _ => {}
    }
    normalize_string_list(&mut details.packages);
    normalize_string_list(&mut details.capabilities);
    Ok(details)
}

fn fetch_capability_document(source: &DiscoverySource, concept_id: &str) -> Result<Option<String>> {
    if concept_id.is_empty()
        || !concept_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Ok(None);
    }
    source.read_document(&format!("capabilities/{concept_id}.json"))
}

fn collect_concepts(
    value: &Value,
    doc_domain: Option<&str>,
    doc_category: Option<&str>,
    out: &mut Vec<ConceptHint>,
) -> Result<()> {
    match value.kind() {
        ValueKind::List(items) => {
            for item in items.as_slice() {
                collect_concepts(item, doc_domain, doc_category, out)?;
            }
        }
        ValueKind::Record(fields) => {
            if let Some(nested) = fields.get("concepts") {
                let nested_domain = fields_text(&fields, &["domain", "kind"])
                    .or_else(|| doc_domain.map(str::to_string));
                let nested_category = fields_text(&fields, &["category"])
                    .or_else(|| doc_category.map(str::to_string));
                return collect_concepts(
                    nested,
                    nested_domain.as_deref(),
                    nested_category.as_deref(),
                    out,
                );
            }
            let id = fields_text(&fields, &["id", "concept_id", "conceptId"]);
            let name = fields_text(&fields, &["canonical_name", "package", "module", "name"]);
            if id.is_some() || name.is_some() {
                let title = fields_text(&fields, &["title", "summary", "description"]);
                let category = fields_text(&fields, &["category"])
                    .or_else(|| doc_category.map(str::to_string));
                push_concept_hint(
                    out,
                    ConceptHint {
                        id,
                        name,
                        title,
                        category,
                    },
                )?;
                return Ok(());
            }
            for (key, nested) in fields.iter() {
                match nested.kind() {
                    ValueKind::Record(inner) => {
                        let name =
                            fields_text(&inner, &["canonical_name", "package", "module", "name"]);
                        let title = fields_text(&inner, &["title", "summary", "description"]);
                        let category = fields_text(&inner, &["category"])
                            .or_else(|| doc_category.map(str::to_string));
                        if name.is_some() || title.is_some() {
                            push_concept_hint(
                                out,
                                ConceptHint {
                                    id: Some(key.clone()),
                                    name,
                                    title,
                                    category,
                                },
                            )?;
                        }
                    }
                    ValueKind::Text(text) => {
                        push_concept_hint(
                            out,
                            ConceptHint {
                                id: Some(key.clone()),
                                name: Some(text.as_str().to_string()),
                                title: None,
                                category: doc_category.map(str::to_string),
                            },
                        )?;
                    }
                    _ => {}
                }
            }
        }
        ValueKind::Text(text) => {
            push_concept_hint(
                out,
                ConceptHint {
                    id: Some(text.as_str().to_string()),
                    name: None,
                    title: None,
                    category: doc_category.map(str::to_string),
                },
            )?;
        }
        _ => {}
    }
    Ok(())
}

fn parse_taxonomy_document(
    text: &str,
    expected_domain: &str,
    label: &str,
    inferred_domain: Option<&str>,
    inferred_category: Option<&str>,
) -> Result<(bool, Vec<ConceptHint>)> {
    let document = crate::runtime::parse_json_document(text).map_err(|message| {
        Error::Runtime(
            format!("Registry taxonomy '{label}' is not valid JSON: {message}"),
            Span::unknown(),
        )
    })?;
    let mut hints = Vec::new();
    match document.kind() {
        ValueKind::Record(fields) => {
            if let Some(concepts) = fields.get("concepts") {
                let doc_domain = fields_text(&fields, &["domain", "kind"])
                    .or_else(|| inferred_domain.map(str::to_string))
                    .map(|text| text.to_ascii_lowercase());
                if let Some(domain) = &doc_domain {
                    if domain != expected_domain {
                        return Ok((false, hints));
                    }
                }
                let doc_category = fields_text(&fields, &["category"])
                    .or_else(|| inferred_category.map(str::to_string));
                collect_concepts(
                    concepts,
                    doc_domain.as_deref().or(Some(expected_domain)),
                    doc_category.as_deref(),
                    &mut hints,
                )?;
                return Ok((true, hints));
            }
            if let Some(packages) = fields.get("packages") {
                let doc_domain = fields_text(&fields, &["domain", "kind"])
                    .or_else(|| inferred_domain.map(str::to_string))
                    .map(|text| text.to_ascii_lowercase());
                if let Some(domain) = &doc_domain {
                    if domain != expected_domain {
                        return Ok((false, hints));
                    }
                }
                let category = fields_text(&fields, &["category"])
                    .or_else(|| inferred_category.map(str::to_string));
                collect_concepts(
                    packages,
                    doc_domain.as_deref().or(Some(expected_domain)),
                    category.as_deref(),
                    &mut hints,
                )?;
                return Ok((true, hints));
            }
            if fields.contains_key("canonical_name")
                || fields.contains_key("name")
                || fields.contains_key("package")
                || fields.contains_key("id")
                || fields.contains_key("concept_id")
            {
                let doc_domain = fields_text(&fields, &["domain", "kind"])
                    .or_else(|| inferred_domain.map(str::to_string))
                    .map(|text| text.to_ascii_lowercase());
                if let Some(domain) = &doc_domain {
                    if domain != expected_domain {
                        return Ok((false, hints));
                    }
                }
                let category = fields_text(&fields, &["category"])
                    .or_else(|| inferred_category.map(str::to_string));
                collect_concepts(
                    &document,
                    doc_domain.as_deref().or(Some(expected_domain)),
                    category.as_deref(),
                    &mut hints,
                )?;
                return Ok((true, hints));
            }
            if let Some(entry) = fields.get(expected_domain) {
                let category = match entry.kind() {
                    ValueKind::Record(inner) => fields_text(&inner, &["category"]),
                    _ => None,
                }
                .or_else(|| inferred_category.map(str::to_string));
                collect_concepts(
                    entry,
                    Some(expected_domain),
                    category.as_deref(),
                    &mut hints,
                )?;
                if !hints.is_empty() {
                    return Ok((true, hints));
                }
            }
            if let Some(domains) = fields.get("domains") {
                match domains.kind() {
                    ValueKind::List(items) => {
                        for item in items.as_slice() {
                            if let ValueKind::Record(inner) = item.kind() {
                                let domain = fields_text(&inner, &["domain", "kind", "name"])
                                    .map(|text| text.to_ascii_lowercase());
                                if domain.as_deref() == Some(expected_domain) {
                                    let category = fields_text(&inner, &["category"])
                                        .or_else(|| inferred_category.map(str::to_string));
                                    if let Some(concepts) = inner.get("concepts") {
                                        collect_concepts(
                                            concepts,
                                            Some(expected_domain),
                                            category.as_deref(),
                                            &mut hints,
                                        )?;
                                        return Ok((true, hints));
                                    }
                                }
                            }
                        }
                    }
                    ValueKind::Record(map) => {
                        if let Some(entry) = map.get(expected_domain) {
                            collect_concepts(
                                entry,
                                Some(expected_domain),
                                inferred_category,
                                &mut hints,
                            )?;
                            return Ok((true, hints));
                        }
                    }
                    _ => {}
                }
            }
            Ok((false, hints))
        }
        ValueKind::List(_) => {
            collect_concepts(
                &document,
                Some(expected_domain),
                inferred_category,
                &mut hints,
            )?;
            Ok((true, hints))
        }
        _ => Ok((false, hints)),
    }
}

fn collect_json_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(Error::Io(format!(
                "Cannot read taxonomy directory '{}': {error}",
                dir.display()
            )))
        }
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    for path in paths {
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            Error::Io(format!(
                "Cannot inspect registry file '{}': {error}",
                path.display()
            ))
        })?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            collect_json_files(&path, out)?;
        } else if metadata.is_file()
            && path.extension().and_then(|extension| extension.to_str()) == Some("json")
        {
            out.push(path);
        }
    }
    Ok(())
}

fn local_taxonomy_domain(taxonomy_root: &Path, path: &Path) -> Option<(String, Option<String>)> {
    let relative = path.strip_prefix(taxonomy_root).ok()?;
    let components: Vec<String> = relative
        .components()
        .filter_map(|component| component.as_os_str().to_str().map(str::to_string))
        .collect();
    if components.len() >= 2 {
        let domain = components[0].to_ascii_lowercase();
        let category = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.to_ascii_lowercase());
        return Some((domain, category));
    }
    if components.len() == 1 {
        let domain = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.to_ascii_lowercase())?;
        return Some((domain, None));
    }
    None
}

fn load_taxonomy_hints(source: &DiscoverySource, domain: &str) -> Result<(Vec<ConceptHint>, bool)> {
    let mut hints = Vec::new();
    let mut found_document = false;
    match source {
        DiscoverySource::Directory(root) => {
            let taxonomy_root = root.join("taxonomy");
            let mut files = Vec::new();
            collect_json_files(&taxonomy_root, &mut files)?;
            for path in files {
                let label = path.display().to_string();
                let text = fs::read_to_string(&path).map_err(|error| {
                    Error::Io(format!(
                        "Cannot read registry taxonomy '{}': {error}",
                        path.display()
                    ))
                })?;
                let inferred = local_taxonomy_domain(&taxonomy_root, &path);
                let (inferred_domain, inferred_category) = match &inferred {
                    Some((domain, category)) => (Some(domain.as_str()), Some(category.as_deref())),
                    None => (None, None),
                };
                let (applies, mut parsed) = parse_taxonomy_document(
                    &text,
                    domain,
                    &label,
                    inferred_domain,
                    inferred_category.flatten(),
                )?;
                if applies {
                    found_document = true;
                    if hints.len() + parsed.len() > MAX_DISCOVERY_HINTS {
                        return Err(Error::Runtime(
                            format!(
                                "Registry taxonomy for domain '{domain}' exceeds the discovery \
                                 limit of {MAX_DISCOVERY_HINTS} concept hints"
                            ),
                            Span::unknown(),
                        ));
                    }
                    hints.append(&mut parsed);
                }
            }
            let root_taxonomy = root.join("domain_taxonomy.json");
            if root_taxonomy.is_file() {
                let label = root_taxonomy.display().to_string();
                let text = fs::read_to_string(&root_taxonomy).map_err(|error| {
                    Error::Io(format!(
                        "Cannot read registry taxonomy '{}': {error}",
                        root_taxonomy.display()
                    ))
                })?;
                let (applies, mut parsed) =
                    parse_taxonomy_document(&text, domain, &label, None, None)?;
                if applies {
                    found_document = true;
                    if hints.len() + parsed.len() > MAX_DISCOVERY_HINTS {
                        return Err(Error::Runtime(
                            format!(
                                "Registry taxonomy for domain '{domain}' exceeds the discovery \
                                 limit of {MAX_DISCOVERY_HINTS} concept hints"
                            ),
                            Span::unknown(),
                        ));
                    }
                    hints.append(&mut parsed);
                }
            }
        }
        DiscoverySource::Remote(registry) => {
            let mut candidates = vec![
                format!("taxonomy/{domain}.json"),
                "domain_taxonomy.json".to_string(),
                format!("taxonomy/{domain}/{domain}.json"),
            ];
            if let Some(category) = domain_taxonomy_hint(domain) {
                candidates.push(format!("taxonomy/{domain}/{category}.json"));
            }
            let mut seen = BTreeSet::new();
            for relative in candidates {
                if !seen.insert(relative.clone()) {
                    continue;
                }
                let Some(text) = registry.document_optional(&relative)? else {
                    continue;
                };
                let (inferred_domain, inferred_category) =
                    if let Some(rest) = relative.strip_prefix(&format!("taxonomy/{domain}/")) {
                        (
                            Some(domain.to_string()),
                            rest.strip_suffix(".json").map(str::to_string),
                        )
                    } else if relative == format!("taxonomy/{domain}.json") {
                        (Some(domain.to_string()), None)
                    } else {
                        (None, None)
                    };
                let (applies, mut parsed) = parse_taxonomy_document(
                    &text,
                    domain,
                    &relative,
                    inferred_domain.as_deref(),
                    inferred_category.as_deref(),
                )?;
                if applies {
                    found_document = true;
                    if hints.len() + parsed.len() > MAX_DISCOVERY_HINTS {
                        return Err(Error::Runtime(
                            format!(
                                "Registry taxonomy for domain '{domain}' exceeds the discovery \
                                 limit of {MAX_DISCOVERY_HINTS} concept hints"
                            ),
                            Span::unknown(),
                        ));
                    }
                    hints.append(&mut parsed);
                }
            }
        }
    }
    hints.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.id.cmp(&right.id))
    });
    hints.dedup_by(|left, right| left.name == right.name && left.id == right.id);
    Ok((hints, found_document))
}

fn apply_context(pkg: &mut DiscoveryPackage, context: &DiscoveryContext) {
    if pkg.domain.is_none() {
        pkg.domain = context.domain.clone();
    }
    pkg.categories.extend(context.categories.iter().cloned());
    if let Some(domain) = &context.domain {
        pkg.categories.push(domain.clone());
    }
    normalize_string_list(&mut pkg.categories);
    if pkg.summary.is_none() {
        pkg.summary = context.summary.clone();
    }
    pkg.capabilities
        .extend(context.capabilities.iter().cloned());
    normalize_string_list(&mut pkg.capabilities);
    if pkg.concept_id.is_none() {
        pkg.concept_id = context.concept_id.clone();
    }
    if pkg.explicit_verified.is_none() {
        pkg.explicit_verified = context.verified;
    }
}

fn local_module_package(root: &Path, name: &str) -> Option<DiscoveryPackage> {
    let registry = DirRegistry::new(root);
    let versions = registry.versions(name);
    if versions.is_empty() {
        return None;
    }
    let mut pkg = DiscoveryPackage {
        name: name.to_string(),
        ..DiscoveryPackage::default()
    };
    for version in versions {
        let sha256 = registry
            .module_contents(name, &version)
            .map(|bytes| manifest::content_digest(&bytes));
        pkg.versions.push(VersionRecord {
            version: Some(version),
            sha256,
            url: registry.module_path(name, &version),
            ..VersionRecord::default()
        });
    }
    pkg.versions.sort_by_key(|left| left.version);
    Some(pkg)
}

fn package_matches_domain(pkg: &DiscoveryPackage, domain: &str) -> bool {
    let lower_domain = domain.to_ascii_lowercase();
    let prefix = format!("{lower_domain}_");
    pkg.domain.as_deref() == Some(lower_domain.as_str())
        || pkg
            .categories
            .iter()
            .any(|category| category.eq_ignore_ascii_case(&lower_domain))
        || pkg.versions.iter().any(|version| {
            version.domain.as_deref() == Some(lower_domain.as_str())
                || version
                    .categories
                    .iter()
                    .any(|category| category.eq_ignore_ascii_case(&lower_domain))
        })
        || pkg.name.to_ascii_lowercase().starts_with(&prefix)
}

fn evaluate_provenance(
    raw: Option<&RawProvenance>,
    explicit: Option<bool>,
    name: &str,
    version: Version,
    sha256: Option<&str>,
    url: &str,
    trusted: &TrustedKeys,
) -> (String, bool, Option<String>) {
    if let Some(raw) = raw {
        let publisher = (!raw.publisher.is_empty()).then(|| raw.publisher.clone());
        if let (Some(public_key), Some(signature)) = (&raw.public_key, &raw.signature) {
            let check = registry::PackageProvenance {
                publisher: &raw.publisher,
                public_key,
                signature,
                manifest: raw.manifest.as_deref(),
                manifest_sha256: raw.manifest_sha256.as_deref(),
                manifest_url: raw.manifest_url.as_deref(),
            };
            match registry::verify_package_provenance(
                name,
                &version,
                sha256.unwrap_or(""),
                url,
                check,
                trusted,
            ) {
                Ok(()) => ("verified".to_string(), true, publisher),
                Err(_) => {
                    let untrusted = trusted.is_empty()
                        || matches!(trusted.contains_public_key(public_key), Ok(false));
                    let status = if untrusted { "untrusted" } else { "invalid" };
                    (status.to_string(), false, publisher)
                }
            }
        } else {
            ("invalid".to_string(), false, publisher)
        }
    } else if explicit == Some(true) {
        ("verified".to_string(), true, None)
    } else if explicit == Some(false) {
        ("unverified".to_string(), false, None)
    } else {
        ("unsigned".to_string(), false, None)
    }
}

fn resolve_package(
    pkg: &DiscoveryPackage,
    requested: Option<Version>,
    trusted: &TrustedKeys,
) -> Result<ResolvedPackage> {
    let mut versions: Vec<Version> = pkg
        .versions
        .iter()
        .filter_map(|record| record.version)
        .collect();
    versions.sort();
    versions.dedup();
    let latest_version = *versions.iter().max().ok_or_else(|| {
        Error::Runtime(
            format!("Package '{}' has no published versions", pkg.name),
            Span::unknown(),
        )
    })?;
    let version = requested.unwrap_or(latest_version);
    if !versions.contains(&version) {
        return Err(Error::Runtime(
            format!(
                "Version {version} is not published for package '{}'; available versions: {}",
                pkg.name,
                versions
                    .iter()
                    .map(Version::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Span::unknown(),
        ));
    }
    let record = pkg
        .versions
        .iter()
        .find(|record| record.version == Some(version))
        .ok_or_else(|| {
            Error::Runtime(
                format!(
                    "Package '{}' has no index record for version {version}",
                    pkg.name
                ),
                Span::unknown(),
            )
        })?;
    let mut dependencies = pkg.dependencies.clone();
    dependencies.extend(record.dependencies.iter().cloned());
    normalize_string_list(&mut dependencies);
    let mut capabilities = pkg.capabilities.clone();
    capabilities.extend(record.capabilities.iter().cloned());
    if let Some(id) = &pkg.concept_id {
        capabilities.push(id.clone());
    }
    normalize_string_list(&mut capabilities);
    let domain = record.domain.clone().or_else(|| pkg.domain.clone());
    let mut categories = pkg.categories.clone();
    categories.extend(record.categories.iter().cloned());
    if let Some(domain) = &domain {
        categories.push(domain.clone());
    }
    normalize_string_list(&mut categories);
    let license = record.license.clone().or_else(|| pkg.license.clone());
    let summary = record.summary.clone().or_else(|| pkg.summary.clone());
    let raw_provenance = record.provenance.as_ref().or(pkg.provenance.as_ref());
    let explicit = record.explicit_verified.or(pkg.explicit_verified);
    let url = record.url.clone().unwrap_or_default();
    let (provenance, verified, publisher) = evaluate_provenance(
        raw_provenance,
        explicit,
        &pkg.name,
        version,
        record.sha256.as_deref(),
        &url,
        trusted,
    );
    Ok(ResolvedPackage {
        name: pkg.name.clone(),
        latest_version,
        version,
        versions,
        license,
        summary,
        domain,
        categories,
        verified,
        provenance,
        publisher,
        sha256: record.sha256.clone(),
        dependencies,
        capabilities,
    })
}

fn discovery_candidates(
    project: Option<&Path>,
    options: &Options,
    domain: &str,
    stop_at_limit: Option<usize>,
) -> Result<Vec<ResolvedPackage>> {
    validate_domain(domain)?;
    let cwd = env::current_dir()
        .map_err(|error| Error::Io(format!("Cannot read the working directory: {error}")))?;
    let cache_base = project.map(Path::to_path_buf).unwrap_or(cwd);
    let source = DiscoverySource::open(project, &cache_base, options)?;
    let trusted = load_trusted_keys(project, options)?;
    let (hints, found_taxonomy) = load_taxonomy_hints(&source, domain)?;
    if !found_taxonomy && source.directory_root().is_none() {
        if source.is_remote_offline() {
            return Err(Error::Runtime(
                format!(
                    "Offline registry cache miss for the taxonomy of package domain '{domain}': \
                     run the command online first to populate the cache"
                ),
                Span::unknown(),
            ));
        }
        return Err(Error::Runtime(
            format!(
                "Registry did not publish taxonomy for package domain '{domain}': no taxonomy \
                 document was found for this domain"
            ),
            Span::unknown(),
        ));
    }
    let mut budget = DiscoveryBudget::default();
    let mut contexts: BTreeMap<String, (String, DiscoveryContext)> = BTreeMap::new();
    let mut insert_candidate = |name: String, context: DiscoveryContext| -> Result<()> {
        if !manifest::is_module_name(&name) {
            return Ok(());
        }
        let key = name.to_ascii_lowercase();
        if let Some((_, existing)) = contexts.get_mut(&key) {
            existing.domain = existing.domain.take().or(context.domain.clone());
            existing
                .categories
                .extend(context.categories.iter().cloned());
            normalize_string_list(&mut existing.categories);
            if existing.summary.is_none() {
                existing.summary = context.summary.clone();
            }
            existing
                .capabilities
                .extend(context.capabilities.iter().cloned());
            normalize_string_list(&mut existing.capabilities);
            if existing.concept_id.is_none() {
                existing.concept_id = context.concept_id.clone();
            }
            if existing.verified.is_none() {
                existing.verified = context.verified;
            }
        } else {
            if contexts.len() >= MAX_DISCOVERY_CANDIDATES {
                return Err(Error::Runtime(
                    format!(
                        "Registry discovery exceeded the limit of {MAX_DISCOVERY_CANDIDATES} \
                         candidate packages; narrow the requested domain or taxonomy"
                    ),
                    Span::unknown(),
                ));
            }
            contexts.insert(key, (name, context));
        }
        Ok(())
    };
    let mut fetched_capabilities: BTreeSet<String> = BTreeSet::new();
    for hint in &hints {
        let mut context = DiscoveryContext {
            domain: Some(domain.to_string()),
            categories: hint.category.iter().cloned().collect(),
            summary: hint.title.clone(),
            capabilities: Vec::new(),
            concept_id: hint.id.clone(),
            verified: None,
        };
        if !context.categories.iter().any(|category| category == domain) {
            context.categories.push(domain.to_string());
        }
        normalized_lowercase(&mut context.categories);
        if let Some(id) = &hint.id {
            context.capabilities.push(id.clone());
            if fetched_capabilities.insert(id.clone()) {
                budget.consume(&format!("capability document for '{id}'"))?;
                if let Some(text) = fetch_capability_document(&source, id)? {
                    let details = parse_capability_document(&text)?;
                    context.capabilities.extend(details.capabilities);
                    normalize_string_list(&mut context.capabilities);
                    if details.verified.is_some() {
                        context.verified = details.verified;
                    }
                    for package in details.packages {
                        insert_candidate(package, context.clone())?;
                    }
                }
            }
        }
        if let Some(name) = &hint.name {
            insert_candidate(name.clone(), context)?;
        }
    }
    if let Some(root) = source.directory_root() {
        let modules_dir = root.join("modules");
        if let Ok(entries) = fs::read_dir(&modules_dir) {
            let mut local_names = Vec::new();
            for entry in entries.flatten() {
                if !entry.path().is_dir() {
                    continue;
                }
                let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                if manifest::is_module_name(&name) {
                    local_names.push(name);
                }
            }
            local_names.sort();
            for name in local_names {
                let lower = name.to_ascii_lowercase();
                let prefix = format!("{domain}_");
                if lower.starts_with(&prefix) {
                    insert_candidate(
                        name,
                        DiscoveryContext {
                            domain: Some(domain.to_string()),
                            categories: vec![domain.to_string()],
                            ..DiscoveryContext::default()
                        },
                    )?;
                }
            }
        }
    }
    let mut preloaded: BTreeMap<String, DiscoveryPackage> = BTreeMap::new();
    if let Some(root) = source.directory_root() {
        let mut files = Vec::new();
        collect_json_files(&root.join("index"), &mut files)?;
        let domain_prefix = format!("{domain}_");
        for file in files {
            let stem = file
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("unknown")
                .to_string();
            let stem_lower = stem.to_ascii_lowercase();
            let relevant =
                contexts.contains_key(&stem_lower) || stem_lower.starts_with(&domain_prefix);
            let text = match fs::read_to_string(&file) {
                Ok(text) => text,
                Err(error) if relevant => {
                    return Err(Error::Io(format!(
                        "Cannot read registry index '{}': {error}",
                        file.display()
                    )))
                }
                Err(_) => continue,
            };
            match parse_package_document(&stem, &text) {
                Ok(pkg) => {
                    if relevant || package_matches_domain(&pkg, domain) {
                        preloaded.insert(pkg.name.to_ascii_lowercase(), pkg);
                    }
                }
                Err(error) if relevant => return Err(error),
                Err(_) => continue,
            }
        }
    }
    let mut ordered_keys: BTreeSet<String> = contexts.keys().cloned().collect();
    for (key, pkg) in &preloaded {
        if package_matches_domain(pkg, domain) {
            ordered_keys.insert(key.clone());
        }
    }
    let mut packages: BTreeMap<String, DiscoveryPackage> = BTreeMap::new();
    let mut reached_limit = false;
    for key in ordered_keys {
        if stop_at_limit.is_some_and(|limit| packages.len() >= limit) {
            reached_limit = true;
            break;
        }
        if let Some((name, context)) = contexts.remove(&key) {
            let mut pkg = if let Some(pkg) = preloaded.remove(&key) {
                pkg
            } else {
                budget.consume(&format!("index document for '{name}'"))?;
                if let Some(text) = source.read_document(&registry::index_relative_path(&name))? {
                    parse_package_document(&name, &text)?
                } else if let Some(root) = source.directory_root() {
                    match local_module_package(root, &name) {
                        Some(pkg) => pkg,
                        None => continue,
                    }
                } else if source.is_remote_offline() {
                    return Err(Error::Runtime(
                        format!(
                            "Offline registry cache miss for the index of package '{name}': run \
                             the command online first to populate the cache"
                        ),
                        Span::unknown(),
                    ));
                } else {
                    continue;
                }
            };
            apply_context(&mut pkg, &context);
            packages.insert(key, pkg);
        } else if let Some(pkg) = preloaded.remove(&key) {
            packages.insert(key, pkg);
        }
    }
    if !reached_limit {
        for (key, pkg) in preloaded {
            if package_matches_domain(&pkg, domain) {
                packages.insert(key, pkg);
            }
        }
    }
    let mut resolved = Vec::new();
    for (_key, pkg) in packages {
        resolved.push(resolve_package(&pkg, None, &trusted)?);
    }
    Ok(resolved)
}

fn normalized_lowercase(values: &mut Vec<String>) {
    for value in values.iter_mut() {
        *value = value.to_ascii_lowercase();
    }
    normalize_string_list(values);
}

fn discovered_packages(
    project: Option<&Path>,
    options: &Options,
    domain: &str,
    query: Option<&str>,
) -> Result<Vec<ResolvedPackage>> {
    let has_query = query.is_some_and(|query| !query.trim().is_empty());
    let stop_at_limit = if has_query { None } else { options.limit };
    let mut packages = discovery_candidates(project, options, domain, stop_at_limit)?;
    if let Some(query) = query {
        let trimmed = query.trim();
        if !trimmed.is_empty() {
            packages.retain(|pkg| {
                let needle = trimmed.to_lowercase();
                pkg.name.to_lowercase().contains(&needle)
                    || pkg
                        .summary
                        .as_deref()
                        .is_some_and(|summary| summary.to_lowercase().contains(&needle))
                    || pkg
                        .capabilities
                        .iter()
                        .any(|capability| capability.to_lowercase().contains(&needle))
                    || pkg
                        .categories
                        .iter()
                        .any(|category| category.to_lowercase().contains(&needle))
            });
        }
    }
    packages.sort_by(|left, right| {
        left.name
            .to_ascii_lowercase()
            .cmp(&right.name.to_ascii_lowercase())
            .then_with(|| left.name.cmp(&right.name))
    });
    if let Some(limit) = options.limit {
        packages.truncate(limit);
    }
    Ok(packages)
}

fn option_text_value(value: &Option<String>) -> Value {
    value
        .as_ref()
        .map(|text| Value::Text(text.clone()))
        .unwrap_or_else(Value::Nothing)
}

fn string_list_value(values: &[String]) -> Value {
    Value::list(
        values
            .iter()
            .map(|value| Value::Text(value.clone()))
            .collect(),
    )
}

fn version_list_value(versions: &[Version]) -> Value {
    Value::list(
        versions
            .iter()
            .map(|version| Value::Text(version.to_string()))
            .collect(),
    )
}

fn resolved_package_value(pkg: &ResolvedPackage) -> Value {
    let mut fields = Fields::new();
    fields.insert("name".to_string(), Value::Text(pkg.name.clone()));
    fields.insert("version".to_string(), Value::Text(pkg.version.to_string()));
    fields.insert(
        "latest".to_string(),
        Value::Text(pkg.latest_version.to_string()),
    );
    fields.insert("versions".to_string(), version_list_value(&pkg.versions));
    fields.insert("license".to_string(), option_text_value(&pkg.license));
    fields.insert("summary".to_string(), option_text_value(&pkg.summary));
    fields.insert("description".to_string(), option_text_value(&pkg.summary));
    fields.insert("domain".to_string(), option_text_value(&pkg.domain));
    fields.insert("kind".to_string(), option_text_value(&pkg.domain));
    fields.insert("categories".to_string(), string_list_value(&pkg.categories));
    fields.insert("verified".to_string(), Value::YesNo(pkg.verified));
    fields.insert(
        "provenance".to_string(),
        Value::Text(pkg.provenance.clone()),
    );
    fields.insert("publisher".to_string(), option_text_value(&pkg.publisher));
    fields.insert("sha256".to_string(), option_text_value(&pkg.sha256));
    fields.insert("checksum".to_string(), option_text_value(&pkg.sha256));
    fields.insert(
        "dependencies".to_string(),
        string_list_value(&pkg.dependencies),
    );
    fields.insert(
        "capabilities".to_string(),
        string_list_value(&pkg.capabilities),
    );
    Value::record(fields)
}

fn render_package_list(packages: &[ResolvedPackage], json: bool, empty: &str) -> Result<String> {
    if json {
        let items: Vec<Value> = packages.iter().map(resolved_package_value).collect();
        let rendered = crate::runtime::json_stringify(&Value::list(items))
            .map_err(|message| Error::Runtime(message, Span::unknown()))?;
        return Ok(format!("{rendered}\n"));
    }
    if packages.is_empty() {
        return Ok(format!("{empty}\n"));
    }
    let mut out = String::new();
    for pkg in packages {
        let license = pkg.license.as_deref().unwrap_or("unknown");
        let summary = pkg.summary.as_deref().unwrap_or("(no summary)");
        out.push_str(&format!(
            "{} {} | license: {} | verified: {} | summary: {}\n",
            pkg.name,
            pkg.version,
            license,
            if pkg.verified { "yes" } else { "no" },
            summary
        ));
    }
    Ok(out)
}

fn render_package_info(pkg: &ResolvedPackage, json: bool) -> Result<String> {
    if json {
        let rendered = crate::runtime::json_stringify(&resolved_package_value(pkg))
            .map_err(|message| Error::Runtime(message, Span::unknown()))?;
        return Ok(format!("{rendered}\n"));
    }
    let versions = pkg
        .versions
        .iter()
        .map(Version::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let dependencies = if pkg.dependencies.is_empty() {
        "(none)".to_string()
    } else {
        pkg.dependencies.join(", ")
    };
    let capabilities = if pkg.capabilities.is_empty() {
        "(none)".to_string()
    } else {
        pkg.capabilities.join(", ")
    };
    let mut out = String::new();
    out.push_str(&format!("name: {}\n", pkg.name));
    out.push_str(&format!("latest: {}\n", pkg.latest_version));
    out.push_str(&format!("version: {}\n", pkg.version));
    out.push_str(&format!("versions: {}\n", versions));
    out.push_str(&format!(
        "license: {}\n",
        pkg.license.as_deref().unwrap_or("(none)")
    ));
    out.push_str(&format!(
        "summary: {}\n",
        pkg.summary.as_deref().unwrap_or("(none)")
    ));
    out.push_str(&format!(
        "domain: {}\n",
        pkg.domain.as_deref().unwrap_or("(none)")
    ));
    out.push_str(&format!(
        "verified: {}\n",
        if pkg.verified { "yes" } else { "no" }
    ));
    out.push_str(&format!("provenance: {}\n", pkg.provenance));
    if let Some(publisher) = &pkg.publisher {
        out.push_str(&format!("publisher: {publisher}\n"));
    }
    out.push_str(&format!(
        "sha256: {}\n",
        pkg.sha256.as_deref().unwrap_or("(none)")
    ));
    out.push_str(&format!("dependencies: {dependencies}\n"));
    out.push_str(&format!("capabilities: {capabilities}\n"));
    Ok(out)
}

fn cmd_search(options: &Options) -> Result<String> {
    let project = optional_project_root();
    if let Some(category) = &options.category {
        if options.positionals.len() > 1 {
            return Err(Error::Runtime(
                "rb search takes at most one search term with --category, as in `rb search json \
                 --category data`"
                    .to_string(),
                Span::unknown(),
            ));
        }
        let query = options.positionals.first().map(String::as_str);
        let packages = discovered_packages(project.as_deref(), options, category, query)?;
        let empty = match query {
            Some(term) => format!("No packages matching '{term}' in category '{category}'"),
            None => format!("No packages found in category '{category}'"),
        };
        return render_package_list(&packages, options.json, &empty);
    }
    if options.positionals.len() != 1 {
        return Err(Error::Runtime(
            "rb search needs exactly one search term, as in `rb search json` (or pass \
             --category <domain>)"
                .to_string(),
            Span::unknown(),
        ));
    }
    if options.limit.is_some() || options.json {
        return Err(Error::Runtime(
            "rb search --json/--limit needs --category <domain>".to_string(),
            Span::unknown(),
        ));
    }
    let term = &options.positionals[0];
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

fn cmd_list(options: &Options) -> Result<String> {
    if !options.positionals.is_empty() {
        return Err(Error::Runtime(
            "rb pkg list takes no package names; pass --kind <domain>".to_string(),
            Span::unknown(),
        ));
    }
    let Some(category) = &options.category else {
        return Err(Error::Runtime(
            format!(
                "rb pkg list needs --kind <domain>; expected one of: {}",
                STANDARD_DOMAINS.join(", ")
            ),
            Span::unknown(),
        ));
    };
    let project = optional_project_root();
    let packages = discovered_packages(project.as_deref(), options, category, None)?;
    let empty = format!("No packages found in domain '{category}'");
    render_package_list(&packages, options.json, &empty)
}

fn enrich_package_capabilities(source: &DiscoverySource, pkg: &mut DiscoveryPackage) -> Result<()> {
    let mut ids = Vec::new();
    if let Some(id) = &pkg.concept_id {
        ids.push(id.clone());
    }
    ids.extend(pkg.capabilities.iter().cloned());
    for version in &pkg.versions {
        ids.extend(version.capabilities.iter().cloned());
    }
    normalize_string_list(&mut ids);
    let mut budget = DiscoveryBudget::default();
    for id in ids {
        budget.consume(&format!("capability document for '{id}'"))?;
        if let Some(text) = fetch_capability_document(source, &id)? {
            let details = parse_capability_document(&text)?;
            pkg.capabilities.extend(details.capabilities);
            if pkg.explicit_verified.is_none() {
                pkg.explicit_verified = details.verified;
            }
        }
    }
    normalize_string_list(&mut pkg.capabilities);
    Ok(())
}

fn cmd_info(options: &Options) -> Result<String> {
    if options.positionals.len() != 1 {
        return Err(Error::Runtime(
            "rb pkg info needs exactly one package name, as in `rb pkg info Foo`".to_string(),
            Span::unknown(),
        ));
    }
    let name = &options.positionals[0];
    check_package_name(name)?;
    let requested = match &options.version {
        Some(text) => Some(Version::parse(text)?),
        None => None,
    };
    let project = optional_project_root();
    let cwd = env::current_dir()
        .map_err(|error| Error::Io(format!("Cannot read the working directory: {error}")))?;
    let cache_base = project.clone().unwrap_or(cwd);
    let source = DiscoverySource::open(project.as_deref(), &cache_base, options)?;
    let trusted = load_trusted_keys(project.as_deref(), options)?;
    let mut document = source.read_document(&registry::index_relative_path(name))?;
    if document.is_none() {
        let lowercase = name.to_ascii_lowercase();
        let flat = format!("index/{lowercase}.json");
        if flat != registry::index_relative_path(name) {
            document = source.read_document(&flat)?;
        }
    }
    let mut pkg = match document {
        Some(text) => parse_package_document(name, &text)?,
        None => {
            if let Some(root) = source.directory_root() {
                match local_module_package(root, name) {
                    Some(pkg) => pkg,
                    None => {
                        return Err(Error::Runtime(
                            format!("Package '{name}' was not found in the package registry"),
                            Span::unknown(),
                        ))
                    }
                }
            } else if source.is_remote_offline() {
                return Err(Error::Runtime(
                    format!(
                        "Offline registry cache miss for package '{name}': run the command \
                         online first to populate the cache"
                    ),
                    Span::unknown(),
                ));
            } else {
                return Err(Error::Runtime(
                    format!("Package '{name}' was not found in the package registry"),
                    Span::unknown(),
                ));
            }
        }
    };
    enrich_package_capabilities(&source, &mut pkg)?;
    let resolved = resolve_package(&pkg, requested, &trusted)?;
    render_package_info(&resolved, options.json)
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
        let locked = read_locked_modules(&root)?;
        if options.frozen {
            check_frozen_manifest_pins(&manifest, &locked, "rb tree")?;
        }
        let pins = pins_from_locked(&locked);
        let registry = build_registry(Some(&root), &root, &locked, options)?;
        resolve_pinned(&manifest, &registry, &pins)?
    };
    if options.frozen {
        check_frozen_lock(&root, &resolution)?;
    }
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
    let known = module_names_in(&registry_root.join("modules"));
    check_typosquat(&known, &name, &format!("rb publish {name}"), options)?;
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
            optional: false,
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

    #[test]
    fn edge_advisory_malformed_version_and_affected_fields_are_refused() {
        let malformed_version =
            r#"{"advisories":[{"package":"Foo","version":"not-a-version","id":"CVE-1"}]}"#;
        let error = parse_advisory_text(malformed_version, "test.json")
            .expect_err("a malformed advisory version must be refused, not widened");
        let message = error.to_string();
        assert!(
            message.contains("Advisory index 'test.json'")
                && message.contains("field 'version'")
                && message.contains("not-a-version"),
            "the malformed version refusal must be labelled, got: {message}"
        );

        for malformed in [
            r#"{"advisories":[{"package":"Foo","affected":"not-a-version","id":"CVE-2"}]}"#,
            r#"{"advisories":[{"package":"Foo","affected":["1.0.0","bogus"],"id":"CVE-3"}]}"#,
            r#"{"advisories":[{"package":"Foo","affected":42,"id":"CVE-4"}]}"#,
        ] {
            let error = parse_advisory_text(malformed, "test.json")
                .expect_err("a malformed advisory affected field must be refused");
            let message = error.to_string();
            assert!(
                message.contains("Advisory index 'test.json'")
                    && message.contains("field 'affected'"),
                "the malformed affected refusal must be labelled, got: {message}"
            );
        }
    }

    #[test]
    fn edge_advisory_non_text_typed_fields_are_refused() {
        let cases = [
            (
                r#"{"advisories":[{"package":"Foo","version":42,"id":"CVE-5"}]}"#,
                "version",
            ),
            (
                r#"{"advisories":[{"package":"Foo","versions":[42],"id":"CVE-6"}]}"#,
                "versions",
            ),
            (
                r#"{"advisories":[{"package":"Foo","affected_versions":42,"id":"CVE-7"}]}"#,
                "affected_versions",
            ),
            (
                r#"{"advisories":[{"package":"Foo","range":42,"id":"CVE-8"}]}"#,
                "range",
            ),
            (
                r#"{"advisories":[{"package":"Foo","yanked":42,"id":"CVE-9"}]}"#,
                "yanked",
            ),
            (
                r#"{"advisories":[{"package":"Foo","yanked":"false","status":42,"id":"CVE-10"}]}"#,
                "status",
            ),
        ];
        for (malformed, field) in cases {
            let error = parse_advisory_text(malformed, "test.json")
                .expect_err("a non-text typed advisory field must be refused, not ignored");
            let message = error.to_string();
            assert!(
                message.contains("Advisory index 'test.json'")
                    && message.contains(&format!("field '{field}'")),
                "the non-text refusal for '{field}' must be labelled, got: {message}"
            );
        }
    }

    #[test]
    fn edge_current_project_root_refuses_marker_only_directory_without_manifest() {
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn marker_only_dir(name: &str, marker: &str) -> (PathBuf, Cleanup) {
            let dir = std::env::temp_dir().join(format!(
                "rb-redblue-package-root-{}-{name}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("src")).expect("marker-only src dir");
            fs::create_dir_all(dir.join("tests")).expect("marker-only tests dir");
            fs::write(
                dir.join("src/tool.rbl"),
                "module tool\n    to answer()\n        give back 42\n    end\n    export all\nend\n",
            )
            .expect("marker-only module");
            fs::write(
                dir.join(marker),
                if marker == "rb.toml" {
                    "[package]\nname = \"tool\"\nversion = \"0.1.0\"\n"
                } else {
                    "{\"name\":\"tool\",\"version\":\"0.1.0\"}\n"
                },
            )
            .expect("marker-only descriptor");
            let canonical = fs::canonicalize(&dir).expect("fixture should canonicalise");
            assert_eq!(
                crate::project::find_test_root(&dir),
                Some(canonical.clone()),
                "the fixture should resolve as its own nearest test root"
            );
            assert!(
                crate::project::find_project_root(&dir).as_deref() != Some(canonical.as_path()),
                "a marker-only directory must not be a redblue.manifest project root"
            );
            (dir.clone(), Cleanup(dir))
        }

        for marker in ["rb.toml", "package.json"] {
            let (dir, _cleanup) = marker_only_dir(&marker.replace('.', "-"), marker);
            let canonical = fs::canonicalize(&dir).expect("fixture should canonicalise");
            match project_root_in(&dir) {
                Ok(root) => {
                    assert_ne!(
                        root, canonical,
                        "a {marker} marker-only directory must not resolve as its own package project root"
                    );
                    assert!(
                        dir.starts_with(&root),
                        "a {marker} marker-only directory may only resolve to an enclosing manifest root, got {}",
                        root.display()
                    );
                }
                Err(error) => {
                    let message = error.to_string();
                    assert!(
                        message.contains("No Redblue project found")
                            && message.contains("redblue.manifest is required"),
                        "the refusal must state that redblue.manifest is required, got: {message}"
                    );
                }
            }
        }
    }

    #[test]
    fn edge_typosquat_exact_name_case_variants_are_not_distance_zero_refusals() {
        let options = Options {
            registry: None,
            cache: None,
            offline: false,
            frozen: false,
            allow_unofficial: false,
            advisories: None,
            ..Options::default()
        };
        let known = vec!["Foo".to_string()];
        for target in ["Foo", "foo", "FOO", "fOo"] {
            check_typosquat(&known, target, "install", &options).unwrap_or_else(|error| {
                panic!("case variant '{target}' must not be a distance-0 typosquat: {error}")
            });
        }
        let error = check_typosquat(&known, "Fo", "install", &options)
            .expect_err("a one-character typo must still be refused");
        let message = error.to_string();
        assert!(
            message.contains("Levenshtein distance 1") && message.contains("Foo"),
            "a real typo should still suggest Foo at distance 1, got: {message}"
        );
    }
}
