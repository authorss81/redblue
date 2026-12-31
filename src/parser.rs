use crate::error::{Error, Result, Span};
use crate::failure::FailureKind;
use crate::lexer::{Token, TokenKind};
use std::cell::Cell;
use std::rc::Rc;

#[derive(Debug, Clone)]
pub enum Expr {
    // Literals
    Number(f64),
    Text(String),
    YesNo(bool),
    Nothing,

    // Variables
    //
    // The name and the position it was written at. The span is what makes
    // `Unknown variable 'x'` point at `x` rather than at the statement that
    // read it: every other expression here is carried around for what it
    // evaluates to, and a name is carried around for being the name.
    Variable(String, Span),

    // Binary operations
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },

    // Unary operations
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },

    // Function call (`type_args` is non-empty for explicit generic
    // instantiation such as `identity<number>(5)`).
    Call {
        name: String,
        args: Vec<Expr>,
        type_args: Vec<TypeExpr>,
    },

    // Property access
    Property {
        object: Box<Expr>,
        property: String,
    },

    // Generic type application used as a receiver: `Box<number>` or
    // `Box of number` before a dot (`Box<number>.create(1)`).
    TypeApplication {
        base: Box<Expr>,
        type_args: Vec<TypeExpr>,
    },

    // receiver.method(args) — a call on a value, as opposed to the bare
    // `name(args)` of [`Expr::Call`]. The runtime reads it as an object method
    // and, for a receiver that names no object, as a module function.
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        args: Vec<Expr>,
        type_args: Vec<TypeExpr>,
    },

    // Index access
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
    },

    // String interpolation
    InterpolatedText(Vec<Expr>),

    // List literal
    List(Vec<Expr>),

    // Record literal
    Record(Vec<(String, Expr)>),

    // to (x, y) ... end — a function literal, so an anonymous function is a
    // value rather than a declaration. `docs/GRAMMAR.md` § 6 and SPEC.md
    // § First-Class Functions.
    FunctionLiteral {
        params: Vec<String>,
        body: Vec<Stmt>,
    },

    // expect expression to be expected_value
    Expect {
        actual: Box<Expr>,
        expected: Box<Expr>,
    },

    // might fail <call> — a call whose failure is discarded, yielding `nothing`
    // instead of ending the program. The right-hand side is required to be a
    // call, so this is the expression-position form of a fallible operation
    // rather than a general "ignore any failure" prefix; `docs/GRAMMAR.md`
    // § 5.11 and SPEC.md § Error Handling.
    MightFail(Box<Expr>),

    // new channel [ (capacity) ] — creates a channel handle. The optional
    // capacity is the same bound `channel.create` takes.
    ChannelCreate {
        capacity: Option<Box<Expr>>,
    },

    // receive from <channel> — reads the next value, waiting when the channel
    // is open and empty, and failing cleanly when it is closed and empty.
    ChannelReceive {
        channel: Box<Expr>,
    },

    // spawn <call> — starts the call as a task and answers its handle.
    Spawn {
        call: Box<Expr>,
        span: Span,
    },

    // await <task> — waits for a task to finish and answers its result.
    Await {
        task: Box<Expr>,
    },
}

#[derive(Debug, Clone)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    And,
    Or,
    In,
}

#[derive(Debug, Clone)]
pub enum UnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone)]
pub enum Statement {
    // say "Hello"
    Say(Expr),

    // send <value> to <channel> — writes one value to a channel, waiting for
    // capacity when the channel is bounded and full.
    Send {
        value: Expr,
        channel: Expr,
    },

    // Expression statement (for side effects)
    Expr(Expr),

    // print "Hello"
    Print(Expr),

    // set x to 10
    Set {
        name: String,
        value: Expr,
    },

    // set x, y to 1, 2
    SetMultiple {
        names: Vec<String>,
        values: Vec<Expr>,
    },

    // constant NAME to <expr> — a name bound once, which no assignment may
    // rebind. A module file uses it for the values every function of the
    // module shares, as `modules/MathUtils.rb` does for `PI`.
    Constant {
        name: String,
        value: Expr,
    },

    // set x.y to 10
    SetProperty {
        object: String,
        property: String,
        value: Expr,
    },

    // if condition then ... end
    If {
        condition: Expr,
        then_branch: Vec<Stmt>,
        else_branch: Vec<Stmt>,
    },

    // unless condition then ... end
    //
    // The body is taken when the condition is *false*, and there is no second
    // branch: `unless` has an `else` only as its own absence, so a second
    // alternative is written `if`. `unless condition ... end` and
    // `if not condition ... end` therefore mean the same thing.
    Unless {
        condition: Expr,
        body: Vec<Stmt>,
    },

    // for each x in list ... end
    ForEach {
        variable: String,
        iterable: Expr,
        body: Vec<Stmt>,
    },

    // parallel for each x in list ... end
    ParallelForEach {
        variable: String,
        iterable: Expr,
        body: Vec<Stmt>,
    },

    // for each i from 1 to 10 ... end
    ForRange {
        variable: String,
        start: Expr,
        end: Expr,
        step: Option<Expr>,
        body: Vec<Stmt>,
    },

    // repeat 10 times ... end
    Repeat {
        count: Expr,
        body: Vec<Stmt>,
    },

    // repeat ... until condition — no `end`: the `until` line closes it
    RepeatUntil {
        body: Vec<Stmt>,
        condition: Expr,
        /// Where the condition was written, which is the `until` line rather than
        /// the `repeat` line the statement's own span names.
        ///
        /// The body runs before the condition is read, so the two are not at the
        /// same place in the source, and a failure in the condition belongs on
        /// the line its author wrote it on. The counted form's condition is on
        /// its `while`'s keyword line, which is why every other loop's span and
        /// this one cover the whole statement.
        condition_span: Span,
    },

    // while condition ... end
    While {
        condition: Expr,
        body: Vec<Stmt>,
    },

    // break
    Break,

    // skip
    Skip,

    // return value
    Return(Option<Expr>),

    // give back value
    GiveBack(Option<Expr>),

    // [public | private] to function(args) ... end
    Function {
        name: String,
        /// Generic type parameters declared as `of T` or `<T>`.
        type_params: Vec<String>,
        params: Vec<String>,
        body: Vec<Stmt>,
        /// The capacity an `lru_cache(n) to ...` decorator gave this
        /// declaration, or `None` for an ordinary function.
        cache: Option<usize>,
        /// And `guarantees <cond>` postconditions written in the declaration.
        needs: Vec<Expr>,
        guarantees: Vec<Expr>,
        /// The visibility the declaration carries. `private` keeps a module
        /// helper out of the module's published surface; every legacy
        /// declaration, which writes no modifier, is `Public`.
        visibility: Visibility,
    },

    // async to function(args) ... end — a function whose call starts a task
    // instead of running its body on the caller's stack.
    AsyncFunction {
        name: String,
        type_params: Vec<String>,
        params: Vec<String>,
        body: Vec<Stmt>,
        cache: Option<usize>,
        needs: Vec<Expr>,
        guarantees: Vec<Expr>,
        visibility: Visibility,
    },

    // to can method(args) ... end, or a bare `to method(...)` inside an object
    Method {
        name: String,
        type_params: Vec<String>,
        params: Vec<String>,
        body: Vec<Stmt>,
        /// The capacity an `lru_cache(n) to can ...` decorator gave this
        /// method, or `None` for an ordinary method.
        cache: Option<usize>,
        /// Whether the source wrote the `can` keyword. SPEC.md also accepts a
        /// bare `to name(...)` inside an object body, and tooling such as the
        /// formatter and `rb doc` must render the spelling that was written.
        has_can: bool,
        needs: Vec<Expr>,
        guarantees: Vec<Expr>,
    },

    // has name [default <expr>] — a field declaration, only inside an object
    Has {
        name: String,
        default: Option<Expr>,
    },

    // object Name ... end
    Object {
        name: String,
        type_params: Vec<String>,
        extends: Option<String>,
        body: Vec<Stmt>,
    },

    // enum Name ... end
    Enum {
        name: String,
        type_params: Vec<String>,
        variants: Vec<EnumVariant>,
    },

    // try ... catch ... end
    Try {
        body: Vec<Stmt>,
        catch_var: Option<String>,
        /// The kind `catch error of <Type>` names, or `None` for an untyped
        /// handler.
        ///
        /// An `Option` rather than a name a program wrote and this kept as text:
        /// the closed list is checked here, where the name is read, so an
        /// invented kind is a parse failure rather than a handler that matches
        /// nothing at run time.
        catch_kind: Option<FailureKind>,
        catch_body: Vec<Stmt>,
        finally_body: Vec<Stmt>,
    },

    // using <resource> as <name> then ... end
    //
    // `using` is contextually a statement at the start of a statement, the
    // same way `when` is: it is an ordinary identifier everywhere else. The
    // resource is evaluated once in the enclosing scope, bound to `name` in a
    // block of its own, and its zero-argument `close` function runs on every
    // way out of that block.
    Using {
        resource: Expr,
        name: String,
        body: Vec<Stmt>,
    },

    // import module
    Import(Vec<ImportItem>),

    // module Name ... export ... end
    Module {
        name: String,
        body: Vec<Stmt>,
    },

    // export name, ... | export all
    Export {
        names: Vec<String>,
        all: bool,
    },

    // test "name" ... end
    Test {
        name: String,
        body: Vec<Stmt>,
    },

    // when value matches pattern then ... otherwise ... end
    //
    // `when` is an ordinary identifier everywhere else: it is recognised as the
    // head of this statement only where a statement may begin and only when an
    // expression follows it, so a program may still bind a variable called
    // `when`, `matches` or `otherwise`. See [`Parser::when_statement_ahead`].
    When {
        /// The one value every arm is tested against. It is evaluated once,
        /// before the first arm, so an arm cannot see a value another arm's
        /// match would have produced.
        value: Expr,
        arms: Vec<MatchArm>,
        /// The `otherwise` body, or `None` when the statement has none. A
        /// `when` that reaches the end with no arm taken and no `otherwise` is
        /// a runtime failure rather than a silent `nothing`; see
        /// [`crate::interpreter::Vm`].
        otherwise: Option<Vec<Stmt>>,
    },
}

/// One arm of a `when ... matches` statement: the pattern it tests, the guard
/// it may also require, and the body it runs when both hold.
///
/// The arms are ordered and the first one whose pattern matches *and* whose
/// guard is truthy is the one that runs, so two arms that both match are not an
/// error — the earlier one simply wins.
#[derive(Debug, Clone)]
pub struct MatchArm {
    pub pattern: Pattern,
    /// The `if <expr>` a `when` arm may carry after its pattern. It is read
    /// with the pattern's bindings already in scope, so `matches x if x > 0`
    /// can test the value the pattern just bound.
    pub guard: Option<Expr>,
    pub body: Vec<Stmt>,
}

/// One pattern a `when ... matches` arm tests a value against.
///
/// A pattern is a *shape*, not an expression: it either matches the value and
/// binds the names it contains, or it does not. It never evaluates anything
/// except its guard, so a pattern written against a value of the wrong type is
/// a miss rather than a failure — `when 1 matches [a, b]` takes the `otherwise`
/// arm instead of raising "expected a list".
#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    /// A number literal, matched by equality.
    Number(f64),
    /// A text literal, matched by equality.
    Text(String),
    /// `yes` or `no`, matched by equality.
    YesNo(bool),
    /// `nothing`, matched by identity.
    Nothing,
    /// A bare name, which matches anything and binds the value to that name.
    Bind(String),
    /// `[a, b]` — exactly two elements, in order — or `[a, ...rest]`, which
    /// matches a list of at least one element and binds the tail.
    List {
        items: Vec<Pattern>,
        /// The name after `...`, which binds the elements the fixed items did
        /// not consume. A rest pattern is written only as the last element.
        rest: Option<String>,
    },
    /// `{key: pattern, ...}` — a record that has at least those fields, each
    /// matching its pattern. Fields the pattern does not name are ignored, so a
    /// record pattern is a shape a record must contain rather than the whole of
    /// it.
    Record { fields: Vec<(String, Pattern)> },
}

impl Pattern {
    /// Every name this pattern binds, in the order the pattern writes them.
    ///
    /// The parser uses it to refuse a pattern that binds one name twice, and
    /// the engines use it to declare the arm's scope before matching.
    pub fn binding_names(&self) -> Vec<&str> {
        let mut names = Vec::new();
        self.collect_bindings(&mut names);
        names
    }

    fn collect_bindings<'a>(&'a self, names: &mut Vec<&'a str>) {
        match self {
            Pattern::Number(_) | Pattern::Text(_) | Pattern::YesNo(_) | Pattern::Nothing => {}
            Pattern::Bind(name) => names.push(name),
            Pattern::List { items, rest } => {
                for item in items {
                    item.collect_bindings(names);
                }
                if let Some(rest) = rest {
                    names.push(rest);
                }
            }
            Pattern::Record { fields } => {
                for (_, pattern) in fields {
                    pattern.collect_bindings(names);
                }
            }
        }
    }
}

/// The pattern as a reader would write it, which is how the disassembler shows
/// one. [`Display`](std::fmt::Display) rather than a debug dump because the
/// text is the same shape as the source it came from.
impl std::fmt::Display for Pattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Pattern::Number(number) => write!(f, "{number}"),
            Pattern::Text(text) => write!(f, "{:?}", text),
            Pattern::YesNo(flag) => write!(f, "{}", if *flag { "yes" } else { "no" }),
            Pattern::Nothing => write!(f, "nothing"),
            Pattern::Bind(name) => write!(f, "{name}"),
            Pattern::List { items, rest } => {
                write!(f, "[")?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{item}")?;
                }
                if let Some(rest) = rest {
                    if !items.is_empty() {
                        write!(f, ", ")?;
                    }
                    write!(f, "...{rest}")?;
                }
                write!(f, "]")
            }
            Pattern::Record { fields } => {
                write!(f, "{{")?;
                for (index, (key, pattern)) in fields.iter().enumerate() {
                    if index > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{key}: {pattern}")?;
                }
                write!(f, "}}")
            }
        }
    }
}

/// Whether a `to` declaration is published as part of its module's surface.
///
/// A declaration with no modifier is [`Visibility::Public`], which is what
/// every module written before visibility existed is: the modifier adds a way
/// to close a boundary, never a change to a legacy module's surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Visibility {
    /// Reachable from outside the module, as `Module.member`.
    #[default]
    Public,
    /// Reachable only from inside the module that declares it.
    Private,
}

impl Visibility {
    /// Whether a member carrying this visibility is published to importers.
    pub fn is_public(self) -> bool {
        matches!(self, Visibility::Public)
    }
}

#[derive(Debug, Clone)]
pub struct ImportItem {
    pub name: String,
    pub alias: Option<String>,
}

/// One variant of an `enum` declaration. A variant may carry payload types
/// (`Some of T` or `Pair of number and text`); at run time a payload variant is
/// constructed by calling `EnumName.Variant(...)`.
#[derive(Debug, Clone)]
pub struct EnumVariant {
    pub name: String,
    pub payload: Vec<TypeExpr>,
}

/// A statement together with the source position it was parsed from.
#[derive(Debug, Clone)]
pub struct Stmt {
    pub span: Span,
    pub statement: Statement,
}

#[derive(Debug, Clone)]
pub struct Program {
    pub statements: Vec<Stmt>,
    /// The optional gradual type annotations the program wrote, beside the
    /// executable statements.
    ///
    /// They are erased metadata rather than runtime instructions, so a program
    /// that writes none — every dynamic program there has ever been — has a
    /// tree and a VM behaviour identical to before the forms existed. Each
    /// annotation names the statement it belongs to by that statement's span,
    /// which is what the analyzer and the formatter read them back through.
    pub annotations: Vec<Annotation>,
}

/// A type expression a gradual annotation names.
///
/// The vocabulary `docs/GRAMMAR.md` §2.1 lists is wider than this: `record of`,
/// `object` and `function` are still not implemented, and §2.1 says so. What a
/// program can write here is what the analyzer can check.
#[derive(Debug, Clone, PartialEq)]
pub enum TypeExpr {
    Number,
    Text,
    Boolean,
    Nothing,
    /// `anything` — the unknown at the top of the gradual lattice. A value of
    /// unknown type is accepted wherever an annotation is checked, and a value
    /// of known type is accepted as `anything`. An absent annotation is this
    /// type too.
    Anything,
    List(Box<TypeExpr>),
    /// A generic type parameter named in a declaration header, e.g. `T` in
    /// `to identity of T(x : T) : T`. It is substituted with the concrete type
    /// at each instantiation; the analyzer treats an uninstantiated parameter
    /// as the gradual unknown while checking the generic body itself.
    Parameter(String),
    /// `stack of number` — a generic instantiation: the type name a program
    /// chose and the argument types it was instantiated with, left to right.
    /// `pair of text and number` carries two arguments.
    ///
    /// A generic instantiation is nominal: it is related only to another
    /// instantiation of the same name and arity, never to a concrete runtime
    /// type such as `list of number` or `number`, so no concrete runtime value
    /// inhabits it. An unannotated expression is the gradual unknown
    /// (`Anything`) and is still accepted silently.
    Generic(String, Vec<TypeExpr>),
    /// `A or B` — a union, which is how an optional value is written: `text or
    /// nothing`.
    Union(Vec<TypeExpr>),
}

impl TypeExpr {
    /// The English spelling a diagnostic shows, which is also the formatter's:
    /// every word here is one a program writes.
    ///
    /// Parentheses appear wherever the bare spelling would read differently:
    /// a nested instantiation with more than one argument, a union written as
    /// a generic argument or as a `list of` element, a union nested inside
    /// another union's member, and every argument or element of those.
    /// Describing a tree and re-parsing the description therefore always gives
    /// that same tree back.
    pub fn describe(&self) -> String {
        self.describe_in(DescribeContext::Top)
    }

    /// The spelling of this type in a particular slot of a larger annotation,
    /// which decides whether `or` and an `and` list can be written bare.
    fn describe_in(&self, context: DescribeContext) -> String {
        match self {
            TypeExpr::Number => "number".to_string(),
            TypeExpr::Text => "text".to_string(),
            TypeExpr::Boolean => "yes/no".to_string(),
            TypeExpr::Nothing => "nothing".to_string(),
            TypeExpr::Anything => "anything".to_string(),
            TypeExpr::Parameter(name) => name.clone(),
            TypeExpr::List(element) => {
                let child = match context {
                    DescribeContext::Argument => DescribeContext::Argument,
                    DescribeContext::Top | DescribeContext::ListElement => {
                        DescribeContext::ListElement
                    }
                };
                format!("list of {}", element.describe_in(child))
            }
            TypeExpr::Generic(name, arguments) => {
                let spelled = format!(
                    "{} of {}",
                    name,
                    arguments
                        .iter()
                        .map(|argument| argument.describe_in(DescribeContext::Argument))
                        .collect::<Vec<_>>()
                        .join(" and ")
                );
                // A bare nested instantiation takes exactly one argument, so a
                // multi-argument one needs parentheses to keep its own `and`
                // list from being read as the enclosing one's.
                if context == DescribeContext::Argument && arguments.len() != 1 {
                    format!("({})", spelled)
                } else {
                    spelled
                }
            }
            TypeExpr::Union(members) => {
                let spelled = members
                    .iter()
                    .map(|member| {
                        let described = member.describe_in(DescribeContext::Top);
                        // A union inside a union member would otherwise flatten
                        // back into the enclosing member list when re-parsed.
                        if matches!(member, TypeExpr::Union(_)) {
                            format!("({})", described)
                        } else {
                            described
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" or ");
                // `or` only reads for the top of a type expression: in an
                // argument or a `list of` element it would otherwise join the
                // enclosing type instead.
                if context == DescribeContext::Top {
                    spelled
                } else {
                    format!("({})", spelled)
                }
            }
        }
    }

    /// Replaces every occurrence of a generic parameter named in `subst`
    /// with its concrete type. The analyzer uses this to instantiate declared
    /// signatures and codegen uses it when compiling a monomorphized body.
    pub fn substitute(&self, subst: &std::collections::HashMap<String, TypeExpr>) -> TypeExpr {
        match self {
            TypeExpr::Parameter(name) => subst.get(name).cloned().unwrap_or_else(|| self.clone()),
            TypeExpr::List(element) => TypeExpr::List(Box::new(element.substitute(subst))),
            TypeExpr::Generic(name, arguments) => TypeExpr::Generic(
                name.clone(),
                arguments
                    .iter()
                    .map(|argument| argument.substitute(subst))
                    .collect(),
            ),
            TypeExpr::Union(members) => TypeExpr::Union(
                members
                    .iter()
                    .map(|member| member.substitute(subst))
                    .collect(),
            ),
            _ => self.clone(),
        }
    }

    /// Whether this type still mentions a generic parameter.
    pub fn contains_parameter(&self) -> bool {
        match self {
            TypeExpr::Parameter(_) => true,
            TypeExpr::List(element) => element.contains_parameter(),
            TypeExpr::Generic(_, arguments) | TypeExpr::Union(arguments) => {
                arguments.iter().any(TypeExpr::contains_parameter)
            }
            _ => false,
        }
    }

    /// The generic parameter names this type mentions, in first-seen order.
    pub fn parameters(&self) -> Vec<String> {
        fn collect(ty: &TypeExpr, out: &mut Vec<String>) {
            match ty {
                TypeExpr::Parameter(name) => {
                    if !out.iter().any(|existing| existing == name) {
                        out.push(name.clone());
                    }
                }
                TypeExpr::List(element) => collect(element, out),
                TypeExpr::Generic(_, arguments) | TypeExpr::Union(arguments) => {
                    for argument in arguments {
                        collect(argument, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        collect(self, &mut out);
        out
    }

    /// A deterministic ASCII spelling of a type used to mangle specialized
    /// monomorphized definitions and keys.
    ///
    /// Composite constructor names are tagged and their components are
    /// length-prefixed, so different trees never collapse to the same spelling:
    /// `list of a<number>` (`list_of_generic#1:a#1:6:number`) and
    /// `list_of_a<number>` (`generic#9:list_of_a#1:6:number`), or
    /// `a_b<number>` and `a<b<number>>`, stay distinct. `$` is reserved for the
    /// separator between top-level type arguments in
    /// [`TypeExpr::specialize_name`], so it is escaped inside name components.
    pub fn mangle(&self) -> String {
        fn sequence(tag: &str, parts: &[String]) -> String {
            let mut out = String::from(tag);
            for part in parts {
                let escaped = part.replace('$', "~24");
                out.push('#');
                out.push_str(&escaped.len().to_string());
                out.push(':');
                out.push_str(&escaped);
            }
            out
        }
        match self {
            TypeExpr::Number => "number".to_string(),
            TypeExpr::Text => "text".to_string(),
            TypeExpr::Boolean => "yes_no".to_string(),
            TypeExpr::Nothing => "nothing".to_string(),
            TypeExpr::Anything => "anything".to_string(),
            TypeExpr::Parameter(name) => sequence("param", std::slice::from_ref(name)),
            TypeExpr::List(element) => format!("list_of_{}", element.mangle()),
            TypeExpr::Generic(name, arguments) => {
                let mut parts = Vec::with_capacity(arguments.len() + 1);
                parts.push(name.clone());
                parts.extend(arguments.iter().map(TypeExpr::mangle));
                sequence("generic", &parts)
            }
            TypeExpr::Union(members) => {
                let parts: Vec<String> = members.iter().map(TypeExpr::mangle).collect();
                sequence("union", &parts)
            }
        }
    }

    /// The mangled name of a specialization `base<arg, ...>`.
    pub fn specialize_name(base: &str, arguments: &[TypeExpr]) -> String {
        if arguments.is_empty() {
            return base.to_string();
        }
        let args: Vec<String> = arguments.iter().map(TypeExpr::mangle).collect();
        format!("{base}${}", args.join("$"))
    }

    /// Whether a value of type `self` may be stored where `declared` is asked
    /// for. This is the gradual compatibility relation, not equality: the
    /// unknown type (`Anything`) converts both ways, so an unannotated value
    /// never produces a diagnostic, and `nothing` is admitted only where the
    /// declaration names it — directly or as a union member.
    ///
    /// A union on the *declared* side admits any one of its members, which is
    /// what makes `text or nothing` optional. A union on the *value* side is
    /// admitted only where every one of its members is: a value that may be
    /// `number or text` cannot be stored in a `number`, because it may be the
    /// text.
    ///
    /// A generic instantiation is nominal: it is admitted only by the same
    /// instantiation (name, arity and arguments all agreeing), never by a
    /// concrete runtime type. The gradual unknown `Anything` still passes both
    /// ways, so an expression the analyzer cannot type produces no diagnostic.
    pub fn admits(&self, declared: &TypeExpr) -> bool {
        match (self, declared) {
            (_, TypeExpr::Anything) | (TypeExpr::Anything, _) => true,
            (_, TypeExpr::Parameter(_)) | (TypeExpr::Parameter(_), _) => true,
            (TypeExpr::Union(values), declared) => {
                values.iter().all(|value| value.admits(declared))
            }
            (value, TypeExpr::Union(declared)) => {
                declared.iter().any(|declared| value.admits(declared))
            }
            (TypeExpr::List(value), TypeExpr::List(declared)) => value.admits(declared),
            (TypeExpr::Generic(value_name, values), TypeExpr::Generic(declared_name, declared)) => {
                value_name == declared_name
                    && values.len() == declared.len()
                    && values
                        .iter()
                        .zip(declared)
                        .all(|(value, declared)| value.admits(declared))
            }
            (TypeExpr::Generic(..), _) | (_, TypeExpr::Generic(..)) => false,
            (value, declared) => value == declared,
        }
    }
}

/// A slot of a larger annotation a [`TypeExpr`] is being described in, which
/// decides whether `or` and a generic `and` list can be written bare.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DescribeContext {
    /// The top of a type expression or a union member: `or` and a generic's
    /// `and` list read for this type.
    Top,
    /// The element of a `list of` at the top: `or` would read for the
    /// enclosing type, while a generic's `and` list still reads for itself.
    ListElement,
    /// An argument of a generic instantiation, or a `list of` element inside
    /// one: `or` would read for the enclosing type and a bare nested generic
    /// takes exactly one argument.
    Argument,
}

/// Where a type annotation was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationTarget {
    /// `set x : number to 1`, keyed by the statement's span.
    Binding { statement: Span },
    /// `constant C : number to 1`, keyed by the statement's span.
    Constant { statement: Span },
    /// The `index`-th parameter of the function or method written at
    /// `statement`, counted from zero.
    Parameter { statement: Span, index: usize },
    /// The return annotation of the function or method written at `statement`.
    Return { statement: Span },
    /// `has x : number`, keyed by the `has` statement's span.
    Field { statement: Span },
}

/// One optional type annotation: what it annotates, what it says, and where the
/// colon that introduced it was written.
#[derive(Debug, Clone, PartialEq)]
pub struct Annotation {
    pub target: AnnotationTarget,
    pub ty: TypeExpr,
    pub span: Span,
}

/// The statements a module file's body is: the inside of its `module ...
/// end` declaration where it has one, and its top level where it does not.
///
/// The two spellings of a module are the same module — `module MathUtils ...
/// export all end` and a bare file of `constant` and `to` are both read as the
/// declarations they hold — so everything that reads a module's names reads
/// them through here.
pub fn module_body(program: &Program) -> &[Stmt] {
    let declarations: Vec<&Stmt> = program
        .statements
        .iter()
        .filter(|stmt| matches!(stmt.statement, Statement::Module { .. }))
        .collect();
    if let [only] = declarations.as_slice() {
        return match &only.statement {
            Statement::Module { body, .. } => body,
            _ => &program.statements,
        };
    }
    &program.statements
}

/// The body of the declared module named `name` in a module file, even when
/// the file holds leading `import` statements or other top-level modules.
///
/// A file that declares several modules is still one importable module file:
/// `import <name>` selects the declaration that owns that name. When no
/// declaration carries the name, the file keeps the single-module or bare-file
/// behavior of [`module_body`].
pub fn module_body_named<'a>(program: &'a Program, name: &str) -> &'a [Stmt] {
    for stmt in &program.statements {
        if let Statement::Module {
            name: declared,
            body,
        } = &stmt.statement
        {
            if declared == name {
                return body;
            }
        }
    }
    module_body(program)
}

/// The names a module body's top-level statements declare: every `to`
/// function's, plus every `set`, `constant`, and name a multiple assignment
/// binds.
///
/// Read by the VM to decide what `export all` publishes and what an `export`
/// naming one thing has already found. Takes the body rather than a file so a
/// declared module and a loaded one are read by the same rule.
pub fn module_declared_names(body: &[Stmt]) -> Vec<String> {
    let mut names = Vec::new();
    for stmt in body {
        match &stmt.statement {
            Statement::Function { name, .. } | Statement::AsyncFunction { name, .. } => {
                names.push(name.clone())
            }
            Statement::Set { name, .. } | Statement::Constant { name, .. } => {
                names.push(name.clone())
            }
            Statement::SetMultiple { names: bound, .. } => names.extend(bound.iter().cloned()),
            _ => {}
        }
    }
    names
}

/// The variable names a module body's top-level `set`, `constant` and
/// multiple-assignment statements bind.
///
/// Split out from [`module_declared_names`] because a module file's variables
/// are bound under their bare names while its functions are reached through
/// `Name.member`, and an explicit export list has to decide the two surfaces
/// separately.
pub fn module_variable_names(body: &[Stmt]) -> Vec<String> {
    let mut names = Vec::new();
    for stmt in body {
        match &stmt.statement {
            Statement::Set { name, .. } | Statement::Constant { name, .. } => {
                names.push(name.clone())
            }
            Statement::SetMultiple { names: bound, .. } => names.extend(bound.iter().cloned()),
            _ => {}
        }
    }
    names
}

/// The `object` declarations a module body's top-level statements make.
///
/// An object is declared in the module's own scope, but neither module loader
/// publishes one, so an explicit `export` naming it is refused as a declaration
/// that cannot be exported rather than as a name the module does not define.
pub fn module_object_names(body: &[Stmt]) -> Vec<String> {
    let mut names = Vec::new();
    for stmt in body {
        if let Statement::Object { name, .. } = &stmt.statement {
            names.push(name.clone());
        }
    }
    names
}

/// The names a module body declares that an importer may reach: every `to`
/// declaration not marked `private`, plus every `set`, `constant` and name a
/// multiple assignment binds.
///
/// The published half of [`module_declared_names`]: a `private to` declaration
/// is still declared — its module calls it by name — and is deliberately absent
/// here, which is what keeps it off the module's surface.
pub fn module_public_names(body: &[Stmt]) -> Vec<String> {
    let mut names = Vec::new();
    for stmt in body {
        match &stmt.statement {
            Statement::Function {
                name, visibility, ..
            }
            | Statement::AsyncFunction {
                name, visibility, ..
            } if visibility.is_public() => names.push(name.clone()),
            Statement::Set { name, .. } | Statement::Constant { name, .. } => {
                names.push(name.clone())
            }
            Statement::SetMultiple { names: bound, .. } => names.extend(bound.iter().cloned()),
            _ => {}
        }
    }
    names
}

/// The names a module file publishes when it is loaded.
///
/// A file with no `export` at all keeps the blanket surface it has always had:
/// every public declaration. `export all` asks for the same surface explicitly,
/// minus the declarations the module marked `private`. Explicit `export`
/// statements publish exactly the names they list, accumulated across every
/// statement, so a public declaration left off the lists stays inside the
/// module.
pub fn module_file_published_names(body: &[Stmt]) -> Vec<String> {
    match module_exports(body) {
        None | Some((_, true)) => module_public_names(body),
        Some((names, false)) => names,
    }
}

/// The `to` declarations a module body marks `private`.
///
/// Reachable inside the module that declares them, never from an importer:
/// both VMs publish only [`module_public_names`], and a call to one of these
/// from outside is refused by name.
pub fn module_private_names(body: &[Stmt]) -> Vec<String> {
    let mut names = Vec::new();
    for stmt in body {
        if let Statement::Function {
            name, visibility, ..
        }
        | Statement::AsyncFunction {
            name, visibility, ..
        } = &stmt.statement
        {
            if !visibility.is_public() {
                names.push(name.clone());
            }
        }
    }
    names
}

/// What a module body's `export` statements say: every name they list, in
/// first-seen order, and whether any of them says `all`. `None` is a body with
/// no `export` at all.
///
/// Multiple `export` statements accumulate rather than replacing earlier ones,
/// so a module writing one `export` per declaration keeps every member it
/// names. A name listed more than once is published once.
///
/// The one rule for reading them, shared by the tree-walking VM (which reports
/// a bad `export` when the declaration runs) and by the compiler (which has to
/// put the same names in the file), so the two cannot disagree about what a
/// module publishes.
pub fn module_exports(body: &[Stmt]) -> Option<(Vec<String>, bool)> {
    let mut found = false;
    let mut names = Vec::new();
    let mut all = false;
    for stmt in body {
        if let Statement::Export {
            names: listed,
            all: export_all,
        } = &stmt.statement
        {
            found = true;
            all |= *export_all;
            for name in listed {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
        }
    }
    found.then_some((names, all))
}

/// The refusal a module body's accumulated `export` list provokes, if any.
///
/// This is the same check `Vm::declare_module` makes before running a
/// declared module: an explicit list may name only public
/// declarations of the module. Imported module files and the bytecode
/// compiler call this so a file cannot silently accept an export list naming a
/// private helper instead of refusing it with the SPEC-mandated message.
pub fn module_export_error(name: &str, body: &[Stmt]) -> Option<String> {
    let (names, _) = module_exports(body)?;
    let declared = module_declared_names(body);
    let objects = module_object_names(body);
    let private = module_private_names(body);
    for exported in &names {
        if !declared.contains(exported) {
            if objects.contains(exported) {
                return Some(format!(
                    "Module '{name}' exports '{exported}', which is an object declaration and cannot be exported"
                ));
            }
            return Some(format!(
                "Module '{name}' exports '{exported}', which it does not define"
            ));
        }
        if private.contains(exported) {
            return Some(format!(
                "Module '{name}' exports '{exported}', which is private"
            ));
        }
    }
    None
}

/// The deepest an expression may nest before the parser gives up with a
/// spanned [`Error::Parser`].
///
/// Every nested bracket, prefix operator, call argument and left-associative
/// binary chain makes the expression tree one level deeper. Parsing recurses
/// per level and dropping the finished tree recurses per level, so an
/// unbounded depth turns a long line of source into "has overflowed its stack"
/// and a core dump instead of a diagnostic.
///
/// The value is deliberately small. libstd gives a spawned thread a 2 MiB
/// stack, and a debug build spends roughly 16 KiB of stack per level of nested
/// brackets (eleven frames of `parse_primary` .. `parse_postfix`). Measured on
/// this repository, 123 levels is where a 2 MiB test thread dies; 64 leaves
/// nearly a 2x margin while staying far above anything hand-written.
pub const MAX_NESTING_DEPTH: usize = 64;

/// The deepest `if` / `for` / `to` / `object` / `try` / `test` blocks may nest
/// before the parser gives up with a spanned [`Error::Parser`].
///
/// A block body is parsed by a recursive call back into `parse_statement`, so
/// each nested block is a level of parser recursion, and the analyzer and VM
/// then walk the same tree. The same 64-level budget as
/// [`MAX_NESTING_DEPTH`] is used, because the same 2 MiB stack has to hold it.
pub const MAX_BLOCK_DEPTH: usize = 64;

/// How deep a `when ... matches` pattern may nest before the parser gives up
/// with a spanned [`Error::Parser`].
///
/// A nested list or record pattern is read by a recursive call back into
/// `parse_pattern_at`, so each level is one frame of parser stack — and the
/// same budget as [`MAX_NESTING_DEPTH`] keeps a hand-typed pattern from
/// reaching the guard before the stack does. The bytecode decoder applies the
/// same bound to a pattern it reads out of a file.
pub const MAX_PATTERN_DEPTH: usize = 64;

/// A statement form that parses its body by calling back into
/// [`Parser::parse_statement`], and so is one level of parser recursion.
///
/// This is the single table behind both questions the parser asks about a
/// block: "does this statement open one?" ([`Parser::opens_block`], which
/// spends the [`MAX_BLOCK_DEPTH`] budget) and "which one is it?"
/// ([`Parser::parse_block_statement_inner`], which dispatches to the small
/// frame that parses it). Keeping two hand-written lists is how `module` was
/// first counted for the budget but not dispatched, and how `when` was later
/// dispatched but never counted — a block form in one table and not the other
/// either overflows the stack with no budget or spends a budget no parser arm
/// uses. Adding a block form here is the only place it can be added.
///
/// `Using`, `When` and `LruCache` are contextual rather than reserved words, so
/// they are recognised by shape in [`Parser::using_statement_ahead`],
/// [`Parser::when_statement_ahead`] and
/// [`Parser::lru_cache_declaration_ahead`] rather than by a [`TokenKind`] arm.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BlockStarter {
    If,
    Unless,
    For,
    ParallelFor,
    Repeat,
    While,
    To,
    Fn,
    Visibility,
    Object,
    Enum,
    Try,
    Test,
    Module,
    Using,
    When,
    LruCache,
    AsyncTo,
}

/// A parsed callable: name, generic type parameters, parameters, `needs`
/// clauses, `guarantees` clauses, and body.
/// The body pieces a callable parser collects: parameters, `needs` clauses,
/// `guarantees` clauses and the body statements.
type ParsedCallableParts = (Vec<String>, Vec<Expr>, Vec<Expr>, Vec<Stmt>);

struct ParsedCallable {
    name: String,
    type_params: Vec<String>,
    params: Vec<String>,
    needs: Vec<Expr>,
    guarantees: Vec<Expr>,
    body: Vec<Stmt>,
}

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
    block_depth: usize,
    /// How many `{…}` levels deep an expression being read out of a text
    /// literal is.
    ///
    /// Shared by every parser in the chain, because each level is read by a
    /// fresh [`Parser`] over a fresh source: a counter that belonged to a parser
    /// would start again at zero at every level, and the nesting it is here to
    /// bound would be unbounded.
    interp_depth: Rc<Cell<usize>>,
    /// The gradual type annotations read so far, in source order.
    annotations: Vec<Annotation>,
    /// The source lines on which the statement dispatcher took a terse
    /// `let`/`fn`/`ret` alias arm.
    ///
    /// The AST is deliberately spelling-blind: `let x = 1` and `set x to 1`
    /// build the same [`Statement::Set`], so nothing downstream can tell which
    /// spelling the writer used. The self-hosted compiler (ladder stage S2)
    /// compiles both spellings, but its corpus guard still has to know exactly
    /// where a source uses one instead of guessing from the first word of a
    /// line — `ret at 0` and `let + 1` are ordinary English statements about
    /// variables named `ret` and `let`. This is the parser's own record of the
    /// lookahead it already made.
    terse_alias_lines: Vec<usize>,
    /// The source line of each `needs`/`guarantees` clause head, in the order
    /// the parser read them.
    contract_clause_lines: Vec<usize>,
    /// Whether a `public`/`private` `to` declaration may appear where the
    /// parser currently is: only at a module's top level (a bare module file
    /// or directly inside a `module … end` body), never inside an object body,
    /// function body or other block where the modifier would have no surface
    /// to affect and would be silently ignored.
    visibility_declaration_allowed: bool,
    /// Type parameters currently in scope while parsing a generic declaration's
    /// annotations (`T` in `to identity of T(x : T) : T`).
    active_type_params: Vec<String>,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            pos: 0,
            depth: 0,
            block_depth: 0,
            interp_depth: Rc::new(Cell::new(0)),
            annotations: Vec::new(),
            terse_alias_lines: Vec::new(),
            contract_clause_lines: Vec::new(),
            visibility_declaration_allowed: true,
            active_type_params: Vec::new(),
        }
    }

