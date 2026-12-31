//! Lowering: Redblue's AST to bytecode.
//!
//! One pass, in source order, into a single instruction list per block. The
//! output is a function of the input alone — no hash-map iteration, no clock,
//! no address — so compiling the same program twice gives the same bytes.
//!
//! Names are compiled as names, not as slot numbers. That is deliberate: a
//! Redblue function closes over the scopes live where it was declared, so a
//! name has to survive into the `.rbc` for a VM to resolve it against the
//! captured scope. Resolving names to slots is a later stage and a version
//! bump.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;

use crate::error::{Error, Result, Span};
use crate::interpreter::ANONYMOUS_FUNCTION;
use crate::parser::{BinaryOp, Expr, Pattern, Program, Statement, Stmt, TypeExpr, UnaryOp};

use crate::bytecode::format::{Block, BlockKind, Chunk, Constant, Instruction, MAX_BLOCK_DEPTH};
use crate::bytecode::opcode::Opcode;
use crate::bytecode::{
    END_TRY_MARKER, MIGHT_FAIL_END_MARKER, MODULE_PROPERTY_RECEIVER_LOAD, NO_BLOCK, NO_CONST,
    SET_PROPERTY_RECEIVER_LOAD, STATEMENT_MARKER,
};

/// The name a `repeat ... times` loop counts in.
///
/// A Redblue identifier cannot contain `$`, so a name the compiler introduces
/// cannot collide with one the program declared.
const REPEAT_COUNTER: &str = "$counter";

/// The private name the compiled `using` block snapshots its resource in.
///
/// Like [`REPEAT_COUNTER`], a program cannot spell this name. The cleanup runs
/// in a `FinallyBody` block, so it reads the snapshot rather than the user's
/// `as` binding: reassigning that binding inside the body must not change which
/// resource is closed, and both engines evaluate and close the same value.
const USING_RESOURCE: &str = "$using_resource";

/// Compiles a program that has already passed the frontend.
pub fn compile(program: &Program) -> Result<Chunk> {
    let plan = GenericPlan::build(program)?;
    let mut compiler = Compiler {
        constants: Vec::new(),
        names: IndexMap::new(),
        unfoldable: HashSet::new(),
        module_receivers: collect_module_receivers(&program.statements),
        active_type_subst: HashMap::new(),
        current_object: None,
        plan,
    };

    let main = compiler.block(
        Decl {
            kind: BlockKind::Main,
            name: "main",
            arity: 0,
            params: &[],
            body: &program.statements,
            span: Span::unknown(),
        },
        0,
    )?;

    Ok(Chunk {
        constants: compiler.constants,
        main,
    })
}

/// The declaration a block is compiled from.
///
/// `main` is one of these too, which is why the compiler has one entry point
/// rather than a separate path for the program's own code.
struct Decl<'a> {
    kind: BlockKind,
    name: &'a str,
    /// How many parameters the block takes. `0` for everything but a function,
    /// method or test.
    arity: usize,
    /// The parameter names, in order. Empty for everything but a function or a
    /// method: the body reads its arguments by name, so the names have to be in
    /// the file and not only their count.
    params: &'a [String],
    body: &'a [Stmt],
    span: Span,
}

/// What a statement list is, where the answer changes what its statements cost.
///
/// The step budget is charged once per statement, and a statement is only
/// something the program *runs* when the tree-walking VM runs it. Two lists are
/// not statement lists in that sense, and the difference is the whole reason this
/// is threaded down: see [`Compiler::statement`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum BodyKind {
    /// An ordinary statement list. Every statement in it is charged.
    Statements,
    /// The direct body of a `module` declaration: the names an `export` among
    /// them publishes are read by the declaration rather than run.
    Module,
    /// The `has` fields and `to can` methods of an `object` declaration: the
    /// declaration collects them rather than running them as statements.
    ObjectDeclarations,
}

/// A generic declaration discovered before compilation: its type parameter
/// names and the body that is cloned into each specialization.
#[derive(Clone)]
struct GenericDecl {
    params: Vec<String>,
    body: Vec<Stmt>,
}

/// One concrete instantiation of a generic declaration.
#[derive(Clone)]
struct GenericSpec {
    /// The declaring object for a method specialization; `None` for functions,
    /// types and methods declared outside an object.
    owner: Option<String>,
    base: String,
    args: Vec<TypeExpr>,
    /// The call or instantiation that first introduced this specialization, so
    /// a monomorphization budget error points at the code that crossed it.
    span: Span,
}

#[derive(Clone, Copy)]
enum SpecKind {
    Function,
    Type,
    Method,
}

#[derive(Clone)]
struct SpecRef {
    kind: SpecKind,
    key: String,
}

/// All generic declarations and concrete instantiations in a program.
///
/// The plan is a fixed point: a specialization's body may itself contain a call
/// with concrete type arguments after its own type parameters are substituted,
/// and that call becomes another specialization until nothing new appears.
#[derive(Default)]
struct GenericPlan {
    functions: HashMap<String, GenericDecl>,
    types: HashMap<String, GenericDecl>,
    methods: HashMap<(Option<String>, String), Vec<GenericDecl>>,
    objects: HashSet<String>,
    /// The `extends` parent of every declared object, used to resolve a
    /// generic method call to the object that declares the method. Mirrors the
    /// analyzer's own ancestry walk.
    object_parents: HashMap<String, Option<String>>,
    /// Every method name each object declares, generic or not, so a child's
    /// non-generic method shadows an inherited generic method of the same name.
    object_methods: HashMap<String, HashSet<String>>,
    function_specs: IndexMap<String, GenericSpec>,
    type_specs: IndexMap<String, GenericSpec>,
    method_specs: IndexMap<String, GenericSpec>,
    /// The most recently introduced specialization, used to point a
    /// monomorphization budget error at the instantiation that crossed it.
    last_spec: Option<SpecRef>,
}

/// The most concrete specializations one program may generate. Monomorphizing
/// a recursive generic that grows its type arguments without bound would
/// otherwise keep discovering fresh specializations forever; the budget turns
/// that into a spanned compile error instead of an unbounded compile.
const MAX_GENERIC_SPECIALIZATIONS: usize = 128;

fn type_parameter_subst(params: &[String], args: &[TypeExpr]) -> HashMap<String, TypeExpr> {
    params.iter().cloned().zip(args.iter().cloned()).collect()
}

fn substituted_type_args(
    args: &[TypeExpr],
    subst: Option<&HashMap<String, TypeExpr>>,
) -> Vec<TypeExpr> {
    match subst {
        Some(subst) if !subst.is_empty() => args.iter().map(|ty| ty.substitute(subst)).collect(),
        _ => args.to_vec(),
    }
}

fn record_function_spec(plan: &mut GenericPlan, name: &str, args: &[TypeExpr], span: Span) {
    let Some(decl) = plan.functions.get(name) else {
        return;
    };
    if decl.params.len() != args.len() || args.iter().any(TypeExpr::contains_parameter) {
        return;
    }
    let key = TypeExpr::specialize_name(name, args);
    if !plan.function_specs.contains_key(&key) {
        plan.function_specs.insert(
            key.clone(),
            GenericSpec {
                owner: None,
                base: name.to_string(),
                args: args.to_vec(),
                span,
            },
        );
        plan.last_spec = Some(SpecRef {
            kind: SpecKind::Function,
            key,
        });
    }
}

fn record_type_spec(plan: &mut GenericPlan, name: &str, args: &[TypeExpr], span: Span) {
    let Some(decl) = plan.types.get(name) else {
        return;
    };
    if decl.params.len() != args.len() || args.iter().any(TypeExpr::contains_parameter) {
        return;
    }
    let key = TypeExpr::specialize_name(name, args);
    if !plan.type_specs.contains_key(&key) {
        plan.type_specs.insert(
            key.clone(),
            GenericSpec {
                owner: None,
                base: name.to_string(),
                args: args.to_vec(),
                span,
            },
        );
        plan.last_spec = Some(SpecRef {
            kind: SpecKind::Type,
            key,
        });
    }
}

fn method_spec_key(owner: Option<&str>, name: &str, args: &[TypeExpr]) -> String {
    let specialized = TypeExpr::specialize_name(name, args);
    match owner {
        Some(owner) => format!("{owner}::{specialized}"),
        None => specialized,
    }
}

fn method_call_owner(
    receiver: &Expr,
    current_owner: Option<&str>,
    plan: &GenericPlan,
) -> Option<String> {
    match receiver {
        Expr::TypeApplication { base, .. } => match base.as_ref() {
            Expr::Variable(name, _) => Some(name.clone()),
            _ => None,
        },
        Expr::Variable(name, _) if name == "this" => current_owner.map(str::to_string),
        Expr::Variable(name, _) if plan.objects.contains(name) => Some(name.clone()),
        _ => None,
    }
}

/// Resolves which object actually declares the generic method a call names,
/// walking the `extends` chain from the static receiver exactly as the analyzer
/// does. A method the receiver itself declares shadows any parent method of the
/// same name, whether or not it is generic.
fn resolve_method_decl_owner(
    plan: &GenericPlan,
    receiver: Option<&str>,
    name: &str,
    arity: usize,
) -> Option<Option<String>> {
    let Some(start) = receiver else {
        let decls = plan.methods.get(&(None, name.to_string()))?;
        return decls
            .iter()
            .any(|decl| decl.params.len() == arity)
            .then_some(None);
    };
    let mut seen = HashSet::new();
    let mut current = Some(start.to_string());
    while let Some(owner) = current {
        if !seen.insert(owner.clone()) {
            break;
        }
        let generic = plan.methods.get(&(Some(owner.clone()), name.to_string()));
        let declares_name = generic.is_some()
            || plan
                .object_methods
                .get(&owner)
                .is_some_and(|methods| methods.contains(name));
        if declares_name {
            return generic
                .filter(|decls| decls.iter().any(|decl| decl.params.len() == arity))
                .map(|_| Some(owner));
        }
        current = plan
            .object_parents
            .get(&owner)
            .and_then(|parent| parent.clone());
    }
    None
}

/// Records a concrete instantiation of a generic method. The declaring object
/// is part of the key so two objects with same-named generic methods do not
/// emit each other's dead specializations or share one budget entry. A call on
/// a child resolves to the ancestor that declares the method, so the emitted
/// specialization lands on that ancestor and is inherited by the child.
fn record_method_spec(
    plan: &mut GenericPlan,
    owner: Option<&str>,
    name: &str,
    args: &[TypeExpr],
    span: Span,
) {
    if args.iter().any(TypeExpr::contains_parameter) {
        return;
    }
    let Some(owner) = resolve_method_decl_owner(plan, owner, name, args.len()) else {
        return;
    };
    let key = method_spec_key(owner.as_deref(), name, args);
    if !plan.method_specs.contains_key(&key) {
        plan.method_specs.insert(
            key.clone(),
            GenericSpec {
                owner,
                base: name.to_string(),
                args: args.to_vec(),
                span,
            },
        );
        plan.last_spec = Some(SpecRef {
            kind: SpecKind::Method,
            key,
        });
    }
}

fn collect_generic_decl_in_statements(
    statements: &[Stmt],
    plan: &mut GenericPlan,
    owner: Option<&str>,
) {
    for stmt in statements {
        match &stmt.statement {
            Statement::Function {
                name,
                type_params,
                body,
                ..
            }
            | Statement::AsyncFunction {
                name,
                type_params,
                body,
                ..
            } => {
                if !type_params.is_empty() {
                    plan.functions.insert(
                        name.clone(),
                        GenericDecl {
                            params: type_params.clone(),
                            body: body.clone(),
                        },
                    );
                }
                collect_generic_decl_in_statements(body, plan, owner);
            }
            Statement::Method {
                name,
                type_params,
                body,
                ..
            } => {
                if let Some(owner) = owner {
                    plan.object_methods
                        .entry(owner.to_string())
                        .or_default()
                        .insert(name.clone());
                }
                if !type_params.is_empty() {
                    plan.methods
                        .entry((owner.map(str::to_string), name.clone()))
                        .or_default()
                        .push(GenericDecl {
                            params: type_params.clone(),
                            body: body.clone(),
                        });
                }
                collect_generic_decl_in_statements(body, plan, owner);
            }
            Statement::Object {
                name,
                type_params,
                extends,
                body,
            } => {
                plan.objects.insert(name.clone());
                plan.object_parents.insert(name.clone(), extends.clone());
                if !type_params.is_empty() {
                    plan.types.insert(
                        name.clone(),
                        GenericDecl {
                            params: type_params.clone(),
                            body: body.clone(),
                        },
                    );
                }
                collect_generic_decl_in_statements(body, plan, Some(name));
            }
            Statement::Enum {
                name,
                type_params,
                variants,
            } => {
                if !type_params.is_empty() {
                    plan.types.insert(
                        name.clone(),
                        GenericDecl {
                            params: type_params.clone(),
                            body: crate::runtime::enum_object_body(variants, stmt.span),
                        },
                    );
                }
            }
            Statement::If {
                then_branch,
                else_branch,
                ..
            } => {
                collect_generic_decl_in_statements(then_branch, plan, owner);
                collect_generic_decl_in_statements(else_branch, plan, owner);
            }
            Statement::Unless { body, .. }
            | Statement::ForEach { body, .. }
            | Statement::ParallelForEach { body, .. }
            | Statement::ForRange { body, .. }
            | Statement::Repeat { body, .. }
            | Statement::RepeatUntil { body, .. }
            | Statement::While { body, .. }
            | Statement::Using { body, .. }
            | Statement::Module { body, .. }
            | Statement::Test { body, .. } => {
                collect_generic_decl_in_statements(body, plan, owner);
            }
            Statement::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                collect_generic_decl_in_statements(body, plan, owner);
                collect_generic_decl_in_statements(catch_body, plan, owner);
                collect_generic_decl_in_statements(finally_body, plan, owner);
            }
            Statement::When {
                arms, otherwise, ..
            } => {
                for arm in arms {
                    collect_generic_decl_in_statements(&arm.body, plan, owner);
                }
                if let Some(body) = otherwise {
                    collect_generic_decl_in_statements(body, plan, owner);
                }
            }
            _ => {}
        }
    }
}

