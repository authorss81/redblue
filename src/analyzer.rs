use crate::error::{Error, Result, Span};
use crate::parser::{
    AnnotationTarget, BinaryOp, Expr, Program, Statement, Stmt, TypeExpr, UnaryOp,
};
use crate::stdlib;
use crate::suggest;
use std::collections::{HashMap, HashSet};

/// The REPL's name for the last value.
///
/// It is a view of `_`, not a binding a program owns, so a declaration or an
/// assignment may not create a second one that would shadow it.
const LAST_VALUE_NAME: &str = "$_";

/// The binding the last value lives in.
///
/// A session owns it, and `$_` is derived from it after every line. A line
/// that could bind `_` would make the two disagree — the VM would hold the
/// line's value while the session kept the last result — so `_` is refused
/// as a binding target in a session, even before the session has a value for
/// it. A standalone program, which has no session, may still use `_` as an
/// ordinary name.
const UNDERSCORE_NAME: &str = "_";

pub struct Analyzer {
    scopes: Vec<HashSet<String>>,
    /// A unique id per scope in `scopes`, so a binding recorded at one scope
    /// cannot be mistaken for a later scope that reuses the same depth index
    /// after the original scope was popped.
    scope_ids: Vec<usize>,
    next_scope_id: usize,
    /// A unique token per binding event in each scope, in step with `scopes`.
    ///
    /// A module or object spelling names its binding only while the token
    /// recorded for it is still the spelling's current one: a same-scope `set`,
    /// `constant` or other redeclaration replaces the token, while a binding
    /// in a nearer scope shadows it until that scope is popped.
    binding_tokens: Vec<HashMap<String, u64>>,
    next_binding_token: u64,
    functions: HashMap<String, Vec<String>>,
    errors: Vec<(String, Span)>,
    /// The names the program binds somewhere the walk may reach before the
    /// declaration that binds them. Collected before the statements are walked.
    later: LaterNames,
    /// The directory the program resolves its dependencies from: the one holding
    /// the `redblue.manifest` an `import` is answered by.
    ///
    /// The working directory for a program run as itself — [`analyze`] — and its
    /// own parameter for a program asked about from somewhere else, so that the
    /// manifest consulted is the one the program was found beside rather than
    /// whichever directory the host happens to be in.
    root: std::path::PathBuf,
    /// The manifest in `root`, read once per analysis and answered to every
    /// import the walk reaches.
    ///
    /// A whole program is answerable from one manifest, so it is read once rather
    /// than once per import: every import asked again would re-read the manifest
    /// and re-scan a directory per pinned module, and a static pass has no reason
    /// to do the reading twice. It is the *same* type the two VMs carry, so all
    /// three read one manifest the one way and there is no second answer to drift
    /// from the first.
    ///
    /// Read-only — [`crate::manifest::Pins::for_reading`] or
    /// [`crate::manifest::Pins::for_analysis`] — because an analysis is a
    /// question, and a question has no reason to create a `redblue.lock`.
    pins: crate::manifest::Pins,
    /// Whether this analysis belongs to a session, which owns `_`.
    ///
    /// `_` is an ordinary identifier in a standalone program. It is the
    /// session's last-value binding whenever a host analyses through
    /// [`Analyzer::with_bound_names`], so a line that bound it would desync
    /// the VM's `_` from the session's; that write is refused even before the
    /// first value exists. `$_` is always the session alias, so it is refused
    /// in every analysis.
    refuse_underscore_binding: bool,
    /// Whether the manifest conflict has been reported, and so the walk stops
    /// where it found the import that found it.
    ///
    /// A program whose pins conflict has an unanswerable question at its every
    /// name: the import binds nothing, so every read of a name it would have
    /// bound says "unknown variable" and says nothing about why. Walking on turns
    /// one conflict into a page of consequences, and the reader goes to the page
    /// instead of the cause. The conflict is what the walk stops for — at every
    /// depth, not only at the top level: a body is walked by the same walk, and
    /// an `import` inside one is just as unanswerable as one outside it.
    manifest_failed: bool,
    /// The `PermissionError` an `import` hit under the installed sandbox.
    ///
    /// A module that cannot be read binds nothing, so without this the denial
    /// would surface as an unknown variable for every name the module exports.
    /// The first refusal stops the walk and is answered instead of the errors
    /// collected so far, because what the program needs to be told is the
    /// capability it lacks rather than the consequences of its absence.
    refusal: Option<Error>,
    /// How many function, method and object bodies the walk is inside.
    ///
    /// A body runs when it is called, not where it is written, so a read inside
    /// one is answered by the program as it is at the call rather than as it was
    /// where the body sits. That is what makes a name a later declaration binds
    /// visible to a body declared above it, and it is why the fallback below
    /// applies here and nowhere else: a read at the top level, in the order the
    /// file writes it, is an error when the declaration has not been reached.
    deferred_depth: usize,
    /// How many bodies the walk is inside that may not run at all: an `if`, a
    /// loop, a `try` or a `test`.
    ///
    /// A declaration in one of these runs only on some path, so it must not be
    /// treated as one the program definitely declares. A module declaration is
    /// recorded as owning its name only outside every such body, exactly as the
    /// bundler's unconditional-declaration walk decides it.
    conditional_depth: usize,
    /// Each module's `private` declarations, keyed by the module's own name.
    ///
    /// An imported module's private names are read out of its file beside the
    /// names the import binds; a declared module's come from its own body. A
    /// dotted call naming one of these is refused here, before either VM has
    /// to refuse it, so the writer sees the boundary at the line they wrote.
    module_privates: HashMap<String, Vec<String>>,
    /// The module each name written as a receiver names: `import Calc as C`
    /// makes `C` another spelling of `Calc`, and a declared module is its own.
    module_aliases: HashMap<String, String>,
    /// The unique scope id at which each module spelling was bound.
    ///
    /// A receiver spelled like an imported module only names that module when
    /// no nearer scope binds the same name: `import Calc as C` followed by
    /// `to f(C) … C.hidden_helper(1) … end` calls a member of the parameter
    /// `C`, not of `Calc`. The scope id distinguishes the import's binding from
    /// a parameter, loop binder, `catch` binder or local that shadows it, and
    /// unlike a depth index it is never reused by a sibling scope after the
    /// binding's scope has ended.
    module_alias_scopes: HashMap<String, usize>,
    /// The binding token that currently owns each module spelling.
    module_alias_tokens: HashMap<String, u64>,
    /// Module names this program has definitely declared at the point the walk
    /// has reached, in source order.
    ///
    /// An import of a declared module uses the declaration rather than reading
    /// a same-named file, which is the precedence both VMs apply when they run.
    /// The analyzer has to make the same choice or it binds a file's names that
    /// the runtime never loads. Only a declaration that always runs counts: a
    /// conditional one may be skipped, and then the import loads the file after
    /// all, so its names must still be bound here.
    declared_modules: HashSet<String>,
    /// Gradual type annotations, read once from the program before the walk and
    /// keyed by the statement they annotate.
    ///
    /// Keyed by position rather than hung on the statement so that the
    /// executable tree stays exactly what it was: an annotation is erased static
    /// metadata, and a program that writes none walks the same tree it always
    /// did.
    binding_annotations: HashMap<StmtKey, (TypeExpr, Span)>,
    constant_annotations: HashMap<StmtKey, (TypeExpr, Span)>,
    field_annotations: HashMap<StmtKey, (TypeExpr, Span)>,
    param_annotations: HashMap<StmtKey, Vec<Option<(TypeExpr, Span)>>>,
    return_annotations: HashMap<StmtKey, (TypeExpr, Span)>,
    /// The declared type of every annotated name, per scope, in step with
    /// `scopes`.
    ///
    /// An annotated binding is the one place a name has a static type, so this
    /// is what a later unannotated `set` of the name is checked against and
    /// what a read of the name infers. A name with no entry is the gradual
    /// unknown and nothing is reported about it.
    typed_scopes: Vec<HashMap<String, TypeExpr>>,
    /// The signatures of annotated functions, per scope, in step with
    /// `scopes`.
    ///
    /// A function declaration binds its name in the scope it is written in, so
    /// a function declared inside another body, a `module` or a branch shadows
    /// an outer function of the same name only there. Its signature is popped
    /// with that scope, leaving the outer function's signature intact for every
    /// call outside it.
    function_signatures: Vec<HashMap<String, TypeSignature>>,
    /// Type parameters of each declared generic object and enum, so an
    /// instantiation such as `Box<number>` can be checked for arity and its
    /// methods for concrete argument types.
    generic_objects: HashMap<String, Vec<String>>,
    generic_enums: HashMap<String, Vec<String>>,
    /// Method signatures, keyed first by the object that declares the method
    /// and then by the method name.
    ///
    /// Two objects may legitimately declare the same method name with
    /// different annotations, and a method call on some other receiver (a
    /// list, a record, a module, another object) must not be checked against a
    /// declaration that receiver never saw.
    method_signatures: HashMap<String, HashMap<String, TypeSignature>>,
    /// Field types per object name, from `has` declarations. A field written
    /// without an annotation records `anything`, which keeps a child's
    /// unannotated field from inheriting an annotation its parent declared for
    /// the same name.
    field_types: HashMap<String, HashMap<String, TypeExpr>>,
    /// The object each object extends, when one was written. Used to resolve an
    /// inherited field or method through the chain exactly as the runtime
    /// does.
    object_parents: HashMap<String, Option<String>>,
    /// The unique scope id at which each object name was declared.
    ///
    /// A receiver spelled like an object only names that object when no nearer
    /// scope binds the same name and no later binding in that scope replaces
    /// it; a parameter, loop binder, `catch` binder or same-scope reassignment
    /// of that spelling is the caller's value instead.
    object_scopes: HashMap<String, usize>,
    /// The binding token that currently owns each object spelling.
    object_tokens: HashMap<String, u64>,
    /// The object whose body the walk is inside, for a `has` annotation.
    current_object: Option<String>,
    /// The return annotations of the function, method and literal bodies the
    /// walk is inside, innermost last, so a `give back` is checked against its
    /// own declaration and no other.
    ///
    /// Every callable body pushes an entry, and an unannotated body pushes
    /// `None`. That entry is a barrier: the `give back` of an unannotated
    /// function, method or literal nested inside an annotated one is its own
    /// return, so the walk stops at `None` instead of checking it against the
    /// enclosing declaration's type.
    return_stack: Vec<Option<(String, TypeExpr, Span)>>,
    /// Outer-scope counts at each enclosing `parallel for each` body. Any
    /// assignment that resolves to a scope below the barrier is mutable
    /// shared-state escape and is refused by the analyzer.
    parallel_barriers: Vec<usize>,
    /// Whether each enclosing loop body in the current callable is a
    /// `parallel for each`, innermost last. `break` and `skip` are refused in
    /// a parallel body, while an inner ordinary loop still owns its own.
    parallel_loops: Vec<bool>,
    /// The `parallel_barriers` depth at each enclosing callable body, so a
    /// `return`/`give back` inside a function literal nested in a parallel loop
    /// still belongs to that literal rather than the parallel callback.
    callable_parallel_barriers: Vec<usize>,
    /// Module aliases brought in by `import`, in scope order. Used by the
    /// parallel purity check so `import files as f` followed by `f.write(...)`
    /// is recognised as the effectful `files.write` builtin.
    import_aliases: Vec<HashMap<String, String>>,
    /// Function, callable binding and object-method effects computed for the
    /// program. Parallel collection callbacks are replayed on an incomplete
    /// chunk, so a callback reaching any of these effectful callables is
    /// refused by the analyzer before either engine can execute the side effect
    /// twice.
    parallel_effects: ParallelEffects,
    /// Names currently bound to effectful callables in each scope, in step with
    /// `scopes`. Resolving through the scopes lets a loop binder, parameter or
    /// plain variable shadow an effectful helper of the same name.
    effectful_callable_scopes: Vec<HashSet<String>>,
    /// Effectful callable declarations written later in each enclosing body,
    /// innermost last. A forward reference to a helper declared below the
    /// current statement resolves here instead of through a program-wide name
    /// set, so an unrelated effectful function of the same spelling in another
    /// module cannot turn a pure forward call into an effectful one.
    forward_effectful_callables: Vec<HashSet<String>>,
}

/// The concrete type arguments written on a receiver, when it is a
/// `Box<number>` type application.
fn receiver_type_application_args(expr: &Expr) -> Option<&[TypeExpr]> {
    match expr {
        Expr::TypeApplication { type_args, .. } => Some(type_args.as_slice()),
        _ => None,
    }
}

/// A statement's position, which is what an annotation is keyed by.
type StmtKey = (usize, usize);

/// The static signature an annotated declaration carries.
#[derive(Debug, Clone, Default)]
struct TypeSignature {
    /// One entry per parameter, `None` where that parameter is unannotated.
    params: Vec<Option<(TypeExpr, Span)>>,
    /// The declared return type, and the span of the colon that introduced it.
    returns: Option<(TypeExpr, Span)>,
    /// The generic type parameters the declaration carries, in source order.
    type_params: Vec<String>,
}

impl Analyzer {
    pub fn new() -> Self {
        Self::for_analysis(std::path::Path::new("."))
    }

    /// An analyzer that resolves the program's imports against `root` and
    /// treats the program as the one `root` describes.
    ///
    /// Its pre-analysis check has already refused an out-of-range program, so
    /// the pins may check that range again when an import is reached.
    fn in_dir(root: &std::path::Path) -> Self {
        Self::with_pins(root, crate::manifest::Pins::for_reading(root))
    }

    /// An analyzer that resolves the program's imports against `root` without
    /// checking `root`'s manifest language range.
    ///
    /// This is for a tree with no directory of its own — [`analyze`], and a
    /// REPL line through [`Analyzer::with_bound_names`]. The directory is still
    /// where its imports are found, as it always has been, but the manifest
    /// there may belong to an unrelated project.
    fn for_analysis(root: &std::path::Path) -> Self {
        Self::with_pins(root, crate::manifest::Pins::for_analysis(root))
    }

    fn with_pins(root: &std::path::Path, pins: crate::manifest::Pins) -> Self {
        Self {
            scopes: vec![HashSet::new()],
            scope_ids: vec![0],
            next_scope_id: 1,
            binding_tokens: vec![HashMap::new()],
            next_binding_token: 1,
            functions: HashMap::new(),
            errors: Vec::new(),
            later: LaterNames::default(),
            root: root.to_path_buf(),
            pins,
            refuse_underscore_binding: false,
            manifest_failed: false,
            refusal: None,
            deferred_depth: 0,
            conditional_depth: 0,
            module_privates: HashMap::new(),
            module_aliases: HashMap::new(),
            module_alias_scopes: HashMap::new(),
            module_alias_tokens: HashMap::new(),
            declared_modules: HashSet::new(),
            binding_annotations: HashMap::new(),
            constant_annotations: HashMap::new(),
            field_annotations: HashMap::new(),
            param_annotations: HashMap::new(),
            return_annotations: HashMap::new(),
            typed_scopes: vec![HashMap::new()],
            function_signatures: vec![HashMap::new()],
            method_signatures: HashMap::new(),
            generic_objects: HashMap::new(),
            generic_enums: HashMap::new(),
            field_types: HashMap::new(),
            object_parents: HashMap::new(),
            object_scopes: HashMap::new(),
            object_tokens: HashMap::new(),
            current_object: None,
            return_stack: Vec::new(),
            parallel_barriers: Vec::new(),
            parallel_loops: Vec::new(),
            callable_parallel_barriers: Vec::new(),
            import_aliases: vec![HashMap::new()],
            parallel_effects: ParallelEffects::default(),
            effectful_callable_scopes: vec![HashSet::new()],
            forward_effectful_callables: Vec::new(),
        }
    }

    /// An analyzer whose program scope already holds `names`.
    ///
    /// This is the entry point for a host that runs one program at a time and
    /// keeps the bindings between them — a REPL reading a line at a time. The
    /// VM is reused across those lines, so the *value* a line bound survives, but
    /// an analyzer that starts empty every time does not know the name exists and
    /// rejects the very next line: `set x to 1` then `say x` was
    /// `Unknown variable 'x'`, and no line could read anything an earlier line
    /// had bound — a variable, a `to`, an `import`ed module.
    ///
    /// The names go in the program scope (`Analyzer::declare_in_program_scope`)
    /// because that is where a `set` a session made lands, so a later line's read
    /// and write of the name resolve the same way they would inside one program.
    pub fn with_bound_names(names: &[String]) -> Self {
        let mut analyzer = Self::new();
        analyzer.refuse_underscore_binding = true;
        for name in names {
            analyzer.declare_in_program_scope(name);
        }
        analyzer
    }

