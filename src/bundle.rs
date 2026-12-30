//! `rb bundle`: fold a program and the modules it imports into one artifact.
//!
//! A Redblue program is one file, but `import Name` reaches another file under
//! `modules/`. Shipping the program alone therefore ships a program that does
//! not run. Bundling resolves every local import once, at bundle time, and
//! writes the module declarations into the entry program ahead of the import
//! that reaches them, so the result carries its dependencies instead of looking
//! for them on disk.
//!
//! The artifact is either a wrapper `.rb` script or, when the output ends in
//! `.rbc`, the bytecode of that same wrapper. Both are hermetic: a bundled
//! module is emitted as a declaration, and a declaration owns its name, so an
//! `import` uses the embedded module even when a same-named file still sits in
//! a sibling `modules/` directory. A bundle therefore runs the code that was
//! bundled rather than whichever file happens to be beside it.
//!
//! Modules are inserted at the first import that reaches them, not all at the
//! top, so an entry's own `module` declarations keep the position they had.
//! That is what lets a module file import a module the entry declares above the
//! import: the declaration has already run when the inlined file executes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::manifest::Pins;
use crate::parser::{Program, Statement};
use crate::vfs;

/// The deepest chain of module files a bundle follows before refusing it.
///
/// Resolving an import recurses through the imported file's own imports, so a
/// long acyclic chain would exhaust the process stack. The bound turns that
/// into a named dependency error before the stack runs out.
const MAX_IMPORT_DEPTH: usize = 64;

/// A marker placed where the guard list's identifier belongs.
///
/// The identifier is chosen only after every module file has been read, so the
/// search sees all the names the program spells. Source cannot contain this
/// marker by accident: it holds control characters, and a source line would
/// have to spell them inside a string literal to collide with it.
const GUARD_LIST_PLACEHOLDER: &str = "\u{1}__rb_bundle_loaded_modules__\u{1}";

/// One module folded into the bundle, with the source the bundle emits for it.
struct Inlined {
    source: String,
}

/// The source changes a walk collects for one file: declarations to insert
/// before a line, and import lines to rewrite when a module file has to be
/// emitted under a fresh name to keep it from colliding with a declaration that
/// runs later.
#[derive(Default)]
struct Edits {
    inserts: BTreeMap<usize, String>,
    replacements: BTreeMap<usize, String>,
}

/// How far a module has been walked in the dependency graph.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    Visiting,
    Done,
}

/// `rb bundle <entry> [-o <out>]` — the command.
pub fn bundle_command(entry: &str, out: Option<&str>) -> Result<(), String> {
    let source = bundle_source(Path::new(entry))?;
    let target = out
        .map(str::to_string)
        .unwrap_or_else(|| default_bundle_path(entry));

    if target.ends_with(".rbc") {
        let chunk = crate::bytecode::compile_source(&source)
            .map_err(|error| error.render(&source, Some(entry)))?;
        fs::write(&target, chunk.encode())
            .map_err(|error| format!("Error: cannot write {target}: {error}"))?;
    } else {
        fs::write(&target, &source)
            .map_err(|error| format!("Error: cannot write {target}: {error}"))?;
    }

    println!("Bundled {entry} -> {target}");
    Ok(())
}

/// The self-contained source a bundle of `entry` would hold.
///
/// Every local module the entry (or one of its modules) imports is resolved
/// against the directory holding `entry`, which is where `rb run` resolves it.
/// A missing file is a named dependency error rather than an empty bundle; a
/// cycle is refused here instead of being left to load forever at run time.
pub fn bundle_source(entry: &Path) -> Result<String, String> {
    let entry_text = entry.to_string_lossy().into_owned();
    let text = vfs::read_to_string(&entry_text)
        .map_err(|error| format!("Cannot read '{}': {}", entry.display(), error))?;
    let program = parse(&text, entry)?;

    let root = entry.parent().unwrap_or_else(|| Path::new("."));
    let root = if root.as_os_str().is_empty() {
        Path::new(".")
    } else {
        root
    };

    let mut bundler = Bundler {
        root,
        pins: Pins::for_running(root),
        state: HashMap::new(),
        emitted: HashSet::new(),
        declared: HashSet::new(),
        known: unconditional_module_names(&program).into_iter().collect(),
        seen: all_module_names(&program).into_iter().collect(),
        reserved_identifiers: identifiers_in(&text),
        file_instances: HashMap::new(),
        file_aliases: HashMap::new(),
        inlining_renamed: Vec::new(),
        conditionally_emitted: HashSet::new(),
        conditionally_declared: HashSet::new(),
        conditional_depth: 0,
        guard_list: None,
        next_fresh: 0,
        depth: 0,
    };

    // Each import is answered by module declarations inserted immediately
    // before it, at the import's real position. Walking the entry's statements
    // in source order is what lets a declaration a module body makes earlier in
    // the body satisfy an import later in that same body: the declaration is
    // live by the time the import runs, so it must be live while its importer
    // is resolved too.
    let mut edits = Edits::default();
    bundler.walk_block(&program.statements, &mut edits)?;

    // A module first reached on a path that may not run (or may run twice) is
    // emitted behind a runtime guard, so a later unconditional import adds a
    // second declaration without a second module body running. The guard reads
    // one list, created before any statement so every block — module bodies
    // included — can reach it.
    let guard_list = bundler
        .guard_list
        .as_ref()
        .map(|_| bundler.choose_guard_list_name());
    if let Some(guard_list) = &guard_list {
        edits
            .inserts
            .entry(1)
            .or_default()
            .insert_str(0, &format!("set {guard_list} to []\n"));
    }
    let mut output = apply_edits(&text, &edits).0;
    if let Some(guard_list) = guard_list {
        output = output.replace(GUARD_LIST_PLACEHOLDER, &guard_list);
    }
    Ok(output)
}

/// The error for a module that is declared somewhere but not before the import
/// that reaches it.
///
/// A name declared later in the source (or inside a module that has not run
/// yet) is a declaration ordering problem, not a missing file. Naming the
/// ordering rather than calling it missing is what tells the author to move the
/// declaration ahead of the import.
fn unavailable_module(name: &str) -> String {
    format!(
        "Cannot use module '{name}' before it is declared: it is declared after the import that needs it, so move its declaration ahead of the import"
    )
}

/// Every `module Name` a program declares, in any block it holds.
///
/// A file's nested modules become declared when the file's declaration runs.
/// Recording them here is what lets a later module import one: the file that
/// declares it has already been emitted ahead of the import. The entry's own
/// nested modules are recorded for the same reason.
fn all_module_names(program: &Program) -> Vec<String> {
    let mut names = Vec::new();
    collect_module_names(&program.statements, &mut names);
    names
}

/// Every `module Name` a program declares in a position that always runs when
/// the program does: a top-level declaration or one written directly in the
/// body of another such declaration.
///
/// A declaration inside an `if`, a loop, a function, an object, a method or a
/// `test` runs only on some path (or not at all), so it is deliberately left
/// out. Only these names may be treated as declared before an import without
/// also carrying the file they name.
fn unconditional_module_names(program: &Program) -> Vec<String> {
    let mut names = Vec::new();
    collect_unconditional_module_names(&program.statements, &mut names);
    names
}

/// Collects the unconditional declarations in `statements`, descending only
/// into module bodies: a nested declaration runs when its enclosing module
/// declaration does, while any other block is deferred or conditional.
fn collect_unconditional_module_names(statements: &[crate::parser::Stmt], names: &mut Vec<String>) {
    for stmt in statements {
        if let Statement::Module { name, body } = &stmt.statement {
            names.push(name.clone());
            collect_unconditional_module_names(body, names);
        }
    }
}