fn collect_specs_in_statements(
    statements: &[Stmt],
    subst: Option<&HashMap<String, TypeExpr>>,
    plan: &mut GenericPlan,
    owner: Option<&str>,
) {
    for stmt in statements {
        let span = stmt.span;
        match &stmt.statement {
            Statement::Say(expr)
            | Statement::Print(expr)
            | Statement::Expr(expr)
            | Statement::Set { value: expr, .. }
            | Statement::Constant { value: expr, .. }
            | Statement::SetProperty { value: expr, .. }
            | Statement::Return(Some(expr))
            | Statement::GiveBack(Some(expr)) => {
                collect_specs_in_expr(expr, subst, plan, owner, span)
            }
            Statement::Send { value, channel } => {
                collect_specs_in_expr(value, subst, plan, owner, span);
                collect_specs_in_expr(channel, subst, plan, owner, span);
            }
            Statement::SetMultiple { values, .. } => {
                for value in values {
                    collect_specs_in_expr(value, subst, plan, owner, span);
                }
            }
            Statement::If {
                condition,
                then_branch,
                else_branch,
            } => {
                collect_specs_in_expr(condition, subst, plan, owner, span);
                collect_specs_in_statements(then_branch, subst, plan, owner);
                collect_specs_in_statements(else_branch, subst, plan, owner);
            }
            Statement::Unless { condition, body } => {
                collect_specs_in_expr(condition, subst, plan, owner, span);
                collect_specs_in_statements(body, subst, plan, owner);
            }
            Statement::ForEach { iterable, body, .. }
            | Statement::ParallelForEach { iterable, body, .. } => {
                collect_specs_in_expr(iterable, subst, plan, owner, span);
                collect_specs_in_statements(body, subst, plan, owner);
            }
            Statement::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                collect_specs_in_expr(start, subst, plan, owner, span);
                collect_specs_in_expr(end, subst, plan, owner, span);
                if let Some(step) = step {
                    collect_specs_in_expr(step, subst, plan, owner, span);
                }
                collect_specs_in_statements(body, subst, plan, owner);
            }
            Statement::Repeat { count, body } => {
                collect_specs_in_expr(count, subst, plan, owner, span);
                collect_specs_in_statements(body, subst, plan, owner);
            }
            Statement::RepeatUntil {
                body, condition, ..
            } => {
                collect_specs_in_expr(condition, subst, plan, owner, span);
                collect_specs_in_statements(body, subst, plan, owner);
            }
            Statement::While { condition, body } => {
                collect_specs_in_expr(condition, subst, plan, owner, span);
                collect_specs_in_statements(body, subst, plan, owner);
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
                    collect_specs_in_expr(condition, subst, plan, owner, span);
                }
                collect_specs_in_statements(body, subst, plan, owner);
            }
            Statement::Has {
                default: Some(default),
                ..
            } => collect_specs_in_expr(default, subst, plan, owner, span),
            Statement::Object { name, body, .. } => {
                collect_specs_in_statements(body, subst, plan, Some(name));
            }
            Statement::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                collect_specs_in_statements(body, subst, plan, owner);
                collect_specs_in_statements(catch_body, subst, plan, owner);
                collect_specs_in_statements(finally_body, subst, plan, owner);
            }
            Statement::Using { resource, body, .. } => {
                collect_specs_in_expr(resource, subst, plan, owner, span);
                collect_specs_in_statements(body, subst, plan, owner);
            }
            Statement::Module { body, .. } | Statement::Test { body, .. } => {
                collect_specs_in_statements(body, subst, plan, owner);
            }
            Statement::When {
                value,
                arms,
                otherwise,
            } => {
                collect_specs_in_expr(value, subst, plan, owner, span);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        collect_specs_in_expr(guard, subst, plan, owner, span);
                    }
                    collect_specs_in_statements(&arm.body, subst, plan, owner);
                }
                if let Some(body) = otherwise {
                    collect_specs_in_statements(body, subst, plan, owner);
                }
            }
            _ => {}
        }
    }
}

fn collect_specs_in_expr(
    expr: &Expr,
    subst: Option<&HashMap<String, TypeExpr>>,
    plan: &mut GenericPlan,
    owner: Option<&str>,
    span: Span,
) {
    match expr {
        Expr::Binary { left, right, .. } => {
            collect_specs_in_expr(left, subst, plan, owner, span);
            collect_specs_in_expr(right, subst, plan, owner, span);
        }
        Expr::Unary { expr, .. } => collect_specs_in_expr(expr, subst, plan, owner, span),
        Expr::Call {
            name,
            args,
            type_args,
        } => {
            for arg in args {
                collect_specs_in_expr(arg, subst, plan, owner, span);
            }
            if !type_args.is_empty() {
                let concrete = substituted_type_args(type_args, subst);
                record_function_spec(plan, name, &concrete, span);
            }
        }
        Expr::Property { object, .. } => collect_specs_in_expr(object, subst, plan, owner, span),
        Expr::TypeApplication { base, type_args } => {
            collect_specs_in_expr(base, subst, plan, owner, span);
            if let Expr::Variable(name, name_span) = base.as_ref() {
                let concrete = substituted_type_args(type_args, subst);
                let spec_span = if name_span.is_known() {
                    *name_span
                } else {
                    span
                };
                record_type_spec(plan, name, &concrete, spec_span);
            }
        }
        Expr::MethodCall {
            receiver,
            args,
            method,
            type_args,
        } => {
            collect_specs_in_expr(receiver, subst, plan, owner, span);
            for arg in args {
                collect_specs_in_expr(arg, subst, plan, owner, span);
            }
            if !type_args.is_empty() {
                let concrete = substituted_type_args(type_args, subst);
                let call_span = match receiver.as_ref() {
                    Expr::Variable(_, receiver_span) if receiver_span.is_known() => *receiver_span,
                    Expr::TypeApplication { base, .. } => match base.as_ref() {
                        Expr::Variable(_, name_span) if name_span.is_known() => *name_span,
                        _ => span,
                    },
                    _ => span,
                };
                let call_owner = method_call_owner(receiver, owner, plan);
                record_method_spec(plan, call_owner.as_deref(), method, &concrete, call_span);
            }
        }
        Expr::Index { object, index } => {
            collect_specs_in_expr(object, subst, plan, owner, span);
            collect_specs_in_expr(index, subst, plan, owner, span);
        }
        Expr::InterpolatedText(parts) | Expr::List(parts) => {
            for part in parts {
                collect_specs_in_expr(part, subst, plan, owner, span);
            }
        }
        Expr::Record(fields) => {
            for (_, value) in fields {
                collect_specs_in_expr(value, subst, plan, owner, span);
            }
        }
        Expr::FunctionLiteral { body, .. } => collect_specs_in_statements(body, subst, plan, owner),
        Expr::Expect { actual, expected } => {
            collect_specs_in_expr(actual, subst, plan, owner, span);
            collect_specs_in_expr(expected, subst, plan, owner, span);
        }
        Expr::MightFail(inner) => collect_specs_in_expr(inner, subst, plan, owner, span),
        Expr::ChannelCreate {
            capacity: Some(capacity),
        } => collect_specs_in_expr(capacity, subst, plan, owner, span),
        Expr::ChannelReceive { channel } => {
            collect_specs_in_expr(channel, subst, plan, owner, span)
        }
        Expr::Spawn {
            call,
            span: spawn_span,
        } => collect_specs_in_expr(call, subst, plan, owner, *spawn_span),
        Expr::Await { task } => collect_specs_in_expr(task, subst, plan, owner, span),
        _ => {}
    }
}

impl GenericPlan {
    fn build(program: &Program) -> Result<Self> {
        let mut plan = Self::default();
        collect_generic_decl_in_statements(&program.statements, &mut plan, None);
        collect_specs_in_statements(&program.statements, None, &mut plan, None);
        plan.check_specialization_budget()?;
        let mut processed_functions = HashSet::new();
        let mut processed_types = HashSet::new();
        let mut processed_methods = HashSet::new();
        loop {
            let mut changed = false;
            let function_specs: Vec<(String, GenericSpec)> = plan
                .function_specs
                .iter()
                .map(|(key, spec)| (key.clone(), spec.clone()))
                .collect();
            for (key, spec) in function_specs {
                if !processed_functions.insert(key) {
                    continue;
                }
                if let Some(decl) = plan.functions.get(&spec.base).cloned() {
                    let subst = type_parameter_subst(&decl.params, &spec.args);
                    collect_specs_in_statements(&decl.body, Some(&subst), &mut plan, None);
                    changed = true;
                }
                plan.check_specialization_budget()?;
            }
            let type_specs: Vec<(String, GenericSpec)> = plan
                .type_specs
                .iter()
                .map(|(key, spec)| (key.clone(), spec.clone()))
                .collect();
            for (key, spec) in type_specs {
                if !processed_types.insert(key) {
                    continue;
                }
                if let Some(decl) = plan.types.get(&spec.base).cloned() {
                    let subst = type_parameter_subst(&decl.params, &spec.args);
                    collect_specs_in_statements(
                        &decl.body,
                        Some(&subst),
                        &mut plan,
                        Some(&spec.base),
                    );
                    changed = true;
                }
                plan.check_specialization_budget()?;
            }
            let method_specs: Vec<(String, GenericSpec)> = plan
                .method_specs
                .iter()
                .map(|(key, spec)| (key.clone(), spec.clone()))
                .collect();
            for (key, spec) in method_specs {
                if !processed_methods.insert(key) {
                    continue;
                }
                let decl_key = (spec.owner.clone(), spec.base.clone());
                let decls = plan.methods.get(&decl_key).cloned().unwrap_or_default();
                for decl in decls {
                    if decl.params.len() != spec.args.len() {
                        continue;
                    }
                    let subst = type_parameter_subst(&decl.params, &spec.args);
                    collect_specs_in_statements(
                        &decl.body,
                        Some(&subst),
                        &mut plan,
                        spec.owner.as_deref(),
                    );
                    changed = true;
                }
                plan.check_specialization_budget()?;
            }
            if !changed {
                break;
            }
        }
        Ok(plan)
    }

    fn check_specialization_budget(&self) -> Result<()> {
        let total = self.function_specs.len() + self.type_specs.len() + self.method_specs.len();
        if total <= MAX_GENERIC_SPECIALIZATIONS {
            return Ok(());
        }
        let span = self
            .last_spec
            .as_ref()
            .and_then(|spec| match spec.kind {
                SpecKind::Function => self.function_specs.get(&spec.key).map(|s| s.span),
                SpecKind::Type => self.type_specs.get(&spec.key).map(|s| s.span),
                SpecKind::Method => self.method_specs.get(&spec.key).map(|s| s.span),
            })
            .unwrap_or_else(|| Span::new(1, 1));
        Err(Error::Analyzer(
            format!(
                "generic monomorphization exceeded {MAX_GENERIC_SPECIALIZATIONS} concrete specializations; a recursive generic instantiation grows its type arguments without bound"
            ),
            span,
        ))
    }
}