    pub fn analyze(&mut self, program: &Program) -> Result<()> {
        // Read once, here, for the whole program: every import in it — at the top
        // level and in every body — is answered from these pins. Resolving per
        // import would re-read the manifest and re-scan a directory for every
        // import the program has, and a failure found here is a failure of the
        // program rather than of one statement in it.
        let root = self.root.clone();
        collect_later_names(
            &program.statements,
            &root,
            &mut self.pins,
            &mut self.later,
            false,
            true,
        );
        self.load_annotations(program);

        let forward = self.forward_effectful_names(&program.statements);
        self.forward_effectful_callables.push(forward);
        for statement in &program.statements {
            self.analyze_statement(statement);
            if self.manifest_failed || self.refusal.is_some() {
                break;
            }
        }
        self.forward_effectful_callables.pop();

        if let Some(refusal) = self.refusal.take() {
            return Err(refusal);
        }

        if self.errors.is_empty() {
            Ok(())
        } else {
            let messages: Vec<String> = self.errors.iter().map(|(msg, _)| msg.clone()).collect();
            let span = self
                .errors
                .first()
                .map(|(_, span)| *span)
                .unwrap_or_else(Span::unknown);
            Err(Error::Analyzer(messages.join("\n"), span))
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashSet::new());
        self.scope_ids.push(self.next_scope_id);
        self.next_scope_id += 1;
        self.binding_tokens.push(HashMap::new());
        self.typed_scopes.push(HashMap::new());
        self.function_signatures.push(HashMap::new());
        self.import_aliases.push(HashMap::new());
        self.effectful_callable_scopes.push(HashSet::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
        self.scope_ids.pop();
        self.binding_tokens.pop();
        self.typed_scopes.pop();
        self.function_signatures.pop();
        self.import_aliases.pop();
        self.effectful_callable_scopes.pop();
    }

    /// The unique id of the scope the walk is currently in.
    fn current_scope_id(&self) -> usize {
        self.scope_ids
            .last()
            .copied()
            .expect("the analyzer always keeps its program scope")
    }

    /// The position an annotation is keyed by: where its statement starts.
    fn stmt_key(span: Span) -> StmtKey {
        (span.line, span.column)
    }

    /// Loads the program's gradual annotations into the analyzer, replacing any
    /// a previous walk left.
    fn load_annotations(&mut self, program: &Program) {
        self.binding_annotations.clear();
        self.constant_annotations.clear();
        self.field_annotations.clear();
        self.param_annotations.clear();
        self.return_annotations.clear();
        self.function_signatures = vec![HashMap::new()];
        // Object metadata is per-program too. An object a later program never
        // declares must not inherit an earlier program's field or method
        // annotations, its `extends` chain, or the depth it was declared at,
        // which would report contradictions against a declaration that program
        // does not contain or hide a shadow that it does.
        self.method_signatures.clear();
        self.generic_objects.clear();
        self.generic_enums.clear();
        self.field_types.clear();
        self.object_parents.clear();
        self.object_scopes.clear();
        self.object_tokens.clear();
        // Module metadata is per-program too, except that a session shares its
        // surviving scopes with the VM: a name an earlier line imported or
        // declared still names that module after the line ends, so a later line
        // calling its private member must still be refused. Keep aliases and
        // privacy for spellings still bound in the surviving scopes and drop
        // the rest. An independent program clears every entry so an earlier
        // program's module cannot refuse a later program's unrelated receiver.
        if self.refuse_underscore_binding {
            let bound: HashSet<String> = self.scopes.iter().flatten().cloned().collect();
            let kept_aliases: HashSet<String> = self
                .module_aliases
                .keys()
                .filter(|spelling| bound.contains(*spelling))
                .cloned()
                .collect();
            self.module_aliases
                .retain(|spelling, _| kept_aliases.contains(spelling));
            self.module_alias_scopes
                .retain(|spelling, _| kept_aliases.contains(spelling));
            self.module_alias_tokens
                .retain(|spelling, _| kept_aliases.contains(spelling));
            let mut module_names = kept_aliases;
            module_names.extend(self.module_aliases.values().cloned());
            self.module_privates
                .retain(|module, _| module_names.contains(module) || bound.contains(module));
        } else {
            self.module_privates.clear();
            self.module_aliases.clear();
            self.module_alias_scopes.clear();
            self.module_alias_tokens.clear();
        }
        // The types a previous walk recorded belong to that program, whose
        // annotations have just been cleared. A name the program scope still
        // holds — a session's earlier lines — keeps no static type, which is
        // the gradual unknown, rather than being checked against the types of a
        // program that is no longer here.
        self.typed_scopes = vec![HashMap::new()];
        self.import_aliases = vec![HashMap::new()];
        let root = self.root.clone();
        self.parallel_effects = collect_parallel_effects(program, &root, &mut self.pins);
        // A session keeps its program scope across analyses, and an effectful
        // callback bound on an earlier line is still that callback on this
        // line. Keep the recorded marks for persistent scopes instead of
        // rebuilding every scope empty; a redeclaration on this line clears or
        // overwrites the mark through `declare` / `mark_effectful_callable`.
        self.effectful_callable_scopes.truncate(self.scopes.len());
        while self.effectful_callable_scopes.len() < self.scopes.len() {
            self.effectful_callable_scopes.push(HashSet::new());
        }
        for annotation in &program.annotations {
            let ty = annotation.ty.clone();
            let span = annotation.span;
            match annotation.target {
                AnnotationTarget::Binding { statement } => {
                    self.binding_annotations
                        .insert(Self::stmt_key(statement), (ty, span));
                }
                AnnotationTarget::Constant { statement } => {
                    self.constant_annotations
                        .insert(Self::stmt_key(statement), (ty, span));
                }
                AnnotationTarget::Field { statement } => {
                    self.field_annotations
                        .insert(Self::stmt_key(statement), (ty, span));
                }
                AnnotationTarget::Parameter { statement, index } => {
                    let params = self
                        .param_annotations
                        .entry(Self::stmt_key(statement))
                        .or_default();
                    if params.len() <= index {
                        params.resize(index + 1, None);
                    }
                    params[index] = Some((ty, span));
                }
                AnnotationTarget::Return { statement } => {
                    self.return_annotations
                        .insert(Self::stmt_key(statement), (ty, span));
                }
            }
        }
    }

    /// The signature declared at `span`, with each parameter's annotation.
    fn declared_signature(&self, span: Span, params: &[String]) -> TypeSignature {
        let key = Self::stmt_key(span);
        let declared = self.param_annotations.get(&key);
        let params = (0..params.len())
            .map(|index| declared.and_then(|list| list.get(index).cloned().flatten()))
            .collect();
        TypeSignature {
            params,
            returns: self.return_annotations.get(&key).cloned(),
            type_params: Vec::new(),
        }
    }

    /// The declared type of `name` where the walk is, if an annotation gave it
    /// one.
    fn variable_type(&self, name: &str) -> Option<TypeExpr> {
        self.typed_scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).cloned())
    }

    /// Records the declared type of a name an annotated `set` binds, in the
    /// scope the write lands in — the one that already holds the name, or the
    /// program's own — exactly as [`Analyzer::declare_assigned`] chooses.
    ///
    /// That scope is not always the block the `set` is written in: a `set`
    /// writes to the innermost live scope that already holds the name and to
    /// the program's own scope otherwise (`Vm::set_var`), so a name first set
    /// inside an `if`, a loop or a function body is a program-level name. Its
    /// annotation is the type of that name, so a later unannotated `set` of it
    /// is checked against it — which is the same variable being written.
    fn bind_variable_type(&mut self, name: &str, ty: TypeExpr) {
        for scope in self.typed_scopes.iter_mut().rev() {
            if scope.contains_key(name) {
                scope.insert(name.to_string(), ty);
                return;
            }
        }
        if let Some(scope) = self.typed_scopes.first_mut() {
            scope.insert(name.to_string(), ty);
        }
    }

    /// Records the declared type of a `constant`, which the VM binds globally.
    fn bind_constant_type(&mut self, name: &str, ty: TypeExpr) {
        if let Some(scope) = self.typed_scopes.first_mut() {
            scope.insert(name.to_string(), ty);
        }
    }

    /// The declared signature of `name` visible where the walk is, with an
    /// inner declaration shadowing an outer one of the same spelling and the
    /// outer signature returning once that scope is left.
    fn function_signature(&self, name: &str) -> Option<TypeSignature> {
        self.function_signatures
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).cloned())
    }

    /// The static type the analyzer can see `expr` has, with `Anything` for
    /// every expression whose type it does not know.
    ///
    /// This is deliberately shallow: a literal knows its kind, a `list` of
    /// uniformly typed items knows its element type, arithmetic over numbers is
    /// a number, and a call to a function with a declared return type is that
    /// type. Everything else — a record, an index, a property, an unannotated
    /// name — is the unknown the gradual checker never reports on.
    fn infer_type(&self, expr: &Expr) -> TypeExpr {
        match expr {
            Expr::Number(_) => TypeExpr::Number,
            Expr::Text(_) | Expr::InterpolatedText(_) => TypeExpr::Text,
            Expr::YesNo(_) => TypeExpr::Boolean,
            Expr::Nothing => TypeExpr::Nothing,
            Expr::Variable(name, _) => self.variable_type(name).unwrap_or(TypeExpr::Anything),
            Expr::Unary { op, expr } => match op {
                UnaryOp::Neg => {
                    if self.infer_type(expr) == TypeExpr::Number {
                        TypeExpr::Number
                    } else {
                        TypeExpr::Anything
                    }
                }
                UnaryOp::Not => TypeExpr::Boolean,
            },
            Expr::Binary { op, left, right } => match op {
                BinaryOp::Add => {
                    let left = self.infer_type(left);
                    let right = self.infer_type(right);
                    match (&left, &right) {
                        (TypeExpr::Number, TypeExpr::Number) => TypeExpr::Number,
                        (TypeExpr::Text, TypeExpr::Text) => TypeExpr::Text,
                        _ => TypeExpr::Anything,
                    }
                }
                BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => {
                    let left = self.infer_type(left);
                    let right = self.infer_type(right);
                    if left == TypeExpr::Number && right == TypeExpr::Number {
                        TypeExpr::Number
                    } else {
                        TypeExpr::Anything
                    }
                }
                BinaryOp::Equal
                | BinaryOp::NotEqual
                | BinaryOp::Less
                | BinaryOp::LessEqual
                | BinaryOp::Greater
                | BinaryOp::GreaterEqual
                | BinaryOp::And
                | BinaryOp::Or
                | BinaryOp::In => TypeExpr::Boolean,
            },
            Expr::List(items) => {
                let mut element: Option<TypeExpr> = None;
                for item in items {
                    let ty = self.infer_type(item);
                    element = match element {
                        None => Some(ty),
                        Some(existing) if existing == ty => Some(existing),
                        Some(_) => return TypeExpr::List(Box::new(TypeExpr::Anything)),
                    };
                }
                TypeExpr::List(Box::new(element.unwrap_or(TypeExpr::Anything)))
            }
            Expr::Call {
                name, type_args, ..
            } => self
                .function_signature(name)
                .and_then(|signature| {
                    let (ty, span) = signature.returns?;
                    if !type_args.is_empty()
                        && !signature.type_params.is_empty()
                        && type_args.len() == signature.type_params.len()
                    {
                        let subst: HashMap<String, TypeExpr> = signature
                            .type_params
                            .iter()
                            .cloned()
                            .zip(type_args.iter().cloned())
                            .collect();
                        Some((ty.substitute(&subst), span))
                    } else {
                        Some((ty, span))
                    }
                })
                .map(|(ty, _)| ty)
                .unwrap_or(TypeExpr::Anything),
            _ => TypeExpr::Anything,
        }
    }

    /// Reports every argument whose inferred type contradicts the parameter it
    /// is passed for. A parameter with no annotation, or an argument of unknown
    /// type, is silent — that is what makes the check opt-in.
    fn check_arguments(&mut self, name: &str, signature: &TypeSignature, args: &[Expr]) {
        for (index, (arg, declared)) in args.iter().zip(signature.params.iter()).enumerate() {
            let Some((declared, annotation_span)) = declared else {
                continue;
            };
            let actual = self.infer_type(arg);
            if !actual.admits(declared) {
                self.add_error(
                    &format!(
                        "Argument {} of '{}' is declared as {}, but the value is {}",
                        index + 1,
                        name,
                        declared.describe(),
                        actual.describe()
                    ),
                    *annotation_span,
                );
            }
        }
    }

    /// Checks the explicit type arguments against a declaration's parameter
    /// list, then checks each value argument against the substituted parameter
    /// type. Reports an arity mismatch in terms of the declared parameters, so
    /// the diagnostic names the generic parameter that is wrong.
    fn check_call_signature(
        &mut self,
        kind: &str,
        name: &str,
        signature: &TypeSignature,
        type_args: &[TypeExpr],
        args: &[Expr],
        span: Span,
    ) {
        if type_args.is_empty() {
            // A generic declaration can also be called through the dynamic
            // path, where no explicit type arguments were written and the
            // uninstantiated parameter is the gradual unknown. Its value
            // arity is still a declared fact, so check it on this path too.
            if !signature.type_params.is_empty()
                && !self.check_generic_value_arity(name, signature, args, span)
            {
                return;
            }
            self.check_arguments(name, signature, args);
            return;
        }
        if !self.check_type_args_arity(kind, name, &signature.type_params, type_args, span) {
            return;
        }
        let subst: HashMap<String, TypeExpr> = signature
            .type_params
            .iter()
            .cloned()
            .zip(type_args.iter().cloned())
            .collect();
        self.check_generic_arguments(name, signature, &subst, span, args);
    }

    /// Reports an arity mismatch between the written type arguments and the
    /// declaration's generic type parameters. A non-generic declaration given
    /// type arguments is the zero-parameter case of the same check.
    fn check_type_args_arity(
        &mut self,
        kind: &str,
        name: &str,
        params: &[String],
        type_args: &[TypeExpr],
        span: Span,
    ) -> bool {
        if params.is_empty() {
            if type_args.is_empty() {
                return true;
            }
            self.add_error(
                &format!(
                    "'{}' is not a generic {} but was given {} type argument(s)",
                    name,
                    kind,
                    type_args.len()
                ),
                span,
            );
            return false;
        }
        if type_args.len() != params.len() {
            let names = params
                .iter()
                .map(|parameter| format!("'{}'", parameter))
                .collect::<Vec<_>>()
                .join(", ");
            self.add_error(
                &format!(
                    "Generic {} '{}' declares {} type parameter(s) ({}), but {} type argument(s) were given",
                    kind,
                    name,
                    params.len(),
                    names,
                    type_args.len()
                ),
                span,
            );
            return false;
        }
        true
    }

    /// Checks value arguments against parameter annotations after substituting
    /// a generic instantiation. The message names the declared type parameter
    /// as well as the concrete type it was instantiated as.
    /// Reports a value-argument arity mismatch for a generic declaration. Only
    /// generic call paths consult this, so non-generic diagnostics keep their
    /// existing gradual behaviour.
    fn check_generic_value_arity(
        &mut self,
        name: &str,
        signature: &TypeSignature,
        args: &[Expr],
        span: Span,
    ) -> bool {
        if args.len() != signature.params.len() {
            self.add_error(
                &format!(
                    "Declaration '{}' expects {} argument(s), but {} argument(s) were given",
                    name,
                    signature.params.len(),
                    args.len()
                ),
                span,
            );
            return false;
        }
        true
    }

    fn check_generic_arguments(
        &mut self,
        name: &str,
        signature: &TypeSignature,
        subst: &HashMap<String, TypeExpr>,
        span: Span,
        args: &[Expr],
    ) {
        if !self.check_generic_value_arity(name, signature, args, span) {
            return;
        }
        for (index, (arg, declared)) in args.iter().zip(signature.params.iter()).enumerate() {
            let Some((declared, annotation_span)) = declared else {
                continue;
            };
            let concrete = declared.substitute(subst);
            let actual = self.infer_type(arg);
            if !actual.admits(&concrete) {
                let parameters = declared.parameters();
                let note = if parameters.is_empty() {
                    String::new()
                } else {
                    let names = parameters
                        .iter()
                        .map(|parameter| format!("'{}'", parameter))
                        .collect::<Vec<_>>()
                        .join(", ");
                    if concrete != *declared {
                        format!(
                            " (type parameter {} instantiated as {})",
                            names,
                            concrete.describe()
                        )
                    } else {
                        format!(" (type parameter {})", names)
                    }
                };
                let declaration_note = if annotation_span.is_known() && *annotation_span != span {
                    format!(
                        " (declared at line {}, column {})",
                        annotation_span.line, annotation_span.column
                    )
                } else {
                    String::new()
                };
                self.add_error(
                    &format!(
                        "Argument {} of '{}' is declared as {}{}, but the value is {}{}",
                        index + 1,
                        name,
                        declared.describe(),
                        note,
                        actual.describe(),
                        declaration_note
                    ),
                    span,
                );
            }
        }
    }

    /// Reports a contradiction when a value of `expr`'s inferred type cannot be
    /// stored where `declared` is asked for. Silence when either side is the
    /// gradual unknown.
    fn check_value(&mut self, what: &str, declared: &TypeExpr, annotation_span: Span, expr: &Expr) {
        let actual = self.infer_type(expr);
        if !actual.admits(declared) {
            self.add_error(
                &format!(
                    "'{}' is declared as {}, but the value is {}",
                    what,
                    declared.describe(),
                    actual.describe()
                ),
                annotation_span,
            );
        }
    }

    fn declare(&mut self, name: &str) {
        let _ = self.declare_binding(name);
    }

    /// Declares `name` in the current scope and returns the fresh token that
    /// identifies this binding from any earlier one of the same spelling.
    fn declare_binding(&mut self, name: &str) -> u64 {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string());
        }
        if let Some(scope) = self.effectful_callable_scopes.last_mut() {
            scope.remove(name);
        }
        let token = self.take_binding_token();
        if let Some(tokens) = self.binding_tokens.last_mut() {
            tokens.insert(name.to_string(), token);
        }
        // A declaration shadows an annotation of the same name in an enclosing
        // scope — a loop or `catch` binder, a parameter, a function or object
        // name. The tombstone is the gradual unknown, so a read of the binder
        // infers nothing rather than the shadowed outer annotation, which
        // would report a contradiction against a binding the write never
        // touches.
        if let Some(scope) = self.typed_scopes.last_mut() {
            scope.insert(name.to_string(), TypeExpr::Anything);
        }
        token
    }

    /// Declares a name an `import` or a conditional module declaration binds,
    /// in the scope that owns it at runtime.
    ///
    /// Both VMs bind an imported module's names and aliases globally, even when
    /// the `import` is written inside a branch or a function body, because a
    /// module name is a name of the whole program. A conditional `module`
    /// declaration binds its name the same way when its branch runs. At the top
    /// level and in a deferred body the current scope already is the program
    /// scope or a body scope that is restored after the walk. Inside a
    /// conditional branch the branch scope is popped after analysis, so
    /// declaring the name there would make the name unknown after the branch
    /// and leave the recorded alias scope pointing at a popped scope; the
    /// program scope is the matching owner instead. Returns the owning scope id
    /// and fresh binding token.
    fn declare_import_binding(&mut self, name: &str) -> (usize, u64) {
        if self.conditional_depth > 0 && self.deferred_depth == 0 {
            let token = self.take_binding_token();
            if let Some(scope) = self.scopes.first_mut() {
                scope.insert(name.to_string());
            }
            if let Some(tokens) = self.binding_tokens.first_mut() {
                tokens.insert(name.to_string(), token);
            }
            if let Some(scope) = self.effectful_callable_scopes.first_mut() {
                scope.remove(name);
            }
            if let Some(scope) = self.typed_scopes.first_mut() {
                scope.insert(name.to_string(), TypeExpr::Anything);
            }
            let scope_id = self
                .scope_ids
                .first()
                .copied()
                .expect("the analyzer always keeps its program scope");
            (scope_id, token)
        } else {
            let scope_id = self.current_scope_id();
            let token = self.declare_binding(name);
            (scope_id, token)
        }
    }

    fn take_binding_token(&mut self) -> u64 {
        let token = self.next_binding_token;
        self.next_binding_token += 1;
        token
    }

    /// Records a fresh binding token for `name` in the scope at `index`.
    fn record_scope_binding(&mut self, index: usize, name: &str) -> u64 {
        let token = self.take_binding_token();
        if let Some(tokens) = self.binding_tokens.get_mut(index) {
            tokens.insert(name.to_string(), token);
        }
        token
    }

    /// Refuses `$_` and, in a session, `_` where a program would bind a name.
    ///
    /// The value belongs to the session: `_` holds the last result and `$_` is
    /// a view of it, re-pointed after every line. A declaration or an
    /// assignment of `_` in a session would put a binding of the same name in
    /// front of that value, so the VM and the session could disagree. `_` is
    /// still an ordinary name for a standalone program, which is why the
    /// refusal is conditional on the session having supplied it.
    /// Both names are still readable; only binding one is refused.
    fn refuse_last_value_target(&mut self, name: &str, span: Span) {
        if name == LAST_VALUE_NAME {
            self.add_error(
                "'$_' is the session's last value and cannot be assigned or declared; \
                 it is a view of '_'.",
                span,
            );
        } else if name == UNDERSCORE_NAME && self.refuse_underscore_binding {
            self.add_error(
                "'_' is the session's last value and cannot be assigned or declared; \
                 it is the binding '$_' is a view of.",
                span,
            );
        }
    }

    /// Declares a name a `set` binds, where the VM would put the write.
    ///
    /// A `set` writes to the innermost live scope that *already holds* the name
    /// and to the program's own scope otherwise — that is what `Vm::set_var`
    /// does, and it is what makes a read and a write of one name agree. So a
    /// name first set inside a loop, an `if` or a `try` body is a name of the
    /// whole program, because the write lands on a global and outlives the
    /// scope. The analyzer used to declare every `set` in the scope it was
    /// written in, which disagreed with the VM there and reported reading the
    /// name after the scope ended as an unknown variable.
    fn declare_assigned(&mut self, name: &str) {
        if let Some(index) = (0..self.scopes.len())
            .rev()
            .find(|&index| self.scopes[index].contains(name))
        {
            self.record_scope_binding(index, name);
            return;
        }
        if self.parallel_barriers.is_empty() {
            self.declare_in_program_scope(name);
        } else {
            // Inside a parallel loop body a fresh name is iteration-local, not
            // program-global shared state.
            self.declare(name);
        }
    }

    /// Whether assigning `name` here would escape a `parallel for each` body
    /// and mutate a binding declared outside it.
    ///
    /// A name not yet bound in any visible scope is still an outer binding when
    /// the program declares it later outside a parallel body: the assignment
    /// sits inside the loop body while the declaration names a shared
    /// program-level variable, which SPEC.md refuses.
    fn parallel_escapes(&self, name: &str) -> bool {
        let Some(&barrier) = self.parallel_barriers.last() else {
            return false;
        };
        for (index, scope) in self.scopes.iter().enumerate().rev() {
            if scope.contains(name) {
                return index < barrier;
            }
        }
        self.later.declared_outside_parallel(name)
    }

    /// Declares a name a `constant` binds.
    ///
    /// The VM binds a constant to a global whatever scope the declaration is
    /// written in, so the analyzer does the same: `constant LIMIT to 5` inside
    /// a function body is a name of the whole program, and the second call of
    /// that body is the duplicate declaration. Inside a parallel loop the
    /// worker runs on a forked VM whose globals never reach the parent, so a
    /// constant declared there is iteration-local instead of program-global.
    fn declare_constant(&mut self, name: &str) {
        if self.parallel_barriers.is_empty() {
            self.declare_in_program_scope(name);
        } else {
            self.declare(name);
        }
    }

    /// Whether the walk is directly inside a `parallel for each` body rather
    /// than inside a function or method body nested within one.
    fn in_parallel_body(&self) -> bool {
        self.parallel_barriers.len() > self.callable_parallel_barriers.last().copied().unwrap_or(0)
    }

    /// Records that `alias` names the stdlib module `module` in the current
    /// scope, so a dotted call through the alias is checked against the same
    /// effectful members as the direct module spelling.
    fn record_import_alias(&mut self, alias: &str, module: &str) {
        if let Some(scope) = self.import_aliases.last_mut() {
            scope.insert(alias.to_string(), module.to_string());
        }
    }

    /// Resolves a receiver name to the stdlib module it names, if any.
    ///
    /// An import alias wins first. Otherwise a bare name is a stdlib module
    /// only when the program has not bound it as a variable, function, object
    /// or declared module — those shadow the module exactly as both engines
    /// resolve them at runtime.
    fn stdlib_module_of(&self, name: &str) -> Option<String> {
        if let Some(module) = self
            .import_aliases
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))
        {
            return Some(module.clone());
        }
        if !self.lookup(name)
            && !self.declared_modules.contains(name)
            && stdlib::profile_binds_module(stdlib::StdlibProfile::Full, name)
        {
            return Some(name.to_string());
        }
        None
    }

    /// Whether `name` at this point in the walk resolves to a callable whose
    /// body transitively performs an effectful standard-library call. The
    /// innermost scope holding the name wins, so a loop binder, parameter or
    /// plain data variable shadows an effectful function of the same spelling.
    fn refers_to_effectful_callable(&self, name: &str) -> bool {
        for (index, scope) in self.scopes.iter().enumerate().rev() {
            if scope.contains(name) {
                return self.effectful_callable_scopes[index].contains(name);
            }
        }
        // A declaration written later in the enclosing body is not in a
        // visible scope yet. Only callable declarations classified effectful
        // inside an enclosing body count, so an unrelated effectful function
        // of the same spelling elsewhere, or a plain data binding, cannot turn
        // an ordinary forward reference into an effectful one.
        self.forward_effectful_callables
            .iter()
            .rev()
            .any(|names| names.contains(name))
    }

    /// Effectful callables declared directly in `body`, using the pre-pass
    /// declaration spans. Plain data bindings are never included.
    fn forward_effectful_names(&self, body: &[Stmt]) -> HashSet<String> {
        let mut names = HashSet::new();
        for statement in body {
            let key = Self::stmt_key(statement.span);
            let mut add = |name: &str| {
                if self
                    .parallel_effects
                    .effectful_decl_spans
                    .contains(&(key, name.to_string()))
                {
                    names.insert(name.to_string());
                }
            };
            match &statement.statement {
                Statement::Function { name, .. }
                | Statement::AsyncFunction { name, .. }
                | Statement::Method { name, .. }
                | Statement::Set { name, .. }
                | Statement::Constant { name, .. } => add(name),
                Statement::SetMultiple {
                    names: declared, ..
                } => {
                    for name in declared {
                        add(name);
                    }
                }
                _ => {}
            }
        }
        names
    }

    /// Marks (or unmarks) the innermost binding of `name` as an effectful
    /// callable, kept in step with the scope a `set` or declaration binds.
    fn mark_effectful_callable(&mut self, name: &str, effectful: bool) {
        for index in (0..self.scopes.len()).rev() {
            if self.scopes[index].contains(name) {
                if effectful {
                    self.effectful_callable_scopes[index].insert(name.to_string());
                } else {
                    self.effectful_callable_scopes[index].remove(name);
                }
                return;
            }
        }
    }

    /// Whether the declaration at `span` binding `name` creates an effectful
    /// callable, as classified by the transitive effect pre-pass.
    fn declaration_is_effectful(&self, span: Span, name: &str) -> bool {
        self.parallel_effects
            .effectful_decl_spans
            .contains(&(Self::stmt_key(span), name.to_string()))
    }

    /// Refuses an effectful stdlib or helper call written lexically inside a
    /// parallel collection body, where speculative execution and ordered
    /// replay would otherwise perform the external side effect more than once.
    fn refuse_parallel_effect(&mut self, qualified: &str, span: Span) {
        if self.parallel_barriers.is_empty()
            || !self.parallel_effects.qualified_is_effectful(qualified)
        {
            return;
        }
        self.refuse_known_parallel_effect(qualified, span);
    }

    /// Refuses a call whose target the walk has already resolved to an
    /// effectful callable, such as an object method or a scoped callback.
    fn refuse_known_parallel_effect(&mut self, qualified: &str, span: Span) {
        if self.parallel_barriers.is_empty() {
            return;
        }
        self.add_error(
            &format!(
                "parallel for each cannot call effectful function '{qualified}'; keep the loop pure"
            ),
            span,
        );
    }

    fn declare_in_program_scope(&mut self, name: &str) {
        if let Some(scope) = self.scopes.first_mut() {
            scope.insert(name.to_string());
        }
        let token = self.take_binding_token();
        if let Some(tokens) = self.binding_tokens.first_mut() {
            tokens.insert(name.to_string(), token);
        }
    }

    fn lookup(&self, name: &str) -> bool {
        self.scopes.iter().any(|scope| scope.contains(name))
    }

    /// Whether `name` is a name the program binds somewhere the walk has not
    /// reached, and so a name a body that runs later may read.
    ///
    /// This is the second of two questions a read asks: [`Analyzer::lookup`]
    /// answers whether a scope holds the name where the read is written, and
    /// this answers whether the program binds the name at all — a `constant`
    /// declared below the function body that reads it, or a name an `import`
    /// brings in from a module file. Consulted only inside a body that runs
    /// later, which [`Analyzer::deferred_depth`] counts; a name neither holds
    /// is the unknown variable the analyzer reports.
    fn bound_later(&self, name: &str) -> bool {
        self.later.bound(name)
    }

    /// Whether `name` is readable where the walk is.
    ///
    /// True when a scope holds it, and — inside a body that runs when it is
    /// called rather than where it is written — when the program binds it later
    /// than the walk has reached.
    fn name_is_bound(&self, name: &str) -> bool {
        self.lookup(name)
            || self.builtin_global(name)
            || (self.deferred_depth > 0 && self.bound_later(name))
    }

    /// Whether `name` is a builtin global that the program has not shadowed.
    ///
    /// A builtin is bound by definition — `stdlib::builtins` puts it in scope for
    /// every program — so a *method receiver* naming one is not an unknown
    /// variable, which is what `PI.times(..)` and SPEC.md's Properties example
    /// need and what the bare-name path already allowed.
    ///
    /// The shadowing test is what keeps this honest. A program may declare its
    /// own `constant PI`, and reading that name *before* the declaration is an
    /// error the language means: `edge_constant_used_before_declaration_is_an_error`
    /// pins it. So a builtin global only answers when nothing in the program has
    /// claimed the name, and a claimed one is left to the ordinary scope rules.
    fn builtin_global(&self, name: &str) -> bool {
        if !(stdlib::is_builtin(name) || stdlib::is_global(name)) {
            return false;
        }
        !self.shadows(name)
    }

    /// Whether this program declares a binding of its own called `name`.
    ///
    /// `LaterNames` is the set of every `constant` and every name an `import`
    /// brings in, collected before the walk begins — which is exactly "this
    /// program claims the name somewhere".
    fn shadows(&self, name: &str) -> bool {
        self.later.bound(name)
    }

    fn add_error(&mut self, msg: &str, span: Span) {
        self.errors.push((msg.to_string(), span));
    }

    /// Where an unknown name is reported: the position the parser recorded for
    /// the name, falling back to the statement that read it.
    ///
    /// The parser records a span for every name it reads, so the fallback is
    /// for the shapes where there is no name span to fall back from rather than
    /// for the common case — and it is what keeps a diagnostic from arriving
    /// with no position at all, which renders as a bare message.
    fn name_position(name: &Span, statement: &Span) -> Span {
        if name.is_known() {
            *name
        } else {
            *statement
        }
    }

    /// Reports a name the walk could not find, offering the one it most likely
    /// meant.
    ///
    /// The candidates are the names the walk can see — every scope's, plus every
    /// keyword — so the suggestion is drawn from what this program actually has,
    /// not from what the language might one day add. They are offered as one
    /// list, so the nearest of them wins rather than whichever group was asked
    /// first.
    fn add_unknown_variable(&mut self, name: &str, span: Span) {
        let mut candidates: Vec<String> = self.scopes.iter().flatten().cloned().collect();
        candidates.extend(
            crate::lexer::Lexer::keywords()
                .iter()
                .map(|word| (*word).to_string()),
        );
        candidates.sort();
        candidates.dedup();

        let message = format!(
            "Unknown variable '{}'{}",
            name,
            suggest::did_you_mean(name, candidates)
        );

        self.add_error(&message, span);
    }

    /// Whether the walk has stopped: the manifest conflict was found and
    /// reported, and nothing after it is worth walking.
    fn stopped(&self) -> bool {
        self.manifest_failed
    }

    /// Walks a list of statements, stopping at the manifest conflict.
    ///
    /// Every branch of the walk comes through here — the arms below hold their
    /// bodies in an `if`, a loop, a `try`, a function or a module, and each of
    /// them used to walk its body statement by statement without asking whether
    /// the walk was still going. An `import` inside any of those recorded the
    /// conflict and then let the rest of the body be walked anyway, so the names
    /// the failed import would have bound answered "unknown variable" from
    /// inside a function as readily as from the top level: the page of
    /// consequences this is meant to end, one scope deeper.
    fn analyze_body(&mut self, body: &[Stmt]) {
        let forward = self.forward_effectful_names(body);
        self.forward_effectful_callables.push(forward);
        for stmt in body {
            if self.stopped() {
                break;
            }
            self.analyze_statement(stmt);
        }
        self.forward_effectful_callables.pop();
    }

    /// Analyzes the body of a function, method or object, where a read is
    /// answered by the program as it is at the call rather than as it was where
    /// the body is written.
    ///
    /// A write inside a deferred body may never run, so the binding tokens it
    /// changes must not leak out and make a module or object spelling look
    /// permanently rebound merely because a function body mentioned it. The
    /// module alias, scope and token maps are restored for the same reason: a
    /// `module` or `import` inside the body must not leave an alias pointing at
    /// a popped scope. A module's privacy set is a property of the module file
    /// or declaration rather than of one binding's lifetime, so a module first
    /// imported or declared inside the body keeps its private members after
    /// the body, while an already-known module keeps the privacy boundary the
    /// outer program already recorded.
    fn analyze_deferred_body(&mut self, body: &[Stmt]) {
        let saved_tokens = self.binding_tokens.clone();
        let saved_privates = self.module_privates.clone();
        let saved_aliases = self.module_aliases.clone();
        let saved_alias_scopes = self.module_alias_scopes.clone();
        let saved_alias_tokens = self.module_alias_tokens.clone();
        self.deferred_depth += 1;
        self.analyze_body(body);
        self.deferred_depth -= 1;
        self.binding_tokens = saved_tokens;
        self.merge_module_privates(saved_privates);
        self.module_aliases = saved_aliases;
        self.module_alias_scopes = saved_alias_scopes;
        self.module_alias_tokens = saved_alias_tokens;
    }

    /// Restores the privacy table after a speculative body without losing a
    /// module boundary the body was the first to see.
    ///
    /// A saved entry wins for a module the outer walk already knew: a branch
    /// that re-declares `Calc` without its private helper must not erase the
    /// boundary the imported `Calc` file established. An entry the outer walk
    /// had never seen is kept when the body imports or declares that module,
    /// because its privacy belongs to the module, not to the branch-local
    /// binding that mentioned it.
    fn merge_module_privates(&mut self, saved: HashMap<String, Vec<String>>) {
        let mut merged = std::mem::take(&mut self.module_privates);
        for (name, privates) in saved {
            merged.insert(name, privates);
        }
        self.module_privates = merged;
    }

    /// Analyzes a function, method or function-literal body, which is its own
    /// loop and return context: a `break`/`skip` inside it does not belong to
    /// an enclosing parallel loop, and a `return` is its own rather than one
    /// that would leave a parallel callback.
    fn analyze_callable_body(&mut self, body: &[Stmt]) {
        let outer_loops = std::mem::take(&mut self.parallel_loops);
        self.callable_parallel_barriers
            .push(self.parallel_barriers.len());
        self.analyze_deferred_body(body);
        self.callable_parallel_barriers.pop();
        self.parallel_loops = outer_loops;
    }

    /// Declares `result` and analyzes a callable's `guarantees` clauses.
    ///
    /// Called after the body, because the VM evaluates the clauses in the frame
    /// the body just ran in: a postcondition may name a binding the body
    /// introduced, and the value the call answers with is in scope as `result`
    /// — the VM binds it there immediately before the clauses run, which is what
    /// makes `guarantees result is greater than 0` the canonical form.
    fn declare_guarantees(&mut self, guarantees: &[Expr], span: &Span) {
        if guarantees.is_empty() {
            return;
        }
        self.declare("result");
        for condition in guarantees {
            self.analyze_expr(condition, span);
        }
    }

    /// Analyzes a body that runs only on some path: an `if` or `unless` branch,
    /// a loop body, a `try`, `catch` or `finally`, or a `test`.
    ///
    /// A module declared in one of these may never run, so it must not be
    /// recorded as owning its name. The names it binds are left to the file an
    /// import would load instead. A reassignment of an outer spelling is only
    /// speculative for the same reason, so the surrounding binding tokens come
    /// back once the branch is analyzed. An import inside the branch still
    /// names the module it imports wherever the branch runs: its module alias
    /// and the privacy of the module it names survive the branch so a later
    /// dotted call is checked against the same module the VMs load, while a
    /// module already known keeps its outer privacy boundary.
    fn analyze_conditional_body(&mut self, body: &[Stmt]) {
        let saved_tokens = self.binding_tokens.clone();
        let saved_privates = self.module_privates.clone();
        let saved_alias_tokens = self.module_alias_tokens.clone();
        self.conditional_depth += 1;
        self.analyze_body(body);
        self.conditional_depth -= 1;
        self.binding_tokens = saved_tokens;
        self.merge_module_privates(saved_privates);
        self.restore_conditional_import_bindings(&saved_alias_tokens);
    }

    /// Re-applies the program-scope binding tokens of module aliases created
    /// or rebound inside a conditional body.
    ///
    /// The branch's speculative `set` writes have just been rolled back by
    /// restoring the outer binding-token snapshot. An `import` in a branch
    /// that runs binds its module and alias globally in both VMs, so its
    /// recorded token must still match the program-scope binding after that
    /// rollback; otherwise the alias looks shadowed and the private check is
    /// skipped for a module the runtime would refuse. Only aliases whose
    /// token changed during this body are re-applied: an alias already
    /// superseded by an outer rebinding before the branch must keep the
    /// outer binding's newer token instead of being restored to the stale
    /// import token.
    fn restore_conditional_import_bindings(&mut self, saved_alias_tokens: &HashMap<String, u64>) {
        let Some(&program_scope_id) = self.scope_ids.first() else {
            return;
        };
        let entries: Vec<(String, u64)> = self
            .module_aliases
            .keys()
            .filter(|name| self.module_alias_scopes.get(*name) == Some(&program_scope_id))
            .filter(|name| self.module_alias_tokens.get(*name) != saved_alias_tokens.get(*name))
            .filter_map(|name| {
                self.module_alias_tokens
                    .get(name)
                    .copied()
                    .map(|token| (name.clone(), token))
            })
            .collect();
        for (name, token) in entries {
            if let Some(scope) = self.scopes.first_mut() {
                scope.insert(name.clone());
            }
            if let Some(tokens) = self.binding_tokens.first_mut() {
                tokens.insert(name, token);
            }
        }
    }

    fn analyze_statement(&mut self, stmt: &Stmt) {
        // The one place the walk is stopped from, so that no branch can walk past
        // a conflict recorded inside another statement's body.
        if self.stopped() {
            return;
        }
        let span = stmt.span;
        match &stmt.statement {
            Statement::Say(expr) | Statement::Print(expr) => {
                self.analyze_expr(expr, &span);
            }
            Statement::Send { value, channel } => {
                self.analyze_expr(value, &span);
                self.analyze_expr(channel, &span);
                // Unlike `break`/`return`, a `send` is forbidden anywhere
                // lexically inside a parallel body, including inside a nested
                // callable declared there: the channel handle is shared state
                // that must not escape a worker.
                if !self.parallel_barriers.is_empty() {
                    self.add_error(
                        "parallel for each cannot send to a channel; keep the loop pure",
                        span,
                    );
                }
            }
            Statement::Set { name, value } => {
                self.analyze_expr(value, &span);
                self.refuse_last_value_target(name, span);
                if self.in_parallel_body() && self.parallel_escapes(name) {
                    self.add_error(
                        &format!(
                            "parallel for each cannot mutate outer variable '{}'; keep the loop pure or use parallel.reduce for an ordered reduction",
                            name
                        ),
                        span,
                    );
                    return;
                }
                let effectful_callable = self.declaration_is_effectful(span, name);
                self.declare_assigned(name);
                self.mark_effectful_callable(name, effectful_callable);
                let key = Self::stmt_key(span);
                if let Some((ty, annotation_span)) = self.binding_annotations.get(&key).cloned() {
                    self.check_value(name, &ty, annotation_span, value);
                    self.bind_variable_type(name, ty);
                } else if let Some(ty) = self.variable_type(name) {
                    self.check_value(name, &ty, span, value);
                }
            }
            Statement::SetMultiple { names, values } => {
                for value in values {
                    self.analyze_expr(value, &span);
                }
                // The multiple-assignment form carries no annotation of its
                // own, but a name it assigns may already have one from an
                // earlier annotated `set`. This write is that same variable
                // being written, so it is checked against the declared type
                // exactly as a single `set` is. Erasing the recorded type
                // instead would turn a contradiction into silent acceptance.
                for (name, value) in names.iter().zip(values) {
                    self.refuse_last_value_target(name, span);
                    if self.in_parallel_body() && self.parallel_escapes(name) {
                        self.add_error(
                            &format!(
                                "parallel for each cannot mutate outer variable '{}'; keep the loop pure or use parallel.reduce for an ordered reduction",
                                name
                            ),
                            span,
                        );
                        return;
                    }
                    let effectful_callable = self.declaration_is_effectful(span, name);
                    self.declare_assigned(name);
                    self.mark_effectful_callable(name, effectful_callable);
                    if let Some(ty) = self.variable_type(name) {
                        self.check_value(name, &ty, span, value);
                    } else {
                        self.bind_variable_type(name, TypeExpr::Anything);
                    }
                }
            }
            // A `constant` binds its name for every statement after it, exactly
            // as a `set` does — whether the name may be bound again is a runtime
            // question, because a function body and a module file can each
            // declare one without either being visible here.
            Statement::Constant { name, value } => {
                self.analyze_expr(value, &span);
                self.refuse_last_value_target(name, span);
                if self.in_parallel_body() && self.parallel_escapes(name) {
                    self.add_error(
                        &format!(
                            "parallel for each cannot mutate outer variable '{}'; keep the loop pure or use parallel.reduce for an ordered reduction",
                            name
                        ),
                        span,
                    );
                    return;
                }
                let effectful_callable = self.declaration_is_effectful(span, name);
                self.declare_constant(name);
                self.mark_effectful_callable(name, effectful_callable);
                let key = Self::stmt_key(span);
                if let Some((ty, annotation_span)) = self.constant_annotations.get(&key).cloned() {
                    self.check_value(name, &ty, annotation_span, value);
                    self.bind_constant_type(name, ty);
                } else if let Some(ty) = self.variable_type(name) {
                    self.check_value(name, &ty, span, value);
                }
            }
            Statement::SetProperty {
                object,
                property,
                value,
            } => {
                self.analyze_expr(value, &span);
                let shared_this = object == "this"
                    && self.current_object.is_some()
                    && self.parallel_escapes("this");
                if self.in_parallel_body() && (shared_this || self.parallel_escapes(object)) {
                    self.add_error(
                        &format!(
                            "parallel for each cannot mutate shared object '{}'; keep the loop pure",
                            object
                        ),
                        span,
                    );
                    return;
                }
                // A method mutates its own fields as `set this.x to …`, so
                // `this` names the object whose body the walk is inside rather
                // than an object called `this`. Resolving it here is what puts
                // an in-method write through the same field check an external
                // `set Object.x` gets.
                let resolved = if object == "this" {
                    self.current_object.clone()
                } else {
                    Some(object.clone())
                };
                // Property access is valid if object exists
                if let Some(ty) = resolved
                    .as_deref()
                    .and_then(|object| self.resolve_field_type(object, property))
                {
                    self.check_value(property, &ty, span, value);
                }
            }
            Statement::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.analyze_expr(condition, &span);
                self.push_scope();
                self.analyze_conditional_body(then_branch);
                self.pop_scope();
                if self.stopped() {
                    return;
                }
                self.push_scope();
                self.analyze_conditional_body(else_branch);
                self.pop_scope();
            }
            Statement::Unless { condition, body } => {
                self.analyze_expr(condition, &span);
                self.push_scope();
                self.analyze_conditional_body(body);
                self.pop_scope();
            }
            // A `when` reads its value in the enclosing scope and runs one arm
            // in a scope of its own, where the names the pattern binds are
            // declared. The guard is read in that same scope — it may test the
            // names the pattern bound — and so is the arm body. Neither the
            // guard nor the body can see another arm's bindings, and nothing a
            // pattern binds outlives the statement.
            Statement::When {
                value,
                arms,
                otherwise,
            } => {
                self.analyze_expr(value, &span);
                for arm in arms {
                    self.push_scope();
                    for name in arm.pattern.binding_names() {
                        self.refuse_last_value_target(name, span);
                        self.declare(name);
                    }
                    if let Some(guard) = &arm.guard {
                        self.analyze_expr(guard, &span);
                    }
                    self.analyze_conditional_body(&arm.body);
                    self.pop_scope();
                    if self.stopped() {
                        return;
                    }
                }
                if let Some(body) = otherwise {
                    self.push_scope();
                    self.analyze_conditional_body(body);
                    self.pop_scope();
                }
            }
            Statement::Using {
                resource,
                name,
                body,
            } => {
                // The resource is read in the enclosing scope; the name is
                // bound only for the body and shadowing an enclosing name is
                // the block's own binding, as it is in every other block form.
                self.analyze_expr(resource, &span);
                self.refuse_last_value_target(name, span);
                self.push_scope();
                self.declare(name);
                self.analyze_conditional_body(body);
                self.pop_scope();
            }
            Statement::ForEach {
                variable,
                iterable,
                body,
            } => {
                self.analyze_expr(iterable, &span);
                self.refuse_last_value_target(variable, span);
                self.push_scope();
                self.declare(variable);
                self.parallel_loops.push(false);
                self.analyze_conditional_body(body);
                self.parallel_loops.pop();
                self.pop_scope();
            }
            Statement::ParallelForEach {
                variable,
                iterable,
                body,
            } => {
                self.analyze_expr(iterable, &span);
                self.refuse_last_value_target(variable, span);
                let barrier = self.scopes.len();
                self.parallel_barriers.push(barrier);
                self.push_scope();
                self.declare(variable);
                self.return_stack.push(None);
                self.parallel_loops.push(true);
                self.analyze_conditional_body(body);
                self.parallel_loops.pop();
                self.return_stack.pop();
                self.pop_scope();
                self.parallel_barriers.pop();
            }
            Statement::ForRange {
                variable,
                start,
                end,
                step,
                body,
            } => {
                self.analyze_expr(start, &span);
                self.analyze_expr(end, &span);
                if let Some(s) = step {
                    self.analyze_expr(s, &span);
                }
                self.refuse_last_value_target(variable, span);
                self.push_scope();
                self.declare(variable);
                self.parallel_loops.push(false);
                self.analyze_conditional_body(body);
                self.parallel_loops.pop();
                self.pop_scope();
            }
            Statement::Repeat { count, body } => {
                self.analyze_expr(count, &span);
                self.push_scope();
                self.parallel_loops.push(false);
                self.analyze_conditional_body(body);
                self.parallel_loops.pop();
                self.pop_scope();
            }
            Statement::While { condition, body } => {
                self.analyze_expr(condition, &span);
                self.push_scope();
                self.parallel_loops.push(false);
                self.analyze_conditional_body(body);
                self.parallel_loops.pop();
                self.pop_scope();
            }
            Statement::RepeatUntil {
                body, condition, ..
            } => {
                // The body runs before the condition is read, so it is walked
                // first. A name the body binds is therefore a name the condition
                // may read — the write lands in the program's own scope, which
                // outlives this body, and both VMs read the condition after the
                // body has run. Walking the condition first reported
                // `repeat / set t to 1 / until t is 1` as an unknown variable,
                // refusing a program the language runs on both engines.
                self.push_scope();
                self.parallel_loops.push(false);
                self.analyze_conditional_body(body);
                self.parallel_loops.pop();
                self.pop_scope();
                if self.stopped() {
                    return;
                }
                self.analyze_expr(condition, &span);
            }
            Statement::Break | Statement::Skip => {
                if self.parallel_loops.last().copied() == Some(true) {
                    let keyword = if matches!(&stmt.statement, Statement::Break) {
                        "break"
                    } else {
                        "skip"
                    };
                    self.add_error(
                        &format!("'{keyword}' is not allowed inside a 'parallel for each' body"),
                        span,
                    );
                }
            }
            Statement::Return(expr) | Statement::GiveBack(expr) => {
                let parallel_body = self.in_parallel_body();
                if parallel_body {
                    let keyword = if matches!(&stmt.statement, Statement::Return(_)) {
                        "return"
                    } else {
                        "give back"
                    };
                    self.add_error(
                        &format!("'{keyword}' is not allowed inside a 'parallel for each' body"),
                        span,
                    );
                }
                if let Some(e) = expr {
                    self.analyze_expr(e, &span);
                }
                if let Some(Some((function, declared, annotation_span))) =
                    self.return_stack.last().cloned()
                {
                    // A bare `give back`/`return` gives back `nothing`, which
                    // is a value the annotation can be checked against.
                    // Leaving the `None` arm unchecked accepted a function
                    // declared to give back a number that actually gives back
                    // nothing.
                    let actual = expr
                        .as_ref()
                        .map(|e| self.infer_type(e))
                        .unwrap_or(TypeExpr::Nothing);
                    if !actual.admits(&declared) {
                        self.add_error(
                            &format!(
                                "'{}' is declared to give back {}, but this returns {}",
                                function,
                                declared.describe(),
                                actual.describe()
                            ),
                            annotation_span,
                        );
                    }
                }
            }
            Statement::Function {
                name,
                type_params,
                params,
                body,
                needs,
                guarantees,
                ..
            }
            | Statement::AsyncFunction {
                name,
                type_params,
                params,
                body,
                needs,
                guarantees,
                ..
            } => {
                self.refuse_last_value_target(name, span);
                let effectful_callable = self.declaration_is_effectful(span, name);
                self.declare(name);
                self.mark_effectful_callable(name, effectful_callable);
                self.functions.insert(name.clone(), params.clone());
                let mut signature = self.declared_signature(span, params);
                signature.type_params = type_params.clone();
                if let Some(scope) = self.function_signatures.last_mut() {
                    scope.insert(name.clone(), signature.clone());
                }
                if matches!(&stmt.statement, Statement::AsyncFunction { .. })
                    && (!needs.is_empty() || !guarantees.is_empty())
                {
                    self.add_error(crate::fiber::ASYNC_CONTRACTS_UNSUPPORTED, span);
                    return;
                }
                self.push_scope();
                for (index, param) in params.iter().enumerate() {
                    self.refuse_last_value_target(param, span);
                    self.declare(param);
                    if let Some(Some((ty, _))) = signature.params.get(index) {
                        if let Some(scope) = self.typed_scopes.last_mut() {
                            scope.insert(param.clone(), ty.clone());
                        }
                    }
                }
                // The preconditions read only what is in scope before the body
                // runs, so they are analyzed here.
                for condition in needs.iter() {
                    self.analyze_expr(condition, &span);
                }
                // Every callable body pushes an entry: the annotated return
                // when the declaration has one, `None` otherwise. The `None`
                // entry is the barrier that keeps a nested unannotated body's
                // `give back` from being checked against an enclosing
                // declaration's return type.
                let return_entry = signature
                    .returns
                    .clone()
                    .map(|(ty, annotation_span)| (name.clone(), ty, annotation_span));
                self.return_stack.push(return_entry);
                self.analyze_callable_body(body);
                // The postconditions are analyzed *after* the body, because the
                // VM evaluates them in the frame the body just ran in: a clause
                // may name a binding the body introduced, and the value the
                // call answers with is in scope as `result`. Analyzing them
                // first refused `set y to x + 1` … `guarantees y > 0` with
                // `Unknown variable 'y'` while the interpreter would have
                // evaluated it happily.
                self.declare_guarantees(guarantees, &span);
                self.return_stack.pop();
                self.pop_scope();
            }
            Statement::Method {
                name,
                type_params,
                params,
                body,
                needs,
                guarantees,
                ..
            } => {
                self.refuse_last_value_target(name, span);
                let mut signature = self.declared_signature(span, params);
                signature.type_params = type_params.clone();
                if let Some(object) = self.current_object.clone() {
                    self.method_signatures
                        .entry(object)
                        .or_default()
                        .insert(name.clone(), signature.clone());
                }
                self.push_scope();
                self.declare("this");
                for (index, param) in params.iter().enumerate() {
                    self.refuse_last_value_target(param, span);
                    self.declare(param);
                    if let Some(Some((ty, _))) = signature.params.get(index) {
                        if let Some(scope) = self.typed_scopes.last_mut() {
                            scope.insert(param.clone(), ty.clone());
                        }
                    }
                }
                // The preconditions read only what is in scope before the body
                // runs, so they are analyzed here.
                for condition in needs.iter() {
                    self.analyze_expr(condition, &span);
                }
                // The same barrier as a function: an unannotated method body
                // pushes `None` so a nested unannotated callable is not checked
                // against an enclosing method's declared return type.
                let return_entry = signature
                    .returns
                    .clone()
                    .map(|(ty, annotation_span)| (name.clone(), ty, annotation_span));
                self.return_stack.push(return_entry);
                self.analyze_callable_body(body);
                // The postconditions see the body's bindings and `result`, for
                // the same reason a function's do.
                self.declare_guarantees(guarantees, &span);
                self.return_stack.pop();
                self.pop_scope();
            }
            Statement::Has { name, default } => {
                self.refuse_last_value_target(name, span);
                if let Some(expr) = default {
                    self.analyze_expr(expr, &span);
                }
                let key = Self::stmt_key(span);
                let annotation = self.field_annotations.get(&key).cloned();
                if let Some((ty, annotation_span)) = annotation.as_ref() {
                    if let Some(expr) = default {
                        self.check_value(name, ty, *annotation_span, expr);
                    }
                }
                if let Some(object) = self.current_object.clone() {
                    let ty = annotation.map(|(ty, _)| ty).unwrap_or(TypeExpr::Anything);
                    self.field_types
                        .entry(object)
                        .or_default()
                        .insert(name.clone(), ty);
                }
            }
            Statement::Object {
                name,
                type_params,
                extends,
                body,
                ..
            } => {
                self.refuse_last_value_target(name, span);
                let name_token = self.declare_binding(name);
                if !type_params.is_empty() {
                    self.generic_objects
                        .insert(name.clone(), type_params.clone());
                }
                self.object_parents.insert(name.clone(), extends.clone());
                self.object_scopes
                    .insert(name.clone(), self.current_scope_id());
                self.object_tokens.insert(name.clone(), name_token);
                if let Some(parent) = extends {
                    if !self.lookup(parent) {
                        self.add_error(&format!("Unknown parent object '{}'", parent), span);
                    }
                }
                self.push_scope();
                self.declare("this");
                let previous_object = self.current_object.replace(name.clone());
                self.analyze_deferred_body(body);
                self.current_object = previous_object;
                self.pop_scope();
            }
            Statement::Try {
                body,
                catch_var,
                catch_body,
                finally_body,
                ..
            } => {
                self.analyze_conditional_body(body);
                if self.stopped() {
                    return;
                }
                if let Some(var) = catch_var {
                    self.refuse_last_value_target(var, span);
                    self.push_scope();
                    self.declare(var);
                    self.analyze_conditional_body(catch_body);
                    self.pop_scope();
                }
                if self.stopped() {
                    return;
                }
                self.analyze_conditional_body(finally_body);
            }
            Statement::Import(items) => {
                // An import binds the module's names into the program it runs
                // in, so it declares them into the scope it is written in, as
                // any other declaration does: a read after the import is an
                // ordinary lookup, and a read before it is the unknown variable
                // any other name read too early gives. A module's names are only
                // known by reading its file, so they are parsed here — a module
                // that cannot be found or parsed binds nothing and is still
                // reported by the loader, at runtime, where it belongs.
                //
                // A manifest that cannot be resolved is the exception. It is
                // about the program rather than about one module, so every name
                // the import would have bound is missing and every read of one of
                // them answers "unknown variable" — a message about a variable,
                // for a program whose real problem is that its pins conflict.
                // The conflict is what the user has to be shown, and it is named
                // here rather than left to a read that may never happen.
                //
                // Which version each module is pinned to was read once, when the
                // analysis started (`Analyzer::analyze`), so this arm asks for the
                // names of the version this program pinned rather than resolving
                // the manifest again per import.
                if let Some(failure) = self.pins.failure() {
                    self.add_error(&failure, span);
                    self.manifest_failed = true;
                    return;
                }
                for item in items {
                    // `Ok` by now: the arm above returned on the one failure this
                    // can produce, and a manifest that resolves has an answer for
                    // every module or a reason it does not. `None` is what a
                    // module nothing pins looks like, and an import of it falls
                    // through to the three search paths as it always did.
                    let pinned = self
                        .pins
                        .module(&item.name)
                        .expect("the manifest failure was reported above");
                    // A module the program has already declared owns its name:
                    // the import uses that declaration and never reads a
                    // same-named file, so the file's `set`/`constant` names are
                    // not names this program binds. Both VMs make the same
                    // choice when they run.
                    if !self.declared_modules.contains(&item.name) {
                        if let Some(refusal) = crate::interpreter::module_read_refusal(
                            &self.root,
                            pinned.as_deref(),
                            &item.name,
                            span,
                        ) {
                            self.refusal = Some(refusal);
                            return;
                        }
                        for name in crate::interpreter::module_bound_names(
                            &self.root,
                            pinned.as_deref(),
                            &item.name,
                            span,
                        ) {
                            let _ = self.declare_import_binding(&name);
                        }
                        let imported_effectful: Vec<String> = self
                            .parallel_effects
                            .modules
                            .get(&item.name)
                            .map(|effects| {
                                effects
                                    .flat_callables
                                    .iter()
                                    .filter_map(|(name, effectful)| {
                                        effectful.then_some(name.clone())
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        for name in imported_effectful {
                            self.mark_effectful_callable(&name, true);
                        }
                        self.module_privates.insert(
                            item.name.clone(),
                            crate::interpreter::module_private_names_in(
                                &self.root,
                                pinned.as_deref(),
                                &item.name,
                                span,
                            ),
                        );
                    }
                    // The module's own name and the alias both name it as a
                    // receiver, so both resolve to it for the private check.
                    // Each record carries the token of the binding that owns
                    // the spelling, so a later same-scope binding supersedes
                    // the module rather than keeping the old ownership.
                    // Both the name the import gives the module and the alias
                    // it may give it under are names of the program: an
                    // import's own name is readable (`import json as J` leaves
                    // `json.parse` working), so both are declared.
                    self.refuse_last_value_target(&item.name, span);
                    let (scope_id, name_token) = self.declare_import_binding(&item.name);
                    self.module_aliases
                        .insert(item.name.clone(), item.name.clone());
                    self.module_alias_scopes.insert(item.name.clone(), scope_id);
                    self.module_alias_tokens
                        .insert(item.name.clone(), name_token);
                    if let Some(alias) = &item.alias {
                        self.refuse_last_value_target(alias, span);
                        let (alias_scope_id, alias_token) = self.declare_import_binding(alias);
                        self.module_aliases.insert(alias.clone(), item.name.clone());
                        self.module_alias_scopes
                            .insert(alias.clone(), alias_scope_id);
                        self.module_alias_tokens.insert(alias.clone(), alias_token);
                    }
                    if !self.declared_modules.contains(&item.name)
                        && (stdlib::is_module(&item.name)
                            || self.parallel_effects.modules.contains_key(&item.name))
                    {
                        let module = item.name.clone();
                        self.record_import_alias(&module, &module);
                        if let Some(alias) = &item.alias {
                            self.record_import_alias(alias, &module);
                        }
                    }
                }
            }
            // A module declaration is a boundary: its body is analyzed in a
            // scope of its own, so a `set` inside a module is not a name the
            // importing program reads, and an `export` publishes a name rather
            // than declaring one here.
            Statement::Module { name, body } => {
                self.refuse_last_value_target(name, span);
                let (declaration_scope, name_token) = self.declare_import_binding(name);
                // A declaration only owns its name when it definitely runs. A
                // declaration inside a conditional or deferred body may be
                // skipped, and then an import loads the same-named file after
                // all, so its names must stay bound here as a safe superset.
                if self.deferred_depth == 0 && self.conditional_depth == 0 {
                    self.declared_modules.insert(name.clone());
                }
                self.module_privates
                    .insert(name.clone(), crate::parser::module_private_names(body));
                // A conditional declaration may never run, so it must not
                // overwrite an enclosing module or import alias that already
                // owns this spelling. That metadata would otherwise point at a
                // branch scope id that is popped right after the branch, making
                // every later same-named dotted call look shadowed and skip the
                // private-member check. A name the branch introduces is bound
                // in the scope that owns it (the program scope for a
                // conditional branch) so the alias scope id remains live after
                // the branch pops. Deferred declarations are already restored
                // by `analyze_deferred_body` after the body.
                let speculatively_shadows =
                    self.conditional_depth > 0 && self.module_aliases.contains_key(name);
                if !speculatively_shadows {
                    self.module_aliases.insert(name.clone(), name.clone());
                    self.module_alias_scopes
                        .insert(name.clone(), declaration_scope);
                    self.module_alias_tokens.insert(name.clone(), name_token);
                }
                self.push_scope();
                self.analyze_body(body);
                self.pop_scope();
            }
            Statement::Enum {
                name,
                type_params,
                variants,
            } => {
                self.refuse_last_value_target(name, span);
                let name_token = self.declare_binding(name);
                if !type_params.is_empty() {
                    self.generic_enums.insert(name.clone(), type_params.clone());
                }
                self.object_parents.insert(name.clone(), None);
                self.object_scopes
                    .insert(name.clone(), self.current_scope_id());
                self.object_tokens.insert(name.clone(), name_token);
                let body = crate::runtime::enum_object_body(variants, span);
                self.push_scope();
                self.declare("this");
                let previous_object = self.current_object.replace(name.clone());
                self.analyze_deferred_body(&body);
                self.current_object = previous_object;
                self.pop_scope();
                // A variant's payload types are the enum's declared variant
                // types, carried by substitution when the enum is instantiated:
                // `Option<number>.Some("text")` reports that `'T'` was
                // instantiated as number. The lowered constructor methods carry
                // no annotations of their own, so record the signatures here.
                let variants_map = self.method_signatures.entry(name.clone()).or_default();
                for variant in variants {
                    let params = variant
                        .payload
                        .iter()
                        .map(|ty| Some((ty.clone(), span)))
                        .collect();
                    variants_map.insert(
                        variant.name.clone(),
                        TypeSignature {
                            params,
                            returns: None,
                            type_params: Vec::new(),
                        },
                    );
                }
            }
            Statement::Export { .. } => {}
            Statement::Expr(expr) => {
                self.analyze_expr(expr, &span);
            }
            Statement::Test { body, .. } => {
                self.analyze_conditional_body(body);
            }
        }
    }

    /// The object a method receiver statically names, if the analyzer can tell.
    ///
    /// Only a receiver that is the object itself — `Box.add(..)`,
    /// `Box<number>.add(..)`, or `this` in a method body — names an object. A
    /// list, a record, a module, a variable holding an instance, or any other
    /// expression has no statically named object receiver at the call site; the
    /// gradual rule is silence rather than checking it against some unrelated
    /// object's declaration. Explicit method type arguments need this named
    /// receiver (a method on an object instance is called through its declaring
    /// type, e.g. `Box<number>.convert<text>(..)`) because the runtime resolves
    /// a dotted method call against the receiver's type name, not against the
    /// value a variable holds.
    fn receiver_object(&self, receiver: &Expr) -> Option<String> {
        match receiver {
            Expr::Variable(name, _) if name == "this" => self.current_object.clone(),
            Expr::Variable(name, _) if self.object_parents.contains_key(name) => {
                if self.object_name_is_shadowed(name) {
                    None
                } else {
                    Some(name.clone())
                }
            }
            Expr::TypeApplication { base, .. } => match base.as_ref() {
                Expr::Variable(name, _) if self.object_parents.contains_key(name) => {
                    if self.object_name_is_shadowed(name) {
                        None
                    } else {
                        Some(name.clone())
                    }
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether a binding nearer than the one recorded for `name` owns the
    /// spelling.
    ///
    /// A parameter, loop binder, `catch` binder, local or same-scope
    /// reassignment of that spelling is the current binding's value rather
    /// than the object or module it shadows. The recorded scope id must still
    /// be on the scope stack and its binding token must still be the spelling's
    /// current token; a scope that has been popped resolves to nothing at all.
    fn binding_is_shadowed(&self, name: &str, bound_at: usize, token: u64) -> bool {
        let Some(bound_index) = self
            .scope_ids
            .iter()
            .rposition(|scope_id| *scope_id == bound_at)
        else {
            return true;
        };
        if bound_index >= self.scopes.len() || bound_index >= self.binding_tokens.len() {
            return true;
        }
        if !self.scopes[bound_index].contains(name) {
            return true;
        }
        if self.binding_tokens[bound_index].get(name).copied() != Some(token) {
            return true;
        }
        self.scopes
            .iter()
            .skip(bound_index + 1)
            .any(|scope| scope.contains(name))
    }

    /// Whether a binding nearer than the object declaration spells `name`.
    ///
    /// An object is declared at a known scope. A scope inside that one holding
    /// the same name is a parameter, a loop binder, a `catch` binder or
    /// another declaration that shadows it, and a later same-scope declaration
    /// or assignment replaces its binding token, so a receiver of that spelling
    /// is that binding's value rather than the object.
    fn object_name_is_shadowed(&self, name: &str) -> bool {
        let Some(&declared_at) = self.object_scopes.get(name) else {
            return false;
        };
        let Some(&token) = self.object_tokens.get(name) else {
            return true;
        };
        self.binding_is_shadowed(name, declared_at, token)
    }

    /// Whether a binding nearer than the import or declaration spells `name`.
    ///
    /// The module half of [`Self::object_name_is_shadowed`]: a parameter, loop
    /// binder, `catch` binder, local or same-scope rebinding of that spelling
    /// is that binding's value, so the private check must not treat the
    /// receiver as the module it shadows.
    fn module_name_is_shadowed(&self, name: &str) -> bool {
        let Some(&bound_at) = self.module_alias_scopes.get(name) else {
            return false;
        };
        let Some(&token) = self.module_alias_tokens.get(name) else {
            return true;
        };
        self.binding_is_shadowed(name, bound_at, token)
    }

    /// The declared type of a field on `object`, walking the `extends` chain
    /// exactly as the runtime resolves an inherited field.
    ///
    /// A child that declares the same field itself — annotated or not — stops
    /// the walk, because the child's declaration shadows the parent's.
    fn resolve_field_type(&self, object: &str, field: &str) -> Option<TypeExpr> {
        let mut seen = HashSet::new();
        let mut current = Some(object.to_string());
        while let Some(name) = current {
            if !seen.insert(name.clone()) {
                break;
            }
            if let Some(fields) = self.field_types.get(&name) {
                if let Some(ty) = fields.get(field) {
                    return Some(ty.clone());
                }
            }
            current = self.object_parents.get(&name).and_then(|p| p.clone());
        }
        None
    }

    /// The declared signature of `method` reachable from `object`, walking the
    /// `extends` chain. A method the object itself declares shadows the
    /// parent's of the same name.
    fn resolve_method_signature(&self, object: &str, method: &str) -> Option<TypeSignature> {
        let mut seen = HashSet::new();
        let mut current = Some(object.to_string());
        while let Some(name) = current {
            if !seen.insert(name.clone()) {
                break;
            }
            if let Some(methods) = self.method_signatures.get(&name) {
                if let Some(signature) = methods.get(method) {
                    return Some(signature.clone());
                }
            }
            current = self.object_parents.get(&name).and_then(|p| p.clone());
        }
        None
    }

    /// Refuses a dotted access to a private member of the module `receiver`
    /// names, unless a nearer or later binding owns that spelling.
    fn check_module_private_member(&mut self, receiver: &str, member: &str, span: &Span) {
        if self.module_name_is_shadowed(receiver) {
            return;
        }
        let module = self
            .module_aliases
            .get(receiver)
            .cloned()
            .unwrap_or_else(|| receiver.to_string());
        let is_private = self
            .module_privates
            .get(&module)
            .is_some_and(|private| private.iter().any(|name| name == member));
        if is_private {
            self.add_error(
                &format!("Module '{module}' member '{member}' is private"),
                *span,
            );
        }
    }

    fn analyze_expr(&mut self, expr: &Expr, span: &Span) {
        match expr {
            Expr::Number(_) | Expr::Text(_) | Expr::YesNo(_) | Expr::Nothing => {}
            // The name's own span, so `Unknown variable 'nosuchvar'` is reported
            // under `nosuchvar` and not under the `say` that read it. The
            // statement's span is the fallback for a name the parser could not
            // place, so a failure is never left without a position.
            Expr::Variable(name, name_span) => {
                if !self.name_is_bound(name) {
                    self.add_unknown_variable(name, Self::name_position(name_span, span));
                }
                // Reading or aliasing a callable is not a call: only an actual
                // invocation (or passing it as a parallel callback) is refused.
            }
            Expr::Binary { op, left, right } => {
                self.check_binary_op(op, left, right);
                self.analyze_expr(left, span);
                self.analyze_expr(right, span);
            }
            Expr::Unary { op: _, expr } => {
                self.analyze_expr(expr, span);
            }
            Expr::TypeApplication { base, type_args } => {
                self.analyze_expr(base, span);
                if let Expr::Variable(name, _) = &**base {
                    let kind = if self.generic_enums.contains_key(name) {
                        "enum"
                    } else {
                        "object"
                    };
                    let params = self
                        .generic_objects
                        .get(name)
                        .or_else(|| self.generic_enums.get(name))
                        .cloned();
                    if let Some(params) = params {
                        self.check_type_args_arity(kind, name, &params, type_args, *span);
                    } else if !type_args.is_empty() && self.object_parents.contains_key(name) {
                        self.check_type_args_arity(kind, name, &[], type_args, *span);
                    }
                }
            }
            Expr::Call {
                name,
                args,
                type_args,
            } => {
                for arg in args {
                    self.analyze_expr(arg, span);
                    self.refuse_effectful_callable_argument(arg, span);
                }
                let effectful = self.refers_to_effectful_callable(name)
                    || (!self.lookup(name)
                        && self.function_signature(name).is_none()
                        && !self.functions.contains_key(name)
                        && stdlib::is_effectful(name));
                if !self.parallel_barriers.is_empty() && effectful {
                    self.refuse_known_parallel_effect(name, *span);
                }
                // Function existence is checked at runtime for builtins
                if let Some(signature) = self.function_signature(name) {
                    self.check_call_signature("function", name, &signature, type_args, args, *span);
                }
            }
            Expr::Property { object, property } => {
                self.analyze_expr(object, span);
                if let Expr::Variable(receiver_name, _) = &**object {
                    self.check_module_private_member(receiver_name, property, span);
                }
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
                type_args: method_type_args,
            } => {
                let module_target = match &**receiver {
                    // A bare receiver may be a module rather than a variable —
                    // `json.parse` is a module function — so it is an unknown
                    // variable only when it is neither in scope nor a module.
                    // The analyzer has no stdlib profile: a profile that omits
                    // a module is refused at runtime with the profile message.
                    Expr::Variable(name, name_span) => {
                        if !self.name_is_bound(name)
                            && !stdlib::profile_binds_module(stdlib::StdlibProfile::Full, name)
                        {
                            self.add_unknown_variable(name, Self::name_position(name_span, span));
                        }
                        self.stdlib_module_of(name)
                    }
                    other => {
                        self.analyze_expr(other, span);
                        None
                    }
                };
                if let Some(module) = module_target {
                    self.refuse_parallel_effect(&format!("{module}.{method}"), *span);
                }
                let parallel_collection = matches!(method.as_str(), "map" | "reduce" | "for_each")
                    && matches!(
                        &**receiver,
                        Expr::Variable(name, _)
                            if self.stdlib_module_of(name).as_deref() == Some("parallel")
                    );
                for (index, arg) in args.iter().enumerate() {
                    if parallel_collection && index == 1 {
                        // The callback passed to `parallel.map` / `for_each` /
                        // `reduce` runs in a collection worker and may be
                        // replayed at the ordered merge, so it follows the same
                        // purity rule as a `parallel for each` body.
                        let barrier = self.scopes.len();
                        self.parallel_barriers.push(barrier);
                        self.analyze_expr(arg, span);
                        self.refuse_effectful_callable_argument(arg, span);
                        self.parallel_barriers.pop();
                    } else {
                        self.analyze_expr(arg, span);
                        self.refuse_effectful_callable_argument(arg, span);
                    }
                }
                // A member a module marked `private` is the module's own: a
                // dotted call to it is refused here, naming the boundary,
                // rather than left for a VM to report the member as missing.
                // A module's own body reaches the declaration by its bare
                // name; a dotted call never resolves it, there or in a nested
                // module body, on either VM. A receiver a nearer scope binds
                // is that binding's value rather than the module, so it is
                // not checked against the module's privates.
                if let Expr::Variable(receiver_name, _) = &**receiver {
                    self.check_module_private_member(receiver_name, method, span);
                }
                if let Some(object) = self.receiver_object(receiver) {
                    if !self.parallel_barriers.is_empty()
                        && self.parallel_effects.method_is_effectful(&object, method)
                    {
                        self.refuse_known_parallel_effect(&format!("{object}.{method}"), *span);
                    }
                    if let Some(signature) = self.resolve_method_signature(&object, method) {
                        let mut subst = HashMap::new();
                        if let Some(type_args) = receiver_type_application_args(receiver) {
                            if let Some(params) = self
                                .generic_objects
                                .get(&object)
                                .or_else(|| self.generic_enums.get(&object))
                                .cloned()
                            {
                                if type_args.len() == params.len() {
                                    for (param, argument) in params.iter().zip(type_args) {
                                        subst.insert(param.clone(), argument.clone());
                                    }
                                }
                            }
                        }
                        if !method_type_args.is_empty()
                            && self.check_type_args_arity(
                                "method",
                                method,
                                &signature.type_params,
                                method_type_args,
                                *span,
                            )
                        {
                            for (param, argument) in
                                signature.type_params.iter().zip(method_type_args)
                            {
                                subst.insert(param.clone(), argument.clone());
                            }
                        }
                        let is_generic_declaration = !signature.type_params.is_empty()
                            || self.generic_objects.contains_key(&object)
                            || self.generic_enums.contains_key(&object);
                        if subst.is_empty() {
                            if !is_generic_declaration
                                || self.check_generic_value_arity(method, &signature, args, *span)
                            {
                                self.check_arguments(method, &signature, args);
                            }
                        } else {
                            self.check_generic_arguments(method, &signature, &subst, *span, args);
                        }
                    } else if !method_type_args.is_empty() {
                        self.add_error(
                            &format!(
                                "Object '{object}' declares no method '{method}' to instantiate with explicit type arguments"
                            ),
                            *span,
                        );
                    }
                } else if !method_type_args.is_empty() {
                    // Explicit method type arguments need the declaring type
                    // to resolve the method signature and its type parameters.
                    // A literal object or type application names it; a variable
                    // holding an instance or a chained expression does not, so
                    // the diagnostic names the actual restriction — call the
                    // method on its declaring type — rather than pretending the
                    // receiver has no declared type at all.
                    self.add_error(
                        &format!(
                            "Cannot verify explicit type arguments for method '{method}' because the receiver does not statically name its declaring type; call the method on its declaring type"
                        ),
                        *span,
                    );
                }
            }
            Expr::Index { object, index } => {
                self.analyze_expr(object, span);
                self.analyze_expr(index, span);
            }
            Expr::InterpolatedText(parts) => {
                for part in parts {
                    self.analyze_expr(part, span);
                }
            }
            Expr::List(items) => {
                for item in items {
                    self.analyze_expr(item, span);
                }
            }
            Expr::Record(fields) => {
                for (_, value) in fields {
                    self.analyze_expr(value, span);
                }
            }
            // A literal's body is checked in a scope of its own, so a name it
            // assigns or reads is accounted for there rather than in the
            // enclosing statement's scope.
            Expr::FunctionLiteral { params, body } => {
                self.push_scope();
                for param in params {
                    self.refuse_last_value_target(param, *span);
                    self.declare(param);
                }
                // A literal cannot carry a return annotation, so its body is a
                // barrier: a `give back` inside it is the literal's own and is
                // not checked against an enclosing annotated declaration.
                self.return_stack.push(None);
                self.analyze_callable_body(body);
                self.return_stack.pop();
                self.pop_scope();
            }
            Expr::MightFail(inner) => self.analyze_expr(inner, span),
            Expr::Spawn { call, .. } => self.analyze_expr(call, span),
            Expr::Await { task } => self.analyze_expr(task, span),
            Expr::ChannelCreate { capacity } => {
                if let Some(capacity) = capacity {
                    self.analyze_expr(capacity, span);
                }
            }
            Expr::ChannelReceive { channel } => {
                self.analyze_expr(channel, span);
            }
            Expr::Expect { actual, expected } => {
                self.analyze_expr(actual, span);
                self.analyze_expr(expected, span);
            }
        }
    }

    /// Refuses an effectful callable passed as an argument inside a parallel
    /// barrier, where an ordinary higher-order helper could otherwise invoke
    /// it. A tracked pure local alias resolves through its own scope and is
    /// still allowed.
    fn refuse_effectful_callable_argument(&mut self, arg: &Expr, span: &Span) {
        if let Expr::Variable(name, _) = arg {
            if self.refers_to_effectful_callable(name) {
                self.refuse_known_parallel_effect(name, *span);
            }
        }
    }

    fn check_binary_op(&mut self, op: &BinaryOp, _left: &Expr, _right: &Expr) {
        match op {
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => {
                // Arithmetic operations require numbers
            }
            BinaryOp::Equal
            | BinaryOp::NotEqual
            | BinaryOp::Less
            | BinaryOp::LessEqual
            | BinaryOp::Greater
            | BinaryOp::GreaterEqual => {
                // Comparison operations
            }
            BinaryOp::And | BinaryOp::Or => {
                // Logical operations
            }
            BinaryOp::In => {
                // Membership test
            }
        }
    }
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new()
    }
}

/// The names a program binds in a declaration the walk may not have reached
/// when it reads one of them.
///
/// Collected over the whole program before the walk, and read by
/// [`Analyzer::bound_later`], which consults it only inside a body that runs
/// later. The walk covers every body at every depth: a `constant` or an
/// `import` inside a loop, an `if`, a function or a `try` binds the same
/// program-level name every time that runs, so one of them anywhere counts.
#[derive(Default)]
struct LaterNames {
    /// Every name a `constant` declares.
    constants: HashSet<String>,
    /// Every name an `import` brings in, read out of the module files.
    imported: HashSet<String>,
    /// Every name bound by a `set`, `set ... to ...`, `constant` or `import`
    /// outside any `parallel for each` body. A parallel-body assignment to one
    /// of these is refused even when the declaration is written later in the
    /// program and is not in a visible scope yet.
    declared_outside_parallel: HashSet<String>,
}

impl LaterNames {
    fn bound(&self, name: &str) -> bool {
        self.constants.contains(name) || self.imported.contains(name)
    }

    fn declared_outside_parallel(&self, name: &str) -> bool {
        self.declared_outside_parallel.contains(name)
    }
}

/// Whether any statement, at any depth, is an `import`.
///
/// A program with an import reports a malformed manifest at that import, where
/// the walk finds pins it cannot read. A zero-import program has no such place,
/// so its pre-analysis language check reports the saved parse error itself.
pub(crate) fn program_has_import(statements: &[Stmt]) -> bool {
    statements.iter().any(|stmt| match &stmt.statement {
        Statement::Import(_) => true,
        Statement::If {
            then_branch,
            else_branch,
            ..
        } => program_has_import(then_branch) || program_has_import(else_branch),
        Statement::Unless { body, .. }
        | Statement::ForEach { body, .. }
        | Statement::ParallelForEach { body, .. }
        | Statement::ForRange { body, .. }
        | Statement::Repeat { body, .. }
        | Statement::RepeatUntil { body, .. }
        | Statement::While { body, .. }
        | Statement::Function { body, .. }
        | Statement::AsyncFunction { body, .. }
        | Statement::Method { body, .. }
        | Statement::Object { body, .. }
        | Statement::Module { body, .. }
        | Statement::Test { body, .. }
        | Statement::Using { body, .. } => program_has_import(body),
        Statement::Try {
            body,
            catch_body,
            finally_body,
            ..
        } => {
            program_has_import(body)
                || program_has_import(catch_body)
                || program_has_import(finally_body)
        }
        Statement::When {
            arms, otherwise, ..
        } => {
            arms.iter().any(|arm| program_has_import(&arm.body))
                || otherwise.as_deref().is_some_and(program_has_import)
        }
        Statement::Constant { .. }
        | Statement::Say(_)
        | Statement::Print(_)
        | Statement::Set { .. }
        | Statement::SetMultiple { .. }
        | Statement::SetProperty { .. }
        | Statement::Send { .. }
        | Statement::Return(_)
        | Statement::GiveBack(_)
        | Statement::Break
        | Statement::Skip
        | Statement::Has { .. }
        | Statement::Enum { .. }
        | Statement::Export { .. }
        | Statement::Expr(_) => false,
    })
}

fn collect_later_names(
    statements: &[Stmt],
    root: &std::path::Path,
    pins: &mut crate::manifest::Pins,
    out: &mut LaterNames,
    inside_parallel: bool,
    record_outer: bool,
) {
    for stmt in statements {
        match &stmt.statement {
            Statement::Constant { name, .. } => {
                out.constants.insert(name.clone());
                if record_outer && !inside_parallel {
                    out.declared_outside_parallel.insert(name.clone());
                }
            }
            Statement::Set { name, .. } => {
                if record_outer && !inside_parallel {
                    out.declared_outside_parallel.insert(name.clone());
                }
            }
            Statement::SetMultiple { names, .. } => {
                if record_outer && !inside_parallel {
                    out.declared_outside_parallel.extend(names.iter().cloned());
                }
            }
            Statement::Import(items) => {
                for item in items {
                    // A manifest that cannot be resolved binds nothing, which is
                    // the analyzer's business at the `import` that found it and
                    // not here: this pass collects the names a program may read
                    // before the walk reaches them, and the walk is what reports
                    // the conflict.
                    let pinned = pins.module(&item.name).unwrap_or(None);
                    let names = crate::interpreter::module_bound_names(
                        root,
                        pinned.as_deref(),
                        &item.name,
                        stmt.span,
                    );
                    if record_outer && !inside_parallel {
                        out.declared_outside_parallel.insert(item.name.clone());
                        if let Some(alias) = &item.alias {
                            out.declared_outside_parallel.insert(alias.clone());
                        }
                        out.declared_outside_parallel.extend(names.iter().cloned());
                    }
                    out.imported.extend(names);
                }
            }
            Statement::If {
                then_branch,
                else_branch,
                ..
            } => {
                collect_later_names(then_branch, root, pins, out, inside_parallel, record_outer);
                collect_later_names(else_branch, root, pins, out, inside_parallel, record_outer);
            }
            Statement::Unless { body, .. } => {
                collect_later_names(body, root, pins, out, inside_parallel, record_outer);
            }
            Statement::ForEach { body, .. }
            | Statement::ForRange { body, .. }
            | Statement::Repeat { body, .. }
            | Statement::RepeatUntil { body, .. }
            | Statement::While { body, .. } => {
                collect_later_names(body, root, pins, out, inside_parallel, record_outer)
            }
            Statement::ParallelForEach { body, .. } => {
                collect_later_names(body, root, pins, out, true, record_outer)
            }
            // A callable or module body owns its own local bindings, so those
            // `set`/`constant`/`import` names are not program-scope outer
            // bindings that a parallel loop elsewhere could collide with. The
            // walk still collects `constants`/`imported` names from inside the
            // body for deferred reads, but never marks them as outer bindings.
            Statement::Function { body, .. }
            | Statement::AsyncFunction { body, .. }
            | Statement::Method { body, .. }
            | Statement::Object { body, .. }
            | Statement::Module { body, .. }
            | Statement::Test { body, .. }
            | Statement::Using { body, .. } => {
                collect_later_names(body, root, pins, out, inside_parallel, false)
            }
            Statement::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                collect_later_names(body, root, pins, out, inside_parallel, record_outer);
                collect_later_names(catch_body, root, pins, out, inside_parallel, record_outer);
                collect_later_names(finally_body, root, pins, out, inside_parallel, record_outer);
            }
            Statement::When {
                arms, otherwise, ..
            } => {
                for arm in arms {
                    collect_later_names(&arm.body, root, pins, out, inside_parallel, record_outer);
                }
                if let Some(body) = otherwise {
                    collect_later_names(body, root, pins, out, inside_parallel, record_outer);
                }
            }
            Statement::Say(_)
            | Statement::Print(_)
            | Statement::SetProperty { .. }
            | Statement::Send { .. }
            | Statement::Return(_)
            | Statement::GiveBack(_)
            | Statement::Break
            | Statement::Skip
            | Statement::Has { .. }
            | Statement::Enum { .. }
            | Statement::Export { .. }
            | Statement::Expr(_) => {}
        }
    }
}

/// The direct and transitive effects of one callable or binding definition.
#[derive(Default, Clone)]
struct ParallelEffectInfo {
    /// Whether the body itself calls an effectful standard-library function.
    direct: bool,
    /// Names the body references or calls; a reference to an effectful
    /// definition makes this definition effectful too.
    refs: HashSet<String>,
    /// Object methods the body calls, keyed by receiver object name and method
    /// name (`this` is resolved to the enclosing object when scanned). A method
    /// referencing an effectful method is effectful too.
    method_refs: HashSet<(String, String)>,
}

impl ParallelEffectInfo {
    fn merge(&mut self, other: Self) {
        self.direct |= other.direct;
        self.refs.extend(other.refs);
        self.method_refs.extend(other.method_refs);
    }
}

/// Collects the module declarations and `import` aliases anywhere in the
/// program, so effect scanning resolves `import files as f; f.write(...)` the
/// same way the runtime resolves a dotted call.
fn collect_effect_scope(
    statements: &[Stmt],
    declared_modules: &mut HashSet<String>,
    imports: &mut Vec<(String, Option<String>)>,
) {
    for stmt in statements {
        match &stmt.statement {
            Statement::Module { name, body } => {
                declared_modules.insert(name.clone());
                collect_effect_scope(body, declared_modules, imports);
            }
            Statement::Import(items) => {
                for item in items {
                    imports.push((item.name.clone(), item.alias.clone()));
                }
            }
            Statement::Function {
                body,
                needs,
                guarantees,
                ..
            }
            | Statement::AsyncFunction {
                body,
                needs,
                guarantees,
                ..
            }
            | Statement::Method {
                body,
                needs,
                guarantees,
                ..
            } => {
                for condition in needs.iter().chain(guarantees.iter()) {
                    collect_effect_scope_expr(condition, declared_modules, imports);
                }
                collect_effect_scope(body, declared_modules, imports);
            }
            Statement::Object { body, .. }
            | Statement::Test { body, .. }
            | Statement::Using { body, .. } => {
                collect_effect_scope(body, declared_modules, imports);
            }
            Statement::If {
                condition,
                then_branch,
                else_branch,
            } => {
                collect_effect_scope_expr(condition, declared_modules, imports);
                collect_effect_scope(then_branch, declared_modules, imports);
                collect_effect_scope(else_branch, declared_modules, imports);
            }
            Statement::Unless { condition, body } => {
                collect_effect_scope_expr(condition, declared_modules, imports);
                collect_effect_scope(body, declared_modules, imports);
            }
            Statement::ForEach { iterable, body, .. }
            | Statement::ParallelForEach { iterable, body, .. } => {
                collect_effect_scope_expr(iterable, declared_modules, imports);
                collect_effect_scope(body, declared_modules, imports);
            }
            Statement::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                collect_effect_scope_expr(start, declared_modules, imports);
                collect_effect_scope_expr(end, declared_modules, imports);
                if let Some(step) = step {
                    collect_effect_scope_expr(step, declared_modules, imports);
                }
                collect_effect_scope(body, declared_modules, imports);
            }
            Statement::Repeat { count, body } => {
                collect_effect_scope_expr(count, declared_modules, imports);
                collect_effect_scope(body, declared_modules, imports);
            }
            Statement::While { condition, body } => {
                collect_effect_scope_expr(condition, declared_modules, imports);
                collect_effect_scope(body, declared_modules, imports);
            }
            Statement::RepeatUntil {
                body, condition, ..
            } => {
                collect_effect_scope(body, declared_modules, imports);
                collect_effect_scope_expr(condition, declared_modules, imports);
            }
            Statement::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                collect_effect_scope(body, declared_modules, imports);
                collect_effect_scope(catch_body, declared_modules, imports);
                collect_effect_scope(finally_body, declared_modules, imports);
            }
            Statement::When {
                value,
                arms,
                otherwise,
            } => {
                collect_effect_scope_expr(value, declared_modules, imports);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        collect_effect_scope_expr(guard, declared_modules, imports);
                    }
                    collect_effect_scope(&arm.body, declared_modules, imports);
                }
                if let Some(body) = otherwise {
                    collect_effect_scope(body, declared_modules, imports);
                }
            }
            Statement::Say(expr)
            | Statement::Print(expr)
            | Statement::Expr(expr)
            | Statement::Return(Some(expr))
            | Statement::GiveBack(Some(expr)) => {
                collect_effect_scope_expr(expr, declared_modules, imports);
            }
            Statement::Send { value, channel } => {
                collect_effect_scope_expr(value, declared_modules, imports);
                collect_effect_scope_expr(channel, declared_modules, imports);
            }
            Statement::Set { value, .. }
            | Statement::Constant { value, .. }
            | Statement::SetProperty { value, .. } => {
                collect_effect_scope_expr(value, declared_modules, imports);
            }
            Statement::SetMultiple { values, .. } => {
                for value in values {
                    collect_effect_scope_expr(value, declared_modules, imports);
                }
            }
            Statement::Has { default, .. } => {
                if let Some(expr) = default {
                    collect_effect_scope_expr(expr, declared_modules, imports);
                }
            }
            Statement::Break
            | Statement::Skip
            | Statement::Return(None)
            | Statement::GiveBack(None)
            | Statement::Enum { .. }
            | Statement::Export { .. } => {}
        }
    }
}

