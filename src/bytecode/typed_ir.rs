//! Gradual source annotations lowered to typed, unboxed SSA IR.
//!
//! The untyped [`crate::bytecode::ir`] lowering starts from verified bytecode
//! and keeps every operand boxed behind a runtime tag. An annotated function
//! already carries enough static type information to do better: this module
//! lowers its body directly from the checked AST into typed SSA values whose
//! numeric and boolean operations are unboxed (`int64` / `f64` / `bool`) and
//! whose operands are type-checked at lowering/verification time instead of
//! carrying a dynamic tag dispatch on every operation.
//!
//! Gradual typing is preserved. A function with no parameter or return
//! annotation is not part of [`TypedIrProgram::functions`] at all, so dynamic
//! programs are never touched. Inside an annotated function, an expression
//! whose type is still `anything` lowers to an explicit dynamic operation and
//! stays on the boxed fallback; a construct this first typed lowering does not
//! model (for example a `for each` loop or a `break`) is recorded in
//! [`TypedIrProgram::fallbacks`] so the interpreter/bytecode VM continues to
//! execute the function unchanged.
//!
//! The lowering is deterministic: annotations and locals are keyed by
//! `BTreeMap`, basic blocks and values are allocated in source order, and no
//! hash-map iteration can reach the emitted IR. Every returned function is
//! checked by [`verify_typed_function`] for SSA definition dominance, phi
//! predecessor coverage, operand types, and the absence of dynamic tag
//! dispatch on statically typed numeric/text/boolean paths.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::error::Span;
use crate::parser::{
    AnnotationTarget, BinaryOp, Expr, Program, Statement, Stmt, TypeExpr, UnaryOp,
};

/// The index of a basic block inside a [`TypedIrFunction`].
pub type BlockId = u32;

/// The index of an SSA value inside a [`TypedIrFunction`].
pub type ValueId = u32;

/// Maximum number of basic blocks a typed lowering may create for one function.
pub const MAX_TYPED_BLOCKS: usize = 1_024;

/// Maximum number of SSA values a typed lowering may create for one function.
pub const MAX_TYPED_VALUES: usize = 16_384;

/// `2^53`, the largest whole-number magnitude that fits exactly in an `f64`.
const MAX_EXACT_INT: f64 = 9_007_199_254_740_992.0;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// A static type in the typed SSA IR.
///
/// `Int` and `Float` are the unboxed representations the lowerer chooses for
/// numeric literals and arithmetic. `Number` is the declared Redblue `number`
/// annotation: an unboxed `f64` value that may be either whole or fractional.
/// `Anything` is the gradual unknown and forces a dynamic operation when it
/// reaches an operator that cannot see a concrete operand type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypedType {
    Int,
    Float,
    Number,
    Bool,
    Text,
    Nothing,
    List(Box<TypedType>),
    Record,
    Generic(String, Vec<TypedType>),
    Union(Vec<TypedType>),
    Anything,
}

impl TypedType {
    /// Converts a parsed type annotation into the IR's type vocabulary.
    pub fn from_annotation(ty: &TypeExpr) -> Self {
        match ty {
            TypeExpr::Number => TypedType::Number,
            TypeExpr::Text => TypedType::Text,
            TypeExpr::Boolean => TypedType::Bool,
            TypeExpr::Nothing => TypedType::Nothing,
            TypeExpr::Anything | TypeExpr::Parameter(_) => TypedType::Anything,
            TypeExpr::List(element) => {
                TypedType::List(Box::new(TypedType::from_annotation(element)))
            }
            TypeExpr::Generic(name, arguments) => TypedType::Generic(
                name.clone(),
                arguments.iter().map(TypedType::from_annotation).collect(),
            ),
            TypeExpr::Union(members) => {
                TypedType::Union(members.iter().map(TypedType::from_annotation).collect())
            }
        }
    }

    /// The human-readable spelling used in typed-IR diagnostics.
    pub fn describe(&self) -> String {
        match self {
            TypedType::Int => "int".to_string(),
            TypedType::Float => "float".to_string(),
            TypedType::Number => "number".to_string(),
            TypedType::Bool => "yes/no".to_string(),
            TypedType::Text => "text".to_string(),
            TypedType::Nothing => "nothing".to_string(),
            TypedType::List(element) => format!("list of {}", element.describe()),
            TypedType::Record => "record".to_string(),
            TypedType::Generic(name, arguments) => format!(
                "{} of {}",
                name,
                arguments
                    .iter()
                    .map(TypedType::describe)
                    .collect::<Vec<_>>()
                    .join(" and ")
            ),
            TypedType::Union(members) => members
                .iter()
                .map(TypedType::describe)
                .collect::<Vec<_>>()
                .join(" or "),
            TypedType::Anything => "anything".to_string(),
        }
    }

    /// Whether an actual value of `self` can flow to a slot declared `declared`.
    ///
    /// This follows the source language's gradual rule: `anything` converts in
    /// both directions, while concrete types stay distinct. `Int` and `Float`
    /// are implementation specializations of a Redblue number, so they may
    /// flow to `number` and to each other.
    pub fn admits(&self, declared: &TypedType) -> bool {
        if matches!(declared, TypedType::Anything) || matches!(self, TypedType::Anything) {
            return true;
        }
        if self == declared {
            return true;
        }
        match (self, declared) {
            (TypedType::Int, TypedType::Float | TypedType::Number)
            | (TypedType::Float | TypedType::Number, TypedType::Number | TypedType::Float) => true,
            (TypedType::Union(values), declared) => {
                values.iter().all(|value| value.admits(declared))
            }
            (value, TypedType::Union(declared)) => {
                declared.iter().any(|declared| value.admits(declared))
            }
            (TypedType::List(value), TypedType::List(declared)) => value.admits(declared),
            (
                TypedType::Generic(value_name, values),
                TypedType::Generic(declared_name, declared),
            ) => {
                value_name == declared_name
                    && values.len() == declared.len()
                    && values
                        .iter()
                        .zip(declared)
                        .all(|(value, declared)| value.admits(declared))
            }
            (TypedType::Generic(..), _) | (_, TypedType::Generic(..)) => false,
            _ => false,
        }
    }

    fn is_numeric(&self) -> bool {
        matches!(self, TypedType::Int | TypedType::Float | TypedType::Number)
    }

    fn is_f64_numeric(&self) -> bool {
        matches!(self, TypedType::Float | TypedType::Number)
    }

    fn is_dynamic(&self) -> bool {
        matches!(
            self,
            TypedType::Anything | TypedType::Union(_) | TypedType::Generic(..)
        )
    }

    /// The unboxed numeric type a literal of this magnitude can use.
    fn for_literal(value: f64) -> Self {
        if value.is_finite()
            && value.fract() == 0.0
            && value.abs() <= MAX_EXACT_INT
            && !(value == 0.0 && value.is_sign_negative())
        {
            TypedType::Int
        } else {
            TypedType::Float
        }
    }
}

/// A declared operation name shared by the typed and dynamic binary ops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedBinaryOp {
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

impl TypedBinaryOp {
    fn from_parser(op: &BinaryOp) -> Self {
        match op {
            BinaryOp::Add => TypedBinaryOp::Add,
            BinaryOp::Sub => TypedBinaryOp::Sub,
            BinaryOp::Mul => TypedBinaryOp::Mul,
            BinaryOp::Div => TypedBinaryOp::Div,
            BinaryOp::Mod => TypedBinaryOp::Mod,
            BinaryOp::Equal => TypedBinaryOp::Equal,
            BinaryOp::NotEqual => TypedBinaryOp::NotEqual,
            BinaryOp::Less => TypedBinaryOp::Less,
            BinaryOp::LessEqual => TypedBinaryOp::LessEqual,
            BinaryOp::Greater => TypedBinaryOp::Greater,
            BinaryOp::GreaterEqual => TypedBinaryOp::GreaterEqual,
            BinaryOp::And => TypedBinaryOp::And,
            BinaryOp::Or => TypedBinaryOp::Or,
            BinaryOp::In => TypedBinaryOp::In,
        }
    }

    fn is_arithmetic(self) -> bool {
        matches!(
            self,
            TypedBinaryOp::Add
                | TypedBinaryOp::Sub
                | TypedBinaryOp::Mul
                | TypedBinaryOp::Div
                | TypedBinaryOp::Mod
        )
    }

    fn is_comparison(self) -> bool {
        matches!(
            self,
            TypedBinaryOp::Equal
                | TypedBinaryOp::NotEqual
                | TypedBinaryOp::Less
                | TypedBinaryOp::LessEqual
                | TypedBinaryOp::Greater
                | TypedBinaryOp::GreaterEqual
        )
    }
}

/// A unary operation used by the dynamic fallback path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedUnaryOp {
    Neg,
    Not,
}

/// One result-producing or effecting typed SSA operation.
#[derive(Debug, Clone, PartialEq)]
pub enum TypedIrOp {
    ConstInt(i64),
    ConstFloat(f64),
    ConstBool(bool),
    ConstText(String),
    ConstNothing,
    Undefined,
    /// Reads parameter `index` of the current typed function.
    Parameter(u32),
    /// Reads a name that is not a typed local (a global or closure capture).
    LoadGlobal {
        name: String,
    },
    /// Writes a name that is not a typed local.
    StoreGlobal {
        name: String,
        value: ValueId,
    },
    /// Unboxed integer comparisons.
    IntBinary {
        op: TypedBinaryOp,
        left: ValueId,
        right: ValueId,
    },
    /// Checked unboxed integer arithmetic that widens to `f64` (`Float`) when
    /// the exact `i64` result would overflow, matching Redblue's `number`
    /// semantics instead of wrapping.
    IntCheckedBinary {
        op: TypedBinaryOp,
        left: ValueId,
        right: ValueId,
    },
    /// Unboxed `f64` arithmetic and comparisons for a declared `number`.
    NumberBinary {
        op: TypedBinaryOp,
        left: ValueId,
        right: ValueId,
    },
    /// Unboxed `f64` arithmetic and comparisons for a fractional literal path.
    FloatBinary {
        op: TypedBinaryOp,
        left: ValueId,
        right: ValueId,
    },
    /// Typed text concatenation and comparison.
    TextBinary {
        op: TypedBinaryOp,
        left: ValueId,
        right: ValueId,
    },
    /// Typed boolean logic and equality.
    BoolBinary {
        op: TypedBinaryOp,
        left: ValueId,
        right: ValueId,
    },
    /// Typed membership test of `item` in a statically typed `list`.
    ListContains {
        item: ValueId,
        list: ValueId,
    },
    /// Pure widening from an unboxed integer to an unboxed `f64` number.
    IntToNumber(ValueId),
    /// Pure widening from an unboxed integer to an unboxed `f64` float.
    IntToFloat(ValueId),
    /// Explicit boxing of a concrete value into the dynamic `anything`
    /// fallback representation.
    BoxValue(ValueId),
    NegInt(ValueId),
    NegNumber(ValueId),
    NegFloat(ValueId),
    NotBool(ValueId),
    TruthyInt(ValueId),
    TruthyNumber(ValueId),
    TruthyText(ValueId),
    TruthyList(ValueId),
    /// Dynamic truthiness for an `anything`/union/record/object value.
    TruthyDynamic(ValueId),
    /// A direct call to a function with a known typed signature.
    Call {
        name: String,
        args: Vec<ValueId>,
        param_types: Vec<TypedType>,
        return_type: TypedType,
    },
    /// Typed homogeneous list construction.
    MakeList {
        elements: Vec<ValueId>,
        element_type: TypedType,
    },
    /// Typed record construction.
    MakeRecord {
        fields: Vec<(String, ValueId)>,
    },
    /// Text interpolation over already-evaluated parts.
    InterpolateText {
        parts: Vec<ValueId>,
    },
    /// Writes an object property.
    SetProperty {
        object: String,
        property: String,
        value: ValueId,
    },
    Say(ValueId),
    Print(ValueId),
    /// A binary operation that must dispatch on runtime tags because at least
    /// one operand is still the gradual unknown.
    DynamicBinary {
        op: TypedBinaryOp,
        left: ValueId,
        right: ValueId,
    },
    DynamicUnary {
        op: TypedUnaryOp,
        operand: ValueId,
    },
    DynamicCall {
        name: String,
        args: Vec<ValueId>,
    },
    DynamicIndex {
        object: ValueId,
        index: ValueId,
    },
    DynamicProperty {
        object: ValueId,
        property: String,
    },
    DynamicMethodCall {
        receiver: ValueId,
        method: String,
        args: Vec<ValueId>,
    },
    DynamicList {
        elements: Vec<ValueId>,
    },
    DynamicRecord {
        fields: Vec<(String, ValueId)>,
    },
    DynamicExpect {
        actual: ValueId,
        expected: ValueId,
    },
    DynamicMightFail {
        inner: ValueId,
    },
    DynamicConstruct {
        kind: &'static str,
        inputs: Vec<ValueId>,
    },
}

