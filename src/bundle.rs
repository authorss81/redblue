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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::manifest::Pins;
use crate::parser::{Program, Statement};
use crate::vfs;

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
        file_instances: HashMap::new(),
        conditionally_emitted: HashSet::new(),
        conditional_depth: 0,
        guard_used: false,
        next_fresh: 0,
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
    if bundler.guard_used {
        edits
            .inserts
            .entry(1)
            .or_default()
            .insert_str(0, "set __rb_bundle_loaded_modules to []\n");
    }
    Ok(apply_edits(&text, &edits).0)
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
            Statement::ForEach { body, .. }
            | Statement::ForRange { body, .. }
            | Statement::Repeat { body, .. }
            | Statement::RepeatUntil { body, .. }
            | Statement::While { body, .. }
            | Statement::Function { body, .. }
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
    /// The fresh declaration name a file-loaded module is emitted under while a
    /// same-named declaration still has not run. Loading a module file and
    /// declaring a module of the same name are two namespaces, so the bundle
    /// keeps them apart instead of letting the later declaration collide.
    file_instances: HashMap<String, String>,
    /// Emitted names whose declaration has appeared behind a runtime guard.
    /// A later unconditional emission of one of these must be guarded too, or
    /// the branch that already ran the body would declare it twice.
    conditionally_emitted: HashSet<String>,
    /// How many blocks surrounding the current statement may not run, or may
    /// run more than once.
    conditional_depth: usize,
    /// Whether any emission needed the shared runtime guard list.
    guard_used: bool,
    /// The next suffix used for a fresh file-instance module name.
    next_fresh: u64,
}

impl Bundler<'_> {
    /// Resolves `name` and folds it, and everything it imports, into `batch`.
    ///
    /// `batch` is the modules to emit before the statement being processed, in
    /// dependency order. A module already emitted earlier is left out.
    fn visit(&mut self, name: &str, batch: &mut Vec<Inlined>) -> Result<String, String> {
        // A declaration owns its name, but only once it has run. A module the
        // program or an already emitted file declared at or before this point
        // is used as it is, even when a same-named file is still on disk, which
        // is what makes the bundle hermetic.
        if crate::stdlib::is_module(name) || self.declared.contains(name) {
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
            // be live, so a file may stand in for it. With no file either, the
            // declaration is the only answer and it is not live here: name the
            // ordering problem instead of pretending the module is missing.
            if self.known.contains(name) || self.seen.contains(name) {
                return Err(unavailable_module(name));
            }
            return Err(format!("Cannot find module '{name}'"));
        };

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

        let source = vfs::read_to_string(&path)
            .map_err(|error| format!("Cannot load module '{path}': {error}"))?;
        let program = parse(&source, Path::new(&path))?;

        self.state.insert(emitted_name.clone(), Visit::Visiting);
        // An unconditional declaration this file makes is known, even one
        // nested in a module body, so a dependency that reaches it before its
        // statement runs is refused as an ordering error rather than looked up
        // as a missing file. A declaration in a conditional or deferred body is
        // left out: a file may stand in for it.
        self.known.extend(unconditional_module_names(&program));
        self.seen.extend(all_module_names(&program));
        // Walk the file's own statements in order: a nested declaration that
        // precedes an import is live when that import runs, so the modules the
        // import needs are placed at the import inside this file, not before
        // the whole declaration.
        let mut edits = Edits::default();
        self.walk_block(&program.statements, &mut edits)?;
        self.state.insert(emitted_name.clone(), Visit::Done);
        if self.emitted.insert(emitted_name.clone()) {
            // The file's declaration is now part of the emitted source, so its
            // name and every nested module it declares are live for the
            // dependencies placed after it. A renamed file's own declaration
            // belongs to the fresh name, not the later original one.
            let mut declared = vec![emitted_name.clone()];
            let mut nested = unconditional_module_names(&program);
            if emitted_name != name {
                nested.retain(|declared| declared != name);
            }
            declared.extend(nested);
            self.declared.extend(declared);
            let mut source = inline_source(name, &emitted_name, &source, &program, &edits)?;
            if self.conditional_depth > 0 || self.conditionally_emitted.contains(&emitted_name) {
                self.conditionally_emitted.insert(emitted_name.clone());
                self.guard_used = true;
                source = guard_source(&emitted_name, &source);
            }
            batch.push(Inlined { source });
        }
        Ok(emitted_name)
    }

    /// A declaration name no other module uses, for a file emitted beside a
    /// later same-named declaration.
    fn fresh_module_name(&mut self, name: &str) -> String {
        loop {
            self.next_fresh += 1;
            let fresh = format!("__rb_bundle_file_{}_{}", self.next_fresh, name);
            if !self.known.contains(&fresh)
                && !self.seen.contains(&fresh)
                && !self.declared.contains(&fresh)
                && !self.emitted.contains(&fresh)
                && !self.file_instances.values().any(|used| used == &fresh)
            {
                return fresh;
            }
        }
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
                    edits.inserts.entry(stmt.span.line).or_default().push_str(&chunk);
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
                self.declared.insert(name.clone());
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
            Statement::ForEach { body, .. }
            | Statement::ForRange { body, .. }
            | Statement::Repeat { body, .. }
            | Statement::RepeatUntil { body, .. }
            | Statement::While { body, .. }
            | Statement::Function { body, .. }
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

        let mut relative = Vec::new();
        if let Some(pinned) = pinned {
            relative.push(pinned);
        }
        relative.push(format!("modules/{name}.rb"));
        relative.push(format!("./modules/{name}"));
        relative.push(name.to_string());

        Ok(relative
            .into_iter()
            .map(|path| vfs::rooted(self.root, &path))
            .find(|path| vfs::is_file(path)))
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
    let (mut rewritten, line_map) = apply_edits(source, edits);
    match program.statements.as_slice() {
        [] => Ok(wrap_module(emitted_name, &rewritten)),
        [stmt] => match &stmt.statement {
            Statement::Module {
                name: declared, ..
            } if declared == name => {
                if emitted_name != name {
                    rewritten =
                        rename_module_declaration(&rewritten, &line_map, stmt.span.line, emitted_name);
                }
                Ok(force_export_all(&rewritten, program, &line_map))
            }
            Statement::Module {
                name: declared, ..
            } => Err(format!(
                "Module file for '{name}' declares module '{declared}', so it cannot be imported as '{name}'"
            )),
            _ => Ok(wrap_module(emitted_name, &rewritten)),
        },
        _ => {
            let declares_module = program
                .statements
                .iter()
                .any(|stmt| matches!(stmt.statement, Statement::Module { .. }));
            if declares_module {
                Err(format!(
                    "Module file for '{name}' mixes a module declaration with top-level statements, so it cannot be bundled"
                ))
            } else {
                Ok(wrap_module(emitted_name, &rewritten))
            }
        }
    }
}