fn collect_effect_scope_expr(
    expr: &Expr,
    declared_modules: &mut HashSet<String>,
    imports: &mut Vec<(String, Option<String>)>,
) {
    match expr {
        Expr::Number(_) | Expr::Text(_) | Expr::YesNo(_) | Expr::Nothing | Expr::Variable(_, _) => {
        }
        Expr::Binary { left, right, .. } => {
            collect_effect_scope_expr(left, declared_modules, imports);
            collect_effect_scope_expr(right, declared_modules, imports);
        }
        Expr::Unary { expr, .. } | Expr::Property { object: expr, .. } => {
            collect_effect_scope_expr(expr, declared_modules, imports);
        }
        Expr::TypeApplication { base, .. } => {
            collect_effect_scope_expr(base, declared_modules, imports);
        }
        Expr::Call { args, .. } => {
            for arg in args {
                collect_effect_scope_expr(arg, declared_modules, imports);
            }
        }
        Expr::MethodCall { receiver, args, .. } => {
            collect_effect_scope_expr(receiver, declared_modules, imports);
            for arg in args {
                collect_effect_scope_expr(arg, declared_modules, imports);
            }
        }
        Expr::Index { object, index } => {
            collect_effect_scope_expr(object, declared_modules, imports);
            collect_effect_scope_expr(index, declared_modules, imports);
        }
        Expr::InterpolatedText(parts) | Expr::List(parts) => {
            for part in parts {
                collect_effect_scope_expr(part, declared_modules, imports);
            }
        }
        Expr::Record(fields) => {
            for (_, value) in fields {
                collect_effect_scope_expr(value, declared_modules, imports);
            }
        }
        Expr::FunctionLiteral { body, .. } => {
            collect_effect_scope(body, declared_modules, imports);
        }
        Expr::Expect { actual, expected } => {
            collect_effect_scope_expr(actual, declared_modules, imports);
            collect_effect_scope_expr(expected, declared_modules, imports);
        }
        Expr::MightFail(inner) => {
            collect_effect_scope_expr(inner, declared_modules, imports);
        }
        Expr::ChannelCreate { capacity } => {
            if let Some(capacity) = capacity {
                collect_effect_scope_expr(capacity, declared_modules, imports);
            }
        }
        Expr::ChannelReceive { channel } => {
            collect_effect_scope_expr(channel, declared_modules, imports);
        }
        Expr::Spawn { call, .. } => collect_effect_scope_expr(call, declared_modules, imports),
        Expr::Await { task } => collect_effect_scope_expr(task, declared_modules, imports),
    }
}