    fn current(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    /// The position of the token about to be read. Falls back to the last
    /// token when the input has run out, and to [`Span::unknown`] only when
    /// there is no token at all (an empty file).
    fn span(&self) -> Span {
        match self.current().or_else(|| self.tokens.last()) {
            Some(token) => token.position(),
            None => Span::unknown(),
        }
    }

    fn advance(&mut self) -> Option<Token> {
        if self.pos < self.tokens.len() {
            self.pos += 1;
            Some(self.tokens[self.pos - 1].clone())
        } else {
            None
        }
    }

    fn expect(&mut self, kind: &TokenKind) -> Result<Token> {
        let token = self
            .advance()
            .ok_or_else(|| Error::Parser("Unexpected end of input".to_string(), self.span()))?;

        if &token.kind != kind {
            // The word the writer typed, not the kind the parser expected: a
            // rejection that reads `Expected To but got Number(5.0)` names two
            // things the writer never wrote. `Expected 'to' but got Number(5.0)`
            // names the one they can change, and says the same thing about what
            // is missing.
            let suggestion = match (written_word(&token), crate::lexer::Lexer::word_for(kind)) {
                (Some(word), Some(expected)) => {
                    crate::suggest::did_you_mean(word, std::iter::once(expected.to_string()))
                }
                _ => String::new(),
            };

            // Name the writer's word whether or not a correction is offered:
            // `Identifier("by")` is the same leaked token kind as
            // `Identifier("ot")`, only further from the expected word. The
            // token kind is only the honest description when the token did not
            // come from a word at all.
            let found = match written_word(&token) {
                Some(word) => format!("'{}'", word),
                None => format!("{:?}", token.kind),
            };

            return Err(Error::Parser(
                format!(
                    "Expected {} but got {}{}",
                    expected_token(kind),
                    found,
                    suggestion
                ),
                token.span(),
            ));
        }

        Ok(token)
    }

    /// Accounts for one more level of expression nesting.
    ///
    /// Returns a spanned [`Error::Parser`] once the nesting passes
    /// [`MAX_NESTING_DEPTH`], so a pathological source line is a diagnostic
    /// instead of a stack overflow.
    fn enter_nesting(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_NESTING_DEPTH {
            return Err(Error::Parser(
                format!("Expression nests more than {MAX_NESTING_DEPTH} levels deep"),
                self.span(),
            ));
        }
        Ok(())
    }

    /// Releases `count` nesting levels claimed by [`Parser::enter_nesting`].
    fn leave_nesting(&mut self, count: usize) {
        self.depth = self.depth.saturating_sub(count);
    }

    /// Accounts for one more level of type-annotation nesting.
    ///
    /// `list of` recurses through [`Parser::parse_primary_type`], so a
    /// pathological `list of list of …` is bounded here rather than allowed to
    /// overflow the stack.
    fn enter_type_nesting(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_NESTING_DEPTH {
            return Err(Error::Parser(
                format!("Type annotation nests more than {MAX_NESTING_DEPTH} levels deep"),
                self.span(),
            ));
        }
        Ok(())
    }

    /// Classifies the upcoming statement as one of the `... end` block forms, or
    /// `None` if it is not a block.
    ///
    /// The one table [`Parser::opens_block`] and
    /// [`Parser::parse_block_statement_inner`] both consult, so a block form
    /// cannot be counted for the depth budget and left without a parser arm (or
    /// the reverse). `using`, `when` and the `lru_cache` decorator are
    /// contextual — ordinary names outside these statement shapes — so they are
    /// classified by lookahead rather than by a [`TokenKind`] arm.
    fn block_starter(&self) -> Option<BlockStarter> {
        if self.using_statement_ahead() {
            return Some(BlockStarter::Using);
        }
        if self.when_statement_ahead() {
            return Some(BlockStarter::When);
        }
        if self.lru_cache_declaration_ahead() {
            return Some(BlockStarter::LruCache);
        }
        if self.async_to_ahead() {
            return Some(BlockStarter::AsyncTo);
        }
        if self.terse_function_ahead() {
            return Some(BlockStarter::Fn);
        }
        if self.parallel_for_statement_ahead() {
            return Some(BlockStarter::ParallelFor);
        }
        if self.enum_declaration_ahead() {
            return Some(BlockStarter::Enum);
        }
        match self.current().map(|token| &token.kind) {
            Some(TokenKind::If) => Some(BlockStarter::If),
            Some(TokenKind::Unless) => Some(BlockStarter::Unless),
            Some(TokenKind::For) => Some(BlockStarter::For),
            Some(TokenKind::Repeat) => Some(BlockStarter::Repeat),
            Some(TokenKind::While) => Some(BlockStarter::While),
            Some(TokenKind::To) => Some(BlockStarter::To),
            Some(TokenKind::Public) | Some(TokenKind::Private) => Some(BlockStarter::Visibility),
            Some(TokenKind::Object) => Some(BlockStarter::Object),
            Some(TokenKind::Try) => Some(BlockStarter::Try),
            Some(TokenKind::Test) => Some(BlockStarter::Test),
            Some(TokenKind::Module) => Some(BlockStarter::Module),
            _ => None,
        }
    }

    /// Whether the upcoming statement opens a `... end` block, and so parses its
    /// body by calling back into [`Parser::parse_statement`].
    ///
    /// `module` is one of them, for the same reason `if` is: [`Parser::parse_module`]
    /// parses its body by calling back into [`Parser::parse_statement`], which is
    /// one more level of parser recursion per nesting. Counting it here and not in
    /// [`opens_block_at_statement_start`] left nested `module` declarations with no
    /// budget at all, so a file of them recursed until the stack overflowed and
    /// aborted the process — rather than being the
    /// `Blocks nest more than 64 levels deep` every other block form gets.
    /// `when` was missing here for the same reason and had the same failure mode.
    fn opens_block(&self) -> bool {
        self.block_starter().is_some()
    }

    /// Accounts for one more level of block nesting.
    fn enter_block(&mut self) -> Result<()> {
        self.block_depth += 1;
        if self.block_depth > MAX_BLOCK_DEPTH {
            return Err(Error::Parser(
                format!("Blocks nest more than {MAX_BLOCK_DEPTH} levels deep"),
                self.span(),
            ));
        }
        Ok(())
    }

    fn leave_block(&mut self) {
        self.block_depth = self.block_depth.saturating_sub(1);
    }

    fn skip_newlines(&mut self) {
        while let Some(Token {
            kind: TokenKind::Newline,
            ..
        }) = self.current()
        {
            self.advance();
        }
    }

    /// Whether the next non-newline token is `kind`, without consuming anything.
    /// A literal accepts a newline before its closing bracket and nowhere else
    /// except after a comma, so this is how the parser tells "the item ended and
    /// the literal is about to close" from "a comma is missing".
    fn newlines_lead_to(&self, kind: &TokenKind) -> bool {
        let mut offset = 0;
        while self.current_at(offset) == Some(&TokenKind::Newline) {
            offset += 1;
        }
        self.current_at(offset) == Some(kind)
    }

    /// Whether a run of newlines reaches the end of the token stream. A literal
    /// whose last item is followed by a newline and then the end of the input is
    /// missing its closing bracket, not the comma between two items, so the
    /// caller lets `expect` name the closer instead of blaming a comma.
    fn newlines_lead_to_end(&self) -> bool {
        let mut offset = 0;
        while self.current_at(offset) == Some(&TokenKind::Newline) {
            offset += 1;
        }
        matches!(self.current_at(offset), Some(TokenKind::Eof) | None)
    }

    pub fn parse(&mut self) -> Result<Program> {
        let mut statements = Vec::new();

        self.skip_newlines();

        // `None` is checked as well as `Eof`: a token stream handed straight
        // to `Parser::new` need not end in `Eof`, and without this the loop
        // would spin forever once `current()` runs off the end.
        while let Some(token) = self.current() {
            if token.kind == TokenKind::Eof {
                break;
            }
            if let Some(stmt) = self.parse_statement()? {
                statements.push(stmt);
            }
            self.skip_newlines();
        }

        Ok(Program {
            statements,
            annotations: std::mem::take(&mut self.annotations),
        })
    }

    /// The source lines on which the statement dispatcher read a terse
    /// `let`/`fn`/`ret` statement alias, in the order it read them.
    ///
    /// The AST cannot answer this — `let x = 1` and `set x to 1` build the same
    /// node — so the terse arms record the line as they take it. The stage-2
    /// corpus guard uses this to classify a source by its statement shape
    /// rather than the first word of a line.
    pub fn terse_alias_lines(&self) -> &[usize] {
        &self.terse_alias_lines
    }

    fn parse_statement(&mut self) -> Result<Option<Stmt>> {
        let opened_block = self.opens_block();
        let starter = self.block_starter();
        if opened_block {
            self.enter_block()?;
        }

        let result = match starter {
            Some(starter) => self.parse_block_statement_inner(starter),
            None => self.parse_statement_inner(),
        };

        // Expression nesting is counted per statement, so one long expression
        // cannot spend the budget of the next one.
        self.depth = 0;
        self.interp_depth.set(0);
        if opened_block {
            self.leave_block();
        }

        result
    }

    /// Dispatches a statement that opens a `... end` block.
    ///
    /// A block body is parsed by calling back into [`Parser::parse_statement`],
    /// so each nested block is one frame of parser stack. `parse_statement_inner`
    /// carries the temporaries of every statement arm and is large in an
    /// unoptimised build; routing block starters through this small dispatcher
    /// keeps the recursive path off that frame, so a chain at
    /// [`MAX_BLOCK_DEPTH`] stays inside a 2 MiB test thread stack instead of
    /// overflowing it before the depth check can report the limit.
    fn parse_block_statement_inner(&mut self, starter: BlockStarter) -> Result<Option<Stmt>> {
        let span = self.span();
        let allowed_before = self.visibility_declaration_allowed;
        // A module body is where a visibility modifier declares a module
        // surface; every other block's body is not, so a `private to` or
        // `public to` written in one is refused instead of parsed and discarded.
        self.visibility_declaration_allowed = matches!(starter, BlockStarter::Module);
        let stmt = (|| -> Result<Option<Statement>> {
            Ok(match starter {
                BlockStarter::If => self.parse_if()?,
                BlockStarter::Unless => self.parse_unless()?,
                BlockStarter::For => self.parse_for(false)?,
                BlockStarter::ParallelFor => self.parse_parallel_for()?,
                BlockStarter::Repeat => self.parse_repeat()?,
                BlockStarter::While => self.parse_while()?,
                BlockStarter::To => self.parse_function(Visibility::Public)?,
                BlockStarter::Fn => self.parse_terse_function()?,
                BlockStarter::Visibility => self.parse_visibility_declaration(allowed_before)?,
                BlockStarter::Object => self.parse_object()?,
                BlockStarter::Enum => Some(self.parse_enum()?),
                BlockStarter::Try => self.parse_try()?,
                BlockStarter::Test => self.parse_test()?,
                BlockStarter::Module => self.parse_module()?,
                BlockStarter::Using => Some(self.parse_using()?),
                BlockStarter::When => Some(self.parse_when()?),
                BlockStarter::LruCache => Some(self.parse_cached_function()?),
                BlockStarter::AsyncTo => self.parse_async_function(Visibility::Public)?,
            })
        })();
        self.visibility_declaration_allowed = allowed_before;
        let stmt = stmt?;
        Ok(self.wrap_statement(span, stmt))
    }

    /// Wraps a parsed statement in its source span, extending the span over a
    /// `module` declaration's closing `end`.
    fn wrap_statement(&self, span: Span, stmt: Option<Statement>) -> Option<Stmt> {
        let span = match &stmt {
            Some(Statement::Module { .. }) => match self
                .pos
                .checked_sub(1)
                .and_then(|index| self.tokens.get(index))
            {
                Some(last) => Span::between(span.line, span.column, last.end_line, last.end_column),
                None => span,
            },
            _ => span,
        };
        stmt.map(|statement| Stmt { span, statement })
    }

    fn parse_statement_inner(&mut self) -> Result<Option<Stmt>> {
        let span = self.span();
        let token = match self.current() {
            Some(t) => t.clone(),
            None => return Ok(None),
        };

        // The block-opening forms — `if`, `unless`, `for`, `repeat`, `while`,
        // `to`, `object`, `try`, `test`, `module`, the contextual `using` and
        // `when`, and the contextual `lru_cache` decorator — are dispatched by
        // `parse_block_statement_inner` after `opens_block` (`block_starter`)
        // has counted the nesting level. They are deliberately absent here so
        // the block dispatcher is the only arm table for them.
        let stmt: Option<Statement> = match &token.kind {
            // Terse aliases are read positionally rather than reserved in
            // `KEYWORDS`. `let` and `ret` are ordinary identifiers everywhere
            // else, so an existing program that names a variable `let` or
            // `ret` keeps working; only the statement shapes `let name = …`
            // and `ret [expr]` are the compact spelling. The English forms
            // (`set … to`, `give back`) are untouched.
            TokenKind::Identifier(word) if word == "let" && self.terse_let_ahead() => {
                self.terse_alias_lines.push(token.line);
                self.parse_terse_set()?
            }
            TokenKind::Identifier(word) if word == "ret" && self.terse_ret_ahead() => {
                self.terse_alias_lines.push(token.line);
                self.parse_terse_ret()?
            }
            // `send value to channel` is read positionally rather than by
            // reserving `send`, so a program may still call a function or bind
            // a variable named `send`. `send(...)` stays an ordinary call.
            TokenKind::Identifier(word) if word == "send" && self.send_statement_ahead() => {
                self.parse_send()?
            }
            TokenKind::Say => {
                self.advance();
                let expr = self.parse_expression()?;
                Some(Statement::Say(expr))
            }
            TokenKind::Print => {
                self.advance();
                let expr = self.parse_expression()?;
                Some(Statement::Print(expr))
            }
            TokenKind::Set => self.parse_set()?,
            TokenKind::Constant => self.parse_constant()?,
            TokenKind::Export => self.parse_export()?,
            TokenKind::Break => {
                self.advance();
                Some(Statement::Break)
            }
            // `skip(...)` is the builtin call, not the loop-control word.
            // `skip` has no operand, so a `(` can only be the start of a call;
            // reading it as loop control left the call unreachable.
            TokenKind::Skip if matches!(self.current_at(1), Some(TokenKind::LeftParen)) => {
                let expr = self.parse_expression()?;
                Some(Statement::Expr(expr))
            }
            TokenKind::Skip => {
                self.advance();
                Some(Statement::Skip)
            }
            TokenKind::Return => {
                self.advance();
                let expr = if self.is_expression_start() {
                    Some(self.parse_expression()?)
                } else {
                    None
                };
                Some(Statement::Return(expr))
            }
            TokenKind::GiveBack => {
                let give_line = self.current().map(|token| token.line);
                self.advance();
                // `give back` is two words and therefore two tokens; the pair
                // is one statement. Reading only the first left the second to
                // start a statement of its own, so `give back 5` became a
                // valueless `give back` followed by the expression `5` — the
                // value was the block's last statement rather than the
                // function's answer.
                //
                // The pair is one statement only when both words are on the
                // same line. A `give` ending one line and a `back` starting the
                // next are two returns, not one, and the line check keeps them
                // apart even if the lexer ever stops emitting the newline
                // between them.
                if matches!(
                    self.current(),
                    Some(token)
                        if token.kind == TokenKind::GiveBack && Some(token.line) == give_line
                ) {
                    self.advance();
                }
                let expr = if self.is_expression_start() {
                    Some(self.parse_expression()?)
                } else {
                    None
                };
                Some(Statement::GiveBack(expr))
            }
            TokenKind::Expect => self.parse_expect()?,
            TokenKind::Import => {
                self.advance();
                let mut items = Vec::new();
                loop {
                    if let Some(Token {
                        kind: TokenKind::Identifier(name),
                        ..
                    }) = self.current()
                    {
                        let name = name.clone();
                        self.advance();

                        // `docs/GRAMMAR.md` § 3.1 keeps `import a.b as c` as a
                        // **Not Implemented** production, so refuse it by name
                        // rather than letting the `.` surface as an unrelated
                        // stray token.
                        if let Some(Token {
                            kind: TokenKind::Dot,
                            ..
                        }) = self.current()
                        {
                            return Err(Error::Parser(
                                "Dotted imports are not implemented; use 'import name' or \
                                 'import name as alias'"
                                    .to_string(),
                                self.span(),
                            ));
                        }

                        let alias =
                            match self.current().map(|t| &t.kind) {
                                // `as` is the spelling `SPEC.md` and
                                // `docs/GRAMMAR.md` § 3.1 write; `to` is the older
                                // one, kept because programs in `tests/` use it.
                                Some(TokenKind::As) | Some(TokenKind::To) => {
                                    self.advance();
                                    match self.current() {
                                        Some(Token {
                                            kind: TokenKind::Identifier(alias),
                                            ..
                                        }) => {
                                            let a = alias.clone();
                                            self.advance();
                                            Some(a)
                                        }
                                        _ => return Err(Error::Parser(
                                            "Expected alias name after the import alias keyword"
                                                .to_string(),
                                            self.span(),
                                        )),
                                    }
                                }
                                _ => None,
                            };

                        items.push(ImportItem { name, alias });
                    } else {
                        return Err(Error::Parser(
                            expected_name("module name", self.current()),
                            self.span(),
                        ));
                    }

                    if let Some(Token {
                        kind: TokenKind::Comma,
                        ..
                    }) = self.current()
                    {
                        self.advance();
                        continue;
                    }
                    break;
                }
                Some(Statement::Import(items))
            }
            TokenKind::Newline => {
                self.advance();
                return Ok(None);
            }
            _ => {
                let expr = self.parse_expression()?;
                Some(Statement::Expr(expr))
            }
        };

        // A module declaration spans from its `module` keyword to the `end`
        // that closes it. The bundler needs that closing line to place an
        // import after the declaration, once it has run, rather than before it.
        Ok(self.wrap_statement(span, stmt))
    }

    /// Whether the statement at the cursor is the terse assignment
    /// `let <name> = <value>` (or its field/multiple-target forms).
    ///
    /// `let` is not a reserved word: a program may still name a variable
    /// `let`. Only `let` followed on the same line by a target name is the
    /// alias, which is also the shape whose mixed spelling (`let x to 1`) has
    /// to be reported rather than silently split into two statements.
    ///
    /// The word `at` is the one target name that is also an operator, so it
    /// needs the same disambiguation [`Parser::terse_ret_ahead`] gives it:
    /// `let at 0` and `let at at` are the index expression on the variable
    /// `let` (the exact mirror of `ret at 0`), while `let at = 5` — whose `at`
    /// has no operand after it — is still the assignment to the variable `at`.
    /// Reading `let at 0` as an assignment rejected previously-accepted input
    /// with `Expected '=' after the name in a \`let\` assignment`.
    fn terse_let_ahead(&self) -> bool {
        if !self.is_word_ahead(0, "let") {
            return false;
        }
        let Some(first) = self.current() else {
            return false;
        };
        let Some(next) = self.tokens.get(self.pos + 1) else {
            return false;
        };
        if next.line != first.line {
            return false;
        }
        match &next.kind {
            TokenKind::Identifier(word) if word == "at" => {
                let after = self.tokens.get(self.pos + 2);
                !after.is_some_and(|operand| {
                    operand.line == next.line
                        && Self::kind_starts_operand(&operand.kind)
                        // `to` is in the operand table for function literals
                        // and ranges, but after `let at` it can only be the
                        // mixed spelling `let at to 1`, which must keep its
                        // "cannot be mixed" diagnostic rather than be read as
                        // an index operand.
                        && operand.kind != TokenKind::To
                })
            }
            TokenKind::Identifier(_) | TokenKind::This => true,
            _ => false,
        }
    }

    /// Whether the statement at the cursor is the terse return `ret [expr]`.
    ///
    /// A `ret` that continues as a property read, a call/index, an `at` index
    /// or a binary expression (`ret.x`, `ret(1)`, `ret[0]`, `ret at 0`,
    /// `ret - 1`, `ret = 1`, `ret is 5`, `ret + 1`) is still the ordinary
    /// variable or function named `ret`, so those shapes are left to the
    /// expression parser. Everything else at a statement start is the compact
    /// `give back` spelling. Unary `-` and `!`/`not` are return operands: a
    /// negative result is the shape `ret -1` a terse writer reaches for most.
    fn terse_ret_ahead(&self) -> bool {
        if !self.is_word_ahead(0, "ret") {
            return false;
        }
        let Some(first) = self.current() else {
            return false;
        };
        let Some(next) = self.tokens.get(self.pos + 1) else {
            return true;
        };
        if next.line != first.line {
            return true;
        }
        match &next.kind {
            TokenKind::Equal
            | TokenKind::NotEqual
            | TokenKind::Dot
            | TokenKind::Less
            | TokenKind::LessEqual
            | TokenKind::Greater
            | TokenKind::GreaterEqual
            | TokenKind::Plus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Mod
            | TokenKind::And
            | TokenKind::Or
            | TokenKind::Is
            | TokenKind::In => false,
            // `ret -1` / `ret -x` is a unary negative return when the `-` is
            // separated from `ret` and attached to its operand; `ret - 1` and
            // `ret-1` keep parsing as subtraction from the variable `ret`.
            TokenKind::Minus => {
                let separate_before = next.column > first.end_column;
                let attached_after = self.tokens.get(self.pos + 2).is_some_and(|operand| {
                    operand.line == next.line && operand.column == next.end_column
                });
                separate_before && attached_after
            }
            // A call or bracket index written tight against `ret` is a
            // postfix expression on the variable; separated, `(expr)` and
            // `[items]` are the returned expression and list literal.
            TokenKind::LeftParen | TokenKind::LeftBracket => next.column != first.end_column,
            TokenKind::Identifier(word) if word == "at" => {
                // `ret at 0` is indexing the variable `ret`; without an
                // operand on the same line, `ret at` returns the variable `at`.
                // `to` is in the operand table for function literals and
                // ranges, but after `ret at` it is not an index operand, the
                // same exclusion the mirrored `let` guard makes for `let at
                // to 1`.
                !self.tokens.get(self.pos + 2).is_some_and(|operand| {
                    operand.line == next.line
                        && Self::kind_starts_operand(&operand.kind)
                        && operand.kind != TokenKind::To
                })
            }
            _ => true,
        }
    }

    /// Consumes the single `=` separator of a terse assignment.
    ///
    /// `==` is a single `TokenKind::Equal` token too, so its width is what
    /// tells the assignment `=` from the equality spelling: accepting `==`
    /// here would turn `let x == 1` into an assignment to 1. A `to` separator
    /// is refused with the mixed-form diagnostic rather than parsed as a
    /// second statement.
    fn expect_terse_equal(&mut self) -> Result<()> {
        let Some(token) = self.current().cloned() else {
            return Err(Error::Parser(
                "Expected '=' after the name in a `let` assignment".to_string(),
                self.span(),
            ));
        };
        match token.kind {
            TokenKind::Equal
                if token.line == token.end_line
                    && token.end_column.saturating_sub(token.column) < 2 =>
            {
                self.advance();
                Ok(())
            }
            TokenKind::Equal => Err(Error::Parser(
                "A `let` assignment uses one '='; '==' compares for equality".to_string(),
                token.span(),
            )),
            TokenKind::To | TokenKind::Is | TokenKind::NotEqual => Err(Error::Parser(
                format!(
                    "A `let` assignment uses '=' not {}; `set ... to` is the English form, \
                     and the two styles cannot be mixed",
                    token_spelling(&token)
                ),
                token.span(),
            )),
            _ => Err(Error::Parser(
                format!(
                    "Expected '=' after the name in a `let` assignment, found {}",
                    token_spelling(&token)
                ),
                token.span(),
            )),
        }
    }

    /// Consumes the English `to` of `set ... to` / `constant ... to`, naming
    /// a terse delimiter written in its place as the mixed-style mistake it is.
    fn expect_english_assignment_to(&mut self, head: &str) -> Result<()> {
        if let Some(token) = self.current() {
            if matches!(
                token.kind,
                TokenKind::Equal | TokenKind::NotEqual | TokenKind::Is
            ) {
                return Err(Error::Parser(
                    format!(
                        "`{head} ... to` uses 'to', not {}; `let ... =` is the terse form, \
                         and the two styles cannot be mixed",
                        token_spelling(token)
                    ),
                    token.span(),
                ));
            }
        }
        self.expect(&TokenKind::To)?;
        Ok(())
    }

    /// Parses `let x = value`, `let a, b = x, y` and `let obj.field = value`
    /// into the same statements `set ... to` builds.
    fn parse_terse_set(&mut self) -> Result<Option<Statement>> {
        self.advance(); // consume 'let'

        let name_span = self.span();
        let name_is_this = matches!(
            self.current(),
            Some(Token {
                kind: TokenKind::This,
                ..
            })
        );
        let name = match self.current() {
            Some(Token {
                kind: TokenKind::Identifier(name),
                ..
            }) => {
                let n = name.clone();
                self.advance();
                n
            }
            Some(Token {
                kind: TokenKind::This,
                ..
            }) => {
                self.advance();
                "this".to_string()
            }
            _ => {
                return Err(Error::Parser(
                    expected_name("variable name", self.current()),
                    self.span(),
                ))
            }
        };

        if let Some(Token {
            kind: TokenKind::Dot,
            ..
        }) = self.current()
        {
            self.advance();
            let property = match self.current() {
                Some(Token {
                    kind: TokenKind::Identifier(prop),
                    ..
                }) => {
                    let p = prop.clone();
                    self.advance();
                    p
                }
                _ => {
                    return Err(Error::Parser(
                        expected_name("property name", self.current()),
                        self.span(),
                    ))
                }
            };
            self.expect_terse_equal()?;
            let value = self.parse_expression()?;
            return Ok(Some(Statement::SetProperty {
                object: name,
                property,
                value,
            }));
        }

        if let Some(Token {
            kind: TokenKind::Comma,
            ..
        }) = self.current()
        {
            if name_is_this {
                return Err(Error::Parser(
                    "`let this` cannot be one of several targets; \
                     `let this = value` takes a single value"
                        .to_string(),
                    name_span,
                ));
            }
            let mut names = vec![name];
            let mut name_spans = vec![name_span];
            let mut last_comma = self.span();
            while let Some(Token {
                kind: TokenKind::Comma,
                ..
            }) = self.current()
            {
                last_comma = self.span();
                self.advance();
                match self.current() {
                    Some(Token {
                        kind: TokenKind::Identifier(name),
                        ..
                    }) => {
                        let n = name.clone();
                        let span = self.span();
                        self.advance();
                        names.push(n);
                        name_spans.push(span);
                    }
                    _ => {
                        return Err(Error::Parser(
                            expected_name("variable name", self.current()),
                            self.span(),
                        ))
                    }
                }
            }

            self.expect_terse_equal()?;
            let mut values = vec![self.parse_expression()?];
            while let Some(Token {
                kind: TokenKind::Comma,
                ..
            }) = self.current()
            {
                last_comma = self.span();
                self.advance();
                values.push(self.parse_expression()?);
            }

            if names.len() != values.len() {
                return Err(Error::Parser(
                    format!(
                        "Multiple assignment has {} names but {} values",
                        names.len(),
                        values.len()
                    ),
                    last_comma,
                ));
            }

            let mut seen = std::collections::HashSet::new();
            for (name, span) in names.iter().zip(&name_spans) {
                if !seen.insert(name) {
                    return Err(Error::Parser(
                        format!("Multiple assignment declares '{}' more than once", name),
                        *span,
                    ));
                }
            }

            return Ok(Some(Statement::SetMultiple { names, values }));
        }

        self.expect_terse_equal()?;
        let value = self.parse_expression()?;

        if let Some(Token {
            kind: TokenKind::Comma,
            ..
        }) = self.current()
        {
            let mut values = 1;
            let mut last_comma = self.span();
            while let Some(Token {
                kind: TokenKind::Comma,
                ..
            }) = self.current()
            {
                last_comma = self.span();
                self.advance();
                self.parse_expression()?;
                values += 1;
            }
            return Err(Error::Parser(
                format!("A let with 1 name cannot take {values} values"),
                last_comma,
            ));
        }

        Ok(Some(Statement::Set { name, value }))
    }

    /// Parses `ret [expr]` into the same [`Statement::GiveBack`] that
    /// `give back [expr]` builds.
    ///
    /// The operand must start on the same line as `ret`, mirroring the
    /// decision [`Parser::terse_ret_ahead`] already made: a `ret` whose next
    /// token is on a later line is the bare return, so the next line stays its
    /// own statement. The lexer's `Newline` tokens keep a real file's lines
    /// apart on their own, but the lookahead's answer and this parser's must
    /// not be two different rules: the terse formatter writes
    /// `GiveBack(None)` as `ret` and `Set` as `let … = …`, and `let` is an
    /// ordinary identifier that a return would otherwise take as its operand.
    fn parse_terse_ret(&mut self) -> Result<Option<Statement>> {
        let ret_line = self.current().map(|token| token.line);
        self.advance(); // consume 'ret'
        let starts_operand = match (ret_line, self.current()) {
            (Some(line), Some(token)) => {
                token.line == line && Self::kind_starts_expression(&token.kind)
            }
            _ => false,
        };
        let expr = if starts_operand {
            Some(self.parse_expression()?)
        } else {
            None
        };
        Ok(Some(Statement::GiveBack(expr)))
    }

    fn parse_set(&mut self) -> Result<Option<Statement>> {
        let statement_span = self.span();
        self.advance(); // consume 'set'

        let name_span = self.span();
        let name = match self.current() {
            Some(Token {
                kind: TokenKind::Identifier(name),
                ..
            }) => {
                let n = name.clone();
                self.advance();
                n
            }
            // `set this.field to …` is how a method writes to the object it was
            // called on, so `this` is a name a `set` accepts as a target.
            Some(Token {
                kind: TokenKind::This,
                ..
            }) => {
                self.advance();
                "this".to_string()
            }
            _ => {
                return Err(Error::Parser(
                    expected_name("variable name", self.current()),
                    self.span(),
                ))
            }
        };

        // A gradual annotation on the name: `set x : number to 1`.
        let annotation = self.parse_optional_annotation()?;

        // Check for property access: set x.y to value
        if let Some(Token {
            kind: TokenKind::Dot,
            ..
        }) = self.current()
        {
            if let Some((_, annotation_span)) = &annotation {
                return Err(Error::Parser(
                    "A property assignment cannot carry a type annotation".to_string(),
                    *annotation_span,
                ));
            }
            self.advance();
            let property = match self.current() {
                Some(Token {
                    kind: TokenKind::Identifier(prop),
                    ..
                }) => {
                    let p = prop.clone();
                    self.advance();
                    p
                }
                _ => {
                    return Err(Error::Parser(
                        expected_name("property name", self.current()),
                        self.span(),
                    ))
                }
            };

            self.expect_english_assignment_to("set")?;
            let value = self.parse_expression()?;

            return Ok(Some(Statement::SetProperty {
                object: name,
                property,
                value,
            }));
        }

        if let Some(Token {
            kind: TokenKind::Comma,
            ..
        }) = self.current()
        {
            if let Some((_, annotation_span)) = &annotation {
                return Err(Error::Parser(
                    "A multiple assignment cannot carry a type annotation".to_string(),
                    *annotation_span,
                ));
            }
            let mut names = vec![name];
            let mut name_spans = vec![name_span];
            let mut last_comma = self.span();
            while let Some(Token {
                kind: TokenKind::Comma,
                ..
            }) = self.current()
            {
                last_comma = self.span();
                self.advance();
                match self.current() {
                    Some(Token {
                        kind: TokenKind::Identifier(name),
                        ..
                    }) => {
                        let n = name.clone();
                        let span = self.span();
                        self.advance();
                        names.push(n);
                        name_spans.push(span);
                    }
                    _ => {
                        return Err(Error::Parser(
                            expected_name("variable name", self.current()),
                            self.span(),
                        ))
                    }
                }
            }

            self.expect_english_assignment_to("set")?;
            let mut values = vec![self.parse_expression()?];
            while let Some(Token {
                kind: TokenKind::Comma,
                ..
            }) = self.current()
            {
                last_comma = self.span();
                self.advance();
                values.push(self.parse_expression()?);
            }

            if names.len() != values.len() {
                return Err(Error::Parser(
                    format!(
                        "Multiple assignment has {} names but {} values",
                        names.len(),
                        values.len()
                    ),
                    last_comma,
                ));
            }

            let mut seen = std::collections::HashSet::new();
            for (name, span) in names.iter().zip(&name_spans) {
                if !seen.insert(name) {
                    return Err(Error::Parser(
                        format!("Multiple assignment declares '{}' more than once", name),
                        *span,
                    ));
                }
            }

            return Ok(Some(Statement::SetMultiple { names, values }));
        }

        if let Some((ty, span)) = annotation {
            self.annotations.push(Annotation {
                target: AnnotationTarget::Binding {
                    statement: statement_span,
                },
                ty,
                span,
            });
        }

        self.expect_english_assignment_to("set")?;
        let value = self.parse_expression()?;

        // A comma here means more right-hand sides were written than the one
        // name on the left. `set x to 1, 2` is not a multiple assignment (there
        // is no comma between names), so report the arity mismatch rather than
        // letting the comma fall through as an unrelated stray token.
        if let Some(Token {
            kind: TokenKind::Comma,
            ..
        }) = self.current()
        {
            let mut values = 1;
            let mut last_comma = self.span();
            while let Some(Token {
                kind: TokenKind::Comma,
                ..
            }) = self.current()
            {
                last_comma = self.span();
                self.advance();
                self.parse_expression()?;
                values += 1;
            }
            return Err(Error::Parser(
                format!("A set with 1 name cannot take {values} values"),
                last_comma,
            ));
        }

        Ok(Some(Statement::Set { name, value }))
    }

    /// Parses `constant NAME to <expr>` — a `set` whose name may not be bound
    /// again afterwards, so the runtime can refuse a later assignment to it.
    fn parse_constant(&mut self) -> Result<Option<Statement>> {
        let statement_span = self.span();
        self.advance(); // consume 'constant'

        let name = match self.current() {
            Some(Token {
                kind: TokenKind::Identifier(name),
                ..
            }) => {
                let n = name.clone();
                self.advance();
                n
            }
            _ => {
                return Err(Error::Parser(
                    expected_name("constant name after 'constant'", self.current()),
                    self.span(),
                ))
            }
        };

        if let Some((ty, span)) = self.parse_optional_annotation()? {
            self.annotations.push(Annotation {
                target: AnnotationTarget::Constant {
                    statement: statement_span,
                },
                ty,
                span,
            });
        }

        self.expect_english_assignment_to("constant")?;
        let value = self.parse_expression()?;

        Ok(Some(Statement::Constant { name, value }))
    }

    fn parse_if(&mut self) -> Result<Option<Statement>> {
        self.advance(); // consume 'if'
        let condition = self.parse_expression()?;

        self.skip_newlines();
        self.expect(&TokenKind::Then)?;
        self.skip_newlines();

        let mut then_branch = Vec::new();
        while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::Else)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
        {
            if let Some(stmt) = self.parse_statement()? {
                then_branch.push(stmt);
            }
            self.skip_newlines();
        }

        let mut else_branch = Vec::new();
        let mut end_consumed = false;

        if let Some(Token {
            kind: TokenKind::Else,
            line: else_line,
            ..
        }) = self.current()
        {
            let else_line = *else_line;
            self.advance();
            self.skip_newlines();

            // `else if` on the same line is another arm of this `if`, not a
            // nested `if` inside its `else` body: the chain shares one `end`.
            // A newline between the two words makes the `if` an ordinary
            // statement in the `else` body again, which is why the line is
            // compared rather than only the token kind.
            let is_else_if = matches!(
                self.current(),
                Some(Token {
                    kind: TokenKind::If,
                    line,
                    ..
                }) if *line == else_line
            );

            if is_else_if {
                if let Some(stmt) = self.parse_statement()? {
                    else_branch.push(stmt);
                }
                // The nested chain consumed the one `end` this whole `if`
                // shares; expecting another here is the bug this form had.
                end_consumed = true;
            } else {
                while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
                    && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
                {
                    if let Some(stmt) = self.parse_statement()? {
                        else_branch.push(stmt);
                    }
                    self.skip_newlines();
                }
            }
        }

        if !end_consumed {
            self.expect(&TokenKind::End)?;
        }

        Ok(Some(Statement::If {
            condition,
            then_branch,
            else_branch,
        }))
    }

