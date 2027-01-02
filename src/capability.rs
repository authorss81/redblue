//! Capability-based sandboxing for `rb run`.
//!
//! A Redblue program has always had the host's ambient authority: `files.write`
//! writes anywhere the process can, `network.get` reaches anywhere the network
//! reaches, and an `import` reads whatever module file the search finds. That is
//! the right default for a program its author runs, and it is the wrong default
//! for code the author did not write — a third-party package, a downloaded
//! script, a tool run from a pipeline.
//!
//! `rb run` therefore accepts six capability flags, one per authority the
//! runtime can exercise on a program's behalf:
//!
//! | Flag | Authority |
//! |---|---|
//! | `--allow-read[=<path>]` | reading files, listing paths, importing modules |
//! | `--allow-write[=<path>]` | writing, appending, deleting, copying, renaming |
//! | `--allow-net` | `network.get` and `network.post` |
//! | `--allow-env` | the process environment (accepted for forward compatibility; no shipped builtin reads it yet) |
//! | `--allow-ffi` | the opt-in `ffi` bridge to native shared libraries |
//! | `--allow-window` | the opt-in `window` module: OS windows, surfaces and input |
//!
//! Any capability flag — including `--allow-env` — engages the sandbox, so a
//! run that names only an authority the runtime cannot yet exercise still
//! denies everything else. A bare flag grants the whole capability.
//! `--allow-read=<path>` and `--allow-write=<path>` grant it only inside
//! `<path>`, and may be repeated to
//! grant several roots. A scoped grant refuses every `..` segment rather than
//! folding it in text: a lexical fold hides a `..` that the filesystem resolves
//! against a symbolic link's target, which is how `root/link/../secret` leaves
//! the root. Scoped paths are canonicalized so a symbolic link inside a granted
//! root cannot reach outside it either: a scope that could be escaped by
//! spelling or by a link is not a scope.
//!
//! **Default compatibility mode.** With no capability flag at all the sandbox is
//! inactive and every call behaves exactly as it did before this module existed.
//! A sandbox is only installed when the caller asks for one, so an existing
//! program, example, test or module keeps its ambient authority and nothing in
//! the corpus changes behaviour.
//!
//! A denied call fails with a catchable `Runtime` error whose message begins
//! `PermissionError:` and names the capability it wanted and the flag that would
//! grant it, so a program that catches errors can report the denial itself.

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::{Component, Path};
use std::sync::Mutex;

use crate::error::{Error, Result, Span};
use crate::value::Value;

/// One authority the runtime can exercise for a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    /// Reading a file, listing a directory, or loading an imported module.
    Read,
    /// Writing, appending, deleting, copying or renaming a file.
    Write,
    /// Reaching the network.
    Net,
    /// Reading the process environment.
    Env,
    /// Reaching a native shared library through the `ffi` module.
    Ffi,
    /// Reaching OS windows, pixel surfaces and input events through `window`.
    Window,
}

impl Capability {
    /// The name the denial message and the flag are built from.
    pub fn name(self) -> &'static str {
        match self {
            Capability::Read => "read",
            Capability::Write => "write",
            Capability::Net => "net",
            Capability::Env => "env",
            Capability::Ffi => "ffi",
            Capability::Window => "window",
        }
    }

    /// The flag that grants this capability.
    pub fn flag(self) -> &'static str {
        match self {
            Capability::Read => "--allow-read",
            Capability::Write => "--allow-write",
            Capability::Net => "--allow-net",
            Capability::Env => "--allow-env",
            Capability::Ffi => "--allow-ffi",
            Capability::Window => "--allow-window",
        }
    }

    /// Parses one capability name from a package manifest.
    ///
    /// The canonical names are the six [`Capability::name`] spellings; a few
    /// human-friendly aliases (`network`, `filesystem`) are accepted so a
    /// manifest can read the way its author expects.
    pub fn from_name(name: &str) -> Option<Capability> {
        match name.trim().to_ascii_lowercase().as_str() {
            "read" | "filesystem" | "fs" => Some(Capability::Read),
            "write" => Some(Capability::Write),
            "net" | "network" => Some(Capability::Net),
            "env" | "environment" => Some(Capability::Env),
            "ffi" | "native" => Some(Capability::Ffi),
            "window" | "gui" | "display" => Some(Capability::Window),
            _ => None,
        }
    }

    /// The canonical names a manifest may declare.
    pub fn accepted_names() -> &'static str {
        "read, write, net, env, ffi, window (or none)"
    }

    /// Every capability, in the order the manifest parser accepts them.
    pub const ALL: &'static [Capability] = &[
        Capability::Read,
        Capability::Write,
        Capability::Net,
        Capability::Env,
        Capability::Ffi,
        Capability::Window,
    ];

    /// Every capability as an owned list.
    pub fn all() -> Vec<Capability> {
        Self::ALL.to_vec()
    }

    fn bit(self) -> u8 {
        match self {
            Capability::Read => 1 << 0,
            Capability::Write => 1 << 1,
            Capability::Net => 1 << 2,
            Capability::Env => 1 << 3,
            Capability::Ffi => 1 << 4,
            Capability::Window => 1 << 5,
        }
    }
}

const ALL_CAPABILITY_MASK: u8 = (1 << 6) - 1;

fn capability_mask(allowed: &[Capability]) -> u8 {
    allowed
        .iter()
        .fold(0, |mask, capability| mask | capability.bit())
}

/// One package's declared capability set while its code is running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageCapability {
    /// The package name named in diagnostics.
    pub package: String,
    /// The capabilities its manifest declared.
    pub allowed: Vec<Capability>,
}

impl PackageCapability {
    /// Whether this package declared `capability`.
    pub fn allows(&self, capability: Capability) -> bool {
        self.allowed.contains(&capability)
    }
}

// The package scopes currently executing, innermost last.
//
// A module's declared capabilities apply only to code from that module: a
// function it exports runs with its own scope, and an operation outside its
// declaration is a catchable `PermissionError:` even when the CLI granted the
// capability. The stack is thread-local because each program runs on its own
// isolated thread, and concurrent VMs in tests must not see one another's
// package declarations.
//
// A scope stores its capability set as a small bitmask and an ambient scope
// borrows its `"program"` name: entering a scope on the per-call hot path
// performs no heap allocation for the capability list.
#[derive(Clone, Debug)]
struct PackageScope {
    package: Cow<'static, str>,
    allowed: u8,
}

impl PackageScope {
    fn allows(&self, capability: Capability) -> bool {
        self.allowed & capability.bit() != 0
    }

    fn to_capability(&self) -> PackageCapability {
        PackageCapability {
            package: self.package.as_ref().to_string(),
            allowed: Capability::ALL
                .iter()
                .copied()
                .filter(|capability| self.allows(*capability))
                .collect(),
        }
    }
}

struct PackageState {
    stack: Vec<(u64, PackageScope)>,
    generation: u64,
    invalidated_guards: usize,
}

thread_local! {
    static PACKAGE_STATE: RefCell<PackageState> = const {
        RefCell::new(PackageState {
            stack: Vec::new(),
            generation: 0,
            invalidated_guards: 0,
        })
    };
}
static NEXT_PACKAGE_GUARD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn push_scope(package: Cow<'static, str>, allowed: u8) -> PackageGuard {
    let id = NEXT_PACKAGE_GUARD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let generation = PACKAGE_STATE.with(|state| {
        let mut state = state.borrow_mut();
        let generation = state.generation;
        state.stack.push((id, PackageScope { package, allowed }));
        generation
    });
    PackageGuard { id, generation }
}

/// Pushes one package capability scope and returns a guard that pops it.
pub fn enter_package(
    package: impl Into<String>,
    allowed: impl AsRef<[Capability]>,
) -> PackageGuard {
    push_scope(
        Cow::Owned(package.into()),
        capability_mask(allowed.as_ref()),
    )
}