/// The standard-library module a receiver name resolves to in the effect
/// pre-pass, mirroring both VMs: an import alias wins, then an unshadowed
/// stdlib module name.
fn effect_module_of(
    name: &str,
    aliases: &HashMap<String, String>,
    declared_modules: &HashSet<String>,
) -> Option<String> {
    if let Some(module) = aliases.get(name) {
        return Some(module.clone());
    }
    if !declared_modules.contains(name) && stdlib::is_module(name) {
        return Some(name.to_string());
    }
    None
}

struct EffectScan<'a> {
    aliases: &'a HashMap<String, String>,
    declared_modules: &'a HashSet<String>,
    /// Module names that came from imported files rather than the standard
    /// library. A dotted call through one resolves to a member of that module
    /// (or to a method of an object it may instantiate), never to a stdlib
    /// builtin by the same spelling.
    file_modules: &'a HashSet<String>,
    /// The object whose method body is being scanned, so `this.helper()`
    /// resolves to that object's method.
    current_object: Option<String>,
    info: ParallelEffectInfo,
}

impl EffectScan<'_> {
    fn scan_statements(&mut self, statements: &[Stmt]) {
        for stmt in statements {
            self.scan_statement(stmt);
        }
    }

    fn scan_statement(&mut self, stmt: &Stmt) {
        match &stmt.statement {
            Statement::Say(expr)
            | Statement::Print(expr)
            | Statement::Expr(expr)
            | Statement::Return(Some(expr))
            | Statement::GiveBack(Some(expr)) => self.scan_expr(expr),
            Statement::Send { value, channel } => {
                self.scan_expr(value);
                self.scan_expr(channel);
            }
            Statement::Set { value, .. }
            | Statement::Constant { value, .. }
            | Statement::SetProperty { value, .. } => self.scan_expr(value),
            Statement::SetMultiple { values, .. } => {
                for value in values {
                    self.scan_expr(value);
                }
            }
            Statement::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.scan_expr(condition);
                self.scan_statements(then_branch);
                self.scan_statements(else_branch);
            }
            Statement::Unless { condition, body } => {
                self.scan_expr(condition);
                self.scan_statements(body);
            }
            Statement::ForEach { iterable, body, .. }
            | Statement::ParallelForEach { iterable, body, .. } => {
                self.scan_expr(iterable);
                self.scan_statements(body);
            }
            Statement::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                self.scan_expr(start);
                self.scan_expr(end);
                if let Some(step) = step {
                    self.scan_expr(step);
                }
                self.scan_statements(body);
            }
            Statement::Repeat { count, body } => {
                self.scan_expr(count);
                self.scan_statements(body);
            }
            Statement::While { condition, body } => {
                self.scan_expr(condition);
                self.scan_statements(body);
            }
            Statement::RepeatUntil {
                body, condition, ..
            } => {
                self.scan_statements(body);
                self.scan_expr(condition);
            }
            Statement::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                self.scan_statements(body);
                self.scan_statements(catch_body);
                self.scan_statements(finally_body);
            }
            Statement::When {
                value,
                arms,
                otherwise,
            } => {
                self.scan_expr(value);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        self.scan_expr(guard);
                    }
                    self.scan_statements(&arm.body);
                }
                if let Some(body) = otherwise {
                    self.scan_statements(body);
                }
            }
            // A nested named declaration is summarized under its own name and
            // does not itself run when its enclosing body runs. Its `needs`
            // and `guarantees` are likewise checked only on a call.
            Statement::Function { .. }
            | Statement::AsyncFunction { .. }
            | Statement::Method { .. } => {}
            Statement::Object { body, .. } => {
                for member in body {
                    if matches!(member.statement, Statement::Has { .. }) {
                        self.scan_statement(member);
                    }
                }
            }
            Statement::Using { resource, body, .. } => {
                self.scan_expr(resource);
                self.scan_statements(body);
            }
            Statement::Has { default, .. } => {
                if let Some(expr) = default {
                    self.scan_expr(expr);
                }
            }
            Statement::Module { body, .. } | Statement::Test { body, .. } => {
                self.scan_statements(body)
            }
            Statement::Break
            | Statement::Skip
            | Statement::Return(None)
            | Statement::GiveBack(None)
            | Statement::Import(_)
            | Statement::Enum { .. }
            | Statement::Export { .. } => {}
        }
    }

    fn scan_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Number(_) | Expr::Text(_) | Expr::YesNo(_) | Expr::Nothing => {}
            Expr::Variable(name, _) => {
                self.info.refs.insert(name.clone());
            }
            Expr::Binary { left, right, .. } => {
                self.scan_expr(left);
                self.scan_expr(right);
            }
            Expr::Unary { expr, .. } => self.scan_expr(expr),
            Expr::TypeApplication { base, .. } => self.scan_expr(base),
            Expr::Call { name, args, .. } => {
                if stdlib::is_effectful(name) {
                    self.info.direct = true;
                }
                self.info.refs.insert(name.clone());
                for arg in args {
                    self.scan_expr(arg);
                }
            }
            Expr::Property { object, .. } => self.scan_expr(object),
            Expr::MethodCall {
                receiver,
                method,
                args,
                ..
            } => {
                self.scan_expr(receiver);
                for arg in args {
                    self.scan_expr(arg);
                }
                if let Expr::Variable(name, _) = &**receiver {
                    if let Some(module) = self.aliases.get(name) {
                        if self.file_modules.contains(module) {
                            // An imported file module's member call is resolved
                            // by module name and member name, like an object
                            // method, so its effect summary propagates through
                            // callers in this program.
                            self.info
                                .method_refs
                                .insert((module.clone(), method.clone()));
                        } else if stdlib::is_effectful(&format!("{module}.{method}")) {
                            self.info.direct = true;
                        }
                    } else if let Some(module) =
                        effect_module_of(name, self.aliases, self.declared_modules)
                    {
                        if stdlib::is_effectful(&format!("{module}.{method}")) {
                            self.info.direct = true;
                        }
                    } else {
                        let object = if name == "this" {
                            self.current_object.clone()
                        } else {
                            Some(name.clone())
                        };
                        if let Some(object) = object {
                            self.info.method_refs.insert((object, method.clone()));
                        }
                    }
                }
            }
            Expr::Index { object, index } => {
                self.scan_expr(object);
                self.scan_expr(index);
            }
            Expr::InterpolatedText(parts) | Expr::List(parts) => {
                for part in parts {
                    self.scan_expr(part);
                }
            }
            Expr::Record(fields) => {
                for (_, value) in fields {
                    self.scan_expr(value);
                }
            }
            Expr::FunctionLiteral { body, .. } => self.scan_statements(body),
            Expr::Expect { actual, expected } => {
                self.scan_expr(actual);
                self.scan_expr(expected);
            }
            Expr::MightFail(inner) => self.scan_expr(inner),
            Expr::ChannelCreate { capacity } => {
                if let Some(capacity) = capacity {
                    self.scan_expr(capacity);
                }
            }
            Expr::ChannelReceive { channel } => self.scan_expr(channel),
            Expr::Spawn { call, .. } => self.scan_expr(call),
            Expr::Await { task } => self.scan_expr(task),
        }
    }
}