struct Compiler {
    constants: Vec<Constant>,
    /// Text constants already in the pool, so a name used a hundred times is
    /// one entry and the pool is the same whichever way round the source used
    /// them.
    names: IndexMap<String, u32>,
    /// The expression nodes already found *not* to be numeric constants,
    /// keyed by the node's address for the life of one compilation. The key is
    /// only a memo key and never affects the emitted bytes.
    ///
    /// Only failures are remembered. Without the memo, a left-deep chain whose
    /// deepest node cannot fold (for example `1 / 0 + 1 + 1 …`) would be
    /// re-walked from every ancestor and make compilation quadratic in the
    /// chain length. Successes are deliberately not cached: a fully literal
    /// expression is folded from its root in one walk and then emitted as one
    /// constant, so caching every intermediate would only add work to the
    /// common case.
    ///
    /// The address is a valid key for exactly this compilation because
    /// [`compile`] borrows the `Program` immutably (`&Program`) and never
    /// clones or moves a node: every `Expr` behind these pointers keeps the
    /// same address until the cache is dropped. A future path that clones or
    /// relocates an expression while the cache is live would need an explicit
    /// node id instead.
    unfoldable: HashSet<*const Expr>,
    /// Names that can denote a module namespace: every declared `module` and
    /// every `import` name or alias. Only a property read on one of these names
    /// may lower to the flagged `LOAD` the bytecode VM uses to resolve
    /// `Module.member`; ordinary variables keep the plain load so native and
    /// JIT tiers are not forced off for every `record.field` read.
    module_receivers: HashSet<String>,
    /// Type-parameter bindings active while a monomorphized specialization is
    /// being compiled.
    active_type_subst: HashMap<String, TypeExpr>,
    /// The declared object whose body is being compiled, so method
    /// specializations are emitted only into the object that declares them.
    current_object: Option<String>,
    /// Generic declarations and the concrete instantiations reachable from
    /// the program, used to emit mangled specialized definitions.
    plan: GenericPlan,
}

/// The code buffer and position a declaration is emitted at.
struct EmitTarget<'a> {
    code: &'a mut Vec<Instruction>,
    blocks: &'a mut Vec<Block>,
    depth: usize,
    line: u32,
    column: u32,
}

/// The pieces of a generic declaration shared by its specializations.
struct GenericHeader<'a> {
    name: &'a str,
    type_params: &'a [String],
    params: &'a [String],
    body: &'a [Stmt],
    span: Span,
}

/// Collects every module name, import name and import alias in the program.
///
/// The walk is a prepass so a use written before the declaration (inside a
/// function body that runs later, or a top-level use before `import`) is still
/// recognized; membership is a conservative superset, so shadowing a name with
/// an ordinary value stays on the module-receiver path and resolves through the
/// VM's normal shadowing check.
fn collect_module_receivers(statements: &[Stmt]) -> HashSet<String> {
    let mut names = HashSet::new();
    collect_receivers_in_statements(statements, &mut names);
    names
}

fn collect_receivers_in_statements(statements: &[Stmt], names: &mut HashSet<String>) {
    for stmt in statements {
        match &stmt.statement {
            Statement::Say(expr)
            | Statement::Print(expr)
            | Statement::Expr(expr)
            | Statement::Return(Some(expr))
            | Statement::GiveBack(Some(expr)) => collect_receivers_in_expr(expr, names),
            Statement::Send { value, channel } => {
                collect_receivers_in_expr(value, names);
                collect_receivers_in_expr(channel, names);
            }
            Statement::Set { value, .. } | Statement::Constant { value, .. } => {
                collect_receivers_in_expr(value, names)
            }
            Statement::SetMultiple { values, .. } => {
                for value in values {
                    collect_receivers_in_expr(value, names);
                }
            }
            Statement::SetProperty { value, .. } => collect_receivers_in_expr(value, names),
            Statement::If {
                condition,
                then_branch,
                else_branch,
            } => {
                collect_receivers_in_expr(condition, names);
                collect_receivers_in_statements(then_branch, names);
                collect_receivers_in_statements(else_branch, names);
            }
            Statement::Unless { condition, body } => {
                collect_receivers_in_expr(condition, names);
                collect_receivers_in_statements(body, names);
            }
            Statement::ForEach { iterable, body, .. }
            | Statement::ParallelForEach { iterable, body, .. } => {
                collect_receivers_in_expr(iterable, names);
                collect_receivers_in_statements(body, names);
            }
            Statement::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                collect_receivers_in_expr(start, names);
                collect_receivers_in_expr(end, names);
                if let Some(step) = step {
                    collect_receivers_in_expr(step, names);
                }
                collect_receivers_in_statements(body, names);
            }
            Statement::Repeat { count, body } => {
                collect_receivers_in_expr(count, names);
                collect_receivers_in_statements(body, names);
            }
            Statement::RepeatUntil {
                body, condition, ..
            } => {
                collect_receivers_in_statements(body, names);
                collect_receivers_in_expr(condition, names);
            }
            Statement::While { condition, body } => {
                collect_receivers_in_expr(condition, names);
                collect_receivers_in_statements(body, names);
            }
            Statement::Break
            | Statement::Skip
            | Statement::Return(None)
            | Statement::GiveBack(None) => {}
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
            } => {
                collect_receivers_in_statements(body, names);
                for expr in needs.iter().chain(guarantees) {
                    collect_receivers_in_expr(expr, names);
                }
            }
            Statement::Method {
                body,
                needs,
                guarantees,
                ..
            } => {
                collect_receivers_in_statements(body, names);
                for expr in needs.iter().chain(guarantees) {
                    collect_receivers_in_expr(expr, names);
                }
            }
            Statement::Has { default, .. } => {
                if let Some(default) = default {
                    collect_receivers_in_expr(default, names);
                }
            }
            Statement::Object { body, .. } => collect_receivers_in_statements(body, names),
            Statement::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                collect_receivers_in_statements(body, names);
                collect_receivers_in_statements(catch_body, names);
                collect_receivers_in_statements(finally_body, names);
            }
            Statement::Using { resource, body, .. } => {
                collect_receivers_in_expr(resource, names);
                collect_receivers_in_statements(body, names);
            }
            Statement::Import(items) => {
                for item in items {
                    names.insert(item.name.clone());
                    if let Some(alias) = &item.alias {
                        names.insert(alias.clone());
                    }
                }
            }
            Statement::Module { name, body } => {
                names.insert(name.clone());
                collect_receivers_in_statements(body, names);
            }
            Statement::Enum { .. } | Statement::Export { .. } => {}
            Statement::Test { body, .. } => collect_receivers_in_statements(body, names),
            Statement::When {
                value,
                arms,
                otherwise,
            } => {
                collect_receivers_in_expr(value, names);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        collect_receivers_in_expr(guard, names);
                    }
                    collect_receivers_in_statements(&arm.body, names);
                }
                if let Some(otherwise) = otherwise {
                    collect_receivers_in_statements(otherwise, names);
                }
            }
        }
    }
}

fn collect_receivers_in_expr(expr: &Expr, names: &mut HashSet<String>) {
    match expr {
        Expr::Number(_) | Expr::Text(_) | Expr::YesNo(_) | Expr::Nothing | Expr::Variable(..) => {}
        Expr::Binary { left, right, .. } => {
            collect_receivers_in_expr(left, names);
            collect_receivers_in_expr(right, names);
        }
        Expr::Unary { expr: inner, .. } => collect_receivers_in_expr(inner, names),
        Expr::TypeApplication { base, .. } => collect_receivers_in_expr(base, names),
        Expr::Call { args, .. } => {
            for arg in args {
                collect_receivers_in_expr(arg, names);
            }
        }
        Expr::Property { object, .. } => collect_receivers_in_expr(object, names),
        Expr::MethodCall { receiver, args, .. } => {
            collect_receivers_in_expr(receiver, names);
            for arg in args {
                collect_receivers_in_expr(arg, names);
            }
        }
        Expr::Index { object, index } => {
            collect_receivers_in_expr(object, names);
            collect_receivers_in_expr(index, names);
        }
        Expr::InterpolatedText(parts) => {
            for part in parts {
                collect_receivers_in_expr(part, names);
            }
        }
        Expr::List(items) => {
            for item in items {
                collect_receivers_in_expr(item, names);
            }
        }
        Expr::Record(fields) => {
            for (_, value) in fields {
                collect_receivers_in_expr(value, names);
            }
        }
        Expr::FunctionLiteral { body, .. } => collect_receivers_in_statements(body, names),
        Expr::Expect { actual, expected } => {
            collect_receivers_in_expr(actual, names);
            collect_receivers_in_expr(expected, names);
        }
        Expr::MightFail(inner) => collect_receivers_in_expr(inner, names),
        Expr::ChannelCreate { capacity } => {
            if let Some(capacity) = capacity {
                collect_receivers_in_expr(capacity, names);
            }
        }
        Expr::ChannelReceive { channel } => collect_receivers_in_expr(channel, names),
        Expr::Spawn { call, .. } => collect_receivers_in_expr(call, names),
        Expr::Await { task } => collect_receivers_in_expr(task, names),
    }
}

impl Compiler {
    /// Interns `text` and returns its index.
    fn text(&mut self, text: &str) -> u32 {
        if let Some(index) = self.names.get(text) {
            return *index;
        }
        let index = self.constants.len() as u32;
        self.constants.push(Constant::Text(text.to_string()));
        self.names.insert(text.to_string(), index);
        index
    }

    /// Compiles a declaration into a block of its own.
    fn block(&mut self, decl: Decl<'_>, depth: usize) -> Result<Block> {
        if depth > MAX_BLOCK_DEPTH {
            return Err(Error::Parser(
                format!("program nests blocks more than {MAX_BLOCK_DEPTH} levels deep"),
                decl.span,
            ));
        }

        let mut code = Vec::new();
        let mut blocks = Vec::new();
        let reads_value = matches!(
            decl.kind,
            BlockKind::Main | BlockKind::Function | BlockKind::Method
        );
        let body_kind = match decl.kind {
            BlockKind::Module => BodyKind::Module,
            BlockKind::Object => BodyKind::ObjectDeclarations,
            _ => BodyKind::Statements,
        };
        self.statements(
            decl.body,
            &mut code,
            &mut blocks,
            depth,
            reads_value,
            body_kind,
        )?;
        self.insert_drops(&mut code, decl.kind, decl.params, decl.name);

        Ok(Block {
            name: decl.name.to_string(),
            kind: decl.kind,
            arity: decl.arity as u32,
            params: decl.params.to_vec(),
            code,
            blocks,
        })
    }