    /// Parses `unless <expr> then ... end`.
    ///
    /// The condition grammar is `if`'s — the same [`Parser::parse_expression`]
    /// call — and the block is closed by the same `end`. There is no `else`
    /// arm: `else` here is a token the grammar does not accept, and it fails
    /// at [`Parser::expect`] with a spanned parser error rather than being
    /// swallowed as an alternative branch.
    fn parse_unless(&mut self) -> Result<Option<Statement>> {
        self.advance(); // consume 'unless'
        let condition = self.parse_expression()?;

        self.skip_newlines();
        self.expect(&TokenKind::Then)?;
        self.skip_newlines();

        let mut body = Vec::new();
        while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
        {
            if let Some(stmt) = self.parse_statement()? {
                body.push(stmt);
            }
            self.skip_newlines();
        }

        self.expect(&TokenKind::End)?;

        Ok(Some(Statement::Unless { condition, body }))
    }

    /// Whether the cursor is the `when` of a `when ... matches` statement.
    ///
    /// `when` is an ordinary identifier — a program may bind it, read it and
    /// pass it — so the statement is recognised by position as well as by
    /// word: a statement that begins with `when` and has an expression after
    /// it. A `when` followed by a newline, a closing `end`, or an operator is
    /// the name again and is left to the expression parser.
    fn when_statement_ahead(&self) -> bool {
        self.is_word_ahead(0, "when")
            && matches!(
                self.current_at(1),
                Some(kind) if Self::kind_starts_expression(kind)
            )
    }

    /// Whether the cursor is the `using` of a
    /// `using <resource> as <name> then ... end` statement.
    ///
    /// `using` is an ordinary identifier, so the statement is recognised by
    /// shape: the word at the start of a statement, followed by an expression
    /// and a top-level `as` before the line ends. The missing-`as` shape
    /// `using <expr> <name> then` is also recognised so `parse_using` can
    /// report the missing keyword by name instead of leaving it to the
    /// expression parser. A variable named `using`, and a call or arithmetic
    /// expression that merely reads it, have neither shape and are left to the
    /// expression parser.
    fn using_statement_ahead(&self) -> bool {
        if !self.is_word_ahead(0, "using") {
            return false;
        }
        let mut depth = 0i32;
        let mut offset = 1;
        loop {
            let Some(token) = self.tokens.get(self.pos + offset) else {
                return false;
            };
            match &token.kind {
                TokenKind::Eof => return false,
                TokenKind::Newline if depth == 0 => return false,
                TokenKind::LeftParen | TokenKind::LeftBracket | TokenKind::LeftBrace => {
                    depth += 1;
                }
                TokenKind::RightParen | TokenKind::RightBracket | TokenKind::RightBrace => {
                    depth -= 1;
                    if depth < 0 {
                        return false;
                    }
                }
                TokenKind::As if depth == 0 => return true,
                TokenKind::Then if depth == 0 => {
                    return offset > 1
                        && matches!(
                            self.tokens
                                .get(self.pos + offset - 1)
                                .map(|token| &token.kind),
                            Some(TokenKind::Identifier(_))
                        );
                }
                _ => {}
            }
            offset += 1;
        }
    }

    /// Parses `using <resource> as <name> then ... end`.
    ///
    /// The resource expression is read with the ordinary expression parser,
    /// which stops before the reserved word `as`. `as` must be on the same line
    /// as the resource, which is what [`Parser::using_statement_ahead`] and
    /// [`using_statement_ahead_at`] both require. A missing `as`, `then` or
    /// `end` is reported naming the keyword and the token that was written
    /// instead (or that the input ended where the keyword was owed).
    fn parse_using(&mut self) -> Result<Statement> {
        self.advance(); // consume 'using'
        let resource = self.parse_expression()?;
        self.expect_using_keyword(&TokenKind::As, "as")?;
        let name = match self.current() {
            Some(Token {
                kind: TokenKind::Identifier(name),
                ..
            }) => {
                let name = name.clone();
                self.advance();
                name
            }
            _ => {
                return Err(Error::Parser(
                    expected_name("resource name after 'as'", self.current()),
                    self.span(),
                ))
            }
        };
        self.skip_newlines();
        self.expect_using_keyword(&TokenKind::Then, "then")?;
        self.skip_newlines();
        let body = self.parse_block_body()?;
        self.expect_using_keyword(&TokenKind::End, "end")?;
        Ok(Statement::Using {
            resource,
            name,
            body,
        })
    }

    /// `expect` for a keyword that closes or divides a `using` statement.
    ///
    /// At the end of the input `expect` says only "Unexpected end of input",
    /// which does not say which keyword was owed. Naming it here keeps the
    /// missing-`then` and missing-`end` diagnostics explicit.
    fn expect_using_keyword(&mut self, kind: &TokenKind, expected: &str) -> Result<Token> {
        if matches!(
            self.current().map(|token| &token.kind),
            None | Some(TokenKind::Eof)
        ) {
            return Err(Error::Parser(
                format!("Expected '{expected}' in 'using' statement but reached end of input"),
                self.span(),
            ));
        }
        self.expect(kind)
    }

    /// Parses `when <value> matches <pattern> [if <guard>] then ... end`.
    ///
    /// The value is read once, by the ordinary expression parser, so the
    /// statement adds no expression grammar of its own. Every arm after the
    /// first may start on a new line; the `matches` that opens one is what ends
    /// the arm before it, exactly as `else` ends the branch of an `if`.
    fn parse_when(&mut self) -> Result<Statement> {
        self.advance(); // consume 'when'
        let value = self.parse_expression()?;
        self.skip_newlines();

        let mut arms = Vec::new();
        let mut otherwise = None;
        loop {
            if self.is_word_ahead(0, "matches") {
                self.advance(); // consume 'matches'
                let pattern = self.parse_pattern()?;
                let guard =
                    if matches!(self.current().map(|token| &token.kind), Some(TokenKind::If)) {
                        self.advance();
                        Some(self.parse_expression()?)
                    } else {
                        None
                    };
                self.skip_newlines();
                self.expect(&TokenKind::Then)?;
                self.skip_newlines();
                let body = self.parse_when_arm_body()?;
                arms.push(MatchArm {
                    pattern,
                    guard,
                    body,
                });
                continue;
            }
            if self.is_word_ahead(0, "otherwise") {
                self.advance(); // consume 'otherwise'
                self.skip_newlines();
                otherwise = Some(self.parse_when_arm_body()?);
            }
            break;
        }

        if arms.is_empty() {
            return Err(Error::Parser(
                "A 'when' statement needs at least one 'matches' arm before 'otherwise' or 'end'"
                    .to_string(),
                self.span(),
            ));
        }

        self.expect(&TokenKind::End)?;

        Ok(Statement::When {
            value,
            arms,
            otherwise,
        })
    }

    /// Parses the statements of one arm, up to the word that opens the next one.
    ///
    /// An arm body ends at `matches`, at `otherwise`, or at the `end` that
    /// closes the statement. `matches` and `otherwise` are ordinary names
    /// outside an arm, so only a statement that begins with one ends the arm —
    /// `say matches` still reads the variable.
    fn parse_when_arm_body(&mut self) -> Result<Vec<Stmt>> {
        let mut body = Vec::new();
        while !self.at_when_arm_end() {
            if let Some(stmt) = self.parse_statement()? {
                body.push(stmt);
            }
            self.skip_newlines();
        }
        Ok(body)
    }

    fn at_when_arm_end(&self) -> bool {
        self.is_word_ahead(0, "matches")
            || self.is_word_ahead(0, "otherwise")
            || matches!(
                self.current().map(|token| &token.kind),
                Some(TokenKind::End) | Some(TokenKind::Eof) | None
            )
    }

    /// Parses one pattern, refusing a pattern that binds the same name twice.
    ///
    /// Two bindings of one name would have to mean either "these two parts are
    /// equal" or "the second wins", and neither is what the source says. The
    /// refusal names the pattern, which is the only part of the statement the
    /// reader has to change.
    fn parse_pattern(&mut self) -> Result<Pattern> {
        let pattern = self.parse_pattern_at(0)?;
        let mut seen = std::collections::HashSet::new();
        for name in pattern.binding_names() {
            if !seen.insert(name) {
                return Err(Error::Parser(
                    format!("A pattern may not bind '{name}' twice; rename one of them"),
                    self.span(),
                ));
            }
        }
        Ok(pattern)
    }

    fn parse_pattern_at(&mut self, depth: usize) -> Result<Pattern> {
        if depth > MAX_PATTERN_DEPTH {
            return Err(Error::Parser(
                format!("pattern nests more than {MAX_PATTERN_DEPTH} levels deep"),
                self.span(),
            ));
        }

        let token = match self.current() {
            Some(token) => token.clone(),
            None => {
                return Err(Error::Parser(
                    "Expected a pattern but the program ended".to_string(),
                    self.span(),
                ))
            }
        };

        match token.kind {
            TokenKind::Number(number) => {
                self.advance();
                Ok(Pattern::Number(number))
            }
            TokenKind::Minus => {
                self.advance();
                match self.current().map(|token| token.kind.clone()) {
                    Some(TokenKind::Number(number)) => {
                        self.advance();
                        Ok(Pattern::Number(-number))
                    }
                    _ => Err(Error::Parser(
                        "Expected a number after '-' in a pattern".to_string(),
                        self.span(),
                    )),
                }
            }
            TokenKind::Text(text) => {
                self.advance();
                Ok(Pattern::Text(text))
            }
            TokenKind::YesNo(flag) => {
                self.advance();
                Ok(Pattern::YesNo(flag))
            }
            TokenKind::Nothing => {
                self.advance();
                Ok(Pattern::Nothing)
            }
            TokenKind::Identifier(name) => {
                self.advance();
                Ok(Pattern::Bind(name))
            }
            TokenKind::LeftBracket => self.parse_list_pattern(depth),
            TokenKind::LeftBrace => self.parse_record_pattern(depth),
            other => Err(Error::Parser(
                format!("Expected a pattern but got {}", expected_token(&other)),
                self.span(),
            )),
        }
    }

    /// Parses `[a, b]`, `[]`, or `[a, ...rest]`.
    fn parse_list_pattern(&mut self, depth: usize) -> Result<Pattern> {
        self.advance(); // consume '['
        let mut items = Vec::new();
        let mut rest = None;

        loop {
            self.skip_newlines();
            if matches!(
                self.current().map(|token| &token.kind),
                Some(TokenKind::RightBracket)
            ) {
                self.advance();
                break;
            }

            if self.at_rest_marker() {
                self.advance();
                self.advance();
                self.advance();
                let name = match self.current().map(|token| token.kind.clone()) {
                    Some(TokenKind::Identifier(name)) => name,
                    _ => {
                        return Err(Error::Parser(
                            "Expected a name after '...' in a list pattern".to_string(),
                            self.span(),
                        ))
                    }
                };
                self.advance();
                rest = Some(name);
                self.skip_newlines();
                if matches!(
                    self.current().map(|token| &token.kind),
                    Some(TokenKind::Comma)
                ) {
                    self.advance();
                    self.skip_newlines();
                }
                if !matches!(
                    self.current().map(|token| &token.kind),
                    Some(TokenKind::RightBracket)
                ) {
                    return Err(Error::Parser(
                        "A rest pattern '...name' must be the last element of a list pattern"
                            .to_string(),
                        self.span(),
                    ));
                }
                self.advance();
                break;
            }

            let item = self.parse_pattern_at(depth + 1)?;
            items.push(item);
            self.skip_newlines();

            if matches!(
                self.current().map(|token| &token.kind),
                Some(TokenKind::Comma)
            ) {
                self.advance();
                continue;
            }
            if matches!(
                self.current().map(|token| &token.kind),
                Some(TokenKind::RightBracket)
            ) {
                self.advance();
                break;
            }
            return Err(Error::Parser(
                "Expected ',' or ']' after a list pattern element".to_string(),
                self.span(),
            ));
        }

        Ok(Pattern::List { items, rest })
    }

    /// Parses `{key: pattern, ...}`.
    fn parse_record_pattern(&mut self, depth: usize) -> Result<Pattern> {
        self.advance(); // consume '{'
        let mut fields = Vec::new();

        loop {
            self.skip_newlines();
            if matches!(
                self.current().map(|token| &token.kind),
                Some(TokenKind::RightBrace)
            ) {
                self.advance();
                break;
            }

            let key = match self.current().map(|token| token.kind.clone()) {
                Some(TokenKind::Identifier(name)) | Some(TokenKind::Text(name)) => name,
                _ => {
                    return Err(Error::Parser(
                        "Expected a field name in a record pattern".to_string(),
                        self.span(),
                    ))
                }
            };
            self.advance();
            self.skip_newlines();
            if !matches!(
                self.current().map(|token| &token.kind),
                Some(TokenKind::Colon)
            ) {
                return Err(Error::Parser(
                    format!("Expected ':' after '{key}' in a record pattern"),
                    self.span(),
                ));
            }
            self.advance();
            self.skip_newlines();

            let pattern = self.parse_pattern_at(depth + 1)?;
            fields.push((key, pattern));
            self.skip_newlines();

            if matches!(
                self.current().map(|token| &token.kind),
                Some(TokenKind::Comma)
            ) {
                self.advance();
                continue;
            }
            if matches!(
                self.current().map(|token| &token.kind),
                Some(TokenKind::RightBrace)
            ) {
                self.advance();
                break;
            }
            return Err(Error::Parser(
                "Expected ',' or '}' after a record pattern field".to_string(),
                self.span(),
            ));
        }

        Ok(Pattern::Record { fields })
    }

    /// Whether the cursor is the `...` of a rest pattern. The lexer has no
    /// three-dot token, so it is read as the three `Dot`s it is.
    fn at_rest_marker(&self) -> bool {
        matches!(self.current_at(0), Some(TokenKind::Dot))
            && matches!(self.current_at(1), Some(TokenKind::Dot))
            && matches!(self.current_at(2), Some(TokenKind::Dot))
    }

    /// Whether the cursor is the contextual `parallel for each` statement.
    fn parallel_for_statement_ahead(&self) -> bool {
        matches!(
            (self.current(), self.current_at(1)),
            (
                Some(Token {
                    kind: TokenKind::Identifier(word),
                    line: first_line,
                    ..
                }),
                Some(TokenKind::For)
            ) if word == "parallel"
                && self
                    .tokens
                    .get(self.pos + 1)
                    .is_some_and(|next| next.line == *first_line)
        )
    }

    fn parse_parallel_for(&mut self) -> Result<Option<Statement>> {
        self.advance(); // consume 'parallel'
        self.parse_for(true)
    }

    fn parse_for(&mut self, parallel: bool) -> Result<Option<Statement>> {
        self.advance(); // consume 'for'

        match self.current() {
            Some(Token {
                kind: TokenKind::Each,
                ..
            }) => {
                self.advance();

                let variable = match self.current() {
                    Some(Token {
                        kind: TokenKind::Identifier(name),
                        ..
                    }) => {
                        let n = name.clone();
                        self.advance();
                        n
                    }
                    _ => {
                        return Err(Error::Parser(
                            expected_name("variable name", self.current()),
                            self.span(),
                        ))
                    }
                };

                // `from A to B [by C]` and `in <iterable>` share the loop
                // variable and the body; only what sits between them differs.
                if self.current().map(|t| &t.kind) == Some(&TokenKind::From) {
                    if parallel {
                        return Err(Error::Parser(
                            "parallel for each only supports `in <list>`, not a numeric range"
                                .to_string(),
                            self.span(),
                        ));
                    }
                    self.advance();

                    let start = self.parse_expression()?;
                    self.expect(&TokenKind::To)?;
                    let end = self.parse_expression()?;

                    let step = if self.at_range_step_marker() {
                        self.advance();
                        Some(self.parse_expression()?)
                    } else {
                        None
                    };

                    let body = self.parse_loop_body()?;

                    Ok(Some(Statement::ForRange {
                        variable,
                        start,
                        end,
                        step,
                        body,
                    }))
                } else {
                    self.expect(&TokenKind::In)?;
                    let iterable = self.parse_expression()?;
                    let body = self.parse_loop_body()?;

                    if parallel {
                        Ok(Some(Statement::ParallelForEach {
                            variable,
                            iterable,
                            body,
                        }))
                    } else {
                        Ok(Some(Statement::ForEach {
                            variable,
                            iterable,
                            body,
                        }))
                    }
                }
            }
            _ => Err(Error::Parser(
                "Expected 'each' after 'for'".to_string(),
                self.span(),
            )),
        }
    }