/// Enters the package scope a function was declared in.
///
/// A function declared in a package carries that package's declaration and
/// runs under it. A function declared with no package declaration is ambient:
/// it gets an unrestricted scope rather than inheriting whichever package
/// happened to call it. When the stack is already empty, ambient is the state
/// the empty stack already represents, so no guard is pushed and the common
/// per-call path does no thread-local write or allocation.
pub fn enter_function_package(package: Option<&PackageCapability>) -> Option<PackageGuard> {
    match package {
        Some(package) => Some(push_scope(
            Cow::Owned(package.package.clone()),
            capability_mask(&package.allowed),
        )),
        None => {
            let outer_scope_active = PACKAGE_STATE.with(|state| !state.borrow().stack.is_empty());
            if outer_scope_active {
                Some(push_scope(Cow::Borrowed("program"), ALL_CAPABILITY_MASK))
            } else {
                None
            }
        }
    }
}

/// The innermost package scope active while a function is being declared.
///
/// Function values capture this at declaration time so an exported function
/// carries its package's declaration with it after the module body has ended.
pub fn current_package() -> Option<PackageCapability> {
    PACKAGE_STATE.with(|state| {
        let state = state.borrow();
        if let Some((_, scope)) = state.stack.last() {
            return Some(scope.to_capability());
        }
        // A reset under a still-live guard leaves the guard invalidated. Treat
        // declarations made while that guard is unresolved as restricted too,
        // so they cannot later expand into ambient authority.
        if state.invalidated_guards > 0 {
            return Some(PackageCapability {
                package: "program".to_string(),
                allowed: Vec::new(),
            });
        }
        None
    })
}

/// A guard that removes the package scope it pushed when dropped.
///
/// Guards remove their own entry by identity rather than assuming LIFO order.
/// A bytecode frame can be discarded out of order on failure, and its guard
/// must still remove exactly the scope it installed rather than whichever
/// scope happened to be on top.
pub struct PackageGuard {
    id: u64,
    generation: u64,
}

impl Drop for PackageGuard {
    fn drop(&mut self) {
        PACKAGE_STATE.with(|state| {
            let mut state = state.borrow_mut();
            if state.generation == self.generation {
                state.stack.retain(|(id, _)| *id != self.id);
            } else {
                // A reset already cleared this guard's entry and counted the
                // guard as invalidated; retire that fail-closed marker now.
                state.invalidated_guards = state.invalidated_guards.saturating_sub(1);
            }
        });
    }
}

/// Drops every package scope left behind by a previous run.
///
/// A guard whose scope is dropped this way is invalidated rather than turned
/// into ambient authority: until the guard itself drops, capability checks
/// fail closed while no inner scope is active.
pub fn reset_package_scopes() {
    PACKAGE_STATE.with(|state| {
        let mut state = state.borrow_mut();
        let cleared = state.stack.len();
        state.stack.clear();
        if cleared > 0 {
            state.generation = state.generation.wrapping_add(1);
            state.invalidated_guards = state.invalidated_guards.saturating_add(cleared);
        }
    });
}

/// Refuses `capability` for `call` when the innermost package did not declare it.
fn check_package(call: &str, capability: Capability, span: Span) -> Result<()> {
    PACKAGE_STATE.with(|state| {
        let state = state.borrow();
        if let Some((_, scope)) = state.stack.last() {
            if scope.allows(capability) {
                return Ok(());
            }
            return Err(Error::Runtime(
                format!(
                    "PermissionError: {call} requires the \"{}\" capability, which package \"{}\" \
                     did not declare in redblue.manifest capabilities; add \"{}\" to the package's \
                     capabilities",
                    capability.name(),
                    scope.package,
                    capability.name()
                ),
                span,
            ));
        }
        if state.invalidated_guards > 0 {
            return Err(Error::Runtime(
                format!(
                    "PermissionError: {call} requires the \"{}\" capability, but its package \
                     capability scope was invalidated by a nested sandbox installation and its \
                     guard is still live; refusing to grant ambient authority",
                    capability.name()
                ),
                span,
            ));
        }
        Ok(())
    })
}

/// What one capability was granted.
///
/// `Denied` is the state every capability starts in once a sandbox exists;
/// `All` is a bare `--allow-<capability>`; `Paths` is the set of roots one or
/// more `--allow-<capability>=<path>` flags named.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Scope {
    #[default]
    Denied,
    All,
    Paths(Vec<String>),
}

impl Scope {
    /// Adds one grant. `path` is the text after `=` and is absent for a bare
    /// flag.
    fn grant(&mut self, flag: &str, path: Option<&str>) -> std::result::Result<(), String> {
        match path {
            None => {
                *self = Scope::All;
                Ok(())
            }
            Some("") => Err(format!(
                "`{flag}=` needs a path after `=`, as in `{flag}=data`"
            )),
            Some(path) => {
                // A bare grant already allows every path, so a later scoped
                // grant changes nothing — including when its path cannot be
                // resolved. Check that before resolving, or
                // `--allow-read --allow-read=<unresolvable>` would fail a run
                // over a grant that is a no-op.
                if *self == Scope::All {
                    return Ok(());
                }
                // `path.resolve` is lexical: it makes the grant absolute and
                // folds `.` without consulting the filesystem, so a grant for a
                // directory that does not exist yet still scopes the writes that
                // create it. The resolved root is then canonicalized where it
                // exists so every later comparison is against the real path.
                let resolved = crate::path::resolve(path)
                    .map_err(|error| format!("`{flag}={path}` cannot be resolved: {error}"))?;
                let resolved = canonicalize_for_scope(&resolved)
                    .map_err(|error| format!("`{flag}={path}` cannot be resolved: {error}"))?;
                match self {
                    Scope::Paths(roots) => {
                        if !roots.contains(&resolved) {
                            roots.push(resolved);
                        }
                        Ok(())
                    }
                    _ => {
                        *self = Scope::Paths(vec![resolved]);
                        Ok(())
                    }
                }
            }
        }
    }
}

/// The set of capabilities one `rb run` was granted.
///
/// A `Sandbox` is inert data: it answers whether a capability is held, and the
/// free functions in this module consult the installed one. That split is what
/// lets a test check the rules without touching process-global state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sandbox {
    read: Scope,
    write: Scope,
    net: bool,
    env: bool,
    ffi: bool,
    window: bool,
}

impl Sandbox {
    /// An empty sandbox: no capability is granted.
    pub fn new() -> Self {
        Self::default()
    }

    /// Grants what one `--allow-*` flag names.
    ///
    /// `--allow-read` and `--allow-write` take an optional `=<path>`; the other
    /// two take no path, because "the network" and "the environment" are not
    /// hierarchies a prefix can scope.
    pub fn grant(&mut self, flag: &str) -> std::result::Result<(), String> {
        let (name, path) = match flag.split_once('=') {
            Some((name, path)) => (name, Some(path)),
            None => (flag, None),
        };
        match name {
            "--allow-read" => self.read.grant(name, path),
            "--allow-write" => self.write.grant(name, path),
            "--allow-net" => self.flag_without_path(name, path).map(|()| self.net = true),
            "--allow-env" => self.flag_without_path(name, path).map(|()| self.env = true),
            "--allow-ffi" => self.flag_without_path(name, path).map(|()| self.ffi = true),
            "--allow-window" => self
                .flag_without_path(name, path)
                .map(|()| self.window = true),
            _ => Err(format!(
                "`{flag}` is not a capability flag; `rb run` accepts --allow-read, \
                 --allow-write, --allow-net, --allow-env, --allow-ffi, --allow-window \
                 and --profile"
            )),
        }
    }