impl TypedIrOp {
    /// Whether this operation dispatches on runtime tags.
    pub fn is_dynamic(&self) -> bool {
        matches!(
            self,
            TypedIrOp::DynamicBinary { .. }
                | TypedIrOp::DynamicUnary { .. }
                | TypedIrOp::DynamicCall { .. }
                | TypedIrOp::DynamicIndex { .. }
                | TypedIrOp::DynamicProperty { .. }
                | TypedIrOp::DynamicMethodCall { .. }
                | TypedIrOp::DynamicList { .. }
                | TypedIrOp::DynamicRecord { .. }
                | TypedIrOp::DynamicExpect { .. }
                | TypedIrOp::DynamicMightFail { .. }
                | TypedIrOp::DynamicConstruct { .. }
                | TypedIrOp::TruthyDynamic(_)
        )
    }

    /// Whether this operation works on an unboxed scalar representation.
    pub fn is_unboxed(&self) -> bool {
        matches!(
            self,
            TypedIrOp::ConstInt(_)
                | TypedIrOp::ConstFloat(_)
                | TypedIrOp::ConstBool(_)
                | TypedIrOp::IntBinary { .. }
                | TypedIrOp::IntCheckedBinary { .. }
                | TypedIrOp::NumberBinary { .. }
                | TypedIrOp::FloatBinary { .. }
                | TypedIrOp::BoolBinary { .. }
                | TypedIrOp::IntToNumber(_)
                | TypedIrOp::IntToFloat(_)
                | TypedIrOp::NegInt(_)
                | TypedIrOp::NegNumber(_)
                | TypedIrOp::NegFloat(_)
                | TypedIrOp::NotBool(_)
                | TypedIrOp::TruthyInt(_)
                | TypedIrOp::TruthyNumber(_)
        )
    }

    fn operand_ids(&self) -> Vec<ValueId> {
        match self {
            TypedIrOp::ConstInt(_)
            | TypedIrOp::ConstFloat(_)
            | TypedIrOp::ConstBool(_)
            | TypedIrOp::ConstText(_)
            | TypedIrOp::ConstNothing
            | TypedIrOp::Undefined
            | TypedIrOp::Parameter(_)
            | TypedIrOp::LoadGlobal { .. } => Vec::new(),
            TypedIrOp::StoreGlobal { value, .. } => vec![*value],
            TypedIrOp::IntBinary { left, right, .. }
            | TypedIrOp::IntCheckedBinary { left, right, .. }
            | TypedIrOp::NumberBinary { left, right, .. }
            | TypedIrOp::FloatBinary { left, right, .. }
            | TypedIrOp::TextBinary { left, right, .. }
            | TypedIrOp::BoolBinary { left, right, .. }
            | TypedIrOp::DynamicBinary { left, right, .. } => vec![*left, *right],
            TypedIrOp::ListContains { item, list } => vec![*item, *list],
            TypedIrOp::IntToNumber(value)
            | TypedIrOp::IntToFloat(value)
            | TypedIrOp::BoxValue(value)
            | TypedIrOp::NegInt(value)
            | TypedIrOp::NegNumber(value)
            | TypedIrOp::NegFloat(value)
            | TypedIrOp::NotBool(value)
            | TypedIrOp::TruthyInt(value)
            | TypedIrOp::TruthyNumber(value)
            | TypedIrOp::TruthyText(value)
            | TypedIrOp::TruthyList(value)
            | TypedIrOp::TruthyDynamic(value)
            | TypedIrOp::Say(value)
            | TypedIrOp::Print(value)
            | TypedIrOp::DynamicMightFail { inner: value } => vec![*value],
            TypedIrOp::DynamicUnary { operand, .. } => vec![*operand],
            TypedIrOp::Call { args, .. } | TypedIrOp::DynamicCall { args, .. } => args.clone(),
            TypedIrOp::MakeList { elements, .. } | TypedIrOp::DynamicList { elements } => {
                elements.clone()
            }
            TypedIrOp::MakeRecord { fields } | TypedIrOp::DynamicRecord { fields } => {
                fields.iter().map(|(_, value)| *value).collect()
            }
            TypedIrOp::InterpolateText { parts } => parts.clone(),
            TypedIrOp::SetProperty { value, .. } => vec![*value],
            TypedIrOp::DynamicIndex { object, index } => vec![*object, *index],
            TypedIrOp::DynamicProperty { object, .. } => vec![*object],
            TypedIrOp::DynamicMethodCall { receiver, args, .. } => {
                let mut values = vec![*receiver];
                values.extend(args);
                values
            }
            TypedIrOp::DynamicExpect { actual, expected } => vec![*actual, *expected],
            TypedIrOp::DynamicConstruct { inputs, .. } => inputs.clone(),
        }
    }
}

/// An SSA phi at the entry of a block with multiple predecessors.
#[derive(Debug, Clone, PartialEq)]
pub struct TypedPhi {
    pub result: ValueId,
    pub ty: TypedType,
    /// One incoming value per predecessor block, sorted by block id.
    pub inputs: Vec<(BlockId, ValueId)>,
}

/// One non-terminator typed SSA instruction.
#[derive(Debug, Clone, PartialEq)]
pub struct TypedInstruction {
    pub span: Span,
    pub result: Option<ValueId>,
    pub op: TypedIrOp,
}

/// How a typed basic block leaves.
#[derive(Debug, Clone, PartialEq)]
pub enum TypedTerminator {
    Jump(BlockId),
    Branch {
        condition: ValueId,
        if_true: BlockId,
        if_false: BlockId,
    },
    Return(Option<ValueId>),
    Unreachable,
}

/// One basic block in typed SSA form.
#[derive(Debug, Clone, PartialEq)]
pub struct TypedBlock {
    pub id: BlockId,
    pub phis: Vec<TypedPhi>,
    pub instructions: Vec<TypedInstruction>,
    pub terminator: TypedTerminator,
}

/// A declared typed function parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct TypedParam {
    pub name: String,
    pub ty: TypedType,
}

/// A verified typed SSA function.
#[derive(Debug, Clone, PartialEq)]
pub struct TypedIrFunction {
    pub name: String,
    pub params: Vec<TypedParam>,
    pub return_type: TypedType,
    pub blocks: Vec<TypedBlock>,
    /// The static type of every SSA value id.
    pub value_types: Vec<TypedType>,
}

impl TypedIrFunction {
    /// Number of SSA values allocated by this function.
    pub fn value_count(&self) -> u32 {
        self.value_types.len() as u32
    }

    /// Number of instructions and phis in this function.
    pub fn instruction_count(&self) -> usize {
        self.blocks
            .iter()
            .map(|block| block.phis.len() + block.instructions.len())
            .sum()
    }

    /// Number of operations that dispatch on runtime tags.
    pub fn dynamic_op_count(&self) -> usize {
        self.blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .filter(|instruction| instruction.op.is_dynamic())
            .count()
    }

    /// Number of operations that use the unboxed scalar representation.
    pub fn unboxed_op_count(&self) -> usize {
        self.blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .filter(|instruction| instruction.op.is_unboxed())
            .count()
    }
}

/// A function that could not be lowered because it uses a construct this
/// first typed lowering does not model. The dynamic engines remain unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedFunctionFallback {
    pub name: String,
    pub span: Span,
    pub reason: String,
}

/// The result of lowering every annotated function in a program.
#[derive(Debug, Clone, PartialEq)]
pub struct TypedIrProgram {
    pub functions: Vec<TypedIrFunction>,
    pub fallbacks: Vec<TypedFunctionFallback>,
}

/// Why a typed lowering could not produce verified IR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypedIrError {
    NotAnnotated {
        name: String,
        span: Span,
    },
    FunctionNotFound {
        name: String,
    },
    Unsupported {
        span: Span,
        feature: String,
    },
    UnknownVariable {
        span: Span,
        name: String,
    },
    ArityMismatch {
        span: Span,
        name: String,
        expected: usize,
        found: usize,
    },
    TypeMismatch {
        span: Span,
        expected: Box<TypedType>,
        found: Box<TypedType>,
        context: String,
    },
    LimitExceeded {
        span: Span,
        what: &'static str,
        limit: usize,
    },
    Verification(String),
}

impl fmt::Display for TypedIrError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TypedIrError::NotAnnotated { name, .. } => write!(
                formatter,
                "function '{name}' has no parameter or return annotation to lower statically"
            ),
            TypedIrError::FunctionNotFound { name } => {
                write!(formatter, "function '{name}' was not found")
            }
            TypedIrError::Unsupported { feature, .. } => {
                write!(formatter, "typed lowering does not model {feature}")
            }
            TypedIrError::UnknownVariable { name, .. } => {
                write!(formatter, "unknown variable '{name}'")
            }
            TypedIrError::ArityMismatch {
                name,
                expected,
                found,
                ..
            } => write!(
                formatter,
                "call to '{name}' expects {expected} argument(s), found {found}"
            ),
            TypedIrError::TypeMismatch {
                expected,
                found,
                context,
                ..
            } => write!(
                formatter,
                "{context}: expected {}, found {}",
                expected.describe(),
                found.describe()
            ),
            TypedIrError::LimitExceeded { what, limit, .. } => {
                write!(formatter, "typed IR {what} exceeds the limit of {limit}")
            }
            TypedIrError::Verification(message) => {
                write!(formatter, "typed IR verification failed: {message}")
            }
        }
    }
}

impl std::error::Error for TypedIrError {}

// ---------------------------------------------------------------------------
// Annotation and declaration index
// ---------------------------------------------------------------------------

fn stmt_key(span: Span) -> (usize, usize) {
    (span.line, span.column)
}

#[derive(Default)]
struct AnnotationIndex {
    params: BTreeMap<(usize, usize), BTreeMap<usize, TypedType>>,
    returns: BTreeMap<(usize, usize), TypedType>,
    bindings: BTreeMap<(usize, usize), TypedType>,
    constants: BTreeMap<(usize, usize), TypedType>,
}

impl AnnotationIndex {
    fn new(program: &Program) -> Self {
        let mut index = Self::default();
        for annotation in &program.annotations {
            let ty = TypedType::from_annotation(&annotation.ty);
            match annotation.target {
                AnnotationTarget::Binding { statement } => {
                    index.bindings.insert(stmt_key(statement), ty);
                }
                AnnotationTarget::Constant { statement } => {
                    index.constants.insert(stmt_key(statement), ty);
                }
                AnnotationTarget::Parameter {
                    statement,
                    index: position,
                } => {
                    index
                        .params
                        .entry(stmt_key(statement))
                        .or_default()
                        .insert(position, ty);
                }
                AnnotationTarget::Return { statement } => {
                    index.returns.insert(stmt_key(statement), ty);
                }
                AnnotationTarget::Field { .. } => {}
            }
        }
        index
    }
}

#[derive(Clone)]
struct FunctionSignature {
    params: Vec<TypedType>,
    returns: TypedType,
    declared: bool,
}

fn signature_for(index: &AnnotationIndex, span: Span, params: &[String]) -> FunctionSignature {
    let key = stmt_key(span);
    let annotated_params = index.params.get(&key);
    let mut typed_params = Vec::with_capacity(params.len());
    let mut any_annotation = false;
    for position in 0..params.len() {
        if let Some(ty) = annotated_params.and_then(|map| map.get(&position)) {
            typed_params.push(ty.clone());
            any_annotation = true;
        } else {
            typed_params.push(TypedType::Anything);
        }
    }
    let returns = if let Some(ty) = index.returns.get(&key) {
        any_annotation = true;
        ty.clone()
    } else {
        TypedType::Anything
    };
    FunctionSignature {
        params: typed_params,
        returns,
        declared: any_annotation,
    }
}