/// Collects the `module Name` declarations in `statements` in source order,
/// descending into every block a declaration can be written in.
///
/// The walk mirrors the one `walk_block` uses to place imports, so a module
/// declared inside an `if`, a loop, a function, or a `try` is recorded as known
/// rather than looked up as a file that does not exist.
fn collect_module_names(statements: &[crate::parser::Stmt], names: &mut Vec<String>) {
    for stmt in statements {
        match &stmt.statement {
            Statement::Module { name, body } => {
                names.push(name.clone());
                collect_module_names(body, names);
            }
            Statement::If {
                then_branch,
                else_branch,
                ..
            } => {
                collect_module_names(then_branch, names);
                collect_module_names(else_branch, names);
            }
            Statement::Unless { body, .. } | Statement::Test { body, .. } => {
                collect_module_names(body, names);
            }
            Statement::Using { body, .. } => {
                collect_module_names(body, names);
            }
            Statement::ForEach { body, .. }
            | Statement::ParallelForEach { body, .. }
            | Statement::ForRange { body, .. }
            | Statement::Repeat { body, .. }
            | Statement::RepeatUntil { body, .. }
            | Statement::While { body, .. }
            | Statement::Function { body, .. }
            | Statement::AsyncFunction { body, .. }
            | Statement::Method { body, .. }
            | Statement::Object { body, .. } => {
                collect_module_names(body, names);
            }
            Statement::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                collect_module_names(body, names);
                collect_module_names(catch_body, names);
                collect_module_names(finally_body, names);
            }
            _ => {}
        }
    }
}

/// The one top-level module declaration a module file emits for an import of
/// `name`, or `None` for a bare file with no module declaration.
///
/// A file that declares modules but none answers `name` is refused with the
/// same message both engines report, rather than silently falling back to a
/// sibling declaration or the whole file. Only the selected declaration is
/// emitted; its siblings and top-level imports do not leak into the bundle.
fn selected_module_statement<'a>(
    program: &'a Program,
    name: &str,
) -> Result<Option<&'a crate::parser::Stmt>, String> {
    let mut modules = program
        .statements
        .iter()
        .filter(|stmt| matches!(stmt.statement, Statement::Module { .. }));
    let Some(first) = modules.next() else {
        return Ok(None);
    };
    let sole = modules.next().is_none();
    if let Some(message) = crate::runtime::module_declaration_error(program, name) {
        return Err(message);
    }
    if let Some(effective) = crate::runtime::declared_module_name(program, name) {
        return program
            .statements
            .iter()
            .find(|stmt| {
                matches!(
                    &stmt.statement,
                    Statement::Module { name: declared, .. }
                        if declared == effective
                )
            })
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "Module file for '{name}' declares no module that can be imported as '{name}'"
                )
            });
    }
    if sole {
        return Ok(Some(first));
    }
    Err(format!(
        "Module file for '{name}' declares no module that can be imported as '{name}'"
    ))
}

/// The unconditional module declarations a selected module statement
/// contributes: its own declaration name and any nested modules written
/// directly in its body.
fn selected_unconditional_module_names(stmt: &crate::parser::Stmt) -> Vec<String> {
    let mut names = Vec::new();
    if let Statement::Module { name, body } = &stmt.statement {
        names.push(name.clone());
        collect_unconditional_module_names(body, &mut names);
    }
    names
}

/// The unconditional nested modules inside a selected module body, excluding
/// the selected module's own declaration name.
fn selected_nested_unconditional_module_names(stmt: &crate::parser::Stmt) -> Vec<String> {
    let mut names = Vec::new();
    if let Statement::Module { body, .. } = &stmt.statement {
        collect_unconditional_module_names(body, &mut names);
    }
    names
}

/// Every module declaration a selected module statement contributes, including
/// declarations nested in conditional or deferred blocks.
fn selected_all_module_names(stmt: &crate::parser::Stmt) -> Vec<String> {
    let mut names = Vec::new();
    if let Statement::Module { name, body } = &stmt.statement {
        names.push(name.clone());
        collect_module_names(body, &mut names);
    }
    names
}

/// Every identifier spelled in `source`, including names inside string
/// literals' surroundings but not the text of a literal itself.
fn identifiers_in(source: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    if let Ok(tokens) = crate::lexer::Lexer::tokenize(source) {
        for token in tokens {
            if let crate::lexer::TokenKind::Identifier(name) = token.kind {
                names.insert(name);
            }
        }
    }
    names
}

/// The resolver and dependency walk for one entry file.
struct Bundler<'a> {
    root: &'a Path,
    pins: Pins,
    state: HashMap<String, Visit>,
    /// Module names already placed in the emitted source.
    emitted: HashSet<String>,
    /// Module names whose declaration has already run at the current point in
    /// the emitted source: the entry's top-level modules passed so far plus
    /// every module an emitted file declares, nested ones included.
    declared: HashSet<String>,
    /// Module names declared unconditionally somewhere in the program or a
    /// parsed module file. Used only to tell a dependency that is declared too
    /// late apart from one that does not exist at all.
    known: HashSet<String>,
    /// Module names declared anywhere, including conditional and deferred
    /// bodies. Used only to name the ordering problem when no file can stand in
    /// for a declaration that has not run; it never refuses a dependency a file
    /// can answer.
    seen: HashSet<String>,
    /// Every identifier the entry or a module file spells. A generated name
    /// must avoid these as well as module names, or the bundle prologue could
    /// overwrite a program binding.
    reserved_identifiers: HashSet<String>,
    /// The fresh declaration name a file-loaded module is emitted under while a
    /// same-named declaration still has not run. Loading a module file and
    /// declaring a module of the same name are two namespaces, so the bundle
    /// keeps them apart instead of letting the later declaration collide.
    file_instances: HashMap<String, String>,
    /// The spellings an import bound to a renamed file instance, keyed by the
    /// module's original name. A later declaration of that name supersedes the
    /// file under those spellings, so the bundle rebinds them when the
    /// declaration runs.
    file_aliases: HashMap<String, BTreeSet<String>>,
    /// The original names of module files currently being inlined under a fresh
    /// name. The file's own declaration is renamed with it, so it must not be
    /// mistaken for the later same-named declaration that supersedes the file.
    inlining_renamed: Vec<String>,
    /// Emitted names whose declaration has appeared behind a runtime guard.
    /// A later unconditional emission of one of these must be guarded too, or
    /// the branch that already ran the body would declare it twice.
    conditionally_emitted: HashSet<String>,
    /// Module names declared in a block that may not run, or may run more than
    /// once. Such a declaration may already own its name at run time, so a
    /// later file emission for that name has to be guarded as well.
    conditionally_declared: HashSet<String>,
    /// How many blocks surrounding the current statement may not run, or may
    /// run more than once.
    conditional_depth: usize,
    /// Set once any generated guard needs the shared list. Holds the marker the
    /// emitted source carries until the list's identifier is chosen after the
    /// whole program has been read.
    guard_list: Option<String>,
    /// The next suffix used for a fresh file-instance module name.
    next_fresh: u64,
    /// How many module files the current walk is nested inside. Bounds the
    /// recursion so a long acyclic chain is refused instead of overflowing the
    /// stack.
    depth: usize,
}