    fn flag_without_path(&self, flag: &str, path: Option<&str>) -> std::result::Result<(), String> {
        match path {
            None => Ok(()),
            Some(_) => Err(format!(
                "`{flag}` grants the whole capability and takes no path; \
                 use `{flag}` on its own"
            )),
        }
    }

    /// Whether no capability at all was granted.
    ///
    /// Every grant counts, including `--allow-env`: a user who names a
    /// capability is asking for a sandbox, so the run must switch to
    /// deny-by-default rather than silently keeping the host's ambient
    /// authority. `--allow-env` grants no path or network access, so a run that
    /// names only it correctly denies both.
    pub fn is_empty(&self) -> bool {
        self.read == Scope::Denied
            && self.write == Scope::Denied
            && !self.net
            && !self.env
            && !self.ffi
            && !self.window
    }

    /// Whether reading `path` is inside what was granted.
    pub fn check_read(&self, path: &str, span: Span) -> Result<()> {
        self.require_path(Capability::Read, &self.read, "files.read", path, span)
    }

    /// Whether reading `path` on behalf of `call` is inside what was granted.
    pub fn check_read_call(&self, call: &str, path: &str, span: Span) -> Result<()> {
        self.require_path(Capability::Read, &self.read, call, path, span)
    }

    /// Whether writing `path` is inside what was granted.
    pub fn check_write(&self, path: &str, span: Span) -> Result<()> {
        self.require_path(Capability::Write, &self.write, "files.write", path, span)
    }

    /// Whether writing `path` on behalf of `call` is inside what was granted.
    pub fn check_write_call(&self, call: &str, path: &str, span: Span) -> Result<()> {
        self.require_path(Capability::Write, &self.write, call, path, span)
    }

    /// The structured reason reading `path` on behalf of `call` is refused.
    ///
    /// An adapter with its own error type uses this to keep the explanation
    /// for a path a scoped grant rejected (a `..` segment, an unresolvable
    /// spelling, or a real path that could not be resolved) instead of
    /// flattening every refusal into "the capability is missing".
    pub(crate) fn check_read_call_refusal(
        &self,
        call: &str,
        path: &str,
    ) -> std::result::Result<(), PathRefusal> {
        self.require_path_refusal(Capability::Read, &self.read, call, path)
    }

    /// The structured reason writing `path` on behalf of `call` is refused.
    ///
    /// See [`Self::check_read_call_refusal`].
    pub(crate) fn check_write_call_refusal(
        &self,
        call: &str,
        path: &str,
    ) -> std::result::Result<(), PathRefusal> {
        self.require_path_refusal(Capability::Write, &self.write, call, path)
    }

    /// Whether the network may be reached.
    pub fn check_net(&self, call: &str, span: Span) -> Result<()> {
        if self.net {
            Ok(())
        } else {
            Err(denied(call, Capability::Net, span))
        }
    }

    /// Whether the process environment may be read.
    pub fn check_env(&self, call: &str, span: Span) -> Result<()> {
        if self.env {
            Ok(())
        } else {
            Err(denied(call, Capability::Env, span))
        }
    }

    /// Whether a native shared library may be reached.
    pub fn check_ffi(&self, call: &str, span: Span) -> Result<()> {
        if self.ffi {
            Ok(())
        } else {
            Err(denied(call, Capability::Ffi, span))
        }
    }

    /// Whether OS windows, surfaces and input events may be reached.
    pub fn check_window(&self, call: &str, span: Span) -> Result<()> {
        if self.window {
            Ok(())
        } else {
            Err(denied(call, Capability::Window, span))
        }
    }

    fn require_path(
        &self,
        capability: Capability,
        scope: &Scope,
        call: &str,
        path: &str,
        span: Span,
    ) -> Result<()> {
        self.require_path_refusal(capability, scope, call, path)
            .map_err(|refusal| match refusal {
                PathRefusal::Denied => denied(call, capability, span),
                PathRefusal::Rejected(message) | PathRefusal::Outside(message) => {
                    Error::Runtime(message, span)
                }
            })
    }

    fn require_path_refusal(
        &self,
        capability: Capability,
        scope: &Scope,
        call: &str,
        path: &str,
    ) -> std::result::Result<(), PathRefusal> {
        match scope {
            Scope::All => Ok(()),
            Scope::Denied => Err(PathRefusal::Denied),
            Scope::Paths(roots) => {
                let resolved = match lexical_absolute(path) {
                    Ok(resolved) => resolved,
                    Err(PathFailure::ParentDir) => {
                        return Err(PathRefusal::Rejected(format!(
                            "PermissionError: {call} cannot access '{path}': a scoped \
                             grant never accepts a '..' segment, because a '..' can \
                             leave the granted directory through a symbolic link; name \
                             the file inside the granted directory instead"
                        )));
                    }
                    Err(PathFailure::Unresolvable(message)) => {
                        return Err(PathRefusal::Rejected(format!(
                            "PermissionError: {call} cannot access '{path}': {message}"
                        )));
                    }
                };
                let real = canonicalize_for_scope(&resolved).map_err(|error| {
                    PathRefusal::Rejected(format!(
                        "PermissionError: {call} cannot access '{path}': its real path \
                         cannot be resolved: {error}"
                    ))
                })?;
                if roots.iter().any(|root| Path::new(&real).starts_with(root)) {
                    Ok(())
                } else {
                    Err(PathRefusal::Outside(format!(
                        "PermissionError: {call} cannot access '{path}': it is outside the \
                         paths granted by {}=<path>; run with {}=<the directory it is in>",
                        capability.flag(),
                        capability.flag()
                    )))
                }
            }
        }
    }
}

/// Why a path capability check refused a request, before it becomes an
/// interpreter error.
///
/// `Denied` and `Outside` are capability refusals; `Rejected` is the scoped
/// path rule (`..`, resolution) refusing a path even though the capability
/// itself may be held, and carries the full explanation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PathRefusal {
    Denied,
    Rejected(String),
    Outside(String),
}

/// The message a denied capability produces.
fn denied(call: &str, capability: Capability, span: Span) -> Error {
    Error::Runtime(
        format!(
            "PermissionError: {call} requires the \"{}\" capability; run with {}",
            capability.name(),
            capability.flag()
        ),
        span,
    )
}

/// Why a requested path could not be made absolute for a scoped check.
enum PathFailure {
    /// The path climbs with a `..` component.
    ParentDir,
    /// The path resolver refused the spelling and gave its own message.
    Unresolvable(String),
}

/// `path` made absolute with `.` removed.
///
/// A scoped grant is a root, so a requested path that climbs with `..` is
/// refused before it is folded. Folding `..` in text is unsafe even when the
/// fold stays inside the root: `root/link/../secret` folds to `root/secret`,
/// but the filesystem resolves the `..` against the target of `link`, which
/// may be outside the root. The rule is therefore "no `..` segment inside a
/// scoped grant", and the refusal says exactly that rather than claiming this
/// particular path escaped. A resolver refusal is kept separate so its own
/// message is surfaced rather than being reported as a `..` segment the path
/// lacks.
fn lexical_absolute(path: &str) -> std::result::Result<String, PathFailure> {
    if Path::new(path)
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(PathFailure::ParentDir);
    }
    crate::path::resolve(path)
        .map_err(|error| PathFailure::Unresolvable(format!("it cannot be resolved: {error}")))
}