    /// Whether the token at the cursor is the `by` of a range loop's optional
    /// step.
    ///
    /// `by` is read positionally rather than taken from the `KEYWORDS` table
    /// because it is not a reserved word: reserving it would refuse
    /// `to can grow(by)` / `say by`, a parameter name the language has always
    /// allowed (`tests/bytecode_test.rs:602`). It means "step" in this one place
    /// and nowhere else, which is what a positional marker buys.
    ///
    /// The match is on the identifier's text rather than on a token kind,
    /// because there is no kind to match on: a `TokenKind::By` variant with no
    /// `KEYWORDS` entry and no lexer arm that produces it was a variant only a
    /// dead branch could reach. Promoting `by` to a reserved word is a change
    /// that has to make the lexer produce a kind of its own.
    fn at_range_step_marker(&self) -> bool {
        match self.current() {
            Some(Token {
                kind: TokenKind::Identifier(name),
                ..
            }) => name == "by",
            _ => false,
        }
    }

    /// Whether the token at the cursor is the `by` that LABELS the next call
    /// argument, as in `split("a,b", by ",")`.
    ///
    /// Both call sites read the word rather than a keyword token, for the same
    /// reason [`Parser::at_range_step_marker`] does: `by` is not reserved, so
    /// there is no `TokenKind` to match and the text is what there is.
    ///
    /// The second half of the test is what makes it a *label* rather than a
    /// variable: the token after `by` must be one that can begin an expression,
    /// judged by the same table [`Parser::kind_starts_expression`] judges the
    /// token at the cursor. So `split("a,b", by ",")` labels the separator, and
    /// `grow(by)` — where `by` is the parameter the language has always let a
    /// program name, with `)` after it — passes a variable.
    ///
    /// The test is the *positive* half of that table, never a blacklist of the
    /// tokens that do not begin an expression. A blacklist has to be kept in
    /// step with every new token kind, and when it was not it read `f(by + 1)`
    /// and `f(by is 1)` as labelled, dropping a `by` the program meant as a
    /// variable and turning working code into a parse error.
    ///
    /// A newline after `by` is skipped on both sides of the decision: the
    /// lookahead here walks over it and [`Parser::parse_postfix`] skips it again
    /// after the `advance()`. Classifying the label by looking past a newline
    /// while parsing it without would be a disagreement between the two halves.
    fn at_argument_label(&self) -> bool {
        if !self.at_range_step_marker() {
            return false;
        }
        let mut ahead = self.pos + 1;
        while ahead < self.tokens.len() && matches!(self.tokens[ahead].kind, TokenKind::Newline) {
            ahead += 1;
        }
        self.tokens
            .get(ahead)
            .map(|token| Self::kind_starts_expression(&token.kind))
            .unwrap_or(false)
    }

    /// Whether `callee` is one of the builtins SPEC.md writes an argument label
    /// for.
    ///
    /// SPEC.md:1017-1018 gives the label exactly two spellings — `text.split`,
    /// `text.join`, and their flat names — so the label is read for those and
    /// nowhere else. A label that any call accepted would be one more way to
    /// write a call that happens to work, and would silently swallow the `by` in
    /// `pow(2, by 10)` for a program that meant a variable. Refusing it there
    /// keeps `by` meaning what the specification says it means: `by` labels the
    /// separator of `split`/`join`, and everywhere else it is an ordinary word.
    fn callee_takes_argument_label(callee: Option<&str>) -> bool {
        matches!(callee, Some("split") | Some("join"))
    }

    /// Parses the `{ statement } 'end'` tail every loop form shares, consuming
    /// the `end`.
    fn parse_loop_body(&mut self) -> Result<Vec<Stmt>> {
        self.skip_newlines();

        let mut body = Vec::new();
        while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
        {
            if let Some(stmt) = self.parse_statement()? {
                body.push(stmt);
            }
            self.skip_newlines();
        }

        self.expect(&TokenKind::End)?;

        Ok(body)
    }

    fn parse_repeat(&mut self) -> Result<Option<Statement>> {
        self.advance(); // consume 'repeat'
        if self.opens_post_test_loop() {
            return self.parse_repeat_until();
        }
        let count = self.parse_expression()?;
        self.expect(&TokenKind::Times)?;
        self.skip_newlines();

        let mut body = Vec::new();
        while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
        {
            if let Some(stmt) = self.parse_statement()? {
                body.push(stmt);
            }
            self.skip_newlines();
        }

        self.expect(&TokenKind::End)?;

        Ok(Some(Statement::Repeat { count, body }))
    }

    /// Whether this `repeat` opens the post-test loop rather than the counted
    /// one.
    ///
    /// `repeat` opens two forms and the tokens after it are what tell them
    /// apart. The counted form is `repeat <expression> times`, all on one line,
    /// and the post-test form is `repeat` and a body an `until` ends — so what
    /// follows the keyword decides between them.
    ///
    /// Looking for an `until` anywhere would not do: it is at the *end* of the
    /// body, and a counted loop whose body holds a post-test loop of its own has
    /// one too, at a nesting level this parser is nowhere near yet. So the scan
    /// stops at the end of the line, where the counted form's `times` and the
    /// post-test form's `until` are the two keywords that can settle it.
    fn opens_post_test_loop(&self) -> bool {
        match self.current().map(|token| &token.kind) {
            // A `repeat` on a line of its own opens a body the lines after it
            // hold; the counted form always has its count on the keyword's line.
            Some(TokenKind::Newline) => true,
            // Nothing at all follows the keyword, so there is no count for the
            // counted form to read and this is a post-test loop that never got
            // its `until`. Saying so is a better diagnostic than an expression
            // error about a count that was never written.
            Some(TokenKind::Eof) | None => true,
            Some(_) => self.line_ends_in_until(),
        }
    }

    /// Whether the first of `until` and `times` written on the current line is
    /// an `until`.
    ///
    /// Only this line is looked at, for the reason
    /// [`Parser::opens_post_test_loop`] gives: a keyword on a later line belongs
    /// to a statement this parser has not reached. Within the line, the first of
    /// the two wins — `repeat 3 times` is the counted form whatever follows it,
    /// and `repeat set n to n + 1 until n is 3` is the post-test one.
    fn line_ends_in_until(&self) -> bool {
        let Some(first) = self.current() else {
            return false;
        };
        let line = first.line;
        for token in self.tokens[self.pos..].iter() {
            if token.line != line {
                return false;
            }
            match token.kind {
                TokenKind::Until => return true,
                TokenKind::Times => return false,
                _ => {}
            }
        }
        false
    }

    /// `repeat` { statement } `until` expression — the post-test loop, which is
    /// closed by the `until` line rather than by an `end` of its own.
    ///
    /// Its body runs before its condition is read, so the condition is not
    /// looked at until the body has had a turn: a `while`'s condition comes out
    /// false and no body runs at all, and this one's comes out true and one body
    /// has already run.
    fn parse_repeat_until(&mut self) -> Result<Option<Statement>> {
        self.skip_newlines();

        let mut body = Vec::new();
        while !matches!(
            self.current().map(|token| &token.kind),
            Some(TokenKind::Until) | Some(TokenKind::End) | Some(TokenKind::Eof)
        ) {
            if let Some(stmt) = self.parse_statement()? {
                body.push(stmt);
            }
            self.skip_newlines();
        }

        // The body stops at the `until`, and the loop is only written by one.
        // Reaching here without it means the program ends first — or ends with an
        // `end` that belongs to whatever block this loop was written inside — so
        // the diagnostic says which keyword is missing rather than reporting the
        // token found in its place.
        let until = self.expect(&TokenKind::Until).map_err(|_| {
            Error::Parser(
                "A `repeat` loop is closed by an `until <condition>`, and this one has not got one"
                    .to_string(),
                self.span(),
            )
        })?;
        let condition = self.parse_expression()?;

        Ok(Some(Statement::RepeatUntil {
            body,
            condition,
            condition_span: until.span(),
        }))
    }

    fn parse_while(&mut self) -> Result<Option<Statement>> {
        self.advance(); // consume 'while'
        let condition = self.parse_expression()?;
        self.skip_newlines();

        let mut body = Vec::new();
        while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
        {
            if let Some(stmt) = self.parse_statement()? {
                body.push(stmt);
            }
            self.skip_newlines();
        }

        self.expect(&TokenKind::End)?;

        Ok(Some(Statement::While { condition, body }))
    }

    fn parse_function(&mut self, visibility: Visibility) -> Result<Option<Statement>> {
        let span = self.span();
        self.advance(); // consume 'to'

        let ParsedCallable {
            name,
            type_params,
            params,
            needs,
            guarantees,
            body,
        } = self.parse_callable(Some(span))?;
        Ok(Some(Statement::Function {
            name,
            type_params,
            params,
            body,
            cache: None,
            needs,
            guarantees,
            visibility,
        }))
    }

    /// Whether the cursor is the contextual `async to ...` declaration.
    ///
    /// `async` is not a reserved word: it remains an ordinary identifier and
    /// only the same-line `to` after it makes the declaration shape.
    fn async_to_ahead(&self) -> bool {
        let Some(token) = self.current() else {
            return false;
        };
        if !matches!(&token.kind, TokenKind::Identifier(word) if word == "async") {
            return false;
        }
        matches!(
            self.tokens.get(self.pos + 1),
            Some(next) if next.kind == TokenKind::To && next.line == token.line
        )
    }

    /// Parses `async to name(...) ... end` into [`Statement::AsyncFunction`].
    fn parse_async_function(&mut self, visibility: Visibility) -> Result<Option<Statement>> {
        let span = self.span();
        Ok(Some(self.parse_async_declaration(visibility, None, span)?))
    }

    /// Parses the `async to` header after any prefix has been recognised.
    fn parse_async_declaration(
        &mut self,
        visibility: Visibility,
        cache: Option<usize>,
        span: Span,
    ) -> Result<Statement> {
        self.advance(); // consume 'async'
        self.advance(); // consume 'to'
        let ParsedCallable {
            name,
            type_params,
            params,
            needs,
            guarantees,
            body,
        } = self.parse_callable(Some(span))?;
        Ok(Statement::AsyncFunction {
            name,
            type_params,
            params,
            body,
            cache,
            needs,
            guarantees,
            visibility,
        })
    }

    /// Parses the terse `fn name(...) ... end` spelling into the same
    /// [`Statement::Function`] that `to name(...) ... end` builds.
    ///
    /// `fn` is not a reserved word, so [`Parser::terse_function_ahead`] only
    /// takes it when a function-name-shaped token follows on the same line.
    /// A malformed header with a literal in the name position is also taken so
    /// it fails in the parser naming the missing name instead of splitting into
    /// two expressions.
    fn parse_terse_function(&mut self) -> Result<Option<Statement>> {
        let span = self.span();
        if let Some(token) = self.current() {
            self.terse_alias_lines.push(token.line);
        }
        self.advance(); // consume 'fn'

        let ParsedCallable {
            name,
            type_params,
            params,
            needs,
            guarantees,
            body,
        } = self.parse_callable(Some(span))?;
        Ok(Some(Statement::Function {
            name,
            type_params,
            params,
            body,
            cache: None,
            needs,
            guarantees,
            visibility: Visibility::Public,
        }))
    }

    /// Whether the statement at the cursor is the terse `fn name(...)` function
    /// declaration rather than an expression on a variable named `fn`.
    ///
    /// `fn` stays an ordinary identifier like `let` and `ret`: `fn(3)`,
    /// `fn[0]`, `fn.field`, `fn at 0`, `fn + 1` and a bare `fn` remain
    /// expressions. A same-line identifier after `fn` is the declaration's
    /// name; `at` is guarded exactly as in [`Parser::terse_let_ahead`] because
    /// `fn at 0` is an index on the variable `fn`. A same-line literal in the
    /// name slot (`fn 5`, `fn "x"`) cannot continue an expression on `fn`, so
    /// it is taken as a malformed header that the callable parser rejects with
    /// a clear diagnostic.
    fn terse_function_ahead(&self) -> bool {
        terse_function_ahead_in(self.tokens.get(self.pos..).unwrap_or_default())
    }

    /// `public to name(...)`, `private to name(...)`, or the same modifiers
    /// before an `async to` declaration.
    ///
    /// The modifier is a keyword so that `private to helper()` cannot be read
    /// as a bare expression `private` followed by an ordinary public `to`, which
    /// is what it meant when `private` was an ordinary word: the modifier was
    /// silently discarded and the helper was published. Two modifiers on one
    /// declaration, or a modifier on anything that is not a `to` declaration,
    /// are parser errors naming what was written rather than being dropped.
    fn parse_visibility_declaration(&mut self, allowed: bool) -> Result<Option<Statement>> {
        if !allowed {
            return Err(Error::Parser(
                "`public` and `private` mark a `to` declaration that is a module member"
                    .to_string(),
                self.span(),
            ));
        }
        let visibility = match self.current().map(|token| &token.kind) {
            Some(TokenKind::Public) => Visibility::Public,
            Some(TokenKind::Private) => Visibility::Private,
            _ => {
                return Err(Error::Parser(
                    "Expected `public` or `private` to mark a declaration".to_string(),
                    self.span(),
                ))
            }
        };
        self.advance();

        if let Some(kind) = self.current().map(|token| &token.kind) {
            if matches!(kind, TokenKind::Public | TokenKind::Private) {
                return Err(Error::Parser(
                    "A declaration may carry only one visibility modifier".to_string(),
                    self.span(),
                ));
            }
        }

        match self.current().map(|token| &token.kind) {
            Some(TokenKind::To) => self.parse_function(visibility),
            _ if self.async_to_ahead() => self.parse_async_function(visibility),
            _ => Err(Error::Parser(
                "`public` and `private` mark a `to` declaration, as in `private to helper()`"
                    .to_string(),
                self.span(),
            )),
        }
    }

    /// The capacity an `lru_cache` decorator gets when it names none.
    const DEFAULT_LRU_CAPACITY: usize = 128;

    /// Whether the tokens here are `lru_cache [ '(' number ')' ] to ...`.
    ///
    /// `lru_cache` stays an ordinary identifier rather than becoming a keyword,
    /// because a program may already hold a variable of that name and `skip`
    /// shows what reserving a word costs. The decorator is recognised by shape:
    /// the identifier, an optional parenthesised capacity, and then `to` where
    /// a declaration begins. A call such as `lru_cache(f, 2)` is followed by a
    /// newline rather than `to`, so it stays an ordinary call.
    fn lru_cache_declaration_ahead(&self) -> bool {
        if !self.is_word_ahead(0, "lru_cache") {
            return false;
        }
        let declaration_follows = |offset: usize| {
            matches!(self.current_at(offset), Some(TokenKind::To))
                || async_to_ahead_in(self.tokens.get(self.pos + offset..).unwrap_or_default(), 0)
        };
        if declaration_follows(1) {
            return true;
        }
        if !matches!(self.current_at(1), Some(TokenKind::LeftParen)) {
            return false;
        }
        let mut depth = 0usize;
        let mut offset = 1usize;
        while let Some(kind) = self.current_at(offset) {
            match kind {
                TokenKind::LeftParen => depth += 1,
                TokenKind::RightParen => {
                    depth -= 1;
                    if depth == 0 {
                        return declaration_follows(offset + 1);
                    }
                }
                _ => {}
            }
            offset += 1;
        }
        false
    }

    /// Parses the decorator form [`Parser::lru_cache_declaration_ahead`]
    /// recognised. The capacity is a positive whole number; a cache of zero
    /// can never answer from memory, so it is refused rather than accepted as
    /// a decorator that silently does nothing.
    ///
    /// `parse_statement` has already spent one level of the block budget for
    /// this statement through [`Parser::block_starter`], just as it does for
    /// `to`; the decorator must not spend a second one.
    fn parse_cached_function(&mut self) -> Result<Statement> {
        let span = self.span();
        self.advance(); // consume 'lru_cache'

        let capacity = if matches!(self.current_at(0), Some(TokenKind::LeftParen)) {
            self.advance(); // consume '('
                            // 2^BITS is the first count a `usize` cannot hold, and `f64` holds
                            // it exactly. `usize::MAX as f64` is not that bound on a 64-bit
                            // target — it rounds up to 2^64 — so comparing with `<=` let the
                            // very value that saturates in the cast through.
            let capacity_ceiling = 2f64.powi(usize::BITS as i32);
            let capacity = match self.current() {
                Some(Token {
                    kind: TokenKind::Number(value),
                    ..
                }) if value.is_finite()
                    && *value >= 1.0
                    && value.fract() == 0.0
                    && *value < capacity_ceiling =>
                {
                    *value as usize
                }
                Some(Token {
                    kind: TokenKind::Number(value),
                    ..
                }) => {
                    return Err(Error::Parser(
                        format!(
                            "lru_cache capacity must be a whole number of at least 1, got {value}"
                        ),
                        self.span(),
                    ))
                }
                _ => {
                    return Err(Error::Parser(
                        "lru_cache capacity must be a number, as in lru_cache(128)".to_string(),
                        self.span(),
                    ))
                }
            };
            self.advance();
            self.expect(&TokenKind::RightParen)?;
            capacity
        } else {
            Self::DEFAULT_LRU_CAPACITY
        };

        if self.async_to_ahead() {
            return self.parse_async_declaration(Visibility::Public, Some(capacity), span);
        }
        self.expect(&TokenKind::To)?;
        let is_method = matches!(
            self.current().map(|token| &token.kind),
            Some(TokenKind::Can)
        );
        if is_method {
            self.advance(); // consume 'can'
        }
        let ParsedCallable {
            name,
            type_params,
            params,
            needs,
            guarantees,
            body,
        } = self.parse_callable(Some(span))?;
        let statement = if is_method {
            Statement::Method {
                name,
                type_params,
                params,
                body,
                cache: Some(capacity),
                has_can: true,
                needs,
                guarantees,
            }
        } else {
            Statement::Function {
                name,
                type_params,
                params,
                body,
                cache: Some(capacity),
                needs,
                guarantees,
                visibility: Visibility::Public,
            }
        };
        Ok(statement)
    }

    /// Parses a method declaration inside an `object` body: either the
    /// `to can name(params) ... end` form or the bare `to name(params) ... end`
    /// form SPEC.md uses for a constructor.
    fn parse_method(&mut self) -> Result<Option<Stmt>> {
        let span = self.span();
        self.advance(); // consume 'to'

        let has_can = self.current().map(|t| &t.kind) == Some(&TokenKind::Can);
        if has_can {
            self.advance();
        }

        let ParsedCallable {
            name,
            type_params,
            params,
            needs,
            guarantees,
            body,
        } = self.parse_callable(Some(span))?;
        Ok(Some(Stmt {
            span,
            statement: Statement::Method {
                name,
                type_params,
                params,
                body,
                cache: None,
                has_can,
                needs,
                guarantees,
            },
        }))
    }

    /// Parses `has name [default <expr>]` — a field declaration.
    fn parse_has(&mut self) -> Result<Option<Stmt>> {
        let span = self.span();
        self.advance(); // consume 'has'

        let name = match self.current() {
            Some(Token {
                kind: TokenKind::Identifier(name),
                ..
            }) => {
                let n = name.clone();
                self.advance();
                n
            }
            _ => {
                return Err(Error::Parser(
                    expected_name("field name after 'has'", self.current()),
                    self.span(),
                ))
            }
        };

        if let Some((ty, annotation_span)) = self.parse_optional_annotation()? {
            self.annotations.push(Annotation {
                target: AnnotationTarget::Field { statement: span },
                ty,
                span: annotation_span,
            });
        }

        // `default` is not a keyword in the lexer, so it is matched by name
        // here rather than by a token kind.
        let default = match self.current() {
            Some(Token {
                kind: TokenKind::Identifier(word),
                ..
            }) if word == "default" => {
                self.advance();
                Some(self.parse_expression()?)
            }
            _ => None,
        };

        Ok(Some(Stmt {
            span,
            statement: Statement::Has { name, default },
        }))
    }

    /// Parses the function literal `to [ '(' parameter { ',' parameter } ')' ]
    /// { statement } [ 'end' ]` — `docs/GRAMMAR.md` § 6 and SPEC.md
    /// § First-Class Functions.
    ///
    /// The parameter list is optional, so `to give back 42 end` and
    /// `to () give back 42 end` are both literals of no parameters. The `end` is
    /// optional only for a body written entirely on the `to`'s own line, which
    /// is the form SPEC.md uses; a body that runs onto a second line without one
    /// is a spanned `ParserError` that names the `end` the program has to write.
    ///
    /// The body is parsed as statements, so it claims the same block budget as
    /// every other `... end` form and cannot nest past [`MAX_BLOCK_DEPTH`].
    fn parse_function_literal(&mut self) -> Result<Expr> {
        self.enter_block()?;
        let result = self.parse_function_literal_inner();
        self.leave_block();
        result
    }

    fn parse_function_literal_inner(&mut self) -> Result<Expr> {
        let open_line = self.span().line;
        self.advance(); // consume 'to'

        let params = self.parse_optional_params(None)?;
        let allowed_before = self.visibility_declaration_allowed;
        self.visibility_declaration_allowed = false;
        let body = self.parse_literal_body(open_line);
        self.visibility_declaration_allowed = allowed_before;
        let body = body?;

        match self.current().map(|t| &t.kind) {
            Some(TokenKind::End) => {
                self.advance();
            }
            // The one-line form SPEC.md writes — `to (x) give back x * 2` and
            // `list.map([1, 2, 3], to (x) give back x * 2)` — where the end of
            // the `to`'s own line closes the literal. Only a body that never
            // left that line may close this way, so a block whose `end` is
            // missing is still the unterminated literal to report.
            _ if self.last_consumed_line() == open_line => {}
            _ => {
                return Err(Error::Parser(
                    "Expected 'end' to close the function literal".to_string(),
                    self.span(),
                ))
            }
        }

        Ok(Expr::FunctionLiteral { params, body })
    }

    /// The body of a function literal.
    ///
    /// SPEC.md writes a literal two ways — a block that runs to its `end`, and
    /// the one-line `to (x) give back x * 2` whose line ends it — and which one
    /// this is is settled by the parameters. More of the body on the same line
    /// means the body is what is on that line; the parameters ending the line
    /// means the body is a block whose `end` is required.
    fn parse_literal_body(&mut self, open_line: usize) -> Result<Vec<Stmt>> {
        self.skip_newlines();

        if self.span().line != open_line {
            return self.parse_block_body();
        }

        let mut body = Vec::new();
        while self.span().line == open_line && self.can_begin_statement() {
            if let Some(stmt) = self.parse_statement()? {
                body.push(stmt);
            }
        }

        Ok(body)
    }

    /// Whether the upcoming token could begin a statement — used by the
    /// one-line literal body to stop where the literal ends rather than reading
    /// whatever follows it on the line, such as the `,` or `)` that closes the
    /// call the literal was written into.
    fn can_begin_statement(&self) -> bool {
        matches!(
            self.current().map(|token| &token.kind),
            Some(TokenKind::Say)
                | Some(TokenKind::Print)
                | Some(TokenKind::Set)
                | Some(TokenKind::Constant)
                | Some(TokenKind::Module)
                | Some(TokenKind::Export)
                | Some(TokenKind::Import)
                | Some(TokenKind::If)
                | Some(TokenKind::Unless)
                | Some(TokenKind::For)
                | Some(TokenKind::Repeat)
                | Some(TokenKind::While)
                | Some(TokenKind::Break)
                | Some(TokenKind::Skip)
                | Some(TokenKind::Return)
                | Some(TokenKind::GiveBack)
                | Some(TokenKind::To)
                | Some(TokenKind::Object)
                | Some(TokenKind::Try)
                | Some(TokenKind::Test)
                | Some(TokenKind::Expect)
        ) || self.is_expression_start()
    }

    /// The line of the token most recently read, or `0` before the first one.
    fn last_consumed_line(&self) -> usize {
        self.tokens
            .get(self.pos.saturating_sub(1))
            .map(|token| token.span().line)
            .unwrap_or(0)
    }

    /// The `needs <cond>` / `guarantees <cond>` clauses that begin a callable
    /// declaration. The clause keyword is contextual rather than a lexer
    /// keyword, so it is matched by name at a statement position.
    fn parse_contract_clauses(&mut self, keyword: &str) -> Result<Vec<Expr>> {
        let mut clauses = Vec::new();
        self.skip_newlines();
        while self.contract_clause_ahead(keyword) {
            let line = self.span().line;
            self.contract_clause_lines.push(line);
            self.advance();
            clauses.push(self.parse_expression()?);
            self.skip_newlines();
        }
        Ok(clauses)
    }

    /// The line of each contract clause head in source order, for tooling that
    /// needs to keep comments and diagnostics attached to the clause line.
    pub fn contract_clause_lines(&self) -> &[usize] {
        &self.contract_clause_lines
    }

    /// Whether the next token is the contract word `keyword` written as a clause
    /// head rather than as a name.
    ///
    /// `needs` and `guarantees` are contextual, not reserved: they are ordinary
    /// identifiers everywhere else, so `to guarantees(x)` declares a function
    /// called `guarantees` and a body statement `guarantees(1)` calls it. A
    /// clause is the word followed by its condition, and a condition written
    /// with a leading `(` is indistinguishable from an argument list on the same
    /// line — so `guarantees(1)` stays the call it looks like instead of being
    /// silently rewritten into a postcondition, and a clause that has to
    /// parenthesise writes the bracket inside the condition (`guarantees not
    /// (x)`) or names the value first. For the same reason a word followed by
    /// `.`, `[` or the worded-index `at` is a property/index expression on a
    /// value named `guarantees`, not a postcondition. A word followed by `-` is
    /// the subtraction `guarantees - 1`, never a clause beginning with a unary
    /// minus, so a condition that wants negation writes `needs 0 - x < 5`. The
    /// token after the word must also be able to begin an expression: a bare
    /// `guarantees` at the tail followed by `end`, a newline or the end of
    /// input is an expression statement naming the variable, not a clause with
    /// no condition.
    fn contract_clause_ahead(&self, keyword: &str) -> bool {
        if !self.is_word_ahead(0, keyword) {
            return false;
        }
        let Some(next) = self.tokens.get(self.pos + 1).map(|token| &token.kind) else {
            return false;
        };
        if matches!(
            next,
            TokenKind::LeftParen | TokenKind::Dot | TokenKind::LeftBracket | TokenKind::Minus
        ) || matches!(next, TokenKind::Identifier(word) if word == "at")
        {
            return false;
        }
        Self::kind_starts_expression(next)
    }

    /// Parses a callable body, stopping before the trailing `guarantees`
    /// clauses so [`Parser::parse_callable`] can lift them out of the body.
    ///
    /// The body is parsed as statements, so it claims the same block budget as
    /// every other `... end` form: [`Parser::parse_statement`] enters the block
    /// for the `to` keyword itself — see [`Parser::opens_block`], which lists
    /// `to` — and that is what bounds nesting at [`MAX_BLOCK_DEPTH`]. This
    /// function does not enter one of its own, exactly as
    /// [`Parser::parse_block_body`] does not.
    fn parse_contract_body(&mut self) -> Result<Vec<Stmt>> {
        self.skip_newlines();
        let mut body = Vec::new();
        while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
            && !self.contract_clause_ahead("guarantees")
        {
            if let Some(stmt) = self.parse_statement()? {
                body.push(stmt);
            }
            self.skip_newlines();
        }
        Ok(body)
    }

    /// Parses the shared tail of `to name(...)` and `to can name(...)`: the
    /// name, the parameter list, the body, and the closing `end`.
    fn parse_callable(&mut self, owner: Option<Span>) -> Result<ParsedCallable> {
        let name = match self.current() {
            Some(Token {
                kind: TokenKind::Identifier(name),
                ..
            }) => {
                let n = name.clone();
                self.advance();
                n
            }
            _ => {
                return Err(Error::Parser(
                    expected_name("function name", self.current()),
                    self.span(),
                ))
            }
        };

        let type_params = self.parse_type_parameters()?;
        let saved_params = self.active_type_params.len();
        self.active_type_params.extend(type_params.iter().cloned());
        let result = (|| -> Result<ParsedCallableParts> {
            // Parse parameters
            let params = self.parse_optional_params(owner)?;

            // A return annotation, written `to f(x : number) : text`.
            if let Some(statement) = owner {
                if let Some((ty, span)) = self.parse_optional_annotation()? {
                    self.annotations.push(Annotation {
                        target: AnnotationTarget::Return { statement },
                        ty,
                        span,
                    });
                }
            }

            let needs = self.parse_contract_clauses("needs")?;
            let body = self.parse_contract_body()?;
            let guarantees = self.parse_contract_clauses("guarantees")?;
            self.expect(&TokenKind::End)?;
            Ok((params, needs, guarantees, body))
        })();
        self.active_type_params.truncate(saved_params);
        let (params, needs, guarantees, body) = result?;
        Ok(ParsedCallable {
            name,
            type_params,
            params,
            needs,
            guarantees,
            body,
        })
    }

    /// Reads an optional generic type-parameter list after a declaration name,
    /// in either the English or the terse spelling:
    ///
    /// ```text
    /// of T            <T>
    /// of T and U      <T, U>
    /// ```
    ///
    /// `of` stays an ordinary identifier everywhere else, and is only read here
    /// immediately after the declared name. Angle brackets are only read when
    /// they close before the parameter list, so an ordinary `<` comparison is
    /// untouched.
    fn parse_type_parameters(&mut self) -> Result<Vec<String>> {
        let mut params = Vec::new();
        if matches!(
            self.current().map(|token| &token.kind),
            Some(TokenKind::Less)
        ) {
            self.advance();
            loop {
                match self.current() {
                    Some(Token {
                        kind: TokenKind::Identifier(name),
                        ..
                    }) => {
                        if !is_type_parameter_name(name) {
                            return Err(Error::Parser(
                                format!("Expected a type parameter name, found '{}'", name),
                                self.span(),
                            ));
                        }
                        if params.iter().any(|existing| existing == name) {
                            return Err(Error::Parser(
                                format!("Duplicate type parameter '{}'", name),
                                self.span(),
                            ));
                        }
                        params.push(name.clone());
                        self.advance();
                    }
                    _ => {
                        return Err(Error::Parser(
                            expected_name("type parameter name", self.current()),
                            self.span(),
                        ))
                    }
                }
                match self.current().map(|token| &token.kind) {
                    Some(TokenKind::Comma) => {
                        self.advance();
                    }
                    Some(TokenKind::Greater) => {
                        self.advance();
                        break;
                    }
                    _ => {
                        return Err(Error::Parser(
                            "Expected ',' or '>' in type parameter list".to_string(),
                            self.span(),
                        ))
                    }
                }
            }
            return Ok(params);
        }
        let english_of = matches!(
            self.current(),
            Some(Token {
                kind: TokenKind::Identifier(word),
                ..
            }) if word == "of"
        );
        if english_of {
            self.advance();
            loop {
                match self.current() {
                    Some(Token {
                        kind: TokenKind::Identifier(name),
                        ..
                    }) if is_type_parameter_name(name) => {
                        if params.iter().any(|existing| existing == name) {
                            return Err(Error::Parser(
                                format!("Duplicate type parameter '{}'", name),
                                self.span(),
                            ));
                        }
                        params.push(name.clone());
                        self.advance();
                    }
                    _ => {
                        // `of` not followed by a type parameter name belongs to
                        // something else (an ordinary name in a statement).
                        return Err(Error::Parser(
                            expected_name("type parameter name after 'of'", self.current()),
                            self.span(),
                        ));
                    }
                }
                match self.current().map(|token| &token.kind) {
                    Some(TokenKind::Comma) => {
                        self.advance();
                    }
                    Some(TokenKind::And) => {
                        self.advance();
                    }
                    _ => break,
                }
            }
        }
        Ok(params)
    }