impl Bundler<'_> {
    /// Resolves `name` and folds it, and everything it imports, into `batch`.
    ///
    /// `batch` is the modules to emit before the statement being processed, in
    /// dependency order. A module already emitted earlier is left out.
    ///
    /// The chain of files a walk follows is bounded: past [`MAX_IMPORT_DEPTH`]
    /// the import is refused with a named error rather than left to exhaust the
    /// process stack.
    fn visit(&mut self, name: &str, batch: &mut Vec<Inlined>) -> Result<String, String> {
        // A declaration owns its name, but only once it has run. A module the
        // program or an already emitted file declared at or before this point
        // is used as it is, even when a same-named file is still on disk, which
        // is what makes the bundle hermetic. A name that a guarded file only
        // maybe declared is not certain: it must still ask the file, so the
        // later emission can be guarded by the declaration instead of silently
        // trusting a body that may never have run.
        if self.declared.contains(name) && !self.conditionally_declared.contains(name) {
            self.state.insert(name.to_string(), Visit::Done);
            return Ok(name.to_string());
        }

        // A file this import already resolved is reused while its declaration
        // is live. Once the later same-named declaration has run, the check
        // above returns that declaration instead.
        if let Some(instance) = self.file_instances.get(name).cloned() {
            if self.emitted.contains(&instance) || self.declared.contains(&instance) {
                return Ok(instance);
            }
        }

        let Some(path) = self.resolve(name)? else {
            // A name declared only on a path that may not run is not known to
            // be live, so a file may stand in for it. With no file either, a
            // declaration this bundle has already carried is the only answer:
            // use it rather than pretend the module is missing. Otherwise name
            // the ordering problem.
            if self.declared.contains(name) {
                self.state.insert(name.to_string(), Visit::Done);
                return Ok(name.to_string());
            }
            // A builtin namespace has no file behind it. The runtime searches
            // for a file before falling back to the stdlib, so a local
            // `modules/<name>.rb` must be embedded rather than left to the
            // stdlib once the sibling directory is gone. Only the absence of a
            // file makes a stdlib name the answer.
            if crate::stdlib::is_module(name) {
                self.state.insert(name.to_string(), Visit::Done);
                return Ok(name.to_string());
            }
            if self.known.contains(name) || self.seen.contains(name) {
                return Err(unavailable_module(name));
            }
            return Err(format!("Cannot find module '{name}'"));
        };

        // A bundled module is emitted as an inline `module ... end` declaration,
        // which carries no manifest of its own. A module whose manifest declares
        // capabilities must not lose that restriction by being bundled, so
        // refuse to fold it rather than emit an unrestricted declaration.
        if let Some(package) = self
            .pins
            .module_package(name)
            .map_err(|error| error.to_string())?
        {
            let declared = if package.allowed.is_empty() {
                "none".to_string()
            } else {
                package
                    .allowed
                    .iter()
                    .map(|capability| capability.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            return Err(format!(
                "Cannot bundle module '{name}': its manifest declares capabilities ({declared}) \
                 that the bundled module declaration cannot enforce; run the program against the \
                 installed module instead"
            ));
        }

        // A same-named declaration that has not run yet is a different
        // namespace from the file `rb run` loads at this point. Emitting the
        // file under its own name would collide with that later declaration,
        // so the file gets a fresh name and the import that reaches it is
        // rewritten to alias it back. A declaration that is live has already
        // returned above; when no file exists, the ordering error below names
        // the real problem.
        let emitted_name = if self.known.contains(name) {
            self.file_instances
                .get(name)
                .cloned()
                .unwrap_or_else(|| self.fresh_module_name(name))
        } else {
            name.to_string()
        };
        if emitted_name != name {
            self.file_instances
                .insert(name.to_string(), emitted_name.clone());
        }

        if self.emitted.contains(&emitted_name) {
            return Ok(emitted_name);
        }
        match self.state.get(&emitted_name) {
            Some(Visit::Done) => return Ok(emitted_name),
            Some(Visit::Visiting) => {
                return Err(format!("Circular import of module '{name}'"));
            }
            None => {}
        }

        // Only a file that is actually read and walked is charged against the
        // bound: a stdlib name, an already declared module, or a cached file
        // instance returned above costs no recursion and must not be refused.
        if self.depth >= MAX_IMPORT_DEPTH {
            return Err(format!(
                "Module import chain is too deep: more than {MAX_IMPORT_DEPTH} nested modules while resolving '{name}'"
            ));
        }
        self.depth += 1;
        let result = self.read_and_emit(name, &emitted_name, &path, batch);
        self.depth -= 1;
        result
    }

    /// Reads the module file at `path`, walks its imports, and appends the
    /// source that declares it to `batch`. Called by [`Bundler::visit`] only
    /// once it is known the file is not a cached or declared module, and only
    /// under the import-depth bound.
    fn read_and_emit(
        &mut self,
        name: &str,
        emitted_name: &str,
        path: &str,
        batch: &mut Vec<Inlined>,
    ) -> Result<String, String> {
        let source = vfs::read_to_string(path)
            .map_err(|error| format!("Cannot load module '{path}': {error}"))?;
        let program = parse(&source, Path::new(path))?;
        let selected_module = selected_module_statement(&program, name)?;
        let selected_declared = selected_module.and_then(|stmt| match &stmt.statement {
            Statement::Module { name, .. } => Some(name.clone()),
            _ => None,
        });

        // A file emitted on a path that may not run (or beside a declaration
        // that may already own its name) needs the runtime guard. Its own
        // declarations are only maybe live, so they must not make a nested name
        // look definitely declared to a later import.
        let conditionally_declared = self.conditionally_declared.contains(name)
            || self.conditionally_declared.contains(emitted_name);
        let guarded = self.conditional_depth > 0
            || self.conditionally_emitted.contains(emitted_name)
            || conditionally_declared;
        let definitely_emitted = self.conditional_depth == 0 && !conditionally_declared;

        self.state.insert(emitted_name.to_string(), Visit::Visiting);
        // An unconditional declaration this file makes is known, even one
        // nested in a module body, so a dependency that reaches it before its
        // statement runs is refused as an ordering error rather than looked up
        // as a missing file. A declaration in a conditional or deferred body is
        // left out: a file may stand in for it. The same holds for a file that
        // is itself only maybe emitted: its nested declarations may never run.
        // A multi-module file contributes only its selected declaration; its
        // sibling declarations are not emitted and must not count as live.
        if definitely_emitted {
            match selected_module {
                Some(stmt) => self.known.extend(selected_unconditional_module_names(stmt)),
                None => self.known.extend(unconditional_module_names(&program)),
            }
        }
        match selected_module {
            Some(stmt) => self.seen.extend(selected_all_module_names(stmt)),
            None => self.seen.extend(all_module_names(&program)),
        }
        self.reserved_identifiers.extend(identifiers_in(&source));
        // Walk the file's emitted statements in order: a nested declaration
        // that precedes an import is live when that import runs, so the
        // modules the import needs are placed at the import inside this file,
        // not before the whole declaration. A declared-module file emits only
        // the selected declaration, so its sibling modules and top-level
        // imports are not walked or bundled either.
        let mut edits = Edits::default();
        let declared_before = self.declared.clone();
        let renamed = emitted_name != name;
        if renamed {
            self.inlining_renamed.push(name.to_string());
        }
        let walked = match selected_module {
            Some(stmt) => self.walk_statement(stmt, &mut edits),
            None => self.walk_block(&program.statements, &mut edits),
        };
        if renamed {
            self.inlining_renamed.pop();
        }
        walked?;
        // A renamed file's declaration belongs to the fresh name, so walking
        // its body must not leave the original name marked live: the later
        // `module name` has not run yet, and a subsequent `import name` must
        // still reach the file instance rather than take this early answer.
        if renamed {
            self.declared.remove(name);
        }
        if let Some(declared) = &selected_declared {
            if declared != emitted_name {
                self.declared.remove(declared);
            }
        }
        // Every name this file's statements and its inlined imports declared
        // while being walked. When the file is only maybe emitted, these names
        // are only maybe live too.
        let newly_declared: BTreeSet<String> = self
            .declared
            .difference(&declared_before)
            .cloned()
            .collect();
        self.state.insert(emitted_name.to_string(), Visit::Done);
        if self.emitted.insert(emitted_name.to_string()) {
            // The file's declaration is now part of the emitted source, so its
            // name and every nested module it declares are live for the
            // dependencies placed after it. A renamed file's own declaration
            // belongs to the fresh name, not the later original one. A guarded
            // file may be skipped, though: what it declares nested is only
            // maybe live, so a later import must ask for the file behind a
            // guard rather than trust a declaration that may never have run.
            if definitely_emitted {
                let mut declared = vec![emitted_name.to_string()];
                let mut nested = match selected_module {
                    Some(stmt) => selected_nested_unconditional_module_names(stmt),
                    None => unconditional_module_names(&program),
                };
                if renamed {
                    nested.retain(|declared| declared != name);
                }
                declared.extend(nested);
                self.declared.extend(declared);
            } else {
                for declared_name in &newly_declared {
                    if declared_name == emitted_name || (renamed && declared_name == name) {
                        continue;
                    }
                    self.conditionally_declared.insert(declared_name.clone());
                }
                // The file's own name is live once its guard has been passed:
                // either a same-named declaration owned it or this file did.
                self.declared.insert(emitted_name.to_string());
            }
            let mut source = inline_source(name, emitted_name, &source, &program, &edits)?;
            if guarded {
                self.conditionally_emitted.insert(emitted_name.to_string());
                let guard_list = self.guard_list_name();
                let mut nested_keys = Vec::new();
                if !definitely_emitted {
                    nested_keys.extend(
                        newly_declared
                            .iter()
                            .filter(|declared_name| {
                                declared_name.as_str() != emitted_name
                                    && !(renamed && declared_name.as_str() == name)
                            })
                            .cloned(),
                    );
                }
                source = guard_source(&guard_list, emitted_name, &source, &nested_keys);
            }
            batch.push(Inlined { source });
        }
        Ok(emitted_name.to_string())
    }

    /// A declaration name no other module uses, for a file emitted beside a
    /// later same-named declaration.
    fn fresh_module_name(&mut self, name: &str) -> String {
        loop {
            self.next_fresh += 1;
            let fresh = format!("__rb_bundle_file_{}_{}", self.next_fresh, name);
            if self.name_is_unused(&fresh) {
                return fresh;
            }
        }
    }

    /// Whether no module scope has claimed `name` yet.
    fn name_is_unused(&self, name: &str) -> bool {
        !self.known.contains(name)
            && !self.seen.contains(name)
            && !self.declared.contains(name)
            && !self.emitted.contains(name)
            && !self.reserved_identifiers.contains(name)
            && !self.file_instances.values().any(|used| used == name)
    }

    /// Marks that the runtime guard list is needed and returns the marker the
    /// emitted source holds until the list's identifier is chosen.
    fn guard_list_name(&mut self) -> String {
        self.guard_list = Some(GUARD_LIST_PLACEHOLDER.to_string());
        GUARD_LIST_PLACEHOLDER.to_string()
    }

    /// The identifier the runtime guard list is bound to.
    ///
    /// The obvious name is only used when nothing else claims it. A program
    /// that already binds it, or that names a module with it, gets a suffixed
    /// name instead, so the bundle prologue cannot overwrite a program value.
    /// Called once the whole program has been read, so every spelled identifier
    /// is part of the search.
    fn choose_guard_list_name(&self) -> String {
        let base = "__rb_bundle_loaded_modules";
        let mut candidate = base.to_string();
        let mut suffix = 0;
        while !self.name_is_unused(&candidate) {
            suffix += 1;
            candidate = format!("{base}_{suffix}");
        }
        candidate
    }

    /// Answers every import in `statements` at its real position, walking each
    /// block a statement holds in source order.
    ///
    /// A module's declaration is added to `declared` after its body has been
    /// walked, so an import later in the same body sees it as live, while an
    /// import before it is still an ordering error.
    fn walk_block(
        &mut self,
        statements: &[crate::parser::Stmt],
        edits: &mut Edits,
    ) -> Result<(), String> {
        for stmt in statements {
            self.walk_statement(stmt, edits)?;
        }
        Ok(())
    }

    /// Walks a block whose statements may not run at all, or may run more than
    /// once, leaving what is visible afterwards exactly as it was before it: a
    /// declaration inside the block is live only for imports in that same
    /// block, and an emission inside it does not satisfy a later import outside
    /// it.
    fn walk_conditional_block(
        &mut self,
        statements: &[crate::parser::Stmt],
        edits: &mut Edits,
    ) -> Result<(), String> {
        let outer_declared = self.declared.clone();
        let outer_emitted = self.emitted.clone();
        let outer_state = self.state.clone();
        self.conditional_depth += 1;
        let walked = self.walk_block(statements, edits);
        self.conditional_depth -= 1;
        self.declared = outer_declared;
        self.emitted = outer_emitted;
        self.state = outer_state;
        walked
    }

    /// Answers the imports of one statement and descends into its blocks.
    fn walk_statement(
        &mut self,
        stmt: &crate::parser::Stmt,
        edits: &mut Edits,
    ) -> Result<(), String> {
        match &stmt.statement {
            Statement::Import(items) => {
                let mut batch = Vec::new();
                let mut bindings = Vec::new();
                let mut rewritten = false;
                for item in items {
                    let emitted = self.visit(&item.name, &mut batch)?;
                    if emitted != item.name {
                        rewritten = true;
                        let alias = item.alias.clone().unwrap_or_else(|| item.name.clone());
                        self.file_aliases
                            .entry(item.name.clone())
                            .or_default()
                            .insert(alias);
                    }
                    bindings.push((item, emitted));
                }
                if !batch.is_empty() {
                    let mut chunk = String::new();
                    for module in &batch {
                        chunk.push_str(&module.source);
                        if !chunk.ends_with('\n') {
                            chunk.push('\n');
                        }
                        chunk.push('\n');
                    }
                    edits
                        .inserts
                        .entry(stmt.span.line)
                        .or_default()
                        .push_str(&chunk);
                }
                if rewritten {
                    let mut line = String::from("import ");
                    for (index, (item, emitted)) in bindings.iter().enumerate() {
                        if index > 0 {
                            line.push_str(", ");
                        }
                        line.push_str(emitted);
                        let alias = item.alias.clone().or_else(|| {
                            if emitted != &item.name {
                                Some(item.name.clone())
                            } else {
                                None
                            }
                        });
                        if let Some(alias) = alias {
                            line.push_str(" as ");
                            line.push_str(&alias);
                        }
                    }
                    edits.replacements.insert(stmt.span.line, line);
                }
            }
            Statement::Module { name, body } => {
                self.walk_block(body, edits)?;
                // A file emitted under a fresh name was reached by rewriting
                // its imports to alias the fresh name back. When a declaration
                // of the original name runs, it publishes that name's members,
                // which the original program reaches through those same
                // aliases. Rebind them once the declaration has registered
                // itself and before its body runs, so the later declaration
                // wins exactly as it does under `rb run`.
                if self.file_instances.contains_key(name)
                    && self.inlining_renamed.last() != Some(name)
                {
                    if let Some(aliases) = self.file_aliases.get(name).cloned() {
                        let line = stmt.span.end_line + 1;
                        let mut chunk = String::new();
                        for alias in aliases {
                            if alias == *name {
                                chunk.push_str(&format!("import {name}\n"));
                            } else {
                                chunk.push_str(&format!("import {name} as {alias}\n"));
                            }
                        }
                        edits.inserts.entry(line).or_default().insert_str(0, &chunk);
                    }
                }
                self.declared.insert(name.clone());
                // A declaration written in a block that may not run can still
                // own its name at run time. Record the run in the same list the
                // file guards read, so a later file emission for the same name
                // is skipped rather than redeclaring it. The append sits after
                // the declaration's `end`, inside the same block, so it only
                // runs when the declaration did.
                if self.conditional_depth > 0 {
                    let declared_name = if self.inlining_renamed.last() == Some(name) {
                        self.file_instances
                            .get(name)
                            .cloned()
                            .unwrap_or_else(|| name.clone())
                    } else {
                        name.clone()
                    };
                    self.conditionally_declared.insert(name.clone());
                    self.conditionally_declared.insert(declared_name.clone());
                    let guard_list = self.guard_list_name();
                    let line = stmt.span.end_line + 1;
                    edits.inserts.entry(line).or_default().push_str(&format!(
                        "append(\"{}\", \"{}\")\n",
                        guard_key(&guard_list),
                        guard_key(&declared_name)
                    ));
                }
            }
            Statement::If {
                then_branch,
                else_branch,
                ..
            } => {
                // Each branch is a path of its own: a declaration inside it is
                // live for imports later in the same branch, but only the
                // declarations both branches make are live after the `if`.
                let outer_declared = self.declared.clone();
                let outer_emitted = self.emitted.clone();
                let outer_state = self.state.clone();
                self.conditional_depth += 1;
                self.walk_block(then_branch, edits)?;
                let then_declared = self.declared.clone();
                self.declared = outer_declared.clone();
                self.emitted = outer_emitted.clone();
                self.state = outer_state.clone();
                self.walk_block(else_branch, edits)?;
                let else_declared = self.declared.clone();
                self.conditional_depth -= 1;
                self.declared = outer_declared;
                self.declared
                    .extend(then_declared.intersection(&else_declared).cloned());
                self.emitted = outer_emitted;
                self.state = outer_state;
            }
            Statement::Unless { body, .. } | Statement::Test { body, .. } => {
                self.walk_conditional_block(body, edits)?;
            }
            Statement::Using { body, .. } => {
                self.walk_conditional_block(body, edits)?;
            }
            Statement::ForEach { body, .. }
            | Statement::ParallelForEach { body, .. }
            | Statement::ForRange { body, .. }
            | Statement::Repeat { body, .. }
            | Statement::RepeatUntil { body, .. }
            | Statement::While { body, .. }
            | Statement::Function { body, .. }
            | Statement::AsyncFunction { body, .. }
            | Statement::Method { body, .. }
            | Statement::Object { body, .. } => {
                self.walk_conditional_block(body, edits)?;
            }
            Statement::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                // A declaration in the body or the handler may not have run
                // when control leaves the `try`. Only the `finally` body always
                // runs, so only its declarations are live afterwards.
                self.walk_conditional_block(body, edits)?;
                self.walk_conditional_block(catch_body, edits)?;
                self.walk_block(finally_body, edits)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// The rooted path `import name` resolves to under the entry's directory,
    /// or `None` when no file is there.
    fn resolve(&mut self, name: &str) -> Result<Option<String>, String> {
        let pinned = self.pins.module(name).map_err(|error| error.to_string())?;

        Ok(
            crate::runtime::module_search_candidates(pinned.as_deref(), name)
                .into_iter()
                .map(|path| vfs::rooted(self.root, &path))
                .find(|path| vfs::is_file(path)),
        )
    }
}

/// The source that declares module `emitted_name` in a bundle.
///
/// `name` is the import spelling: a file that already declares the module under
/// it is kept, with its `export` widened to `export all`, so loading it
/// publishes every name it declares whatever its own `export` says. A bare file
/// — the other spelling `module_body` accepts — is wrapped for the same reason.
///
/// When `emitted_name` differs, the file is sitting beside a same-named
/// declaration that has not run yet. The declaration is renamed to the fresh
/// name so the two namespaces do not collide; the import that reaches the file
/// was rewritten to alias the fresh name back to `name`.
fn inline_source(
    name: &str,
    emitted_name: &str,
    source: &str,
    program: &Program,
    edits: &Edits,
) -> Result<String, String> {
    let (rewritten, line_map) = apply_edits(source, edits);
    let getters = choose_bare_getters(program, &rewritten, name, emitted_name);
    let selected = selected_module_statement(program, name)?;
    let mut inlined = if let Some(stmt) = selected {
        if program.statements.iter().any(|stmt| {
            !matches!(
                stmt.statement,
                Statement::Module { .. } | Statement::Import(_)
            )
        }) {
            return Err(format!(
                "Module file for '{name}' mixes a module declaration with top-level statements, so it cannot be bundled"
            ));
        }
        let declared = match &stmt.statement {
            Statement::Module { name, .. } => name.clone(),
            _ => {
                return Err(format!(
                    "Module file for '{name}' does not contain a module declaration"
                ))
            }
        };
        let (mut sliced, sliced_map) =
            slice_to_module_span(&rewritten, &line_map, &stmt.span, name)?;
        if declared != emitted_name {
            sliced = rename_module_declaration(&sliced, &sliced_map, stmt.span.line, emitted_name);
        }
        let text = force_export_all(&sliced, program, &sliced_map, name)?;
        if getters.is_empty() {
            text
        } else {
            insert_module_getters(&text, &getters, emitted_name)?
        }
    } else {
        wrap_module(emitted_name, &rewritten, &getters)
    };
    inlined.push_str(&bare_module_bindings(&getters, emitted_name));
    Ok(inlined)
}

/// Cuts `rewritten` down to the source span of one module declaration.
///
/// A module file may declare several sibling modules and carry top-level
/// imports, but only the selected declaration is emitted into the bundle.
/// Slicing by the original span mapped through `line_map` drops every sibling
/// declaration and top-level import (and any edits attached to them), leaving
/// only the declaration the import names. The returned map keeps the original
/// line lookup working against the sliced lines.
fn slice_to_module_span(
    rewritten: &str,
    line_map: &[usize],
    span: &crate::Span,
    name: &str,
) -> Result<(String, Vec<usize>), String> {
    let lines = source_lines(rewritten);
    if span.line == 0 || span.end_line < span.line {
        return Err(format!(
            "cannot locate module '{name}' source span in its module file"
        ));
    }
    let start_line = line_map
        .get(span.line - 1)
        .copied()
        .ok_or_else(|| format!("cannot locate module '{name}' start line in its module file"))?;
    let end_line = line_map
        .get(span.end_line - 1)
        .copied()
        .ok_or_else(|| format!("cannot locate module '{name}' end line in its module file"))?;
    if start_line == 0 || end_line < start_line || end_line > lines.len() {
        return Err(format!(
            "cannot locate module '{name}' source span in its module file"
        ));
    }
    let start_index = start_line - 1;
    let end_index = end_line - 1;
    let start_chars: Vec<char> = lines[start_index].chars().collect();
    let start_column = span.column.saturating_sub(1).min(start_chars.len());
    let trim_start = start_column > 0
        && !start_chars[..start_column]
            .iter()
            .all(|character| character.is_whitespace());
    let start_cut = if trim_start { start_column } else { 0 };

    let mut selected_lines: Vec<String> = Vec::new();
    if start_index == end_index {
        let end_chars: Vec<char> = lines[end_index].chars().collect();
        let end_cut = span
            .end_column
            .saturating_sub(1)
            .min(end_chars.len())
            .max(start_cut);
        selected_lines.push(end_chars[start_cut..end_cut].iter().collect());
    } else {
        selected_lines.push(start_chars[start_cut..].iter().collect::<String>());
        for line in &lines[(start_index + 1)..end_index] {
            selected_lines.push((*line).to_string());
        }
        let end_chars: Vec<char> = lines[end_index].chars().collect();
        let end_cut = span.end_column.saturating_sub(1).min(end_chars.len());
        selected_lines.push(end_chars[..end_cut].iter().collect());
    }
    let mut text = selected_lines.join("\n");
    text.push('\n');
    let offset = start_line - 1;
    let map = line_map
        .iter()
        .map(|&line| line.saturating_sub(offset).max(1))
        .collect();
    Ok((text, map))
}

/// The `set` and multiple-assignment names a module file binds under their bare
/// names in the importing program.
///
/// Loading a module file binds those names directly into the importer
/// ([`crate::runtime::module_bindings_named`]), while a bundled file is emitted as a
/// `module ... end` declaration whose body is scoped and publishes only
/// `Name.member`. A `constant` is not listed: a module body's `constant`
/// already writes to the program's globals, so it is bound bare whether the
/// file is loaded or declared.
fn module_bare_names(program: &Program, name: &str) -> Vec<String> {
    let mut names = Vec::new();
    for stmt in crate::runtime::module_body_for(program, name) {
        match &stmt.statement {
            Statement::Set { name, .. } => names.push(name.clone()),
            Statement::SetMultiple { names: bound, .. } => names.extend(bound.iter().cloned()),
            _ => {}
        }
    }
    names
}

/// A getter function for each bare `set` name, chosen so no identifier in the
/// file already spells it.
///
/// A bundled module's `set` names live in the module's own scope, and the only
/// way the language reaches a module's members is a call (`Name.member()`).
/// Each getter returns the value under its bare name so the bundle can bind it
/// in the importing program exactly as loading the file would. The getter's
/// name must not collide with a name the module declares, or the getter would
/// shadow the value it is meant to read.
fn choose_bare_getters(
    program: &Program,
    source: &str,
    name: &str,
    emitted_name: &str,
) -> Vec<(String, String)> {
    let mut used = identifiers_in(source);
    used.insert(emitted_name.to_string());
    let mut seen = HashSet::new();
    let mut getters = Vec::new();
    let mut next = 0usize;
    for member in module_bare_names(program, name) {
        if !seen.insert(member.clone()) {
            continue;
        }
        let getter = loop {
            let candidate = format!("__rb_bundle_value_{next}");
            next += 1;
            if used.insert(candidate.clone()) {
                break candidate;
            }
        };
        getters.push((member, getter));
    }
    getters
}

/// The function declarations a module carries so a bundled `set` value can be
/// read back through a call.
fn getter_block(getters: &[(String, String)]) -> String {
    let mut block = String::new();
    for (member, getter) in getters {
        block.push_str(&format!(
            "    to {getter}()\n        give back {member}\n    end\n"
        ));
    }
    block
}

/// Inserts the getter functions inside a module declaration, just before its
/// last `export`, so they are both published by it and declared before it.
///
/// A module's body publishes what its last `export` names, and the bundler has
/// already widened that to `export all`. Placing the getters before the export
/// keeps a VM that reads the declaration at the export's position in step with
/// one that reads the whole body: either way the getters are members the export
/// covers. A declaration with no export falls back to just before its closing
/// `end`, which is the same place the widening put the one it added.
fn insert_module_getters(
    text: &str,
    getters: &[(String, String)],
    name: &str,
) -> Result<String, String> {
    let program = parse(text, Path::new("<bundle>"))?;
    let effective = crate::runtime::declared_module_name(&program, name);
    let Some(module) = program.statements.iter().find(|stmt| {
        matches!(
            &stmt.statement,
            Statement::Module { name: declared, .. }
                if effective == Some(declared.as_str())
        )
    }) else {
        return Err(format!(
            "cannot locate module '{name}' when inserting bundle getters"
        ));
    };
    let mut lines: Vec<String> = source_lines(text).into_iter().map(str::to_string).collect();
    let last_export = crate::runtime::module_body_for(&program, name)
        .iter()
        .rfind(|stmt| matches!(stmt.statement, Statement::Export { .. }));
    if let Some(export) = last_export {
        if let Some(index) = export.span.line.checked_sub(1) {
            insert_block_before_column(
                &mut lines,
                index,
                export.span.column,
                &getter_block(getters),
            )?;
        }
    } else if let Some(index) = module.span.end_line.checked_sub(1) {
        insert_block_before_closing_end(
            &mut lines,
            index,
            module.span.end_column,
            &getter_block(getters),
        )?;
    }
    let mut out = lines.join("\n");
    out.push('\n');
    Ok(out)
}

/// The statements that bind a module file's `set` names under their bare names
/// in the importing program.
fn bare_module_bindings(getters: &[(String, String)], emitted_name: &str) -> String {
    if getters.is_empty() {
        return String::new();
    }

    // The import binds the namespace the copies read through. It sits right
    // after the declaration, before the program's own import, so a guarded
    // module carries its bindings inside the same guard and they run exactly
    // when the declaration ran.
    let mut bindings = format!("import {emitted_name}\n");
    for (name, getter) in getters {
        bindings.push_str(&format!("set {name} to {emitted_name}.{getter}()\n"));
    }
    bindings
}

/// Splits source into lines on `\n` only, preserving every other byte.
///
/// `str::lines()` also splits on a lone `\r` and drops the `\r` of a `\r\n`, so
/// it would rewrite a carriage return inside a string literal. Keeping the
/// original line bytes is what makes a bundled program hold exactly the text it
/// held before, line endings included. The segment after a final newline is not
/// a line of its own, matching `str::lines()`; an empty source has no lines.
/// The caller adds a trailing newline when it re-emits the lines, as the bundle
/// always ends its source with one.
fn source_lines(source: &str) -> Vec<&str> {
    if source.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = source.split('\n').collect();
    if source.ends_with('\n') {
        lines.pop();
    }
    lines
}

/// Places each insertion immediately before its original one-based line, and
/// replaces a line an import rewrite chose, following the source's line order.
///
/// Also returns, for each original line, the one-based line it ends up on after
/// the insertions, so a later rewrite that knows an original line (an `export`
/// or a module declaration) can still find it in the shifted text.
fn apply_edits(source: &str, edits: &Edits) -> (String, Vec<usize>) {
    let lines = source_lines(source);
    let mut rewritten = String::new();
    let mut line_map = Vec::new();
    let mut next_line = 1usize;
    for (index, line) in lines.iter().enumerate() {
        let original = index + 1;
        if let Some(chunk) = edits.inserts.get(&original) {
            next_line += chunk.matches('\n').count();
            rewritten.push_str(chunk);
        }
        line_map.push(next_line);
        if let Some(replacement) = edits.replacements.get(&original) {
            let indent: String = line
                .chars()
                .take_while(|character| character.is_whitespace())
                .collect();
            rewritten.push_str(&indent);
            rewritten.push_str(replacement);
            if line.ends_with('\r') {
                rewritten.push('\r');
            }
            rewritten.push('\n');
        } else {
            rewritten.push_str(line);
            rewritten.push('\n');
        }
        next_line += 1;
    }
    // An insertion one line past the last statement belongs after the file's
    // final `end`, which no line in the loop reaches.
    let total = lines.len();
    for chunk in edits.inserts.range((total + 1)..).map(|(_, chunk)| chunk) {
        rewritten.push_str(chunk);
    }
    (rewritten, line_map)
}

/// Rewrites a module declaration's keyword line to the fresh name a file is
/// emitted under.
fn rename_module_declaration(
    source: &str,
    line_map: &[usize],
    original_line: usize,
    emitted_name: &str,
) -> String {
    let mut lines: Vec<String> = source_lines(source)
        .into_iter()
        .map(str::to_string)
        .collect();
    let line = line_map
        .get(original_line.saturating_sub(1))
        .copied()
        .unwrap_or(original_line);
    if let Some(index) = line.checked_sub(1) {
        if index < lines.len() {
            let indent: String = lines[index]
                .chars()
                .take_while(|character| character.is_whitespace())
                .collect();
            let terminator = if lines[index].ends_with('\r') {
                "\r"
            } else {
                ""
            };
            lines[index] = format!("{indent}module {emitted_name}{terminator}");
        }
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// Escapes a value written inside a double-quoted string in emitted source.
fn guard_key(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Wraps a module whose declaration may run on a path that is not taken, or
/// more than once, so its body runs exactly once even when a later import adds
/// another copy of the declaration.
///
/// The key is recorded only after the body has run. A body that raises partway
/// through leaves the key absent, so a later import tries again exactly as
/// loading the file again would; recording it first would make that later
/// import skip a module that was never declared.
///
/// `nested_keys` are names the file declares under its own body: they are
/// recorded only when the file actually runs, so a later import of one of them
/// is guarded by the declaration rather than redeclaring it.
fn guard_source(
    guard_list: &str,
    emitted_name: &str,
    source: &str,
    nested_keys: &[String],
) -> String {
    let key = guard_key(emitted_name);
    let mut guarded = String::new();
    guarded.push_str("if not (\"");
    guarded.push_str(&key);
    guarded.push_str("\" is in ");
    guarded.push_str(guard_list);
    guarded.push_str(") then\n");
    guarded.push_str(source);
    if !guarded.ends_with('\n') {
        guarded.push('\n');
    }
    guarded.push_str("append(\"");
    guarded.push_str(guard_list);
    guarded.push_str("\", \"");
    guarded.push_str(&key);
    guarded.push_str("\")\n");
    for nested in nested_keys {
        guarded.push_str("append(\"");
        guarded.push_str(guard_list);
        guarded.push_str("\", \"");
        guarded.push_str(&guard_key(nested));
        guarded.push_str("\")\n");
    }
    guarded.push_str("end\n");
    guarded
}

/// Wraps a bare module file's declarations in `module name ... export all end`.
fn wrap_module(name: &str, source: &str, getters: &[(String, String)]) -> String {
    format!(
        "module {name}\n{}\n{}    export all\nend\n",
        source.trim_end(),
        getter_block(getters)
    )
}

/// Rewrites a module declaration's last `export` to `export all`, adding one
/// when the declaration has none.
///
/// The declared-module path only publishes what an `export` names, while
/// loading a module file publishes every declaration it holds. Widening the
/// export is what makes a bundled module answer the same members as the file it
/// replaces.
fn force_export_all(
    source: &str,
    program: &Program,
    line_map: &[usize],
    name: &str,
) -> Result<String, String> {
    let mut lines: Vec<String> = source_lines(source)
        .into_iter()
        .map(str::to_string)
        .collect();

    let last_export = crate::runtime::module_body_for(program, name)
        .iter()
        .rfind(|stmt| matches!(stmt.statement, Statement::Export { .. }));

    if let Some(export) = last_export {
        let line = line_map
            .get(export.span.line.saturating_sub(1))
            .copied()
            .unwrap_or(export.span.line);
        if let Some(index) = line.checked_sub(1) {
            if index < lines.len() {
                lines[index] = replace_export_with_all(&lines[index], export.span.column)?;
            }
        }
    } else {
        let effective = crate::runtime::declared_module_name(program, name);
        let selected = effective
            .and_then(|effective| {
                program.statements.iter().find(|stmt| {
                    matches!(
                        &stmt.statement,
                        Statement::Module { name: declared, .. }
                            if declared == effective
                    )
                })
            })
            .or_else(|| {
                let mut modules = program
                    .statements
                    .iter()
                    .filter(|stmt| matches!(stmt.statement, Statement::Module { .. }));
                match (modules.next(), modules.next()) {
                    (Some(only), None) => Some(only),
                    _ => None,
                }
            });
        if let Some(module) = selected {
            let line = line_map
                .get(module.span.end_line.saturating_sub(1))
                .copied()
                .unwrap_or(module.span.end_line);
            if let Some(index) = line.checked_sub(1) {
                if index <= lines.len() {
                    insert_export_all_before_end(&mut lines, index, module.span.end_column)?;
                }
            }
        }
    }

    let mut text = lines.join("\n");
    text.push('\n');
    Ok(text)
}

/// Rewrites the `export ...` statement that begins at `column` to `export
/// all`, keeping everything before it and after its last exported name.
///
/// Replacing only the statement's own text preserves what shares its line: a
/// module may write the export and its closing `end` on one line (`export all
/// end`), and the `end` — or any statement following it — must survive.
fn replace_export_with_all(line: &str, column: usize) -> Result<String, String> {
    const EXPORT: &str = "export";
    let characters: Vec<char> = line.chars().collect();
    let start = column.saturating_sub(1);
    let keyword_end = start + EXPORT.chars().count();
    let keyword: String = characters
        .get(start..keyword_end)
        .map(|slice| slice.iter().collect())
        .unwrap_or_default();

    if keyword != EXPORT {
        return Err(format!(
            "cannot find the export statement at column {column} to widen it to export all"
        ));
    }

    let mut cursor = keyword_end;
    loop {
        cursor += characters[cursor..]
            .iter()
            .take_while(|character| character.is_whitespace())
            .count();
        let name_start = cursor;
        while characters
            .get(cursor)
            .is_some_and(|character| is_identifier_character(*character))
        {
            cursor += 1;
        }
        if cursor == name_start {
            break;
        }
        let name_end = cursor;
        let mut next = cursor;
        next += characters[next..]
            .iter()
            .take_while(|character| character.is_whitespace())
            .count();
        if characters.get(next) == Some(&',') {
            cursor = next + 1;
            continue;
        }
        cursor = name_end;
        break;
    }

    let before: String = characters[..start].iter().collect();
    let after: String = characters[cursor..].iter().collect();
    Ok(format!("{before}export all{after}"))
}

/// Whether `character` continues an identifier, matching the lexer's rule.
fn is_identifier_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Inserts `export all` inside a module, immediately before its closing `end`.
///
/// The closing `end` need not be alone on its line: compact source can write a
/// nested block's `end` and the module's `end` on the same line (`end end`).
/// Placing a whole line at the closing line's index would then land the export
/// inside the nested block, before that block's `end`. Splitting the line at
/// the column the module's closing `end` really starts at keeps the export in
/// the module body.
fn insert_export_all_before_end(
    lines: &mut Vec<String>,
    index: usize,
    end_column: usize,
) -> Result<(), String> {
    let indent = lines
        .get(index)
        .map(|closing| {
            closing
                .chars()
                .take_while(|character| character.is_whitespace())
                .collect::<String>()
        })
        .unwrap_or_else(|| "    ".to_string());
    insert_block_before_closing_end(lines, index, end_column, &format!("{indent}export all"))
}

/// Inserts a block of source lines immediately before a token that starts at
/// `column` (1-based) on `index`.
///
/// The token need not be alone on its line: compact source can put several
/// statements, and the `end` they close, on one line. Splitting the line at the
/// token's column keeps the block before the token while leaving everything
/// that shared its line in order.
fn insert_block_before_column(
    lines: &mut Vec<String>,
    index: usize,
    column: usize,
    block: &str,
) -> Result<(), String> {
    if index >= lines.len() {
        lines.extend(block.lines().map(str::to_string));
        return Ok(());
    }

    let characters: Vec<char> = lines[index].chars().collect();
    let start = column.saturating_sub(1).min(characters.len());
    let indent = lines[index]
        .chars()
        .take_while(|character| character.is_whitespace())
        .collect::<String>();

    let insert = |lines: &mut Vec<String>, at: usize| {
        let mut cursor = at;
        for line in block.lines() {
            lines.insert(cursor, line.to_string());
            cursor += 1;
        }
        cursor
    };

    if start == 0
        || characters[..start]
            .iter()
            .all(|character| character.is_whitespace())
    {
        // Only indentation precedes the token, so a whole line before it is
        // equivalent to splitting the line and avoids an empty fragment.
        insert(lines, index);
        return Ok(());
    }

    let before: String = characters[..start].iter().collect();
    let after: String = characters[start..].iter().collect();
    lines[index] = before.trim_end().to_string();
    let at = insert(lines, index + 1);
    lines.insert(at, format!("{indent}{after}"));
    Ok(())
}

/// Inserts a block of source lines immediately before a module's closing `end`.
///
/// The closing `end` need not be alone on its line: compact source can write a
/// nested block's `end` and the module's `end` on the same line (`end end`).
/// Splitting at the column the module's closing `end` really starts at keeps
/// the block inside the module body rather than inside the nested block.
fn insert_block_before_closing_end(
    lines: &mut Vec<String>,
    index: usize,
    end_column: usize,
    block: &str,
) -> Result<(), String> {
    const END: &str = "end";
    let indent = lines
        .get(index)
        .map(|closing| {
            closing
                .chars()
                .take_while(|character| character.is_whitespace())
                .collect::<String>()
        })
        .unwrap_or_else(|| "    ".to_string());

    if index >= lines.len() {
        lines.extend(block.lines().map(str::to_string));
        return Ok(());
    }

    let characters: Vec<char> = lines[index].chars().collect();
    let start = end_column
        .saturating_sub(END.chars().count() + 1)
        .min(characters.len());
    let closing: String = characters
        .get(start..start + END.chars().count())
        .map(|slice| slice.iter().collect())
        .unwrap_or_default();

    let insert = |lines: &mut Vec<String>, at: usize| {
        let mut cursor = at;
        for line in block.lines() {
            lines.insert(cursor, line.to_string());
            cursor += 1;
        }
        cursor
    };

    if start == 0 {
        // The closing `end` begins the line, so nothing shares its line before
        // it: inserting whole lines before it places the block in the body.
        insert(lines, index);
        return Ok(());
    }

    if closing != END {
        return Err(format!(
            "cannot place source before the module's closing 'end' on line {}",
            index + 1
        ));
    }

    if characters[..start]
        .iter()
        .all(|character| character.is_whitespace())
    {
        // Only indentation precedes the closing `end`, so a whole line before
        // it is equivalent to splitting the line and avoids an empty fragment.
        insert(lines, index);
        return Ok(());
    }

    let before: String = characters[..start].iter().collect();
    let after: String = characters[start..].iter().collect();
    lines[index] = before.trim_end().to_string();
    let at = insert(lines, index + 1);
    lines.insert(at, format!("{indent}{after}"));
    Ok(())
}

/// The output path when `-o` is not given: the entry with `.bundle.rb` added.
fn default_bundle_path(entry: &str) -> String {
    let path = PathBuf::from(entry);
    let stem = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(entry);
    let (stem, ext) = if let Some(s) = stem.strip_suffix(".rbl") {
        (s, "rbl")
    } else if let Some(s) = stem.strip_suffix(".redblue") {
        (s, "redblue")
    } else if let Some(s) = stem.strip_suffix(".rb") {
        (s, "rb")
    } else {
        (stem, "rb")
    };
    path.with_file_name(format!("{stem}.bundle.{ext}"))
        .to_string_lossy()
        .into_owned()
}

/// Parses `source`, naming the file and line when it does not parse.
fn parse(source: &str, path: &Path) -> Result<Program, String> {
    let shown = path.display().to_string();
    let tokens = crate::lexer::Lexer::tokenize(source)
        .map_err(|error| error.render(source, Some(shown.as_str())))?;
    crate::parser::Parser::new(tokens)
        .parse()
        .map_err(|error| error.render(source, Some(shown.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp/bundle-unit")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir should be creatable");
        dir
    }

    /// A local import with no module file behind it is a clean dependency
    /// error, not an empty bundle.
    #[test]
    fn edge_bundle_missing_module_is_an_error() {
        let dir = scratch("missing-module");
        let entry = dir.join("main.rb");
        fs::write(&entry, "import Nope\nsay \"unreachable\"\n").expect("entry writable");

        let result = bundle_source(&entry);

        assert!(result.is_err(), "a missing module must be an error");
        assert!(
            result.unwrap_err().contains("Cannot find module 'Nope'"),
            "the error must name the missing dependency"
        );
    }

    /// A module cycle is refused while resolving, so the bundle is never
    /// written and the run cannot load forever.
    #[test]
    fn edge_bundle_circular_import_is_an_error() {
        let dir = scratch("circular");
        let modules = dir.join("modules");
        fs::create_dir_all(&modules).expect("modules dir");
        fs::write(
            modules.join("A.rb"),
            "module A\n    import B\n    export all\nend\n",
        )
        .expect("module A");
        fs::write(
            modules.join("B.rb"),
            "module B\n    import A\n    export all\nend\n",
        )
        .expect("module B");
        let entry = dir.join("main.rb");
        fs::write(&entry, "import A\n").expect("entry writable");

        let result = bundle_source(&entry);

        assert!(result.is_err(), "a circular import must be an error");
        assert!(
            result.unwrap_err().contains("Circular import of module"),
            "the error must name the cycle"
        );
    }

    /// A module the entry declares only after an import that needs it is an
    /// ordering error, not a bundle that silently emits the importer first.
    #[test]
    fn edge_bundle_module_declared_after_import_is_an_ordering_error() {
        let dir = scratch("entry-declared-after-unit");
        let modules = dir.join("modules");
        fs::create_dir_all(&modules).expect("modules dir");
        fs::write(
            modules.join("User.rb"),
            "module User\n    import Greeter\n    export all\nend\n",
        )
        .expect("module User");
        let entry = dir.join("main.rb");
        fs::write(&entry, "import User\nmodule Greeter\n    export all\nend\n")
            .expect("entry writable");

        let result = bundle_source(&entry);

        assert!(
            result.is_err(),
            "a module declared after the import that needs it must be an error"
        );
        let message = result.unwrap_err();
        assert!(
            message.contains("Greeter"),
            "the error must name the module declared too late, got: {message}"
        );
        assert!(
            message.contains("declared after the import"),
            "the error must name the ordering problem, got: {message}"
        );
    }

    /// A long acyclic chain of module files is refused with a named error
    /// instead of being walked until the process stack overflows.
    #[test]
    fn edge_bundle_deep_import_chain_is_an_error() {
        let dir = scratch("deep-chain");
        let modules = dir.join("modules");
        fs::create_dir_all(&modules).expect("modules dir");
        for index in 0..=MAX_IMPORT_DEPTH {
            let body = if index == MAX_IMPORT_DEPTH {
                format!("module Chain{index}\n    export all\nend\n")
            } else {
                format!(
                    "module Chain{index}\n    import Chain{}\n    export all\nend\n",
                    index + 1
                )
            };
            fs::write(modules.join(format!("Chain{index}.rb")), body).expect("module writable");
        }
        let entry = dir.join("main.rb");
        fs::write(&entry, "import Chain0\n").expect("entry writable");

        let result = bundle_source(&entry);

        assert!(result.is_err(), "a too-deep import chain must be refused");
        let message = result.unwrap_err();
        assert!(
            message.contains("too deep"),
            "the failure must name the depth limit, got: {message}"
        );
    }

    /// A chain of exactly the deepest allowed number of module files whose
    /// deepest import is a stdlib module is valid: neither the last file nor
    /// the stdlib tail opens another file, so the bound must not refuse it.
    #[test]
    fn edge_bundle_max_depth_chain_to_a_stdlib_tail_bundles() {
        let dir = scratch("deep-chain-stdlib-tail");
        let modules = dir.join("modules");
        fs::create_dir_all(&modules).expect("modules dir");
        for index in 0..MAX_IMPORT_DEPTH {
            let body = if index == MAX_IMPORT_DEPTH - 1 {
                format!("module Chain{index}\n    import json\n    export all\nend\n")
            } else {
                format!(
                    "module Chain{index}\n    import Chain{}\n    export all\nend\n",
                    index + 1
                )
            };
            fs::write(modules.join(format!("Chain{index}.rb")), body).expect("module writable");
        }
        let entry = dir.join("main.rb");
        fs::write(&entry, "import Chain0\n").expect("entry writable");

        let result = bundle_source(&entry);

        assert!(
            result.is_ok(),
            "a chain within the depth bound must bundle, got: {result:?}"
        );
    }

    /// Inserting getters into text that no longer carries the module must fail
    /// rather than emit a bundle whose bare bindings call a missing function.
    #[test]
    fn edge_insert_module_getters_refuses_a_module_it_cannot_relocate() {
        let getters = vec![("value".to_string(), "__rb_bundle_value_0".to_string())];
        let error =
            insert_module_getters("module other\n    export all\nend\n", &getters, "missing")
                .expect_err("inserting getters for a missing module must fail");
        assert!(
            error.contains("cannot locate module 'missing'"),
            "the failure must name the module, got: {error}"
        );
    }
}