/// The real absolute path `path` names, following symbolic links in every
/// component that exists, with any nonexistent tail kept as given.
///
/// A scoped capability must compare real paths rather than lexical spellings:
/// a link inside a granted root that points outside it would otherwise pass the
/// prefix compare and let the filesystem follow the link out. The longest
/// existing prefix is canonicalized and a nonexistent tail is appended, so a
/// path that is about to be created is still scoped.
#[cfg(not(target_arch = "wasm32"))]
fn canonicalize_for_scope(path: &str) -> std::io::Result<String> {
    fn canonicalize(path: &Path, depth: usize) -> std::io::Result<std::path::PathBuf> {
        if depth > 40 {
            return Err(std::io::Error::other("too many levels of symbolic links"));
        }
        match std::fs::canonicalize(path) {
            Ok(canonical) => Ok(canonical),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::symlink_metadata(path) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        let target = std::fs::read_link(path)?;
                        let joined = if target.is_absolute() {
                            target
                        } else {
                            path.parent().unwrap_or_else(|| Path::new("")).join(target)
                        };
                        let normalized = crate::path::normalize(&joined.to_string_lossy());
                        canonicalize(Path::new(&normalized), depth + 1)
                    }
                    Ok(_) => {
                        let Some(parent) = path.parent() else {
                            return Err(error);
                        };
                        let Some(name) = path.file_name() else {
                            return Err(error);
                        };
                        canonicalize(parent, depth + 1).map(|parent| parent.join(name))
                    }
                    Err(meta_error) if meta_error.kind() == std::io::ErrorKind::NotFound => {
                        let Some(parent) = path.parent() else {
                            return Err(error);
                        };
                        let Some(name) = path.file_name() else {
                            return Err(error);
                        };
                        if let Ok(pm) = std::fs::metadata(parent) {
                            if !pm.is_dir() {
                                return Err(error);
                            }
                        }
                        canonicalize(parent, depth + 1).map(|parent| parent.join(name))
                    }
                    Err(meta_error) => Err(meta_error),
                }
            }
            Err(error) => Err(error),
        }
    }
    canonicalize(Path::new(path), 0).map(|path| path.to_string_lossy().into_owned())
}

/// On WebAssembly there is no host filesystem or symlink to resolve.
#[cfg(target_arch = "wasm32")]
fn canonicalize_for_scope(path: &str) -> std::io::Result<String> {
    Ok(path.to_string())
}

/// Where the installed sandbox lives.
///
/// One process runs one program, and the CLI installs the sandbox the flags
/// describe before the program starts. `None` is compatibility mode: no sandbox
/// was asked for, so every call is allowed. It is a mutex rather than a
/// thread-local because a program executes on the isolated thread the VM sizes
/// for its call-depth limit, not on the thread that parsed the flags.
static SANDBOX: Mutex<Option<Sandbox>> = Mutex::new(None);

/// Installs `sandbox` as the one this process enforces.
pub fn install(sandbox: Sandbox) {
    *SANDBOX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sandbox);
    reset_package_scopes();
}

