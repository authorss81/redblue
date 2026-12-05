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

/// One module folded into the bundle, with the source and parsed program it
/// was read from.
struct Inlined {
    name: String,
    source: String,
    program: Program,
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
        declared: all_module_names(&program).into_iter().collect(),
    };

    // Each top-level statement's imports are answered by module declarations
    // inserted immediately before that statement. A statement whose imports
    // were already answered by an earlier insertion adds nothing, so a module
    // is declared once, at the first place the entry reaches it.
    let mut inserts: BTreeMap<usize, String> = BTreeMap::new();
    for stmt in &program.statements {
        let mut names = Vec::new();
        collect_imports(&stmt.statement, &mut names);
        if names.is_empty() {
            continue;
        }

        let mut batch = Vec::new();
        for name in names {
            bundler.visit(&name, &mut batch)?;
        }
        if batch.is_empty() {
            continue;
        }

        let mut chunk = String::new();
        for module in &batch {
            chunk.push_str(&inline_source(
                &module.name,
                &module.source,
                &module.program,
            )?);
            if !chunk.ends_with('\n') {
                chunk.push('\n');
            }
            chunk.push('\n');
        }
        inserts.entry(stmt.span.line).or_default().push_str(&chunk);
    }

    let mut bundled = String::new();
    for (index, line) in text.lines().enumerate() {
        if let Some(chunk) = inserts.get(&(index + 1)) {
            bundled.push_str(chunk);
        }
        bundled.push_str(line);
        bundled.push('\n');
    }
    Ok(bundled)
}

/// The modules a program imports, in the order they appear.
fn imported_names(program: &Program) -> Vec<String> {
    let mut names = Vec::new();
    for stmt in &program.statements {
        collect_imports(&stmt.statement, &mut names);
    }
    names
}

/// Walks a statement and every block it holds for `import` names.
fn collect_imports(statement: &Statement, names: &mut Vec<String>) {
    match statement {
        Statement::Import(items) => {
            names.extend(items.iter().map(|item| item.name.clone()));
        }
        Statement::If {
            then_branch,
            else_branch,
            ..
        } => {
            for stmt in then_branch.iter().chain(else_branch) {
                collect_imports(&stmt.statement, names);
            }
        }
        Statement::Unless { body, .. } | Statement::Test { body, .. } => {
            for stmt in body {
                collect_imports(&stmt.statement, names);
            }
        }
        Statement::ForEach { body, .. }
        | Statement::ForRange { body, .. }
        | Statement::Repeat { body, .. }
        | Statement::RepeatUntil { body, .. }
        | Statement::While { body, .. }
        | Statement::Function { body, .. }
        | Statement::Method { body, .. }
        | Statement::Object { body, .. }
        | Statement::Module { body, .. } => {
            for stmt in body {
                collect_imports(&stmt.statement, names);
            }
        }
        Statement::Try {
            body,
            catch_body,
            finally_body,
            ..
        } => {
            for stmt in body.iter().chain(catch_body).chain(finally_body) {
                collect_imports(&stmt.statement, names);
            }
        }
        _ => {}
    }
}

/// Every `module Name` a program declares, including declarations nested
/// inside another module's body.
///
/// A file's nested modules become declared when the file's declaration runs.
/// Recording them here is what lets a later module import one: the file that
/// declares it has already been emitted ahead of the import. The entry's own
/// nested modules are recorded for the same reason.
fn all_module_names(program: &Program) -> Vec<String> {
    fn walk(statements: &[crate::parser::Stmt], names: &mut Vec<String>) {
        for stmt in statements {
            if let Statement::Module { name, body } = &stmt.statement {
                names.push(name.clone());
                walk(body, names);
            }
        }
    }

    let mut names = Vec::new();
    walk(&program.statements, &mut names);
    names
}

/// The resolver and dependency walk for one entry file.
struct Bundler<'a> {
    root: &'a Path,
    pins: Pins,
    state: HashMap<String, Visit>,
    /// Module names already placed in the emitted source.
    emitted: HashSet<String>,
    /// Module names a declaration owns: the entry's own top-level modules plus
    /// every module an emitted file declares, nested ones included.
    declared: HashSet<String>,
}

impl Bundler<'_> {
    /// Resolves `name` and folds it, and everything it imports, into `batch`.
    ///
    /// `batch` is the modules to emit before the statement being processed, in
    /// dependency order. A module already emitted earlier is left out.
    fn visit(&mut self, name: &str, batch: &mut Vec<Inlined>) -> Result<(), String> {
        if self.emitted.contains(name) {
            return Ok(());
        }
        match self.state.get(name) {
            Some(Visit::Done) => return Ok(()),
            Some(Visit::Visiting) => {
                return Err(format!("Circular import of module '{name}'"));
            }
            None => {}
        }

        // A declaration owns its name. A module the program or an already
        // emitted file declares is used as it is, even when a same-named file
        // is still on disk, which is what makes the bundle hermetic.
        if crate::stdlib::is_module(name) || self.declared.contains(name) {
            self.state.insert(name.to_string(), Visit::Done);
            return Ok(());
        }

        let Some(path) = self.resolve(name)? else {
            return Err(format!("Cannot find module '{name}'"));
        };

        let source = vfs::read_to_string(&path)
            .map_err(|error| format!("Cannot load module '{path}': {error}"))?;
        let program = parse(&source, Path::new(&path))?;

        self.state.insert(name.to_string(), Visit::Visiting);
        // Recorded before the file's imports are walked, so a nested module a
        // later import reaches is known to be declared by this file.
        self.declared.extend(all_module_names(&program));
        for imported in imported_names(&program) {
            self.visit(&imported, batch)?;
        }
        self.state.insert(name.to_string(), Visit::Done);
        if self.emitted.insert(name.to_string()) {
            batch.push(Inlined {
                name: name.to_string(),
                source,
                program,
            });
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

/// The source that declares module `name` in a bundle.
///
/// A module file that already declares the module under its own name is kept,
/// with its `export` widened to `export all`: loading a module file publishes
/// every name it declares, whatever its `export` says, so a subset export would
/// make the bundle offer fewer members than `rb run` did. A bare file — the
/// other spelling `module_body` accepts — is wrapped for the same reason, with
/// the same `export all`.
fn inline_source(name: &str, source: &str, program: &Program) -> Result<String, String> {
    match program.statements.as_slice() {
        [] => Ok(wrap_module(name, source)),
        [stmt] => match &stmt.statement {
            Statement::Module {
                name: declared, ..
            } if declared == name => Ok(force_export_all(source, program)),
            Statement::Module {
                name: declared, ..
            } => Err(format!(
                "Module file for '{name}' declares module '{declared}', so it cannot be imported as '{name}'"
            )),
            _ => Ok(wrap_module(name, source)),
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
                Ok(wrap_module(name, source))
            }
        }
    }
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
fn force_export_all(source: &str, program: &Program) -> String {
    let mut lines: Vec<String> = source.lines().map(str::to_string).collect();

    let last_export_line = crate::parser::module_body(program)
        .iter()
        .filter(|stmt| matches!(stmt.statement, Statement::Export { .. }))
        .map(|stmt| stmt.span.line)
        .next_back();

    if let Some(line) = last_export_line {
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
}