    /// The `(a, b)` of a callable, when it has one: the parameter list is
    /// optional, so `to f give back 1 end` and `to f() give back 1 end` are
    /// the same zero-parameter declaration.
    ///
    /// `owner` is the span of the statement the parameters belong to, when
    /// they are a named declaration's and so may carry a `: type` annotation.
    /// A function literal's parameters have no statement of their own, so they
    /// carry none: the colon is refused there as it always was.
    fn parse_optional_params(&mut self, owner: Option<Span>) -> Result<Vec<String>> {
        let mut params = Vec::new();
        if let Some(Token {
            kind: TokenKind::LeftParen,
            ..
        }) = self.current()
        {
            self.advance();

            while let Some(Token {
                kind: TokenKind::Identifier(name),
                ..
            }) = self.current()
            {
                let index = params.len();
                params.push(name.clone());
                self.advance();

                if let Some(statement) = owner {
                    if let Some((ty, span)) = self.parse_optional_annotation()? {
                        self.annotations.push(Annotation {
                            target: AnnotationTarget::Parameter { statement, index },
                            ty,
                            span,
                        });
                    }
                }

                if let Some(Token {
                    kind: TokenKind::Comma,
                    ..
                }) = self.current()
                {
                    self.advance();
                } else {
                    break;
                }
            }

            self.expect(&TokenKind::RightParen)?;
        }

        Ok(params)
    }

    /// The `: <type>` after a name, when one is written: the type and the span
    /// of the colon that introduced it. `None` when the next token is anything
    /// else, including when there is no type to read.
    fn parse_optional_annotation(&mut self) -> Result<Option<(TypeExpr, Span)>> {
        if !matches!(
            self.current().map(|token| &token.kind),
            Some(TokenKind::Colon)
        ) {
            return Ok(None);
        }
        let span = self.span();
        self.advance(); // consume ':'
        let ty = self.parse_type_expression()?;
        Ok(Some((ty, span)))
    }

    /// A gradual type expression: `A or B or …` over the primary types §2.1
    /// implements.
    fn parse_type_expression(&mut self) -> Result<TypeExpr> {
        let first = self.parse_primary_type()?;
        if !matches!(self.current().map(|token| &token.kind), Some(TokenKind::Or)) {
            return Ok(first);
        }
        let mut members = vec![first];
        while matches!(self.current().map(|token| &token.kind), Some(TokenKind::Or)) {
            self.advance(); // consume 'or'
            members.push(self.parse_primary_type()?);
        }
        Ok(TypeExpr::Union(members))
    }

    /// A primary type: one of the names the type vocabulary spells.
    ///
    /// None of these words is reserved — `set number to 1` is still an ordinary
    /// program — because they are read only where a colon has already said a
    /// type follows. `yes/no` is the two reserved booleans around the `/` the
    /// grammar spells.
    ///
    /// An `and`-joined argument list belongs to the outermost generic
    /// instantiation in the annotation, so [`Parser::parse_primary_type`] is
    /// the spelling for the top of a type expression. A generic argument or a
    /// `list of` element inside one reads through
    /// [`Parser::parse_generic_argument`], where a bare nested instantiation
    /// takes exactly one argument of its own: `pair of stack of number and
    /// text` is a pair of a stack of number and the text. Parentheses group a
    /// wider type back into an argument: `pair of (stack of number and text)
    /// and text`.
    fn parse_primary_type(&mut self) -> Result<TypeExpr> {
        self.parse_primary_type_in(false)
    }

    /// One argument of a generic instantiation (`generic_argument` in
    /// `docs/GRAMMAR.md` §2.1), or the element of a `list of` written in that
    /// position.
    fn parse_generic_argument(&mut self) -> Result<TypeExpr> {
        self.parse_primary_type_in(true)
    }

    /// A primary type read at the top of a type expression, or — when
    /// `argument` is set — in an operand position, where a bare nested generic
    /// takes exactly one argument and `or` reads for the enclosing type.
    fn parse_primary_type_in(&mut self, argument: bool) -> Result<TypeExpr> {
        let span = self.span();
        let kind = match self.current().map(|token| &token.kind) {
            Some(TokenKind::Nothing) => {
                self.advance();
                Some(TypeExpr::Nothing)
            }
            Some(TokenKind::Identifier(name)) if name == "number" => {
                self.advance();
                Some(TypeExpr::Number)
            }
            Some(TokenKind::Identifier(name)) if name == "text" => {
                self.advance();
                Some(TypeExpr::Text)
            }
            Some(TokenKind::Identifier(name)) if name == "anything" => {
                self.advance();
                Some(TypeExpr::Anything)
            }
            Some(TokenKind::Identifier(name))
                if self
                    .active_type_params
                    .iter()
                    .any(|parameter| parameter == name)
                    && !matches!(self.current_at(1), Some(TokenKind::Identifier(word)) if word == "of")
                    && !matches!(self.current_at(1), Some(TokenKind::Less)) =>
            {
                let name = name.clone();
                self.advance();
                Some(TypeExpr::Parameter(name))
            }
            Some(TokenKind::LeftParen) => {
                self.advance(); // consume '('
                self.enter_type_nesting()?;
                let grouped = self.parse_type_expression();
                self.leave_nesting(1);
                let grouped = grouped?;
                if !matches!(
                    self.current().map(|token| &token.kind),
                    Some(TokenKind::RightParen)
                ) {
                    return Err(Error::Parser(
                        "Expected ')' to close a grouped type ('(stack of number and \
                             text)')"
                            .to_string(),
                        self.span(),
                    ));
                }
                self.advance(); // consume ')'
                Some(grouped)
            }
            Some(TokenKind::Identifier(name)) if name == "list" => {
                self.advance();
                match self.current() {
                    Some(Token {
                        kind: TokenKind::Identifier(of),
                        ..
                    }) if of == "of" => {
                        self.advance();
                    }
                    _ => {
                        return Err(Error::Parser(
                            "Expected 'of' after 'list' to spell a list type ('list of number')"
                                .to_string(),
                            self.span(),
                        ))
                    }
                }
                self.enter_type_nesting()?;
                let element = if argument {
                    self.parse_generic_argument()
                } else {
                    self.parse_primary_type()
                };
                self.leave_nesting(1);
                Some(TypeExpr::List(Box::new(element?)))
            }
            // Any other name followed by `of` is a generic instantiation:
            // `stack of number`, `pair of text and number`. `record` and
            // `function` are still refused as type forms, so they are not
            // generic names.
            Some(TokenKind::Identifier(name))
                if name != "record"
                    && name != "function"
                    && matches!(
                        self.current_at(1),
                        Some(TokenKind::Identifier(of)) if of == "of"
                    ) =>
            {
                let name = name.clone();
                self.advance(); // the type name
                self.advance(); // consume 'of'
                self.enter_type_nesting()?;
                let arguments = if argument {
                    // A bare nested instantiation takes exactly one
                    // argument: the next `and` belongs to the enclosing
                    // list. Group it in parentheses to write more.
                    self.parse_generic_argument().map(|only| vec![only])
                } else {
                    self.parse_generic_arguments()
                };
                self.leave_nesting(1);
                Some(TypeExpr::Generic(name, arguments?))
            }
            Some(TokenKind::Identifier(name))
                if name != "record"
                    && name != "function"
                    && matches!(self.current_at(1), Some(TokenKind::Less)) =>
            {
                let name = name.clone();
                self.advance(); // the type name
                self.advance(); // consume '<'
                self.enter_type_nesting()?;
                let arguments = self.parse_angle_type_arguments();
                self.leave_nesting(1);
                let arguments = arguments?;
                if !matches!(
                    self.current().map(|token| &token.kind),
                    Some(TokenKind::Greater)
                ) {
                    return Err(Error::Parser(
                        "Expected '>' to close a generic type".to_string(),
                        self.span(),
                    ));
                }
                self.advance(); // consume '>'
                Some(TypeExpr::Generic(name, arguments))
            }
            Some(TokenKind::YesNo(true)) => {
                self.advance();
                let slash = matches!(
                    self.current().map(|token| &token.kind),
                    Some(TokenKind::Slash)
                );
                if !slash || !matches!(self.current_at(1), Some(TokenKind::YesNo(false))) {
                    return Err(Error::Parser(
                        "Expected '/no' after 'yes' to spell the yes/no type".to_string(),
                        self.span(),
                    ));
                }
                self.advance(); // consume '/'
                self.advance(); // consume 'no'
                Some(TypeExpr::Boolean)
            }
            _ => None,
        };
        match kind {
            Some(ty) => Ok(ty),
            None => {
                let found = match self.current() {
                    Some(token) => match written_word(token) {
                        Some(word) => format!("'{}'", word),
                        None => format!("{:?}", token.kind),
                    },
                    None => "end of input".to_string(),
                };
                Err(Error::Parser(
                    format!(
                        "Expected a type after ':' — number, text, yes/no, nothing, anything, \
                         list of <type>, <name> of <type> or a parenthesized type — but got {}",
                        found
                    ),
                    span,
                ))
            }
        }
    }

    /// The arguments of a generic instantiation: `generic_argument { 'and'
    /// generic_argument }`.
    ///
    /// Each argument is read in argument position, so `stack of number or
    /// nothing` is the union of a `stack of number` and `nothing` — an
    /// optional stack — rather than a stack of a union, the reading `list of`
    /// already has. It also makes `and` bind to the outermost generic:
    /// `pair of stack of number and text` is a pair of a stack of number and
    /// the text, because the nested `stack` takes only `number` as its own
    /// argument. `pair of (stack of number and text) and text` groups the
    /// nested instantiation when it needs two arguments of its own.
    fn parse_generic_arguments(&mut self) -> Result<Vec<TypeExpr>> {
        let mut arguments = vec![self.parse_generic_argument()?];
        while matches!(
            self.current().map(|token| &token.kind),
            Some(TokenKind::And)
        ) {
            self.advance(); // consume 'and'
            arguments.push(self.parse_generic_argument()?);
        }
        Ok(arguments)
    }

    /// The arguments of a terse generic instantiation: `Box<list of number>`
    /// or `Pair<text, number>`. `and` is accepted as a separator alongside `,`
    /// so both spellings agree.
    fn parse_angle_type_arguments(&mut self) -> Result<Vec<TypeExpr>> {
        let mut arguments = vec![self.parse_type_expression()?];
        while matches!(
            self.current().map(|token| &token.kind),
            Some(TokenKind::Comma) | Some(TokenKind::And)
        ) {
            self.advance();
            arguments.push(self.parse_type_expression()?);
        }
        Ok(arguments)
    }

    /// The statements of an `... end` block, up to but not including the
    /// `end`, so each caller can close the block with the message its own form
    /// owes the author.
    fn parse_block_body(&mut self) -> Result<Vec<Stmt>> {
        self.skip_newlines();

        let mut body = Vec::new();
        while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
        {
            if let Some(stmt) = self.parse_statement()? {
                body.push(stmt);
            }
            self.skip_newlines();
        }

        Ok(body)
    }

    /// `module Name ... export ... end` — the declaration form `SPEC.md` §
    /// Modules and `docs/GRAMMAR.md` § 3.1 write.
    ///
    /// The body is any statement, so an `export` inside it parses as the
    /// statement it is and the VM reads what it published. An unclosed module
    /// is refused here rather than swallowing the rest of the file.
    fn parse_module(&mut self) -> Result<Option<Statement>> {
        self.advance(); // consume 'module'

        let name = match self.current() {
            Some(Token {
                kind: TokenKind::Identifier(name),
                ..
            }) => {
                let n = name.clone();
                self.advance();
                n
            }
            _ => {
                return Err(Error::Parser(
                    expected_name("module name", self.current()),
                    self.span(),
                ))
            }
        };

        self.skip_newlines();

        let mut body = Vec::new();
        while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
        {
            if let Some(stmt) = self.parse_statement()? {
                body.push(stmt);
            }
            self.skip_newlines();
        }

        self.expect(&TokenKind::End)?;

        Ok(Some(Statement::Module { name, body }))
    }

    /// `export name, ...` or `export all` — what a module declaration
    /// publishes.
    fn parse_export(&mut self) -> Result<Option<Statement>> {
        self.advance(); // consume 'export'

        let mut names = Vec::new();
        let mut all = false;
        loop {
            // `all` is not a keyword: it is a word only in this one position,
            // so it is read as the identifier it lexes to and nothing else in
            // the language changes.
            match self.current() {
                Some(Token {
                    kind: TokenKind::Identifier(name),
                    ..
                }) if name == "all" => {
                    self.advance();
                    all = true;
                }
                Some(Token {
                    kind: TokenKind::Identifier(name),
                    ..
                }) => {
                    let n = name.clone();
                    self.advance();
                    names.push(n);
                }
                _ => {
                    return Err(Error::Parser(
                        expected_name("a name to export after 'export'", self.current()),
                        self.span(),
                    ))
                }
            }

            if let Some(Token {
                kind: TokenKind::Comma,
                ..
            }) = self.current()
            {
                self.advance();
                continue;
            }
            break;
        }

        Ok(Some(Statement::Export { names, all }))
    }

    fn parse_object(&mut self) -> Result<Option<Statement>> {
        self.advance(); // consume 'object'

        let name = match self.current() {
            Some(Token {
                kind: TokenKind::Identifier(name),
                ..
            }) => {
                let n = name.clone();
                self.advance();
                n
            }
            _ => {
                return Err(Error::Parser(
                    expected_name("object name", self.current()),
                    self.span(),
                ))
            }
        };

        let type_params = self.parse_type_parameters()?;
        let saved_params = self.active_type_params.len();
        self.active_type_params.extend(type_params.iter().cloned());

        let result = (|| -> Result<(Option<String>, Vec<Stmt>)> {
            let extends = if let Some(Token {
                kind: TokenKind::Extends,
                ..
            }) = self.current()
            {
                self.advance();
                match self.current() {
                    Some(Token {
                        kind: TokenKind::Identifier(name),
                        ..
                    }) => {
                        let n = name.clone();
                        self.advance();
                        Some(n)
                    }
                    _ => {
                        return Err(Error::Parser(
                            expected_name("parent object name", self.current()),
                            self.span(),
                        ))
                    }
                }
            } else {
                None
            };

            self.skip_newlines();

            let mut body = Vec::new();
            while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
                && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
            {
                // Inside an object body, `has` and `to can` declare a field and a
                // method of the object rather than running as statements. SPEC.md
                // writes the constructor as `to create(name, age)` without the
                // `can`, so a bare `to` is a method too.
                let stmt = match self.current().map(|t| &t.kind) {
                    Some(TokenKind::Has) => self.parse_has()?,
                    Some(TokenKind::To) => self.parse_method()?,
                    _ => self.parse_statement()?,
                };
                if let Some(stmt) = stmt {
                    body.push(stmt);
                }
                self.skip_newlines();
            }

            self.expect(&TokenKind::End)?;
            Ok((extends, body))
        })();
        self.active_type_params.truncate(saved_params);
        let (extends, body) = result?;

        Ok(Some(Statement::Object {
            name,
            type_params,
            extends,
            body,
        }))
    }

    /// Whether the current statement starts a contextual `enum` declaration.
    /// `enum` is not a reserved word, so it is only a declaration when followed
    /// on the same line by a name (and optionally type parameters).
    fn enum_declaration_ahead(&self) -> bool {
        if !self.is_word_ahead(0, "enum") {
            return false;
        }
        let Some(first) = self.current() else {
            return false;
        };
        match self.tokens.get(self.pos + 1) {
            Some(Token {
                kind: TokenKind::Identifier(_),
                line,
                ..
            }) => *line == first.line,
            _ => false,
        }
    }

    fn parse_enum(&mut self) -> Result<Statement> {
        self.advance(); // consume 'enum'
        let name = match self.current() {
            Some(Token {
                kind: TokenKind::Identifier(name),
                ..
            }) => {
                let n = name.clone();
                self.advance();
                n
            }
            _ => {
                return Err(Error::Parser(
                    expected_name("enum name", self.current()),
                    self.span(),
                ))
            }
        };
        let type_params = self.parse_type_parameters()?;
        let saved_params = self.active_type_params.len();
        self.active_type_params.extend(type_params.iter().cloned());
        let result = (|| -> Result<Vec<EnumVariant>> {
            self.skip_newlines();
            let mut variants = Vec::new();
            while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
                && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
            {
                let variant = match self.current() {
                    Some(Token {
                        kind: TokenKind::Identifier(name),
                        ..
                    }) => name.clone(),
                    _ => {
                        return Err(Error::Parser(
                            expected_name("enum variant name", self.current()),
                            self.span(),
                        ))
                    }
                };
                self.advance();
                let payload =
                    if matches!(self.current().map(|t| &t.kind), Some(TokenKind::LeftParen)) {
                        self.advance();
                        let mut types = Vec::new();
                        if !matches!(self.current().map(|t| &t.kind), Some(TokenKind::RightParen)) {
                            types.push(self.parse_type_expression()?);
                            while matches!(self.current().map(|t| &t.kind), Some(TokenKind::Comma))
                            {
                                self.advance();
                                types.push(self.parse_type_expression()?);
                            }
                        }
                        self.expect(&TokenKind::RightParen)?;
                        types
                    } else if matches!(
                        self.current(),
                        Some(Token {
                            kind: TokenKind::Identifier(word),
                            ..
                        }) if word == "of" || word == "with"
                    ) {
                        self.advance();
                        let mut types = vec![self.parse_type_expression()?];
                        while matches!(
                            self.current().map(|t| &t.kind),
                            Some(TokenKind::And) | Some(TokenKind::Comma)
                        ) {
                            self.advance();
                            types.push(self.parse_type_expression()?);
                        }
                        types
                    } else {
                        Vec::new()
                    };
                variants.push(EnumVariant {
                    name: variant,
                    payload,
                });
                match self.current().map(|t| &t.kind) {
                    Some(TokenKind::Comma) => {
                        self.advance();
                    }
                    Some(TokenKind::Newline) => {}
                    Some(TokenKind::End) | Some(TokenKind::Eof) => break,
                    _ => {
                        // Allow newline-separated variants and inline variants
                        // only when a newline follows; anything else is an error.
                        return Err(Error::Parser(
                            "Expected a newline or ',' between enum variants".to_string(),
                            self.span(),
                        ));
                    }
                }
                self.skip_newlines();
            }
            self.expect(&TokenKind::End)?;
            Ok(variants)
        })();
        self.active_type_params.truncate(saved_params);
        let variants = result?;
        Ok(Statement::Enum {
            name,
            type_params,
            variants,
        })
    }