struct EffectDefCollector<'a> {
    aliases: &'a HashMap<String, String>,
    declared_modules: &'a HashSet<String>,
    file_modules: &'a HashSet<String>,
    function_defs: HashMap<String, ParallelEffectInfo>,
    method_defs: HashMap<(String, String), ParallelEffectInfo>,
    object_parents: HashMap<String, Option<String>>,
    /// Declaration position, bound name and own effect summary of every
    /// function or callable binding whose value the pre-pass classifies.
    callable_declarations: Vec<(StmtKey, String, ParallelEffectInfo)>,
    /// Lexical scopes of known bindings for deciding whether a `Variable` RHS
    /// is a callable alias. `Some(info)` is a callable binding (function or
    /// callable alias); `None` is a data binding; absence is unknown/not
    /// callable. Tracking the distinction is what keeps `set g to f` where `f`
    /// is plain data from becoming an effectful callable merely because some
    /// function named `f` exists elsewhere.
    binding_scopes: Vec<HashMap<String, Option<ParallelEffectInfo>>>,
}

impl EffectDefCollector<'_> {
    fn scan_body(&self, body: &[Stmt], current_object: Option<&str>) -> ParallelEffectInfo {
        let mut scan = EffectScan {
            aliases: self.aliases,
            declared_modules: self.declared_modules,
            file_modules: self.file_modules,
            current_object: current_object.map(str::to_string),
            info: ParallelEffectInfo::default(),
        };
        scan.scan_statements(body);
        scan.info
    }

    fn scan_expr(&self, expr: &Expr, current_object: Option<&str>) -> ParallelEffectInfo {
        let mut scan = EffectScan {
            aliases: self.aliases,
            declared_modules: self.declared_modules,
            file_modules: self.file_modules,
            current_object: current_object.map(str::to_string),
            info: ParallelEffectInfo::default(),
        };
        scan.scan_expr(expr);
        scan.info
    }

    fn push_binding_scope(&mut self) {
        self.binding_scopes.push(HashMap::new());
    }

    fn pop_binding_scope(&mut self) {
        self.binding_scopes.pop();
    }

    fn declare_binding(&mut self, name: &str, value: Option<ParallelEffectInfo>) {
        if let Some(scope) = self.binding_scopes.last_mut() {
            scope.insert(name.to_string(), value);
        }
    }

    fn assign_binding(&mut self, name: &str, value: Option<ParallelEffectInfo>) {
        for scope in self.binding_scopes.iter_mut().rev() {
            if scope.contains_key(name) {
                scope.insert(name.to_string(), value);
                return;
            }
        }
        if let Some(scope) = self.binding_scopes.first_mut() {
            scope.insert(name.to_string(), value);
        }
    }

    fn lookup_callable(&self, name: &str) -> Option<ParallelEffectInfo> {
        for scope in self.binding_scopes.iter().rev() {
            if let Some(binding) = scope.get(name) {
                return binding.clone();
            }
        }
        None
    }

    /// The effect summary of a binding's value when that value is actually
    /// callable: a function literal, or a variable that currently resolves to
    /// a function or callable binding. A variable holding data is not a
    /// callable alias even if a function of the same name exists elsewhere.
    fn callable_value_info(
        &self,
        expr: &Expr,
        current_object: Option<&str>,
    ) -> Option<ParallelEffectInfo> {
        match expr {
            Expr::FunctionLiteral { .. } => Some(self.scan_expr(expr, current_object)),
            Expr::Variable(name, _) if self.lookup_callable(name).is_some() => {
                Some(self.scan_expr(expr, current_object))
            }
            _ => None,
        }
    }

    fn collect_statements(&mut self, statements: &[Stmt], current_object: Option<&str>) {
        for stmt in statements {
            let key = (stmt.span.line, stmt.span.column);
            match &stmt.statement {
                Statement::Function {
                    name,
                    params,
                    body,
                    needs,
                    guarantees,
                    ..
                }
                | Statement::AsyncFunction {
                    name,
                    params,
                    body,
                    needs,
                    guarantees,
                    ..
                } => {
                    let mut info = self.scan_body(body, current_object);
                    for condition in needs.iter().chain(guarantees.iter()) {
                        info.merge(self.scan_expr(condition, current_object));
                    }
                    merge_effect_def(&mut self.function_defs, name, info.clone());
                    self.callable_declarations
                        .push((key, name.clone(), info.clone()));
                    self.declare_binding(name, Some(info));
                    self.push_binding_scope();
                    for param in params {
                        self.declare_binding(param, None);
                    }
                    self.collect_statements(body, current_object);
                    for condition in needs.iter().chain(guarantees.iter()) {
                        self.collect_expr(condition, current_object);
                    }
                    self.pop_binding_scope();
                }
                Statement::Method {
                    name,
                    params,
                    body,
                    needs,
                    guarantees,
                    ..
                } => {
                    let mut info = self.scan_body(body, current_object);
                    for condition in needs.iter().chain(guarantees.iter()) {
                        info.merge(self.scan_expr(condition, current_object));
                    }
                    if let Some(object) = current_object {
                        self.method_defs
                            .entry((object.to_string(), name.clone()))
                            .or_default()
                            .merge(info);
                    } else {
                        merge_effect_def(&mut self.function_defs, name, info.clone());
                        self.callable_declarations
                            .push((key, name.clone(), info.clone()));
                        self.declare_binding(name, Some(info));
                    }
                    self.push_binding_scope();
                    self.declare_binding("this", None);
                    for param in params {
                        self.declare_binding(param, None);
                    }
                    self.collect_statements(body, current_object);
                    self.pop_binding_scope();
                }
                Statement::Set { name, value } => {
                    self.collect_expr(value, current_object);
                    let info = self.callable_value_info(value, current_object);
                    if let Some(info) = info {
                        merge_effect_def(&mut self.function_defs, name, info.clone());
                        self.callable_declarations
                            .push((key, name.clone(), info.clone()));
                        self.assign_binding(name, Some(info));
                    } else {
                        self.assign_binding(name, None);
                    }
                }
                Statement::Constant { name, value } => {
                    self.collect_expr(value, current_object);
                    let info = self.callable_value_info(value, current_object);
                    if let Some(info) = info {
                        merge_effect_def(&mut self.function_defs, name, info.clone());
                        self.callable_declarations
                            .push((key, name.clone(), info.clone()));
                        self.assign_binding(name, Some(info));
                    } else {
                        self.assign_binding(name, None);
                    }
                }
                Statement::SetMultiple { names, values } => {
                    let mut bindings = Vec::with_capacity(names.len());
                    for (index, name) in names.iter().enumerate() {
                        let mut combined = ParallelEffectInfo::default();
                        let mut callable = false;
                        if let Some(value) = values.get(index) {
                            if let Some(info) = self.callable_value_info(value, current_object) {
                                callable = true;
                                combined = info;
                            }
                        } else {
                            for value in values {
                                if let Some(info) = self.callable_value_info(value, current_object)
                                {
                                    callable = true;
                                    combined.merge(info);
                                }
                            }
                        }
                        if callable {
                            merge_effect_def(&mut self.function_defs, name, combined.clone());
                            self.callable_declarations
                                .push((key, name.clone(), combined.clone()));
                            bindings.push((name.clone(), Some(combined)));
                        } else {
                            bindings.push((name.clone(), None));
                        }
                    }
                    for (name, value) in bindings {
                        self.assign_binding(&name, value);
                    }
                    for value in values {
                        self.collect_expr(value, current_object);
                    }
                }
                Statement::Say(expr)
                | Statement::Print(expr)
                | Statement::Expr(expr)
                | Statement::Return(Some(expr))
                | Statement::GiveBack(Some(expr))
                | Statement::SetProperty { value: expr, .. } => {
                    self.collect_expr(expr, current_object);
                }
                Statement::Send { value, channel } => {
                    self.collect_expr(value, current_object);
                    self.collect_expr(channel, current_object);
                }
                Statement::If {
                    condition,
                    then_branch,
                    else_branch,
                } => {
                    self.collect_expr(condition, current_object);
                    self.collect_statements(then_branch, current_object);
                    self.collect_statements(else_branch, current_object);
                }
                Statement::Unless { condition, body } => {
                    self.collect_expr(condition, current_object);
                    self.collect_statements(body, current_object);
                }
                Statement::ForEach {
                    variable,
                    iterable,
                    body,
                }
                | Statement::ParallelForEach {
                    variable,
                    iterable,
                    body,
                } => {
                    self.collect_expr(iterable, current_object);
                    self.push_binding_scope();
                    self.declare_binding(variable, None);
                    self.collect_statements(body, current_object);
                    self.pop_binding_scope();
                }
                Statement::ForRange {
                    variable,
                    start,
                    end,
                    step,
                    body,
                } => {
                    self.collect_expr(start, current_object);
                    self.collect_expr(end, current_object);
                    if let Some(step) = step {
                        self.collect_expr(step, current_object);
                    }
                    self.push_binding_scope();
                    self.declare_binding(variable, None);
                    self.collect_statements(body, current_object);
                    self.pop_binding_scope();
                }
                Statement::Repeat { count, body } => {
                    self.collect_expr(count, current_object);
                    self.collect_statements(body, current_object);
                }
                Statement::While { condition, body } => {
                    self.collect_expr(condition, current_object);
                    self.collect_statements(body, current_object);
                }
                Statement::RepeatUntil {
                    body, condition, ..
                } => {
                    self.collect_statements(body, current_object);
                    self.collect_expr(condition, current_object);
                }
                Statement::Try {
                    body,
                    catch_body,
                    finally_body,
                    ..
                } => {
                    self.collect_statements(body, current_object);
                    self.collect_statements(catch_body, current_object);
                    self.collect_statements(finally_body, current_object);
                }
                Statement::When {
                    value,
                    arms,
                    otherwise,
                } => {
                    self.collect_expr(value, current_object);
                    for arm in arms {
                        if let Some(guard) = &arm.guard {
                            self.collect_expr(guard, current_object);
                        }
                        self.collect_statements(&arm.body, current_object);
                    }
                    if let Some(body) = otherwise {
                        self.collect_statements(body, current_object);
                    }
                }
                Statement::Object {
                    name,
                    extends,
                    body,
                    ..
                } => {
                    self.object_parents.insert(name.clone(), extends.clone());
                    self.declare_binding(name, None);
                    self.push_binding_scope();
                    self.declare_binding("this", None);
                    self.collect_statements(body, Some(name.as_str()));
                    self.pop_binding_scope();
                }
                Statement::Using { name, body, .. } => {
                    self.push_binding_scope();
                    self.declare_binding(name, None);
                    self.collect_statements(body, current_object);
                    self.pop_binding_scope();
                }
                Statement::Module { name, body } => {
                    self.declare_binding(name, None);
                    self.push_binding_scope();
                    self.collect_statements(body, None);
                    self.pop_binding_scope();
                }
                Statement::Test { body, .. } => {
                    self.push_binding_scope();
                    self.collect_statements(body, None);
                    self.pop_binding_scope();
                }
                Statement::Has { default, .. } => {
                    if let Some(expr) = default {
                        self.collect_expr(expr, current_object);
                    }
                }
                Statement::Enum { name, .. } => {
                    self.declare_binding(name, None);
                }
                Statement::Break
                | Statement::Skip
                | Statement::Return(None)
                | Statement::GiveBack(None)
                | Statement::Import(_)
                | Statement::Export { .. } => {}
            }
        }
    }

    fn collect_expr(&mut self, expr: &Expr, current_object: Option<&str>) {
        match expr {
            Expr::Number(_)
            | Expr::Text(_)
            | Expr::YesNo(_)
            | Expr::Nothing
            | Expr::Variable(_, _) => {}
            Expr::Binary { left, right, .. } => {
                self.collect_expr(left, current_object);
                self.collect_expr(right, current_object);
            }
            Expr::Unary { expr, .. } | Expr::Property { object: expr, .. } => {
                self.collect_expr(expr, current_object);
            }
            Expr::TypeApplication { base, .. } => {
                self.collect_expr(base, current_object);
            }
            Expr::Call { args, .. } => {
                for arg in args {
                    self.collect_expr(arg, current_object);
                }
            }
            Expr::MethodCall { receiver, args, .. } => {
                self.collect_expr(receiver, current_object);
                for arg in args {
                    self.collect_expr(arg, current_object);
                }
            }
            Expr::Index { object, index } => {
                self.collect_expr(object, current_object);
                self.collect_expr(index, current_object);
            }
            Expr::InterpolatedText(parts) | Expr::List(parts) => {
                for part in parts {
                    self.collect_expr(part, current_object);
                }
            }
            Expr::Record(fields) => {
                for (_, value) in fields {
                    self.collect_expr(value, current_object);
                }
            }
            Expr::FunctionLiteral { params, body } => {
                self.push_binding_scope();
                for param in params {
                    self.declare_binding(param, None);
                }
                self.collect_statements(body, current_object);
                self.pop_binding_scope();
            }
            Expr::Expect { actual, expected } => {
                self.collect_expr(actual, current_object);
                self.collect_expr(expected, current_object);
            }
            Expr::MightFail(inner) => {
                self.collect_expr(inner, current_object);
            }
            Expr::ChannelCreate { capacity } => {
                if let Some(capacity) = capacity {
                    self.collect_expr(capacity, current_object);
                }
            }
            Expr::ChannelReceive { channel } => {
                self.collect_expr(channel, current_object);
            }
            Expr::Spawn { call, .. } => self.collect_expr(call, current_object),
            Expr::Await { task } => self.collect_expr(task, current_object),
        }
    }
}