struct FunctionCandidate<'a> {
    name: String,
    span: Span,
    params: &'a [String],
    body: &'a [Stmt],
}

fn collect_candidates<'a>(
    statements: &'a [Stmt],
    object: Option<&str>,
    out: &mut Vec<FunctionCandidate<'a>>,
) {
    for stmt in statements {
        match &stmt.statement {
            Statement::Function {
                name, params, body, ..
            }
            | Statement::AsyncFunction {
                name, params, body, ..
            } => {
                let display = match object {
                    Some(object) => format!("{object}.{name}"),
                    None => name.clone(),
                };
                out.push(FunctionCandidate {
                    name: display,
                    span: stmt.span,
                    params,
                    body,
                });
                collect_candidates(body, None, out);
            }
            Statement::Method {
                name, params, body, ..
            } => {
                let display = match object {
                    Some(object) => format!("{object}.{name}"),
                    None => format!(".{name}"),
                };
                out.push(FunctionCandidate {
                    name: display,
                    span: stmt.span,
                    params,
                    body,
                });
                collect_candidates(body, None, out);
            }
            Statement::Module { body, .. } => collect_candidates(body, object, out),
            Statement::Object { name, body, .. } => collect_candidates(body, Some(name), out),
            Statement::If {
                then_branch,
                else_branch,
                ..
            } => {
                collect_candidates(then_branch, object, out);
                collect_candidates(else_branch, object, out);
            }
            Statement::Unless { body, .. }
            | Statement::ForEach { body, .. }
            | Statement::ParallelForEach { body, .. }
            | Statement::ForRange { body, .. }
            | Statement::Repeat { body, .. }
            | Statement::RepeatUntil { body, .. }
            | Statement::While { body, .. }
            | Statement::Using { body, .. } => collect_candidates(body, object, out),
            Statement::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                collect_candidates(body, object, out);
                collect_candidates(catch_body, object, out);
                collect_candidates(finally_body, object, out);
            }
            _ => {}
        }
    }
}

fn signature_map(
    candidates: &[FunctionCandidate<'_>],
    index: &AnnotationIndex,
) -> BTreeMap<String, FunctionSignature> {
    let mut map = BTreeMap::new();
    for candidate in candidates {
        map.insert(
            candidate.name.clone(),
            signature_for(index, candidate.span, candidate.params),
        );
    }
    map
}

/// Lowers every annotated function in `program` that the typed IR models.
///
/// A function declaration qualifies when at least one parameter or its return
/// type carries an explicit `: <type>` annotation. Functions without such an
/// annotation are deliberately omitted so dynamic programs keep their exact
/// existing engine path. An annotated function using a construct outside this
/// first lowering is reported in [`TypedIrProgram::fallbacks`] rather than
/// changing runtime behaviour; a concrete type contradiction is returned as a
/// [`TypedIrError`].
pub fn lower_typed_program(program: &Program) -> Result<TypedIrProgram, TypedIrError> {
    let index = AnnotationIndex::new(program);
    let candidates = {
        let mut candidates = Vec::new();
        collect_candidates(&program.statements, None, &mut candidates);
        candidates
    };
    let signatures = signature_map(&candidates, &index);
    let mut functions = Vec::new();
    let mut fallbacks = Vec::new();
    for candidate in &candidates {
        let signature = signature_for(&index, candidate.span, candidate.params);
        if !signature.declared {
            continue;
        }
        match lower_candidate(candidate, &signature, &index, &signatures) {
            Ok(function) => {
                verify_typed_function(&function)?;
                functions.push(function);
            }
            Err(TypedIrError::Unsupported { feature, span }) => {
                fallbacks.push(TypedFunctionFallback {
                    name: candidate.name.clone(),
                    span,
                    reason: feature,
                });
            }
            Err(error) => return Err(error),
        }
    }
    Ok(TypedIrProgram {
        functions,
        fallbacks,
    })
}

/// Lowers one named annotated function to verified typed SSA IR.
pub fn lower_typed_function(
    program: &Program,
    name: &str,
) -> Result<TypedIrFunction, TypedIrError> {
    let index = AnnotationIndex::new(program);
    let candidates = {
        let mut candidates = Vec::new();
        collect_candidates(&program.statements, None, &mut candidates);
        candidates
    };
    let candidate = candidates
        .iter()
        .find(|candidate| candidate.name == name)
        .ok_or_else(|| TypedIrError::FunctionNotFound {
            name: name.to_string(),
        })?;
    let signature = signature_for(&index, candidate.span, candidate.params);
    if !signature.declared {
        return Err(TypedIrError::NotAnnotated {
            name: candidate.name.clone(),
            span: candidate.span,
        });
    }
    let signatures = signature_map(&candidates, &index);
    let function = lower_candidate(candidate, &signature, &index, &signatures)?;
    verify_typed_function(&function)?;
    Ok(function)
}

fn lower_candidate(
    candidate: &FunctionCandidate<'_>,
    signature: &FunctionSignature,
    annotations: &AnnotationIndex,
    signatures: &BTreeMap<String, FunctionSignature>,
) -> Result<TypedIrFunction, TypedIrError> {
    let params: Vec<TypedParam> = candidate
        .params
        .iter()
        .zip(&signature.params)
        .map(|(name, ty)| TypedParam {
            name: name.clone(),
            ty: ty.clone(),
        })
        .collect();
    let mut lowerer = FunctionLowerer::new(
        candidate.name.clone(),
        params,
        signature.returns.clone(),
        annotations,
        signatures,
    );
    lowerer.lower_parameter_bindings(candidate.span)?;
    lowerer.lower_statements(candidate.body)?;
    lowerer.finish()
}

struct BlockBuilder {
    id: BlockId,
    phis: Vec<TypedPhi>,
    instructions: Vec<TypedInstruction>,
    terminator: Option<TypedTerminator>,
}

struct FunctionLowerer<'a> {
    name: String,
    params: Vec<TypedParam>,
    return_type: TypedType,
    annotations: &'a AnnotationIndex,
    signatures: &'a BTreeMap<String, FunctionSignature>,
    blocks: Vec<BlockBuilder>,
    current: BlockId,
    env: BTreeMap<String, ValueId>,
    declared: BTreeMap<String, TypedType>,
    value_types: Vec<TypedType>,
}

impl<'a> FunctionLowerer<'a> {
    fn new(
        name: String,
        params: Vec<TypedParam>,
        return_type: TypedType,
        annotations: &'a AnnotationIndex,
        signatures: &'a BTreeMap<String, FunctionSignature>,
    ) -> Self {
        Self {
            name,
            params,
            return_type,
            annotations,
            signatures,
            blocks: vec![BlockBuilder {
                id: 0,
                phis: Vec::new(),
                instructions: Vec::new(),
                terminator: None,
            }],
            current: 0,
            env: BTreeMap::new(),
            declared: BTreeMap::new(),
            value_types: Vec::new(),
        }
    }