    fn parse_try(&mut self) -> Result<Option<Statement>> {
        self.advance(); // consume 'try'
        self.skip_newlines();

        let mut body = Vec::new();
        while self.current().map(|t| &t.kind) != Some(&TokenKind::Catch)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::Finally)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::End)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
        {
            if let Some(stmt) = self.parse_statement()? {
                body.push(stmt);
            }
            self.skip_newlines();
        }

        let mut catch_var = None;
        let mut catch_kind = None;
        let mut catch_body = Vec::new();

        if let Some(Token {
            kind: TokenKind::Catch,
            ..
        }) = self.current()
        {
            self.advance();
            // SPEC.md § Error Handling writes the handler as `catch error`, and
            // `error` is a word to the lexer like any other — so the word after
            // `catch` is read as the name it binds, and `catch error` binds a
            // name spelled `error`. The spelled-out `catch error <name>` is the
            // same handler with the binder written after the word: it is a second
            // identifier on the *same line*, which is the only place two
            // identifiers sit next to each other here. Reading it this way keeps
            // `catch error` binding `error` — a `catch` followed by its body on
            // the next line, where the body starts with a name, is not
            // `catch error e`.
            if self.catch_keyword_ahead() {
                self.advance(); // consume 'error'

                // `catch error of <Type>` — a handler that runs only for the
                // kinds it names. Read here rather than left as two orphan
                // statements, which is what `of <Type>` used to be.
                //
                // `of` alone is the typed spelling and nothing else: there is no
                // `catch error of` that is an untyped handler with a name
                // spelled `of`, so it is read as the head of a typed catch and
                // the kind after it is required. `failure_kind` refuses what is
                // not there, which keeps the closed list's refusal the only way
                // a kind is not read.
                if self.of_keyword_ahead() {
                    self.advance(); // consume 'of'
                    catch_kind = Some(self.failure_kind()?);
                    // A typed handler binds the word `error` even when the source
                    // wrote no name after the kind. It is written where the
                    // untyped handler is and names what it caught the same way,
                    // so `catch error of Io` reads the failure as `error` without
                    // saying so twice; a name written after the kind overrides
                    // it below.
                    catch_var = Some("error".to_string());
                }
            }
            if let Some(Token {
                kind: TokenKind::Identifier(name),
                ..
            }) = self.current()
            {
                catch_var = Some(name.clone());
                self.advance();
            }
            self.skip_newlines();

            while self.current().map(|t| &t.kind) != Some(&TokenKind::Finally)
                && self.current().map(|t| &t.kind) != Some(&TokenKind::End)
                && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
            {
                if let Some(stmt) = self.parse_statement()? {
                    catch_body.push(stmt);
                }
                self.skip_newlines();
            }
        }

        let mut finally_body = Vec::new();

        if let Some(Token {
            kind: TokenKind::Finally,
            ..
        }) = self.current()
        {
            self.advance();
            self.skip_newlines();

            while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
                && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
            {
                if let Some(stmt) = self.parse_statement()? {
                    finally_body.push(stmt);
                }
                self.skip_newlines();
            }
        }

        self.expect(&TokenKind::End)?;

        Ok(Some(Statement::Try {
            body,
            catch_var,
            catch_kind,
            catch_body,
            finally_body,
        }))
    }

    fn parse_test(&mut self) -> Result<Option<Statement>> {
        self.advance(); // consume 'test'
        self.skip_newlines();

        let name = match self.current() {
            Some(Token {
                kind: TokenKind::Text(s),
                ..
            }) => {
                let name = s.clone();
                self.advance();
                name
            }
            Some(Token {
                kind: TokenKind::Identifier(s),
                ..
            }) => {
                let name = s.clone();
                self.advance();
                name
            }
            _ => {
                return Err(Error::Parser(
                    expected_name("test name", self.current()),
                    self.span(),
                ))
            }
        };

        self.skip_newlines();

        let mut body = Vec::new();
        while self.current().map(|t| &t.kind) != Some(&TokenKind::End)
            && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
        {
            if let Some(stmt) = self.parse_statement()? {
                body.push(stmt);
            }
            self.skip_newlines();
        }

        self.expect(&TokenKind::End)?;

        Ok(Some(Statement::Test { name, body }))
    }

    /// Snapshot of the mutable parser state used around a speculative parse.
    fn probe_snapshot(&self) -> (usize, usize, usize, usize, usize, usize, usize) {
        (
            self.pos,
            self.depth,
            self.block_depth,
            self.interp_depth.get(),
            self.annotations.len(),
            self.terse_alias_lines.len(),
            self.contract_clause_lines.len(),
        )
    }

    /// Restores the state captured by [`Parser::probe_snapshot`].
    fn restore_probe(&mut self, snapshot: (usize, usize, usize, usize, usize, usize, usize)) {
        let (pos, depth, block_depth, interp_depth, annotations, terse, contracts) = snapshot;
        self.pos = pos;
        self.depth = depth;
        self.block_depth = block_depth;
        self.interp_depth.set(interp_depth);
        self.annotations.truncate(annotations);
        self.terse_alias_lines.truncate(terse);
        self.contract_clause_lines.truncate(contracts);
    }

    /// Whether the upcoming statement is the native `send <value> to <channel>`
    /// form rather than an ordinary expression statement that happens to begin
    /// with an identifier named `send` (`send + 1`, `send.foo()`, `send[0]`,
    /// or a call `send(...)`).
    fn send_statement_ahead(&mut self) -> bool {
        if !self.is_word_ahead(0, "send") {
            return false;
        }
        let next = self.tokens.get(self.pos + 1).map(|token| &token.kind);
        if matches!(next, Some(TokenKind::Newline) | Some(TokenKind::Eof) | None) {
            return false;
        }
        // `send to ...` is never an ordinary expression statement: route it to
        // `parse_send` so the missing value gets the actionable diagnostic
        // instead of being misread as an identifier followed by a `to` literal
        // (or another statement).
        if next == Some(&TokenKind::To) {
            return true;
        }
        // Speculatively parse the value in place over a saved cursor rather
        // than cloning the remaining token stream: cloning for every
        // statement-level `send(...)` would make parsing quadratic in file
        // size. It is the native statement only when the full expression is
        // followed by a top-level `to`. Restricting the check to the token
        // after a matching `)` misread postfix or operator tails, and
        // assuming every other token started a native send misrouted `send + 1`,
        // `send.foo()` and `send[0]`.
        let saved = self.probe_snapshot();
        self.advance(); // consume `send` for the value probe
        let value_ok = self
            .enter_nesting()
            .and_then(|()| self.parse_expression())
            .is_ok();
        let value_end = self.pos;
        let value_followed_by_to =
            value_ok && self.current().map(|token| &token.kind) == Some(&TokenKind::To);
        self.restore_probe(saved);
        if !value_ok {
            return false;
        }
        if value_followed_by_to {
            return true;
        }
        // The value parsed but no `to` followed. It is a malformed native send
        // only when it is not part of an ordinary expression beginning with
        // `send`; if the ordinary expression reaches the same end of the
        // statement (`send + 1`, `send[0]`, `send.foo()`, a call), leave it to
        // the expression dispatcher.
        let saved = self.probe_snapshot();
        let ordinary_ok = self
            .enter_nesting()
            .and_then(|()| self.parse_expression())
            .is_ok();
        let ordinary_end = self.pos;
        self.restore_probe(saved);
        !ordinary_ok || ordinary_end != value_end
    }

    /// Parses `send <value> to <channel>`.
    fn parse_send(&mut self) -> Result<Option<Statement>> {
        self.advance(); // consume 'send'
        if self.current().map(|token| &token.kind) == Some(&TokenKind::To) {
            return Err(Error::Parser(
                "Expected a value after `send`".to_string(),
                self.span(),
            ));
        }
        self.enter_nesting()?;
        let outcome = (|| -> Result<(Expr, Expr)> {
            let value = self.parse_expression()?;
            if self.current().map(|token| &token.kind) != Some(&TokenKind::To) {
                return Err(Error::Parser(
                    "Expected `to` after the value in `send`".to_string(),
                    self.span(),
                ));
            }
            self.advance(); // consume 'to'
            if !self.is_expression_start() {
                return Err(Error::Parser(
                    "Expected a channel after `to` in `send`".to_string(),
                    self.span(),
                ));
            }
            let channel = self.parse_expression()?;
            Ok((value, channel))
        })();
        self.leave_nesting(1);
        let (value, channel) = outcome?;
        Ok(Some(Statement::Send { value, channel }))
    }

    /// expect `<actual>` to be `<expected>`
    /// expect `<actual>` to `<expected>`
    fn parse_expect(&mut self) -> Result<Option<Statement>> {
        Ok(Some(Statement::Expr(self.parse_expect_expression()?)))
    }

    /// Reads one `expect … to [be] …` expression.
    ///
    /// `expect` is an expression as well as a statement shape: `give back
    /// expect …` and the terse formatter's `ret expect …` both return the
    /// comparison, and a program can use the value it answers (`nothing` when
    /// the assertion holds). It fails the run on a mismatch, like the statement
    /// spelling. The nesting budget covers the recursive operand reads so a
    /// pathological `expect expect …` is a diagnostic rather than a stack
    /// overflow.
    fn parse_expect_expression(&mut self) -> Result<Expr> {
        self.advance(); // consume 'expect'
        self.enter_nesting()?;

        let actual = self.parse_expression()?;
        self.expect(&TokenKind::To)?;

        if let Some(Token {
            kind: TokenKind::Identifier(word),
            ..
        }) = self.current()
        {
            if word == "be" {
                self.advance();
            }
        }

        let expected = self.parse_expression()?;
        self.leave_nesting(1);

        Ok(Expr::Expect {
            actual: Box::new(actual),
            expected: Box::new(expected),
        })
    }

    fn is_expression_start(&self) -> bool {
        self.current()
            .map(|token| Self::kind_starts_expression(&token.kind))
            .unwrap_or(false)
    }

    /// Whether a token of this kind can begin an expression.
    ///
    /// Split out from [`Parser::is_expression_start`] so a decision made about a
    /// token *ahead* of the cursor is taken by the same table as one made about
    /// the token at it. A second, hand-written list would drift — and when it
    /// drifted the wrong way it read a two-token blacklist as if it were this
    /// set, so a variable `by` in front of an operator became a label.
    fn kind_starts_expression(kind: &TokenKind) -> bool {
        match kind {
            TokenKind::Number(_)
            | TokenKind::Text(_)
            | TokenKind::YesNo(_)
            | TokenKind::Nothing
            | TokenKind::Identifier(_)
            | TokenKind::LeftParen
            | TokenKind::LeftBracket
            | TokenKind::LeftBrace
            | TokenKind::Not
            | TokenKind::Minus
            // `this` is a primary — [`Parser::parse_primary`] reads it as the
            // ordinary variable it is. Leaving it out of this table split
            // `give back this` into a valueless `give back` followed by a
            // separate expression statement, the same shape the `nothing` arm
            // below exists to prevent.
            | TokenKind::This
            | TokenKind::To => true,
            // `expect … to be …` is an expression in its own right, so a
            // returned expression may begin with one (`give back expect 1 to be
            // 2`, the terse formatter's `ret expect …`) and a statement may too.
            TokenKind::Expect => true,
            // `might fail f()` is an expression in its own right, so a
            // statement may begin with one and an argument list may hold one.
            TokenKind::MightFail => true,
            _ => false,
        }
    }

    /// Whether a token of this kind can begin the **operand** of a worded form —
    /// what follows the `at` of `items at 0` and what follows the `of` of
    /// `length of items`.
    ///
    /// This is [`Parser::kind_starts_expression`] without `MightFail`, plus the
    /// primary `this` that [`Parser::parse_primary`] already reads. The first
    /// difference is the whole point of the separate table. A worded index and a
    /// worded length read their operand one precedence level *below* every
    /// comparison ([`Parser::parse_worded_operand`]), and `might fail` is not a
    /// primary at that level: it is a prefix `parse_expression` handles above the
    /// whole chain. Asking the expression table instead made `items at might fail
    /// f()` an index whose operand is a guarded call in stage 1 and a parse the
    /// second engine could not read at all — the two engines disagreeing about
    /// whether a program is well formed, over a token neither of them can use
    /// there. The operand table is the positive answer to the question actually
    /// asked, and `might fail` is simply not in it.
    fn kind_starts_operand(kind: &TokenKind) -> bool {
        matches!(
            kind,
            TokenKind::Number(_)
                | TokenKind::Text(_)
                | TokenKind::YesNo(_)
                | TokenKind::Nothing
                | TokenKind::Identifier(_)
                | TokenKind::LeftParen
                | TokenKind::LeftBracket
                | TokenKind::LeftBrace
                | TokenKind::Not
                | TokenKind::Minus
                | TokenKind::To
                // `this` is a primary — [`Parser::parse_primary`] reads it as the
                // ordinary variable it is — so it is an operand like every other
                // primary. Without this arm a worded form refused `this` while
                // the primary table accepted it: `length of this` was
                // `Expected something to measure`, and `this.xs at this` split
                // `at this` into two statements that the analyzer reported as
                // `Unknown variable 'at'`.
                | TokenKind::This
        )
    }

    fn is_operand_start(&self) -> bool {
        self.current()
            .map(|token| Self::kind_starts_operand(&token.kind))
            .unwrap_or(false)
    }

    /// The operand of a worded form: everything `at` and `of` take, read at the
    /// additive level and no tighter, no looser.
    ///
    /// **Why not the whole expression.** The operand used to be parsed with
    /// [`Parser::parse_expression`], which made every operator after `at` or `of`
    /// part of the operand instead of part of the enclosing expression:
    /// `say xs at 0 is 10` became `say xs at (0 is 10)` and `say length of xs is
    /// 3` became `say length(xs is 3)`. Both are programs no reader wrote — they
    /// fail at runtime with `Index must be a number` and `length requires a list
    /// or text` — while the bracket and call spellings of the very same
    /// operations (`xs[0] is 10`, `length(xs) is 3`) worked. Two spellings of one
    /// operation cannot be allowed to disagree about which expression they are
    /// part of.
    ///
    /// **Why the additive level.** It is the level below every comparison
    /// (`docs/GRAMMAR.md` § 5.5 and the precedence table), so `at n + 1` and `of
    /// "ab" + "cd"` still read the whole arithmetic the writer meant, and it still
    /// reaches down through `* / mod`, `not`, unary `-` and every postfix form.
    /// What it no longer reaches is `is`, `and` and `or`, which are the operators
    /// that make the operand *not* an operand.
    ///
    /// The nesting budget is spent exactly as it was, so a worded operand that
    /// nests without end is still a diagnostic with a position rather than a
    /// stack overflow.
    fn parse_worded_operand(&mut self) -> Result<Expr> {
        self.enter_nesting()?;
        let operand = self.parse_addition()?;
        self.leave_nesting(1);
        Ok(operand)
    }

    fn parse_expression(&mut self) -> Result<Expr> {
        if self.current().map(|t| &t.kind) == Some(&TokenKind::MightFail) {
            return self.parse_might_fail();
        }
        self.parse_or()
    }

    /// Parses `might fail <call>` — the expression form of a fallible call, whose
    /// failure is discarded rather than ending the program.
    ///
    /// The lexer gives `might` and `fail` the same token, so the two-word spelling
    /// arrives as two of them, and both halves are required here. The single-word
    /// spellings `might f()` and `fail f()` are *not* the form: they are refused
    /// rather than read as the guard, because the pair is what every documented
    /// example writes and a prefix that silently accepted either half would make a
    /// program that means something else by it — `might` as a variable name, say —
    /// a guard instead of a refusal.
    ///
    /// Only a call may be guarded. A prefix that took any expression would accept
    /// `might fail 1 + 1`, whose right-hand side cannot fail at all, and would
    /// read as though discarding a failure were something a number could do — so
    /// the shape is refused at parse time, with the position of the expression
    /// that is not a call.
    fn parse_might_fail(&mut self) -> Result<Expr> {
        let first = self.span();
        self.advance(); // consume 'might'
        if self.current().map(|t| &t.kind) != Some(&TokenKind::MightFail) {
            return Err(Error::Parser(
                "`might` is half of the guard on its own: the form is `might fail \
                 <call>`, not `might <call>` and not `fail <call>`"
                    .to_string(),
                first,
            ));
        }
        self.advance(); // consume 'fail', the pair's other half

        if !self.is_expression_start() {
            return Err(Error::Parser(
                "Expected a call after `might fail`".to_string(),
                self.span(),
            ));
        }

        let operand_span = self.span();
        self.enter_nesting()?;
        let operand = self.parse_expression()?;
        self.leave_nesting(1);

        match operand {
            Expr::Call { .. } | Expr::MethodCall { .. } => {}
            _ => {
                return Err(Error::Parser(
                    "`might fail` must be followed by a call, which this is not".to_string(),
                    operand_span,
                ))
            }
        }

        Ok(Expr::MightFail(Box::new(operand)))
    }

    fn parse_or(&mut self) -> Result<Expr> {
        let mut left = self.parse_and()?;
        let mut chained = 0usize;

        while let Some(Token {
            kind: TokenKind::Or,
            ..
        }) = self.current()
        {
            self.advance();
            let right = self.parse_and()?;
            chained += 1;
            self.enter_nesting()?;
            left = Expr::Binary {
                op: BinaryOp::Or,
                left: Box::new(left),
                right: Box::new(right),
            };
        }

        self.leave_nesting(chained);

        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr> {
        let mut left = self.parse_comparison()?;
        let mut chained = 0usize;

        while let Some(Token {
            kind: TokenKind::And,
            ..
        }) = self.current()
        {
            self.advance();
            let right = self.parse_comparison()?;
            chained += 1;
            self.enter_nesting()?;
            left = Expr::Binary {
                op: BinaryOp::And,
                left: Box::new(left),
                right: Box::new(right),
            };
        }

        self.leave_nesting(chained);

        Ok(left)
    }

    /// Whether the token `offset` positions after the current one is an
    /// identifier spelled `word`. The word forms of comparison (`greater`,
    /// `less`, `than`, `equal`) are plain identifiers to the lexer, so they
    /// are matched by name here rather than by token kind.
    fn is_word_ahead(&self, offset: usize, word: &str) -> bool {
        matches!(
            self.tokens.get(self.pos + offset),
            Some(Token {
                kind: TokenKind::Identifier(found),
                ..
            }) if found == word
        )
    }

    /// Whether the current position is the `error` word of a spelled-out
    /// `catch error <name>` rather than a name in its own right.
    ///
    /// It is the word `error` followed by a second identifier *on the same
    /// line*. `catch error` alone — SPEC.md's own handler, and the spelling
    /// every example in the language uses — is the word with nothing after it,
    /// so it goes on binding a name spelled `error`. So does a `catch error`
    /// whose body starts on the next line with a name: the body's first word is
    /// on another line, so there is no second identifier here to be a binder.
    fn catch_keyword_ahead(&self) -> bool {
        if !self.is_word_ahead(0, "error") {
            return false;
        }
        let Some(first) = self.current() else {
            return false;
        };
        matches!(
            self.tokens.get(self.pos + 1),
            Some(Token {
                kind: TokenKind::Identifier(_),
                line,
                ..
            }) if *line == first.line
        )
    }

    /// Whether the current position is the `of` of a typed
    /// `catch error of <Type>`.
    ///
    /// The word on its own, with nothing after it: `of` is the head of a typed
    /// catch, so it is not a binder and not the start of one either — the kind
    /// after it is required, and [`Parser::failure_kind`] refuses a missing one
    /// rather than leaving `catch error of` to bind the name `of`.
    ///
    /// Asked only where [`Parser::catch_keyword_ahead`] has already read the
    /// word `error` and a second identifier on the same line, which is the only
    /// place two words sit next to each other on a catch. A `catch` with no
    /// `error` before its `of` binds a name spelled `of`, exactly as it did
    /// before, and a `catch error` whose body starts on the next line is the
    /// untyped handler whatever its body's first word is.
    fn of_keyword_ahead(&self) -> bool {
        self.is_word_ahead(0, "of")
    }

    /// The failure kind named after `of`, refusing a missing name and any name
    /// outside the closed list.
    ///
    /// Refused here, where the name is read, so the program is told what it
    /// wrote instead of compiling into a handler that matches no failure at all
    /// — the refusal names the kinds that do exist, because "unknown kind" on
    /// its own leaves the writer to guess. Nothing is skipped looking for it, so
    /// the name has to be the token after `of`: a kind on the next line is the
    /// body of a handler that never named one, which is `catch error of` and a
    /// refusal.
    fn failure_kind(&mut self) -> Result<FailureKind> {
        let expected = format!(
            "expected a failure kind after 'of'; a catch matches {}",
            FailureKind::names()
        );
        let Some(token) = self.current() else {
            return Err(Error::Parser(expected, self.span()));
        };
        let Token {
            kind: TokenKind::Identifier(name),
            ..
        } = token
        else {
            return Err(Error::Parser(expected, token.span()));
        };
        let name = name.clone();
        let span = token.span();
        let kind = FailureKind::from_name(&name).ok_or_else(|| {
            Error::Parser(
                format!(
                    "'{name}' is not a failure kind; a catch matches {}",
                    FailureKind::names()
                ),
                span,
            )
        })?;
        self.advance();
        Ok(kind)
    }

    /// Whether the whole `or equal to` tail of a compound word comparison sits
    /// at the current position. It is matched as one phrase rather than as an
    /// `or` for `parse_or` to bind later, so `x is greater than or equal to y`
    /// is one comparison and not `(x is greater than y) or equal to y`.
    fn or_equal_to_ahead(&self) -> bool {
        matches!(
            self.current(),
            Some(Token {
                kind: TokenKind::Or,
                ..
            })
        ) && self.is_word_ahead(1, "equal")
            && matches!(
                self.tokens.get(self.pos + 2),
                Some(Token {
                    kind: TokenKind::To,
                    ..
                })
            )
    }

    /// Reads the comparison operator that follows an `is`, in either its word
    /// form (`is greater than or equal to`) or its symbolic one (`is =`,
    /// `is not`). Bare `is` is equality; `is in` is membership.
    ///
    /// A word only counts as an operator when the *whole* phrase is there: a
    /// variable named `greater` or `than` still compares for equality, so
    /// nothing is consumed on a partial match and the rest of the line is
    /// parsed exactly as it was before this phase. `in` needs no such guard
    /// because it is a keyword: it cannot name a variable, so nothing that used
    /// to parse as `is <variable>` can be mistaken for `is in`.
    fn parse_is_operator(&mut self) -> BinaryOp {
        if self.is_word_ahead(0, "equal") && matches!(self.current_at(1), Some(TokenKind::To)) {
            self.advance();
            self.advance();
            return BinaryOp::Equal;
        }

        let adjectives = [
            ("greater", BinaryOp::Greater, BinaryOp::GreaterEqual),
            ("less", BinaryOp::Less, BinaryOp::LessEqual),
        ];
        for (adjective, strict_op, loose_op) in adjectives {
            if !(self.is_word_ahead(0, adjective) && self.is_word_ahead(1, "than")) {
                continue;
            }
            self.advance();
            self.advance();
            if self.or_equal_to_ahead() {
                self.advance();
                self.advance();
                self.advance();
                return loose_op;
            }
            return strict_op;
        }

        match self.current() {
            Some(Token {
                kind: TokenKind::Equal,
                ..
            }) => {
                self.advance();
                BinaryOp::Equal
            }
            Some(Token {
                kind: TokenKind::Not,
                ..
            }) => {
                self.advance();
                BinaryOp::NotEqual
            }
            Some(Token {
                kind: TokenKind::In,
                ..
            }) => {
                self.advance();
                BinaryOp::In
            }
            // "is" alone means equality
            _ => BinaryOp::Equal,
        }
    }

    /// The kind of the token `offset` positions after the current one.
    fn current_at(&self, offset: usize) -> Option<&TokenKind> {
        self.tokens.get(self.pos + offset).map(|token| &token.kind)
    }

    fn parse_comparison(&mut self) -> Result<Expr> {
        let mut left = self.parse_addition()?;
        let mut chained = 0usize;

        loop {
            let op = match self.current() {
                Some(Token {
                    kind: TokenKind::Is,
                    ..
                }) => {
                    self.advance();
                    self.parse_is_operator()
                }
                Some(Token {
                    kind: TokenKind::Equal,
                    ..
                }) => {
                    self.advance();
                    BinaryOp::Equal
                }
                Some(Token {
                    kind: TokenKind::NotEqual,
                    ..
                }) => {
                    self.advance();
                    BinaryOp::NotEqual
                }
                Some(Token {
                    kind: TokenKind::Less,
                    ..
                }) => {
                    self.advance();
                    if let Some(Token {
                        kind: TokenKind::Equal,
                        ..
                    }) = self.current()
                    {
                        self.advance();
                        BinaryOp::LessEqual
                    } else {
                        BinaryOp::Less
                    }
                }
                Some(Token {
                    kind: TokenKind::Greater,
                    ..
                }) => {
                    self.advance();
                    if let Some(Token {
                        kind: TokenKind::Equal,
                        ..
                    }) = self.current()
                    {
                        self.advance();
                        BinaryOp::GreaterEqual
                    } else {
                        BinaryOp::Greater
                    }
                }
                Some(Token {
                    kind: TokenKind::LessEqual,
                    ..
                }) => {
                    self.advance();
                    BinaryOp::LessEqual
                }
                Some(Token {
                    kind: TokenKind::GreaterEqual,
                    ..
                }) => {
                    self.advance();
                    BinaryOp::GreaterEqual
                }
                _ => break,
            };

            let right = self.parse_addition()?;
            chained += 1;
            self.enter_nesting()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }

        self.leave_nesting(chained);

        Ok(left)
    }

    fn parse_addition(&mut self) -> Result<Expr> {
        let mut left = self.parse_multiplication()?;
        let mut chained = 0usize;

        while let Some(token) = self.current() {
            let op = match &token.kind {
                TokenKind::Plus => Some(BinaryOp::Add),
                TokenKind::Minus => Some(BinaryOp::Sub),
                _ => None,
            };

            if let Some(op) = op {
                self.advance();
                let right = self.parse_multiplication()?;
                chained += 1;
                self.enter_nesting()?;
                left = Expr::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                };
            } else {
                break;
            }
        }

        self.leave_nesting(chained);

        Ok(left)
    }

    fn parse_multiplication(&mut self) -> Result<Expr> {
        let mut left = self.parse_unary()?;
        let mut chained = 0usize;

        while let Some(token) = self.current() {
            let op = match &token.kind {
                TokenKind::Star => Some(BinaryOp::Mul),
                TokenKind::Slash => Some(BinaryOp::Div),
                TokenKind::Mod => Some(BinaryOp::Mod),
                _ => None,
            };

            if let Some(op) = op {
                self.advance();
                let right = self.parse_unary()?;
                chained += 1;
                self.enter_nesting()?;
                left = Expr::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                };
            } else {
                break;
            }
        }

        self.leave_nesting(chained);

        Ok(left)
    }

    /// Whether the cursor is the contextual `await <task>` prefix.
    ///
    /// `await` remains an ordinary identifier: a call `await(x)`, an index
    /// `await[0]` or `await at 0`, a property `await.x` or arithmetic
    /// `await - 1` are left to the ordinary expression parser. Only a same-line
    /// operand that is not itself a worded `at` index makes the prefix,
    /// mirroring how `at` and `receive from` are recognised.
    fn await_expression_ahead(&self) -> bool {
        if !self.is_word_ahead(0, "await") {
            return false;
        }
        let Some(first) = self.current() else {
            return false;
        };
        match self.tokens.get(self.pos + 1) {
            Some(Token { kind, line, .. }) => {
                *line == first.line
                    && Self::kind_starts_operand(kind)
                    && !matches!(
                        kind,
                        TokenKind::LeftParen | TokenKind::LeftBracket | TokenKind::Minus
                    )
                    && !self.at_index_ahead_at(1)
            }
            None => false,
        }
    }

    /// Whether the cursor is the contextual `spawn <call>` prefix.
    ///
    /// Like `await`, `spawn` is still an ordinary identifier unless the same
    /// line continues with an actual call shape — `name(...)` or
    /// `receiver.method(...)`. A worded index such as `spawn at 0` remains an
    /// ordinary expression on the variable `spawn`.
    fn spawn_expression_ahead(&mut self) -> bool {
        if !self.is_word_ahead(0, "spawn") {
            return false;
        }
        let Some(first) = self.current() else {
            return false;
        };
        let Some(Token {
            kind: TokenKind::Identifier(_),
            line,
            ..
        }) = self.tokens.get(self.pos + 1)
        else {
            return false;
        };
        if *line != first.line || self.at_index_ahead_at(1) {
            return false;
        }
        let mut suffix = self.pos + 2;
        if matches!(self.current_at(2), Some(TokenKind::Dot))
            && matches!(self.current_at(3), Some(TokenKind::Identifier(_)))
        {
            suffix += 2;
        }
        if self.tokens.get(suffix).map(|token| &token.kind) == Some(&TokenKind::LeftParen) {
            return true;
        }
        let is_angle = matches!(
            self.tokens.get(suffix).map(|token| &token.kind),
            Some(TokenKind::Less)
        );
        let starts_generic = is_angle
            || matches!(
                self.tokens.get(suffix),
                Some(Token {
                    kind: TokenKind::Identifier(word),
                    ..
                }) if word == "of"
            );
        if !starts_generic {
            return false;
        }
        if is_angle && !self.token_attached_to_previous(suffix) {
            return false;
        }
        let saved = self.pos;
        self.pos = suffix;
        let parsed = self.parse_call_type_args();
        let followed_by_call = matches!(
            self.current().map(|token| &token.kind),
            Some(TokenKind::LeftParen)
        ) && (!is_angle || self.token_attached_to_previous(self.pos));
        self.pos = saved;
        parsed.is_ok() && followed_by_call
    }

    fn parse_unary(&mut self) -> Result<Expr> {
        let spawn_ahead = self.spawn_expression_ahead();
        if let Some(token) = self.current() {
            match &token.kind {
                TokenKind::Not => {
                    self.advance();
                    self.enter_nesting()?;
                    let expr = self.parse_unary()?;
                    self.leave_nesting(1);
                    return Ok(Expr::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(expr),
                    });
                }
                TokenKind::Minus => {
                    self.advance();
                    self.enter_nesting()?;
                    let expr = self.parse_unary()?;
                    self.leave_nesting(1);
                    return Ok(Expr::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(expr),
                    });
                }
                TokenKind::Identifier(word) if word == "await" && self.await_expression_ahead() => {
                    self.advance(); // consume 'await'
                    self.enter_nesting()?;
                    let task = self.parse_unary()?;
                    self.leave_nesting(1);
                    return Ok(Expr::Await {
                        task: Box::new(task),
                    });
                }
                TokenKind::Identifier(word) if word == "spawn" && spawn_ahead => {
                    let span = token.span();
                    self.advance(); // consume 'spawn'
                    self.enter_nesting()?;
                    let call = self.parse_postfix()?;
                    self.leave_nesting(1);
                    let valid_target = match &call {
                        Expr::Call { .. } => true,
                        Expr::MethodCall { receiver, .. } => {
                            matches!(receiver.as_ref(), Expr::Variable(..))
                        }
                        _ => false,
                    };
                    if !valid_target {
                        return Err(Error::Parser(
                            crate::fiber::SPAWN_CALL_SHAPE_ERROR.to_string(),
                            span,
                        ));
                    }
                    return Ok(Expr::Spawn {
                        call: Box::new(call),
                        span,
                    });
                }
                _ => {}
            }
        }

        self.parse_postfix()
    }

    /// Whether the current position is the `at` of a spelled-out `items at 0`
    /// rather than the variable `at`.
    ///
    /// It is the word `at` followed by **an operand on the same line**. The
    /// operand is what makes the disambiguation, exactly as it does for
    /// [`Parser::catch_keyword_ahead`]: `at` is not a reserved word and must not
    /// become one, so `set at to 0`, `say at` and `items at at` — whose operand
    /// is the variable — keep working. Only the third has an operand that is
    /// not itself the name, and all three read back as what they always were.
    ///
    /// "Operand" is [`Parser::kind_starts_operand`], not the wider expression
    /// table, because the operand is what [`Parser::parse_worded_operand`] can
    /// actually read. A token the operand parser would refuse must not be
    /// swallowed as an index here, or the failure moves from the operator to
    /// somewhere the writer did not write it.
    ///
    /// Same line matters for the same reason: a program that writes `at` at the
    /// end of one line and an expression on the next is two statements, and
    /// joining them would silently move the expression into this one.
    fn at_index_ahead(&self) -> bool {
        self.at_index_ahead_at(0)
    }

    /// Whether `offset` tokens ahead begins a worded `at <operand>` index.
    fn at_index_ahead_at(&self, offset: usize) -> bool {
        if !self.is_word_ahead(offset, "at") {
            return false;
        }
        let Some(first) = self.tokens.get(self.pos + offset) else {
            return false;
        };
        match self.tokens.get(self.pos + offset + 1) {
            Some(Token { kind, line, .. }) => {
                *line == first.line && Self::kind_starts_operand(kind)
            }
            None => false,
        }
    }

    /// Whether the current position is the `length` of a spelled-out
    /// `length of x` rather than the variable `length`.
    ///
    /// The word `length` followed by the word `of` on the same line. `length` is
    /// the name of a builtin and may be bound by a program of its own, so only
    /// the two-word spelling is the word form: `length(x)`, `say length` and a
    /// program that shadows the name are untouched.
    fn length_of_ahead(&self) -> bool {
        if !self.is_word_ahead(0, "length") {
            return false;
        }
        let Some(first) = self.current() else {
            return false;
        };
        matches!(
            self.tokens.get(self.pos + 1),
            Some(Token {
                kind: TokenKind::Identifier(found),
                line,
                ..
            }) if found == "of" && *line == first.line
        )
    }

    /// Whether the token at `index` touches the token before it on the same
    /// line, with neither whitespace nor a newline between them.
    fn token_attached_to_previous(&self, index: usize) -> bool {
        if index == 0 {
            return false;
        }
        let (Some(previous), Some(current)) = (self.tokens.get(index - 1), self.tokens.get(index))
        else {
            return false;
        };
        previous.end_line == current.line && previous.end_column == current.column
    }

    /// Whether explicit type arguments appear here and are followed by `(` (a
    /// generic call) or, when `dot_allowed`, by `.` (a generic type receiver).
    ///
    /// A terse angle suffix is only a generic suffix when it is written tight
    /// against the callee and its following `(`/`.`: otherwise a valid
    /// comparison chain such as `a < number > (d)` would be read as a generic
    /// call merely because `number` is a type word that is not reserved.
    fn generic_suffix_ahead(&mut self, dot_allowed: bool) -> bool {
        let is_angle = matches!(
            self.current().map(|token| &token.kind),
            Some(TokenKind::Less)
        );
        let is_of = matches!(
            self.current(),
            Some(Token {
                kind: TokenKind::Identifier(word),
                ..
            }) if word == "of"
        );
        if !is_angle && !is_of {
            return false;
        }
        if is_angle && !self.token_attached_to_previous(self.pos) {
            return false;
        }
        let saved = self.pos;
        let outcome = self.parse_call_type_args();
        let after_tight = !is_angle || self.token_attached_to_previous(self.pos);
        let ahead = after_tight
            && (matches!(
                self.current().map(|token| &token.kind),
                Some(TokenKind::LeftParen)
            ) || (dot_allowed
                && matches!(
                    self.current().map(|token| &token.kind),
                    Some(TokenKind::Dot)
                )));
        self.pos = saved;
        outcome.is_ok() && ahead
    }

    /// Parses the explicit type arguments of a generic call. Caller must have
    /// established [`Parser::generic_suffix_ahead`] or be prepared for an
    /// error when the syntax is malformed.
    fn parse_call_type_args(&mut self) -> Result<Vec<TypeExpr>> {
        let angle = matches!(
            self.current().map(|token| &token.kind),
            Some(TokenKind::Less)
        );
        let english_of = matches!(
            self.current(),
            Some(Token {
                kind: TokenKind::Identifier(word),
                ..
            }) if word == "of"
        );
        if !angle && !english_of {
            return Ok(Vec::new());
        }
        self.advance();
        let mut arguments = vec![self.parse_type_expression()?];
        loop {
            match self.current().map(|token| &token.kind) {
                Some(TokenKind::Comma) | Some(TokenKind::And) => {
                    self.advance();
                    arguments.push(self.parse_type_expression()?);
                }
                Some(TokenKind::Greater) if angle => {
                    self.advance();
                    break;
                }
                _ if !angle => break,
                _ => {
                    return Err(Error::Parser(
                        "Expected ',' or '>' in generic call type arguments".to_string(),
                        self.span(),
                    ))
                }
            }
        }
        Ok(arguments)
    }

    fn parse_postfix(&mut self) -> Result<Expr> {
        let mut expr = self.parse_primary()?;
        let mut chained = 0usize;
        let mut pending_type_args: Vec<TypeExpr> = Vec::new();

        loop {
            if let Some(Token {
                kind: TokenKind::Dot,
                ..
            }) = self.current()
            {
                self.advance();
                let property = match self.current() {
                    Some(Token {
                        kind: TokenKind::Identifier(name),
                        ..
                    }) => {
                        let n = name.clone();
                        self.advance();
                        n
                    }
                    _ => {
                        self.leave_nesting(chained);
                        return Err(Error::Parser(
                            expected_name("property name", self.current()),
                            self.span(),
                        ));
                    }
                };
                self.enter_nesting()?;
                chained += 1;
                expr = Expr::Property {
                    object: Box::new(expr),
                    property,
                };
            } else if matches!(
                expr,
                Expr::Variable(_, _) | Expr::Property { .. } | Expr::TypeApplication { .. }
            ) && self.generic_suffix_ahead(true)
            {
                let type_args = self.parse_call_type_args()?;
                if matches!(self.current().map(|t| &t.kind), Some(TokenKind::Dot)) {
                    self.enter_nesting()?;
                    chained += 1;
                    expr = Expr::TypeApplication {
                        base: Box::new(expr),
                        type_args,
                    };
                } else {
                    pending_type_args = type_args;
                }
            } else if let Some(Token {
                kind: TokenKind::LeftParen,
                ..
            }) = self.current()
            {
                self.advance();
                let mut args = Vec::new();
                let type_args = std::mem::take(&mut pending_type_args);

                // The callee is known before its arguments are read, so whether a
                // `by` labels the argument that follows is decided by the name
                // being called rather than by whatever the call happens to be.
                // SPEC.md:1017-1018 writes the label for `text.split` and
                // `text.join` only, so `callee_takes_argument_label` allows
                // exactly those; every other call reads `by` as the variable it
                // has always been able to be.
                let callee = match &expr {
                    Expr::Variable(name, _) => Some(name.as_str()),
                    Expr::Property { property, .. } => Some(property.as_str()),
                    _ => None,
                };
                let label_allowed = Self::callee_takes_argument_label(callee);

                self.enter_nesting()?;
                while self.current().map(|t| &t.kind) != Some(&TokenKind::RightParen)
                    && self.current().map(|t| &t.kind) != Some(&TokenKind::Eof)
                {
                    // A `by` here is an argument *label*, not a variable read:
                    // `text.split("a,b", by ",")` is the spelling SPEC.md § text
                    // writes (`SPEC.md:1017`), and before this arm existed the
                    // parser read `by` as an ordinary identifier, so the
                    // analyzer refused the program with `Unknown variable 'by'`
                    // before it ever ran.
                    //
                    // It is read positionally, for the reason
                    // [`Parser::at_range_step_marker`] gives: `by` is not a
                    // reserved word and must not become one, or `to can grow(by)`
                    // and `say by` would stop working (`tests/bytecode_test.rs:614`).
                    // A label is only a label when something follows it, so
                    // `grow(by)` — passing the variable — is untouched: the
                    // `)` after `by` is not the start of an expression. That is
                    // the whole disambiguation, and it is why `by` is checked
                    // here rather than added to `KEYWORDS`.
                    if label_allowed && self.at_argument_label() {
                        self.advance();
                        // The label and the value it labels may be written on
                        // different lines. `at_argument_label` looked past the
                        // newline to decide, so this side skips it too rather
                        // than classifying one shape and parsing another.
                        self.skip_newlines();
                    }
                    args.push(self.parse_expression()?);

                    if let Some(Token {
                        kind: TokenKind::Comma,
                        ..
                    }) = self.current()
                    {
                        self.advance();
                    }
                }
                self.leave_nesting(1);

                self.expect(&TokenKind::RightParen)?;
                self.enter_nesting()?;
                chained += 1;

                match expr {
                    // The callee's own span is dropped with the variable: a call is
                    // answered by the callee's binding, not by where the name was
                    // written, so a span here would only be carried by a field no
                    // failure reads.
                    Expr::Variable(name, _) => {
                        expr = Expr::Call {
                            name,
                            args,
                            type_args,
                        };
                    }
                    Expr::Property { object, property } => {
                        // `receiver.method(args)` — the runtime decides whether
                        // the receiver names an object (a method) or a module
                        // (a `module_function` builtin), so both forms stay one
                        // expression rather than being guessed here.
                        expr = Expr::MethodCall {
                            receiver: object,
                            method: property,
                            args,
                            type_args,
                        };
                    }
                    _ => {
                        self.leave_nesting(chained);
                        return Err(Error::Parser(
                            expected_name("function name", self.current()),
                            self.span(),
                        ));
                    }
                }
            } else if let Some(Token {
                kind: TokenKind::LeftBracket,
                ..
            }) = self.current()
            {
                self.advance();
                self.enter_nesting()?;
                let index = self.parse_expression()?;
                self.leave_nesting(1);
                self.expect(&TokenKind::RightBracket)?;
                self.enter_nesting()?;
                chained += 1;
                expr = Expr::Index {
                    object: Box::new(expr),
                    index: Box::new(index),
                };
            } else if self.at_index_ahead() {
                // `items at 0` — SPEC.md § List Operations writes this as the
                // indexing form and nothing about it worked, because `at` is an
                // ordinary identifier: `set first to items at 0` reached the
                // statement parser, which read `set first to items` as one
                // statement and left `at 0` for the next, so the line became
                // three statements and the analyzer then reported
                // `Unknown variable 'at'`.
                //
                // It becomes an index rather than a new expression kind, so
                // there is exactly one indexing operation with exactly one set
                // of bounds, error messages and bytecodes behind the two
                // spellings.
                //
                // The operand is read by [`Parser::parse_worded_operand`], at the
                // additive level rather than as a whole expression, so that
                // `xs at 0 is 10` compares `xs[0]` with `10` exactly as
                // `xs[0] is 10` does. Reading it as a whole expression made
                // every `is`/`and`/`or` after `at` part of the *index*.
                self.advance(); // consume 'at'
                let index = self.parse_worded_operand()?;
                self.enter_nesting()?;
                chained += 1;
                expr = Expr::Index {
                    object: Box::new(expr),
                    index: Box::new(index),
                };
            } else {
                break;
            }
        }

        self.leave_nesting(chained);

        Ok(expr)
    }

    /// Whether the current position is `new channel`.
    fn new_channel_ahead(&self) -> bool {
        self.is_word_ahead(0, "new") && self.is_word_ahead(1, "channel")
    }

    /// Whether the current position is `receive from`.
    fn receive_from_ahead(&self) -> bool {
        self.is_word_ahead(0, "receive") && self.current_at(1) == Some(&TokenKind::From)
    }

    /// Parses `new channel` with an optional capacity in parentheses.
    fn parse_new_channel(&mut self) -> Result<Expr> {
        self.advance(); // consume 'new'
        self.advance(); // consume 'channel'
        let capacity = if self.current().map(|token| &token.kind) == Some(&TokenKind::LeftParen) {
            self.advance();
            self.enter_nesting()?;
            let outcome = (|| -> Result<Option<Box<Expr>>> {
                if self.current().map(|token| &token.kind) == Some(&TokenKind::RightParen) {
                    return Err(Error::Parser(
                        "Expected a capacity after `(` in `new channel`".to_string(),
                        self.span(),
                    ));
                }
                let expression = self.parse_expression()?;
                Ok(Some(Box::new(expression)))
            })();
            self.leave_nesting(1);
            let capacity = outcome?;
            self.expect(&TokenKind::RightParen)?;
            capacity
        } else {
            None
        };
        Ok(Expr::ChannelCreate { capacity })
    }

    /// Parses `receive from <channel>`.
    fn parse_channel_receive(&mut self) -> Result<Expr> {
        self.advance(); // consume 'receive'
        self.advance(); // consume 'from'
        if !self.is_expression_start() {
            return Err(Error::Parser(
                "Expected a channel after `receive from`".to_string(),
                self.span(),
            ));
        }
        self.enter_nesting()?;
        let outcome = self.parse_unary();
        self.leave_nesting(1);
        let channel = outcome?;
        Ok(Expr::ChannelReceive {
            channel: Box::new(channel),
        })
    }

    fn parse_primary(&mut self) -> Result<Expr> {
        let token = self
            .current()
            .ok_or_else(|| Error::Parser("Unexpected end of input".to_string(), self.span()))?
            .clone();

        match &token.kind {
            TokenKind::Number(n) => {
                self.advance();
                Ok(Expr::Number(*n))
            }
            TokenKind::Text(s) => {
                self.advance();
                self.parse_text(s.clone(), token.span())
            }
            TokenKind::YesNo(b) => {
                self.advance();
                Ok(Expr::YesNo(*b))
            }
            TokenKind::Nothing => {
                self.advance();
                Ok(Expr::Nothing)
            }
            // `expect … to be …` returns `nothing` on success and fails the
            // run on a mismatch. It is a primary so a returned expectation
            // (`give back expect …`, `ret expect …`) parses as one expression
            // rather than a valueless return followed by a separate assertion.
            TokenKind::Expect => self.parse_expect_expression(),
            TokenKind::Identifier(name) => {
                // `new channel` is the native creation spelling. `new` stays an
                // ordinary identifier elsewhere, and `channel` stays a module
                // name, so an existing program using either word is untouched.
                if name == "new" && self.new_channel_ahead() {
                    return self.parse_new_channel();
                }
                // `receive from <channel>` is the native receive expression.
                // `receive` stays an ordinary identifier unless followed by
                // `from`, so a program may still bind or call a name `receive`.
                if name == "receive" && self.receive_from_ahead() {
                    return self.parse_channel_receive();
                }
                // `length of x` — SPEC.md § List Operations writes it as the
                // length form, and it did not work: `of` is an ordinary
                // identifier, so the line became a `set` that stopped at
                // `length` and an `of x` of its own, and the analyzer reported
                // `Unknown variable 'of'`.
                //
                // It becomes the call `length(x)` rather than a new expression
                // kind, so the builtin stays the one place that answers and the
                // two spellings cannot drift apart — a list's element count and
                // a text's byte count are decided once, in `stdlib.rs`.
                //
                // The operand is read by [`Parser::parse_worded_operand`], for
                // the reason `xs at 0 is 10` is: read as a whole expression,
                // `length of xs is 3` measured a *comparison* and failed with
                // `length requires a list or text`, while `length(xs) is 3` —
                // the same operation written the other way — answered `yes`.
                if self.length_of_ahead() {
                    let span = self.span();
                    self.advance(); // consume 'length'
                    self.advance(); // consume 'of'
                    if !self.is_operand_start() {
                        return Err(Error::Parser(
                            "Expected something to measure after `length of`".to_string(),
                            span,
                        ));
                    }
                    let operand = self.parse_worded_operand()?;
                    return Ok(Expr::Call {
                        name: name.clone(),
                        args: vec![operand],
                        type_args: Vec::new(),
                    });
                }
                self.advance();
                Ok(Expr::Variable(name.clone(), token.span()))
            }
            // `this` is a plain variable that only a method call binds, so a
            // program that reaches for it outside a method gets the ordinary
            // "Unknown variable 'this'" error rather than a silent nothing.
            TokenKind::This => {
                self.advance();
                Ok(Expr::Variable("this".to_string(), token.span()))
            }
            // A `to` here is a function literal, never a declaration: a
            // declaration is a statement, and [`Parser::parse_statement`] takes
            // that one before any expression is reached. `to name() ... end` at
            // the start of a line is therefore still the declaration it has
            // always been, while `to (x) ... end` and `to ... end` after an
            // operator are the value SPEC.md documents.
            TokenKind::To => self.parse_function_literal(),
            // A `skip` followed by `(` is the builtin call. The loop-control
            // spelling has no operand, so the two never compete.
            TokenKind::Skip if matches!(self.current_at(1), Some(TokenKind::LeftParen)) => {
                self.advance();
                Ok(Expr::Variable("skip".to_string(), token.span()))
            }
            TokenKind::LeftParen => {
                self.advance();
                self.enter_nesting()?;
                let expr = self.parse_expression()?;
                self.leave_nesting(1);
                self.expect(&TokenKind::RightParen)?;
                Ok(expr)
            }
            TokenKind::LeftBracket => {
                self.advance();
                let mut items = Vec::new();

                self.enter_nesting()?;
                // A newline is insignificant here, and after every comma, and
                // before the closing bracket. It is not skipped anywhere else,
                // so a newline in the middle of an item still fails.
                self.skip_newlines();
                loop {
                    match self.current().map(|t| &t.kind) {
                        Some(TokenKind::RightBracket) | Some(TokenKind::Eof) | None => break,
                        _ => {}
                    }

                    items.push(self.parse_expression()?);

                    match self.current().map(|t| &t.kind) {
                        Some(TokenKind::Comma) => {
                            self.advance();
                            self.skip_newlines();
                        }
                        Some(TokenKind::RightBracket) | Some(TokenKind::Eof) | None => break,
                        Some(TokenKind::Newline)
                            if self.newlines_lead_to(&TokenKind::RightBracket)
                                || self.newlines_lead_to_end() =>
                        {
                            self.skip_newlines();
                            break;
                        }
                        _ => {
                            return Err(Error::Parser(
                                "Expected ',' between list items".to_string(),
                                self.span(),
                            ))
                        }
                    }
                }

                self.leave_nesting(1);
                self.expect(&TokenKind::RightBracket)?;
                Ok(Expr::List(items))
            }
            TokenKind::LeftBrace => {
                self.advance();
                let mut fields = Vec::new();

                self.enter_nesting()?;
                // The same three positions accept a newline as a list does: after
                // the opening brace, after a comma, and before the closing brace.
                self.skip_newlines();
                loop {
                    match self.current().map(|t| &t.kind) {
                        Some(TokenKind::RightBrace) | Some(TokenKind::Eof) | None => break,
                        _ => {}
                    }

                    let key = match self.current() {
                        Some(Token {
                            kind: TokenKind::Identifier(name),
                            ..
                        }) => {
                            let n = name.clone();
                            self.advance();
                            n
                        }
                        _ => {
                            return Err(Error::Parser(
                                expected_name("field name", self.current()),
                                self.span(),
                            ))
                        }
                    };

                    self.expect(&TokenKind::Colon)?;
                    let value = self.parse_expression()?;
                    fields.push((key, value));

                    match self.current().map(|t| &t.kind) {
                        Some(TokenKind::Comma) => {
                            self.advance();
                            self.skip_newlines();
                        }
                        Some(TokenKind::RightBrace) | Some(TokenKind::Eof) | None => break,
                        Some(TokenKind::Newline)
                            if self.newlines_lead_to(&TokenKind::RightBrace)
                                || self.newlines_lead_to_end() =>
                        {
                            self.skip_newlines();
                            break;
                        }
                        _ => {
                            return Err(Error::Parser(
                                "Expected ',' between record fields".to_string(),
                                self.span(),
                            ))
                        }
                    }
                }

                self.leave_nesting(1);
                self.expect(&TokenKind::RightBrace)?;
                Ok(Expr::Record(fields))
            }
            _ => Err(Error::Parser(unexpected_token(&token), token.span())),
        }
    }

    /// Reads a text literal into the expression it is: a plain
    /// [`Expr::Text`] when it holds no substitution, and an
    /// [`Expr::InterpolatedText`] when it does.
    ///
    /// `span` is the position of the literal itself. Every token read out of an
    /// interpolated expression is moved onto it, so a failure raised inside
    /// `{…}` is reported where the string is written rather than at a line and
    /// column counted from inside the braces.
    fn parse_text(&mut self, text: String, span: Span) -> Result<Expr> {
        match self.interpolated_parts(&text, span)? {
            Some(parts) => Ok(Expr::InterpolatedText(parts)),
            None => Ok(Expr::Text(text)),
        }
    }

    /// Splits a text literal into the parts it is made of: an [`Expr::Text`]
    /// for each run of literal characters, and the parsed expression for each
    /// `{…}` pair. `None` when the literal has no substitution at all, which is
    /// every literal a program that never writes one produces.
    ///
    /// A brace pair is markup only when it is **well formed**: a `{` with a
    /// matching `}` whose contents read as one whole expression. An unmatched
    /// `{`, a lone `}`, an empty `{}` and a pair holding something that is not
    /// an expression — a JSON document in a string, most of all — are left as
    /// the characters they were written as, so making interpolation work could
    /// not reject a program that ran yesterday.
    ///
    /// The walk is linear in the length of the literal. [`unmatched_opens`]
    /// settles which opens have no `}` in one backward pass, so an open that
    /// closes nothing costs a lookup instead of another scan to the end of the
    /// literal, and the scans that are left cover disjoint spans.
    fn interpolated_parts(&mut self, text: &str, span: Span) -> Result<Option<Vec<Expr>>> {
        let chars: Vec<char> = text.chars().collect();
        let unmatched = unmatched_opens(&chars);
        let mut parts: Vec<Expr> = Vec::new();
        let mut literal = String::new();
        let mut index = 0usize;
        let mut substituted = false;

        while index < chars.len() {
            if chars[index] != '{' || unmatched[index] {
                literal.push(chars[index]);
                index += 1;
                continue;
            }

            // The matching `}` is found by counting braces, so a record or a
            // nested substitution written inside the expression closes its own
            // pair rather than ending this one. `unmatched[index]` is what
            // guarantees the count reaches zero: the scan below starts from an
            // open the pre-pass matched, and the walk that marked it read the
            // same characters in the same order.
            let mut depth = 1usize;
            let mut scan = index + 1;
            while scan < chars.len() && depth > 0 {
                match chars[scan] {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
                if depth > 0 {
                    scan += 1;
                }
            }

            let inner: String = chars[index + 1..scan].iter().collect();
            // The first character *inside* the braces sits one column right of
            // the `{`, and the `{` sits one column right of the literal's own
            // first character, so a name read out of the braces can be reported
            // where it was written rather than where the string is.
            let inner_column = span.column + 2 + index;
            let expression = self.read_interpolated(&inner, Span::new(span.line, inner_column))?;
            let Some(expression) = expression else {
                literal.push('{');
                index += 1;
                continue;
            };

            if !literal.is_empty() {
                parts.push(Expr::Text(std::mem::take(&mut literal)));
            }
            parts.push(expression);
            substituted = true;
            index = scan + 1;
        }

        if !literal.is_empty() {
            parts.push(Expr::Text(literal));
        }

        Ok(substituted.then_some(parts))
    }

    /// Reads the source between a `{` and its `}` as one expression, or `None`
    /// when it is not one.
    ///
    /// `None` is not an error: it is what makes `{` an ordinary character
    /// again. The tokens are re-spanned onto `span` — the position of the first
    /// character inside the braces — so a failure inside them is reported at the
    /// text it was written in, and a token that moved keeps the word it was
    /// lexed from: a rejection about one of them still has to name what the
    /// writer typed.
    fn read_interpolated(&mut self, source: &str, span: Span) -> Result<Option<Expr>> {
        if source.trim().is_empty() {
            return Ok(None);
        }
        let level = self.interp_depth.get();
        if level >= MAX_NESTING_DEPTH {
            // Left where it is on purpose. Every parser up the chain reads this
            // same cell to tell a spent budget from "this is not an
            // expression", and a budget that reset itself on the way out would
            // be swallowed as an ordinary failed parse by the first of them.
            return Err(self.interpolation_too_deep(span));
        }
        self.interp_depth.set(level + 1);
        let read = self.read_interpolated_inner(source, span);
        if read.is_ok() {
            self.interp_depth.set(level);
        }
        read
    }

    fn read_interpolated_inner(&mut self, source: &str, span: Span) -> Result<Option<Expr>> {
        let Ok(tokens) = crate::lexer::Lexer::tokenize(source) else {
            return Ok(None);
        };
        let tokens = tokens
            .into_iter()
            // Every token read out of an interpolation is moved onto the text
            // it was written in, keeping its own offset within it — so `{a + b}`
            // puts `a` and `b` under the two characters the reader sees — and a
            // token that moved keeps the word it was lexed from: a rejection
            // about one of them still has to name what the writer wrote inside
            // the braces.
            .map(|token| {
                let column = span.column + token.column.saturating_sub(1);
                token.at(span.line, column)
            })
            .collect();
        let mut inner = Parser::new(tokens);
        inner.interp_depth = Rc::clone(&self.interp_depth);
        let expression = match inner.parse_expression() {
            Ok(expression) => expression,
            // A budget that is gone is a diagnostic, not "this is not an
            // expression". Answering `None` here would turn a source past the
            // limit into text that prints, which is how a pathologically nested
            // literal would reach the stack limit in the first place.
            Err(_) if self.interp_depth.get() >= MAX_NESTING_DEPTH => {
                return Err(self.interpolation_too_deep(span));
            }
            Err(_) => return Ok(None),
        };
        // Everything inside the braces has to be the expression. A prefix of a
        // larger one — `{1 + }`, `{a b}` — is text, not a substitution.
        if inner.current().map(|token| &token.kind) != Some(&TokenKind::Eof) {
            return Ok(None);
        }
        Ok(Some(expression))
    }

    fn interpolation_too_deep(&self, span: Span) -> Error {
        Error::Parser(
            format!("Interpolated expressions nest more than {MAX_NESTING_DEPTH} levels deep"),
            span,
        )
    }
}