/// The effectful callables one imported module file contributes: the members
/// reachable as `Module.member(...)` and the flat bindings the import executes
/// into the importing program (`set`, `constant`, `set multiple`).
#[derive(Default, Clone)]
struct ModuleEffects {
    effectful_members: HashSet<String>,
    flat_callables: HashMap<String, bool>,
}

/// The effects a file's statements define, before the top-level module wrapper
/// is read out.
struct CollectedEffects {
    methods: HashMap<(String, String), bool>,
    object_parents: HashMap<String, Option<String>>,
    effectful_decl_spans: HashSet<(StmtKey, String)>,
    callable_keys: HashSet<(StmtKey, String)>,
}

/// The result of resolving every `import` in one program or module body.
struct ImportResolution {
    aliases: HashMap<String, String>,
    file_modules: HashSet<String>,
    seed_members: Vec<(String, String)>,
    seed_flat_callables: HashMap<String, bool>,
    modules: HashMap<String, ModuleEffects>,
}

/// Collects the declarations and effect summary of one module file.
///
/// A module file is executed separately by the runtime, so its top-level
/// functions and flat declarations are not in the importing `Program` AST.
/// Resolving its body here lets the purity barrier see `Module.member(...)`
/// calls and imported callable bindings exactly as the runtime resolves them.
fn resolve_module_effects(
    name: &str,
    root: &std::path::Path,
    pins: &mut crate::manifest::Pins,
    span: Span,
    cache: &mut HashMap<String, ModuleEffects>,
    visiting: &mut HashSet<String>,
) -> Option<ModuleEffects> {
    if let Some(cached) = cache.get(name) {
        return Some(cached.clone());
    }
    if !visiting.insert(name.to_string()) {
        return None;
    }
    let pinned = match pins.module(name) {
        Ok(pinned) => pinned,
        Err(_) => {
            visiting.remove(name);
            return None;
        }
    };
    let source = match crate::interpreter::module_source(root, pinned.as_deref(), name, span) {
        Ok(Some(source)) => source,
        _ => {
            visiting.remove(name);
            return None;
        }
    };
    let ast = match crate::lexer::Lexer::tokenize(&source)
        .ok()
        .and_then(|tokens| crate::parser::Parser::new(tokens).parse().ok())
    {
        Some(ast) => ast,
        None => {
            visiting.remove(name);
            return None;
        }
    };
    if crate::runtime::module_declaration_error(&ast, name).is_some() {
        visiting.remove(name);
        return None;
    }
    let body = crate::runtime::module_body_for(&ast, name);
    let mut module_declared = HashSet::new();
    let mut module_imports = Vec::new();
    collect_effect_scope(body, &mut module_declared, &mut module_imports);
    let imports = resolve_import_bindings(
        &module_imports,
        &module_declared,
        root,
        pins,
        span,
        cache,
        visiting,
    );
    let collected = collect_effects_for_statements(
        body,
        &imports.aliases,
        &module_declared,
        &imports.file_modules,
        &imports.seed_members,
        &imports.seed_flat_callables,
    );
    let mut effects = ModuleEffects::default();
    for stmt in body {
        let key = (stmt.span.line, stmt.span.column);
        match &stmt.statement {
            Statement::Function { name, .. } | Statement::AsyncFunction { name, .. } => {
                if collected
                    .effectful_decl_spans
                    .contains(&(key, name.clone()))
                {
                    effects.effectful_members.insert(name.clone());
                }
            }
            Statement::Set { name, .. } | Statement::Constant { name, .. } => {
                let decl = (key, name.clone());
                if collected.callable_keys.contains(&decl) {
                    let effectful = collected.effectful_decl_spans.contains(&decl);
                    if effectful {
                        effects.effectful_members.insert(name.clone());
                    }
                    effects.flat_callables.insert(name.clone(), effectful);
                }
            }
            Statement::SetMultiple { names, .. } => {
                for name in names {
                    let decl = (key, name.clone());
                    if collected.callable_keys.contains(&decl) {
                        let effectful = collected.effectful_decl_spans.contains(&decl);
                        if effectful {
                            effects.effectful_members.insert(name.clone());
                        }
                        effects.flat_callables.insert(name.clone(), effectful);
                    }
                }
            }
            _ => {}
        }
    }
    visiting.remove(name);
    cache.insert(name.to_string(), effects.clone());
    Some(effects)
}

