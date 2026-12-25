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
            field_types: HashMap::new(),
            object_parents: HashMap::new(),
            object_scopes: HashMap::new(),
            object_tokens: HashMap::new(),
            current_object: None,
            return_stack: Vec::new(),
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
        collect_later_names(&program.statements, &root, &mut self.pins, &mut self.later);
        self.load_annotations(program);

        for statement in &program.statements {
            self.analyze_statement(statement);
            if self.manifest_failed || self.refusal.is_some() {
                break;
            }
        }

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
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
        self.scope_ids.pop();
        self.binding_tokens.pop();
        self.typed_scopes.pop();
        self.function_signatures.pop();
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
            Expr::Call { name, .. } => self
                .function_signature(name)
                .and_then(|signature| signature.returns)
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
        self.declare_in_program_scope(name);
    }

    /// Declares a name a `constant` binds.
    ///
    /// The VM binds a constant to a global whatever scope the declaration is
    /// written in, so the analyzer does the same: `constant LIMIT to 5` inside
    /// a function body is a name of the whole program, and the second call of
    /// that body is the duplicate declaration.
    fn declare_constant(&mut self, name: &str) {
        self.declare_in_program_scope(name);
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
        for stmt in body {
            if self.stopped() {
                return;
            }
            self.analyze_statement(stmt);
        }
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
            Statement::Set { name, value } => {
                self.analyze_expr(value, &span);
                self.refuse_last_value_target(name, span);
                self.declare_assigned(name);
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
                    self.declare_assigned(name);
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
                self.declare_constant(name);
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
                self.analyze_conditional_body(body);
                self.pop_scope();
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
                self.analyze_conditional_body(body);
                self.pop_scope();
            }
            Statement::Repeat { count, body } => {
                self.analyze_expr(count, &span);
                self.push_scope();
                self.analyze_conditional_body(body);
                self.pop_scope();
            }
            Statement::While { condition, body } => {
                self.analyze_expr(condition, &span);
                self.push_scope();
                self.analyze_conditional_body(body);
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
                self.analyze_conditional_body(body);
                self.pop_scope();
                if self.stopped() {
                    return;
                }
                self.analyze_expr(condition, &span);
            }
            Statement::Break | Statement::Skip => {}
            Statement::Return(expr) | Statement::GiveBack(expr) => {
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
                params,
                body,
                needs,
                guarantees,
                ..
            } => {
                self.refuse_last_value_target(name, span);
                self.declare(name);
                self.functions.insert(name.clone(), params.clone());
                let signature = self.declared_signature(span, params);
                if let Some(scope) = self.function_signatures.last_mut() {
                    scope.insert(name.clone(), signature.clone());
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
                self.analyze_deferred_body(body);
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
                params,
                body,
                needs,
                guarantees,
                ..
            } => {
                self.refuse_last_value_target(name, span);
                let signature = self.declared_signature(span, params);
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
                self.analyze_deferred_body(body);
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
                extends,
                body,
            } => {
                self.refuse_last_value_target(name, span);
                let name_token = self.declare_binding(name);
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
    /// Only a receiver that is the object itself — `Box.add(..)`, or `this` in
    /// a method body — names an object. A list, a record, a module or any other
    /// expression has an unknown receiver type, and the gradual rule is silence
    /// rather than checking it against some unrelated object's declaration.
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
            }
            Expr::Binary { op, left, right } => {
                self.check_binary_op(op, left, right);
                self.analyze_expr(left, span);
                self.analyze_expr(right, span);
            }
            Expr::Unary { op: _, expr } => {
                self.analyze_expr(expr, span);
            }
            Expr::Call { name, args } => {
                for arg in args {
                    self.analyze_expr(arg, span);
                }
                // Function existence is checked at runtime for builtins
                if let Some(signature) = self.function_signature(name) {
                    self.check_arguments(name, &signature, args);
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
            } => {
                match &**receiver {
                    // A bare receiver may be a module rather than a variable —
                    // `json.parse` is a module function — so it is an unknown
                    // variable only when it is neither in scope nor a module.
                    Expr::Variable(name, name_span)
                        if !self.name_is_bound(name) && !stdlib::is_module(name) =>
                    {
                        self.add_unknown_variable(name, Self::name_position(name_span, span));
                    }
                    Expr::Variable(..) => {}
                    other => self.analyze_expr(other, span),
                }
                for arg in args {
                    self.analyze_expr(arg, span);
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
                    if let Some(signature) = self.resolve_method_signature(&object, method) {
                        self.check_arguments(method, &signature, args);
                    }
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
                self.analyze_deferred_body(body);
                self.return_stack.pop();
                self.pop_scope();
            }
            Expr::MightFail(inner) => self.analyze_expr(inner, span),
            Expr::Expect { actual, expected } => {
                self.analyze_expr(actual, span);
                self.analyze_expr(expected, span);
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
}

impl LaterNames {
    fn bound(&self, name: &str) -> bool {
        self.constants.contains(name) || self.imported.contains(name)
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
        | Statement::ForRange { body, .. }
        | Statement::Repeat { body, .. }
        | Statement::RepeatUntil { body, .. }
        | Statement::While { body, .. }
        | Statement::Function { body, .. }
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
        | Statement::Return(_)
        | Statement::GiveBack(_)
        | Statement::Break
        | Statement::Skip
        | Statement::Has { .. }
        | Statement::Export { .. }
        | Statement::Expr(_) => false,
    })
}

fn collect_later_names(
    statements: &[Stmt],
    root: &std::path::Path,
    pins: &mut crate::manifest::Pins,
    out: &mut LaterNames,
) {
    for stmt in statements {
        match &stmt.statement {
            Statement::Constant { name, .. } => {
                out.constants.insert(name.clone());
            }
            Statement::Import(items) => {
                for item in items {
                    // A manifest that cannot be resolved binds nothing, which is
                    // the analyzer's business at the `import` that found it and
                    // not here: this pass collects the names a program may read
                    // before the walk reaches them, and the walk is what reports
                    // the conflict.
                    let pinned = pins.module(&item.name).unwrap_or(None);
                    out.imported.extend(crate::interpreter::module_bound_names(
                        root,
                        pinned.as_deref(),
                        &item.name,
                        stmt.span,
                    ));
                }
            }
            Statement::If {
                then_branch,
                else_branch,
                ..
            } => {
                collect_later_names(then_branch, root, pins, out);
                collect_later_names(else_branch, root, pins, out);
            }
            Statement::Unless { body, .. } => {
                collect_later_names(body, root, pins, out);
            }
            Statement::ForEach { body, .. }
            | Statement::ForRange { body, .. }
            | Statement::Repeat { body, .. }
            | Statement::RepeatUntil { body, .. }
            | Statement::While { body, .. } => collect_later_names(body, root, pins, out),
            Statement::Function { body, .. }
            | Statement::Method { body, .. }
            | Statement::Object { body, .. }
            | Statement::Module { body, .. }
            | Statement::Test { body, .. }
            | Statement::Using { body, .. } => collect_later_names(body, root, pins, out),
            Statement::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                collect_later_names(body, root, pins, out);
                collect_later_names(catch_body, root, pins, out);
                collect_later_names(finally_body, root, pins, out);
            }
            Statement::When {
                arms, otherwise, ..
            } => {
                for arm in arms {
                    collect_later_names(&arm.body, root, pins, out);
                }
                if let Some(body) = otherwise {
                    collect_later_names(body, root, pins, out);
                }
            }
            Statement::Say(_)
            | Statement::Print(_)
            | Statement::Set { .. }
            | Statement::SetMultiple { .. }
            | Statement::SetProperty { .. }
            | Statement::Return(_)
            | Statement::GiveBack(_)
            | Statement::Break
            | Statement::Skip
            | Statement::Has { .. }
            | Statement::Export { .. }
            | Statement::Expr(_) => {}
        }
    }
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