/// Whether a word can name a generic type parameter. Type parameter names are
/// ordinary identifiers; this only rules out the builtin type vocabulary and
/// words that cannot be a type name here.
fn is_type_parameter_name(name: &str) -> bool {
    !matches!(
        name,
        "number" | "text" | "anything" | "list" | "of" | "yes" | "no"
    )
}

/// How to name a token the parser had no rule for.
///
/// A word the writer typed is named as a word, because that is the thing they
/// can change. Anything else keeps the `Debug` name it always had, because
/// there is no word to offer and `Newline` is the clearest description of it.
fn unexpected_token(token: &Token) -> String {
    match name_of(token) {
        Some(word) => format!("Unexpected token '{}'", word),
        None => format!("Unexpected token {:?}", token.kind),
    }
}

/// How to name a token where a name was required.
///
/// `set if to 1` is refused because `if` is a keyword, and the word is what
/// tells the writer which part of their line to change. `Expected variable name`
/// on its own points at a line the writer thought was fine.
fn expected_name(expected: &str, found: Option<&Token>) -> String {
    match found.and_then(name_of) {
        Some(word) => format!("Expected {}, found reserved word '{}'", expected, word),
        None => format!("Expected {}", expected),
    }
}

/// How to name a token the writer is being asked for, as in
/// `Expected 'end' but got Eof`.
///
/// [`crate::lexer::Lexer::word_for`] answers for a kind alone, so this is only
/// used for the *expected* side of a message, where the parser picked the kind
/// and no writer's spelling is in question.
fn expected_token(kind: &TokenKind) -> String {
    match crate::lexer::Lexer::word_for(kind) {
        Some(word) => format!("'{}'", word),
        None => format!("{:?}", kind),
    }
}

/// The word a token was lexed from, or `None` for a token that did not come
/// from a word.
///
/// The token carries it rather than the kind, because the kind cannot:
/// `give`/`back`, `might`/`fail` and `mod`/`%` are one kind each. See
/// [`crate::lexer::Token::word`].
fn name_of(token: &Token) -> Option<&'static str> {
    token.word
}

/// The word a token was written as, whether it came from the keyword table or
/// from an identifier.
///
/// [`Token::word`] records the keyword spelling; an identifier carries its name
/// in its kind. Both are what the writer typed, which is what a diagnostic
/// names and what a suggestion is measured against.
fn written_word(token: &Token) -> Option<&str> {
    match &token.kind {
        TokenKind::Identifier(name) => Some(name),
        _ => token.word,
    }
}

/// How to name a token in a diagnostic about a delimiter: its written word
/// when it came from one, and its symbol spelling otherwise.
fn token_spelling(token: &Token) -> String {
    match written_word(token) {
        Some(word) => format!("'{}'", word),
        None => match token.kind {
            TokenKind::Equal => {
                if token.end_line == token.line
                    && token.end_column.saturating_sub(token.column) == 2
                {
                    "'=='".to_string()
                } else {
                    "'='".to_string()
                }
            }
            TokenKind::NotEqual => "'!='".to_string(),
            TokenKind::Less => "'<'".to_string(),
            TokenKind::LessEqual => "'<='".to_string(),
            TokenKind::Greater => "'>'".to_string(),
            TokenKind::GreaterEqual => "'>='".to_string(),
            TokenKind::Plus => "'+'".to_string(),
            TokenKind::Minus => "'-'".to_string(),
            TokenKind::Star => "'*'".to_string(),
            TokenKind::Slash => "'/'".to_string(),
            TokenKind::Mod => "'%'".to_string(),
            TokenKind::Not => "'!'".to_string(),
            TokenKind::LeftParen => "'('".to_string(),
            TokenKind::RightParen => "')'".to_string(),
            TokenKind::LeftBracket => "'['".to_string(),
            TokenKind::RightBracket => "']'".to_string(),
            TokenKind::LeftBrace => "'{'".to_string(),
            TokenKind::RightBrace => "'}'".to_string(),
            TokenKind::Comma => "','".to_string(),
            TokenKind::Dot => "'.'".to_string(),
            TokenKind::Colon => "':'".to_string(),
            TokenKind::Newline => "'newline'".to_string(),
            TokenKind::Eof => "'end of input'".to_string(),
            TokenKind::Number(_) => "'number'".to_string(),
            TokenKind::Text(_) => "'text'".to_string(),
            _ => format!("'{:?}'", token.kind),
        },
    }
}

pub fn parse(tokens: Vec<Token>) -> Result<Program> {
    let mut parser = Parser::new(tokens);
    parser.parse()
}

/// Whether `source` reads as exactly one expression.
///
/// This is the rule that decides whether a balanced `{…}` inside a text
/// literal is interpolation: [`Parser::read_interpolated`] accepts the inner
/// text only when it tokenizes and parses as one whole expression. Tooling
/// asks the same question so a JSON document written in a string stays text.
pub(crate) fn is_complete_expression(source: &str) -> bool {
    let Ok(tokens) = crate::lexer::Lexer::tokenize(source) else {
        return false;
    };
    let mut parser = Parser::new(tokens);
    if parser.parse_expression().is_err() {
        return false;
    }
    parser.current().map(|token| &token.kind) == Some(&TokenKind::Eof)
}

/// Marks the `{`s of a text literal that no `}` closes.
///
/// One backward walk with a counter: a `}` raises the depth and a `{` spends
/// one if there is any left, so the `{`s that arrive with the depth at zero
/// are exactly the ones nothing closes. Reading right to left is what makes it
/// work — a forward count cannot tell an open whose close has not been reached
/// yet from an open that never has one, and that is the question being asked.
///
/// [`Parser::interpolated_parts`] needs this before it starts, because its own
/// scan answers "is there a `}` for this `{`?" by walking forward to look for
/// one. That answer is `O(n)` per open, so a literal nothing closes — a run of
/// `{`s, which is ordinary text — would be read `n` times over. Marking the
/// opens first lets the walk skip each of them in constant time instead, which
/// is the whole difference between linear and quadratic in the length of a
/// literal a program can write.
pub(crate) fn unmatched_opens(chars: &[char]) -> Vec<bool> {
    let mut unmatched = vec![false; chars.len()];
    let mut depth = 0usize;
    for index in (0..chars.len()).rev() {
        match chars[index] {
            '}' => depth += 1,
            '{' if depth > 0 => depth -= 1,
            '{' => unmatched[index] = true,
            _ => {}
        }
    }
    unmatched
}

/// Whether `kind` is a token that opens a `... end` block wherever it can begin a
/// statement.
///
/// [`Parser::opens_block`] asks the same question of the token about to be read,
/// but only after [`Parser::parse_statement_inner`] has decided what that
/// statement is — `to` opens a function body there and is a range bound in
/// `for each i from 1 to 10`. Counting from the token stream alone has no such
/// context, so it is only right where a statement can begin; see
/// [`open_block_depth`]. Both tables answer the same question for every
/// keyword block form, `module` included: it is a block wherever it can begin a
/// statement. The contextual block forms (`using`, `when`, the `lru_cache`
/// decorator and the terse `fn` declaration) are recognised in
/// [`open_block_depth`] by their own lookahead arms, mirroring the parser's
/// shape checks.
fn opens_block_at_statement_start(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::If
            | TokenKind::Unless
            | TokenKind::For
            | TokenKind::Repeat
            | TokenKind::While
            | TokenKind::To
            | TokenKind::Object
            | TokenKind::Try
            | TokenKind::Test
            | TokenKind::Module
    )
}

/// How many `... end` blocks `tokens` leaves open: positive while the program is
/// unfinished, zero once every block is closed, and negative only for source
/// that closes a block it never opened.
///
/// This is what tells a REPL whether to read another line. It is counted from
/// the token stream rather than from the text, so `say "end"` closes nothing and
/// a block keyword inside a string is not an opener — matching the last word of
/// a line instead got both wrong, and a stray `end` swallowed every line after
/// it.
///
/// An opener counts only where a statement can begin. That is what keeps the two
/// `to`s that are not function declarations out of the count: the range bound in
/// `for each i from 1 to 10` and the alias in `import MathUtils to M` are both
/// mid-statement, so neither reads as a body waiting for an `end`.
pub fn open_block_depth(tokens: &[Token]) -> i32 {
    let mut depth = 0;
    let mut at_statement_start = true;
    // The line of an `else` immediately before this token, if any. An `if` on
    // that same line is the next arm of the same chain, not a second block:
    // `else if` shares the chain's one `end`.
    let mut else_line: Option<usize> = None;
    let mut index = 0;

    while index < tokens.len() {
        let preceded_by_else = else_line.take();
        match &tokens[index].kind {
            TokenKind::Newline => at_statement_start = true,
            TokenKind::End => {
                depth -= 1;
                at_statement_start = false;
            }
            // `repeat ... until <condition>` is opened by its `repeat` and closed
            // by its `until` — it has no `end` of its own, so a REPL waiting for
            // one would ask for a line the form is never written with.
            TokenKind::Until => {
                depth -= 1;
                at_statement_start = false;
            }
            // A branch of a block already counted rather than a statement of its
            // own, so the statement-start rule still holds after it. An `if` on
            // the same line is an `else if` arm and is counted below as part of
            // the block it extends rather than as a new one.
            TokenKind::Else => {
                at_statement_start = true;
                else_line = Some(tokens[index].line);
            }
            TokenKind::Catch | TokenKind::Finally => {
                at_statement_start = true;
            }
            _ if at_statement_start && parallel_for_ahead_in(tokens, index) => {
                depth += 1;
                at_statement_start = false;
            }
            // `lru_cache` is an identifier, so without this the `to` it decorates
            // is not at a statement start and the block it opens is missed. The
            // decorator itself is the opener here; the `to` that follows it is
            // consumed below without counting a second block.
            _ if at_statement_start && lru_cache_decorator_ahead(tokens, index) => {
                depth += 1;
                at_statement_start = false;
            }
            // `async to` is contextual, so the token stream has to recognise
            // the same-line pair at a statement start to count its `end`.
            _ if at_statement_start && async_to_ahead_in(tokens, index) => {
                depth += 1;
                at_statement_start = false;
            }
            // `using` is contextual, like `when`, so the token stream alone
            // has to recognise its `using <expr> as <name>` shape at a statement
            // start to know it opens a block waiting for `end`.
            _ if at_statement_start && using_statement_ahead_at(tokens, index) => {
                depth += 1;
                at_statement_start = false;
            }
            // `when` is contextual too: a statement starting with `when` and
            // followed by an expression opens a `when ... matches` block waiting
            // for its `end`, matching `Parser::when_statement_ahead`.
            _ if at_statement_start && when_statement_ahead_at(tokens, index) => {
                depth += 1;
                at_statement_start = false;
            }
            // `fn` is contextual like `let` and `ret`: a terse `fn name(...)`
            // declaration opens a block, while a call/index/arithmetic use of
            // the ordinary identifier `fn` does not. Without this arm a REPL
            // running `fn add(a)` as a finished program reports a missing `end`.
            _ if at_statement_start && terse_function_ahead_in(&tokens[index..]) => {
                depth += 1;
                at_statement_start = false;
            }
            kind if at_statement_start && opens_block_at_statement_start(kind) => {
                let arm_of_else =
                    preceded_by_else == Some(tokens[index].line) && matches!(kind, TokenKind::If);
                if !arm_of_else {
                    depth += 1;
                }
                at_statement_start = false;
            }
            _ => at_statement_start = false,
        }
        index += 1;
    }

    depth
}

/// Whether the tokens from `start` spell the contextual `parallel for each`
/// block opener, matching [`Parser::parallel_for_statement_ahead`].
fn parallel_for_ahead_in(tokens: &[Token], start: usize) -> bool {
    match (tokens.get(start), tokens.get(start + 1)) {
        (
            Some(Token {
                kind: TokenKind::Identifier(word),
                line: first_line,
                ..
            }),
            Some(Token {
                kind: TokenKind::For,
                line: second_line,
                ..
            }),
        ) => word == "parallel" && first_line == second_line,
        _ => false,
    }
}

/// Whether the tokens from `start` open a `using <resource> as <name>` block.
///
/// The token-stream counterpart of [`Parser::using_statement_ahead`], used by
/// [`open_block_depth`] to recognise a contextual `using` statement the way it
/// recognises keyword openers.
fn using_statement_ahead_at(tokens: &[Token], start: usize) -> bool {
    if !matches!(
        tokens.get(start).map(|token| &token.kind),
        Some(TokenKind::Identifier(word)) if word == "using"
    ) {
        return false;
    }
    let mut depth = 0i32;
    let mut index = start + 1;
    while let Some(token) = tokens.get(index) {
        match &token.kind {
            TokenKind::Eof => return false,
            TokenKind::Newline if depth == 0 => return false,
            TokenKind::LeftParen | TokenKind::LeftBracket | TokenKind::LeftBrace => depth += 1,
            TokenKind::RightParen | TokenKind::RightBracket | TokenKind::RightBrace => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            TokenKind::As if depth == 0 => return true,
            TokenKind::Then if depth == 0 => {
                return index > start + 1
                    && matches!(
                        tokens.get(index - 1).map(|token| &token.kind),
                        Some(TokenKind::Identifier(_))
                    );
            }
            _ => {}
        }
        index += 1;
    }
    false
}

/// Whether the token slice beginning at its first token opens a terse
/// `fn <name>(...)` declaration rather than an expression on a variable named
/// `fn`.
///
/// Shared by [`Parser::terse_function_ahead`] and [`open_block_depth`] so the
/// parser and the REPL's token-stream counter cannot disagree about which `fn`
/// lines open a block: drift there shows up only as a REPL waiting for an `end`
/// that never comes, or refusing a finished program. `fn` stays an ordinary
/// identifier, so a call `fn(3)`, an index `fn at 0` or a variable statement
/// `set fn to ...` must not count as a block. `fn at(x)` writes the parameter
/// list tight against the name `at`, so it is the declaration; `fn at 0`,
/// `fn at[...]` and a spaced `fn at (x)` stay index expressions on `fn`.
fn terse_function_ahead_in(tokens: &[Token]) -> bool {
    let Some(first) = tokens.first() else {
        return false;
    };
    if !matches!(&first.kind, TokenKind::Identifier(word) if word == "fn") {
        return false;
    }
    let Some(next) = tokens.get(1) else {
        return false;
    };
    if next.line != first.line {
        return false;
    }
    match &next.kind {
        TokenKind::Identifier(word) if word == "at" => {
            let after = tokens.get(2);
            if after.is_some_and(|operand| {
                operand.kind == TokenKind::LeftParen
                    && operand.line == next.line
                    && operand.column == next.end_column
            }) {
                return true;
            }
            !after.is_some_and(|operand| {
                operand.line == next.line
                    && Parser::kind_starts_operand(&operand.kind)
                    && operand.kind != TokenKind::To
            })
        }
        TokenKind::Identifier(_)
        | TokenKind::Number(_)
        | TokenKind::Text(_)
        | TokenKind::YesNo(_)
        | TokenKind::Nothing
        | TokenKind::LeftBrace
        | TokenKind::This
        | TokenKind::Not
        | TokenKind::Expect => true,
        _ => false,
    }
}

/// Whether the tokens from `start` open a `when <value> matches ...` block.
///
/// The token-stream counterpart of [`Parser::when_statement_ahead`], used by
/// [`open_block_depth`] to recognise a contextual `when` statement: the word at
/// a statement start followed by a token that can begin an expression.
fn when_statement_ahead_at(tokens: &[Token], start: usize) -> bool {
    if !matches!(
        tokens.get(start).map(|token| &token.kind),
        Some(TokenKind::Identifier(word)) if word == "when"
    ) {
        return false;
    }
    matches!(
        tokens.get(start + 1).map(|token| &token.kind),
        Some(kind) if Parser::kind_starts_expression(kind)
    )
}

/// Whether the tokens from `start` spell the contextual `async to`
/// declaration opener, matching [`Parser::async_to_ahead`].
fn async_to_ahead_in(tokens: &[Token], start: usize) -> bool {
    match (tokens.get(start), tokens.get(start + 1)) {
        (
            Some(Token {
                kind: TokenKind::Identifier(word),
                line: first_line,
                ..
            }),
            Some(Token {
                kind: TokenKind::To,
                line: second_line,
                ..
            }),
        ) => word == "async" && first_line == second_line,
        _ => false,
    }
}