/// Places each insertion immediately before its original one-based line, and
/// replaces a line an import rewrite chose, following the source's line order.
///
/// Also returns, for each original line, the one-based line it ends up on after
/// the insertions, so a later rewrite that knows an original line (an `export`
/// or a module declaration) can still find it in the shifted text.
fn apply_edits(source: &str, edits: &Edits) -> (String, Vec<usize>) {
    let mut rewritten = String::new();
    let mut line_map = Vec::new();
    let mut next_line = 1usize;
    for (index, line) in source.lines().enumerate() {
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
            rewritten.push('\n');
        } else {
            rewritten.push_str(line);
            rewritten.push('\n');
        }
        next_line += 1;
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
    let mut lines: Vec<String> = source.lines().map(str::to_string).collect();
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
            lines[index] = format!("{indent}module {emitted_name}");
        }
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// Wraps a module whose declaration may run on a path that is not taken, or
/// more than once, so its body runs exactly once even when a later import adds
/// another copy of the declaration.
fn guard_source(emitted_name: &str, source: &str) -> String {
    let key = emitted_name.replace('\\', "\\\\").replace('"', "\\\"");
    let mut guarded = String::new();
    guarded.push_str("if not (\"");
    guarded.push_str(&key);
    guarded.push_str("\" is in __rb_bundle_loaded_modules) then\n");
    guarded.push_str("append(\"__rb_bundle_loaded_modules\", \"");
    guarded.push_str(&key);
    guarded.push_str("\")\n");
    guarded.push_str(source);
    if !guarded.ends_with('\n') {
        guarded.push('\n');
    }
    guarded.push_str("end\n");
    guarded
}

/// Wraps a bare module file's declarations in `module name ... export all end`.
fn wrap_module(name: &str, source: &str) -> String {
    format!(
        "module {name}\n{}\n    export all\nend\n",
        source.trim_end()
    )
}

/// Rewrites a module declaration's last `export` to `export all`, adding one
/// when the declaration has none.
///
/// The declared-module path only publishes what an `export` names, while
/// loading a module file publishes every declaration it holds. Widening the
/// export is what makes a bundled module answer the same members as the file it
/// replaces.
fn force_export_all(source: &str, program: &Program, line_map: &[usize]) -> String {
    let mut lines: Vec<String> = source.lines().map(str::to_string).collect();

    let last_export_line = crate::parser::module_body(program)
        .iter()
        .filter(|stmt| matches!(stmt.statement, Statement::Export { .. }))
        .map(|stmt| stmt.span.line)
        .next_back();

    if let Some(original_line) = last_export_line {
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
                lines[index] = format!("{indent}export all");
            }
        }
    } else if let Some(close) = lines.iter().rposition(|line| line.trim() == "end") {
        lines.insert(close, "    export all".to_string());
    }

    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// The output path when `-o` is not given: the entry with `.bundle.rb` added.
fn default_bundle_path(entry: &str) -> String {
    let path = PathBuf::from(entry);
    let stem = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(entry);
    let stem = stem.strip_suffix(".rb").unwrap_or(stem);
    path.with_file_name(format!("{stem}.bundle.rb"))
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
}