/// Resolves the module aliases and imported-file effects for one body's
/// `import` statements.
fn resolve_import_bindings(
    imports: &[(String, Option<String>)],
    declared_modules: &HashSet<String>,
    root: &std::path::Path,
    pins: &mut crate::manifest::Pins,
    span: Span,
    cache: &mut HashMap<String, ModuleEffects>,
    visiting: &mut HashSet<String>,
) -> ImportResolution {
    let mut resolution = ImportResolution {
        aliases: HashMap::new(),
        file_modules: HashSet::new(),
        seed_members: Vec::new(),
        seed_flat_callables: HashMap::new(),
        modules: HashMap::new(),
    };
    for (name, alias) in imports {
        if declared_modules.contains(name) {
            continue;
        }
        if let Some(effects) = resolve_module_effects(name, root, pins, span, cache, visiting) {
            resolution.file_modules.insert(name.clone());
            resolution.aliases.insert(name.clone(), name.clone());
            if let Some(alias) = alias {
                resolution.aliases.insert(alias.clone(), name.clone());
            }
            for member in &effects.effectful_members {
                resolution.seed_members.push((name.clone(), member.clone()));
            }
            for (binding, effectful) in &effects.flat_callables {
                let slot = resolution
                    .seed_flat_callables
                    .entry(binding.clone())
                    .or_insert(false);
                *slot |= *effectful;
            }
            resolution.modules.insert(name.clone(), effects);
        } else if stdlib::is_module(name) {
            resolution.aliases.insert(name.clone(), name.clone());
            if let Some(alias) = alias {
                resolution.aliases.insert(alias.clone(), name.clone());
            }
        }
    }
    resolution
}