/// Removes and answers the installed sandbox, if any.
///
/// A caller that installs a sandbox of its own — a test, or a future embedding
/// that runs one program inside another — reads the previous one here and hands
/// it back to [`restore`], so the process ends in the state it started in.
pub fn take() -> Option<Sandbox> {
    SANDBOX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

/// Puts back what [`take`] answered.
pub fn restore(previous: Option<Sandbox>) {
    *SANDBOX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = previous;
    reset_package_scopes();
}

/// The installed sandbox, if one is installed.
fn installed() -> Option<Sandbox> {
    SANDBOX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Whether a sandbox is in force.
pub fn is_active() -> bool {
    installed().is_some()
}

/// Refuses reading `path` when the installed sandbox does not grant it.
///
/// Used at the import boundary, where the call a reader sees is the `import`
/// itself rather than a `files.*` builtin.
pub fn check_read(path: &str, span: Span) -> Result<()> {
    check_package("import", Capability::Read, span)?;
    match installed() {
        Some(sandbox) => sandbox.check_read_call("import", path, span),
        None => Ok(()),
    }
}

/// Refuses writing `path` when the installed sandbox does not grant it.
pub fn check_write(path: &str, span: Span) -> Result<()> {
    check_package("files.write", Capability::Write, span)?;
    match installed() {
        Some(sandbox) => sandbox.check_write(path, span),
        None => Ok(()),
    }
}

/// Refuses `call` when the installed sandbox does not grant the network.
pub fn check_net(call: &str, span: Span) -> Result<()> {
    check_package(call, Capability::Net, span)?;
    match installed() {
        Some(sandbox) => sandbox.check_net(call, span),
        None => Ok(()),
    }
}

/// Refuses `call` when the installed sandbox does not grant the environment.
pub fn check_env(call: &str, span: Span) -> Result<()> {
    check_package(call, Capability::Env, span)?;
    match installed() {
        Some(sandbox) => sandbox.check_env(call, span),
        None => Ok(()),
    }
}

/// Refuses `call` unless the run was started with `--allow-ffi`.
///
/// This is the one capability with no compatibility mode. `files.read` and
/// `network.get` are allowed when no sandbox is installed because every program
/// that existed before the sandbox already had that authority; a native call is
/// authority no program ever had, so the absence of a sandbox is a denial here
/// rather than a grant. An explicit `--allow-ffi` is the only thing that makes
/// `ffi.*` answer.
pub fn check_ffi(call: &str, span: Span) -> Result<()> {
    check_package(call, Capability::Ffi, span)?;
    match installed() {
        Some(sandbox) => sandbox.check_ffi(call, span),
        None => Err(denied(call, Capability::Ffi, span)),
    }
}

/// Refuses `call` unless the run was started with `--allow-window`.
///
/// Like `ffi`, this capability has no compatibility mode: an OS window and the
/// input events it receives are authority no pre-existing program had, so the
/// absence of a sandbox is a denial rather than a silent grant. An explicit
/// `--allow-window` is the only thing that makes `window.*` answer.
pub fn check_window(call: &str, span: Span) -> Result<()> {
    check_package(call, Capability::Window, span)?;
    match installed() {
        Some(sandbox) => sandbox.check_window(call, span),
        None => Err(denied(call, Capability::Window, span)),
    }
}

/// The capability a builtin in the runtime registry needs, if it needs one.
///
/// This is the one table the sandbox reads. It is keyed by the registry name
/// (`files_write`), not the spelling a program writes, because
/// `runtime::builtin` dispatches on that name — so a builtin added
/// without a row here is a builtin with ambient authority, and the test that
/// walks [`crate::stdlib::BUILTIN_NAMES`] and
/// [`crate::stdlib::MODULE_ONLY_BUILTINS`] is what keeps that from happening
/// silently.
#[derive(Clone, Copy)]
enum Need {
    /// The whole network authority.
    Net,
    /// Reading the path in argument `index`.
    Read(usize),
    /// Writing the path in argument `index`.
    Write(usize),
    /// Writing the path in argument `index`, except a console destination
    /// (`stdout` or `stderr`) which names no file.
    WriteDestination(usize),
    /// Reading both paths named by the two arguments.
    ReadBoth(usize, usize),
    /// Writing both paths named by the two arguments.
    WriteBoth(usize, usize),
    /// Reading one path and writing another.
    ReadWrite(usize, usize),
    /// The opt-in native-library authority.
    Ffi,
    /// The opt-in window, surface and input authority.
    Window,
}

/// Every builtin the sandbox guards, with the authority it needs.
const NEEDS: &[(&str, Need)] = &[
    ("files_read", Need::Read(0)),
    ("files_lines", Need::Read(0)),
    ("files_open_lines", Need::Read(0)),
    ("json_open_lines", Need::Read(0)),
    ("csv_open_stream", Need::Read(0)),
    ("files_exists", Need::Read(0)),
    ("zip_read", Need::Read(0)),
    ("tar_read", Need::Read(0)),
    ("files_write", Need::Write(0)),
    ("files_append", Need::Write(0)),
    ("files_delete", Need::Write(0)),
    ("files_create_exclusive", Need::Write(0)),
    ("files_try_lock", Need::Write(0)),
    ("bytes_write", Need::Write(0)),
    // `zip.write` and `tar.write` take a record of entry names to *contents*
    // (`formats::archive_entries`), never a list of source paths, so they only
    // write the destination in argument 0. An entry name is archive metadata,
    // not a file to read: classifying these as a read of argument 1 would
    // invent an authority the builtin never exercises.
    ("zip_write", Need::Write(0)),
    ("tar_write", Need::Write(0)),
    ("logging_set_destination", Need::WriteDestination(0)),
    ("files_rename", Need::WriteBoth(0, 1)),
    ("files_copy", Need::ReadWrite(0, 1)),
    ("path_list", Need::Read(0)),
    ("path_realpath", Need::Read(0)),
    ("path_readlink", Need::Read(0)),
    ("path_same_file", Need::ReadBoth(0, 1)),
    ("path_lstat", Need::Read(0)),
    ("network_get", Need::Net),
    ("network_post", Need::Net),
    // The `ffi` bridge. `guard` runs only when a sandbox is installed, so these
    // rows are the sandbox-side half; `ffi::*` also asks `check_ffi` itself,
    // which is what denies the call when no sandbox exists at all.
    ("ffi_open", Need::Ffi),
    ("ffi_symbol", Need::Ffi),
    ("ffi_call", Need::Ffi),
    ("ffi_close", Need::Ffi),
    // The `window` module. As with `ffi`, `guard` is the sandbox-side half;
    // `window::builtin` also asks `check_window` so a no-sandbox run is denied.
    ("window_open", Need::Window),
    ("window_close", Need::Window),
    ("window_size", Need::Window),
    ("window_present", Need::Window),
    ("window_pixels", Need::Window),
    ("window_fill", Need::Window),
    ("window_poll_event", Need::Window),
    ("window_push_event", Need::Window),
    ("window_backend", Need::Window),
];

/// The capability a registry builtin needs, or `None` when it needs none.
fn need(name: &str) -> Option<(Need, String)> {
    let &(_, need) = NEEDS.iter().find(|(candidate, _)| *candidate == name)?;
    // The dotted spelling a program writes, so the denial names the call the
    // reader can find rather than the registry's underscore form.
    let call = match name.split_once('_') {
        Some((module, _member)) => format!("{}.{}", module, &name[module.len() + 1..]),
        None => name.to_string(),
    };
    Some((need, call))
}

/// Enforces the sandbox for one builtin call.
///
/// Called once at the top of `runtime::builtin`, so both engines — the
/// tree-walking interpreter and the bytecode VM — pass through it: neither has a
/// second dispatch table a capability could be missing from.
///
/// A call whose path argument is not text is left to the builtin: it will refuse
/// the argument by type, which is the better error, and a permission check is
/// not a type check.
pub fn guard(name: &str, args: &[Value], span: Span) -> Result<()> {
    if let Some((need, call)) = need(name) {
        let capability = match need {
            Need::Net => Some(Capability::Net),
            Need::Ffi => Some(Capability::Ffi),
            Need::Window => Some(Capability::Window),
            Need::Read(_) | Need::ReadBoth(_, _) | Need::ReadWrite(_, _) => Some(Capability::Read),
            Need::Write(_) | Need::WriteDestination(_) | Need::WriteBoth(_, _) => {
                Some(Capability::Write)
            }
        };
        if let Some(capability) = capability {
            // A scoped read/write records only the first authority in the
            // message; the package declaration still has to include every
            // authority the call actually exercises. `files.copy` is handled
            // by checking both below through `guard_with` as well.
            if matches!(need, Need::ReadWrite(_, _)) {
                check_package(&call, Capability::Read, span)?;
                check_package(&call, Capability::Write, span)?;
            } else {
                check_package(&call, capability, span)?;
            }
        }
    }
    match installed() {
        Some(sandbox) => guard_with(&sandbox, name, args, span),
        None => Ok(()),
    }
}

/// [`guard`] against an explicit sandbox, so the rules are testable without
/// installing process-global state.
fn guard_with(sandbox: &Sandbox, name: &str, args: &[Value], span: Span) -> Result<()> {
    let Some((need, call)) = need(name) else {
        return Ok(());
    };
    let path = |index: usize| args.get(index).and_then(crate::path::text_of);
    match need {
        Need::Net => sandbox.check_net(&call, span),
        Need::Ffi => sandbox.check_ffi(&call, span),
        Need::Window => sandbox.check_window(&call, span),
        Need::Read(index) => match path(index) {
            Some(path) => sandbox.check_read_call(&call, path, span),
            None => Ok(()),
        },
        Need::Write(index) => match path(index) {
            Some(path) => sandbox.check_write_call(&call, path, span),
            None => Ok(()),
        },
        Need::ReadBoth(first, second) => {
            if let Some(path) = path(first) {
                sandbox.check_read_call(&call, path, span)?;
            }
            match path(second) {
                Some(path) => sandbox.check_read_call(&call, path, span),
                None => Ok(()),
            }
        }
        Need::WriteDestination(index) => match path(index) {
            Some(destination) if destination == "stdout" || destination == "stderr" => Ok(()),
            Some(path) => sandbox.check_write_call(&call, path, span),
            None => Ok(()),
        },
        Need::WriteBoth(first, second) => {
            if let Some(path) = path(first) {
                sandbox.check_write_call(&call, path, span)?;
            }
            match path(second) {
                Some(path) => sandbox.check_write_call(&call, path, span),
                None => Ok(()),
            }
        }
        Need::ReadWrite(read, write) => {
            if let Some(path) = path(read) {
                sandbox.check_read_call(&call, path, span)?;
            }
            match path(write) {
                Some(path) => sandbox.check_write_call(&call, path, span),
                None => Ok(()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> String {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp/capability-unit")
            .join(tag);
        std::fs::create_dir_all(&dir).expect("scratch directory should be creatable");
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn edge_allow_env_alone_engages_a_deny_by_default_sandbox() {
        // The language ships no builtin that reads the process environment, so
        // `--allow-env` guards nothing yet. It must still engage the sandbox:
        // a flag whose only effect was to keep the host's ambient authority
        // would be a fail-open for the user who typed it to ask for isolation.
        // The registry table must not invent a `sys_env` call to make the flag
        // look enforced when no program can reach it.
        assert_eq!(
            need("sys_env").map(|(_, call)| call),
            None,
            "`sys_env` is not a shipped builtin, so it must not have a guard row"
        );
        let mut sandbox = Sandbox::new();
        sandbox.grant("--allow-env").expect("the flag is known");
        assert!(
            !sandbox.is_empty(),
            "--allow-env alone must engage the sandbox, not leave compatibility mode on"
        );
        sandbox
            .check_env("sys.env", Span::new(1, 1))
            .expect("the parsed env grant itself is recorded");
        assert!(
            sandbox.check_read("/etc/hosts", Span::new(1, 1)).is_err(),
            "an env-only sandbox must deny reads"
        );
        assert!(
            sandbox.check_write("/tmp/none", Span::new(1, 1)).is_err(),
            "an env-only sandbox must deny writes"
        );
        assert!(
            sandbox.check_net("network.get", Span::new(1, 1)).is_err(),
            "an env-only sandbox must deny the network"
        );
    }

    #[test]
    fn edge_every_effectful_builtin_is_guarded_or_allowlisted() {
        use crate::stdlib::{
            is_module_only_builtin, BUILTIN_NAMES, EFFECTFUL_BUILTINS, MODULE_ONLY_BUILTINS,
        };

        // Ambient effectful builtins that deliberately have no capability row:
        // none of them reaches the host's filesystem, network or environment.
        // Every one is named explicitly so a new effectful builtin fails this
        // test until it is either guarded in `NEEDS` or consciously declared
        // ambient here. `logging_set_destination` is deliberately absent: it
        // can name a file the logger later appends to, so it is guarded as a
        // write.
        const UNGUARDED_EFFECTFUL: &[&str] = &[
            "sys_exit",
            "time_now",
            "time_sleep",
            "time_monotonic_ns",
            "time_elapsed_ms",
            "input",
            // A reader's path was checked when `files.open_lines` opened it, so
            // reading the next line and closing the handle have no new path to
            // check: they are the authority that open already had. Both are
            // still effectful — one advances the file position, the other
            // releases the descriptor.
            "files_next_line",
            "files_close",
            "json_next_item",
            "json_close",
            "csv_next_row",
            "csv_close",
            "console_log",
            "console_error",
            "console_clear",
            "logging_debug",
            "logging_info",
            "logging_warn",
            "logging_error",
            "logging_set_level",
            "logging_set_timestamps",
            "logging_reset",
            "random",
            "random_seed",
            "random_number",
            "random_choice",
            "random_shuffle",
        ];

        // Builtins audited as pure with respect to the host's filesystem,
        // network and environment. They are listed explicitly rather than
        // inferred from `EFFECTFUL_BUILTINS`, so walking the registry fails on
        // any new builtin that is neither guarded nor consciously audited.
        const PURE_BUILTINS: &[&str] = &[
            "abs",
            "floor",
            "ceil",
            "round",
            "sqrt",
            "pow",
            "sin",
            "cos",
            "tan",
            "log",
            "exp",
            "mean",
            "median",
            "mode",
            "variance",
            "standard_deviation",
            "percentile",
            "correlation",
            "covariance",
            "spearman",
            "z_scores",
            "linear_regression",
            "uppercase",
            "lowercase",
            "trim",
            "split",
            "join",
            "contains",
            "starts_with",
            "ends_with",
            "replace",
            "length",
            "push",
            "append",
            "pop",
            "shift",
            "keys",
            "values",
            "map",
            "filter",
            "reduce",
            "sort",
            "reverse",
            "chain",
            "zip",
            "enumerate",
            "product",
            "groupby",
            "take",
            "skip",
            "list_map",
            "collections_counter",
            "collections_count",
            "collections_most_common",
            "collections_defaultdict",
            "collections_get",
            "collections_put",
            "collections_deque",
            "collections_push_left",
            "collections_push_right",
            "collections_pop_left",
            "collections_pop_right",
            "collections_namedtuple",
            "collections_field",
            "is_number",
            "is_text",
            "is_list",
            "is_record",
            "to_text",
            "to_number",
            "to_list",
            "type_of",
            "weak",
            "upgrade",
            "is_alive",
            "decimal_from_text",
            "decimal_from_number",
            "decimal_to_text",
            "decimal_to_number",
            "decimal_sum",
            "decimal_sub",
            "decimal_mul",
            "decimal_div",
            "decimal_rem",
            "decimal_abs",
            "decimal_neg",
            "decimal_cmp",
            "decimal_min",
            "decimal_max",
            "decimal_round",
            "decimal_floor",
            "decimal_ceil",
            "decimal_quantize",
            "decimal_div_with_mode",
            "bigint_from_text",
            "bigint_from_number",
            "bigint_to_text",
            "bigint_to_number",
            "bigint_abs",
            "path_join",
            "path_parent",
            "path_filename",
            "path_stem",
            "path_extension",
            "path_is_absolute",
            "path_resolve",
            "path_normalize",
            "time_format",
            "time_parse",
            "time_unix",
            "time_from_unix",
            "time_date",
            "time_datetime",
            "time_duration",
            "time_add_years",
            "time_add_months",
            "time_add_days",
            "time_add_hours",
            "time_add_minutes",
            "time_add_seconds",
            "time_in_zone",
            "time_to_zone",
            "time_offset_seconds",
            "time_is_dst",
            "time_zones",
            "json_parse",
            "json_stringify",
            "csv_parse",
            "csv_stringify",
            "json_parse_lines",
            "json_stringify_lines",
            "toml_parse",
            "toml_stringify",
            "yaml_parse",
            "yaml_stringify",
            "xml_parse",
            "xml_stringify",
            "tui_frame",
            "tui_hsplit",
            "tui_vsplit",
            "tui_gauge",
            "tui_list",
            "tui_select",
            "tui_poll_key",
            "matrix_zeros",
            "matrix_ones",
            "matrix_identity",
            "matrix_from_lists",
            "matrix_to_lists",
            "matrix_shape",
            "matrix_add",
            "matrix_subtract",
            "matrix_multiply",
            "matrix_divide",
            "matrix_scale",
            "matrix_matmul",
            "matrix_transpose",
            "matrix_sum",
            "matrix_mean",
            "matrix_min",
            "matrix_max",
            "matrix_at",
            "matrix_row",
            "matrix_column",
            "matrix_dot",
            "matrix_norm",
            "matrix_rank",
            "matrix_trace",
            "matrix_det",
            "matrix_inv",
            "matrix_solve",
            "matrix_lu",
            "matrix_qr",
            "matrix_cholesky",
            "matrix_svd",
            "matrix_eigvals",
            "regex_match",
            "regex_is_match",
            "regex_capture",
            "regex_replace",
            "regex_split",
            "expect",
            "assert",
            "bytes_from_text",
            "bytes_text",
            "bytes_create",
            "bytes_read_u8",
            "bytes_read_u16_le",
            "bytes_read_u16_be",
            "bytes_read_u32_le",
            "bytes_read_u32_be",
            "bytes_read_u64_le",
            "bytes_read_u64_be",
            "bytes_write_u8",
            "bytes_write_u16_le",
            "bytes_write_u16_be",
            "bytes_write_u32_le",
            "bytes_write_u32_be",
            "bytes_write_u64_le",
            "bytes_write_u64_be",
            "base64_encode",
            "base64_decode",
            "hex_encode",
            "hex_decode",
            "hash_sha256",
            "hash_sha512",
            "uuid_generate",
            "uuid_parse",
            "sys_argv",
            "text_wrap",
            "text_diff",
            "text_dedent",
            "text_template",
            "text_pad",
            "text_align",
            "text_slice",
            "text_index_of",
            "text_last_index_of",
            "text_count",
            "text_graphemes",
            "text_grapheme_count",
            "sys_parse",
            "logging_level",
        ];

        for &name in BUILTIN_NAMES.iter().chain(MODULE_ONLY_BUILTINS.iter()) {
            if need(name).is_some() {
                continue;
            }
            assert!(
                UNGUARDED_EFFECTFUL.contains(&name) || PURE_BUILTINS.contains(&name),
                "builtin `{name}` has no row in `capability::NEEDS` and is not \
                 declared in `UNGUARDED_EFFECTFUL` or `PURE_BUILTINS`; add a \
                 capability row or explicitly audit its ambient authority"
            );
        }

        for &name in EFFECTFUL_BUILTINS {
            assert!(
                BUILTIN_NAMES.contains(&name) || is_module_only_builtin(name),
                "effectful name `{name}` is not a registered builtin"
            );
            assert!(
                need(name).is_some() || UNGUARDED_EFFECTFUL.contains(&name),
                "effectful builtin `{name}` reaches the host but has no row in \
                 `capability::NEEDS` and is not declared ambient in `UNGUARDED_EFFECTFUL`"
            );
        }
        for &name in UNGUARDED_EFFECTFUL {
            assert!(
                BUILTIN_NAMES.contains(&name) || is_module_only_builtin(name),
                "`UNGUARDED_EFFECTFUL` names `{name}`, which is not a registered builtin"
            );
            assert!(
                EFFECTFUL_BUILTINS.contains(&name),
                "`UNGUARDED_EFFECTFUL` names `{name}`, which is not an effectful builtin"
            );
            assert!(
                need(name).is_none(),
                "`UNGUARDED_EFFECTFUL` lists `{name}`, but `NEEDS` already guards it"
            );
        }
        for &name in PURE_BUILTINS {
            assert!(
                BUILTIN_NAMES.contains(&name) || is_module_only_builtin(name),
                "`PURE_BUILTINS` names `{name}`, which is not a registered builtin"
            );
            assert!(
                !EFFECTFUL_BUILTINS.contains(&name),
                "`PURE_BUILTINS` names `{name}`, which is declared effectful"
            );
            assert!(
                need(name).is_none(),
                "`PURE_BUILTINS` lists `{name}`, but `NEEDS` already guards it"
            );
        }
        for &(name, _) in NEEDS {
            assert!(
                BUILTIN_NAMES.contains(&name) || is_module_only_builtin(name),
                "capability row `{name}` names no registered builtin"
            );
            assert!(
                !UNGUARDED_EFFECTFUL.contains(&name) && !PURE_BUILTINS.contains(&name),
                "capability row `{name}` is also listed as ambient"
            );
        }

        // Reverse coverage: every builtin that reaches the filesystem must be
        // in `EFFECTFUL_BUILTINS`, or the parallel purity barrier would let a
        // worker read or write a file speculatively. The `NEEDS` rows with a
        // path authority are the sandbox's own list of filesystem calls; the
        // few ambient ones without a row are named explicitly below. Future
        // `files_*` / `zip_*` / `tar_*` builtins are caught by prefix.
        for &(name, need) in NEEDS {
            if matches!(
                need,
                Need::Read(_)
                    | Need::Write(_)
                    | Need::WriteDestination(_)
                    | Need::ReadBoth(_, _)
                    | Need::WriteBoth(_, _)
                    | Need::ReadWrite(_, _)
            ) {
                assert!(
                    EFFECTFUL_BUILTINS.contains(&name),
                    "filesystem-touching builtin `{name}` is missing from EFFECTFUL_BUILTINS"
                );
            }
        }
        for &name in BUILTIN_NAMES.iter().chain(MODULE_ONLY_BUILTINS.iter()) {
            if name.starts_with("files_") || name.starts_with("zip_") || name.starts_with("tar_") {
                assert!(
                    EFFECTFUL_BUILTINS.contains(&name),
                    "filesystem-touching builtin `{name}` is missing from EFFECTFUL_BUILTINS"
                );
            }
        }
        for name in [
            "path_list",
            "path_realpath",
            "path_readlink",
            "path_same_file",
            "path_lstat",
            "bytes_write",
            "logging_set_destination",
            "ffi_open",
        ] {
            assert!(
                EFFECTFUL_BUILTINS.contains(&name),
                "filesystem-touching builtin `{name}` is missing from EFFECTFUL_BUILTINS"
            );
        }
        assert!(
            !EFFECTFUL_BUILTINS
                .iter()
                .any(|name| name.starts_with("bytes_read")),
            "bytes_read_* read a byte list, not the filesystem, and are not effectful"
        );
    }

    #[test]
    fn edge_path_same_file_checks_both_arguments_under_a_scoped_read() {
        let root = scratch("same-file-both");
        let inside = format!("{root}/a.txt");
        let sibling = format!("{root}/b.txt");
        let mut sandbox = Sandbox::new();
        sandbox
            .grant(&format!("--allow-read={root}"))
            .expect("a scoped read grant is accepted");

        guard_with(
            &sandbox,
            "path_same_file",
            &[Value::Text(inside.clone()), Value::Text(sibling.clone())],
            Span::new(1, 1),
        )
        .expect("two paths inside the granted root must be readable");

        let refusal = guard_with(
            &sandbox,
            "path_same_file",
            &[
                Value::Text(inside.clone()),
                Value::Text("/etc/passwd".to_string()),
            ],
            Span::new(1, 1),
        )
        .expect_err("the second path outside the granted root must be refused");
        let message = refusal.to_string();
        assert!(
            message.contains("PermissionError:")
                && message.contains("path.same_file")
                && message.contains("--allow-read"),
            "the refusal must name the capability and the call: {message}"
        );

        assert!(
            guard_with(
                &sandbox,
                "path_same_file",
                &[Value::Text("/etc/passwd".to_string()), Value::Text(inside),],
                Span::new(1, 1),
            )
            .is_err(),
            "the first path outside the granted root must be refused too"
        );
    }

    #[test]
    fn edge_unresolvable_real_path_denial_names_the_capability() {
        let root = scratch("unresolvable-real-path");
        let file = std::path::Path::new(&root).join("not-a-dir");
        std::fs::write(&file, "x").expect("the blocker file should be writable");
        let path = file.join("child.txt").to_string_lossy().into_owned();

        let mut sandbox = Sandbox::new();
        sandbox
            .grant(&format!("--allow-read={root}"))
            .expect("a scoped read grant is accepted");
        let refusal = sandbox
            .check_read(&path, Span::new(1, 1))
            .expect_err("a path through a regular file cannot be canonicalized");
        let message = refusal.to_string();
        assert!(
            message.contains("PermissionError:")
                && message.contains("its real path cannot be resolved"),
            "every denial must carry the documented prefix: {message}"
        );
    }

    #[test]
    fn edge_logging_destination_needs_write_under_a_read_only_sandbox() {
        let root = scratch("logging-destination");
        let mut read_only = Sandbox::new();
        read_only
            .grant(&format!("--allow-read={root}"))
            .expect("a scoped read grant is accepted");
        let log_file = format!("{root}/out.log");
        let refusal = guard_with(
            &read_only,
            "logging_set_destination",
            &[Value::Text(log_file.clone())],
            Span::new(1, 1),
        )
        .expect_err("naming a log file must require the write capability");
        let message = refusal.to_string();
        assert!(
            message.contains("PermissionError")
                && message.contains("\"write\"")
                && message.contains("--allow-write"),
            "the refusal must name the write capability and its flag: {message}"
        );
        // `stdout` and `stderr` name no file, so they stay available under the
        // same read-only sandbox.
        for console in ["stdout", "stderr"] {
            guard_with(
                &read_only,
                "logging_set_destination",
                &[Value::Text(console.to_string())],
                Span::new(1, 1),
            )
            .unwrap_or_else(|error| panic!("`{console}` must not need write: {error}"));
        }
        // With the root granted for writing, a log file inside it is allowed.
        let mut writer = Sandbox::new();
        writer
            .grant(&format!("--allow-write={root}"))
            .expect("a scoped write grant is accepted");
        guard_with(
            &writer,
            "logging_set_destination",
            &[Value::Text(log_file)],
            Span::new(1, 1),
        )
        .expect("a log file inside the granted root must be writable");
    }

    #[test]
    fn edge_scoped_read_rejects_a_parent_dir_escape() {
        let root = scratch("escape");
        let mut sandbox = Sandbox::new();
        sandbox
            .grant(&format!("--allow-read={root}"))
            .expect("a scoped grant is accepted");

        let inside = format!("{root}/notes.txt");
        sandbox
            .check_read(&inside, Span::new(1, 1))
            .expect("a path inside the granted root must be allowed");

        let escape = format!("{root}/../secrets.txt");
        let refusal = sandbox
            .check_read(&escape, Span::new(1, 1))
            .expect_err("a path that climbs out of the root must be refused");
        let message = refusal.to_string();
        assert!(
            message.contains("PermissionError") && message.contains(".."),
            "the refusal must name the escape: {message}"
        );

        let outside = "/etc/hosts";
        let refusal = sandbox
            .check_read(outside, Span::new(1, 1))
            .expect_err("a path outside the root must be refused");
        assert!(
            refusal.to_string().contains("outside the paths granted"),
            "the refusal must say the path is out of scope: {refusal}"
        );
    }

    #[test]
    fn edge_an_unknown_capability_flag_is_refused() {
        let mut sandbox = Sandbox::new();
        let refusal = sandbox
            .grant("--allow-everything")
            .expect_err("an unknown capability flag must be refused");
        assert!(
            refusal.contains("--allow-read") && refusal.contains("--allow-net"),
            "the refusal must list the flags that exist: {refusal}"
        );

        let refusal = sandbox
            .grant("--allow-read=")
            .expect_err("a scoped flag with no path must be refused");
        assert!(
            refusal.contains("needs a path"),
            "the refusal must say what is missing: {refusal}"
        );
    }

    #[test]
    fn edge_a_granted_root_is_the_root_itself_and_its_children() {
        let root = scratch("prefix");
        let mut sandbox = Sandbox::new();
        sandbox
            .grant(&format!("--allow-write={root}"))
            .expect("a scoped grant is accepted");

        for allowed in [root.clone(), format!("{root}/a/b/c.txt")] {
            sandbox
                .check_write(&allowed, Span::new(1, 1))
                .expect("a granted root and its children must be writable");
        }
        let sibling = format!("{root}-other/file.txt");
        assert!(
            sandbox.check_write(&sibling, Span::new(1, 1)).is_err(),
            "a sibling whose name shares the prefix must not be writable"
        );
    }

    #[cfg(unix)]
    #[test]
    fn edge_scoped_root_refuses_a_symlink_that_leaves_it() {
        use std::os::unix::fs::symlink;

        let root = scratch("symlink-root");
        let outside_text = scratch("symlink-outside");
        let outside = std::path::Path::new(&outside_text);
        let secret = outside.join("secret.txt");
        std::fs::write(&secret, "leaked").expect("outside secret should be writable");
        let link = std::path::Path::new(&root).join("escape");
        let _ = std::fs::remove_file(&link);
        symlink(outside, &link).expect("directory symlink should be creatable");

        let mut sandbox = Sandbox::new();
        sandbox
            .grant(&format!("--allow-read={root}"))
            .expect("a scoped grant is accepted");
        let refusal = sandbox
            .check_read(&link.join("secret.txt").to_string_lossy(), Span::new(1, 1))
            .expect_err("a symlink leaving the granted root must be refused");
        assert!(
            refusal.to_string().contains("outside the paths granted"),
            "the refusal must say the link is out of scope: {refusal}"
        );

        let mut writer = Sandbox::new();
        writer
            .grant(&format!("--allow-write={root}"))
            .expect("a scoped write grant is accepted");
        let dangling = std::path::Path::new(&root).join("dangling.txt");
        let _ = std::fs::remove_file(&dangling);
        let target = outside.join("created.txt");
        symlink(&target, &dangling).expect("dangling symlink should be creatable");
        assert!(
            writer
                .check_write(&dangling.to_string_lossy(), Span::new(1, 1))
                .is_err(),
            "a dangling symlink to an outside target must be refused"
        );
    }

    #[test]
    fn edge_a_bare_flag_grants_every_path() {
        let mut sandbox = Sandbox::new();
        sandbox.grant("--allow-read").expect("the flag is known");
        sandbox
            .check_read("/anywhere/at/all.txt", Span::new(1, 1))
            .expect("a bare flag grants every path");
    }

    #[test]
    fn edge_builtin_registry_has_no_duplicate_or_overlapping_names() {
        use std::collections::HashSet;

        let mut names = HashSet::new();
        for &name in crate::stdlib::BUILTIN_NAMES {
            assert!(
                names.insert(name),
                "`{name}` appears more than once in `BUILTIN_NAMES`; the registry \
                 count would drift and the capability drift walk would visit the \
                 same builtin twice"
            );
        }
        let mut module_only = HashSet::new();
        for &name in crate::stdlib::MODULE_ONLY_BUILTINS {
            assert!(
                module_only.insert(name),
                "`{name}` appears more than once in `MODULE_ONLY_BUILTINS`"
            );
            assert!(
                !names.contains(name),
                "`{name}` is both a flat builtin and a module-only builtin"
            );
        }
        let mut guarded = HashSet::new();
        for &(name, _) in NEEDS {
            assert!(
                guarded.insert(name),
                "`{name}` has more than one row in `capability::NEEDS`"
            );
        }
    }

    #[test]
    fn edge_empty_sandbox_denies_every_capability() {
        let sandbox = Sandbox::new();
        assert!(
            sandbox.is_empty(),
            "a fresh sandbox grants nothing and stays in compatibility mode"
        );
        assert!(
            sandbox.check_read("/etc/hosts", Span::new(1, 1)).is_err(),
            "an empty sandbox must deny reads"
        );
        assert!(
            sandbox.check_write("/tmp/none", Span::new(1, 1)).is_err(),
            "an empty sandbox must deny writes"
        );
        assert!(
            sandbox.check_net("network.get", Span::new(1, 1)).is_err(),
            "an empty sandbox must deny the network"
        );
        assert!(
            sandbox.check_env("sys.env", Span::new(1, 1)).is_err(),
            "an empty sandbox must deny the environment"
        );
    }

    #[test]
    fn edge_lone_net_grant_leaves_files_denied_and_allows_net() {
        let mut sandbox = Sandbox::new();
        sandbox.grant("--allow-net").expect("the flag is known");
        assert!(!sandbox.is_empty(), "a net grant must activate the sandbox");
        sandbox
            .check_net("network.get", Span::new(1, 1))
            .expect("--allow-net grants the network");
        assert!(
            sandbox.check_read("/etc/hosts", Span::new(1, 1)).is_err(),
            "a net-only sandbox must still deny reads"
        );
        assert!(
            sandbox.check_write("/tmp/none", Span::new(1, 1)).is_err(),
            "a net-only sandbox must still deny writes"
        );
    }

    #[test]
    fn edge_enter_function_package_fast_path_skips_ambient_scope_when_stack_empty() {
        assert!(
            current_package().is_none(),
            "the unit test starts with an empty package stack"
        );
        let guard = enter_function_package(None);
        assert!(
            guard.is_none(),
            "an ambient function with no outer package scope must not push a guard"
        );
        check_package("files.read", Capability::Read, Span::new(1, 1))
            .expect("an empty stack still grants ambient authority");
    }

    #[test]
    fn edge_enter_function_package_ambient_shadows_outer_package_scope() {
        let outer = enter_package("Foo", [Capability::Read]);
        assert!(
            check_package("files.write", Capability::Write, Span::new(1, 1)).is_err(),
            "the package declaration must deny an undeclared write"
        );
        let ambient = enter_function_package(None)
            .expect("an ambient function inside a package scope must push a shadowing scope");
        check_package("files.write", Capability::Write, Span::new(1, 1))
            .expect("the ambient function must not inherit the calling package's restriction");
        drop(ambient);
        assert!(
            check_package("files.write", Capability::Write, Span::new(1, 1)).is_err(),
            "dropping the ambient shadow restores the package restriction"
        );
        drop(outer);
    }

    #[test]
    fn edge_reset_package_scopes_invalidates_live_guards_fail_closed() {
        let guard = enter_package("Foo", [Capability::Read]);
        reset_package_scopes();
        let refusal = check_package("files.write", Capability::Write, Span::new(1, 1))
            .expect_err("a reset under a live guard must fail closed, not grant ambient authority");
        let message = refusal.to_string();
        assert!(
            message.contains("PermissionError:")
                && message.contains("invalidated")
                && message.contains("\"write\""),
            "the fail-closed refusal should name the capability and invalidated scope, got: \
             {message}"
        );
        let captured =
            current_package().expect("declarations during an invalidated scope stay restricted");
        assert!(
            captured.allowed.is_empty(),
            "an invalidated scope must capture no capabilities, got: {:?}",
            captured.allowed
        );
        drop(guard);
        check_package("files.write", Capability::Write, Span::new(1, 1))
            .expect("dropping the invalidated guard restores ambient authority");
    }
}