/// Whether the tokens from `start` are the `lru_cache` decorator of a `to`
/// declaration: the word, an optional parenthesised capacity, then `to`.
fn lru_cache_decorator_ahead(tokens: &[Token], start: usize) -> bool {
    if !matches!(
        tokens.get(start).map(|token| &token.kind),
        Some(TokenKind::Identifier(word)) if word == "lru_cache"
    ) {
        return false;
    }
    let declaration_follows = |offset: usize| {
        matches!(
            tokens.get(offset).map(|token| &token.kind),
            Some(TokenKind::To)
        ) || async_to_ahead_in(tokens, offset)
    };
    let Some(next) = tokens.get(start + 1).map(|token| &token.kind) else {
        return false;
    };
    if declaration_follows(start + 1) {
        return true;
    }
    if !matches!(next, TokenKind::LeftParen) {
        return false;
    }
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate().skip(start + 1) {
        match &token.kind {
            TokenKind::LeftParen => depth += 1,
            TokenKind::RightParen => {
                depth -= 1;
                if depth == 0 {
                    return declaration_follows(index + 1);
                }
            }
            _ => {}
        }
    }
    false
}

/// Renders an expression as text, for diagnostics such as a failed function
/// contract that has to name the condition it checked.
pub fn describe_expr(expr: &Expr) -> String {
    let describe_args = |args: &[Expr]| {
        args.iter()
            .map(describe_expr)
            .collect::<Vec<_>>()
            .join(", ")
    };
    match expr {
        Expr::Number(value) => value.to_string(),
        Expr::Text(text) => format!("{text:?}"),
        Expr::YesNo(value) => {
            if *value {
                "yes".to_string()
            } else {
                "no".to_string()
            }
        }
        Expr::Nothing => "nothing".to_string(),
        Expr::Variable(name, _) => name.clone(),
        Expr::TypeApplication { base, type_args } => format!(
            "{} of {}",
            describe_expr(base),
            type_args
                .iter()
                .map(TypeExpr::describe)
                .collect::<Vec<_>>()
                .join(" and ")
        ),
        Expr::Binary { op, left, right } => {
            let symbol = match op {
                BinaryOp::Add => "+",
                BinaryOp::Sub => "-",
                BinaryOp::Mul => "*",
                BinaryOp::Div => "/",
                BinaryOp::Mod => "%",
                BinaryOp::Equal => "is",
                BinaryOp::NotEqual => "is not",
                BinaryOp::Less => "<",
                BinaryOp::LessEqual => "<=",
                BinaryOp::Greater => ">",
                BinaryOp::GreaterEqual => ">=",
                BinaryOp::And => "and",
                BinaryOp::Or => "or",
                BinaryOp::In => "is in",
            };
            format!("{} {symbol} {}", describe_expr(left), describe_expr(right))
        }
        Expr::Unary { op, expr } => match op {
            UnaryOp::Neg => format!("-{}", describe_expr(expr)),
            UnaryOp::Not => format!("not {}", describe_expr(expr)),
        },
        Expr::Call { name, args, .. } => format!("{name}({})", describe_args(args)),
        Expr::Property { object, property } => {
            format!("{}.{property}", describe_expr(object))
        }
        Expr::MethodCall {
            receiver,
            method,
            args,
            ..
        } => format!(
            "{}.{method}({})",
            describe_expr(receiver),
            describe_args(args)
        ),
        Expr::Index { object, index } => {
            format!("{}[{}]", describe_expr(object), describe_expr(index))
        }
        Expr::InterpolatedText(_) => "\"...\"".to_string(),
        Expr::List(items) => format!("[{}]", describe_args(items)),
        Expr::Record(fields) => {
            let parts = fields
                .iter()
                .map(|(key, value)| format!("{key}: {}", describe_expr(value)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{parts}}}")
        }
        Expr::FunctionLiteral { params, .. } => {
            format!("to ({}) ... end", params.join(", "))
        }
        Expr::Expect { actual, expected } => format!(
            "expect {} to be {}",
            describe_expr(actual),
            describe_expr(expected)
        ),
        Expr::MightFail(inner) => format!("might fail {}", describe_expr(inner)),
        Expr::ChannelCreate { capacity } => match capacity {
            Some(capacity) => format!("new channel({})", describe_expr(capacity)),
            None => "new channel".to_string(),
        },
        Expr::ChannelReceive { channel } => {
            format!("receive from {}", describe_expr(channel))
        }
        Expr::Spawn { call, .. } => format!("spawn {}", describe_expr(call)),
        Expr::Await { task } => format!("await {}", describe_expr(task)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Lexer;

    #[test]
    fn test_parse_say() {
        let tokens = Lexer::tokenize(r#"say "Hello""#).unwrap();
        let program = parse(tokens).unwrap();
        assert_eq!(program.statements.len(), 1);
    }

    #[test]
    fn test_parse_set() {
        let tokens = Lexer::tokenize("set x to 10").unwrap();
        let program = parse(tokens).unwrap();
        assert_eq!(program.statements.len(), 1);
    }

    fn depth_of(source: &str) -> i32 {
        let tokens = Lexer::tokenize(source).expect("the source should lex");
        open_block_depth(&tokens)
    }

    /// The post-test loop is the one block form `end` does not close, so the
    /// depth a REPL reads to decide whether the program is finished has to be
    /// closed by its `until` — otherwise every post-test loop typed at a prompt
    /// asks for an `end` the form is never written with.
    #[test]
    fn edge_a_post_test_loop_is_closed_by_its_until_and_not_by_an_end() {
        let cases = [
            "repeat\nset n to 0\nuntil n is 1",
            "repeat\nuntil yes is yes",
            "while n is 0\nrepeat\nset n to n + 1\nuntil n is 1\nend",
        ];
        for source in cases {
            assert_eq!(
                depth_of(source),
                0,
                "{source:?} is a finished program, or a REPL asks for a line \
                 that closes nothing"
            );
        }
        assert_eq!(
            depth_of("repeat\nset n to n + 1"),
            1,
            "a `repeat` whose `until` has not been typed yet is still open"
        );
    }

    /// Every block form `docs/GRAMMAR.md` § 3.1 lists leaves a block open, and
    /// `end` closes it. A detector that answers for none of these would let a
    /// REPL run half of every block the user typed.
    #[test]
    fn open_block_depth_counts_every_block_form() {
        let openers = [
            "if x is greater than 0 then",
            "unless x is nothing then",
            "for each i from 1 to 10",
            "for each i in [1, 2]",
            "repeat 3 times",
            "while x is less than 10",
            "to greet(name)",
            "lru_cache(10) to cached(n)",
            "lru_cache to cached(n)",
            "object Person",
            "try",
            "test \"a name\"",
            "module Math",
            "using x as y then",
            "when 1 matches x then",
            "fn greet(name)",
            "fn at(x)",
        ];

        for opener in openers {
            assert_eq!(depth_of(opener), 1, "{:?} opens exactly one block", opener);
            assert_eq!(
                depth_of(&format!("{opener}\nend")),
                0,
                "{:?} is closed by one 'end'",
                opener
            );
        }

        // `fn` is contextual: these ordinary identifier shapes open no block,
        // so a REPL must run them instead of waiting for an `end`.
        for expression in ["fn(3)", "fn at 0", "fn at (x)", "set fn to 1"] {
            assert_eq!(
                depth_of(expression),
                0,
                "{:?} is not a terse declaration",
                expression
            );
        }
    }

    /// An opener is counted only where a statement can begin, so the `to` that
    /// is a range bound and the `to` that is an import alias are not function
    /// declarations waiting for an `end`.
    #[test]
    fn open_block_depth_ignores_a_to_that_is_not_a_declaration() {
        assert_eq!(
            depth_of("for each i from 1 to 10"),
            1,
            "the range bound's 'to' is not a second block"
        );
        assert_eq!(
            depth_of("import MathUtils to M"),
            0,
            "an alias is not a function body"
        );
        assert_eq!(
            depth_of("import files, network to N"),
            0,
            "nor is one after a comma"
        );
        assert_eq!(depth_of("set x to 10"), 0);
    }

    /// Block keywords are counted from tokens, so one inside a string is text.
    /// Matching the text instead closed a block on `say "end"` and opened one on
    /// a string that happened to end in a keyword.
    #[test]
    fn open_block_depth_reads_tokens_not_text() {
        assert_eq!(depth_of(r#"say "end""#), 0, "a quoted 'end' closes nothing");
        assert_eq!(
            depth_of(r#"say "repeat 3 times""#),
            0,
            "a quoted opener opens nothing"
        );
        assert_eq!(
            depth_of("say 1\nend\nsay 2"),
            -1,
            "a stray 'end' closes nothing either"
        );
    }

    /// `else`, `catch` and `finally` are branches of a block already counted, so
    /// the statement after one of them can still begin a block. An `if` on the
    /// same line as `else` is not such a block: it is the next arm of the same
    /// chain, sharing the chain's one `end`.
    #[test]
    fn open_block_depth_treats_an_else_if_arm_as_the_same_block() {
        assert_eq!(depth_of("if x then\nelse if y then"), 1);
        assert_eq!(depth_of("if x then\nelse if y then\nend"), 0);
        assert_eq!(depth_of("if x then\nelse if y then\nend\nend"), -1);

        // A newline between the words is still the nested-statement form, which
        // needs its own `end` before the outer one.
        assert_eq!(depth_of("if x then\nelse\nif y then"), 2);
        assert_eq!(depth_of("if x then\nelse\nif y then\nend"), 1);
        assert_eq!(depth_of("if x then\nelse\nif y then\nend\nend"), 0);
    }

    /// `when` is contextual, but at a statement start it opens a block just
    /// like `if`, and every `matches`/`otherwise` arm shares its one `end`.
    #[test]
    fn edge_open_block_depth_counts_a_when_block_once_for_all_its_arms() {
        assert_eq!(depth_of("when 1 matches x then"), 1);
        assert_eq!(
            depth_of("when 1 matches x then\n  say x\n  matches 2 then\n  say 2\n  end"),
            0,
            "the arms share the one block and its one end"
        );
        assert_eq!(
            depth_of("when 1 matches x then\n  say x"),
            1,
            "a when whose end has not been typed yet is still open"
        );
        assert_eq!(
            depth_of("set when to 1"),
            0,
            "a variable named when opens nothing"
        );
        assert_eq!(
            depth_of("when + 1"),
            0,
            "when followed by an operator is the ordinary variable, not a block"
        );
    }

    #[test]
    fn open_block_depth_counts_nested_blocks() {
        assert_eq!(
            depth_of("repeat 3 times\n  if x then\n    say \"a\"\n  end"),
            1,
            "the inner block is closed and the outer one is not"
        );
        assert_eq!(depth_of("repeat 3 times\nend\nsay \"a\"\nend"), -1);
    }

    /// A one-line block is already finished when the line ends, which is what
    /// keeps a REPL from asking for a second line it was never given.
    #[test]
    fn edge_a_block_whole_on_one_line_is_already_closed() {
        for source in [
            r#"if x then say "a" end"#,
            "to greet(name)\nsay name\nend",
            r#"repeat 2 times say "a" end"#,
        ] {
            assert_eq!(
                depth_of(source),
                0,
                "{:?} needs no continuation line",
                source
            );
        }
    }

    #[test]
    fn edge_source_with_no_block_at_all_is_zero() {
        for source in ["", "   ", "say \"hi\"", "2 + 3", "set x to 1"] {
            assert_eq!(depth_of(source), 0, "{:?} has no block", source);
        }
    }

    /// A block body is parsed by recursing back into `parse_statement`, so the
    /// parser's own budget is what stops a deeply nested block from taking the
    /// stack with it. `module` is one of those blocks — [`Parser::parse_module`]
    /// reads its body the same way `if` does — and it was missing from
    /// [`Parser::opens_block`], so nested modules spent no budget at all: a file
    /// of them recursed until the process aborted on a stack overflow rather
    /// than reporting anything.
    #[test]
    fn edge_blocks_deeper_than_the_budget_are_reported_whatever_their_form() {
        // A literal rather than `MAX_BLOCK_DEPTH + 1`, so that *raising* the
        // budget fails this test instead of quietly moving the target out of
        // reach. The budget is pinned behaviour; changing it is deliberate.
        let past_budget = 70;
        assert!(
            past_budget > MAX_BLOCK_DEPTH,
            "depth {} is no longer past MAX_BLOCK_DEPTH ({}); re-anchor this test \
             if the parser's budget changes",
            past_budget,
            MAX_BLOCK_DEPTH
        );

        for opener in [
            "if 1 is 1 then",
            "unless 1 is nothing then",
            "for each i from 1 to 10",
            "repeat 3 times",
            "while 1 is less than 2",
            "to greet(name)",
            "object Person",
            "try",
            "test \"a name\"",
            "module Math",
            "using x as y then",
            "when 1 matches x then",
            "lru_cache(1) to cached()",
        ] {
            let mut source = String::new();
            for index in 0..past_budget {
                source.push_str(&opener.replace("Math", &format!("Math{index}")));
                source.push('\n');
            }
            source.push_str("say 1\n");
            for _ in 0..past_budget {
                source.push_str("end\n");
            }

            let tokens = Lexer::tokenize(&source).expect("the source should lex");
            let error = Parser::new(tokens).parse().err().unwrap_or_else(|| {
                panic!(
                    "{past_budget} nested {opener:?} blocks is past the budget of \
                         {MAX_BLOCK_DEPTH}, so it must be reported rather than parsed \
                         all the way down"
                )
            });
            assert!(
                error.to_string().contains("Blocks nest more than"),
                "{opener:?} past the budget must name the block budget, got: {error}"
            );
        }
    }

    /// The two tables that answer "does this open a block" have to agree about
    /// every form that opens one at a statement start, or one of them is a
    /// divergence waiting to happen — this is exactly how `module` ended up in
    /// one table and not the other, and a block form with no budget is a stack
    /// overflow rather than a diagnostic.
    #[test]
    fn edge_every_statement_start_opener_is_a_block_to_the_parser_too() {
        for kind in [
            TokenKind::If,
            TokenKind::Unless,
            TokenKind::For,
            TokenKind::Repeat,
            TokenKind::While,
            TokenKind::To,
            TokenKind::Object,
            TokenKind::Try,
            TokenKind::Test,
            TokenKind::Module,
        ] {
            assert!(
                opens_block_at_statement_start(&kind),
                "{kind:?} opens a block where a statement begins"
            );
            let parser = Parser::new(vec![Token::new(kind.clone(), 1, 1)]);
            assert!(
                parser.opens_block(),
                "{kind:?} opens a block to the parser as well, or its body is \
                 parsed without any budget"
            );
        }
    }

    /// The one-line function literal ends its body at the first token that
    /// cannot begin a statement, so the two tables have to agree: a form that
    /// `parse_statement` reads and `can_begin_statement` refuses ends the body
    /// early, and one that `can_begin_statement` accepts and `parse_statement`
    /// does not read past it swallows whatever follows the literal on the line.
    #[test]
    fn edge_the_one_line_literal_body_agrees_with_parse_statement_about_starts() {
        for kind in [
            TokenKind::Say,
            TokenKind::Print,
            TokenKind::Set,
            TokenKind::Constant,
            TokenKind::Module,
            TokenKind::Export,
            TokenKind::Import,
            TokenKind::If,
            TokenKind::Unless,
            TokenKind::For,
            TokenKind::Repeat,
            TokenKind::While,
            TokenKind::Break,
            TokenKind::Skip,
            TokenKind::Return,
            TokenKind::GiveBack,
            TokenKind::To,
            TokenKind::Object,
            TokenKind::Try,
            TokenKind::Test,
            TokenKind::Expect,
        ] {
            let parser = Parser::new(vec![Token::new(kind.clone(), 1, 1)]);
            assert!(
                parser.can_begin_statement(),
                "{kind:?} begins a statement, so it must not end a one-line \
                 literal body before the literal is finished"
            );
        }

        for kind in [
            TokenKind::Comma,
            TokenKind::RightParen,
            TokenKind::RightBracket,
            TokenKind::RightBrace,
            TokenKind::End,
            TokenKind::Newline,
            TokenKind::Eof,
        ] {
            let parser = Parser::new(vec![Token::new(kind.clone(), 1, 1)]);
            assert!(
                !parser.can_begin_statement(),
                "{kind:?} cannot begin a statement, so it must end a one-line \
                 literal body rather than being read as one"
            );
        }
    }

    /// A `to` in expression position is a literal, in both the one-line and the
    /// block form, and the body of either is the statements between them.
    #[test]
    fn a_literal_parses_in_both_forms_with_the_body_it_was_written_with() {
        let one_line = parse(
            Lexer::tokenize("set double to to (x) give back x * 2").expect("the source should lex"),
        )
        .expect("a one-line literal should parse");
        let block = parse(
            Lexer::tokenize("set double to to (x)\n    give back x * 2\nend")
                .expect("the source should lex"),
        )
        .expect("a block literal should parse");

        for program in [one_line, block] {
            assert_eq!(
                program.statements.len(),
                1,
                "the program is one `set`, whatever the literal's shape"
            );
        }
    }

    // --- `{expr}` interpolation ------------------------------------------------

    fn interp_parser(source: &str) -> Parser {
        Parser::new(Lexer::tokenize(source).expect("the source should lex"))
    }

    /// The budget `read_interpolated` spends is one counter shared by every
    /// parser in the chain, so a read that came back — whether it read an
    /// expression or refused to find one — has to hand the budget back, and a
    /// read one level past the limit has to be a diagnostic rather than an
    /// ordinary "this is not an expression". A budget that reset itself on the
    /// way out would be swallowed as a failed parse by the first parser up the
    /// chain, which is what the second half of this holds to account for.
    #[test]
    fn edge_the_interpolation_budget_is_shared_and_bounds_the_chain() {
        let span = Span::new(1, 1);
        let mut outer = interp_parser("set s to \"\"");
        assert_eq!(
            outer.interp_depth.get(),
            0,
            "a parser starts with the whole budget"
        );

        assert!(
            matches!(
                outer.read_interpolated("x", span),
                Ok(Some(Expr::Variable(ref name, _))) if name == "x"
            ),
            "a name inside the braces is read as an expression"
        );
        assert!(
            outer
                .read_interpolated("1 +", span)
                .expect("a brace pair that holds no expression is text, not a failure")
                .is_none(),
            "a prefix of a larger expression is not a substitution"
        );
        assert_eq!(
            outer.interp_depth.get(),
            0,
            "a read that came back — either way — spends nothing"
        );

        // The counter belongs to the chain, not to one parser: the fresh parser
        // a nested read builds reads the same cell, so what the outer spends the
        // inner sees.
        outer.interp_depth.set(MAX_NESTING_DEPTH - 1);
        let mut inner = interp_parser("");
        inner.interp_depth = Rc::clone(&outer.interp_depth);
        assert!(
            matches!(
                inner.read_interpolated("x", span),
                Ok(Some(Expr::Variable(ref name, _))) if name == "x"
            ),
            "the last level of the budget is still usable"
        );
        assert_eq!(
            outer.interp_depth.get(),
            MAX_NESTING_DEPTH - 1,
            "and the chain is back where it started"
        );

        // One more level is a diagnostic, and it is the chain's — so it is
        // visible to every parser above it, not just the one that spent it.
        outer.interp_depth.set(MAX_NESTING_DEPTH);
        match outer.read_interpolated("x", span) {
            Err(Error::Parser(message, at)) => {
                assert!(
                    message.contains(&MAX_NESTING_DEPTH.to_string()),
                    "the diagnostic has to name the limit, got: {message}"
                );
                assert_eq!(
                    at, span,
                    "and it is reported at the string the braces were written in"
                );
            }
            other => panic!("a spent budget is a diagnostic, not an answer: {other:?}"),
        }
        assert_eq!(
            outer.interp_depth.get(),
            MAX_NESTING_DEPTH,
            "a spent budget stays spent, so the parser above it sees it too"
        );
    }

    /// A source cannot reach [`MAX_NESTING_DEPTH`] — every level of nesting
    /// costs an escaped copy of the level below it, so the source for *n* levels
    /// grows like 2ⁿ — but a *few* levels are reachable, and the parser has to
    /// read them as nesting rather than as text. This is the shape that proves
    /// it: a text literal written inside an interpolated expression, whose own
    /// content is a brace pair, which is a third level of substitution.
    #[test]
    fn edge_interpolation_nests_through_an_escaped_text_literal() {
        let source = "set a to \"five\"\nset s to \"{\\\"{\\\"{a}\\\"}\\\"}\\\"\"\nsay s\n";
        let program = parse(Lexer::tokenize(source).expect("the source should lex"))
            .expect("the source should parse");
        crate::analyzer::analyze(&program).expect("the program should analyze");
        let (mut vm, run) = crate::interpreter::run_isolated(&program);
        run.expect("the program runs");
        assert_eq!(
            vm.take_output(),
            vec!["{\"five\"}\"".to_string()],
            "three levels of substitution: the innermost brace pair reads the \
             name, the one around it is an expression in its own right, and the \
             text either side of it survives"
        );
    }

    /// The walk through a text literal has to stay linear in the length of the
    /// literal, including for a literal nothing closes. Marking the unmatched
    /// opens up front is what makes an open that closes nothing cost a lookup
    /// rather than another scan to the end of the literal — the difference
    /// between reading *n* characters of `"{{{{…"` and reading *n²* of them.
    ///
    /// The mark answers "does a `}` reach this open?", which is the question the
    /// scan asks by walking forward to look for one. So the cases below are the
    /// ones where the two answers could come apart.
    #[test]
    fn edge_unmatched_opens_are_marked_in_one_backward_pass() {
        let marked = |literal: &str| {
            let chars: Vec<char> = literal.chars().collect();
            unmatched_opens(&chars)
        };

        assert_eq!(
            marked("{{{"),
            vec![true; 3],
            "no close brace reaches any of them, so every one is an ordinary \\
             character"
        );
        assert_eq!(
            marked("{}"),
            vec![false; 2],
            "and every open that closes is left alone"
        );
        assert_eq!(
            marked("{ { }"),
            vec![true, false, false, false, false],
            "the second open closes and the first does not — the case a scan \\
             restarted at every open is most likely to get wrong, and the one \\
             this literal exists for"
        );
        assert_eq!(
            marked("{ {}"),
            vec![true, false, false, false],
            "adding a second close brace cannot reach back further than the \\
             innermost open"
        );
        assert_eq!(
            marked("{ {} }"),
            vec![false; 6],
            "one more close brace and the outer open closes as well"
        );
        assert_eq!(
            marked("}{"),
            vec![false, true],
            "a close brace before the open closes nothing that follows it"
        );
        assert_eq!(
            marked("no braces here"),
            vec![false; 14],
            "a literal without braces has no opens to mark"
        );
    }

    /// The name a `catch` binds, read straight off the tree. `error` is a word
    /// to the lexer like any other, so the word after `catch` is the name it
    /// binds unless a second identifier follows it on the *same line* — the
    /// whole of `catch_keyword_ahead`, at the level it decides.
    fn catch_binder(source: &str) -> Option<String> {
        let tokens = Lexer::tokenize(source).expect("the source should lex");
        let program = parse(tokens).expect("the source should parse");
        for stmt in &program.statements {
            if let Statement::Try { catch_var, .. } = &stmt.statement {
                return catch_var.clone();
            }
        }
        None
    }

    #[test]
    fn test_a_catch_binds_the_word_after_it() {
        assert_eq!(
            catch_binder("try\nsay 1 / 0\ncatch\nsay 1\nend\n"),
            None,
            "a bare `catch` binds nothing"
        );
        assert_eq!(
            catch_binder("try\nsay 1 / 0\ncatch e\nsay e\nend\n"),
            Some("e".to_string()),
            "`catch e` binds the name after the keyword"
        );
        assert_eq!(
            catch_binder("try\nsay 1 / 0\ncatch error\nsay error\nend\n"),
            Some("error".to_string()),
            "`catch error` is a name spelled `error`, as every example writes it"
        );
    }

    #[test]
    fn test_catch_error_name_binds_the_name_after_the_keyword() {
        for binder in ["e", "problem", "_e", "error"] {
            let source = format!("try\nsay 1 / 0\ncatch error {binder}\nsay 1\nend\n");
            assert_eq!(
                catch_binder(&source),
                Some(binder.to_string()),
                "`catch error {binder}` binds `{binder}`"
            );
        }
    }

    /// The handler word is compared exactly. Folding case would silently rebind
    /// a program's own variables: `catch ERROR err` has to stay a `catch` that
    /// binds `ERROR`, with `err` left as the orphan it is.
    #[test]
    fn edge_the_handler_word_is_matched_exactly_and_not_by_case() {
        assert_eq!(
            catch_binder("try\nsay 1 / 0\ncatch ERROR err\nsay 1\nend\n"),
            Some("ERROR".to_string()),
            "`ERROR` is a name, not the handler word"
        );
        assert_eq!(
            catch_binder("try\nsay 1 / 0\ncatch Error err\nsay 1\nend\n"),
            Some("Error".to_string()),
            "only the exact word `error` is the handler word"
        );
    }

    /// The boundary the same-line rule draws: a second identifier on the *next*
    /// line is the body's first word, not a binder, however much it looks like
    /// one. A body that starts with a name under a bare `catch error` is still
    /// the body's.
    #[test]
    fn edge_a_second_identifier_on_the_next_line_is_the_body_not_a_binder() {
        assert_eq!(
            catch_binder("try\nsay 1 / 0\ncatch error\nn is 5\nsay n\nend\n"),
            Some("error".to_string()),
            "a body on the next line leaves `catch error` binding `error`"
        );
        assert_eq!(
            catch_binder("try\nsay 1 / 0\ncatch\nn is 5\nsay n\nend\n"),
            None,
            "a nameless catch with a body still binds nothing"
        );
    }

    #[test]
    fn multiple_assignment_parses_into_one_statement() {
        let tokens = Lexer::tokenize("set x, y to 1, 2").expect("the source should lex");
        let program = parse(tokens).expect("multiple assignment should parse");
        assert_eq!(program.statements.len(), 1);
        match &program.statements[0].statement {
            Statement::SetMultiple { names, values } => {
                assert_eq!(names, &["x".to_string(), "y".to_string()]);
                assert_eq!(values.len(), 2);
            }
            other => panic!("expected a multiple assignment, got {other:?}"),
        }
    }

    #[test]
    fn edge_multiple_assignment_arity_mismatch_is_a_parser_error() {
        let tokens = Lexer::tokenize("set x, y to 1").expect("the source should lex");
        match parse(tokens) {
            Err(Error::Parser(message, span)) => {
                assert!(message.contains("2 names but 1 values"));
                assert_eq!(
                    span,
                    Span::new(1, 6),
                    "the arity error should point at the comma that separates the names"
                );
            }
            other => panic!("expected a parser error, got {other:?}"),
        }
    }

    /// A repeated name is reported where it is written, not at the token after
    /// the whole statement.
    #[test]
    fn edge_a_duplicate_multiple_assignment_name_points_at_the_repeat() {
        let tokens = Lexer::tokenize("set x, x to 1, 2").expect("the source should lex");
        match parse(tokens) {
            Err(Error::Parser(message, span)) => {
                assert!(message.contains("declares 'x' more than once"));
                assert_eq!(
                    span,
                    Span::new(1, 8),
                    "the duplicate-name error should point at the repeated name"
                );
            }
            other => panic!("expected a parser error, got {other:?}"),
        }
    }

    #[test]
    fn edge_give_back_is_one_statement_but_a_newline_separates_two() {
        let program = parse(Lexer::tokenize("give back 5").expect("the source should lex"))
            .expect("the pair should parse");
        assert_eq!(
            program.statements.len(),
            1,
            "the two words are one statement"
        );
        assert!(
            matches!(
                &program.statements[0].statement,
                Statement::GiveBack(Some(_))
            ),
            "the value belongs to the `give back`, not to a following statement"
        );

        let program =
            parse(Lexer::tokenize("give back\ngive back 5").expect("the source should lex"))
                .expect("the two lines should parse");
        assert_eq!(
            program.statements.len(),
            2,
            "a newline keeps the two returns apart"
        );
        assert!(
            matches!(&program.statements[0].statement, Statement::GiveBack(None)),
            "the first line is a valueless return"
        );
        assert!(
            matches!(
                &program.statements[1].statement,
                Statement::GiveBack(Some(_))
            ),
            "the second line keeps its value"
        );

        // The boundary is between the two *words*, not only between two
        // statements: `give` on one line and `back 5` on the next are a
        // valueless return followed by a valued one. Without this case a
        // parser that merged `give` with a `back` on the following line would
        // still pass the paired test above, because the second `give back`
        // supplies a pair of its own.
        let program = parse(Lexer::tokenize("give\nback 5").expect("the source should lex"))
            .expect("the two lines should parse");
        assert_eq!(
            program.statements.len(),
            2,
            "a newline between `give` and `back` keeps them apart"
        );
        assert!(
            matches!(&program.statements[0].statement, Statement::GiveBack(None)),
            "`give` alone is a valueless return"
        );
        assert!(
            matches!(
                &program.statements[1].statement,
                Statement::GiveBack(Some(_))
            ),
            "`back 5` is a valued return of its own"
        );
    }

    /// The terse return reads its operand only from the line the `ret` is on.
    ///
    /// [`Parser::terse_ret_ahead`] makes that decision, and
    /// [`Parser::parse_terse_ret`] has to reach the same one. The lexer puts a
    /// `Newline` token between the lines, so a real file cannot show the
    /// difference; a token stream with the newlines removed leaves only the
    /// line numbers to say that `x` on the next line is a separate statement.
    /// A `ret` that read across that boundary swallowed the statement, and
    /// `ret` followed by `let x = 1` — the shape the terse formatter writes —
    /// lost the assignment to a return of the variable `let`.
    #[test]
    fn edge_terse_ret_reads_an_operand_only_from_its_own_line() {
        let stream = |tokens: Vec<Token>| {
            let mut parser = Parser::new(tokens);
            parser.parse().expect("the synthetic stream should parse")
        };

        let across_lines = stream(vec![
            Token::new(TokenKind::Identifier("ret".to_string()), 1, 1),
            Token::new(TokenKind::Identifier("x".to_string()), 2, 1),
            Token::new(TokenKind::Eof, 3, 1),
        ]);
        assert_eq!(
            across_lines.statements.len(),
            2,
            "a `ret` whose operand is on the next line is a bare return plus a \
             separate statement"
        );
        assert!(
            matches!(
                &across_lines.statements[0].statement,
                Statement::GiveBack(None)
            ),
            "`ret` on its own line returns nothing"
        );

        let same_line = stream(vec![
            Token::new(TokenKind::Identifier("ret".to_string()), 1, 1),
            Token::new(TokenKind::Number(5.0), 1, 5),
            Token::new(TokenKind::Eof, 2, 1),
        ]);
        assert_eq!(same_line.statements.len(), 1, "`ret 5` is one statement");
        assert!(
            matches!(
                &same_line.statements[0].statement,
                Statement::GiveBack(Some(_))
            ),
            "an operand on the `ret` line is the returned expression"
        );
    }

    #[test]
    fn edge_dotted_import_is_a_parser_error() {
        let tokens = Lexer::tokenize("import math.sqrt as s").expect("the source should lex");
        assert!(matches!(parse(tokens), Err(Error::Parser(_, _))));
    }
}