/// Runs the effect fixed point over one body of statements with its resolved
/// imports seeded as external callables and module members.
fn collect_effects_for_statements(
    statements: &[Stmt],
    aliases: &HashMap<String, String>,
    declared_modules: &HashSet<String>,
    file_modules: &HashSet<String>,
    seed_members: &[(String, String)],
    seed_flat_callables: &HashMap<String, bool>,
) -> CollectedEffects {
    let mut collector = EffectDefCollector {
        aliases,
        declared_modules,
        file_modules,
        function_defs: HashMap::new(),
        method_defs: HashMap::new(),
        object_parents: HashMap::new(),
        callable_declarations: Vec::new(),
        binding_scopes: vec![HashMap::new()],
    };
    for (module, member) in seed_members {
        collector
            .method_defs
            .entry((module.clone(), member.clone()))
            .or_default()
            .direct = true;
    }
    for (name, effectful) in seed_flat_callables {
        collector.binding_scopes[0].insert(name.clone(), Some(ParallelEffectInfo::default()));
        if *effectful {
            collector
                .function_defs
                .entry(name.clone())
                .or_default()
                .direct = true;
        }
    }
    collector.collect_statements(statements, None);

    let function_defs = collector.function_defs;
    let method_defs = collector.method_defs;
    let object_parents = collector.object_parents;
    let callable_keys = collector
        .callable_declarations
        .iter()
        .map(|(key, name, _)| (*key, name.clone()))
        .collect();

    let mut effectful_functions: HashSet<String> = function_defs
        .iter()
        .filter_map(|(name, info)| info.direct.then_some(name.clone()))
        .collect();
    let mut effectful_methods: HashSet<(String, String)> = method_defs
        .iter()
        .filter_map(|(key, info)| info.direct.then_some(key.clone()))
        .collect();
    loop {
        let mut changed = false;
        for (name, info) in &function_defs {
            if effectful_functions.contains(name) {
                continue;
            }
            let calls_effectful = info
                .refs
                .iter()
                .any(|reference| effectful_functions.contains(reference));
            let calls_effectful_method = info.method_refs.iter().any(|(object, method)| {
                resolved_method_effect(
                    &method_defs,
                    &effectful_methods,
                    &object_parents,
                    object,
                    method,
                )
            });
            if calls_effectful || calls_effectful_method {
                effectful_functions.insert(name.clone());
                changed = true;
            }
        }
        for (key, info) in &method_defs {
            if effectful_methods.contains(key) {
                continue;
            }
            let calls_effectful = info
                .refs
                .iter()
                .any(|reference| effectful_functions.contains(reference));
            let calls_effectful_method = info.method_refs.iter().any(|(object, method)| {
                resolved_method_effect(
                    &method_defs,
                    &effectful_methods,
                    &object_parents,
                    object,
                    method,
                )
            });
            if calls_effectful || calls_effectful_method {
                effectful_methods.insert(key.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut methods = HashMap::new();
    for (object, method) in method_defs.keys() {
        let key = (object.clone(), method.clone());
        let effectful = effectful_methods.contains(&key);
        methods.insert(key, effectful);
    }
    let effectful_decl_spans = collector
        .callable_declarations
        .iter()
        .filter(|(_, name, info)| {
            info.direct
                || info
                    .refs
                    .iter()
                    .any(|reference| reference != name && effectful_functions.contains(reference))
                || info.method_refs.iter().any(|(object, method)| {
                    resolved_method_effect(
                        &method_defs,
                        &effectful_methods,
                        &object_parents,
                        object,
                        method,
                    )
                })
        })
        .map(|(key, name, _)| (*key, name.clone()))
        .collect();

    CollectedEffects {
        methods,
        object_parents,
        effectful_decl_spans,
        callable_keys,
    }
}

/// Classifies callable names, callable bindings and object methods that
/// transitively reach an effectful standard-library call.
///
/// The walk is a fixed point over direct effectful calls, references to
/// already-known effectful callables, and object method calls resolved through
/// the `extends` chain. Plain data bindings (`set result to files.write(...)`)
/// are not callables and never enter the effectful set merely because their
/// initializer ran an effectful operation.
fn collect_parallel_effects(
    program: &Program,
    root: &std::path::Path,
    pins: &mut crate::manifest::Pins,
) -> ParallelEffects {
    let mut declared_modules = HashSet::new();
    let mut imports = Vec::new();
    collect_effect_scope(&program.statements, &mut declared_modules, &mut imports);
    let mut cache = HashMap::new();
    let mut visiting = HashSet::new();
    let resolution = resolve_import_bindings(
        &imports,
        &declared_modules,
        root,
        pins,
        Span::unknown(),
        &mut cache,
        &mut visiting,
    );
    let collected = collect_effects_for_statements(
        &program.statements,
        &resolution.aliases,
        &declared_modules,
        &resolution.file_modules,
        &resolution.seed_members,
        &resolution.seed_flat_callables,
    );
    let modules = resolution.modules;
    ParallelEffects {
        methods: collected.methods,
        parents: collected.object_parents,
        effectful_decl_spans: collected.effectful_decl_spans,
        modules,
    }
}

/// The effect classifications for one analyzed program.
#[derive(Default)]
struct ParallelEffects {
    /// Every declared object method mapped to whether it is effectful.
    methods: HashMap<(String, String), bool>,
    /// Declared object parent chain, used to resolve inherited methods.
    parents: HashMap<String, Option<String>>,
    /// Declaration position and bound name for effectful callable definitions.
    effectful_decl_spans: HashSet<(StmtKey, String)>,
    /// Effects of imported module files, keyed by canonical module name.
    modules: HashMap<String, ModuleEffects>,
}

impl ParallelEffects {
    /// Whether `object`'s method `method` is effectful, resolving an inherited
    /// method through the `extends` chain unless the object overrides it.
    fn method_is_effectful(&self, object: &str, method: &str) -> bool {
        let mut seen = HashSet::new();
        let mut current = Some(object.to_string());
        while let Some(name) = current {
            if !seen.insert(name.clone()) {
                break;
            }
            if let Some(effectful) = self.methods.get(&(name.clone(), method.to_string())) {
                return *effectful;
            }
            current = self.parents.get(&name).and_then(|parent| parent.clone());
        }
        false
    }

    /// Whether a dotted call `module.member(...)` names an effectful member of
    /// an imported module file (or alias-resolved module).
    fn module_member_is_effectful(&self, module: &str, member: &str) -> bool {
        self.modules
            .get(module)
            .is_some_and(|effects| effects.effectful_members.contains(member))
    }

    /// Whether a qualified callable name refuses parallel work: an effectful
    /// stdlib function or an imported module member. Program-defined helpers
    /// are resolved through scopes by the caller instead of through this
    /// program-wide table, so same-named functions in unrelated modules cannot
    /// taint a pure helper.
    fn qualified_is_effectful(&self, qualified: &str) -> bool {
        if stdlib::is_effectful(qualified) {
            return true;
        }
        let Some((module, member)) = qualified.split_once('.') else {
            return false;
        };
        self.module_member_is_effectful(module, member)
    }
}

fn resolved_method_effect(
    method_defs: &HashMap<(String, String), ParallelEffectInfo>,
    effectful_methods: &HashSet<(String, String)>,
    parents: &HashMap<String, Option<String>>,
    object: &str,
    method: &str,
) -> bool {
    let mut seen = HashSet::new();
    let mut current = Some(object.to_string());
    while let Some(name) = current {
        if !seen.insert(name.clone()) {
            break;
        }
        let key = (name.clone(), method.to_string());
        if method_defs.contains_key(&key) {
            return effectful_methods.contains(&key);
        }
        current = parents.get(&name).and_then(|parent| parent.clone());
    }
    false
}

fn merge_effect_def(
    defs: &mut HashMap<String, ParallelEffectInfo>,
    name: &str,
    info: ParallelEffectInfo,
) {
    defs.entry(name.to_string()).or_default().merge(info);
}

/// Analyzes `program` without a program-level language check.
///
/// This is the entry point for a caller that has a tree but no directory: an
/// editor's in-memory buffer, a REPL line, or a test body. It must not read the
/// process working directory's `redblue.manifest` to decide whether the
/// program's language is supported, because that file may belong to an
/// unrelated project. Imports still resolve from the working directory, as they
/// always have. A caller that knows where the program lives uses [`analyze_in`],
/// which performs the language check for that directory.
pub fn analyze(program: &Program) -> Result<()> {
    let mut analyzer = Analyzer::for_analysis(std::path::Path::new("."));
    analyzer.analyze(program)
}

/// Analyzes `program` as the program in `root` resolves its dependencies from.
///
/// A `root` of its own is what lets the pins that decide what an `import` binds
/// be the pins of the directory the program was found beside — and, when those
/// pins cannot be resolved, what lets the conflict be reported here rather than
/// surfacing later as an unknown variable with nothing in it saying why. It is
/// also the directory whose `redblue.manifest` supplies the program's own
/// language range.
pub fn analyze_in(program: &Program, root: &std::path::Path) -> Result<()> {
    // The program's own language range is refused before the walk, so an
    // analyzer error cannot hide it. The refusal is the program's and is not
    // catchable by the program's `try`; a module's range is still left to the
    // `import` that names it. A manifest with no usable language line is left
    // to the import that finds it, unless there is no import: an analyzer-only
    // pass has no runtime engine behind it to report the malformed file later.
    let report_unparseable = !program_has_import(&program.statements);
    crate::manifest::check_program_language_before_analysis(root, report_unparseable)?;
    let mut analyzer = Analyzer::in_dir(root);
    analyzer.analyze(program)
}

/// Analyzes a test program in `root`, where `dev-dependency` entries are
/// resolved and `features` are selected. No lockfile is written.
pub fn analyze_in_for_test(program: &Program, root: &std::path::Path) -> Result<()> {
    analyze_in_for_test_with_features(program, root, &[])
}

/// [`analyze_in_for_test`] with the named features selected.
pub fn analyze_in_for_test_with_features(
    program: &Program,
    root: &std::path::Path,
    features: &[String],
) -> Result<()> {
    let report_unparseable = !program_has_import(&program.statements);
    crate::manifest::check_program_language_before_analysis(root, report_unparseable)?;
    let pins = crate::manifest::Pins::for_test_reading(root, features);
    let mut analyzer = Analyzer::with_pins(root, pins);
    analyzer.analyze(program)
}

/// Analyzes a program with `features` selected for its production dependencies.
pub fn analyze_in_with_features(
    program: &Program,
    root: &std::path::Path,
    features: &[String],
) -> Result<()> {
    let report_unparseable = !program_has_import(&program.statements);
    crate::manifest::check_program_language_before_analysis(root, report_unparseable)?;
    let pins = crate::manifest::Pins::for_reading_with_features(root, features);
    let mut analyzer = Analyzer::with_pins(root, pins);
    analyzer.analyze(program)
}

/// Analyzes `program` as the next line of a session that has already bound
/// `names`.
///
/// The REPL runs each line as a program of its own, so this is how the lines
/// before it stay readable to it. See [`Analyzer::with_bound_names`].
pub fn analyze_with_bound_names(program: &Program, names: &[String]) -> Result<()> {
    Analyzer::with_bound_names(names).analyze(program)
}

#[cfg(test)]
mod tests {
    use super::{analyze, analyze_with_bound_names};
    use crate::lexer::Lexer;
    use crate::parser::{parse, Program};

    fn program(source: &str) -> Program {
        parse(Lexer::tokenize(source).expect("the source should lex"))
            .expect("the source should parse")
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_string()).collect()
    }

    /// The entry point a REPL depends on: a name an earlier line bound is
    /// readable on this one. Without it every session rejected its own bindings
    /// on the next line — `set x to 1` then `say x` was `Unknown variable 'x'`.
    #[test]
    fn a_bound_name_is_readable_by_the_next_program() {
        let outcome = analyze_with_bound_names(&program("say x"), &names(&["x"]));

        assert!(
            outcome.is_ok(),
            "a name the session already bound is readable: {:?}",
            outcome
        );
    }

    /// Seeding a scope must not make the analyzer accept everything: a name the
    /// session never bound is still unknown, or the check would be off rather
    /// than carried across lines.
    #[test]
    fn edge_a_name_the_session_never_bound_is_still_unknown() {
        let outcome = analyze_with_bound_names(&program("say other"), &names(&["x"]));

        assert!(
            outcome.is_err(),
            "seeding the session's names does not turn the analyzer off"
        );
    }

    /// The seed lives in the program scope, which is where a `set` writes, so
    /// rebinding a name the session bound is the plain reassignment it would be
    /// inside one program — not a shadowing that a later read cannot see.
    #[test]
    fn edge_a_name_the_session_bound_can_be_assigned_again() {
        let outcome = analyze_with_bound_names(&program("set x to 2\nsay x"), &names(&["x"]));

        assert!(
            outcome.is_ok(),
            "reassigning a session name is not an error: {:?}",
            outcome
        );
    }

    /// `_` is the session's own binding, not one a line may take over: `$_` is
    /// derived from it, so a program that bound `_` would leave the VM and the
    /// session naming two different values. Refusing the write is what keeps
    /// the pair from drifting, exactly as refusing `$_` keeps the alias from
    /// being shadowed.
    #[test]
    fn edge_the_underscore_binding_cannot_be_assigned() {
        let outcome = analyze_with_bound_names(&program("set _ to 99"), &names(&["_"]));

        let error = outcome.expect_err("a line may not rebind the session's `_`");
        assert!(
            error
                .to_string()
                .contains("'_' is the session's last value"),
            "the refusal names the binding it protects: {error}"
        );
    }

    /// A standalone program has no session and no `$_` alias to protect, so
    /// `_` remains the ordinary identifier the grammar documents. Only a
    /// session that owns `_` refuses a line that binds it.
    #[test]
    fn edge_a_standalone_program_may_still_bind_underscore() {
        let outcome = analyze(&program("set _ to 1\nsay _"));

        assert!(
            outcome.is_ok(),
            "`_` is a legal standalone name, not only a session binding: {:?}",
            outcome
        );
    }

    /// A session owns `_` from its first line, before `_` itself has a value.
    /// Supplying other bound names does not leave the protection off.
    #[test]
    fn edge_a_session_refuses_underscore_even_before_it_is_bound() {
        let outcome = analyze_with_bound_names(&program("set _ to 1\nsay _"), &names(&["x"]));

        let error = outcome.expect_err("a session may not let a line take over `_`");
        assert!(
            error
                .to_string()
                .contains("'_' is the session's last value"),
            "the refusal names the binding it protects: {error}"
        );
    }

    /// The whole point is that the two lines pass the analyzer *separately*,
    /// exactly as the REPL runs them.
    #[test]
    fn two_programs_of_one_session_both_pass() {
        let first = program("set x to 1");
        let second = program("say x");

        assert!(
            analyze(&first).is_ok(),
            "the line that binds the name is a whole program"
        );
        assert!(
            analyze_with_bound_names(&second, &names(&["x"])).is_ok(),
            "and the line that reads it is the next one"
        );
    }

    /// A tree analyzed without a directory of its own still resolves its
    /// imports from the working directory, but never enforces that directory's
    /// language range: the manifest may belong to an unrelated project.
    #[test]
    fn edge_an_in_memory_program_is_not_refused_by_the_import_directory_language() {
        use std::path::Path;

        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("tmp")
            .join("analyzer_import_directory_language");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("modules"))
            .expect("the modules directory should be creatable");
        std::fs::write(root.join("modules").join("Fixture.rb"), "set VALUE to 1\n")
            .expect("the module should be writable");
        std::fs::write(
            root.join("redblue.manifest"),
            "name unrelated\nversion 1.0.0\nlanguage 9.0.0 to 9.9.9\n",
        )
        .expect("the unrelated manifest should be writable");

        let source = program("import Fixture\nsay VALUE\n");
        super::Analyzer::for_analysis(&root)
            .analyze(&source)
            .expect("an in-memory tree is not refused by an unrelated manifest's range");
        super::analyze_in(&source, &root)
            .expect_err("a program found in the directory is refused by its own manifest's range");
    }

    /// Object metadata recorded while walking one program belongs to that
    /// program only. A reused analyzer must not apply an earlier program's
    /// field or method annotations, or its `extends` chain, to a later program
    /// that never declared them — each later program is analyzed on its own.
    #[test]
    fn edge_object_metadata_does_not_leak_between_programs() {
        // Field annotation reached through the earlier program's `extends`.
        let declarations =
            program("object Base\n    has label : number\nend\nobject Box extends Base\nend\n");
        let mut analyzer = super::Analyzer::new();
        analyzer
            .analyze(&declarations)
            .expect("the declaring program is well formed");
        let outcome = analyzer.analyze(&program("set Box.label to \"text\"\n"));
        assert!(
            outcome.is_ok(),
            "the later program has no `Box` declaration and must not inherit the earlier field type: {outcome:?}"
        );
        // Within the same program the inherited annotation is still enforced.
        let mut fresh = super::Analyzer::new();
        let combined = program(
            "object Base\n    has label : number\nend\nobject Box extends Base\nend\nset Box.label to \"text\"\n",
        );
        assert!(
            fresh.analyze(&combined).is_err(),
            "a field annotation declared in this program is still checked through `extends`"
        );

        // Method signature declared for an object of the same name earlier.
        let with_method = program(
            "object Thing\n    to can add(x : number)\n        give back x\n    end\nend\n",
        );
        let mut analyzer = super::Analyzer::new();
        analyzer
            .analyze(&with_method)
            .expect("the declaring program is well formed");
        let outcome = analyzer.analyze(&program("object Thing\nend\nsay Thing.add(\"text\")\n"));
        assert!(
            outcome.is_ok(),
            "the later program's `Thing` declares no `add` and must not inherit the earlier signature: {outcome:?}"
        );
    }

    /// Module metadata recorded while walking one program belongs to that
    /// program only: a reused analyzer must not apply an earlier program's
    /// module private-member table, aliases, or binding scopes to a later
    /// program that never imported or declared that module.
    #[test]
    fn edge_module_metadata_does_not_leak_between_programs() {
        let declarations = program(
            "module Hidden\n\
                 private to secret()\n\
                     give back 1\n\
                 end\n\
             end\n",
        );
        let mut analyzer = super::Analyzer::new();
        analyzer
            .analyze(&declarations)
            .expect("the declaring program is well formed");
        let outcome = analyzer.analyze(&program("say Hidden.secret()\n"));
        assert!(
            outcome.is_ok(),
            "the later program does not declare or import `Hidden` and must not inherit its private table: {outcome:?}"
        );
    }

    /// A session's lines share the analyzer's surviving scopes and the VM's
    /// bindings, so module metadata for names still bound must survive to the
    /// next `analyze` call: calling a module's private member on a later line
    /// is refused instead of accepted because the earlier line's metadata was
    /// cleared.
    #[test]
    fn edge_a_session_keeps_module_privacy_across_lines() {
        use std::path::Path;

        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("tmp")
            .join("analyzer_session_module_privacy");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("modules"))
            .expect("the modules directory should be creatable");
        std::fs::write(
            root.join("modules").join("Calc.rb"),
            "module Calc\n\
                 private to hidden()\n\
                     give back 1\n\
                 end\n\
                 to open()\n\
                     give back 2\n\
                 end\n\
                 export all\n\
             end\n",
        )
        .expect("the module should be writable");

        let mut session =
            super::Analyzer::with_pins(&root, crate::manifest::Pins::for_analysis(&root));
        session.refuse_underscore_binding = true;
        session
            .analyze(&program("import Calc as C\n"))
            .expect("the first line imports Calc");
        let error = session
            .analyze(&program("C.hidden()\n"))
            .expect_err("the next line must refuse Calc's private member");
        assert!(
            error
                .to_string()
                .contains("Module 'Calc' member 'hidden' is private"),
            "the session should keep the imported module's privacy: {error}"
        );

        // A module declared on an earlier line keeps its boundary too.
        let mut declared = super::Analyzer::with_bound_names(&[]);
        declared
            .analyze(&program(
                "module Hidden\n\
                     private to secret()\n\
                         give back 1\n\
                     end\n\
                     export all\n\
                 end\n",
            ))
            .expect("the module declaration should analyze");
        let error = declared
            .analyze(&program("Hidden.secret()\n"))
            .expect_err("the next line must refuse Hidden's private member");
        assert!(
            error
                .to_string()
                .contains("Module 'Hidden' member 'secret' is private"),
            "the session should keep the declared module's privacy: {error}"
        );
    }
}