    /// Inserts a `DROP` for every local binding after its last use.
    ///
    /// The locals a block owns and the code that can hold one are the two things
    /// this needs. A function or method owns its parameters, a `catch` body owns
    /// its caught name, and every loop owns its per-turn variable — the `STORE`
    /// a backward jump lands on. A name bound with `set` is not in that list: in
    /// this language such a write resolves to an outer scope or the globals, so
    /// `DROP` (which only removes a *local* binding) would be a no-op there.
    ///
    /// A drop goes after the binding's last reference, moved later if a
    /// construct that can capture the enclosing scope — a nested declaration,
    /// `test`, `module` or `try` — comes after it. Dropping inside a loop is
    /// only allowed for that loop's own variable: its `STORE` at the loop top
    /// binds it again on the next turn, so the earlier turn can release it
    /// safely; a parameter is not rebound, so a drop inside a loop would make
    /// the next turn read a stale outer binding. Such a parameter is skipped
    /// entirely rather than moved past the loop, a conservative choice pinned
    /// by `edge_a_parameter_read_inside_a_loop_is_not_dropped_inside_it`. A
    /// loop variable whose own last use is inside its loop is skipped the same
    /// way when a later barrier pushes the boundary past the back edge: outside
    /// the loop the binding that a `DROP` would remove is the shadowed one, so
    /// `edge_a_nested_helper_disables_an_earlier_loop_variable_drop` pins it.
    ///
    /// Jump targets are rewritten around the inserted instructions. A branch
    /// that names a boundary where drops go in lands on the first of those
    /// drops, not after them: the boundary is the point the binding is dead on
    /// every path that reaches it, so a path that jumps there must release it
    /// too. Landing on a `DROP` whose binding is already gone (a loop's next
    /// turn rebinds before it runs) is a no-op. A drop that would split a run
    /// of consecutive `STORE`s is moved to the end of that run: those stores
    /// are one multiple assignment and the VM rolls them back as a unit. The
    /// loop-containment check runs after that move, so a run that crosses a
    /// loop boundary cannot carry a drop into a loop that does not own it.
    fn insert_drops(
        &mut self,
        code: &mut Vec<Instruction>,
        kind: BlockKind,
        params: &[String],
        name: &str,
    ) {
        // A module's names are its exports and an object body's are collected by
        // the declaration, so neither owns bindings this pass may release.
        if matches!(kind, BlockKind::Module | BlockKind::Object) {
            return;
        }

        let mut candidates: Vec<u32> = Vec::new();
        if matches!(kind, BlockKind::Function | BlockKind::Method) {
            for param in params {
                if let Some(index) = self.names.get(param) {
                    candidates.push(*index);
                }
            }
        }
        if kind == BlockKind::CatchBody && !name.is_empty() {
            if let Some(index) = self.names.get(name) {
                candidates.push(*index);
            }
        }

        // A backward jump marks a loop, and the `STORE` it lands on (for the
        // sequence loops) is that loop's variable.
        let mut loops: Vec<(usize, usize, u32)> = Vec::new();
        for (index, instruction) in code.iter().enumerate() {
            if matches!(instruction.opcode, Opcode::Jump | Opcode::JumpIfFalse)
                && (instruction.arg as usize) < index
            {
                let top = instruction.arg as usize;
                let variable = code
                    .get(top)
                    .filter(|header| header.opcode == Opcode::Store)
                    .map_or(NO_CONST, |header| header.arg);
                loops.push((top, index, variable));
                if variable != NO_CONST {
                    candidates.push(variable);
                }
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        if candidates.is_empty() {
            return;
        }

        // A `try` can be observed by its `catch`/`finally` bodies, which are
        // separate blocks: a drop may not move before the region closes, so the
        // boundary is raised to the end of every protected region in the block.
        // A nested declaration or `test`/`module` captures the enclosing scope
        // when it is emitted, so a drop is conservatively delayed past the last
        // such construct in the block: a later declaration may close over the
        // binding even though its body does not appear in this block's `LOAD`s.
        // This can push a drop past the end of the block for a function that
        // declares a helper at its bottom, leaving the binding to frame
        // teardown, which is the safe direction. For a loop variable whose
        // last use is inside its loop it pushes the drop past the back edge,
        // and the containment check below then skips the drop rather than
        // releasing the outer binding the loop shadowed.
        let mut barrier = 0usize;
        for (index, instruction) in code.iter().enumerate() {
            if matches!(
                instruction.opcode,
                Opcode::DefFunction
                    | Opcode::DefMethod
                    | Opcode::DefObject
                    | Opcode::Test
                    | Opcode::Module
            ) || (instruction.opcode == Opcode::Nop && instruction.arg == END_TRY_MARKER)
            {
                barrier = barrier.max(index + 1);
            }
        }

        let mut drops: Vec<Vec<u32>> = vec![Vec::new(); code.len() + 1];
        for key in candidates {
            let candidate_name = match self.constants.get(key as usize) {
                Some(Constant::Text(name)) => Some(name.as_str()),
                _ => None,
            };
            let last = code
                .iter()
                .enumerate()
                .filter(|(_, instruction)| match instruction.opcode {
                    // A parameter can be read as a value (`LOAD`/`STORE`/
                    // `DECLARE_CONST`) or named directly as a callee (`CALL`),
                    // and a dotted `CALL_METHOD` resolves its receiver name
                    // against the local scope rather than loading it.
                    Opcode::Load | Opcode::Store | Opcode::DeclareConst | Opcode::Call => {
                        instruction.arg == key
                    }
                    Opcode::CallMethod => {
                        match (candidate_name, self.constants.get(instruction.arg as usize)) {
                            (Some(name), Some(Constant::Text(dotted))) => dotted
                                .split_once('.')
                                .is_some_and(|(receiver, _)| receiver == name),
                            _ => false,
                        }
                    }
                    _ => false,
                })
                .map(|(index, _)| index + 1)
                .max();
            let Some(last) = last else {
                continue;
            };
            let mut boundary = last.max(barrier);
            if boundary > code.len() {
                continue;
            }
            // Do not break a multiple-assignment run: the VM treats consecutive
            // stores as one unit and rolls them back together.
            while boundary < code.len() && code[boundary].opcode == Opcode::Store {
                boundary += 1;
            }
            // The run extension above can move the boundary past a loop's top or
            // back edge, so containment is checked *after* it: a drop may only
            // land inside the loop whose own variable it releases.
            //
            // A loop variable is only safe to release inside its own loop: the
            // `STORE` at the top of the next turn binds it again, so the turn's
            // value can be released at the bottom. Past the back edge the
            // iteration scope is gone — `leave_loop` truncates it — so the
            // innermost binding of that name is the one the loop shadowed, and a
            // `DROP` there would remove the outer value instead. A barrier that
            // pushes the boundary out of the loop (a nested declaration after
            // the loop, a protected region) therefore skips the drop rather than
            // moving it, the same conservative direction as a parameter read
            // inside another loop. A last use *after* the loop is different: it
            // reads the post-loop binding, which is what a `DROP` there removes,
            // so that release is kept.
            let owner = loops
                .iter()
                .filter(|(_, _, variable)| *variable == key)
                .max_by_key(|(top, _, _)| *top);
            match loops
                .iter()
                .filter(|(top, back, _)| *top <= boundary && boundary <= *back)
                .max_by_key(|(top, _, _)| *top)
            {
                Some(&(_, _, variable)) => {
                    if variable != key {
                        continue;
                    }
                }
                None => {
                    if let Some(&(_, back, _)) = owner {
                        if last <= back {
                            continue;
                        }
                    }
                }
            }
            drops[boundary].push(key);
        }

        if drops.iter().all(Vec::is_empty) {
            return;
        }

        let length = code.len();
        let mut positions = vec![0u32; length + 1];
        let mut rewritten = Vec::with_capacity(length + drops.iter().map(Vec::len).sum::<usize>());
        for index in 0..=length {
            // The map names the first drop inserted at this boundary, so a jump
            // targeting it executes the release rather than skipping it. Every
            // edge into the boundary therefore drops the binding, which is what
            // "after the last use" means; a path where the binding is already
            // gone runs `DROP` as the no-op it is.
            positions[index] = rewritten.len() as u32;
            for key in &drops[index] {
                let line = if index == 0 { 0 } else { code[index - 1].line };
                let column = if index == 0 {
                    0
                } else {
                    code[index - 1].column
                };
                rewritten.push(Instruction {
                    opcode: Opcode::Drop,
                    arg: *key,
                    aux: 0,
                    line,
                    column,
                });
            }
            if index < length {
                rewritten.push(code[index]);
            }
        }
        for instruction in &mut rewritten {
            if matches!(
                instruction.opcode,
                Opcode::Jump | Opcode::JumpIfFalse | Opcode::MightFail
            ) {
                let target = instruction.arg as usize;
                if target <= length {
                    instruction.arg = positions[target];
                }
            }
        }
        *code = rewritten;
    }

    /// Compiles a compiler-generated cleanup block for a `using` statement.
    ///
    /// The instructions are the same block shape as a `try ... finally`, but
    /// its synthetic close is not charged to the step budget: the tree-walking
    /// VM runs the close as part of the `using` statement itself.
    ///
    /// The private snapshot is loaded while its MATCH scope is still open, then
    /// both MATCH scopes are closed *before* the fallible `USING_CLOSE` call so
    /// a failing close cannot skip the pops and leak stale bindings. The loaded
    /// value stays on the operand stack across the `END_MATCH` instructions.
    fn nested_cleanup(
        &mut self,
        scope_closes: u32,
        span: Span,
        depth: usize,
        blocks: &mut Vec<Block>,
    ) -> Result<u32> {
        if depth + 1 > MAX_BLOCK_DEPTH {
            return Err(Error::Parser(
                format!("program nests blocks more than {MAX_BLOCK_DEPTH} levels deep"),
                span,
            ));
        }
        let line = span.line as u32;
        let column = span.column as u32;
        let mut code = Vec::new();
        let inner = Vec::new();
        let snapshot = self.text(USING_RESOURCE);
        emit(&mut code, Opcode::Load, snapshot, 0, line, column);
        // A `using` block closes the MATCH scopes it opened here, in the
        // cleanup that runs on every exit — normal completion, return, loop
        // exit and failure. They run before the fallible close call, so even a
        // close that fails has already popped both scopes.
        for _ in 0..scope_closes {
            emit(&mut code, Opcode::EndMatch, 0, 0, line, column);
        }
        let close = self.text(crate::stdlib::USING_CLOSE);
        emit(&mut code, Opcode::Call, close, 1, line, column);
        // The cleanup's value is discarded: the statement's result is
        // `nothing`, exactly as the tree-walking VM's `using` answers.
        emit(&mut code, Opcode::Pop, 0, 0, line, column);
        self.insert_drops(&mut code, BlockKind::FinallyBody, &[], "");
        let block = Block {
            name: String::new(),
            kind: BlockKind::FinallyBody,
            arity: 0,
            params: Vec::new(),
            code,
            blocks: inner,
        };
        let index = blocks.len() as u32;
        blocks.push(block);
        Ok(index)
    }

    /// Compiles a nested declaration, adds it to `blocks` and returns its
    /// index.
    ///
    /// The index is what the parent instruction carries, so `blocks` is in the
    /// order the compiler emitted the bodies in.
    fn nested(&mut self, decl: Decl<'_>, depth: usize, blocks: &mut Vec<Block>) -> Result<u32> {
        let block = self.block(decl, depth + 1)?;
        let index = blocks.len() as u32;
        blocks.push(block);
        Ok(index)
    }

    /// Compiles `body` into `code`.
    ///
    /// `reads_value` says whether the block this body goes into has its value
    /// read by anybody. A call's is — it is what the call returns — and so is
    /// the program's own. An `if` branch, a loop body, a `catch` body, an
    /// `object` body and a `module` body are statements, and a statement
    /// consumes whatever it produced, so those compile with `reads_value` false.
    ///
    /// Before this was threaded, a branch's last statement left a value behind
    /// for its enclosing block, which then left it behind in turn. Nothing
    /// noticed, because the frame that finally discarded the stack also
    /// discarded the answer to what a program was worth.
    ///
    /// `body_kind` says what `body` is, where that decides whether its statements
    /// are charged a step; see [`BodyKind`] and [`Compiler::statement`].
    fn statements(
        &mut self,
        body: &[Stmt],
        code: &mut Vec<Instruction>,
        blocks: &mut Vec<Block>,
        depth: usize,
        reads_value: bool,
        body_kind: BodyKind,
    ) -> Result<()> {
        for stmt in body {
            self.statement(stmt, code, blocks, depth, reads_value, body_kind)?;
        }
        Ok(())
    }

    /// `reads_value` says whether the block `stmt` is in has its value read; see
    /// [`Compiler::statements`].
    ///
    /// The marker goes in before the statement's own instructions and is the only
    /// place the step budget is charged, so the file counts one step per
    /// statement — the unit the tree-walking VM charges — instead of one per
    /// instruction. Without it the same program reached the budget at different
    /// points on the two engines, and so was stopped by different limits.
    ///
    /// The statements the tree-walking VM does *not* charge are the ones it never
    /// runs as statements, because the declaration they belong to reads them
    /// instead. There are two kinds, and `body_kind` is what tells them from an
    /// ordinary statement:
    ///
    /// - an `export` in the direct body of a `module` declaration. That VM reads
    ///   the names when the declaration runs and skips `execute_statement` for
    ///   them. Charging one here made a module body cost more on this engine than
    ///   on the other by its number of `export`s. An `export` anywhere else is
    ///   still charged: outside a declaration the tree-walking VM runs it as an
    ///   ordinary statement.
    /// - a `has` field or a `to can` method inside an `object` declaration.
    ///   `declare_object` collects both with a bare `evaluate` and
    ///   `make_function`, so only the `object` statement itself costs a step
    ///   there. Charging one per declaration made an object cost more here than on
    ///   the other by its number of fields plus its number of methods, so the
    ///   same program was stopped by the budget at a different statement — the
    ///   divergence this phase exists to close. A `has` outside a declaration is
    ///   still charged, and still fails at runtime on both engines.
    ///
    /// The statements that follow the declarations in an object body are *not* in
    /// this list: the compiler splits that body in two (see `Statement::Object`),
    /// and the other half compiles into the enclosing block, where every statement
    /// of it is charged, exactly as `declare_object` charges the `run_block` it
    /// puts them through.
    fn statement(
        &mut self,
        stmt: &Stmt,
        code: &mut Vec<Instruction>,
        blocks: &mut Vec<Block>,
        depth: usize,
        reads_value: bool,
        body_kind: BodyKind,
    ) -> Result<()> {
        let line = stmt.span.line as u32;
        let column = stmt.span.column as u32;
        let charges_step = match body_kind {
            BodyKind::Statements => true,
            BodyKind::Module => !matches!(&stmt.statement, Statement::Export { .. }),
            BodyKind::ObjectDeclarations => !matches!(
                &stmt.statement,
                Statement::Has { .. } | Statement::Method { .. }
            ),
        };
        if charges_step {
            emit(code, Opcode::Nop, STATEMENT_MARKER, 0, line, column);
        }

        match &stmt.statement {
            Statement::Say(expr) => {
                self.expr(expr, code, blocks, depth, line, column)?;
                emit(code, Opcode::Say, 0, 0, line, column);
            }
            Statement::Print(expr) => {
                self.expr(expr, code, blocks, depth, line, column)?;
                emit(code, Opcode::Print, 0, 0, line, column);
            }
            Statement::Send { value, channel } => {
                // `send <value> to <channel>` evaluates its value before its
                // channel; the bytecode VM swaps the `$channel.send` operands
                // back to the handle-then-value order of the runtime primitive.
                self.expr(value, code, blocks, depth, line, column)?;
                self.expr(channel, code, blocks, depth, line, column)?;
                let name = self.text(&format!("{}.send", crate::channel::NATIVE_SYNTAX_RECEIVER));
                emit(code, Opcode::CallMethod, name, 2, line, column);
                if !reads_value {
                    emit(code, Opcode::Pop, 0, 0, line, column);
                }
            }
            Statement::Expr(expr) => {
                self.expr(expr, code, blocks, depth, line, column)?;
                // A block whose value nobody reads is a statement, and a
                // statement consumes what it produced; `POP` is how the file
                // says so. Every expression leaves one value — an `expect`
                // answers `nothing` on both VMs — so the discard is the same
                // for each of them.
                if !reads_value {
                    emit(code, Opcode::Pop, 0, 0, line, column);
                }
            }
            Statement::Set { name, value } => {
                self.expr(value, code, blocks, depth, line, column)?;
                let name = self.text(name);
                emit(code, Opcode::Store, name, 0, line, column);
            }
            Statement::SetMultiple { names, values } => {
                for value in values {
                    self.expr(value, code, blocks, depth, line, column)?;
                }
                for name in names.iter().rev() {
                    let name = self.text(name);
                    emit(code, Opcode::Store, name, 0, line, column);
                }
            }
            // `constant` is its own opcode, not the `STORE` a `set` compiles to: the
            // name is read-only, and the file has to say so for an interpreter
            // to enforce it. A `STORE` naming a constant is what the
            // tree-walking VM refuses at runtime and what `DECLARE_CONST`
            // declares in the file.
            Statement::Constant { name, value } => {
                self.expr(value, code, blocks, depth, line, column)?;
                let name = self.text(name);
                emit(code, Opcode::DeclareConst, name, 0, line, column);
            }
            Statement::SetProperty {
                object: object_name,
                property,
                value,
            } => {
                let object = self.text(object_name);
                emit(
                    code,
                    Opcode::Load,
                    object,
                    SET_PROPERTY_RECEIVER_LOAD,
                    line,
                    column,
                );
                self.expr(value, code, blocks, depth, line, column)?;
                let target = self.text(&format!("{object_name}.{property}"));
                emit(code, Opcode::SetProperty, target, 0, line, column);
            }
            Statement::If {
                condition,
                then_branch,
                else_branch,
            } => {
                // A condition written as `yes` or `no` already says which
                // branch runs, so only that branch is compiled. Removing the
                // other one cannot leave a jump pointing at an instruction that
                // is no longer there: no jump has been emitted yet, and the
                // branch that is kept is compiled in place of the whole `if`.
                //
                // Any other condition is a value the program has to compute —
                // `if f() then` is the reason this is only a literal — so it is
                // compiled as it was.
                if let Expr::YesNo(taken) = condition {
                    let branch = if *taken { then_branch } else { else_branch };
                    self.statements(branch, code, blocks, depth, false, BodyKind::Statements)?;
                } else {
                    self.expr(condition, code, blocks, depth, line, column)?;
                    // The `end` of an `if` with no `else` is where a false
                    // condition lands, so there is one jump either way.
                    let to_else = jump(code, Opcode::JumpIfFalse, line, column);
                    self.statements(
                        then_branch,
                        code,
                        blocks,
                        depth,
                        false,
                        BodyKind::Statements,
                    )?;
                    if else_branch.is_empty() {
                        patch_here(code, to_else);
                    } else {
                        let to_end = jump(code, Opcode::Jump, line, column);
                        let else_start = code.len() as u32;
                        patch(code, to_else, else_start);
                        self.statements(
                            else_branch,
                            code,
                            blocks,
                            depth,
                            false,
                            BodyKind::Statements,
                        )?;
                        patch_here(code, to_end);
                    }
                }
            }
            Statement::Unless { condition, body } => {
                self.expr(condition, code, blocks, depth, line, column)?;
                // There is no `JumpIfTrue`, so the condition is negated and the
                // existing jump runs the body exactly when it was false. The
                // `end` of a one-branch block is that jump's landing pad.
                emit(code, Opcode::Not, 0, 0, line, column);
                let to_end = jump(code, Opcode::JumpIfFalse, line, column);
                self.statements(body, code, blocks, depth, false, BodyKind::Statements)?;
                patch_here(code, to_end);
            }
            Statement::When {
                value,
                arms,
                otherwise,
            } => {
                // The subject is evaluated once and left on the operand stack
                // for the arms to peek at. Keeping it there rather than in a
                // hidden binding means a recursive call cannot overwrite the
                // subject of an arm that is still running, a `break` drops it
                // with the loop's own operand stack, and a frame that returns
                // gives it back with the frame.
                self.expr(value, code, blocks, depth, line, column)?;

                let mut to_done = Vec::new();
                for arm in arms {
                    // `MATCH` peeks at the subject, opens a scope of its own,
                    // binds the names the pattern matched there, and pushes
                    // whether the pattern fit. Every path out of the arm closes
                    // that scope with `END_MATCH`, so the scope stack is balanced
                    // whether the arm is taken, its guard refuses, or its
                    // pattern misses. The subject stays under it all, and is
                    // popped only once the statement has chosen its path.
                    let pattern = self.constant(Constant::Pattern(arm.pattern.clone()));
                    emit(code, Opcode::Match, pattern, 0, line, column);
                    let mut to_fail = vec![jump(code, Opcode::JumpIfFalse, line, column)];
                    if let Some(guard) = &arm.guard {
                        self.expr(guard, code, blocks, depth, line, column)?;
                        to_fail.push(jump(code, Opcode::JumpIfFalse, line, column));
                    }
                    self.statements(&arm.body, code, blocks, depth, false, BodyKind::Statements)?;
                    emit(code, Opcode::EndMatch, 0, 0, line, column);
                    emit(code, Opcode::Pop, 0, 0, line, column);
                    to_done.push(jump(code, Opcode::Jump, line, column));
                    let fail = code.len() as u32;
                    for jump_to_fail in to_fail {
                        patch(code, jump_to_fail, fail);
                    }
                    emit(code, Opcode::EndMatch, 0, 0, line, column);
                }

                // No arm was taken; the subject is the only value left on this
                // statement's stack and is dropped before its fallback.
                emit(code, Opcode::Pop, 0, 0, line, column);
                match otherwise {
                    Some(body) => {
                        self.statements(body, code, blocks, depth, false, BodyKind::Statements)?;
                    }
                    // No arm matched and there is no `otherwise`: the statement
                    // fails rather than quietly producing `nothing`.
                    None => emit(code, Opcode::MatchFail, 0, 0, line, column),
                }

                for jump_to_done in to_done {
                    patch_here(code, jump_to_done);
                }
            }
            Statement::ForEach {
                variable,
                iterable,
                body,
            } => {
                self.expr(iterable, code, blocks, depth, line, column)?;
                emit(code, Opcode::GetIter, 0, 0, line, column);
                let top = code.len() as u32;
                let variable = self.text(variable);
                emit(code, Opcode::Store, variable, 0, line, column);
                self.statements(body, code, blocks, depth, false, BodyKind::Statements)?;
                emit(code, Opcode::Jump, top, 0, line, column);
            }
            Statement::ParallelForEach {
                variable,
                iterable,
                body,
            } => {
                let call = Expr::MethodCall {
                    receiver: Box::new(Expr::Variable(
                        crate::parallel::NATIVE_SYNTAX_RECEIVER.to_string(),
                        stmt.span,
                    )),
                    method: "for_each".to_string(),
                    args: vec![
                        iterable.clone(),
                        Expr::FunctionLiteral {
                            params: vec![variable.clone()],
                            body: body.clone(),
                        },
                    ],
                    type_args: Vec::new(),
                };
                self.expr(&call, code, blocks, depth, line, column)?;
                if !reads_value {
                    emit(code, Opcode::Pop, 0, 0, line, column);
                }
            }
            Statement::ForRange {
                variable,
                start,
                end,
                step,
                body,
            } => {
                self.expr(start, code, blocks, depth, line, column)?;
                self.expr(end, code, blocks, depth, line, column)?;
                let arity = match step {
                    Some(step) => {
                        self.expr(step, code, blocks, depth, line, column)?;
                        3
                    }
                    None => 2,
                };
                emit(code, Opcode::GetRange, 0, arity, line, column);
                let top = code.len() as u32;
                let variable = self.text(variable);
                emit(code, Opcode::Store, variable, 0, line, column);
                self.statements(body, code, blocks, depth, false, BodyKind::Statements)?;
                emit(code, Opcode::Jump, top, 0, line, column);
            }
            Statement::Repeat { count, body } => {
                self.expr(count, code, blocks, depth, line, column)?;
                emit(code, Opcode::GetRange, 0, 1, line, column);
                let top = code.len() as u32;
                let counter = self.text(REPEAT_COUNTER);
                emit(code, Opcode::Store, counter, 0, line, column);
                self.statements(body, code, blocks, depth, false, BodyKind::Statements)?;
                emit(code, Opcode::Jump, top, 0, line, column);
            }
            Statement::While { condition, body } => {
                let top = code.len() as u32;
                self.expr(condition, code, blocks, depth, line, column)?;
                let to_end = jump(code, Opcode::JumpIfFalse, line, column);
                self.statements(body, code, blocks, depth, false, BodyKind::Statements)?;
                emit(code, Opcode::Jump, top, 0, line, column);
                patch_here(code, to_end);
            }
            // `repeat ... until <condition>`: the body, then the condition, then a
            // jump back to the top of the loop when the condition is false. The
            // loop's `top` is a filler, which is what the VM charges a turn at —
            // the same point in a turn the tree-walking VM charges, before the
            // body runs — and what a `skip` jumps to.
            Statement::RepeatUntil {
                body,
                condition,
                condition_span,
            } => {
                let top = code.len() as u32;
                emit(code, Opcode::Nop, 0, 0, line, column);
                self.statements(body, code, blocks, depth, false, BodyKind::Statements)?;
                // The condition and the jump that reads it belong to the `until`
                // line rather than to the `repeat` above them, so both are
                // compiled with the condition's own line and a failure in the
                // condition is reported where it was written.
                let condition_line = condition_span.line as u32;
                let condition_column = condition_span.column as u32;
                self.expr(
                    condition,
                    code,
                    blocks,
                    depth,
                    condition_line,
                    condition_column,
                )?;
                emit(
                    code,
                    Opcode::JumpIfFalse,
                    top,
                    0,
                    condition_line,
                    condition_column,
                );
            }
            Statement::Break => emit(code, Opcode::Break, 0, 0, line, column),
            Statement::Skip => emit(code, Opcode::Skip, 0, 0, line, column),
            Statement::Return(expr) | Statement::GiveBack(expr) => {
                match expr {
                    Some(expr) => self.expr(expr, code, blocks, depth, line, column)?,
                    None => {
                        let nothing = self.constant(Constant::Nothing);
                        emit(code, Opcode::PushConst, nothing, 0, line, column);
                    }
                }
                emit(code, Opcode::Return, 0, 0, line, column);
            }
            Statement::Function {
                name,
                type_params,
                params,
                body,
                cache,
                needs,
                guarantees,
                visibility: _,
            } => {
                if !needs.is_empty() || !guarantees.is_empty() {
                    return Err(Error::Parser(
                        "function contracts are not supported by the bytecode compiler yet"
                            .to_string(),
                        stmt.span,
                    ));
                }
                let block = self.nested(
                    Decl {
                        kind: BlockKind::Function,
                        name,
                        arity: params.len(),
                        params,
                        body,
                        span: stmt.span,
                    },
                    depth,
                    blocks,
                )?;
                emit(
                    code,
                    Opcode::DefFunction,
                    block,
                    params.len() as u32,
                    line,
                    column,
                );
                let stored = self.text(name);
                emit(code, Opcode::Store, stored, 0, line, column);
                {
                    let mut out = EmitTarget {
                        code,
                        blocks,
                        depth,
                        line,
                        column,
                    };
                    let header = GenericHeader {
                        name,
                        type_params,
                        params,
                        body,
                        span: stmt.span,
                    };
                    self.emit_function_specializations(&header, &mut out, false)?;
                }
                // The decoration is a call rather than a field on the block, so
                // the `.rbc` format does not change: a compiled declaration is
                // still the same instructions followed by a call that records
                // the cache under the name just bound. The tree-walking VM
                // records it directly when it runs the declaration.
                //
                // An ordinary declaration emits nothing extra. `DEF_FUNCTION`
                // drops any cache an earlier declaration of the same name left
                // behind, so the bytes of an ordinary function are unchanged and
                // the stored `.rbc` files keep their shape.
                if let Some(capacity) = cache {
                    let declared = self.text(name);
                    let capacity = self.constant(Constant::Number(*capacity as f64));
                    emit(code, Opcode::PushConst, declared, 0, line, column);
                    emit(code, Opcode::PushConst, capacity, 0, line, column);
                    let declare = self.text(crate::stdlib::LRU_CACHE_DECLARE);
                    emit(code, Opcode::Call, declare, 2, line, column);
                    emit(code, Opcode::Pop, 0, 0, line, column);
                }
            }
            Statement::AsyncFunction {
                name,
                type_params,
                params,
                body,
                cache,
                needs,
                guarantees,
                ..
            } => {
                if !needs.is_empty() || !guarantees.is_empty() {
                    return Err(Error::Parser(
                        crate::fiber::ASYNC_CONTRACTS_UNSUPPORTED.to_string(),
                        stmt.span,
                    ));
                }
                let block = self.nested(
                    Decl {
                        kind: BlockKind::Function,
                        name,
                        arity: params.len(),
                        params,
                        body,
                        span: stmt.span,
                    },
                    depth,
                    blocks,
                )?;
                emit(
                    code,
                    Opcode::DefFunction,
                    block,
                    params.len() as u32,
                    line,
                    column,
                );
                let stored = self.text(name);
                emit(code, Opcode::Store, stored, 0, line, column);
                {
                    let mut out = EmitTarget {
                        code,
                        blocks,
                        depth,
                        line,
                        column,
                    };
                    let header = GenericHeader {
                        name,
                        type_params,
                        params,
                        body,
                        span: stmt.span,
                    };
                    self.emit_function_specializations(&header, &mut out, true)?;
                }
                if let Some(capacity) = cache {
                    let declared = self.text(name);
                    let capacity = self.constant(Constant::Number(*capacity as f64));
                    emit(code, Opcode::PushConst, declared, 0, line, column);
                    emit(code, Opcode::PushConst, capacity, 0, line, column);
                    let declare = self.text(crate::stdlib::LRU_CACHE_DECLARE);
                    emit(code, Opcode::Call, declare, 2, line, column);
                    emit(code, Opcode::Pop, 0, 0, line, column);
                }
                let declared = self.text(name);
                emit(code, Opcode::PushConst, declared, 0, line, column);
                let declare = self.text(crate::stdlib::ASYNC_DECLARE);
                emit(code, Opcode::Call, declare, 1, line, column);
                emit(code, Opcode::Pop, 0, 0, line, column);
            }
            Statement::Method {
                name,
                type_params,
                params,
                body,
                cache,
                needs,
                guarantees,
                ..
            } => {
                if !needs.is_empty() || !guarantees.is_empty() {
                    return Err(Error::Parser(
                        "method contracts are not supported by the bytecode compiler yet"
                            .to_string(),
                        stmt.span,
                    ));
                }
                let block = self.nested(
                    Decl {
                        kind: BlockKind::Method,
                        name,
                        arity: params.len(),
                        params,
                        body,
                        span: stmt.span,
                    },
                    depth,
                    blocks,
                )?;
                emit(
                    code,
                    Opcode::DefMethod,
                    block,
                    params.len() as u32,
                    line,
                    column,
                );
                {
                    let mut out = EmitTarget {
                        code,
                        blocks,
                        depth,
                        line,
                        column,
                    };
                    let header = GenericHeader {
                        name,
                        type_params,
                        params,
                        body,
                        span: stmt.span,
                    };
                    self.emit_method_specializations(&header, &mut out)?;
                }
                // A method inside an object is stored on the type rather than
                // bound to a name, so its cache is attached after the object is
                // registered; see `Statement::Object` below. One written outside
                // an object is an ordinary binding, so the same declaration
                // call a decorated function uses reaches it by name.
                if !matches!(body_kind, BodyKind::ObjectDeclarations) {
                    if let Some(capacity) = cache {
                        let declared = self.text(name);
                        let capacity = self.constant(Constant::Number(*capacity as f64));
                        emit(code, Opcode::PushConst, declared, 0, line, column);
                        emit(code, Opcode::PushConst, capacity, 0, line, column);
                        let declare = self.text(crate::stdlib::LRU_CACHE_DECLARE);
                        emit(code, Opcode::Call, declare, 2, line, column);
                        emit(code, Opcode::Pop, 0, 0, line, column);
                    }
                }
            }
            Statement::Has { name, default } => {
                // The initial value is compiled in front of the declaration
                // that consumes it, so a `default` may be any expression
                // rather than only a literal the pool could hold. A field with
                // no `default` is initialised to `nothing`, which is what the
                // tree-walking VM gives it.
                match default {
                    Some(expr) => self.expr(expr, code, blocks, depth, line, column)?,
                    None => {
                        let nothing = self.constant(Constant::Nothing);
                        emit(code, Opcode::PushConst, nothing, 0, line, column);
                    }
                }
                let name = self.text(name);
                emit(code, Opcode::DefField, name, 0, line, column);
            }
            Statement::Object {
                name,
                type_params,
                extends,
                body,
            } => {
                let previous_object = self.current_object.replace(name.clone());
                let mut out = EmitTarget {
                    code,
                    blocks,
                    depth,
                    line,
                    column,
                };
                let result = self
                    .compile_object(name, extends.as_deref(), body, stmt.span, &mut out)
                    .and_then(|()| {
                        let header = GenericHeader {
                            name,
                            type_params,
                            params: &[],
                            body,
                            span: stmt.span,
                        };
                        self.emit_type_specializations(&header, extends.as_deref(), &mut out)
                    });
                self.current_object = previous_object;
                result?;
            }
            Statement::Enum {
                name,
                type_params,
                variants,
            } => {
                let body = crate::runtime::enum_object_body(variants, stmt.span);
                let mut out = EmitTarget {
                    code,
                    blocks,
                    depth,
                    line,
                    column,
                };
                self.compile_object(name, None, &body, stmt.span, &mut out)?;
                let header = GenericHeader {
                    name,
                    type_params,
                    params: &[],
                    body: &body,
                    span: stmt.span,
                };
                self.emit_type_specializations(&header, None, &mut out)?;
            }
            Statement::Using {
                resource,
                name,
                body,
            } => {
                // Read the resource once and bind it in two MATCH scopes: the
                // outer one snapshots the value under a name the program cannot
                // spell so the cleanup closes exactly what was opened even if
                // the body reassigns `name`, and the inner one binds `name` for
                // the body. Both scopes are closed by the `END_MATCH` pair in
                // the cleanup, which runs on every exit path.
                self.expr(resource, code, blocks, depth, line, column)?;
                let snapshot =
                    self.constant(Constant::Pattern(Pattern::Bind(USING_RESOURCE.to_string())));
                emit(code, Opcode::Match, snapshot, 0, line, column);
                // `MATCH` leaves the subject under its answer; drop the answer
                // and match the same subject again for the user's binding.
                emit(code, Opcode::Pop, 0, 0, line, column);
                let pattern = self.constant(Constant::Pattern(Pattern::Bind(name.clone())));
                emit(code, Opcode::Match, pattern, 0, line, column);
                // Drop the second answer and the subject before the protected
                // body, so the operand stack is empty when the cleanup frame is
                // entered.
                emit(code, Opcode::Pop, 0, 0, line, column);
                emit(code, Opcode::Pop, 0, 0, line, column);
                let finally = self.nested_cleanup(2, stmt.span, depth, blocks)?;
                emit(code, Opcode::Try, NO_BLOCK, finally, line, column);
                self.statements(body, code, blocks, depth, false, BodyKind::Statements)?;
                emit(code, Opcode::Nop, END_TRY_MARKER, 0, line, column);
            }
            Statement::Try {
                body,
                catch_var,
                catch_kind,
                catch_body,
                finally_body,
            } => {
                // Handlers become blocks of their own, so the protected code
                // stays a straight run of instructions with no jump patching.
                let catch = if catch_var.is_some() || !catch_body.is_empty() {
                    let name = catch_var.clone().unwrap_or_default();
                    // A typed handler's kind travels in the catch block's
                    // parameter list, which is empty for every other block of
                    // this kind. The VM reads it where `TRY` installs the
                    // handler, and a catch body is entered by that handler and
                    // not by a call, so a parameter here binds nothing: it is
                    // metadata, and the alternative — a new operand on `TRY` —
                    // would change what every `.rbc` written so far decodes as.
                    let kind: Vec<String> = match catch_kind {
                        Some(kind) => vec![kind.name().to_string()],
                        None => Vec::new(),
                    };
                    self.nested(
                        Decl {
                            kind: BlockKind::CatchBody,
                            name: &name,
                            arity: 0,
                            params: &kind,
                            body: catch_body,
                            span: stmt.span,
                        },
                        depth,
                        blocks,
                    )?
                } else {
                    NO_BLOCK
                };
                let finally = if finally_body.is_empty() {
                    NO_BLOCK
                } else {
                    self.nested(
                        Decl {
                            kind: BlockKind::FinallyBody,
                            name: "",
                            arity: 0,
                            params: &[],
                            body: finally_body,
                            span: stmt.span,
                        },
                        depth,
                        blocks,
                    )?
                };
                emit(code, Opcode::Try, catch, finally, line, column);
                self.statements(body, code, blocks, depth, false, BodyKind::Statements)?;
                // The marked `NOP` closes the protected region: it is where the
                // handlers are popped and the `finally` runs, whether or not the
                // protected code failed. See `Opcode::Nop` and
                // `END_TRY_MARKER`; the operand is what tells it apart from the
                // filler the same byte is everywhere else.
                emit(code, Opcode::Nop, END_TRY_MARKER, 0, line, column);
            }
            Statement::Import(items) => {
                for item in items {
                    let module = self.text(&item.name);
                    // The name the import binds is a second operand rather than
                    // left to the `STORE` that follows: the importer has to know
                    // *which* name it bound to resolve a call through the alias,
                    // and the `STORE` is the importer's own binding, not the
                    // import's. An import with no alias binds its module's own
                    // name, so the operand is never reserved.
                    let bound = self.text(item.alias.as_ref().unwrap_or(&item.name));
                    emit(code, Opcode::Import, module, bound, line, column);
                    emit(code, Opcode::Store, bound, 0, line, column);
                }
            }
            Statement::Module { name, body, .. } => {
                // The declaration is a block of its own, run in a scope and a
                // frame of its own — a `set` inside a module is the module's name,
                // not a name of the program that declared it.
                let mut module_body = Block {
                    name: name.to_string(),
                    kind: BlockKind::Module,
                    arity: 0,
                    params: Vec::new(),
                    code: Vec::new(),
                    blocks: Vec::new(),
                };
                // What the declaration publishes is emitted *in front of* the body,
                // so a jump inside the body still points at the instruction it was
                // compiled for: nothing is inserted after the body was compiled.
                self.module_exports(name, stmt.span, body, &mut module_body.code, line, column)?;
                if depth >= MAX_BLOCK_DEPTH {
                    return Err(Error::Parser(
                        format!("program nests blocks more than {MAX_BLOCK_DEPTH} levels deep"),
                        stmt.span,
                    ));
                }
                self.statements(
                    body,
                    &mut module_body.code,
                    &mut module_body.blocks,
                    depth + 1,
                    false,
                    BodyKind::Module,
                )?;
                let index = blocks.len() as u32;
                blocks.push(module_body);
                emit(code, Opcode::Module, index, 0, line, column);
            }
            // An `export` outside a module declaration publishes nothing: there is
            // no module for it to publish into, and the tree-walking VM says so
            // rather than recording it. Inside one, the names are compiled by
            // `Compiler::module_exports` into the run of `EXPORT`s the module's
            // body block opens with, which is where the `MODULE` reads them.
            Statement::Export { .. } => {}
            Statement::Test { name, body } => {
                let block = self.nested(
                    Decl {
                        kind: BlockKind::Test,
                        name,
                        arity: 0,
                        params: &[],
                        body,
                        span: stmt.span,
                    },
                    depth,
                    blocks,
                )?;
                emit(code, Opcode::Test, block, 0, line, column);
            }
        }

        Ok(())
    }

    /// Compiles one expression into `code`.
    ///
    /// `blocks` is the enclosing block's own list of nested declarations and
    /// `depth` is how many blocks deep it sits; both are threaded here because
    /// an expression can be a *function literal*, which is a declaration that
    /// happens to be written where a value goes. Everything else in the
    /// expression grammar is a value already and needs neither.
    fn expr(
        &mut self,
        expr: &Expr,
        code: &mut Vec<Instruction>,
        blocks: &mut Vec<Block>,
        depth: usize,
        line: u32,
        column: u32,
    ) -> Result<()> {
        match expr {
            Expr::Number(n) => {
                let index = self.constant(Constant::Number(*n));
                emit(code, Opcode::PushConst, index, 0, line, column);
            }
            Expr::Text(text) => {
                let index = self.constant(Constant::Text(text.clone()));
                emit(code, Opcode::PushConst, index, 0, line, column);
            }
            Expr::YesNo(b) => {
                let index = self.constant(Constant::YesNo(*b));
                emit(code, Opcode::PushConst, index, 0, line, column);
            }
            Expr::Nothing => {
                let index = self.constant(Constant::Nothing);
                emit(code, Opcode::PushConst, index, 0, line, column);
            }
            Expr::TypeApplication { base, type_args } => {
                if let Expr::Variable(name, _) = base.as_ref() {
                    let concrete: Vec<TypeExpr> = type_args
                        .iter()
                        .map(|ty| ty.substitute(&self.active_type_subst))
                        .collect();
                    let target = if concrete.iter().any(TypeExpr::contains_parameter) {
                        name.clone()
                    } else {
                        TypeExpr::specialize_name(name, &concrete)
                    };
                    let target = self.text(&target);
                    emit(code, Opcode::Load, target, 0, line, column);
                } else {
                    self.expr(base, code, blocks, depth, line, column)?;
                }
            }
            Expr::Variable(name, _) => {
                let name = self.text(name);
                emit(code, Opcode::Load, name, 0, line, column);
            }
            Expr::Binary { op, left, right } => {
                // A binary expression whose two sides are both numeric
                // literals is worth a constant, not two pushes and an
                // instruction. The result is folded here rather than at run
                // time, so the file already holds the answer and a `2 + 3`
                // costs one `PUSH_CONST` instead of three instructions.
                //
                // Only the five arithmetic operators `+`, `-`, `*`, `/` and
                // `mod` are folded. A division or remainder by zero is left in
                // the file, because the tree-walking VM refuses it at run time
                // and folding it would either turn an error into a value or
                // move the error to compile time; a result that is not finite
                // is left in the file for the same reason.
                if let Some(value) = self.fold_numeric(op, left, right) {
                    let index = self.constant(Constant::Number(value));
                    emit(code, Opcode::PushConst, index, 0, line, column);
                } else {
                    self.expr(left, code, blocks, depth, line, column)?;
                    self.expr(right, code, blocks, depth, line, column)?;
                    emit(code, binary_opcode(op), 0, 0, line, column);
                }
            }
            Expr::Unary { op, expr: inner } => {
                self.expr(inner, code, blocks, depth, line, column)?;
                emit(
                    code,
                    match op {
                        UnaryOp::Neg => Opcode::Neg,
                        UnaryOp::Not => Opcode::Not,
                    },
                    0,
                    0,
                    line,
                    column,
                );
            }
            Expr::Call {
                name,
                args,
                type_args,
            } => {
                for arg in args {
                    self.expr(arg, code, blocks, depth, line, column)?;
                }
                let callee = self.resolved_call_name(name, type_args);
                let name = self.text(&callee);
                emit(code, Opcode::Call, name, args.len() as u32, line, column);
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
                type_args,
            } => {
                // A receiver that is a plain name is not loaded: `CALL_METHOD`
                // already carries `receiver.method`, and resolves it against the
                // receiver's *name*. Loading it would ask for a binding that
                // need not exist — `json.parse` names a module, and `json` is
                // never a variable. A receiver that is an expression is loaded,
                // because the value is what says whether it is an object at all.
                if !matches!(
                    receiver.as_ref(),
                    Expr::Variable(..) | Expr::TypeApplication { .. }
                ) {
                    self.expr(receiver, code, blocks, depth, line, column)?;
                }
                for arg in args {
                    self.expr(arg, code, blocks, depth, line, column)?;
                }
                let name = self.method_name(receiver, method, type_args);
                emit(
                    code,
                    Opcode::CallMethod,
                    name,
                    args.len() as u32,
                    line,
                    column,
                );
            }
            Expr::Property { object, property } => {
                match object.as_ref() {
                    Expr::Variable(name, _) if self.module_receivers.contains(name) => {
                        let name = self.text(name);
                        emit(
                            code,
                            Opcode::Load,
                            name,
                            MODULE_PROPERTY_RECEIVER_LOAD,
                            line,
                            column,
                        );
                    }
                    _ => self.expr(object, code, blocks, depth, line, column)?,
                }
                let property = self.text(property);
                emit(code, Opcode::LoadProperty, property, 0, line, column);
            }
            Expr::Index { object, index } => {
                self.expr(object, code, blocks, depth, line, column)?;
                self.expr(index, code, blocks, depth, line, column)?;
                emit(code, Opcode::Index, 0, 0, line, column);
            }
            Expr::InterpolatedText(parts) => {
                for part in parts {
                    self.expr(part, code, blocks, depth, line, column)?;
                }
                emit(code, Opcode::BuildText, parts.len() as u32, 0, line, column);
            }
            Expr::List(items) => {
                for item in items {
                    self.expr(item, code, blocks, depth, line, column)?;
                }
                emit(code, Opcode::BuildList, items.len() as u32, 0, line, column);
            }
            Expr::Record(fields) => {
                for (key, value) in fields {
                    let key = self.text(key);
                    emit(code, Opcode::PushConst, key, 0, line, column);
                    self.expr(value, code, blocks, depth, line, column)?;
                }
                emit(
                    code,
                    Opcode::BuildRecord,
                    fields.len() as u32,
                    0,
                    line,
                    column,
                );
            }
            Expr::ChannelCreate { capacity } => {
                let arity = if let Some(capacity) = capacity {
                    self.expr(capacity, code, blocks, depth, line, column)?;
                    1
                } else {
                    0
                };
                let name = self.text(&format!(
                    "{}.create",
                    crate::channel::NATIVE_SYNTAX_RECEIVER
                ));
                emit(code, Opcode::CallMethod, name, arity, line, column);
            }
            Expr::ChannelReceive { channel } => {
                self.expr(channel, code, blocks, depth, line, column)?;
                let name = self.text(&format!(
                    "{}.receive",
                    crate::channel::NATIVE_SYNTAX_RECEIVER
                ));
                emit(code, Opcode::CallMethod, name, 1, line, column);
            }
            Expr::Spawn { call, span } => match call.as_ref() {
                Expr::Call {
                    name,
                    args,
                    type_args,
                } => {
                    for arg in args {
                        self.expr(arg, code, blocks, depth, line, column)?;
                    }
                    let resolved = self.resolved_call_name(name, type_args);
                    let target = self.text(&resolved);
                    emit(code, Opcode::PushConst, target, 0, line, column);
                    let spawn = self.text(crate::stdlib::SPAWN_CALL);
                    emit(
                        code,
                        Opcode::Call,
                        spawn,
                        (args.len() + 1) as u32,
                        line,
                        column,
                    );
                }
                Expr::MethodCall {
                    receiver,
                    method,
                    args,
                    ..
                } => {
                    let Expr::Variable(receiver_name, _) = receiver.as_ref() else {
                        // Unreachable: the parser rejects a non-name receiver
                        // when it builds `Expr::Spawn`, before codegen runs.
                        return Err(Error::Parser(
                            crate::fiber::SPAWN_CALL_SHAPE_ERROR.to_string(),
                            *span,
                        ));
                    };
                    for arg in args {
                        self.expr(arg, code, blocks, depth, line, column)?;
                    }
                    let receiver = self.text(receiver_name);
                    emit(code, Opcode::PushConst, receiver, 0, line, column);
                    let method = self.text(method);
                    emit(code, Opcode::PushConst, method, 0, line, column);
                    let spawn = self.text(crate::stdlib::SPAWN_METHOD_CALL);
                    emit(
                        code,
                        Opcode::Call,
                        spawn,
                        (args.len() + 2) as u32,
                        line,
                        column,
                    );
                }
                _ => {
                    // Unreachable: the parser requires a call shape for
                    // `Expr::Spawn`, before codegen runs.
                    return Err(Error::Parser(
                        crate::fiber::SPAWN_CALL_SHAPE_ERROR.to_string(),
                        *span,
                    ));
                }
            },
            Expr::Await { task } => {
                self.expr(task, code, blocks, depth, line, column)?;
                let await_name = self.text(crate::stdlib::AWAIT_TASK);
                emit(code, Opcode::Call, await_name, 1, line, column);
            }
            Expr::Expect { actual, expected } => {
                self.expr(actual, code, blocks, depth, line, column)?;
                self.expr(expected, code, blocks, depth, line, column)?;
                emit(code, Opcode::Expect, 0, 0, line, column);
            }
            // `might fail <call>`: a guard, the call, the marker that takes the
            // guard away again on the path where nothing failed, a jump over the
            // recovery, and the recovery itself — which pushes `nothing` and is
            // where the guard sends the instruction pointer when the call failed.
            //
            // The recovery is compiled here rather than in a block of its own
            // because it is one instruction and needs none of a frame's scope.
            Expr::MightFail(inner) => {
                let guard = jump(code, Opcode::MightFail, line, column);
                self.expr(inner, code, blocks, depth, line, column)?;
                emit(code, Opcode::Nop, MIGHT_FAIL_END_MARKER, 0, line, column);
                let over = jump(code, Opcode::Jump, line, column);
                let recovery = code.len() as u32;
                let nothing = self.constant(Constant::Nothing);
                emit(code, Opcode::PushConst, nothing, 0, line, column);
                patch_here(code, over);
                patch(code, guard, recovery);
            }
            // A literal is a declaration written where a value goes, so it
            // compiles to a block of its own and leaves the closure it names on
            // the stack — which is exactly what the enclosing expression wants
            // to read. `DEF_FUNCTION` pushes and the `STORE` that follows it in
            // the statement path is the only thing that pops: a literal has no
            // name to bind, so nothing follows, and the closure *is* the value.
            //
            // The block is named [`ANONYMOUS_FUNCTION`] and has the kind of a
            // function, so a call-depth failure reached through one reports the
            // same name the tree-walking VM reports. Both spellings SPEC.md
            // gives a literal — the one-line `to (x) give back x * 2` and the
            // block closed by its own `end` — arrive here as this one node.
            Expr::FunctionLiteral { params, body } => {
                let block = self.nested(
                    Decl {
                        kind: BlockKind::Function,
                        name: ANONYMOUS_FUNCTION,
                        arity: params.len(),
                        params,
                        body,
                        span: Span::unknown(),
                    },
                    depth,
                    blocks,
                )?;
                emit(
                    code,
                    Opcode::DefFunction,
                    block,
                    params.len() as u32,
                    line,
                    column,
                );
            }
        }

        Ok(())
    }

    fn constant(&mut self, constant: Constant) -> u32 {
        let index = self.constants.len() as u32;
        self.constants.push(constant);
        index
    }

    /// Emits the run of `EXPORT`s a `module NAME ... end` declaration opens
    /// with: one per name it publishes.
    ///
    /// The names are decided here, from the same two rules the tree-walking VM
    /// reads them with —
    /// [`module_exports`](crate::parser::module_exports) for the names the
    /// `export` statements accumulate and
    /// [`module_declared_names`](crate::parser::module_declared_names) for what
    /// the module defines — so the file says what that VM would have said for
    /// itself. `export all` is expanded to one `EXPORT` per declared
    /// name rather than written as a flag: the names are in the file either way,
    /// and this way a reader of the disassembly sees the list the declaration
    /// publishes.
    ///
    /// An `export` naming a name the module does not define is written with the
    /// reserved `NO_CONST` in its second operand, which is what a VM refuses
    /// rather than publishes. The refusal is *not* made here: the tree-walking
    /// VM reports it when the declaration runs, as a runtime error naming the
    /// module, so refusing it here would answer a different question at a
    /// different time.
    fn module_exports(
        &mut self,
        module: &str,
        span: crate::Span,
        body: &[Stmt],
        code: &mut Vec<Instruction>,
        line: u32,
        column: u32,
    ) -> Result<()> {
        let Some((names, all)) = crate::parser::module_exports(body) else {
            // No `export` at all: the module publishes nothing, which is not an
            // error.
            return Ok(());
        };
        let declared = crate::parser::module_declared_names(body);
        let objects = crate::parser::module_object_names(body);
        let private = crate::parser::module_private_names(body);
        // Every explicit name is validated even when `export all` also appears:
        // `all` supersedes which names are published, not whether an explicit
        // export is allowed to name a private or non-exportable declaration.
        for exported in &names {
            if declared.contains(exported) && private.contains(exported) {
                // The tree-walking VM refuses this when the declaration
                // runs, with these exact words; a compiled file has no
                // tree left to ask, so the refusal is made here.
                return Err(Error::Runtime(
                    format!("Module '{module}' exports '{exported}', which is private"),
                    span,
                ));
            }
            if !declared.contains(exported) && objects.contains(exported) {
                return Err(Error::Runtime(
                    format!(
                        "Module '{module}' exports '{exported}', which is an object declaration and cannot be exported"
                    ),
                    span,
                ));
            }
        }
        // `export all` names nothing, so the list it publishes is the declared
        // one minus what the module marked `private` — which is what the
        // tree-walking VM publishes for it. A private declaration is the
        // module's own and a blanket export cannot take it out of the module.
        let names = if all {
            let mut published: Vec<String> = declared
                .iter()
                .filter(|member| !private.contains(member))
                .cloned()
                .collect();
            // An explicit name the module does not define still carries
            // `NO_CONST` so the VM refuses it when the declaration runs, exactly
            // as it does without `export all`.
            for exported in names {
                if !declared.contains(&exported) && !objects.contains(&exported) {
                    published.push(exported);
                }
            }
            published
        } else {
            names
        };
        for name in names {
            let known =
                declared.iter().any(|declared| declared == &name) && !private.contains(&name);
            let index = self.text(&name);
            emit(
                code,
                Opcode::Export,
                index,
                if known { 0 } else { NO_CONST },
                line,
                column,
            );
        }
        Ok(())
    }

    /// Compiles one `object` (or lowered `enum`) declaration: the field and
    /// method declarations become the type block, and any other statements in
    /// the body run after the name is bound.
    fn compile_object(
        &mut self,
        name: &str,
        extends: Option<&str>,
        body: &[Stmt],
        span: Span,
        out: &mut EmitTarget<'_>,
    ) -> Result<()> {
        let depth = out.depth;
        let line = out.line;
        let column = out.column;
        let code = &mut *out.code;
        let blocks = &mut *out.blocks;
        let (declarations, rest): (Vec<Stmt>, Vec<Stmt>) = body.iter().cloned().partition(|stmt| {
            matches!(
                stmt.statement,
                Statement::Has { .. } | Statement::Method { .. }
            )
        });
        let cached_methods: Vec<(String, usize)> = declarations
            .iter()
            .filter_map(|stmt| match &stmt.statement {
                Statement::Method {
                    name,
                    cache: Some(capacity),
                    ..
                } => Some((name.clone(), *capacity)),
                _ => None,
            })
            .collect();
        let block = self.nested(
            Decl {
                kind: BlockKind::Object,
                name,
                arity: 0,
                params: &[],
                body: &declarations,
                span,
            },
            depth,
            blocks,
        )?;
        let parent = match extends {
            Some(parent) => self.text(parent),
            None => NO_CONST,
        };
        emit(code, Opcode::DefObject, block, parent, line, column);
        let stored = self.text(name);
        emit(code, Opcode::Store, stored, 0, line, column);
        for (method, capacity) in cached_methods {
            let object = self.text(name);
            let method = self.text(&method);
            let capacity = self.constant(Constant::Number(capacity as f64));
            emit(code, Opcode::PushConst, object, 0, line, column);
            emit(code, Opcode::PushConst, method, 0, line, column);
            emit(code, Opcode::PushConst, capacity, 0, line, column);
            let declare = self.text(crate::stdlib::LRU_CACHE_DECLARE_METHOD);
            emit(code, Opcode::Call, declare, 3, line, column);
            emit(code, Opcode::Pop, 0, 0, line, column);
        }
        self.statements(&rest, code, blocks, depth, false, BodyKind::Statements)?;
        Ok(())
    }

    /// Compiles a mangled specialized definition for every concrete
    /// instantiation of a generic function declaration.
    fn emit_function_specializations(
        &mut self,
        header: &GenericHeader<'_>,
        out: &mut EmitTarget<'_>,
        async_function: bool,
    ) -> Result<()> {
        if header.type_params.is_empty() {
            return Ok(());
        }
        let specs: Vec<(String, Vec<TypeExpr>)> = self
            .plan
            .function_specs
            .iter()
            .filter(|(_, spec)| {
                spec.base == header.name && spec.args.len() == header.type_params.len()
            })
            .map(|(key, spec)| (key.clone(), spec.args.clone()))
            .collect();
        let depth = out.depth;
        let line = out.line;
        let column = out.column;
        let code = &mut *out.code;
        let blocks = &mut *out.blocks;
        for (mangled, args) in specs {
            let subst = type_parameter_subst(header.type_params, &args);
            let previous = std::mem::replace(&mut self.active_type_subst, subst);
            let block = self.nested(
                Decl {
                    kind: BlockKind::Function,
                    name: &mangled,
                    arity: header.params.len(),
                    params: header.params,
                    body: header.body,
                    span: header.span,
                },
                depth,
                blocks,
            )?;
            self.active_type_subst = previous;
            emit(
                code,
                Opcode::DefFunction,
                block,
                header.params.len() as u32,
                line,
                column,
            );
            let stored = self.text(&mangled);
            emit(code, Opcode::Store, stored, 0, line, column);
            if async_function {
                let declared = self.text(&mangled);
                emit(code, Opcode::PushConst, declared, 0, line, column);
                let declare = self.text(crate::stdlib::ASYNC_DECLARE);
                emit(code, Opcode::Call, declare, 1, line, column);
                emit(code, Opcode::Pop, 0, 0, line, column);
            }
        }
        Ok(())
    }

    /// Compiles mangled specialized method blocks for concrete instantiations
    /// of a generic method declaration.
    fn emit_method_specializations(
        &mut self,
        header: &GenericHeader<'_>,
        out: &mut EmitTarget<'_>,
    ) -> Result<()> {
        if header.type_params.is_empty() {
            return Ok(());
        }
        let specs: Vec<(String, Vec<TypeExpr>)> = self
            .plan
            .method_specs
            .values()
            .filter(|spec| {
                spec.owner.as_deref() == self.current_object.as_deref()
                    && spec.base == header.name
                    && spec.args.len() == header.type_params.len()
            })
            .map(|spec| {
                (
                    TypeExpr::specialize_name(&spec.base, &spec.args),
                    spec.args.clone(),
                )
            })
            .collect();
        let depth = out.depth;
        let line = out.line;
        let column = out.column;
        let code = &mut *out.code;
        let blocks = &mut *out.blocks;
        for (mangled, args) in specs {
            let mut subst = self.active_type_subst.clone();
            subst.extend(type_parameter_subst(header.type_params, &args));
            let previous = std::mem::replace(&mut self.active_type_subst, subst);
            let block = self.nested(
                Decl {
                    kind: BlockKind::Method,
                    name: &mangled,
                    arity: header.params.len(),
                    params: header.params,
                    body: header.body,
                    span: header.span,
                },
                depth,
                blocks,
            )?;
            self.active_type_subst = previous;
            emit(
                code,
                Opcode::DefMethod,
                block,
                header.params.len() as u32,
                line,
                column,
            );
        }
        Ok(())
    }

    /// Compiles a mangled specialized object (or lowered enum) declaration for
    /// every concrete instantiation of a generic type declaration.
    fn emit_type_specializations(
        &mut self,
        header: &GenericHeader<'_>,
        extends: Option<&str>,
        out: &mut EmitTarget<'_>,
    ) -> Result<()> {
        if header.type_params.is_empty() {
            return Ok(());
        }
        let specs: Vec<(String, Vec<TypeExpr>)> = self
            .plan
            .type_specs
            .iter()
            .filter(|(_, spec)| {
                spec.base == header.name && spec.args.len() == header.type_params.len()
            })
            .map(|(key, spec)| (key.clone(), spec.args.clone()))
            .collect();
        for (mangled, args) in specs {
            let subst = type_parameter_subst(header.type_params, &args);
            let previous = std::mem::replace(&mut self.active_type_subst, subst);
            self.compile_object(&mangled, extends, header.body, header.span, out)?;
            self.active_type_subst = previous;
        }
        Ok(())
    }

    /// The specialized name for a call with explicit type arguments, or the
    /// base name when there are none or a parameter is still unresolved.
    fn resolved_call_name(&self, name: &str, type_args: &[TypeExpr]) -> String {
        if type_args.is_empty() {
            return name.to_string();
        }
        let concrete: Vec<TypeExpr> = type_args
            .iter()
            .map(|ty| ty.substitute(&self.active_type_subst))
            .collect();
        if concrete.iter().any(TypeExpr::contains_parameter) {
            name.to_string()
        } else {
            TypeExpr::specialize_name(name, &concrete)
        }
    }

    /// The name a `CALL_METHOD` carries: the dotted `receiver.method` when the
    /// receiver is a name, and the bare method name when it is not.
    ///
    /// The receiver's *name* is what a method call is resolved against, not the
    /// value the receiver happens to hold: `files.read` is the builtin
    /// `files_read` because the receiver is called `files`, and the same spelling
    /// is how `Counter.bump` finds a method on a declared type. A file that
    /// carried only the value would say `read` and leave both of those
    /// unresolvable. A receiver that is an expression rather than a name cannot
    /// be resolved that way, so a bare method name is how the file says so — and
    /// the runtime answers the one call the language has for such a receiver,
    /// `[1, 2, 3].map(f)`, and refuses the rest; see
    /// [`crate::bytecode::vm::BytecodeVm::call_method`].
    fn method_name(&mut self, receiver: &Expr, method: &str, type_args: &[TypeExpr]) -> u32 {
        let resolved_method = if type_args.is_empty() {
            method.to_string()
        } else {
            let concrete: Vec<TypeExpr> = type_args
                .iter()
                .map(|ty| ty.substitute(&self.active_type_subst))
                .collect();
            if concrete.iter().any(TypeExpr::contains_parameter) {
                method.to_string()
            } else {
                TypeExpr::specialize_name(method, &concrete)
            }
        };
        match receiver {
            Expr::Variable(name, _) => self.text(&format!("{name}.{resolved_method}")),
            Expr::TypeApplication {
                base,
                type_args: receiver_args,
            } => {
                if let Expr::Variable(name, _) = base.as_ref() {
                    let concrete: Vec<TypeExpr> = receiver_args
                        .iter()
                        .map(|ty| ty.substitute(&self.active_type_subst))
                        .collect();
                    let target = if concrete.iter().any(TypeExpr::contains_parameter) {
                        name.clone()
                    } else {
                        TypeExpr::specialize_name(name, &concrete)
                    };
                    self.text(&format!("{target}.{resolved_method}"))
                } else {
                    self.text(&resolved_method)
                }
            }
            _ => self.text(&resolved_method),
        }
    }

    /// The value of a binary arithmetic expression whose two sides are both
    /// numeric constants, or `None` when it must stay a run-time operation.
    ///
    /// Only `+`, `-`, `*`, `/` and `mod` over numbers are folded. Division and
    /// remainder by zero are refused at run time by the tree-walking VM, so they
    /// are not folded here; neither is a result the `Value::number` constructor
    /// would refuse for being infinite or NaN. The recursive calls mean a chain
    /// like `1 + 2 - 3 * 4` folds to one constant without the parser having to
    /// flatten it.
    fn fold_numeric(&mut self, op: &BinaryOp, left: &Expr, right: &Expr) -> Option<f64> {
        let left = self.numeric_constant(left)?;
        let right = self.numeric_constant(right)?;
        let value = match op {
            BinaryOp::Add => left + right,
            BinaryOp::Sub => left - right,
            BinaryOp::Mul => left * right,
            BinaryOp::Div => {
                if right == 0.0 {
                    return None;
                }
                left / right
            }
            BinaryOp::Mod => {
                if right == 0.0 {
                    return None;
                }
                left % right
            }
            _ => return None,
        };
        if value.is_finite() {
            Some(value)
        } else {
            None
        }
    }

    /// The number an expression is already worth, if it is one.
    fn numeric_constant(&mut self, expr: &Expr) -> Option<f64> {
        if let Expr::Number(value) = expr {
            return Some(*value);
        }
        let key = expr as *const Expr;
        if self.unfoldable.contains(&key) {
            return None;
        }
        let value = match expr {
            Expr::Binary { op, left, right } => self.fold_numeric(op, left, right),
            _ => None,
        };
        if value.is_none() {
            self.unfoldable.insert(key);
        }
        value
    }
}

fn binary_opcode(op: &BinaryOp) -> Opcode {
    match op {
        BinaryOp::Add => Opcode::Add,
        BinaryOp::Sub => Opcode::Sub,
        BinaryOp::Mul => Opcode::Mul,
        BinaryOp::Div => Opcode::Div,
        BinaryOp::Mod => Opcode::Mod,
        BinaryOp::Equal => Opcode::Equal,
        BinaryOp::NotEqual => Opcode::NotEqual,
        BinaryOp::Less => Opcode::Less,
        BinaryOp::LessEqual => Opcode::LessEqual,
        BinaryOp::Greater => Opcode::Greater,
        BinaryOp::GreaterEqual => Opcode::GreaterEqual,
        BinaryOp::And => Opcode::And,
        BinaryOp::Or => Opcode::Or,
        BinaryOp::In => Opcode::In,
    }
}

fn emit(code: &mut Vec<Instruction>, opcode: Opcode, arg: u32, aux: u32, line: u32, column: u32) {
    code.push(Instruction {
        opcode,
        arg,
        aux,
        line,
        column,
    });
}

/// Appends a jump whose target is not known yet and returns the index to patch.
fn jump(code: &mut Vec<Instruction>, opcode: Opcode, line: u32, column: u32) -> usize {
    emit(code, opcode, 0, 0, line, column);
    code.len() - 1
}

/// Points a jump at `target`, which is the offset of an instruction in the
/// same block.
fn patch(code: &mut [Instruction], at: usize, target: u32) {
    code[at].arg = target;
}

/// Points a jump at the next instruction to be emitted.
fn patch_here(code: &mut [Instruction], at: usize) {
    let end = code.len() as u32;
    patch(code, at, end);
}