    fn lower_parameter_bindings(&mut self, span: Span) -> Result<(), TypedIrError> {
        let params = self.params.clone();
        for (index, param) in params.iter().enumerate() {
            let value =
                self.emit_value(span, TypedIrOp::Parameter(index as u32), param.ty.clone())?;
            self.env.insert(param.name.clone(), value);
            if !matches!(param.ty, TypedType::Anything) {
                self.declared.insert(param.name.clone(), param.ty.clone());
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<TypedIrFunction, TypedIrError> {
        if self.blocks[self.current as usize].terminator.is_none() {
            self.set_terminator(self.current, TypedTerminator::Return(None))?;
        }
        let mut blocks = Vec::with_capacity(self.blocks.len());
        for block in self.blocks {
            let terminator = block.terminator.ok_or_else(|| {
                TypedIrError::Verification(format!("block {} has no terminator", block.id))
            })?;
            blocks.push(TypedBlock {
                id: block.id,
                phis: block.phis,
                instructions: block.instructions,
                terminator,
            });
        }
        Ok(TypedIrFunction {
            name: self.name,
            params: self.params,
            return_type: self.return_type,
            blocks,
            value_types: self.value_types,
        })
    }

    fn value_type(&self, id: ValueId) -> Result<TypedType, TypedIrError> {
        self.value_types
            .get(id as usize)
            .cloned()
            .ok_or_else(|| TypedIrError::Verification(format!("value {id} has no type")))
    }

    fn alloc_value(&mut self, span: Span, ty: TypedType) -> Result<ValueId, TypedIrError> {
        if self.value_types.len() >= MAX_TYPED_VALUES {
            return Err(TypedIrError::LimitExceeded {
                span,
                what: "SSA value count",
                limit: MAX_TYPED_VALUES,
            });
        }
        let id = self.value_types.len() as ValueId;
        self.value_types.push(ty);
        Ok(id)
    }

    fn new_block(&mut self, span: Span) -> Result<BlockId, TypedIrError> {
        if self.blocks.len() >= MAX_TYPED_BLOCKS {
            return Err(TypedIrError::LimitExceeded {
                span,
                what: "basic block count",
                limit: MAX_TYPED_BLOCKS,
            });
        }
        let id = self.blocks.len() as BlockId;
        self.blocks.push(BlockBuilder {
            id,
            phis: Vec::new(),
            instructions: Vec::new(),
            terminator: None,
        });
        Ok(id)
    }

    fn current_terminated(&self) -> bool {
        self.blocks[self.current as usize].terminator.is_some()
    }

    fn set_terminator(
        &mut self,
        block: BlockId,
        terminator: TypedTerminator,
    ) -> Result<(), TypedIrError> {
        let entry = self
            .blocks
            .get_mut(block as usize)
            .ok_or_else(|| TypedIrError::Verification(format!("unknown block {block}")))?;
        if entry.terminator.is_some() {
            return Err(TypedIrError::Verification(format!(
                "block {block} already has a terminator"
            )));
        }
        entry.terminator = Some(terminator);
        Ok(())
    }

    fn emit_value(
        &mut self,
        span: Span,
        op: TypedIrOp,
        ty: TypedType,
    ) -> Result<ValueId, TypedIrError> {
        let result = self.alloc_value(span, ty)?;
        self.emit_value_with_result(self.current, span, result, op)?;
        Ok(result)
    }

    fn emit_value_in_block(
        &mut self,
        block: BlockId,
        span: Span,
        op: TypedIrOp,
        ty: TypedType,
    ) -> Result<ValueId, TypedIrError> {
        let result = self.alloc_value(span, ty)?;
        self.emit_value_with_result(block, span, result, op)?;
        Ok(result)
    }

    fn emit_value_with_result(
        &mut self,
        block: BlockId,
        span: Span,
        result: ValueId,
        op: TypedIrOp,
    ) -> Result<(), TypedIrError> {
        let entry = self
            .blocks
            .get_mut(block as usize)
            .ok_or_else(|| TypedIrError::Verification(format!("unknown block {block}")))?;
        entry.instructions.push(TypedInstruction {
            span,
            result: Some(result),
            op,
        });
        Ok(())
    }

    fn emit_effect(&mut self, span: Span, op: TypedIrOp) -> Result<(), TypedIrError> {
        let entry = &mut self.blocks[self.current as usize];
        entry.instructions.push(TypedInstruction {
            span,
            result: None,
            op,
        });
        Ok(())
    }

    fn type_mismatch(
        &self,
        span: Span,
        expected: &TypedType,
        found: &TypedType,
        context: impl Into<String>,
    ) -> TypedIrError {
        TypedIrError::TypeMismatch {
            span,
            expected: Box::new(expected.clone()),
            found: Box::new(found.clone()),
            context: context.into(),
        }
    }
}

struct BranchReach {
    block: BlockId,
    env: BTreeMap<String, ValueId>,
}

impl<'a> FunctionLowerer<'a> {
    fn lower_statements(&mut self, statements: &[Stmt]) -> Result<(), TypedIrError> {
        for statement in statements {
            if self.current_terminated() {
                break;
            }
            self.lower_statement(statement)?;
        }
        Ok(())
    }

    fn lower_statement(&mut self, stmt: &Stmt) -> Result<(), TypedIrError> {
        let span = stmt.span;
        match &stmt.statement {
            Statement::Say(expr) => {
                let value = self.lower_expr(expr, span)?;
                self.emit_effect(span, TypedIrOp::Say(value))
            }
            Statement::Print(expr) => {
                let value = self.lower_expr(expr, span)?;
                self.emit_effect(span, TypedIrOp::Print(value))
            }
            Statement::Expr(expr) => {
                let _ = self.lower_expr(expr, span)?;
                Ok(())
            }
            Statement::Set { name, value } => {
                let annotation = self.annotations.bindings.get(&stmt_key(span)).cloned();
                self.bind_value(name, value, annotation, span)
            }
            Statement::Constant { name, value } => {
                let annotation = self.annotations.constants.get(&stmt_key(span)).cloned();
                self.bind_value(name, value, annotation, span)
            }
            Statement::SetMultiple { names, values } => {
                if names.len() != values.len() {
                    return Err(TypedIrError::ArityMismatch {
                        span,
                        name: "multiple assignment".to_string(),
                        expected: names.len(),
                        found: values.len(),
                    });
                }
                let mut lowered = Vec::with_capacity(names.len());
                for (name, value) in names.iter().zip(values) {
                    let expected = self.declared.get(name).cloned();
                    let value = self.lower_expr(value, span)?;
                    let value = if let Some(expected) = &expected {
                        self.coerce_value(value, expected, span, "binding")?
                    } else {
                        value
                    };
                    lowered.push((name.clone(), value));
                }
                for (name, value) in lowered {
                    self.env.insert(name, value);
                }
                Ok(())
            }
            Statement::SetProperty {
                object,
                property,
                value,
            } => {
                let value = self.lower_expr(value, span)?;
                self.emit_effect(
                    span,
                    TypedIrOp::SetProperty {
                        object: object.clone(),
                        property: property.clone(),
                        value,
                    },
                )
            }
            Statement::If {
                condition,
                then_branch,
                else_branch,
            } => self.lower_if(condition, then_branch, else_branch, span),
            Statement::Unless { condition, body } => self.lower_if(condition, &[], body, span),
            Statement::While { condition, body } => self.lower_while(condition, body, span),
            Statement::Return(value) | Statement::GiveBack(value) => {
                self.lower_return(value.as_ref(), span)
            }
            other => Err(TypedIrError::Unsupported {
                span,
                feature: describe_unsupported_statement(other),
            }),
        }
    }

    fn bind_value(
        &mut self,
        name: &str,
        value: &Expr,
        annotation: Option<TypedType>,
        span: Span,
    ) -> Result<(), TypedIrError> {
        let value = self.lower_expr(value, span)?;
        let expected = annotation
            .clone()
            .or_else(|| self.declared.get(name).cloned());
        let value = if let Some(expected) = expected {
            self.coerce_value(value, &expected, span, "binding")?
        } else {
            value
        };
        if let Some(ty) = annotation {
            self.declared.insert(name.to_string(), ty);
        }
        self.env.insert(name.to_string(), value);
        Ok(())
    }

    fn lower_return(&mut self, value: Option<&Expr>, span: Span) -> Result<(), TypedIrError> {
        let returned = match value {
            Some(expr) => {
                let value = self.lower_expr(expr, span)?;
                let expected = self.return_type.clone();
                let value = self.coerce_value(value, &expected, span, "return value")?;
                Some(value)
            }
            None => {
                if !TypedType::Nothing.admits(&self.return_type) {
                    return Err(self.type_mismatch(
                        span,
                        &self.return_type,
                        &TypedType::Nothing,
                        "return value",
                    ));
                }
                None
            }
        };
        self.set_terminator(self.current, TypedTerminator::Return(returned))
    }

    fn lower_if(
        &mut self,
        condition: &Expr,
        then_branch: &[Stmt],
        else_branch: &[Stmt],
        span: Span,
    ) -> Result<(), TypedIrError> {
        let condition = self.lower_expr(condition, span)?;
        let condition = self.ensure_bool(condition, span)?;
        let then_block = self.new_block(span)?;
        let else_block = self.new_block(span)?;
        self.set_terminator(
            self.current,
            TypedTerminator::Branch {
                condition,
                if_true: then_block,
                if_false: else_block,
            },
        )?;
        let entry_env = self.env.clone();

        self.current = then_block;
        self.env = entry_env.clone();
        self.lower_statements(then_branch)?;
        let then_reach = if self.current_terminated() {
            None
        } else {
            Some(BranchReach {
                block: self.current,
                env: self.env.clone(),
            })
        };

        self.current = else_block;
        self.env = entry_env;
        self.lower_statements(else_branch)?;
        let else_reach = if self.current_terminated() {
            None
        } else {
            Some(BranchReach {
                block: self.current,
                env: self.env.clone(),
            })
        };

        let mut reaching = Vec::new();
        if let Some(reach) = then_reach {
            reaching.push(reach);
        }
        if let Some(reach) = else_reach {
            reaching.push(reach);
        }
        if reaching.is_empty() {
            let dead = self.new_block(span)?;
            self.current = dead;
            return self.set_terminator(dead, TypedTerminator::Unreachable);
        }

        let join = self.new_block(span)?;
        for reach in &reaching {
            self.set_terminator(reach.block, TypedTerminator::Jump(join))?;
        }
        let merged = self.merge_env(&reaching, join, span)?;
        self.env = merged;
        self.current = join;
        Ok(())
    }

    fn merge_env(
        &mut self,
        reaching: &[BranchReach],
        join: BlockId,
        span: Span,
    ) -> Result<BTreeMap<String, ValueId>, TypedIrError> {
        if reaching.len() == 1 {
            return Ok(reaching[0].env.clone());
        }
        let mut keys = BTreeSet::new();
        for reach in reaching {
            keys.extend(reach.env.keys().cloned());
        }
        let mut merged = BTreeMap::new();
        for key in keys {
            let incoming: Vec<(BlockId, Option<ValueId>)> = reaching
                .iter()
                .map(|reach| (reach.block, reach.env.get(&key).copied()))
                .collect();
            if incoming
                .iter()
                .all(|(_, value)| value.is_some() && *value == incoming[0].1)
            {
                if let Some(value) = incoming[0].1 {
                    merged.insert(key, value);
                    continue;
                }
            }
            let mut typed_inputs = Vec::new();
            for (block, value) in incoming {
                match value {
                    Some(value) => {
                        let ty = self.value_type(value)?;
                        typed_inputs.push((block, value, ty));
                    }
                    None => {
                        let undefined = self.emit_value_in_block(
                            block,
                            span,
                            TypedIrOp::Undefined,
                            TypedType::Anything,
                        )?;
                        typed_inputs.push((block, undefined, TypedType::Anything));
                    }
                }
            }
            let types: Vec<TypedType> = typed_inputs.iter().map(|(_, _, ty)| ty.clone()).collect();
            let phi_type = unify_types(&types);
            let mut inputs = Vec::with_capacity(typed_inputs.len());
            for (block, value, _) in typed_inputs {
                let value =
                    self.coerce_value_in_block(block, value, &phi_type, span, "branch merge")?;
                inputs.push((block, value));
            }
            inputs.sort_by_key(|(block, _)| *block);
            let result = self.alloc_value(span, phi_type.clone())?;
            self.blocks[join as usize].phis.push(TypedPhi {
                result,
                ty: phi_type,
                inputs,
            });
            merged.insert(key, result);
        }
        Ok(merged)
    }

    fn lower_while(
        &mut self,
        condition: &Expr,
        body: &[Stmt],
        span: Span,
    ) -> Result<(), TypedIrError> {
        let entry_env = self.env.clone();
        let assigned = collect_assigned_names(body);
        let preheader = self.current;
        let header = self.new_block(span)?;
        let exit = self.new_block(span)?;
        self.set_terminator(preheader, TypedTerminator::Jump(header))?;
        self.current = header;

        let mut header_env = entry_env.clone();
        let mut phis = Vec::new();
        for name in assigned {
            let (initial, ty) = if let Some(&initial) = entry_env.get(&name) {
                let ty = self.value_type(initial)?;
                if ty == TypedType::Int {
                    // Checked integer arithmetic widens to `Float`; a loop
                    // variable that starts as an `Int` must accept that widened
                    // back-edge value, so its header phi is already `Float`.
                    let widened = self.coerce_value_in_block(
                        preheader,
                        initial,
                        &TypedType::Float,
                        span,
                        "loop entry",
                    )?;
                    (widened, TypedType::Float)
                } else {
                    (initial, ty)
                }
            } else {
                let undefined = self.emit_value_in_block(
                    preheader,
                    span,
                    TypedIrOp::Undefined,
                    TypedType::Anything,
                )?;
                (undefined, TypedType::Anything)
            };
            let result = self.alloc_value(span, ty.clone())?;
            self.blocks[header as usize].phis.push(TypedPhi {
                result,
                ty: ty.clone(),
                inputs: Vec::new(),
            });
            header_env.insert(name.clone(), result);
            phis.push((name, result, ty, initial));
        }
        self.env = header_env.clone();
        let condition = self.lower_expr(condition, span)?;
        let condition = self.ensure_bool(condition, span)?;
        let body_block = self.new_block(span)?;
        self.set_terminator(
            header,
            TypedTerminator::Branch {
                condition,
                if_true: body_block,
                if_false: exit,
            },
        )?;

        self.current = body_block;
        self.env = header_env.clone();
        self.lower_statements(body)?;
        let backedge = if self.current_terminated() {
            None
        } else {
            let block = self.current;
            self.set_terminator(block, TypedTerminator::Jump(header))?;
            Some((block, self.env.clone()))
        };

        for (name, result, ty, initial) in phis {
            let mut inputs = vec![(preheader, initial)];
            if let Some((back_block, back_env)) = &backedge {
                let value =
                    back_env
                        .get(&name)
                        .copied()
                        .ok_or_else(|| TypedIrError::Unsupported {
                            span,
                            feature: format!("loop variable '{name}' is unbound on the back edge"),
                        })?;
                let coerced = match self.coerce_value_in_block(
                    *back_block,
                    value,
                    &ty,
                    span,
                    "loop backedge",
                ) {
                    Ok(value) => value,
                    Err(
                        error @ (TypedIrError::TypeMismatch { .. }
                        | TypedIrError::Unsupported { .. }),
                    ) if !self.declared.contains_key(&name) => {
                        return Err(TypedIrError::Unsupported {
                            span,
                            feature: format!(
                                "loop variable '{name}' changes its static type ({error})"
                            ),
                        });
                    }
                    Err(error) => return Err(error),
                };
                inputs.push((*back_block, coerced));
            }
            inputs.sort_by_key(|(block, _)| *block);
            let phi = self.blocks[header as usize]
                .phis
                .iter_mut()
                .find(|phi| phi.result == result)
                .ok_or_else(|| {
                    TypedIrError::Verification(format!(
                        "missing header phi for loop value {result}"
                    ))
                })?;
            phi.inputs = inputs;
        }

        self.env = header_env;
        self.current = exit;
        Ok(())
    }

    fn ensure_bool(&mut self, value: ValueId, span: Span) -> Result<ValueId, TypedIrError> {
        let ty = self.value_type(value)?;
        match ty {
            TypedType::Bool => Ok(value),
            TypedType::Int => self.emit_value(span, TypedIrOp::TruthyInt(value), TypedType::Bool),
            TypedType::Float | TypedType::Number => {
                self.emit_value(span, TypedIrOp::TruthyNumber(value), TypedType::Bool)
            }
            TypedType::Text => self.emit_value(span, TypedIrOp::TruthyText(value), TypedType::Bool),
            TypedType::List(_) => {
                self.emit_value(span, TypedIrOp::TruthyList(value), TypedType::Bool)
            }
            TypedType::Nothing => {
                self.emit_value(span, TypedIrOp::ConstBool(false), TypedType::Bool)
            }
            _ => self.emit_value(span, TypedIrOp::TruthyDynamic(value), TypedType::Bool),
        }
    }

    fn coerce_value(
        &mut self,
        value: ValueId,
        expected: &TypedType,
        span: Span,
        context: &str,
    ) -> Result<ValueId, TypedIrError> {
        let actual = self.value_type(value)?;
        if actual == *expected {
            return Ok(value);
        }
        if actual == TypedType::Int {
            if *expected == TypedType::Number {
                return self.emit_value(span, TypedIrOp::IntToNumber(value), TypedType::Number);
            }
            if *expected == TypedType::Float {
                return self.emit_value(span, TypedIrOp::IntToFloat(value), TypedType::Float);
            }
        }
        if actual.is_f64_numeric() && expected.is_f64_numeric() {
            return Ok(value);
        }
        if *expected == TypedType::Anything {
            return self.emit_value(span, TypedIrOp::BoxValue(value), TypedType::Anything);
        }
        if actual.is_dynamic() || expected.is_dynamic() {
            return Err(TypedIrError::Unsupported {
                span,
                feature: format!(
                    "conversion from {} to {} ({context})",
                    actual.describe(),
                    expected.describe()
                ),
            });
        }
        Err(self.type_mismatch(span, expected, &actual, context))
    }

    fn coerce_value_in_block(
        &mut self,
        block: BlockId,
        value: ValueId,
        expected: &TypedType,
        span: Span,
        context: &str,
    ) -> Result<ValueId, TypedIrError> {
        let actual = self.value_type(value)?;
        if actual == *expected {
            return Ok(value);
        }
        if actual == TypedType::Int {
            if *expected == TypedType::Number {
                return self.emit_value_in_block(
                    block,
                    span,
                    TypedIrOp::IntToNumber(value),
                    TypedType::Number,
                );
            }
            if *expected == TypedType::Float {
                return self.emit_value_in_block(
                    block,
                    span,
                    TypedIrOp::IntToFloat(value),
                    TypedType::Float,
                );
            }
        }
        if actual.is_f64_numeric() && expected.is_f64_numeric() {
            return Ok(value);
        }
        if *expected == TypedType::Anything {
            return self.emit_value_in_block(
                block,
                span,
                TypedIrOp::BoxValue(value),
                TypedType::Anything,
            );
        }
        if actual.is_dynamic() || expected.is_dynamic() {
            return Err(TypedIrError::Unsupported {
                span,
                feature: format!(
                    "conversion from {} to {} ({context})",
                    actual.describe(),
                    expected.describe()
                ),
            });
        }
        Err(self.type_mismatch(span, expected, &actual, context))
    }
}

/// Whether two static types can describe runtime-equal values.
///
/// Redblue has a single runtime number type (`Value::Number(f64)`), so `Int`,
/// `Float` and `Number` are representation choices, not disjoint runtime
/// types. Equality must also stay dynamic when either side is gradual or when
/// nested list element types only differ by numeric representation.
fn runtime_equality_may_succeed(left: &TypedType, right: &TypedType) -> bool {
    if left == right {
        return true;
    }
    if left.is_dynamic() || right.is_dynamic() {
        return true;
    }
    if left.is_numeric() && right.is_numeric() {
        return true;
    }
    match (left, right) {
        (TypedType::List(left_element), TypedType::List(right_element)) => {
            runtime_equality_may_succeed(left_element, right_element)
        }
        _ => false,
    }
}

fn unify_types(types: &[TypedType]) -> TypedType {
    let Some(first) = types.first() else {
        return TypedType::Anything;
    };
    let mut current = first.clone();
    for ty in &types[1..] {
        if current == *ty {
            continue;
        }
        if matches!(current, TypedType::Anything) || matches!(ty, TypedType::Anything) {
            current = TypedType::Anything;
            continue;
        }
        if current.is_numeric() && ty.is_numeric() {
            current = if matches!(current, TypedType::Number) || matches!(ty, TypedType::Number) {
                TypedType::Number
            } else if matches!(current, TypedType::Float) || matches!(ty, TypedType::Float) {
                TypedType::Float
            } else {
                TypedType::Int
            };
        } else if current.admits(ty) {
            current = ty.clone();
        } else if ty.admits(&current) {
            // Keep the wider declared type.
        } else {
            current = TypedType::Anything;
        }
    }
    current
}

fn collect_assigned_names(statements: &[Stmt]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for statement in statements {
        match &statement.statement {
            Statement::Set { name, .. } | Statement::Constant { name, .. } => {
                names.insert(name.clone());
            }
            Statement::SetMultiple { names: bound, .. } => {
                names.extend(bound.iter().cloned());
            }
            Statement::If {
                then_branch,
                else_branch,
                ..
            } => {
                names.extend(collect_assigned_names(then_branch));
                names.extend(collect_assigned_names(else_branch));
            }
            Statement::Unless { body, .. }
            | Statement::ForEach { body, .. }
            | Statement::ParallelForEach { body, .. }
            | Statement::ForRange { body, .. }
            | Statement::Repeat { body, .. }
            | Statement::RepeatUntil { body, .. }
            | Statement::While { body, .. }
            | Statement::Using { body, .. } => {
                names.extend(collect_assigned_names(body));
            }
            Statement::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                names.extend(collect_assigned_names(body));
                names.extend(collect_assigned_names(catch_body));
                names.extend(collect_assigned_names(finally_body));
            }
            _ => {}
        }
    }
    names
}

impl<'a> FunctionLowerer<'a> {
    fn lower_expr(&mut self, expr: &Expr, span: Span) -> Result<ValueId, TypedIrError> {
        match expr {
            Expr::Number(number) => match TypedType::for_literal(*number) {
                TypedType::Int => {
                    self.emit_value(span, TypedIrOp::ConstInt(*number as i64), TypedType::Int)
                }
                _ => self.emit_value(span, TypedIrOp::ConstFloat(*number), TypedType::Float),
            },
            Expr::Text(text) => {
                self.emit_value(span, TypedIrOp::ConstText(text.clone()), TypedType::Text)
            }
            Expr::YesNo(flag) => {
                self.emit_value(span, TypedIrOp::ConstBool(*flag), TypedType::Bool)
            }
            Expr::Nothing => self.emit_value(span, TypedIrOp::ConstNothing, TypedType::Nothing),
            Expr::TypeApplication { base, .. } => self.lower_expr(base, span),
            Expr::Variable(name, _) => {
                if let Some(value) = self.env.get(name) {
                    Ok(*value)
                } else {
                    self.emit_value(
                        span,
                        TypedIrOp::LoadGlobal { name: name.clone() },
                        TypedType::Anything,
                    )
                }
            }
            Expr::Unary { op, expr } => {
                let operand = self.lower_expr(expr, span)?;
                self.lower_unary(op.clone(), operand, span)
            }
            Expr::Binary { op, left, right } => {
                let left = self.lower_expr(left, span)?;
                let right = self.lower_expr(right, span)?;
                self.lower_binary(op.clone(), left, right, span)
            }
            Expr::Call { name, args, .. } => {
                let mut lowered = Vec::with_capacity(args.len());
                for arg in args {
                    lowered.push(self.lower_expr(arg, span)?);
                }
                let signature = self.signatures.get(name).cloned();
                let Some(signature) = signature.filter(|signature| signature.declared) else {
                    return self.emit_value(
                        span,
                        TypedIrOp::DynamicCall {
                            name: name.clone(),
                            args: lowered,
                        },
                        TypedType::Anything,
                    );
                };
                if lowered.len() != signature.params.len() {
                    return Err(TypedIrError::ArityMismatch {
                        span,
                        name: name.clone(),
                        expected: signature.params.len(),
                        found: lowered.len(),
                    });
                }
                let mut coerced = Vec::with_capacity(lowered.len());
                for (index, (value, expected)) in
                    lowered.into_iter().zip(&signature.params).enumerate()
                {
                    coerced.push(self.coerce_value(
                        value,
                        expected,
                        span,
                        &format!("argument {} of '{name}'", index + 1),
                    )?);
                }
                let return_type = signature.returns.clone();
                self.emit_value(
                    span,
                    TypedIrOp::Call {
                        name: name.clone(),
                        args: coerced,
                        param_types: signature.params,
                        return_type: return_type.clone(),
                    },
                    return_type,
                )
            }
            Expr::Property { object, property } => {
                let object = self.lower_expr(object, span)?;
                self.emit_value(
                    span,
                    TypedIrOp::DynamicProperty {
                        object,
                        property: property.clone(),
                    },
                    TypedType::Anything,
                )
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
                ..
            } => {
                let receiver = self.lower_expr(receiver, span)?;
                let mut lowered = Vec::with_capacity(args.len());
                for arg in args {
                    lowered.push(self.lower_expr(arg, span)?);
                }
                self.emit_value(
                    span,
                    TypedIrOp::DynamicMethodCall {
                        receiver,
                        method: method.clone(),
                        args: lowered,
                    },
                    TypedType::Anything,
                )
            }
            Expr::Index { object, index } => {
                let object = self.lower_expr(object, span)?;
                let index = self.lower_expr(index, span)?;
                self.emit_value(
                    span,
                    TypedIrOp::DynamicIndex { object, index },
                    TypedType::Anything,
                )
            }
            Expr::InterpolatedText(parts) => {
                let mut lowered = Vec::with_capacity(parts.len());
                for part in parts {
                    lowered.push(self.lower_expr(part, span)?);
                }
                self.emit_value(
                    span,
                    TypedIrOp::InterpolateText { parts: lowered },
                    TypedType::Text,
                )
            }
            Expr::List(items) => {
                let mut elements = Vec::with_capacity(items.len());
                let mut types = Vec::with_capacity(items.len());
                for item in items {
                    let value = self.lower_expr(item, span)?;
                    types.push(self.value_type(value)?);
                    elements.push(value);
                }
                let element_type = unify_types(&types);
                let mut coerced = Vec::with_capacity(elements.len());
                for element in elements {
                    coerced.push(self.coerce_value(
                        element,
                        &element_type,
                        span,
                        "list element",
                    )?);
                }
                self.emit_value(
                    span,
                    TypedIrOp::MakeList {
                        elements: coerced,
                        element_type: element_type.clone(),
                    },
                    TypedType::List(Box::new(element_type)),
                )
            }
            Expr::Record(fields) => {
                let mut lowered = Vec::with_capacity(fields.len());
                for (name, value) in fields {
                    lowered.push((name.clone(), self.lower_expr(value, span)?));
                }
                self.emit_value(
                    span,
                    TypedIrOp::MakeRecord { fields: lowered },
                    TypedType::Record,
                )
            }
            Expr::FunctionLiteral { .. } => Err(TypedIrError::Unsupported {
                span,
                feature: "function literal".to_string(),
            }),
            Expr::Expect { actual, expected } => {
                let actual = self.lower_expr(actual, span)?;
                let expected = self.lower_expr(expected, span)?;
                self.emit_value(
                    span,
                    TypedIrOp::DynamicExpect { actual, expected },
                    TypedType::Bool,
                )
            }
            Expr::MightFail(inner) => {
                let inner = self.lower_expr(inner, span)?;
                self.emit_value(
                    span,
                    TypedIrOp::DynamicMightFail { inner },
                    TypedType::Anything,
                )
            }
            Expr::ChannelCreate { capacity } => {
                let mut inputs = Vec::new();
                if let Some(capacity) = capacity {
                    inputs.push(self.lower_expr(capacity, span)?);
                }
                self.emit_value(
                    span,
                    TypedIrOp::DynamicConstruct {
                        kind: "channel create",
                        inputs,
                    },
                    TypedType::Anything,
                )
            }
            Expr::ChannelReceive { channel } => {
                let channel = self.lower_expr(channel, span)?;
                self.emit_value(
                    span,
                    TypedIrOp::DynamicConstruct {
                        kind: "channel receive",
                        inputs: vec![channel],
                    },
                    TypedType::Anything,
                )
            }
            Expr::Spawn { call, .. } => {
                let call = self.lower_expr(call, span)?;
                self.emit_value(
                    span,
                    TypedIrOp::DynamicConstruct {
                        kind: "spawn",
                        inputs: vec![call],
                    },
                    TypedType::Anything,
                )
            }
            Expr::Await { task } => {
                let task = self.lower_expr(task, span)?;
                self.emit_value(
                    span,
                    TypedIrOp::DynamicConstruct {
                        kind: "await",
                        inputs: vec![task],
                    },
                    TypedType::Anything,
                )
            }
        }
    }

    fn lower_unary(
        &mut self,
        op: UnaryOp,
        operand: ValueId,
        span: Span,
    ) -> Result<ValueId, TypedIrError> {
        let ty = self.value_type(operand)?;
        match op {
            UnaryOp::Neg => match ty {
                TypedType::Int => self.emit_value(span, TypedIrOp::NegInt(operand), TypedType::Int),
                TypedType::Float => {
                    self.emit_value(span, TypedIrOp::NegFloat(operand), TypedType::Float)
                }
                TypedType::Number => {
                    self.emit_value(span, TypedIrOp::NegNumber(operand), TypedType::Number)
                }
                TypedType::Anything
                | TypedType::Union(_)
                | TypedType::Generic(..)
                | TypedType::Record => self.emit_value(
                    span,
                    TypedIrOp::DynamicUnary {
                        op: TypedUnaryOp::Neg,
                        operand,
                    },
                    TypedType::Anything,
                ),
                other => {
                    Err(self.type_mismatch(span, &TypedType::Number, &other, "unary negation"))
                }
            },
            UnaryOp::Not => match ty {
                TypedType::Bool => {
                    self.emit_value(span, TypedIrOp::NotBool(operand), TypedType::Bool)
                }
                TypedType::Int
                | TypedType::Float
                | TypedType::Number
                | TypedType::Text
                | TypedType::List(_)
                | TypedType::Nothing => {
                    let truthy = self.ensure_bool(operand, span)?;
                    self.emit_value(span, TypedIrOp::NotBool(truthy), TypedType::Bool)
                }
                _ => self.emit_value(
                    span,
                    TypedIrOp::DynamicUnary {
                        op: TypedUnaryOp::Not,
                        operand,
                    },
                    TypedType::Bool,
                ),
            },
        }
    }

    fn lower_binary(
        &mut self,
        op: BinaryOp,
        left: ValueId,
        right: ValueId,
        span: Span,
    ) -> Result<ValueId, TypedIrError> {
        let op = TypedBinaryOp::from_parser(&op);
        let left_ty = self.value_type(left)?;
        let right_ty = self.value_type(right)?;
        if left_ty.is_dynamic() || right_ty.is_dynamic() {
            let result_type = if op.is_arithmetic() {
                TypedType::Anything
            } else {
                TypedType::Bool
            };
            return self.emit_value(
                span,
                TypedIrOp::DynamicBinary { op, left, right },
                result_type,
            );
        }

        match op {
            TypedBinaryOp::Add => {
                if left_ty == TypedType::Text && right_ty == TypedType::Text {
                    return self.emit_value(
                        span,
                        TypedIrOp::TextBinary { op, left, right },
                        TypedType::Text,
                    );
                }
                self.lower_numeric_binary(op, left, right, &left_ty, &right_ty, span)
            }
            TypedBinaryOp::Sub | TypedBinaryOp::Mul | TypedBinaryOp::Div | TypedBinaryOp::Mod => {
                self.lower_numeric_binary(op, left, right, &left_ty, &right_ty, span)
            }
            TypedBinaryOp::Equal | TypedBinaryOp::NotEqual => {
                if left_ty.is_numeric() && right_ty.is_numeric() {
                    self.lower_numeric_binary(op, left, right, &left_ty, &right_ty, span)
                } else if left_ty == TypedType::Text && right_ty == TypedType::Text {
                    self.emit_value(
                        span,
                        TypedIrOp::TextBinary { op, left, right },
                        TypedType::Bool,
                    )
                } else if left_ty == TypedType::Bool && right_ty == TypedType::Bool {
                    self.emit_value(
                        span,
                        TypedIrOp::BoolBinary { op, left, right },
                        TypedType::Bool,
                    )
                } else if left_ty == TypedType::Nothing && right_ty == TypedType::Nothing {
                    self.emit_value(
                        span,
                        TypedIrOp::ConstBool(op == TypedBinaryOp::Equal),
                        TypedType::Bool,
                    )
                } else if matches!(left_ty, TypedType::List(_) | TypedType::Record)
                    && runtime_equality_may_succeed(&left_ty, &right_ty)
                {
                    self.emit_value(
                        span,
                        TypedIrOp::DynamicBinary { op, left, right },
                        TypedType::Bool,
                    )
                } else {
                    // Distinct concrete types are never equal in Redblue, so
                    // the runtime equality answer is a static constant.
                    self.emit_value(
                        span,
                        TypedIrOp::ConstBool(op == TypedBinaryOp::NotEqual),
                        TypedType::Bool,
                    )
                }
            }
            TypedBinaryOp::Less
            | TypedBinaryOp::LessEqual
            | TypedBinaryOp::Greater
            | TypedBinaryOp::GreaterEqual => {
                if left_ty.is_numeric() && right_ty.is_numeric() {
                    self.lower_numeric_binary(op, left, right, &left_ty, &right_ty, span)
                } else if left_ty == TypedType::Text && right_ty == TypedType::Text {
                    self.emit_value(
                        span,
                        TypedIrOp::TextBinary { op, left, right },
                        TypedType::Bool,
                    )
                } else {
                    Err(self.type_mismatch(span, &left_ty, &right_ty, "ordering comparison"))
                }
            }
            TypedBinaryOp::And | TypedBinaryOp::Or => {
                // Redblue evaluates both operands of `and`/`or`; the dynamic
                // interpreter and bytecode VM have no short-circuit form, so
                // lowering both operands first matches source semantics.
                let left = self.ensure_bool(left, span)?;
                let right = self.ensure_bool(right, span)?;
                self.emit_value(
                    span,
                    TypedIrOp::BoolBinary { op, left, right },
                    TypedType::Bool,
                )
            }
            TypedBinaryOp::In => {
                let TypedType::List(element_type) = right_ty.clone() else {
                    return Err(self.type_mismatch(
                        span,
                        &TypedType::List(Box::new(TypedType::Anything)),
                        &right_ty,
                        "membership test",
                    ));
                };
                if left_ty.is_numeric()
                    && element_type.is_numeric()
                    && !unboxed_compatible(&left_ty, &element_type)
                {
                    let item = self.coerce_value(
                        left,
                        &TypedType::Anything,
                        span,
                        "membership test item",
                    )?;
                    let list = self.coerce_value(
                        right,
                        &TypedType::Anything,
                        span,
                        "membership test list",
                    )?;
                    return self.emit_value(
                        span,
                        TypedIrOp::DynamicBinary {
                            op,
                            left: item,
                            right: list,
                        },
                        TypedType::Bool,
                    );
                }
                let item = self.coerce_value(left, &element_type, span, "membership test item")?;
                self.emit_value(
                    span,
                    TypedIrOp::ListContains { item, list: right },
                    TypedType::Bool,
                )
            }
        }
    }

    fn lower_numeric_binary(
        &mut self,
        op: TypedBinaryOp,
        left: ValueId,
        right: ValueId,
        left_ty: &TypedType,
        right_ty: &TypedType,
        span: Span,
    ) -> Result<ValueId, TypedIrError> {
        if !left_ty.is_numeric() || !right_ty.is_numeric() {
            let found = if !left_ty.is_numeric() {
                left_ty
            } else {
                right_ty
            };
            return Err(self.type_mismatch(span, &TypedType::Number, found, "numeric operation"));
        }
        if *left_ty == TypedType::Int && *right_ty == TypedType::Int && op.is_comparison() {
            return self.emit_value(
                span,
                TypedIrOp::IntBinary { op, left, right },
                TypedType::Bool,
            );
        }
        if *left_ty == TypedType::Int
            && *right_ty == TypedType::Int
            && matches!(
                op,
                TypedBinaryOp::Add | TypedBinaryOp::Sub | TypedBinaryOp::Mul
            )
        {
            // Integer arithmetic is checked and widens to f64 on overflow; the
            // result can therefore be fractional/inexact at the boundary.
            return self.emit_value(
                span,
                TypedIrOp::IntCheckedBinary { op, left, right },
                TypedType::Float,
            );
        }
        let target =
            if matches!(left_ty, TypedType::Number) || matches!(right_ty, TypedType::Number) {
                TypedType::Number
            } else {
                TypedType::Float
            };
        let left = self.coerce_numeric_f64(left, left_ty, &target, span)?;
        let right = self.coerce_numeric_f64(right, right_ty, &target, span)?;
        let result_type = if op.is_comparison() {
            TypedType::Bool
        } else {
            target.clone()
        };
        let op_variant = if target == TypedType::Number {
            TypedIrOp::NumberBinary { op, left, right }
        } else {
            TypedIrOp::FloatBinary { op, left, right }
        };
        self.emit_value(span, op_variant, result_type)
    }

    fn coerce_numeric_f64(
        &mut self,
        value: ValueId,
        actual: &TypedType,
        target: &TypedType,
        span: Span,
    ) -> Result<ValueId, TypedIrError> {
        if *actual == TypedType::Int {
            let op = if *target == TypedType::Number {
                TypedIrOp::IntToNumber(value)
            } else {
                TypedIrOp::IntToFloat(value)
            };
            self.emit_value(span, op, target.clone())
        } else if actual.is_f64_numeric() {
            Ok(value)
        } else {
            Err(self.type_mismatch(span, target, actual, "numeric conversion"))
        }
    }
}

#[derive(Clone, Copy)]
enum DefSite {
    Phi(BlockId),
    Instruction(BlockId, usize),
}

impl DefSite {
    fn block(self) -> BlockId {
        match self {
            DefSite::Phi(block) | DefSite::Instruction(block, _) => block,
        }
    }
}

fn verify_fail<T>(message: impl Into<String>) -> Result<T, TypedIrError> {
    Err(TypedIrError::Verification(message.into()))
}

fn verify_value_type(function: &TypedIrFunction, id: ValueId) -> Result<TypedType, TypedIrError> {
    function
        .value_types
        .get(id as usize)
        .cloned()
        .ok_or_else(|| TypedIrError::Verification(format!("value {id} is out of range")))
}

fn require_result_type(
    function: &TypedIrFunction,
    instruction: &TypedInstruction,
    expected: &TypedType,
    context: &str,
) -> Result<(), TypedIrError> {
    let Some(result) = instruction.result else {
        return verify_fail(format!("{context} must produce a result"));
    };
    let stored = verify_value_type(function, result)?;
    if stored != *expected {
        return verify_fail(format!(
            "{context} produces {}, but its result is typed {}",
            expected.describe(),
            stored.describe()
        ));
    }
    Ok(())
}

fn require_effect_only(instruction: &TypedInstruction, context: &str) -> Result<(), TypedIrError> {
    if let Some(result) = instruction.result {
        return verify_fail(format!("{context} must not define value {result}"));
    }
    Ok(())
}

fn require_operand_type(
    function: &TypedIrFunction,
    id: ValueId,
    expected: &TypedType,
    context: &str,
) -> Result<(), TypedIrError> {
    let actual = verify_value_type(function, id)?;
    if actual != *expected {
        return verify_fail(format!(
            "{context} expects {}, but value {id} is {}",
            expected.describe(),
            actual.describe()
        ));
    }
    Ok(())
}

fn unboxed_compatible(actual: &TypedType, expected: &TypedType) -> bool {
    actual == expected || (actual.is_f64_numeric() && expected.is_f64_numeric())
}

fn require_operand_compatible(
    function: &TypedIrFunction,
    id: ValueId,
    expected: &TypedType,
    context: &str,
) -> Result<(), TypedIrError> {
    let actual = verify_value_type(function, id)?;
    if !unboxed_compatible(&actual, expected) {
        return verify_fail(format!(
            "{context} expects {}, but value {id} is {}",
            expected.describe(),
            actual.describe()
        ));
    }
    Ok(())
}

/// Verifies one typed SSA function.
///
/// The checker enforces unique SSA definitions, every use dominated by its
/// definition, phi coverage of every predecessor, exact operand types for
/// unboxed operations, return/assignment compatibility, and that a
/// `Dynamic*` operation is not standing in for an operation whose operands are
/// already statically typed scalars.
pub fn verify_typed_function(function: &TypedIrFunction) -> Result<(), TypedIrError> {
    if function.blocks.is_empty() {
        return verify_fail("a typed function must have at least one block");
    }
    if function.blocks.len() > MAX_TYPED_BLOCKS {
        return verify_fail(format!(
            "typed function has {} blocks, above the limit of {MAX_TYPED_BLOCKS}",
            function.blocks.len()
        ));
    }
    if function.value_types.len() > MAX_TYPED_VALUES {
        return verify_fail(format!(
            "typed function has {} values, above the limit of {MAX_TYPED_VALUES}",
            function.value_types.len()
        ));
    }
    let block_count = function.blocks.len();
    for (index, block) in function.blocks.iter().enumerate() {
        if block.id != index as BlockId {
            return verify_fail(format!(
                "block at position {index} has id {}, expected {index}",
                block.id
            ));
        }
    }

    let value_count = function.value_types.len();
    let mut defs: Vec<Option<DefSite>> = vec![None; value_count];
    for block in &function.blocks {
        for phi in &block.phis {
            let Some(slot) = defs.get_mut(phi.result as usize) else {
                return verify_fail(format!("phi result {} is out of range", phi.result));
            };
            if slot.is_some() {
                return verify_fail(format!("value {} is defined more than once", phi.result));
            }
            if function.value_types[phi.result as usize] != phi.ty {
                return verify_fail(format!(
                    "phi value {} is stored as {}, but its phi says {}",
                    phi.result,
                    function.value_types[phi.result as usize].describe(),
                    phi.ty.describe()
                ));
            }
            *slot = Some(DefSite::Phi(block.id));
        }
        for (index, instruction) in block.instructions.iter().enumerate() {
            if let Some(result) = instruction.result {
                let Some(slot) = defs.get_mut(result as usize) else {
                    return verify_fail(format!(
                        "instruction result {result} in block {} is out of range",
                        block.id
                    ));
                };
                if slot.is_some() {
                    return verify_fail(format!("value {result} is defined more than once"));
                }
                *slot = Some(DefSite::Instruction(block.id, index));
            }
        }
    }
    if let Some(missing) = defs.iter().position(Option::is_none) {
        return verify_fail(format!(
            "value {missing} has no defining instruction or phi"
        ));
    }

    for block in &function.blocks {
        for instruction in &block.instructions {
            for operand in instruction.op.operand_ids() {
                if operand as usize >= value_count {
                    return verify_fail(format!(
                        "instruction in block {} uses out-of-range value {operand}",
                        block.id
                    ));
                }
            }
            verify_instruction(function, instruction)?;
        }
    }

    let mut predecessors: Vec<BTreeSet<BlockId>> = vec![BTreeSet::new(); block_count];
    let mut successors: Vec<Vec<BlockId>> = vec![Vec::new(); block_count];
    for block in &function.blocks {
        match &block.terminator {
            TypedTerminator::Jump(target) => {
                if *target as usize >= block_count {
                    return verify_fail(format!(
                        "block {} jumps to out-of-range block {target}",
                        block.id
                    ));
                }
                predecessors[*target as usize].insert(block.id);
                successors[block.id as usize].push(*target);
            }
            TypedTerminator::Branch {
                condition,
                if_true,
                if_false,
            } => {
                require_operand_type(function, *condition, &TypedType::Bool, "branch condition")?;
                for target in [*if_true, *if_false] {
                    if target as usize >= block_count {
                        return verify_fail(format!(
                            "block {} branches to out-of-range block {target}",
                            block.id
                        ));
                    }
                    predecessors[target as usize].insert(block.id);
                    successors[block.id as usize].push(target);
                }
            }
            TypedTerminator::Return(Some(value)) => {
                require_operand_compatible(
                    function,
                    *value,
                    &function.return_type,
                    "return value",
                )?;
            }
            TypedTerminator::Return(None) => {
                if !TypedType::Nothing.admits(&function.return_type) {
                    return verify_fail(format!(
                        "block {} returns no value, but the function returns {}",
                        block.id,
                        function.return_type.describe()
                    ));
                }
            }
            TypedTerminator::Unreachable => {}
        }
    }

    for block in &function.blocks {
        let expected_predecessors: Vec<BlockId> =
            predecessors[block.id as usize].iter().copied().collect();
        for phi in &block.phis {
            let input_blocks: Vec<BlockId> =
                phi.inputs.iter().map(|(block_id, _)| *block_id).collect();
            if input_blocks != expected_predecessors {
                return verify_fail(format!(
                    "phi value {} has predecessors {:?}, expected {:?}",
                    phi.result, input_blocks, expected_predecessors
                ));
            }
            for (_, incoming) in &phi.inputs {
                let incoming_type = verify_value_type(function, *incoming)?;
                if !unboxed_compatible(&incoming_type, &phi.ty) {
                    return verify_fail(format!(
                        "phi value {} is {}, but incoming value {incoming} is {}",
                        phi.result,
                        phi.ty.describe(),
                        incoming_type.describe()
                    ));
                }
            }
        }
    }

    let mut reachable = vec![false; block_count];
    let mut pending = vec![0 as BlockId];
    while let Some(block) = pending.pop() {
        if reachable[block as usize] {
            continue;
        }
        reachable[block as usize] = true;
        for &next in &successors[block as usize] {
            if !reachable[next as usize] {
                pending.push(next);
            }
        }
    }

    let reachable_blocks: Vec<BlockId> = (0..block_count as BlockId)
        .filter(|block| reachable[*block as usize])
        .collect();
    let mut dominators: Vec<BTreeSet<BlockId>> = vec![BTreeSet::new(); block_count];
    for &block in &reachable_blocks {
        if block == 0 {
            dominators[block as usize].insert(0);
        } else {
            dominators[block as usize].extend(reachable_blocks.iter().copied());
        }
    }
    loop {
        let mut changed = false;
        for &block in &reachable_blocks {
            if block == 0 {
                continue;
            }
            let reachable_predecessors: Vec<BlockId> = predecessors[block as usize]
                .iter()
                .copied()
                .filter(|pred| reachable[*pred as usize])
                .collect();
            let Some((first, rest)) = reachable_predecessors.split_first() else {
                return verify_fail(format!(
                    "reachable block {block} has no reachable predecessor"
                ));
            };
            let mut next = dominators[*first as usize].clone();
            for pred in rest {
                next.retain(|candidate| dominators[*pred as usize].contains(candidate));
            }
            next.insert(block);
            if next != dominators[block as usize] {
                dominators[block as usize] = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let check_use = |value: ValueId,
                     use_block: BlockId,
                     use_index: Option<usize>,
                     at_end: bool|
     -> Result<(), TypedIrError> {
        let Some(Some(def)) = defs.get(value as usize) else {
            return verify_fail(format!("value {value} is used without a definition"));
        };
        if !reachable[use_block as usize] {
            return Ok(());
        }
        let def_block = def.block();
        if def_block == use_block {
            return match def {
                DefSite::Phi(_) => Ok(()),
                DefSite::Instruction(_, def_index) => match use_index {
                    Some(use_index) if *def_index >= use_index => verify_fail(format!(
                        "value {value} is used before its definition in block {use_block}"
                    )),
                    Some(_) => Ok(()),
                    None if at_end => Ok(()),
                    None => verify_fail(format!(
                        "value {value} is not available at the end of block {use_block}"
                    )),
                },
            };
        }
        if dominators[use_block as usize].contains(&def_block) {
            Ok(())
        } else {
            verify_fail(format!(
                "definition of value {value} in block {def_block} does not dominate use in \
                 block {use_block}"
            ))
        }
    };

    for block in &function.blocks {
        for (index, instruction) in block.instructions.iter().enumerate() {
            for operand in instruction.op.operand_ids() {
                check_use(operand, block.id, Some(index), false)?;
            }
        }
        match &block.terminator {
            TypedTerminator::Branch { condition, .. } => {
                check_use(*condition, block.id, None, true)?;
            }
            TypedTerminator::Return(Some(value)) => {
                check_use(*value, block.id, None, true)?;
            }
            TypedTerminator::Jump(_)
            | TypedTerminator::Return(None)
            | TypedTerminator::Unreachable => {}
        }
    }
    for block in &function.blocks {
        for phi in &block.phis {
            for (predecessor, incoming) in &phi.inputs {
                let Some(Some(def)) = defs.get(*incoming as usize) else {
                    return verify_fail(format!(
                        "phi value {} uses undefined value {incoming}",
                        phi.result
                    ));
                };
                if reachable[*predecessor as usize]
                    && !dominators[*predecessor as usize].contains(&def.block())
                {
                    return verify_fail(format!(
                        "definition of value {incoming} does not dominate phi predecessor \
                         block {predecessor}"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn verify_instruction(
    function: &TypedIrFunction,
    instruction: &TypedInstruction,
) -> Result<(), TypedIrError> {
    match &instruction.op {
        TypedIrOp::ConstInt(_) => {
            require_result_type(function, instruction, &TypedType::Int, "ConstInt")
        }
        TypedIrOp::ConstFloat(_) => {
            require_result_type(function, instruction, &TypedType::Float, "ConstFloat")
        }
        TypedIrOp::ConstBool(_) => {
            require_result_type(function, instruction, &TypedType::Bool, "ConstBool")
        }
        TypedIrOp::ConstText(_) => {
            require_result_type(function, instruction, &TypedType::Text, "ConstText")
        }
        TypedIrOp::ConstNothing => {
            require_result_type(function, instruction, &TypedType::Nothing, "ConstNothing")
        }
        TypedIrOp::Undefined => {
            require_result_type(function, instruction, &TypedType::Anything, "Undefined")
        }
        TypedIrOp::Parameter(index) => {
            let Some(param) = function.params.get(*index as usize) else {
                return verify_fail(format!("Parameter({index}) is out of range"));
            };
            require_result_type(function, instruction, &param.ty, "Parameter")
        }
        TypedIrOp::LoadGlobal { .. } => {
            require_result_type(function, instruction, &TypedType::Anything, "LoadGlobal")
        }
        TypedIrOp::StoreGlobal { value, .. } => {
            require_effect_only(instruction, "StoreGlobal")?;
            require_operand_compatible(function, *value, &TypedType::Anything, "StoreGlobal value")
        }
        TypedIrOp::IntBinary { op, left, right } => {
            require_operand_type(function, *left, &TypedType::Int, "IntBinary left")?;
            require_operand_type(function, *right, &TypedType::Int, "IntBinary right")?;
            if !op.is_comparison() {
                return verify_fail(format!(
                    "IntBinary only accepts comparisons; {op:?} must use IntCheckedBinary"
                ));
            }
            require_result_type(function, instruction, &TypedType::Bool, "IntBinary")
        }
        TypedIrOp::IntCheckedBinary { op, left, right } => {
            require_operand_type(function, *left, &TypedType::Int, "IntCheckedBinary left")?;
            require_operand_type(function, *right, &TypedType::Int, "IntCheckedBinary right")?;
            if !matches!(
                op,
                TypedBinaryOp::Add | TypedBinaryOp::Sub | TypedBinaryOp::Mul
            ) {
                return verify_fail(format!("IntCheckedBinary does not accept {op:?}"));
            }
            require_result_type(function, instruction, &TypedType::Float, "IntCheckedBinary")
        }
        TypedIrOp::NumberBinary { op, left, right } => {
            let left_ty = verify_value_type(function, *left)?;
            let right_ty = verify_value_type(function, *right)?;
            if !left_ty.is_f64_numeric() || !right_ty.is_f64_numeric() {
                return verify_fail(format!(
                    "NumberBinary needs unboxed f64 operands, got {} and {}",
                    left_ty.describe(),
                    right_ty.describe()
                ));
            }
            if !(op.is_arithmetic() || op.is_comparison()) {
                return verify_fail(format!("NumberBinary does not accept {op:?}"));
            }
            let expected = if op.is_comparison() {
                TypedType::Bool
            } else {
                TypedType::Number
            };
            require_result_type(function, instruction, &expected, "NumberBinary")
        }
        TypedIrOp::FloatBinary { op, left, right } => {
            let left_ty = verify_value_type(function, *left)?;
            let right_ty = verify_value_type(function, *right)?;
            if !left_ty.is_f64_numeric() || !right_ty.is_f64_numeric() {
                return verify_fail(format!(
                    "FloatBinary needs unboxed f64 operands, got {} and {}",
                    left_ty.describe(),
                    right_ty.describe()
                ));
            }
            if !(op.is_arithmetic() || op.is_comparison()) {
                return verify_fail(format!("FloatBinary does not accept {op:?}"));
            }
            let expected = if op.is_comparison() {
                TypedType::Bool
            } else {
                TypedType::Float
            };
            require_result_type(function, instruction, &expected, "FloatBinary")
        }
        TypedIrOp::TextBinary { op, left, right } => {
            require_operand_type(function, *left, &TypedType::Text, "TextBinary left")?;
            require_operand_type(function, *right, &TypedType::Text, "TextBinary right")?;
            if !(*op == TypedBinaryOp::Add || op.is_comparison()) {
                return verify_fail(format!("TextBinary does not accept {op:?}"));
            }
            let expected = if *op == TypedBinaryOp::Add {
                TypedType::Text
            } else {
                TypedType::Bool
            };
            require_result_type(function, instruction, &expected, "TextBinary")
        }
        TypedIrOp::BoolBinary { op, left, right } => {
            require_operand_type(function, *left, &TypedType::Bool, "BoolBinary left")?;
            require_operand_type(function, *right, &TypedType::Bool, "BoolBinary right")?;
            if !matches!(
                op,
                TypedBinaryOp::And
                    | TypedBinaryOp::Or
                    | TypedBinaryOp::Equal
                    | TypedBinaryOp::NotEqual
            ) {
                return verify_fail(format!("BoolBinary does not accept {op:?}"));
            }
            require_result_type(function, instruction, &TypedType::Bool, "BoolBinary")
        }
        TypedIrOp::ListContains { item, list } => {
            let list_ty = verify_value_type(function, *list)?;
            let TypedType::List(element_type) = list_ty else {
                return verify_fail(format!(
                    "ListContains expects a list, got {}",
                    list_ty.describe()
                ));
            };
            let item_ty = verify_value_type(function, *item)?;
            if !unboxed_compatible(&item_ty, &element_type) {
                return verify_fail(format!(
                    "ListContains item is {}, but the list element type is {}",
                    item_ty.describe(),
                    element_type.describe()
                ));
            }
            require_result_type(function, instruction, &TypedType::Bool, "ListContains")
        }
        TypedIrOp::DynamicBinary { op, left, right } => {
            let left_ty = verify_value_type(function, *left)?;
            let right_ty = verify_value_type(function, *right)?;
            if op.is_arithmetic() && left_ty.is_numeric() && right_ty.is_numeric() {
                return verify_fail(
                    "dynamic arithmetic dispatch used on two statically typed numbers",
                );
            }
            if op.is_comparison()
                && ((left_ty.is_numeric() && right_ty.is_numeric())
                    || (left_ty == TypedType::Text && right_ty == TypedType::Text)
                    || (left_ty == TypedType::Bool && right_ty == TypedType::Bool))
            {
                return verify_fail(
                    "dynamic comparison dispatch used on two statically typed operands",
                );
            }
            if matches!(op, TypedBinaryOp::In) && !left_ty.is_dynamic() && !right_ty.is_dynamic() {
                return verify_fail(
                    "dynamic membership dispatch used on statically typed operands",
                );
            }
            if matches!(op, TypedBinaryOp::And | TypedBinaryOp::Or)
                && left_ty == TypedType::Bool
                && right_ty == TypedType::Bool
            {
                return verify_fail(
                    "dynamic logical dispatch used on two statically typed booleans",
                );
            }
            let expected = if op.is_arithmetic() {
                TypedType::Anything
            } else {
                TypedType::Bool
            };
            require_result_type(function, instruction, &expected, "DynamicBinary")
        }
        TypedIrOp::IntToNumber(value) => {
            require_operand_type(function, *value, &TypedType::Int, "IntToNumber")?;
            require_result_type(function, instruction, &TypedType::Number, "IntToNumber")
        }
        TypedIrOp::IntToFloat(value) => {
            require_operand_type(function, *value, &TypedType::Int, "IntToFloat")?;
            require_result_type(function, instruction, &TypedType::Float, "IntToFloat")
        }
        TypedIrOp::BoxValue(value) => {
            let operand_ty = verify_value_type(function, *value)?;
            if operand_ty == TypedType::Anything {
                return verify_fail("BoxValue operand is already boxed as anything");
            }
            require_result_type(function, instruction, &TypedType::Anything, "BoxValue")
        }
        TypedIrOp::NegInt(value) => {
            require_operand_type(function, *value, &TypedType::Int, "NegInt")?;
            require_result_type(function, instruction, &TypedType::Int, "NegInt")
        }
        TypedIrOp::NegNumber(value) => {
            let ty = verify_value_type(function, *value)?;
            if !ty.is_f64_numeric() {
                return verify_fail(format!("NegNumber expects a number, got {}", ty.describe()));
            }
            require_result_type(function, instruction, &TypedType::Number, "NegNumber")
        }
        TypedIrOp::NegFloat(value) => {
            let ty = verify_value_type(function, *value)?;
            if !ty.is_f64_numeric() {
                return verify_fail(format!("NegFloat expects a float, got {}", ty.describe()));
            }
            require_result_type(function, instruction, &TypedType::Float, "NegFloat")
        }
        TypedIrOp::NotBool(value) => {
            require_operand_type(function, *value, &TypedType::Bool, "NotBool")?;
            require_result_type(function, instruction, &TypedType::Bool, "NotBool")
        }
        TypedIrOp::TruthyInt(value) => {
            require_operand_type(function, *value, &TypedType::Int, "TruthyInt")?;
            require_result_type(function, instruction, &TypedType::Bool, "TruthyInt")
        }
        TypedIrOp::TruthyNumber(value) => {
            let ty = verify_value_type(function, *value)?;
            if !ty.is_f64_numeric() {
                return verify_fail(format!(
                    "TruthyNumber expects a number, got {}",
                    ty.describe()
                ));
            }
            require_result_type(function, instruction, &TypedType::Bool, "TruthyNumber")
        }
        TypedIrOp::TruthyText(value) => {
            require_operand_type(function, *value, &TypedType::Text, "TruthyText")?;
            require_result_type(function, instruction, &TypedType::Bool, "TruthyText")
        }
        TypedIrOp::TruthyList(value) => {
            let ty = verify_value_type(function, *value)?;
            if !matches!(ty, TypedType::List(_)) {
                return verify_fail(format!("TruthyList expects a list, got {}", ty.describe()));
            }
            require_result_type(function, instruction, &TypedType::Bool, "TruthyList")
        }
        TypedIrOp::TruthyDynamic(value) => {
            let ty = verify_value_type(function, *value)?;
            if !ty.is_dynamic() && ty != TypedType::Record {
                return verify_fail(format!(
                    "TruthyDynamic is only for gradual/record values, got {}",
                    ty.describe()
                ));
            }
            require_result_type(function, instruction, &TypedType::Bool, "TruthyDynamic")
        }
        TypedIrOp::Call {
            args,
            param_types,
            return_type,
            ..
        } => {
            if args.len() != param_types.len() {
                return verify_fail(format!(
                    "Call has {} argument(s) but {} parameter type(s)",
                    args.len(),
                    param_types.len()
                ));
            }
            for (index, (arg, expected)) in args.iter().zip(param_types).enumerate() {
                require_operand_compatible(
                    function,
                    *arg,
                    expected,
                    &format!("Call argument {}", index + 1),
                )?;
            }
            require_result_type(function, instruction, return_type, "Call")
        }
        TypedIrOp::MakeList {
            elements,
            element_type,
        } => {
            for element in elements {
                require_operand_compatible(function, *element, element_type, "MakeList element")?;
            }
            require_result_type(
                function,
                instruction,
                &TypedType::List(Box::new(element_type.clone())),
                "MakeList",
            )
        }
        TypedIrOp::MakeRecord { .. } => {
            require_result_type(function, instruction, &TypedType::Record, "MakeRecord")
        }
        TypedIrOp::InterpolateText { .. } => {
            require_result_type(function, instruction, &TypedType::Text, "InterpolateText")
        }
        TypedIrOp::SetProperty { .. } => require_effect_only(instruction, "SetProperty"),
        TypedIrOp::Say(_) => require_effect_only(instruction, "Say"),
        TypedIrOp::Print(_) => require_effect_only(instruction, "Print"),
        TypedIrOp::DynamicUnary { op, operand } => {
            let ty = verify_value_type(function, *operand)?;
            match op {
                TypedUnaryOp::Neg => {
                    if ty.is_numeric()
                        || matches!(ty, TypedType::Bool | TypedType::Text | TypedType::Nothing)
                    {
                        return verify_fail(format!(
                            "dynamic negation dispatch used on statically typed {}",
                            ty.describe()
                        ));
                    }
                }
                TypedUnaryOp::Not => {
                    if matches!(
                        ty,
                        TypedType::Bool
                            | TypedType::Int
                            | TypedType::Float
                            | TypedType::Number
                            | TypedType::Text
                            | TypedType::List(_)
                            | TypedType::Nothing
                    ) {
                        return verify_fail(format!(
                            "dynamic logical dispatch used on statically typed {}",
                            ty.describe()
                        ));
                    }
                }
            }
            let expected = match op {
                TypedUnaryOp::Neg => TypedType::Anything,
                TypedUnaryOp::Not => TypedType::Bool,
            };
            require_result_type(function, instruction, &expected, "DynamicUnary")
        }
        TypedIrOp::DynamicCall { .. } => {
            require_result_type(function, instruction, &TypedType::Anything, "DynamicCall")
        }
        TypedIrOp::DynamicIndex { .. } => {
            require_result_type(function, instruction, &TypedType::Anything, "DynamicIndex")
        }
        TypedIrOp::DynamicProperty { .. } => require_result_type(
            function,
            instruction,
            &TypedType::Anything,
            "DynamicProperty",
        ),
        TypedIrOp::DynamicMethodCall { .. } => require_result_type(
            function,
            instruction,
            &TypedType::Anything,
            "DynamicMethodCall",
        ),
        TypedIrOp::DynamicList { .. } => require_result_type(
            function,
            instruction,
            &TypedType::List(Box::new(TypedType::Anything)),
            "DynamicList",
        ),
        TypedIrOp::DynamicRecord { .. } => {
            require_result_type(function, instruction, &TypedType::Record, "DynamicRecord")
        }
        TypedIrOp::DynamicExpect { .. } => {
            require_result_type(function, instruction, &TypedType::Bool, "DynamicExpect")
        }
        TypedIrOp::DynamicMightFail { .. } => require_result_type(
            function,
            instruction,
            &TypedType::Anything,
            "DynamicMightFail",
        ),
        TypedIrOp::DynamicConstruct { .. } => require_result_type(
            function,
            instruction,
            &TypedType::Anything,
            "DynamicConstruct",
        ),
    }
}

fn describe_unsupported_statement(statement: &Statement) -> String {
    match statement {
        Statement::Send { .. } => "`send`".to_string(),
        Statement::ForEach { .. } | Statement::ParallelForEach { .. } => "`for each`".to_string(),
        Statement::ForRange { .. } => "`for each ... from ... to`".to_string(),
        Statement::Repeat { .. } => "`repeat ... times`".to_string(),
        Statement::RepeatUntil { .. } => "`repeat ... until`".to_string(),
        Statement::Break => "`break`".to_string(),
        Statement::Skip => "`skip`".to_string(),
        Statement::Function { .. } | Statement::AsyncFunction { .. } => {
            "a nested function declaration".to_string()
        }
        Statement::Method { .. } => "a method declaration".to_string(),
        Statement::Has { .. } => "a field declaration".to_string(),
        Statement::Object { .. } => "an object declaration".to_string(),
        Statement::Try { .. } => "`try`/`catch`".to_string(),
        Statement::Using { .. } => "`using`".to_string(),
        Statement::Import(_) => "`import`".to_string(),
        Statement::Module { .. } => "`module`".to_string(),
        Statement::Export { .. } => "`export`".to_string(),
        Statement::Enum { .. } => "an enum declaration".to_string(),
        Statement::Test { .. } => "a test block".to_string(),
        _ => "this statement".to_string(),
    }
}
