//! Native machine-code backend for the verified SSA IR.
//!
//! Phase 192 turns the verified [`crate::bytecode::ir`] lowering into an
//! executable backend. On x86-64 Unix hosts the backend emits x86-64 machine
//! code into an anonymous memory page mapped read/protect-only after emission
//! (W^X), with a small runtime ABI of `extern "C"` trampolines between native
//! frames and Redblue values. On every other target — and explicitly through
//! [`BackendKind::Portable`] — the same verified IR runs through a portable
//! reference evaluator so the API stays available everywhere without ever
//! writing executable memory.
//!
//! The native fast path covers exact small-integer `ADD` / `SUB` / `MUL` in
//! machine code. Every guard (operand tag, signed overflow, and the safe
//! `f64` integer range) falls back to the shared runtime operation, so an
//! overflow never wraps and a result always agrees with the tree-walking and
//! bytecode VMs. Unsupported opcodes are refused at compile time with
//! [`JitError::UnsupportedOpcode`]; runtime failures keep their exact
//! `RuntimeError` label, message and source location through [`JitError::Runtime`].
//! Statement markers charge the same statement budget as the bytecode VM, loop
//! turns enforce the VM's per-loop iteration cap, and heap-boxed values are
//! bounded by [`MAX_NATIVE_BOXES`] before any run can grow without limit.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::bytecode::format::{Chunk, Constant, Instruction, LoopSite};
use crate::bytecode::ir::{
    lower_block, lower_block_with_calls_with_stack_layout, verify_function, BlockId, IrBlock,
    IrFunction, IrOp, IrTerminator, LowerError, ValueId,
};
use crate::bytecode::opcode::Opcode;
use crate::error::{Error, LimitKind, Result as RedblueResult, Span};
use crate::parser::{BinaryOp, UnaryOp};
use crate::runtime;
use crate::value::{
    expect_for_each_list, expect_range_number, expect_repeat_count, finite_number, range_has_next,
    Fields, SmallList, Value, ValueKind,
};

/// Tag bit for an inline signed integer (`(n << 1) | 1`).
const TAG_INT: i64 = 1;
/// Null/zero tag used for `nothing`.
const TAG_NOTHING: i64 = 0;
/// An unaligned low-bit-zero sentinel for an unbound variable.
const TAG_UNBOUND: i64 = 2;
/// Low-bit tag for an unboxed `f64` held in a `NativeProgram` float slot.
///
/// Values are encoded as `(slot << 3) | TAG_FLOAT`; the slot indexes the
/// fixed float table shared by constants and SSA results.
const TAG_FLOAT: i64 = 6;
/// Low-bit tag for an unboxed boolean (`(flag << 3) | TAG_BOOL`).
///
/// Comparisons produce booleans on every loop iteration; keeping them out of
/// the monotonic heap-box table prevents long loops from exhausting the box
/// budget just to evaluate their condition.
const TAG_BOOL: i64 = 4;
/// Mask selecting the low-bit tag class of a runtime value.
const TAG_FLOAT_MASK: i64 = 7;
/// Largest number of unboxed float slots a native program may reserve.
const MAX_NATIVE_FLOATS: usize = MAX_NATIVE_BOXES;
/// Initial unboxed-float capacity added beyond the constant prefix, and the
/// minimum lazy-growth chunk allocated on first dynamic float creation.
const FLOAT_SLOT_RESERVE: usize = 256;
/// Number of new dynamic float slots that must be allocated before a loop
/// header retries liveness-based slot recycling.
const FLOAT_RECYCLE_BATCH: i64 = 64;
/// Largest integer exactly representable in a Redblue `f64` (`2^53`).
const MAX_SAFE_INT: i64 = 1 << 53;
/// Smallest integer exactly representable in a Redblue `f64` (`-2^53`).
const MIN_SAFE_INT: i64 = -(1 << 53);
/// Upper bound on generated machine code so one compile cannot allocate an
/// unbounded executable page.
pub const MAX_NATIVE_CODE_BYTES: usize = 1 << 20;
/// Upper bound on SSA value slots a native function may reserve.
pub const MAX_NATIVE_VALUES: usize = 65_536;
/// Upper bound on basic blocks a native function may compile.
pub const MAX_NATIVE_BLOCKS: usize = 4_096;
/// Upper bound on total instructions and phis a native function may hold.
pub const MAX_NATIVE_INSTRUCTIONS: usize = 65_536;
/// Upper bound on heap-boxed values retained for one native execution.
pub const MAX_NATIVE_BOXES: usize = 65_536;

/// Which execution engine a [`NativeProgram`] uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    /// x86-64 native machine code in an executable memory page.
    X86_64Native,
    /// A portable IR evaluator available on every platform.
    Portable,
}

impl BackendKind {
    /// Whether this build can emit native x86-64 machine code.
    ///
    /// The native module and its executable-memory page are compiled only on
    /// Unix x86-64; every other target uses the portable IR evaluator.
    pub const fn native_supported() -> bool {
        cfg!(all(unix, target_arch = "x86_64"))
    }
}

/// A runtime trampoline referenced by emitted machine code.
///
/// Machine code emitted by the x86-64 backend embeds the absolute address of
/// each runtime helper. AOT artifacts are built in one process and executed in
/// another, so those immediate operands are recorded as relocations and patched
/// with the executing process's addresses when the artifact is loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AotSymbol {
    Truthy,
    Binary,
    BinaryGuarded,
    Unary,
    Say,
    Store,
    UnknownVar,
    Step,
    LoopTurn,
    LoopReset,
    Recycle,
    ReturnOffset,
    CallDepth,
}

impl AotSymbol {
    /// Stable one-byte tag used by the AOT payload encoding.
    pub fn tag(self) -> u8 {
        match self {
            AotSymbol::Truthy => 0,
            AotSymbol::Binary => 1,
            AotSymbol::BinaryGuarded => 2,
            AotSymbol::Unary => 3,
            AotSymbol::Say => 4,
            AotSymbol::Store => 5,
            AotSymbol::UnknownVar => 6,
            AotSymbol::Step => 7,
            AotSymbol::LoopTurn => 8,
            AotSymbol::LoopReset => 9,
            AotSymbol::Recycle => 10,
            AotSymbol::ReturnOffset => 11,
            AotSymbol::CallDepth => 12,
        }
    }

    /// Parses a tag produced by [`AotSymbol::tag`].
    pub fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            0 => AotSymbol::Truthy,
            1 => AotSymbol::Binary,
            2 => AotSymbol::BinaryGuarded,
            3 => AotSymbol::Unary,
            4 => AotSymbol::Say,
            5 => AotSymbol::Store,
            6 => AotSymbol::UnknownVar,
            7 => AotSymbol::Step,
            8 => AotSymbol::LoopTurn,
            9 => AotSymbol::LoopReset,
            10 => AotSymbol::Recycle,
            11 => AotSymbol::ReturnOffset,
            12 => AotSymbol::CallDepth,
            _ => return None,
        })
    }
}

/// What an eight-byte immediate in AOT machine code must be patched to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AotRelocationKind {
    /// The address of a runtime trampoline.
    Trampoline(AotSymbol),
    /// The pointer to a loop header's liveness-root slice.
    LiveList(u32),
}

/// One eight-byte absolute immediate in emitted machine code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AotRelocation {
    /// Byte offset of the little-endian 64-bit immediate in the code buffer.
    pub offset: u32,
    pub kind: AotRelocationKind,
}

/// A clean, typed failure from compiling or running native IR.
#[derive(Debug, Clone)]
pub enum JitError {
    /// The IR failed verification or could not be lowered safely.
    InvalidIr(String),
    /// The IR uses an opcode this backend does not execute.
    UnsupportedOpcode { offset: u32, opcode: Opcode },
    /// The IR uses an operation the native backend refuses.
    UnsupportedOperation(String),
    /// A size or resource cap was exceeded before allocation.
    TooLarge(String),
    /// This build has no native backend for its target.
    UnsupportedPlatform(String),
    /// Executable memory allocation or protection failed.
    Memory(String),
    /// A runtime failure propagated from a trampoline with its message intact.
    Runtime(Error),
    /// A guarded trap, such as the call-depth limit.
    Trap(TrapKind),
    /// The requested OSR entry is structurally unsupported, so the VM must
    /// keep interpreting instead of treating it as a native fault.
    OsrUnsupported(String),
}

impl JitError {
    /// The error label a caller compares, matching `Error::label`.
    pub fn label(&self) -> &'static str {
        match self {
            JitError::Runtime(error) => error.label(),
            JitError::Trap(TrapKind::RecursionDepthLimit { .. }) => "RuntimeError",
            JitError::InvalidIr(_) | JitError::UnsupportedOperation(_) => "InvalidIr",
            JitError::OsrUnsupported(_) => "UnsupportedOsr",
            JitError::UnsupportedOpcode { .. } => "UnsupportedOpcode",
            JitError::TooLarge(_) => "TooLarge",
            JitError::UnsupportedPlatform(_) => "UnsupportedPlatform",
            JitError::Memory(_) => "MemoryError",
        }
    }

    /// The failure message alone, with no source position.
    pub fn message(&self) -> String {
        match self {
            JitError::Runtime(error) => error.message().to_string(),
            JitError::Trap(TrapKind::RecursionDepthLimit {
                limit, called_as, ..
            }) => {
                format!("Maximum call depth of {limit} reached while calling '{called_as}'")
            }
            JitError::InvalidIr(message) => format!("invalid IR: {message}"),
            JitError::OsrUnsupported(message) => format!("OSR entry unsupported: {message}"),
            JitError::UnsupportedOpcode { offset, opcode } => {
                format!("unsupported opcode {} at offset {offset}", opcode.name())
            }
            JitError::UnsupportedOperation(message) => message.clone(),
            JitError::TooLarge(message) => message.clone(),
            JitError::UnsupportedPlatform(message) => message.clone(),
            JitError::Memory(message) => message.clone(),
        }
    }

    /// Whether this failure is one of the host's resource limits.
    pub fn is_resource_limit(&self) -> bool {
        match self {
            JitError::Runtime(error) => error.is_resource_limit(),
            JitError::Trap(TrapKind::RecursionDepthLimit { .. }) => true,
            _ => false,
        }
    }
}

impl fmt::Display for JitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JitError::Runtime(error) => fmt::Display::fmt(error, formatter),
            JitError::Trap(TrapKind::RecursionDepthLimit { span, .. }) => {
                write!(formatter, "RuntimeError: {}", self.message())?;
                if let Some(span) = span {
                    if span.is_known() {
                        write!(formatter, " at line {}, column {}", span.line, span.column)?;
                    }
                }
                Ok(())
            }
            _ => formatter.write_str(&self.message()),
        }
    }
}

impl std::error::Error for JitError {}

impl From<LowerError> for JitError {
    fn from(error: LowerError) -> Self {
        match error {
            LowerError::UnsupportedOpcode { offset, opcode } => {
                JitError::UnsupportedOpcode { offset, opcode }
            }
            LowerError::TooLarge {
                instructions,
                max_instructions,
                blocks,
                max_blocks,
            } => JitError::TooLarge(format!(
                "block has {instructions} instruction(s) and {blocks} basic block(s), \
                 above lowering limits {max_instructions} and {max_blocks}"
            )),
            other => JitError::InvalidIr(other.to_string()),
        }
    }
}

/// A guarded trap raised by the native backend itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrapKind {
    /// Entering another guarded call would exceed the session's depth cap.
    RecursionDepthLimit {
        limit: usize,
        called_as: String,
        /// The source position of the trapped entry, when one is known.
        span: Option<Span>,
    },
}

/// Counters collected during one native execution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NativeStats {
    /// Exact small-integer fast-path operations that completed inline.
    pub int_fast_path_hits: u64,
    /// Integer fast paths declined by the overflow/range guard and fell back.
    pub overflow_fallbacks: u64,
    /// Unboxed `f64` arithmetic operations that completed inline.
    pub float_fast_path_hits: u64,
    /// Runtime operations invoked through the trampoline ABI.
    pub runtime_calls: u64,
}

/// The result of running a native function: its returned value, captured
/// `say` lines, and execution counters.
#[derive(Debug, Clone)]
pub struct NativeOutput {
    pub value: Value,
    pub output: Vec<String>,
    pub stats: NativeStats,
}

/// Why a native guard gave up and handed execution back to the bytecode VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeoptReason {
    /// An arithmetic guard saw an operand that was no longer an exact small
    /// integer (for example a number variable reassigned to text or a float).
    TypeMismatch { opcode: Opcode },
    /// An integer arithmetic result left the exactly representable `±2^53`
    /// small-integer range (or overflowed `i64`).
    NumericRange { opcode: Opcode },
}

impl fmt::Display for DeoptReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeoptReason::TypeMismatch { opcode } => {
                write!(formatter, "type mismatch at {}", opcode.name())
            }
            DeoptReason::NumericRange { opcode } => {
                write!(formatter, "numeric range overflow at {}", opcode.name())
            }
        }
    }
}

/// The state needed to enter a compiled program mid-loop.
#[derive(Debug, Clone)]
pub struct OsrEntry {
    /// Bytecode offset of the loop header block to enter.
    pub entry_offset: u32,
    /// Current variable bindings from the bytecode VM.
    pub bindings: Vec<(String, Value)>,
    /// Names the VM has bound as constants, so native stores observe the same
    /// redeclaration and assignment refusals as the bytecode VM.
    pub constants: Vec<String>,
    /// Current per-loop iteration counts, keyed by loop header bytecode offset.
    pub loop_iterations: Vec<(u32, usize)>,
    /// Steps the VM had already charged before entering native code, so native
    /// execution continues the same step budget instead of starting from zero.
    pub initial_steps: usize,
}

/// A complete, self-contained VM frame snapshot reconstructed at the exact
/// instruction a native guard bailed out from.
#[derive(Debug, Clone)]
pub struct DeoptSnapshot {
    /// Bytecode offset to resume at.
    pub offset: u32,
    /// Guard failure that caused the bailout.
    pub reason: DeoptReason,
    /// Variable bindings updated by the native run.
    pub bindings: Vec<(String, Value)>,
    /// Constant names bound before or during the native run.
    pub constants: Vec<String>,
    /// Operand-stack values immediately before the resumed instruction.
    pub stack: Vec<Value>,
    /// Per-loop iteration counts at the bailout point, keyed by loop header.
    pub loop_iterations: Vec<(u32, usize)>,
    /// Lines already printed natively before the bailout.
    pub output: Vec<String>,
    /// Counters collected before the bailout.
    pub stats: NativeStats,
    /// Total VM steps charged through the end of the native run (including the
    /// VM's pre-OSR steps seeded from [`OsrEntry::initial_steps`]).
    pub steps_used: usize,
}

/// The outcome of running a program through its OSR entry point.
#[derive(Debug, Clone)]
pub enum OsrOutcome {
    /// The native run completed the block normally, with its final bindings.
    Completed {
        output: NativeOutput,
        bindings: Vec<(String, Value)>,
        /// Constant names bound before or during the native run.
        constants: Vec<String>,
        /// Total VM steps charged through the end of the native run (including
        /// the VM's pre-OSR steps seeded from [`OsrEntry::initial_steps`]).
        steps_used: usize,
    },
    /// A guard failed and execution must resume in the bytecode VM.
    Deoptimized(DeoptSnapshot),
}

/// Everything a tracked OSR run reports back to the bytecode VM, including
/// the native bindings and declared constants gathered when execution faults.
#[derive(Debug)]
pub(crate) struct OsrTrackedRun {
    pub(crate) outcome: std::result::Result<OsrOutcome, JitError>,
    pub(crate) steps: usize,
    pub(crate) output: Vec<String>,
    pub(crate) output_full: bool,
    pub(crate) entered: bool,
    pub(crate) bindings: Vec<(String, Value)>,
    pub(crate) constants: Vec<String>,
}

/// A guarded call-depth session shared across native invocations.
///
/// The guard mirrors the call-depth limit the tree-walking and bytecode VMs
/// use, and reports the same `RuntimeError` label and message when reached.
/// Today generated native code cannot call another function (there is no call
/// opcode in the supported IR), so this guard covers host-side nested entry
/// through [`NativeProgram::run_in_session`] until native call support lands.
#[derive(Debug)]
pub struct NativeSession {
    max_call_depth: usize,
    call_depth: std::cell::Cell<usize>,
}

impl Default for NativeSession {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeSession {
    /// A session using the VM's configured depth limit.
    pub fn new() -> Self {
        Self {
            max_call_depth: crate::interpreter::resolve_max_call_depth(),
            call_depth: std::cell::Cell::new(0),
        }
    }

    /// A session with an explicit call-depth limit.
    pub fn with_max_call_depth(max_call_depth: usize) -> Self {
        Self {
            max_call_depth,
            call_depth: std::cell::Cell::new(0),
        }
    }

    /// The configured call-depth limit.
    pub fn max_call_depth(&self) -> usize {
        self.max_call_depth
    }

    /// The number of currently entered guarded calls.
    pub fn call_depth(&self) -> usize {
        self.call_depth.get()
    }

    /// Enters a guarded call, returning a token that leaves it on drop.
    pub fn enter_call(
        &self,
        called_as: &str,
    ) -> std::result::Result<NativeCallGuard<'_>, JitError> {
        let depth = self.call_depth.get();
        if depth >= self.max_call_depth {
            return Err(JitError::Trap(TrapKind::RecursionDepthLimit {
                limit: self.max_call_depth,
                called_as: called_as.to_string(),
                span: None,
            }));
        }
        self.call_depth.set(depth.saturating_add(1));
        Ok(NativeCallGuard { session: self })
    }
}

/// Dropping this token leaves the guarded call entered through
/// [`NativeSession::enter_call`].
#[derive(Debug)]
pub struct NativeCallGuard<'a> {
    session: &'a NativeSession,
}

impl Drop for NativeCallGuard<'_> {
    fn drop(&mut self) {
        let depth = self.session.call_depth.get();
        self.session.call_depth.set(depth.saturating_sub(1));
    }
}

/// A pure top-level function compiled for direct calls (including recursion).
///
/// Parameters are passed as ordinary tagged values into reserved local SSA
/// slots; the body has no global writes, side effects or loops, so it can run
/// either as an x86-64 stack-frame routine or through the portable evaluator.
#[derive(Clone)]
pub(crate) struct NativeHelper {
    pub(crate) name: String,
    pub(crate) arity: usize,
    pub(crate) arg_slots: Vec<ValueId>,
    pub(crate) function: IrFunction,
    pub(crate) max_phis: usize,
    source_spans: Vec<Span>,
    statement_offsets: Vec<u32>,
}

/// A verified function compiled for native or portable execution.
pub struct NativeProgram {
    pub(crate) function: IrFunction,
    pub(crate) constants: Vec<Constant>,
    pub(crate) var_names: Vec<String>,
    pub(crate) name_slots: Vec<Option<usize>>,
    pub(crate) backend: BackendKind,
    pub(crate) max_phis: usize,
    pub(crate) machine_code: Vec<u8>,
    pub(crate) spans: Option<Vec<Span>>,
    pub(crate) stack_layout: Option<Vec<Vec<ValueId>>>,
    pub(crate) statement_offsets: BTreeSet<u32>,
    pub(crate) charge_every_instruction: bool,
    pub(crate) loop_plan: LoopPlan,
    pub(crate) max_steps: usize,
    pub(crate) max_iterations: usize,
    pub(crate) max_call_depth: usize,
    /// Synthetic inlined-instruction offsets mapped back to their call-site
    /// bytecode offset for OSR deoptimization snapshots.
    pub(crate) inline_offsets: BTreeMap<u32, u32>,
    /// SSA value ids that must stay rooted when a loop header recycles float
    /// slots, indexed by block id (`None` for blocks without a back edge).
    pub(crate) recycle_live: Vec<Option<Box<[ValueId]>>>,
    /// Pure multi-block / recursive top-level functions compiled as native
    /// helper routines or interpreted directly by the portable backend.
    pub(crate) helpers: Vec<NativeHelper>,
    #[cfg(all(unix, target_arch = "x86_64"))]
    pub(crate) executable: Option<ExecutableMemory>,
    /// Relocations for the emitted machine code. Valid on every target as an
    /// empty list for the portable backend.
    pub(crate) aot_relocations: Vec<AotRelocation>,
}

impl NativeProgram {
    /// Which backend this program compiled to.
    pub fn backend(&self) -> BackendKind {
        self.backend
    }

    /// The emitted machine-code bytes, or an empty slice for the portable
    /// backend.
    pub fn machine_code(&self) -> &[u8] {
        &self.machine_code
    }

    /// Absolute-address relocations in [`NativeProgram::machine_code`], used
    /// by the AOT executable loader to patch build-time addresses.
    pub fn aot_relocations(&self) -> &[AotRelocation] {
        &self.aot_relocations
    }

    /// The returned SSA value count reserved by this program.
    pub fn value_count(&self) -> u32 {
        self.function.value_count
    }

    /// The step budget charged per source statement and per loop turn.
    pub fn max_steps(&self) -> usize {
        self.max_steps
    }

    /// Sets the native execution step budget for subsequent runs.
    pub fn set_max_steps(&mut self, max_steps: usize) {
        self.max_steps = crate::interpreter::resolve_max_steps_from(Some(max_steps));
    }

    /// Builder form of [`NativeProgram::set_max_steps`].
    pub fn with_max_steps(mut self, max_steps: usize) -> Self {
        self.set_max_steps(max_steps);
        self
    }

    /// The per-loop iteration cap enforced for subsequent runs.
    pub fn max_iterations(&self) -> usize {
        self.max_iterations
    }

    /// Sets the per-loop iteration cap for subsequent runs.
    pub fn set_max_iterations(&mut self, max_iterations: usize) {
        self.max_iterations = crate::interpreter::resolve_max_iterations_from(Some(max_iterations));
    }

    /// Builder form of [`NativeProgram::set_max_iterations`].
    pub fn with_max_iterations(mut self, max_iterations: usize) -> Self {
        self.set_max_iterations(max_iterations);
        self
    }

    /// The call-depth cap enforced for direct calls to native helper routines.
    pub fn max_call_depth(&self) -> usize {
        self.max_call_depth
    }

    /// Sets the native helper call-depth cap for subsequent runs. A zero value
    /// selects the interpreter's default [`crate::interpreter::MAX_CALL_DEPTH`].
    pub fn set_max_call_depth(&mut self, max_call_depth: usize) {
        self.max_call_depth = if max_call_depth == 0 {
            crate::interpreter::MAX_CALL_DEPTH
        } else {
            max_call_depth
        };
    }

    /// Builder form of [`NativeProgram::set_max_call_depth`].
    pub fn with_max_call_depth(mut self, max_call_depth: usize) -> Self {
        self.set_max_call_depth(max_call_depth);
        self
    }

    /// Builder form that sets both the per-loop iteration cap and step budget.
    pub fn with_limits(mut self, max_iterations: usize, max_steps: usize) -> Self {
        self.set_max_iterations(max_iterations);
        self.set_max_steps(max_steps);
        self
    }

    /// Runs with a fresh guard session and the given initial bindings.
    pub fn run(&self, env: &[(String, Value)]) -> std::result::Result<NativeOutput, JitError> {
        let session = NativeSession::new();
        self.run_in_session(&session, env)
    }

    /// Runs under `session`, counting this invocation against its call depth.
    pub fn run_in_session(
        &self,
        session: &NativeSession,
        env: &[(String, Value)],
    ) -> std::result::Result<NativeOutput, JitError> {
        let _guard = session.enter_call(&self.function.name)?;
        self.execute(env)
    }

    /// The variable names this program reads and writes.
    pub fn variable_names(&self) -> &[String] {
        &self.var_names
    }

    /// Loop header bytecode offsets in loop-plan index order.
    pub fn loop_headers(&self) -> &[u32] {
        &self.loop_plan.headers
    }

    /// Runs without touching a call-depth session.
    pub fn execute(&self, env: &[(String, Value)]) -> std::result::Result<NativeOutput, JitError> {
        let mut state = RuntimeState::from_program(self)?;
        self.seed_bindings(&mut state, env)?;
        let mut values = vec![0i64; self.function.value_count as usize + self.max_phis];
        let result_tag = self.execute_engine(&mut state, &mut values, 0)?;
        self.finish_output(&mut state, result_tag)
    }

    fn seed_bindings(
        &self,
        state: &mut RuntimeState,
        env: &[(String, Value)],
    ) -> std::result::Result<(), JitError> {
        let binding_span = state.span_for_offset(0);
        for (slot, name) in self.var_names.iter().enumerate() {
            if let Some((_, value)) = env.iter().find(|(key, _)| key == name) {
                let tagged = state.tag_value_at(value.clone(), binding_span);
                state.var_values[slot] = tagged;
            }
        }
        if let Some(error) = state.error.take() {
            return Err(JitError::Runtime(error));
        }
        Ok(())
    }

    fn seed_constants(&self, state: &mut RuntimeState, constants: &[String]) {
        for (slot, name) in self.var_names.iter().enumerate() {
            if constants.iter().any(|constant| constant == name) {
                if let Some(flag) = state.constant_flags.get_mut(slot) {
                    *flag = 1;
                }
            }
        }
    }

    fn execute_engine(
        &self,
        state: &mut RuntimeState,
        values: &mut [i64],
        entry_block: BlockId,
    ) -> std::result::Result<i64, JitError> {
        match self.backend {
            BackendKind::Portable => execute_portable(self, state, values, entry_block),
            BackendKind::X86_64Native => {
                #[cfg(all(unix, target_arch = "x86_64"))]
                {
                    native::execute(self, state, values, entry_block)
                }
                #[cfg(not(all(unix, target_arch = "x86_64")))]
                {
                    let _ = (state, values, entry_block);
                    Err(JitError::UnsupportedPlatform(
                        "native x86-64 code is not available on this target".to_string(),
                    ))
                }
            }
        }
    }

    /// Collects every bound native variable as a Redblue value, skipping
    /// variables the native run never touched.
    fn osr_bindings(
        &self,
        state: &RuntimeState,
        span: Span,
    ) -> std::result::Result<Vec<(String, Value)>, JitError> {
        let mut bindings = Vec::new();
        for (slot, name) in self.var_names.iter().enumerate() {
            let tag = state.var_values[slot];
            if tag != TAG_UNBOUND {
                let value = state.decode_value(tag, span).map_err(JitError::Runtime)?;
                bindings.push((name.clone(), value));
            }
        }
        Ok(bindings)
    }

    fn finish_output(
        &self,
        state: &mut RuntimeState,
        result_tag: i64,
    ) -> std::result::Result<NativeOutput, JitError> {
        if let Some(error) = state.error.take() {
            return Err(JitError::Runtime(error));
        }
        if let Some(trap) = state.trap.take() {
            return Err(JitError::Trap(trap));
        }
        let result_span = match state.return_offset {
            Some(offset) => state.span_for_offset(offset),
            None => state.span_for_offset(0),
        };
        let value = state
            .decode_value(result_tag, result_span)
            .map_err(JitError::Runtime)?;
        let stats = NativeStats {
            int_fast_path_hits: state.int_fast_path_hits.max(0) as u64,
            overflow_fallbacks: state.overflow_fallbacks.max(0) as u64,
            float_fast_path_hits: state.float_fast_path_hits.max(0) as u64,
            runtime_calls: state.runtime_calls.max(0) as u64,
        };
        Ok(NativeOutput {
            value,
            output: std::mem::take(&mut state.output),
            stats,
        })
    }

    /// Rejects an OSR entry whose reachable region reads SSA values defined in
    /// blocks before the entry. The native value table is zero-initialized at
    /// OSR entry, so such a value would silently read as `Number(0)`.
    fn validate_osr_region(
        &self,
        entry_block: BlockId,
        stack_layout: &[Vec<ValueId>],
    ) -> std::result::Result<(), JitError> {
        let entry_offset = self
            .function
            .blocks
            .get(entry_block as usize)
            .map(|block| block.offset)
            .ok_or_else(|| {
                JitError::InvalidIr(format!("OSR entry block {entry_block} does not exist"))
            })?;
        let mut reachable = vec![false; self.function.blocks.len()];
        let mut work = vec![entry_block];
        while let Some(block_id) = work.pop() {
            let Some(slot) = reachable.get_mut(block_id as usize) else {
                return Err(JitError::InvalidIr(format!(
                    "OSR entry region reaches missing block {block_id}"
                )));
            };
            if *slot {
                continue;
            }
            *slot = true;
            let Some(block) = self.function.blocks.get(block_id as usize) else {
                return Err(JitError::InvalidIr(format!(
                    "OSR entry region reaches missing block {block_id}"
                )));
            };
            match &block.terminator {
                IrTerminator::Jump(target) => work.push(*target),
                IrTerminator::Branch {
                    if_true, if_false, ..
                } => {
                    work.push(*if_true);
                    work.push(*if_false);
                }
                IrTerminator::Return(_) => {}
            }
        }

        let value_count = self.function.value_count as usize;
        let mut defined = vec![false; value_count];
        for (index, block) in self.function.blocks.iter().enumerate() {
            if !reachable[index] {
                continue;
            }
            for phi in &block.phis {
                let slot = defined.get_mut(phi.result as usize).ok_or_else(|| {
                    JitError::InvalidIr(format!(
                        "phi result {} is outside the value table",
                        phi.result
                    ))
                })?;
                *slot = true;
            }
            for instruction in &block.instructions {
                if let Some(result) = instruction.result {
                    let slot = defined.get_mut(result as usize).ok_or_else(|| {
                        JitError::InvalidIr(format!(
                            "instruction result {result} is outside the value table"
                        ))
                    })?;
                    *slot = true;
                }
            }
        }

        let require = |value: ValueId, where_: &str| -> std::result::Result<(), JitError> {
            match defined.get(value as usize) {
                Some(true) => Ok(()),
                Some(false) => Err(JitError::InvalidIr(format!(
                    "OSR entry offset {entry_offset} reads SSA value {value} in {where_} \
                     before it is defined at or after the entry block"
                ))),
                None => Err(JitError::InvalidIr(format!(
                    "SSA value {value} in {where_} is outside the value table"
                ))),
            }
        };

        for (index, block) in self.function.blocks.iter().enumerate() {
            if !reachable[index] {
                continue;
            }
            for phi in &block.phis {
                for &(pred, input) in &phi.inputs {
                    if reachable.get(pred as usize).copied().unwrap_or(false) {
                        require(input, "phi input")?;
                    }
                }
            }
            for instruction in &block.instructions {
                match &instruction.op {
                    IrOp::Nop
                    | IrOp::Const(_)
                    | IrOp::Load { .. }
                    | IrOp::DefFunction { .. }
                    | IrOp::DropBinding(_)
                    | IrOp::Parameter(_)
                    | IrOp::StoreLoopVariable(_) => {}
                    IrOp::Copy(value) => require(*value, "copy operand")?,
                    IrOp::Store { value, .. }
                    | IrOp::DeclareConst { value, .. }
                    | IrOp::Pop(value)
                    | IrOp::Say(value)
                    | IrOp::Print(value) => require(*value, "instruction operand")?,
                    IrOp::Binary { left, right, .. } => {
                        require(*left, "binary left operand")?;
                        require(*right, "binary right operand")?;
                    }
                    IrOp::Unary { operand, .. } => require(*operand, "unary operand")?,
                    IrOp::Call { args, .. } => {
                        for value in args {
                            require(*value, "call argument")?;
                        }
                    }
                    IrOp::LoopSetup { operands, .. } => {
                        for value in operands {
                            require(*value, "loop setup operand")?;
                        }
                    }
                }
                let layout_offset = self
                    .inline_offsets
                    .get(&instruction.offset)
                    .copied()
                    .unwrap_or(instruction.offset);
                if let Some(layout) = stack_layout.get(layout_offset as usize) {
                    for value in layout {
                        require(*value, "operand stack")?;
                    }
                }
            }
            match &block.terminator {
                IrTerminator::Jump(_) => {}
                IrTerminator::Branch { condition, .. } => require(*condition, "branch condition")?,
                IrTerminator::Return(Some(value)) => require(*value, "return value")?,
                IrTerminator::Return(None) => {}
            }
        }
        Ok(())
    }

    /// Enters the compiled block at a loop header and either completes it or
    /// returns a full deoptimization snapshot for the bytecode VM.
    pub fn run_osr(&self, entry: &OsrEntry) -> std::result::Result<OsrOutcome, JitError> {
        self.run_osr_tracked(entry).outcome
    }

    /// [`NativeProgram::run_osr`] that also reports the step counter, output
    /// lines and output-cap flag after the run (or the seeded values if entry
    /// validation failed before execution). The bytecode VM uses this to
    /// synchronize its own step and output budgets even when native execution
    /// returns a catchable runtime or trap error, along with any native
    /// variable bindings and declared constants gathered before that error.
    pub(crate) fn run_osr_tracked(&self, entry: &OsrEntry) -> OsrTrackedRun {
        self.run_osr_tracked_with_output(entry, 0, false)
    }

    /// [`NativeProgram::run_osr_tracked`] seeded with the VM's already-emitted
    /// output bytes and sticky overflow flag, so native `say` calls enforce the
    /// same shared output limit as interpreted execution.
    pub(crate) fn run_osr_tracked_with_output(
        &self,
        entry: &OsrEntry,
        initial_output_bytes: usize,
        output_full: bool,
    ) -> OsrTrackedRun {
        let failed = |outcome: std::result::Result<OsrOutcome, JitError>,
                      steps: usize,
                      output_full: bool| OsrTrackedRun {
            outcome,
            steps,
            output: Vec::new(),
            output_full,
            entered: false,
            bindings: Vec::new(),
            constants: Vec::new(),
        };
        let block = match self
            .function
            .blocks
            .iter()
            .find(|block| block.offset == entry.entry_offset)
        {
            Some(block) => block,
            None => {
                return failed(
                    Err(JitError::InvalidIr(format!(
                        "OSR entry offset {} has no matching basic block",
                        entry.entry_offset
                    ))),
                    entry.initial_steps,
                    output_full,
                )
            }
        };
        if block.stack_depth != 0 || !block.phis.is_empty() {
            return failed(
                Err(JitError::OsrUnsupported(format!(
                    "OSR entry offset {} requires a zero-depth block with no phis (depth {}, {} phis)",
                    entry.entry_offset,
                    block.stack_depth,
                    block.phis.len()
                ))),
                entry.initial_steps,
                output_full,
            );
        }
        let stack_layout = match self.stack_layout.as_ref() {
            Some(stack_layout) => stack_layout,
            None => {
                return failed(
                    Err(JitError::InvalidIr(format!(
                        "OSR entry offset {} was compiled without a stack layout",
                        entry.entry_offset
                    ))),
                    entry.initial_steps,
                    output_full,
                )
            }
        };
        if let Err(error) = self.validate_osr_region(block.id, stack_layout) {
            return failed(Err(error), entry.initial_steps, output_full);
        }
        let mut state = match RuntimeState::from_program(self) {
            Ok(state) => state,
            Err(error) => return failed(Err(error), entry.initial_steps, output_full),
        };
        state.steps = entry.initial_steps;
        state.output_bytes = initial_output_bytes;
        state.output_full = output_full;
        if let Err(error) = self.seed_bindings(&mut state, &entry.bindings) {
            return OsrTrackedRun {
                outcome: Err(error),
                steps: state.steps,
                output: std::mem::take(&mut state.output),
                output_full: state.output_full,
                entered: false,
                bindings: Vec::new(),
                constants: Vec::new(),
            };
        }
        self.seed_constants(&mut state, &entry.constants);
        state.osr_mode = true;
        for (header, count) in &entry.loop_iterations {
            if let Some(index) = self
                .loop_plan
                .headers
                .iter()
                .position(|candidate| candidate == header)
            {
                if let Some(slot) = state.loop_iterations.get_mut(index) {
                    *slot = *count;
                }
            }
        }
        let mut values = vec![0i64; self.function.value_count as usize + self.max_phis];
        let entered = true;
        let outcome = (|| -> std::result::Result<OsrOutcome, JitError> {
            let result_tag = self.execute_engine(&mut state, &mut values, block.id)?;
            if let Some(request) = state.deopt.take() {
                let stats = NativeStats {
                    int_fast_path_hits: state.int_fast_path_hits.max(0) as u64,
                    overflow_fallbacks: state.overflow_fallbacks.max(0) as u64,
                    float_fast_path_hits: state.float_fast_path_hits.max(0) as u64,
                    runtime_calls: state.runtime_calls.max(0) as u64,
                };
                let span = state.span_for_offset(request.offset);
                let bindings = self.osr_bindings(&state, span)?;
                let mut stack = Vec::new();
                let deopt_offset = self
                    .inline_offsets
                    .get(&request.offset)
                    .copied()
                    .unwrap_or(request.offset);
                let layout = stack_layout.get(deopt_offset as usize).ok_or_else(|| {
                    JitError::InvalidIr(format!(
                        "deopt offset {} is outside the recorded stack layout",
                        deopt_offset
                    ))
                })?;
                for value_id in layout {
                    let tag = *values.get(*value_id as usize).ok_or_else(|| {
                        JitError::InvalidIr(format!(
                            "deopt stack value {value_id} is outside the value table"
                        ))
                    })?;
                    let value = state.decode_value(tag, span).map_err(JitError::Runtime)?;
                    stack.push(value);
                }
                let loop_iterations = self
                    .loop_plan
                    .headers
                    .iter()
                    .copied()
                    .zip(state.loop_iterations.iter().copied())
                    .collect();
                return Ok(OsrOutcome::Deoptimized(DeoptSnapshot {
                    offset: deopt_offset,
                    reason: request.reason,
                    bindings,
                    constants: state.declared_constants(),
                    stack,
                    loop_iterations,
                    output: std::mem::take(&mut state.output),
                    stats,
                    steps_used: state.steps,
                }));
            }
            let span = state.span_for_offset(state.return_offset.unwrap_or(0));
            let bindings = self.osr_bindings(&state, span)?;
            let output = self.finish_output(&mut state, result_tag)?;
            let constants = state.declared_constants();
            Ok(OsrOutcome::Completed {
                output,
                bindings,
                constants,
                steps_used: state.steps,
            })
        })();
        let (outcome, bindings, constants) = match outcome {
            Ok(outcome) => (Ok(outcome), Vec::new(), Vec::new()),
            Err(error) => {
                let span = state.span_for_offset(state.return_offset.unwrap_or(0));
                match self.osr_bindings(&state, span) {
                    Ok(bindings) => (Err(error), bindings, state.declared_constants()),
                    Err(binding_error) => (Err(binding_error), Vec::new(), Vec::new()),
                }
            }
        };
        OsrTrackedRun {
            outcome,
            steps: state.steps,
            output: std::mem::take(&mut state.output),
            output_full: state.output_full,
            entered,
            bindings,
            constants,
        }
    }
}

/// Compiles the program's `main` block through the verified IR lowerer and the
/// default backend for this target.
pub fn compile_chunk(chunk: &Chunk) -> std::result::Result<NativeProgram, JitError> {
    compile_chunk_with_backend(chunk, default_backend())
}

/// Compiles the program's `main` block with an explicitly selected backend,
/// keeping the chunk's source lines for runtime error spans.
pub fn compile_chunk_with_backend(
    chunk: &Chunk,
    backend: BackendKind,
) -> std::result::Result<NativeProgram, JitError> {
    let (mut function, stack_layout) =
        lower_block_with_calls_with_stack_layout(&chunk.main, &chunk.constants)?;
    let mut spans: Vec<Span> = chunk
        .main
        .code
        .iter()
        .map(|instruction| Span::new(instruction.line as usize, instruction.column as usize))
        .collect();
    let mut helpers = collect_native_helpers(&chunk.main, &chunk.constants)?;
    let helper_names: BTreeSet<String> = helpers.iter().map(|helper| helper.name.clone()).collect();
    let mut inline_offsets = BTreeMap::new();
    inline_direct_calls(
        &mut function,
        &chunk.main,
        &chunk.constants,
        &mut spans,
        &mut inline_offsets,
        &helper_names,
    )?;
    remap_native_helpers(&mut helpers, &mut spans);
    verify_function(&function)?;
    let loop_sites = crate::bytecode::format::loop_sites(&chunk.main);
    compile_internal(
        &function,
        &chunk.constants,
        backend,
        CompileSource {
            spans: Some(spans),
            source: Some(&chunk.main.code),
            source_sites: Some(&loop_sites),
            stack_layout: Some(stack_layout),
            inline_offsets,
        },
        helpers,
    )
}

/// Loads a previously compiled AOT machine-code payload for `chunk`.
///
/// The machine code was emitted at build time. Loading reconstructs the same
/// verified IR and trampoline metadata the emitter used, then patches every
/// recorded absolute address (runtime helpers and liveness-root pointers) to
/// this process before mapping the code read/execute-only. No machine code is
/// emitted on this path.
pub fn load_aot_chunk(
    chunk: &Chunk,
    machine_code: &[u8],
    relocations: &[AotRelocation],
) -> std::result::Result<NativeProgram, JitError> {
    if !BackendKind::native_supported() {
        return Err(JitError::UnsupportedPlatform(
            "native x86-64 AOT code is only available on unix x86-64 targets".to_string(),
        ));
    }
    let (mut function, stack_layout) =
        lower_block_with_calls_with_stack_layout(&chunk.main, &chunk.constants)?;
    let mut spans: Vec<Span> = chunk
        .main
        .code
        .iter()
        .map(|instruction| Span::new(instruction.line as usize, instruction.column as usize))
        .collect();
    let mut helpers = collect_native_helpers(&chunk.main, &chunk.constants)?;
    let helper_names: BTreeSet<String> = helpers.iter().map(|helper| helper.name.clone()).collect();
    let mut inline_offsets = BTreeMap::new();
    inline_direct_calls(
        &mut function,
        &chunk.main,
        &chunk.constants,
        &mut spans,
        &mut inline_offsets,
        &helper_names,
    )?;
    remap_native_helpers(&mut helpers, &mut spans);
    verify_function(&function)?;
    let loop_sites = crate::bytecode::format::loop_sites(&chunk.main);
    let helper_statement_offsets: BTreeSet<u32> = helpers
        .iter()
        .flat_map(|helper| helper.statement_offsets.iter().copied())
        .collect();
    let prepared = prepare(
        &function,
        &chunk.constants,
        Some(&chunk.main.code),
        Some(&loop_sites),
        &helper_names,
        helper_statement_offsets,
    )?;
    let recycle_live = compute_recycle_live_sets(&function);
    #[cfg(all(unix, target_arch = "x86_64"))]
    {
        if machine_code.len() > MAX_NATIVE_CODE_BYTES {
            return Err(JitError::TooLarge(format!(
                "AOT machine code is {} bytes, above limit {MAX_NATIVE_CODE_BYTES}",
                machine_code.len()
            )));
        }
        let patched = native::relocate(machine_code, relocations, &recycle_live)?;
        let executable = native::map_code(&patched)?;
        Ok(NativeProgram {
            function,
            constants: chunk.constants.clone(),
            var_names: prepared.var_names,
            name_slots: prepared.name_slots,
            backend: BackendKind::X86_64Native,
            max_phis: prepared.max_phis,
            machine_code: patched,
            spans: Some(spans),
            stack_layout: Some(stack_layout),
            statement_offsets: prepared.statement_offsets,
            charge_every_instruction: prepared.charge_every_instruction,
            loop_plan: prepared.loop_plan,
            max_steps: crate::interpreter::resolve_max_steps(),
            max_iterations: crate::interpreter::resolve_max_iterations(),
            max_call_depth: crate::interpreter::resolve_max_call_depth(),
            inline_offsets,
            recycle_live,
            helpers,
            executable: Some(executable),
            aot_relocations: relocations.to_vec(),
        })
    }
    #[cfg(not(all(unix, target_arch = "x86_64")))]
    {
        let _ = (prepared, recycle_live, machine_code, relocations);
        let _ = (spans, stack_layout, inline_offsets);
        Err(JitError::UnsupportedPlatform(
            "native x86-64 AOT code is not available on this target".to_string(),
        ))
    }
}

/// Where a top-level function declaration binds its name in the lowered IR.
#[derive(Clone, Copy)]
struct DeclarationSite {
    block: BlockId,
    store_index: usize,
}

/// Collects the paired `DEF_FUNCTION` + `STORE` declaration sites by name so
/// direct calls can be checked against the declaration that actually executes.
fn declaration_sites(
    function: &IrFunction,
    constants: &[Constant],
) -> BTreeMap<String, Vec<DeclarationSite>> {
    let mut sites: BTreeMap<String, Vec<DeclarationSite>> = BTreeMap::new();
    for block in &function.blocks {
        for (instruction_index, instruction) in block.instructions.iter().enumerate() {
            let IrOp::DefFunction { name, .. } = &instruction.op else {
                continue;
            };
            let Some(result) = instruction.result else {
                continue;
            };
            let store_index = instruction_index + 1;
            let paired = block.instructions.get(store_index).is_some_and(|next| {
                matches!(
                    &next.op,
                    IrOp::Store { name: name_const, value }
                        if *value == result
                            && matches!(
                                constants.get(*name_const as usize),
                                Some(Constant::Text(text)) if text == name
                            )
                )
            });
            if paired {
                sites
                    .entry(name.clone())
                    .or_default()
                    .push(DeclarationSite {
                        block: block.id,
                        store_index,
                    });
            }
        }
    }
    sites
}

/// Block-entry and block-exit times of the dominator tree, so a declaration
/// dominates a call site iff the declaration block's interval contains it.
struct DominatorIntervals {
    entry: Vec<usize>,
    exit: Vec<usize>,
    reachable: Vec<bool>,
}

impl DominatorIntervals {
    fn dominates(&self, dominator: BlockId, block: BlockId) -> bool {
        let dominator = dominator as usize;
        let block = block as usize;
        dominator < self.entry.len()
            && block < self.entry.len()
            && self.reachable[dominator]
            && self.reachable[block]
            && self.entry[dominator] <= self.entry[block]
            && self.exit[block] <= self.exit[dominator]
    }
}

/// Builds Cooper-Harvey-Kennedy dominator intervals over the function's CFG.
fn dominator_intervals(function: &IrFunction) -> DominatorIntervals {
    let count = function.blocks.len();
    let mut successors = vec![Vec::new(); count];
    let mut predecessors = vec![Vec::new(); count];
    for block in &function.blocks {
        let from = block.id as usize;
        if from >= count {
            continue;
        }
        let mut targets = Vec::new();
        match &block.terminator {
            IrTerminator::Jump(target) => targets.push(*target),
            IrTerminator::Branch {
                if_true, if_false, ..
            } => {
                targets.push(*if_true);
                if if_false != if_true {
                    targets.push(*if_false);
                }
            }
            IrTerminator::Return(_) => {}
        }
        for target in targets {
            let to = target as usize;
            if to < count {
                successors[from].push(to);
                predecessors[to].push(from);
            }
        }
    }

    let mut visited = vec![false; count];
    let mut postorder = Vec::with_capacity(count);
    if count > 0 {
        let mut dfs: Vec<(usize, usize)> = vec![(0, 0)];
        visited[0] = true;
        while let Some((block, next_successor)) = dfs.last_mut() {
            let block = *block;
            let successor = successors[block].get(*next_successor).copied();
            if let Some(successor) = successor {
                *next_successor += 1;
                if !visited[successor] {
                    visited[successor] = true;
                    dfs.push((successor, 0));
                }
            } else {
                postorder.push(block);
                dfs.pop();
            }
        }
    }
    let mut rpo_order = postorder;
    rpo_order.reverse();
    let mut rpo_number = vec![usize::MAX; count];
    for (number, &block) in rpo_order.iter().enumerate() {
        rpo_number[block] = number;
    }

    fn intersect(
        mut first: usize,
        mut second: usize,
        immediate_dominator: &[Option<usize>],
        rpo_number: &[usize],
    ) -> usize {
        while first != second {
            while rpo_number[first] > rpo_number[second] {
                match immediate_dominator[first] {
                    Some(parent) => first = parent,
                    None => return first,
                }
            }
            while rpo_number[second] > rpo_number[first] {
                match immediate_dominator[second] {
                    Some(parent) => second = parent,
                    None => return second,
                }
            }
        }
        first
    }

    let mut immediate_dominator = vec![None; count];
    if count > 0 {
        immediate_dominator[0] = Some(0);
    }
    let mut changed = true;
    while changed {
        changed = false;
        for &block in rpo_order.iter().skip(1) {
            let mut new_dominator = None;
            for &pred in &predecessors[block] {
                if rpo_number[pred] == usize::MAX || immediate_dominator[pred].is_none() {
                    continue;
                }
                new_dominator = Some(match new_dominator {
                    None => pred,
                    Some(current) => intersect(pred, current, &immediate_dominator, &rpo_number),
                });
            }
            if let Some(new_dominator) = new_dominator {
                if immediate_dominator[block] != Some(new_dominator) {
                    immediate_dominator[block] = Some(new_dominator);
                    changed = true;
                }
            }
        }
    }

    let mut dominator_children: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (block, dominator) in immediate_dominator.iter().enumerate().skip(1) {
        if let Some(parent) = *dominator {
            dominator_children[parent].push(block);
        }
    }
    let mut entry = vec![0usize; count];
    let mut exit = vec![0usize; count];
    let mut timer = 0usize;
    if count > 0 {
        let mut dominator_dfs: Vec<(usize, usize)> = vec![(0, 0)];
        entry[0] = timer;
        timer += 1;
        while let Some((block, next_child)) = dominator_dfs.last_mut() {
            let block = *block;
            let child = dominator_children[block].get(*next_child).copied();
            if let Some(child) = child {
                *next_child += 1;
                entry[child] = timer;
                timer += 1;
                dominator_dfs.push((child, 0));
            } else {
                exit[block] = timer;
                dominator_dfs.pop();
            }
        }
    }
    let mut reachable = vec![false; count];
    for &block in &rpo_order {
        reachable[block] = true;
    }
    DominatorIntervals {
        entry,
        exit,
        reachable,
    }
}

/// Inlines direct calls to small single-block pure functions at the IR level.
///
/// A callee is eligible when it only loads its parameters, constants, and
/// binary/unary arithmetic before returning. Any other callee (globals,
/// calls, side effects, multi-block control flow) is refused so the caller
/// keeps its original error/behaviour path through the interpreter.
fn inline_direct_calls(
    function: &mut IrFunction,
    main_block: &crate::bytecode::format::Block,
    constants: &[Constant],
    spans: &mut Vec<Span>,
    inline_offsets: &mut BTreeMap<u32, u32>,
    helper_names: &BTreeSet<String>,
) -> std::result::Result<(), JitError> {
    let declarations = declaration_sites(function, constants);
    let dominators = dominator_intervals(function);
    let mut next_value = function.value_count;
    for block_index in 0..function.blocks.len() {
        let block_id = function.blocks[block_index].id;
        let old = std::mem::take(&mut function.blocks[block_index].instructions);
        let mut replacement = Vec::with_capacity(old.len());
        for (instruction_index, instruction) in old.into_iter().enumerate() {
            let call_offset = instruction.offset;
            let (call_line, call_column) = main_block
                .code
                .get(call_offset as usize)
                .map(|site| (site.line, site.column))
                .unwrap_or((0, 0));
            let call_result = instruction.result;
            let (name, args) = match &instruction.op {
                IrOp::Call { name, args } => (*name, args.clone()),
                _ => {
                    replacement.push(instruction);
                    continue;
                }
            };
            let callee_name = match constants.get(name as usize) {
                Some(Constant::Text(text)) => text.clone(),
                _ => {
                    return Err(JitError::InvalidIr(format!(
                        "direct call at offset {call_offset} does not name a text constant"
                    )))
                }
            };
            let dominates_call = declarations.get(&callee_name).is_some_and(|sites| {
                matches!(sites.as_slice(), [site]
                    if dominators.dominates(site.block, block_id)
                        && (site.block != block_id || site.store_index < instruction_index))
            });
            if !dominates_call {
                return Err(JitError::UnsupportedOperation(format!(
                    "direct call to '{callee_name}' at offset {call_offset} is not dominated by the declaration of '{callee_name}'"
                )));
            }
            let Some(callee_block) = find_direct_callee(main_block, &callee_name) else {
                return Err(JitError::UnsupportedOperation(format!(
                    "direct call to '{callee_name}' at offset {call_offset} has no inlinable declaration"
                )));
            };
            if callee_block.arity as usize != args.len() {
                return Err(JitError::UnsupportedOperation(format!(
                    "direct call to '{callee_name}' at offset {call_offset} passes {} argument(s), expected {}",
                    args.len(),
                    callee_block.arity
                )));
            }
            if helper_names.contains(&callee_name) {
                // Keep the Call op: the native/portable backends dispatch it to
                // the compiled helper routine (including recursive calls).
                replacement.push(instruction);
                continue;
            }
            let callee = lower_block(callee_block, constants).map_err(|_| {
                JitError::UnsupportedOperation(format!(
                    "'{callee_name}' at offset {call_offset} is not a pure inlineable function"
                ))
            })?;
            let site = InlineCallSite {
                offset: call_offset,
                line: call_line,
                column: call_column,
                result: call_result,
            };
            let inlined = {
                let mut emit = InlineEmitter {
                    spans: &mut *spans,
                    inline_offsets: &mut *inline_offsets,
                    next_value: &mut next_value,
                };
                inline_callee_body(callee_block, &callee, &args, site, constants, &mut emit)
            };
            let inlined = inlined.ok_or_else(|| {
                JitError::UnsupportedOperation(format!(
                    "'{callee_name}' at offset {call_offset} is not a pure inlineable function"
                ))
            })?;
            replacement.extend(inlined);
        }
        function.blocks[block_index].instructions = replacement;
    }
    function.value_count = next_value;
    prune_function_declarations(function, constants, helper_names)?;
    Ok(())
}

/// Removes the binding `STORE` of a top-level function declaration whose
/// value is only ever used through inlined direct calls.
///
/// The declaration itself stays as an unused definition so SSA value ids stay
/// dense and valid. It runs as a no-op marker, and because the name is never
/// written into the native variable table, an OSR bailout leaves the VM's
/// existing function binding intact.
fn prune_function_declarations(
    function: &mut IrFunction,
    constants: &[Constant],
    helper_names: &BTreeSet<String>,
) -> std::result::Result<(), JitError> {
    let mut removals: BTreeSet<(usize, usize)> = BTreeSet::new();
    for (block_index, block) in function.blocks.iter().enumerate() {
        for (instruction_index, instruction) in block.instructions.iter().enumerate() {
            let name = match &instruction.op {
                IrOp::DefFunction { name, .. } => name,
                _ => continue,
            };
            let Some(result) = instruction.result else {
                return Err(JitError::InvalidIr(format!(
                    "function declaration '{name}' at offset {} has no result value",
                    instruction.offset
                )));
            };
            let store_index = instruction_index + 1;
            let paired = block.instructions.get(store_index).is_some_and(|next| {
                matches!(
                    &next.op,
                    IrOp::Store { name: name_const, value }
                        if *value == result
                            && matches!(
                                constants.get(*name_const as usize),
                                Some(Constant::Text(text)) if text == name
                            )
                )
            });
            if !paired {
                return Err(JitError::UnsupportedOperation(format!(
                    "function declaration '{name}' at offset {} is not used only as a direct call",
                    instruction.offset
                )));
            }
            if value_used_outside(function, result, (block_index, store_index)) {
                return Err(JitError::UnsupportedOperation(format!(
                    "function value '{name}' at offset {} is observed as a value",
                    instruction.offset
                )));
            }
            if name_referenced_outside(
                function,
                constants,
                name,
                (block_index, store_index),
                helper_names,
            ) {
                return Err(JitError::UnsupportedOperation(format!(
                    "function binding '{name}' at offset {} is observed as a value",
                    instruction.offset
                )));
            }
            removals.insert((block_index, store_index));
        }
    }
    if !removals.is_empty() {
        for (block_index, block) in function.blocks.iter_mut().enumerate() {
            let mut keep = Vec::with_capacity(block.instructions.len());
            for (instruction_index, instruction) in block.instructions.drain(..).enumerate() {
                if !removals.contains(&(block_index, instruction_index)) {
                    keep.push(instruction);
                }
            }
            block.instructions = keep;
        }
    }
    Ok(())
}

fn ir_op_operands(op: &IrOp) -> Vec<ValueId> {
    match op {
        IrOp::Nop
        | IrOp::Const(_)
        | IrOp::Load { .. }
        | IrOp::DefFunction { .. }
        | IrOp::DropBinding(_)
        | IrOp::Parameter(_)
        | IrOp::StoreLoopVariable(_) => Vec::new(),
        IrOp::Copy(value)
        | IrOp::Store { value, .. }
        | IrOp::DeclareConst { value, .. }
        | IrOp::Pop(value)
        | IrOp::Say(value)
        | IrOp::Print(value)
        | IrOp::Unary { operand: value, .. }
        | IrOp::LoadProperty { object: value, .. } => vec![*value],
        IrOp::Binary { left, right, .. } => vec![*left, *right],
        IrOp::Index { object, index } => vec![*object, *index],
        IrOp::SetProperty { object, value, .. } => vec![*object, *value],
        IrOp::Call { args, .. }
        | IrOp::LoopSetup { operands: args, .. }
        | IrOp::IterSetup { operands: args, .. }
        | IrOp::BuildList { operands: args }
        | IrOp::BuildRecord { operands: args }
        | IrOp::BuildText { operands: args } => args.clone(),
        IrOp::IterNext { .. } => Vec::new(),
    }
}

fn value_used_outside(function: &IrFunction, value: ValueId, skip: (usize, usize)) -> bool {
    for (block_index, block) in function.blocks.iter().enumerate() {
        for phi in &block.phis {
            if phi.inputs.iter().any(|(_, input)| *input == value) {
                return true;
            }
        }
        for (instruction_index, instruction) in block.instructions.iter().enumerate() {
            if (block_index, instruction_index) == skip {
                continue;
            }
            if ir_op_operands(&instruction.op).contains(&value) {
                return true;
            }
        }
        match &block.terminator {
            IrTerminator::Jump(_) => {}
            IrTerminator::Branch { condition, .. } if *condition == value => return true,
            IrTerminator::Return(Some(returned)) if *returned == value => return true,
            _ => {}
        }
    }
    false
}

fn value_used_in_function(function: &IrFunction, value: ValueId) -> bool {
    value_used_outside(function, value, (usize::MAX, usize::MAX))
}

fn name_referenced_outside(
    function: &IrFunction,
    constants: &[Constant],
    name: &str,
    skip: (usize, usize),
    helper_names: &BTreeSet<String>,
) -> bool {
    let matches_name = |constant: u32| {
        matches!(
            constants.get(constant as usize),
            Some(Constant::Text(text)) if text == name
        )
    };
    for (block_index, block) in function.blocks.iter().enumerate() {
        for (instruction_index, instruction) in block.instructions.iter().enumerate() {
            if (block_index, instruction_index) == skip {
                continue;
            }
            let referenced = match &instruction.op {
                IrOp::Load { name: constant, .. }
                | IrOp::Store { name: constant, .. }
                | IrOp::DeclareConst { name: constant, .. }
                | IrOp::DropBinding(constant)
                | IrOp::StoreLoopVariable(constant) => matches_name(*constant),
                IrOp::Call { name: constant, .. } => {
                    matches_name(*constant) && !helper_names.contains(name)
                }
                _ => false,
            };
            if referenced {
                return true;
            }
        }
    }
    false
}

fn find_direct_callee<'a>(
    main_block: &'a crate::bytecode::format::Block,
    name: &str,
) -> Option<&'a crate::bytecode::format::Block> {
    let mut found: Option<&crate::bytecode::format::Block> = None;
    for block in &main_block.blocks {
        if block.kind == crate::bytecode::BlockKind::Function && block.name == name {
            if found.is_some() {
                return None;
            }
            found = Some(block);
        }
    }
    found
}

/// Finds the pure recursive/multi-block function set that must be compiled as
/// native helper routines rather than inlined at each call site.
fn collect_native_helpers(
    main_block: &crate::bytecode::format::Block,
    constants: &[Constant],
) -> std::result::Result<Vec<NativeHelper>, JitError> {
    let mut blocks: BTreeMap<String, &crate::bytecode::format::Block> = BTreeMap::new();
    let mut duplicate = BTreeSet::new();
    for block in &main_block.blocks {
        if block.kind != crate::bytecode::BlockKind::Function {
            continue;
        }
        if blocks.insert(block.name.clone(), block).is_some() {
            duplicate.insert(block.name.clone());
        }
    }
    for name in duplicate {
        blocks.remove(&name);
    }
    if blocks.is_empty() {
        return Ok(Vec::new());
    }
    let call_targets = |block: &crate::bytecode::format::Block| -> BTreeSet<String> {
        let mut targets = BTreeSet::new();
        for instruction in &block.code {
            if instruction.opcode == Opcode::Call {
                if let Some(Constant::Text(name)) = constants.get(instruction.arg as usize) {
                    targets.insert(name.clone());
                }
            }
        }
        targets
    };
    let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (name, block) in &blocks {
        let targets = call_targets(block)
            .into_iter()
            .filter(|target| blocks.contains_key(target))
            .collect();
        graph.insert(name.clone(), targets);
    }
    // A function is recursive when it can reach itself through direct calls.
    let mut recursive = BTreeSet::new();
    for start in graph.keys() {
        let mut seen = BTreeSet::new();
        let mut stack: Vec<String> = graph
            .get(start)
            .map(|edges| edges.iter().cloned().collect())
            .unwrap_or_default();
        while let Some(node) = stack.pop() {
            if node == *start {
                recursive.insert(start.clone());
                break;
            }
            if !seen.insert(node.clone()) {
                continue;
            }
            if let Some(edges) = graph.get(&node) {
                stack.extend(edges.iter().cloned());
            }
        }
    }
    if recursive.is_empty() {
        return Ok(Vec::new());
    }
    // Include every function reachable from a recursive body so nested pure
    // helpers can be called from native frames too.
    let mut helper_names = recursive;
    let mut changed = true;
    while changed {
        changed = false;
        for name in helper_names.clone() {
            if let Some(targets) = graph.get(&name) {
                for target in targets {
                    if blocks.contains_key(target) && helper_names.insert(target.clone()) {
                        changed = true;
                    }
                }
            }
        }
    }
    let mut helpers = Vec::with_capacity(helper_names.len());
    for name in &helper_names {
        let block = blocks
            .get(name)
            .copied()
            .ok_or_else(|| JitError::InvalidIr(format!("helper function '{name}' disappeared")))?;
        helpers.push(build_native_helper(block, constants, &helper_names)?);
    }
    Ok(helpers)
}

fn build_native_helper(
    block: &crate::bytecode::format::Block,
    constants: &[Constant],
    helper_names: &BTreeSet<String>,
) -> std::result::Result<NativeHelper, JitError> {
    let name = block.name.clone();
    let (mut function, _) =
        lower_block_with_calls_with_stack_layout(block, constants).map_err(|error| {
            JitError::UnsupportedOperation(format!(
                "'{name}' is not a pure native helper function: {error}"
            ))
        })?;
    let arity = block.params.len();
    if block.arity as usize != arity {
        return Err(JitError::UnsupportedOperation(format!(
            "'{name}' declares arity {} but has {} parameter name(s)",
            block.arity, arity
        )));
    }
    let max_phis = function
        .blocks
        .iter()
        .map(|ir_block| ir_block.phis.len())
        .max()
        .unwrap_or(0);
    let base = function.value_count + max_phis as u32;
    let arg_slots: Vec<ValueId> = (0..arity).map(|index| base + index as u32).collect();
    let param_index = |name_const: u32| -> Option<usize> {
        let Constant::Text(text) = constants.get(name_const as usize)? else {
            return None;
        };
        block.params.iter().position(|param| param == text)
    };
    for ir_block in &mut function.blocks {
        let has_back_edge = match &ir_block.terminator {
            IrTerminator::Jump(target) => *target <= ir_block.id,
            IrTerminator::Branch {
                if_true, if_false, ..
            } => *if_true <= ir_block.id || *if_false <= ir_block.id,
            IrTerminator::Return(_) => false,
        };
        if has_back_edge {
            return Err(JitError::UnsupportedOperation(format!(
                "'{name}' contains a loop, which the recursive native helper subset does not support"
            )));
        }
        for instruction in &mut ir_block.instructions {
            match &instruction.op {
                IrOp::Load {
                    name: name_const,
                    receiver,
                } => {
                    if *receiver {
                        return Err(JitError::UnsupportedOperation(format!(
                            "'{name}' reads a property receiver, not a pure parameter"
                        )));
                    }
                    let parameter = param_index(*name_const).ok_or_else(|| {
                        JitError::UnsupportedOperation(format!(
                            "'{name}' reads non-parameter global state"
                        ))
                    })?;
                    instruction.op = IrOp::Parameter(parameter as u32);
                }
                IrOp::DropBinding(name_const) => {
                    if param_index(*name_const).is_none() {
                        return Err(JitError::UnsupportedOperation(format!(
                            "'{name}' drops a non-parameter binding"
                        )));
                    }
                    instruction.op = IrOp::Nop;
                }
                IrOp::Const(index) => {
                    reject_non_finite_constant(constants, *index, instruction.offset)?;
                }
                IrOp::Nop
                | IrOp::Copy(_)
                | IrOp::Binary { .. }
                | IrOp::Unary { .. }
                | IrOp::Pop(_) => {}
                IrOp::Call { name: target, .. } => {
                    let target_name = match constants.get(*target as usize) {
                        Some(Constant::Text(text)) => text.as_str(),
                        _ => "",
                    };
                    if !helper_names.contains(target_name) {
                        return Err(JitError::UnsupportedOperation(format!(
                            "'{name}' calls non-helper function '{target_name}'"
                        )));
                    }
                }
                _ => {
                    return Err(JitError::UnsupportedOperation(format!(
                        "'{name}' contains an operation outside the pure recursive native subset"
                    )));
                }
            }
        }
    }
    verify_function(&function).map_err(|error| match error {
        LowerError::Verification(message) => JitError::InvalidIr(message),
        other => JitError::from(other),
    })?;
    let source_spans: Vec<Span> = block
        .code
        .iter()
        .map(|instruction| Span::new(instruction.line as usize, instruction.column as usize))
        .collect();
    let statement_offsets: Vec<u32> = block
        .code
        .iter()
        .enumerate()
        .filter(|(_, instruction)| {
            instruction.opcode == Opcode::Nop
                && instruction.arg == crate::bytecode::STATEMENT_MARKER
        })
        .map(|(offset, _)| offset as u32)
        .collect();
    Ok(NativeHelper {
        name,
        arity,
        arg_slots,
        function,
        max_phis,
        source_spans,
        statement_offsets,
    })
}

/// Appends helper source spans and remaps all helper offsets into the same
/// synthetic offset space used by inlined instructions.
fn remap_native_helpers(helpers: &mut [NativeHelper], spans: &mut Vec<Span>) {
    for helper in helpers {
        let base = spans.len() as u32;
        spans.extend(helper.source_spans.iter().copied());
        let mut remapped_statements = Vec::with_capacity(helper.statement_offsets.len());
        for offset in &helper.statement_offsets {
            remapped_statements.push(base + *offset);
        }
        helper.statement_offsets = remapped_statements;
        for block in &mut helper.function.blocks {
            block.offset += base;
            for instruction in &mut block.instructions {
                instruction.offset += base;
            }
        }
    }
}

/// Metadata for the direct call being expanded by [`inline_callee_body`].
#[derive(Clone, Copy)]
struct InlineCallSite {
    offset: u32,
    line: u32,
    column: u32,
    result: Option<ValueId>,
}

/// Mutable tables shared by every inlined instruction emission.
struct InlineEmitter<'a> {
    spans: &'a mut Vec<Span>,
    inline_offsets: &'a mut BTreeMap<u32, u32>,
    next_value: &'a mut u32,
}

impl InlineEmitter<'_> {
    fn value_for(&mut self, original: ValueId, returned: ValueId, site: InlineCallSite) -> ValueId {
        if original == returned {
            if let Some(result) = site.result {
                return result;
            }
        }
        let fresh = *self.next_value;
        *self.next_value += 1;
        fresh
    }

    fn push(
        &mut self,
        out: &mut Vec<crate::bytecode::ir::IrInstruction>,
        site: InlineCallSite,
        line: u32,
        column: u32,
        result: Option<ValueId>,
        op: IrOp,
    ) {
        let offset = self.spans.len() as u32;
        self.spans
            .push(Span::new(line.max(1) as usize, column.max(1) as usize));
        self.inline_offsets.insert(offset, site.offset);
        out.push(crate::bytecode::ir::IrInstruction { offset, result, op });
    }
}

fn inline_callee_body(
    callee_block: &crate::bytecode::format::Block,
    callee: &IrFunction,
    args: &[ValueId],
    site: InlineCallSite,
    constants: &[Constant],
    emit: &mut InlineEmitter<'_>,
) -> Option<Vec<crate::bytecode::ir::IrInstruction>> {
    let block = callee.blocks.first()?;
    // Lowering anchors a block start just past a trailing `RETURN`, leaving
    // unreachable empty blocks after the live body. Accept those dead blocks
    // but still refuse any real control flow beyond the single return block.
    if callee.blocks.iter().skip(1).any(|dead| {
        !dead.phis.is_empty()
            || !dead.instructions.is_empty()
            || !matches!(dead.terminator, IrTerminator::Return(None))
    }) {
        return None;
    }
    if !block.phis.is_empty() {
        return None;
    }
    let returned = match block.terminator {
        IrTerminator::Return(Some(value)) => value,
        _ => return None,
    };
    let param_index = |name_const: u32| -> Option<usize> {
        let Some(Constant::Text(name)) = constants.get(name_const as usize) else {
            return None;
        };
        callee_block.params.iter().position(|param| param == name)
    };
    let mut map: BTreeMap<ValueId, ValueId> = BTreeMap::new();
    let mut dropped_params: BTreeSet<usize> = BTreeSet::new();
    let mut out = Vec::new();
    let position_for = |offset: u32| {
        callee_block
            .code
            .get(offset as usize)
            .map(|instruction| (instruction.line, instruction.column))
            .unwrap_or((site.line, site.column))
    };
    let mut return_position = (site.line, site.column);
    for instruction in &block.instructions {
        let original = instruction.result;
        let (line, column) = position_for(instruction.offset);
        match &instruction.op {
            IrOp::Nop => {}
            IrOp::DropBinding(name) => {
                // Releasing a parameter binding is accepted only while that
                // binding is never read again: a later `Load` would error on
                // the VM as an unknown variable, so the callee cannot be
                // inlined as if the caller's argument were still bound.
                let index = param_index(*name)?;
                dropped_params.insert(index);
            }
            IrOp::Load { name, .. } => {
                let index = param_index(*name)?;
                if dropped_params.contains(&index) {
                    return None;
                }
                let argument = *args.get(index)?;
                let result = original?;
                map.insert(result, argument);
                return_position = (line, column);
            }
            IrOp::Const(index) => {
                let result = original?;
                let mapped = emit.value_for(result, returned, site);
                emit.push(
                    &mut out,
                    site,
                    line,
                    column,
                    Some(mapped),
                    IrOp::Const(*index),
                );
                map.insert(result, mapped);
                return_position = (line, column);
            }
            IrOp::Binary {
                opcode,
                left,
                right,
            } => {
                let result = original?;
                let left = *map.get(left)?;
                let right = *map.get(right)?;
                let mapped = emit.value_for(result, returned, site);
                emit.push(
                    &mut out,
                    site,
                    line,
                    column,
                    Some(mapped),
                    IrOp::Binary {
                        opcode: *opcode,
                        left,
                        right,
                    },
                );
                map.insert(result, mapped);
                return_position = (line, column);
            }
            IrOp::Unary { opcode, operand } => {
                let result = original?;
                let operand = *map.get(operand)?;
                let mapped = emit.value_for(result, returned, site);
                emit.push(
                    &mut out,
                    site,
                    line,
                    column,
                    Some(mapped),
                    IrOp::Unary {
                        opcode: *opcode,
                        operand,
                    },
                );
                map.insert(result, mapped);
                return_position = (line, column);
            }
            IrOp::Pop(_) => {}
            _ => return None,
        }
    }
    let mapped_return = *map.get(&returned)?;
    if let Some(expected) = site.result {
        if mapped_return != expected {
            emit.push(
                &mut out,
                site,
                return_position.0,
                return_position.1,
                Some(expected),
                IrOp::Copy(mapped_return),
            );
        }
    }
    Some(out)
}

/// Computes the SSA values that must stay rooted when each loop header
/// recycles unboxed float slots.
///
/// A float slot is only reused after every variable binding, every live SSA
/// value, and the constant pool have been scanned for tags that still point at
/// it. Only blocks that are the target of a back edge (loop headers) need a
/// live set: executing a loop is the only way a run can allocate an unbounded
/// number of float values.
fn compute_recycle_live_sets(function: &IrFunction) -> Vec<Option<Box<[ValueId]>>> {
    let block_count = function.blocks.len();
    let mut loop_headers = BTreeSet::new();
    for block in &function.blocks {
        let mut mark_edge = |target: BlockId| {
            if target <= block.id && (target as usize) < block_count {
                loop_headers.insert(target);
            }
        };
        match &block.terminator {
            IrTerminator::Jump(target) => mark_edge(*target),
            IrTerminator::Branch {
                if_true, if_false, ..
            } => {
                mark_edge(*if_true);
                mark_edge(*if_false);
            }
            IrTerminator::Return(_) => {}
        }
    }
    if loop_headers.is_empty() {
        return vec![None; block_count];
    }

    let mut defs: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); block_count];
    let mut upward_uses: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); block_count];
    for (block_index, block) in function.blocks.iter().enumerate() {
        for phi in &block.phis {
            defs[block_index].insert(phi.result);
        }
        for instruction in &block.instructions {
            for operand in ir_op_operands(&instruction.op) {
                if !defs[block_index].contains(&operand) {
                    upward_uses[block_index].insert(operand);
                }
            }
            if let Some(result) = instruction.result {
                defs[block_index].insert(result);
            }
        }
        match &block.terminator {
            IrTerminator::Jump(_) => {}
            IrTerminator::Branch { condition, .. } => {
                if !defs[block_index].contains(condition) {
                    upward_uses[block_index].insert(*condition);
                }
            }
            IrTerminator::Return(Some(value)) => {
                if !defs[block_index].contains(value) {
                    upward_uses[block_index].insert(*value);
                }
            }
            IrTerminator::Return(None) => {}
        }
    }

    let mut live_in: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); block_count];
    loop {
        let mut changed = false;
        for block_index in (0..block_count).rev() {
            let block = &function.blocks[block_index];
            let mut live_out: BTreeSet<ValueId> = BTreeSet::new();
            let add_successor = |target: BlockId, live_out: &mut BTreeSet<ValueId>| {
                if let Some(succ) = function.blocks.get(target as usize) {
                    if let Some(succ_live) = live_in.get(target as usize) {
                        live_out.extend(succ_live.iter().copied());
                    }
                    for phi in &succ.phis {
                        if let Some((_, input)) =
                            phi.inputs.iter().find(|(pred, _)| *pred == block.id)
                        {
                            live_out.insert(*input);
                        }
                    }
                }
            };
            match &block.terminator {
                IrTerminator::Jump(target) => add_successor(*target, &mut live_out),
                IrTerminator::Branch {
                    if_true, if_false, ..
                } => {
                    add_successor(*if_true, &mut live_out);
                    add_successor(*if_false, &mut live_out);
                }
                IrTerminator::Return(_) => {}
            }
            let mut new_live = upward_uses[block_index].clone();
            for value in live_out {
                if !defs[block_index].contains(&value) {
                    new_live.insert(value);
                }
            }
            if new_live != live_in[block_index] {
                live_in[block_index] = new_live;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut result: Vec<Option<Box<[ValueId]>>> = vec![None; block_count];
    for header in loop_headers {
        let block = &function.blocks[header as usize];
        let mut live = live_in[header as usize].clone();
        // Phi results are already installed in the value table when the
        // header is entered, so they are roots even though they are defs of
        // the header block.
        for phi in &block.phis {
            live.insert(phi.result);
        }
        result[header as usize] = Some(live.into_iter().collect::<Vec<_>>().into_boxed_slice());
    }
    result
}

/// Compiles one bytecode block with the default backend for this target,
/// keeping its source lines and loop metadata for OSR and error spans.
pub fn compile_block(
    block: &crate::bytecode::format::Block,
    constants: &[Constant],
) -> std::result::Result<NativeProgram, JitError> {
    compile_block_with_backend(block, constants, default_backend())
}

/// Compiles one bytecode block with an explicitly selected backend.
pub fn compile_block_with_backend(
    block: &crate::bytecode::format::Block,
    constants: &[Constant],
    backend: BackendKind,
) -> std::result::Result<NativeProgram, JitError> {
    let (mut function, stack_layout) = lower_block_with_calls_with_stack_layout(block, constants)?;
    let mut spans: Vec<Span> = block
        .code
        .iter()
        .map(|instruction| Span::new(instruction.line as usize, instruction.column as usize))
        .collect();
    let mut helpers = collect_native_helpers(block, constants)?;
    let helper_names: BTreeSet<String> = helpers.iter().map(|helper| helper.name.clone()).collect();
    let mut inline_offsets = BTreeMap::new();
    inline_direct_calls(
        &mut function,
        block,
        constants,
        &mut spans,
        &mut inline_offsets,
        &helper_names,
    )?;
    remap_native_helpers(&mut helpers, &mut spans);
    let loop_sites = crate::bytecode::format::loop_sites(block);
    compile_internal(
        &function,
        constants,
        backend,
        CompileSource {
            spans: Some(spans),
            source: Some(&block.code),
            source_sites: Some(&loop_sites),
            stack_layout: Some(stack_layout),
            inline_offsets,
        },
        helpers,
    )
}

/// Compiles a verified IR function with the default backend for this target.
///
/// The function's block table must be ordered so that `blocks[i].id == i`;
/// [`crate::bytecode::ir::verify_function`] enforces this invariant and the
/// native backends index blocks directly by their ids.
pub fn compile_function(
    function: &IrFunction,
    constants: &[Constant],
) -> std::result::Result<NativeProgram, JitError> {
    compile_function_with_backend(function, constants, default_backend())
}

fn default_backend() -> BackendKind {
    if BackendKind::native_supported() {
        BackendKind::X86_64Native
    } else {
        BackendKind::Portable
    }
}

/// Compiles a verified IR function with an explicitly selected backend.
///
/// The direct-call inliner only runs for source-backed lowering through
/// [`compile_block`] / [`compile_chunk_with_backend`]. A hand-built IR function
/// that still contains [`IrOp::Call`] is rejected here rather than reaching the
/// backend without having gone through inlining.
pub fn compile_function_with_backend(
    function: &IrFunction,
    constants: &[Constant],
    backend: BackendKind,
) -> std::result::Result<NativeProgram, JitError> {
    for block in &function.blocks {
        for instruction in &block.instructions {
            if matches!(instruction.op, IrOp::Call { .. }) {
                return Err(JitError::UnsupportedOperation(
                    "lower through compile_block/compile_chunk for call inlining".to_string(),
                ));
            }
        }
    }
    compile_internal(
        function,
        constants,
        backend,
        CompileSource::none(),
        Vec::new(),
    )
}

/// Source-level metadata attached to a compiled function when it comes from a
/// lowered bytecode block rather than a hand-built IR function.
struct CompileSource<'a> {
    spans: Option<Vec<Span>>,
    source: Option<&'a [Instruction]>,
    source_sites: Option<&'a [LoopSite]>,
    stack_layout: Option<Vec<Vec<ValueId>>>,
    inline_offsets: BTreeMap<u32, u32>,
}

impl CompileSource<'_> {
    fn none() -> Self {
        Self {
            spans: None,
            source: None,
            source_sites: None,
            stack_layout: None,
            inline_offsets: BTreeMap::new(),
        }
    }
}

fn compile_internal(
    function: &IrFunction,
    constants: &[Constant],
    backend: BackendKind,
    meta: CompileSource<'_>,
    helpers: Vec<NativeHelper>,
) -> std::result::Result<NativeProgram, JitError> {
    if backend == BackendKind::X86_64Native && !BackendKind::native_supported() {
        return Err(JitError::UnsupportedPlatform(
            "native x86-64 code is only enabled on unix x86-64 targets".to_string(),
        ));
    }
    let CompileSource {
        spans,
        source,
        source_sites,
        stack_layout,
        inline_offsets,
    } = meta;
    let helper_names: BTreeSet<String> = helpers.iter().map(|helper| helper.name.clone()).collect();
    let helper_statement_offsets: BTreeSet<u32> = helpers
        .iter()
        .flat_map(|helper| helper.statement_offsets.iter().copied())
        .collect();
    let prepared = prepare(
        function,
        constants,
        source,
        source_sites,
        &helper_names,
        helper_statement_offsets,
    )?;
    let recycle_live = compute_recycle_live_sets(function);
    let max_steps = crate::interpreter::resolve_max_steps();
    let max_iterations = crate::interpreter::resolve_max_iterations();
    match backend {
        BackendKind::Portable => Ok(NativeProgram {
            function: function.clone(),
            constants: constants.to_vec(),
            var_names: prepared.var_names,
            name_slots: prepared.name_slots,
            backend: BackendKind::Portable,
            max_phis: prepared.max_phis,
            machine_code: Vec::new(),
            spans,
            stack_layout,
            statement_offsets: prepared.statement_offsets,
            charge_every_instruction: prepared.charge_every_instruction,
            loop_plan: prepared.loop_plan,
            max_steps,
            max_iterations,
            max_call_depth: crate::interpreter::resolve_max_call_depth(),
            inline_offsets,
            recycle_live,
            helpers,
            #[cfg(all(unix, target_arch = "x86_64"))]
            executable: None,
            aot_relocations: Vec::new(),
        }),
        BackendKind::X86_64Native => {
            #[cfg(all(unix, target_arch = "x86_64"))]
            {
                let (machine_code, executable, aot_relocations) =
                    native::compile(function, constants, &prepared, &recycle_live, &helpers)?;
                Ok(NativeProgram {
                    function: function.clone(),
                    constants: constants.to_vec(),
                    var_names: prepared.var_names,
                    name_slots: prepared.name_slots,
                    backend: BackendKind::X86_64Native,
                    max_phis: prepared.max_phis,
                    machine_code,
                    spans,
                    stack_layout,
                    statement_offsets: prepared.statement_offsets,
                    charge_every_instruction: prepared.charge_every_instruction,
                    loop_plan: prepared.loop_plan,
                    max_steps,
                    max_iterations,
                    max_call_depth: crate::interpreter::resolve_max_call_depth(),
                    inline_offsets,
                    recycle_live,
                    helpers,
                    executable: Some(executable),
                    aot_relocations,
                })
            }
            #[cfg(not(all(unix, target_arch = "x86_64")))]
            {
                let _ = (prepared, recycle_live, inline_offsets);
                Err(JitError::UnsupportedPlatform(
                    "native x86-64 code is not available on this target".to_string(),
                ))
            }
        }
    }
}

/// How a supported native loop charges its turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopKind {
    While,
    Repeat,
}

impl LoopKind {
    fn name(self) -> &'static str {
        match self {
            LoopKind::While => "while",
            LoopKind::Repeat => "repeat",
        }
    }
}

/// Which edge of a block a loop-counter reset is attached to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum EdgeKind {
    Jump,
    True,
    False,
}

/// Static loop metadata used to mirror the VM's turn charging and per-loop cap.
#[derive(Debug, Clone, Default)]
pub(crate) struct LoopPlan {
    kinds: Vec<LoopKind>,
    /// Header bytecode offset for each loop index in `kinds`.
    headers: Vec<u32>,
    /// Headers charged on every block entry (post-test `repeat ... until`).
    entry_turns: BTreeMap<BlockId, usize>,
    /// Branch blocks charged on their truthy edge (`while` conditions).
    true_turns: BTreeMap<BlockId, usize>,
    /// Edges that leave a loop (or enter its header from outside) and reset
    /// every counter whose loop region the edge crosses.
    resets: BTreeMap<(BlockId, EdgeKind), Vec<usize>>,
}

/// Shared validation and metadata prepared before either backend.
struct Prepared {
    var_names: Vec<String>,
    name_slots: Vec<Option<usize>>,
    max_phis: usize,
    statement_offsets: BTreeSet<u32>,
    charge_every_instruction: bool,
    loop_plan: LoopPlan,
}

/// Refuses a constant push of `NaN` or an infinity in native code.
///
/// The bytecode VM rejects such a constant when `PUSH_CONST` executes, with a
/// runtime diagnostic at that instruction. The native path materialises every
/// constant eagerly, so it must decline the function at compile time and let
/// the tiered VM report the failure at the exact source position.
fn reject_non_finite_constant(
    constants: &[Constant],
    index: u32,
    offset: u32,
) -> std::result::Result<(), JitError> {
    match constants.get(index as usize) {
        Some(Constant::Number(number)) if !number.is_finite() => {
            Err(JitError::UnsupportedOperation(format!(
                "non-finite number constant {index} at offset {offset} is not supported by the native backend"
            )))
        }
        _ => Ok(()),
    }
}

fn prepare(
    function: &IrFunction,
    constants: &[Constant],
    source: Option<&[Instruction]>,
    source_sites: Option<&[LoopSite]>,
    helper_names: &BTreeSet<String>,
    helper_statement_offsets: BTreeSet<u32>,
) -> std::result::Result<Prepared, JitError> {
    if function.blocks.is_empty() {
        return Err(JitError::InvalidIr(
            "function has no basic blocks".to_string(),
        ));
    }
    if function.value_count as usize > MAX_NATIVE_VALUES {
        return Err(JitError::TooLarge(format!(
            "function reserves {} SSA values, above native limit {MAX_NATIVE_VALUES}",
            function.value_count
        )));
    }
    if function.blocks.len() > MAX_NATIVE_BLOCKS {
        return Err(JitError::TooLarge(format!(
            "function has {} basic blocks, above native limit {MAX_NATIVE_BLOCKS}",
            function.blocks.len()
        )));
    }
    let instruction_count = function.instruction_count();
    if instruction_count > MAX_NATIVE_INSTRUCTIONS {
        return Err(JitError::TooLarge(format!(
            "function has {instruction_count} instruction(s), above native limit {MAX_NATIVE_INSTRUCTIONS}"
        )));
    }
    verify_function(function).map_err(|error| match error {
        LowerError::Verification(message) => JitError::InvalidIr(message),
        other => JitError::from(other),
    })?;

    let value_count = function.value_count;
    let check_value = |value: ValueId, where_: &str| -> std::result::Result<(), JitError> {
        if value >= value_count {
            Err(JitError::InvalidIr(format!(
                "{where_} uses SSA value {value}, but only {value_count} values exist"
            )))
        } else {
            Ok(())
        }
    };
    let check_block = |block: BlockId, where_: &str| -> std::result::Result<(), JitError> {
        if block as usize >= function.blocks.len() {
            Err(JitError::InvalidIr(format!(
                "{where_} targets block {block}, but the function has {} blocks",
                function.blocks.len()
            )))
        } else {
            Ok(())
        }
    };
    let check_constant = |index: u32, offset: u32| -> std::result::Result<&Constant, JitError> {
        constants.get(index as usize).ok_or_else(|| {
            JitError::InvalidIr(format!(
                "constant {index} at offset {offset} is out of range for {} constants",
                constants.len()
            ))
        })
    };
    let check_name = |index: u32, offset: u32| -> std::result::Result<(), JitError> {
        match check_constant(index, offset)? {
            Constant::Text(_) => Ok(()),
            other => Err(JitError::InvalidIr(format!(
                "variable name constant {index} at offset {offset} is {other}, not text"
            ))),
        }
    };

    let mut used_names = BTreeSet::new();
    let mut max_phis = 0usize;
    let mut seen_blocks = vec![false; function.blocks.len()];

    for block in &function.blocks {
        if block.id as usize >= seen_blocks.len() {
            return Err(JitError::InvalidIr(format!(
                "block id {} is outside the block table",
                block.id
            )));
        }
        if seen_blocks[block.id as usize] {
            return Err(JitError::InvalidIr(format!(
                "duplicate block id {}",
                block.id
            )));
        }
        seen_blocks[block.id as usize] = true;
        max_phis = max_phis.max(block.phis.len());
        for phi in &block.phis {
            check_value(phi.result, "phi result")?;
            for &(pred, input) in &phi.inputs {
                check_block(pred, "phi predecessor")?;
                check_value(input, "phi input")?;
            }
        }
        for instruction in &block.instructions {
            if let Some(result) = instruction.result {
                check_value(result, "instruction result")?;
            }
            let offset = instruction.offset;
            match &instruction.op {
                IrOp::Nop | IrOp::Pop(_) | IrOp::Parameter(_) => {}
                IrOp::Copy(value) => check_value(*value, "copy operand")?,
                IrOp::DefFunction { name, .. } => {
                    if let Some(result) = instruction.result {
                        if value_used_in_function(function, result) {
                            return Err(JitError::UnsupportedOperation(format!(
                                "function value '{name}' at offset {offset} is not supported by the native backend"
                            )));
                        }
                    }
                }
                IrOp::Const(index) => {
                    check_constant(*index, offset)?;
                    if matches!(check_constant(*index, offset)?, Constant::Pattern(_)) {
                        return Err(JitError::UnsupportedOperation(format!(
                            "pattern constant {index} is not a runtime value"
                        )));
                    }
                    reject_non_finite_constant(constants, *index, offset)?;
                }
                IrOp::Load { name, .. } => {
                    check_name(*name, offset)?;
                    used_names.insert(*name);
                }
                IrOp::Store { name, value } => {
                    check_name(*name, offset)?;
                    check_value(*value, "store value")?;
                    used_names.insert(*name);
                }
                IrOp::StoreLoopVariable(name) => {
                    if let Some(Constant::Text(text)) = constants.get(*name as usize) {
                        return Err(JitError::UnsupportedOperation(format!(
                            "loop-variable store for '{text}' at offset {offset} has no explicit iterator state in the IR"
                        )));
                    }
                    return Err(JitError::InvalidIr(format!(
                        "loop-variable name constant {name} at offset {offset} is not valid"
                    )));
                }
                IrOp::DropBinding(name) => {
                    check_name(*name, offset)?;
                    used_names.insert(*name);
                }
                IrOp::DeclareConst { name, value } => {
                    check_name(*name, offset)?;
                    check_value(*value, "declared constant value")?;
                    used_names.insert(*name);
                }
                IrOp::Binary {
                    opcode,
                    left,
                    right,
                } => {
                    check_value(*left, "binary left operand")?;
                    check_value(*right, "binary right operand")?;
                    if binary_op_id(*opcode).is_none() {
                        return Err(JitError::UnsupportedOpcode {
                            offset,
                            opcode: *opcode,
                        });
                    }
                }
                IrOp::Unary { opcode, operand } => {
                    check_value(*operand, "unary operand")?;
                    if unary_op_id(*opcode).is_none() {
                        return Err(JitError::UnsupportedOpcode {
                            offset,
                            opcode: *opcode,
                        });
                    }
                }
                IrOp::Call { name, args } => {
                    check_name(*name, offset)?;
                    for value in args {
                        check_value(*value, "call argument")?;
                    }
                    let callee = match constants.get(*name as usize) {
                        Some(Constant::Text(text)) => text.as_str(),
                        _ => "",
                    };
                    if !helper_names.contains(callee) {
                        return Err(JitError::UnsupportedOperation(format!(
                            "direct call at offset {offset} was not inlined into the native function"
                        )));
                    }
                }
                IrOp::Say(value) => check_value(*value, "say operand")?,
                IrOp::Print(_) => {
                    return Err(JitError::UnsupportedOpcode {
                        offset,
                        opcode: Opcode::Print,
                    });
                }
                IrOp::LoopSetup { opcode, .. } => {
                    return Err(JitError::UnsupportedOpcode {
                        offset,
                        opcode: *opcode,
                    });
                }
            }
        }
        match &block.terminator {
            IrTerminator::Jump(target) => check_block(*target, "jump terminator")?,
            IrTerminator::Branch {
                condition,
                if_true,
                if_false,
            } => {
                check_value(*condition, "branch condition")?;
                check_block(*if_true, "branch true edge")?;
                check_block(*if_false, "branch false edge")?;
            }
            IrTerminator::Return(Some(value)) => check_value(*value, "return value")?,
            IrTerminator::Return(None) => {}
        }
    }
    if seen_blocks.iter().any(|seen| !seen) {
        return Err(JitError::InvalidIr(
            "block table does not cover every block id".to_string(),
        ));
    }

    let mut names: BTreeMap<String, usize> = BTreeMap::new();
    for index in &used_names {
        let name = match constants.get(*index as usize) {
            Some(Constant::Text(text)) => text.clone(),
            _ => {
                return Err(JitError::InvalidIr(format!(
                    "variable name constant {index} is not text"
                )))
            }
        };
        let next = names.len();
        names.entry(name).or_insert(next);
    }
    let mut var_names = vec![String::new(); names.len()];
    for (name, slot) in &names {
        var_names[*slot] = name.clone();
    }
    let mut name_slots = vec![None; constants.len()];
    for index in used_names {
        if let Some(Constant::Text(text)) = constants.get(index as usize) {
            name_slots[index as usize] = names.get(text).copied();
        }
    }

    let charge_every_instruction = source.is_none();
    let mut statement_offsets: BTreeSet<u32> = match source {
        Some(code) => code
            .iter()
            .enumerate()
            .filter(|(_, instruction)| {
                instruction.opcode == Opcode::Nop
                    && instruction.arg == crate::bytecode::STATEMENT_MARKER
            })
            .map(|(offset, _)| offset as u32)
            .collect(),
        None => BTreeSet::new(),
    };
    statement_offsets.extend(helper_statement_offsets);

    let mut loop_plan = LoopPlan::default();
    if let Some(sites) = source_sites {
        build_source_loop_plan(function, sites, &mut loop_plan)?;
    } else {
        build_cfg_loop_plan(function, &mut loop_plan);
    }

    Ok(Prepared {
        var_names,
        name_slots,
        max_phis,
        statement_offsets,
        charge_every_instruction,
        loop_plan,
    })
}

/// Builds loop metadata from the chunk's own loop sites, exactly as the
/// bytecode VM does. This keeps loops whose back edge lowered away because the
/// body always exits (for example every path `break`s or returns).
fn build_source_loop_plan(
    function: &IrFunction,
    sites: &[LoopSite],
    plan: &mut LoopPlan,
) -> std::result::Result<(), JitError> {
    let mut seen_headers = BTreeSet::new();
    for site in sites {
        if site.iterator {
            continue;
        }
        let kind = if site.kind == "repeat" {
            LoopKind::Repeat
        } else {
            LoopKind::While
        };
        let header = function
            .blocks
            .iter()
            .find(|block| block.offset == site.top)
            .map(|block| block.id)
            .ok_or_else(|| {
                JitError::UnsupportedOperation(format!(
                    "loop site at offset {} has no matching basic block",
                    site.top
                ))
            })?;
        if !seen_headers.insert(header) {
            continue;
        }
        let region: BTreeSet<BlockId> = function
            .blocks
            .iter()
            .filter(|block| block.offset >= site.top && block.offset <= site.back_edge)
            .map(|block| block.id)
            .collect();
        add_loop(function, plan, kind, header, &region);
    }
    Ok(())
}

/// Builds loop metadata for source-less IR by finding natural loops from its
/// CFG back edges.
fn build_cfg_loop_plan(function: &IrFunction, plan: &mut LoopPlan) {
    let mut predecessors: Vec<Vec<BlockId>> = vec![Vec::new(); function.blocks.len()];
    for block in &function.blocks {
        match &block.terminator {
            IrTerminator::Jump(target) => {
                if let Some(list) = predecessors.get_mut(*target as usize) {
                    list.push(block.id);
                }
            }
            IrTerminator::Branch {
                if_true, if_false, ..
            } => {
                for &target in &[*if_true, *if_false] {
                    if let Some(list) = predecessors.get_mut(target as usize) {
                        if !list.contains(&block.id) {
                            list.push(block.id);
                        }
                    }
                }
            }
            IrTerminator::Return(_) => {}
        }
    }

    let mut back_sources: BTreeMap<BlockId, BTreeSet<BlockId>> = BTreeMap::new();
    for block in &function.blocks {
        match &block.terminator {
            IrTerminator::Jump(target) => {
                if *target <= block.id {
                    back_sources.entry(*target).or_default().insert(block.id);
                }
            }
            IrTerminator::Branch {
                if_true, if_false, ..
            } => {
                for &target in &[*if_true, *if_false] {
                    if target <= block.id {
                        back_sources.entry(target).or_default().insert(block.id);
                    }
                }
            }
            IrTerminator::Return(_) => {}
        }
    }

    for (header, tails) in back_sources {
        let Some(block) = function.blocks.get(header as usize) else {
            continue;
        };
        let mut region = BTreeSet::new();
        region.insert(header);
        for tail in &tails {
            let mut work = vec![*tail];
            while let Some(node) = work.pop() {
                if node == header {
                    continue;
                }
                if region.insert(node) {
                    if let Some(list) = predecessors.get(node as usize) {
                        for &pred in list {
                            if !region.contains(&pred) {
                                work.push(pred);
                            }
                        }
                    }
                }
            }
        }
        // A `repeat ... until` closes its turn with a conditional backward
        // edge (`JUMP_IF_FALSE`), while a `while` closes it with an
        // unconditional backward `JUMP`. When the back edge is unconditional,
        // the header is a `while` condition only if its false edge is the one
        // that leaves the region; a header whose condition branches entirely
        // inside the body (for example a `repeat` whose body starts with an
        // `if`) is a post-test loop charged on every header entry.
        let conditional_back_edge = tails.iter().any(|&tail| {
            function
                .blocks
                .get(tail as usize)
                .is_some_and(|tail_block| match &tail_block.terminator {
                    IrTerminator::Branch {
                        if_true, if_false, ..
                    } => *if_true == header || *if_false == header,
                    _ => false,
                })
        });
        let kind = if conditional_back_edge {
            LoopKind::Repeat
        } else {
            match &block.terminator {
                IrTerminator::Branch {
                    if_true, if_false, ..
                } if *if_true != header
                    && *if_false != header
                    && region.contains(if_true)
                    && !region.contains(if_false) =>
                {
                    LoopKind::While
                }
                _ => LoopKind::Repeat,
            }
        };
        add_loop(function, plan, kind, header, &region);
    }
}

fn add_loop(
    function: &IrFunction,
    plan: &mut LoopPlan,
    kind: LoopKind,
    header: BlockId,
    region: &BTreeSet<BlockId>,
) {
    let index = plan.kinds.len();
    plan.kinds.push(kind);
    plan.headers.push(function.blocks[header as usize].offset);
    match kind {
        LoopKind::While => {
            plan.true_turns.insert(header, index);
        }
        LoopKind::Repeat => {
            plan.entry_turns.insert(header, index);
        }
    }
    for block in &function.blocks {
        let from_inside = region.contains(&block.id);
        match &block.terminator {
            IrTerminator::Jump(target) => {
                let to_inside = region.contains(target);
                if (from_inside && !to_inside) || (!from_inside && *target == header) {
                    record_reset(plan, (block.id, EdgeKind::Jump), index);
                }
            }
            IrTerminator::Branch {
                if_true, if_false, ..
            } => {
                for (target, edge) in [(if_true, EdgeKind::True), (if_false, EdgeKind::False)] {
                    let to_inside = region.contains(target);
                    if (from_inside && !to_inside) || (!from_inside && *target == header) {
                        record_reset(plan, (block.id, edge), index);
                    }
                }
            }
            IrTerminator::Return(_) => {}
        }
    }
}

fn record_reset(plan: &mut LoopPlan, key: (BlockId, EdgeKind), index: usize) {
    let entry = plan.resets.entry(key).or_default();
    if !entry.contains(&index) {
        entry.push(index);
    }
}

fn binary_op_id(opcode: Opcode) -> Option<u32> {
    Some(match opcode {
        Opcode::Add => 0,
        Opcode::Sub => 1,
        Opcode::Mul => 2,
        Opcode::Div => 3,
        Opcode::Mod => 4,
        Opcode::Equal => 5,
        Opcode::NotEqual => 6,
        Opcode::Less => 7,
        Opcode::LessEqual => 8,
        Opcode::Greater => 9,
        Opcode::GreaterEqual => 10,
        Opcode::And => 11,
        Opcode::Or => 12,
        Opcode::In => 13,
        _ => return None,
    })
}

fn binary_opcode_from_id(id: u32) -> Option<Opcode> {
    Some(match id {
        0 => Opcode::Add,
        1 => Opcode::Sub,
        2 => Opcode::Mul,
        3 => Opcode::Div,
        4 => Opcode::Mod,
        5 => Opcode::Equal,
        6 => Opcode::NotEqual,
        7 => Opcode::Less,
        8 => Opcode::LessEqual,
        9 => Opcode::Greater,
        10 => Opcode::GreaterEqual,
        11 => Opcode::And,
        12 => Opcode::Or,
        13 => Opcode::In,
        _ => return None,
    })
}

fn binary_op_from_id(id: u32) -> Option<BinaryOp> {
    Some(match id {
        0 => BinaryOp::Add,
        1 => BinaryOp::Sub,
        2 => BinaryOp::Mul,
        3 => BinaryOp::Div,
        4 => BinaryOp::Mod,
        5 => BinaryOp::Equal,
        6 => BinaryOp::NotEqual,
        7 => BinaryOp::Less,
        8 => BinaryOp::LessEqual,
        9 => BinaryOp::Greater,
        10 => BinaryOp::GreaterEqual,
        11 => BinaryOp::And,
        12 => BinaryOp::Or,
        13 => BinaryOp::In,
        _ => return None,
    })
}

fn unary_op_id(opcode: Opcode) -> Option<u32> {
    Some(match opcode {
        Opcode::Neg => 0,
        Opcode::Not => 1,
        _ => return None,
    })
}

fn unary_op_from_id(id: u32) -> Option<UnaryOp> {
    Some(match id {
        0 => UnaryOp::Neg,
        1 => UnaryOp::Not,
        _ => return None,
    })
}

fn encode_int(value: i64) -> i64 {
    (value << 1) | TAG_INT
}

fn inline_int(tag: i64) -> Option<i64> {
    (tag & TAG_INT != 0).then_some(tag >> 1)
}

fn encode_bool(value: bool) -> i64 {
    (i64::from(value) << 3) | TAG_BOOL
}

fn decode_bool(tag: i64) -> Option<bool> {
    (tag & TAG_FLOAT_MASK == TAG_BOOL).then_some((tag >> 3) != 0)
}

/// Decodes an inline integer or an unboxed float tag into an `f64`.
///
/// Returns `None` for any non-number tag and for a malformed float slot, so
/// the caller falls through to the general runtime path and its exact error.
fn numeric_tag_f64(state: &RuntimeState, tag: i64) -> Option<f64> {
    if let Some(integer) = inline_int(tag) {
        return Some(integer as f64);
    }
    if tag & TAG_FLOAT_MASK == TAG_FLOAT {
        return state.float_values.get((tag >> 3) as usize).copied();
    }
    None
}

fn exact_tag_int(number: f64) -> Option<i64> {
    if !number.is_finite() || number.fract() != 0.0 {
        return None;
    }
    if number == 0.0 && number.is_sign_negative() {
        return None;
    }
    if number < MIN_SAFE_INT as f64 || number > MAX_SAFE_INT as f64 {
        return None;
    }
    Some(number as i64)
}

/// Heap-pinned runtime value whose address stays stable as the value table
/// grows.
struct BoxedValue(Box<Value>);

#[repr(C)]
struct RuntimeState {
    error_flag: i64,
    int_fast_path_hits: i64,
    overflow_fallbacks: i64,
    float_fast_path_hits: i64,
    runtime_calls: i64,
    /// Base pointer of `float_values`, read by generated code for inline SSE
    /// load/store of unboxed `f64` operands.
    float_data: *mut f64,
    /// Next unused slot in `float_values`; constants reserve the prefix.
    float_count: i64,
    /// Hard slot cap for unboxed floats, matching the boxed-value limit.
    float_limit: i64,
    /// First dynamic (non-constant) float slot; slot recycling never frees
    /// the constant prefix below this index.
    float_base: i64,
    /// Number of slots available on the recycled float free stack.
    float_free_len: i64,
    /// Base pointer of the fixed-size recycled float slot stack.
    float_free_data: *mut i64,
    /// Dynamic float-slot count at which a loop header should attempt recycle.
    float_recycle_at: i64,
    /// Pointer to the fixed-size per-loop iteration counter table.
    loop_data: *mut usize,
    error: Option<Error>,
    trap: Option<TrapKind>,
    output: Vec<String>,
    output_bytes: usize,
    output_full: bool,
    boxes: Vec<BoxedValue>,
    float_values: Vec<f64>,
    constants: Vec<i64>,
    var_names: Vec<String>,
    var_values: Vec<i64>,
    constant_flags: Vec<u8>,
    constant_flags_ptr: *mut u8,
    steps: usize,
    max_steps: usize,
    max_iterations: usize,
    call_depth: usize,
    max_call_depth: usize,
    loop_iterations: Vec<usize>,
    loop_kinds: Vec<&'static str>,
    return_offset: Option<u32>,
    spans: Option<Vec<Span>>,
    osr_mode: bool,
    deopt: Option<DeoptRequest>,
    /// Backing storage for the recycled float slot stack (preallocated so
    /// `float_free_data` stays valid for the whole run).
    float_free_slots: Vec<i64>,
    /// Generation-mark bitmap used to find live float slots during recycling.
    float_mark: Vec<u32>,
    float_generation: u32,
    /// Number of SSA value slots in the values table (bound for recycling
    /// root scans).
    value_capacity: usize,
    iterators: Vec<Option<NativeSequence>>,
    iterator_iterations: Vec<usize>,
    iterator_kinds: Vec<&'static str>,
}

enum NativeSequence {
    Each { items: SmallList, index: usize },
    Range { current: f64, end: f64, step: f64 },
    Repeat { remaining: i64 },
}

impl NativeSequence {
    fn peek(&self) -> Option<Value> {
        match self {
            NativeSequence::Each { items, index } => items.value_at(*index),
            NativeSequence::Range {
                current, end, step,
            } => {
                if range_has_next(*current, *end, *step) {
                    Some(Value::Number(*current))
                } else {
                    None
                }
            }
            NativeSequence::Repeat { remaining } => {
                if *remaining > 0 {
                    Some(Value::Nothing())
                } else {
                    None
                }
            }
        }
    }

    fn take(&mut self, span: Span) -> RedblueResult<Option<Value>> {
        match self {
            NativeSequence::Each { items, index } => {
                let Some(value) = items.value_at(*index) else {
                    return Ok(None);
                };
                *index += 1;
                Ok(Some(value))
            }
            NativeSequence::Range {
                current, end, step,
            } => {
                if !range_has_next(*current, *end, *step) {
                    return Ok(None);
                }
                let value = *current;
                *current = finite_number(*current + *step, span)?;
                Ok(Some(Value::Number(value)))
            }
            NativeSequence::Repeat { remaining } => {
                if *remaining <= 0 {
                    return Ok(None);
                }
                *remaining -= 1;
                Ok(Some(Value::Nothing()))
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct DeoptRequest {
    offset: u32,
    reason: DeoptReason,
}

impl RuntimeState {
    fn from_program(program: &NativeProgram) -> std::result::Result<Self, JitError> {
        let float_const_slots =
            program
                .constants
                .iter()
                .enumerate()
                .fold(0usize, |slots, (index, constant)| {
                    if let Constant::Number(number) = constant {
                        if index < MAX_NATIVE_FLOATS
                            && number.is_finite()
                            && exact_tag_int(*number).is_none()
                        {
                            return slots.max(index + 1);
                        }
                    }
                    slots
                });
        let initial_float_capacity = if float_const_slots == 0 {
            0
        } else {
            float_const_slots
                .saturating_add(FLOAT_SLOT_RESERVE)
                .min(MAX_NATIVE_FLOATS)
        };
        let mut float_values = vec![0.0f64; initial_float_capacity];
        let float_data = float_values.as_mut_ptr();
        let mut float_free_slots = vec![0i64; initial_float_capacity];
        let float_free_data = float_free_slots.as_mut_ptr();
        let float_mark = vec![0u32; initial_float_capacity];
        let mut iterator_kinds: Vec<&'static str> = Vec::new();
        for block in &program.function.blocks {
            for instruction in &block.instructions {
                if let IrOp::IterSetup {
                    opcode, aux, iterator, ..
                } = &instruction.op
                {
                    let kind = match opcode {
                        Opcode::GetIter => "for each",
                        Opcode::GetRange if *aux == 1 => "repeat",
                        Opcode::GetRange => "for each from",
                        _ => "for each",
                    };
                    let index = *iterator as usize;
                    if index >= iterator_kinds.len() {
                        iterator_kinds.resize(index + 1, "for each");
                    }
                    iterator_kinds[index] = kind;
                }
            }
        }
        let mut state = Self {
            error_flag: 0,
            int_fast_path_hits: 0,
            overflow_fallbacks: 0,
            float_fast_path_hits: 0,
            runtime_calls: 0,
            float_data,
            float_count: float_const_slots as i64,
            float_limit: initial_float_capacity as i64,
            float_base: float_const_slots as i64,
            float_free_len: 0,
            float_free_data,
            float_recycle_at: (float_const_slots as i64 + FLOAT_RECYCLE_BATCH)
                .min(MAX_NATIVE_FLOATS as i64),
            loop_data: std::ptr::null_mut(),
            error: None,
            trap: None,
            output: Vec::new(),
            output_bytes: 0,
            output_full: false,
            boxes: Vec::new(),
            float_values,
            constants: Vec::with_capacity(program.constants.len()),
            var_names: program.var_names.clone(),
            var_values: vec![TAG_UNBOUND; program.var_names.len()],
            constant_flags: vec![0; program.var_names.len()],
            constant_flags_ptr: std::ptr::null_mut(),
            steps: 0,
            max_steps: program.max_steps,
            max_iterations: program.max_iterations,
            call_depth: 0,
            max_call_depth: program.max_call_depth,
            loop_iterations: vec![0; program.loop_plan.kinds.len()],
            loop_kinds: program
                .loop_plan
                .kinds
                .iter()
                .map(|kind| kind.name())
                .collect(),
            return_offset: None,
            spans: program.spans.clone(),
            osr_mode: false,
            deopt: None,
            float_free_slots,
            float_mark,
            float_generation: 0,
            value_capacity: program.function.value_count as usize,
            iterators: (0..iterator_kinds.len()).map(|_| None).collect(),
            iterator_iterations: vec![0; iterator_kinds.len()],
            iterator_kinds,
        };
        let constant_span = state.span_for_offset(0);
        for (index, constant) in program.constants.iter().enumerate() {
            let value = match constant {
                Constant::Number(number) => Value::Number(*number),
                Constant::Text(text) => Value::Text(text.clone()),
                Constant::YesNo(flag) => Value::YesNo(*flag),
                Constant::Nothing => Value::Nothing(),
                Constant::Pattern(_) => {
                    return Err(JitError::UnsupportedOperation(
                        "pattern constant is not a runtime value".to_string(),
                    ))
                }
            };
            let tag = match constant {
                Constant::Number(number)
                    if index < MAX_NATIVE_FLOATS
                        && number.is_finite()
                        && exact_tag_int(*number).is_none() =>
                {
                    let tag = ((index as i64) << 3) | TAG_FLOAT;
                    state.float_values[index] = *number;
                    tag
                }
                _ => state.tag_value_at(value, constant_span),
            };
            state.constants.push(tag);
        }
        if let Some(error) = state.error.take() {
            return Err(JitError::Runtime(error));
        }
        state.loop_data = state.loop_iterations.as_mut_ptr();
        state.constant_flags_ptr = state.constant_flags.as_mut_ptr();
        Ok(state)
    }

    fn declared_constants(&self) -> Vec<String> {
        self.var_names
            .iter()
            .enumerate()
            .filter(|(slot, _)| self.constant_flags.get(*slot).copied().unwrap_or(0) != 0)
            .map(|(_, name)| name.clone())
            .collect()
    }

    fn set_error(&mut self, error: Error) {
        if self.error.is_none() {
            self.error = Some(error);
        }
        self.error_flag = 1;
    }

    fn span_for_offset(&self, offset: u32) -> Span {
        match &self.spans {
            Some(spans) => spans
                .get(offset as usize)
                .copied()
                .unwrap_or_else(Span::unknown),
            None => Span::unknown(),
        }
    }

    fn runtime_error(&mut self, span: Span, message: impl Into<String>) {
        self.set_error(Error::Runtime(message.into(), span));
    }

    fn request_deopt(&mut self, offset: u32, reason: DeoptReason) {
        if self.deopt.is_none() {
            self.deopt = Some(DeoptRequest { offset, reason });
        }
        if self.error.is_none() {
            self.error_flag = 1;
        }
    }

    fn tag_value_at(&mut self, value: Value, span: Span) -> i64 {
        match value.kind() {
            ValueKind::Nothing => return TAG_NOTHING,
            ValueKind::YesNo(flag) => return encode_bool(flag),
            ValueKind::Number(number) => {
                if let Some(integer) = exact_tag_int(number) {
                    return encode_int(integer);
                }
                if number.is_finite() {
                    return self.allocate_float(number, span);
                }
            }
            _ => {}
        }
        if self.boxes.len() >= MAX_NATIVE_BOXES {
            self.set_error(Error::Limit(
                LimitKind::Native,
                format!("Native boxed-value limit of {MAX_NATIVE_BOXES} reached"),
                span,
            ));
            return TAG_NOTHING;
        }
        let boxed = BoxedValue(Box::new(value));
        let pointer = (&*boxed.0) as *const Value as i64;
        self.boxes.push(boxed);
        pointer
    }

    /// Grows the unboxed float tables lazily up to [`MAX_NATIVE_FLOATS`] and
    /// refreshes the pointers read by generated SSE code.
    fn ensure_float_capacity(&mut self, needed: usize) -> bool {
        if needed > MAX_NATIVE_FLOATS {
            return false;
        }
        if needed <= self.float_values.len() {
            return true;
        }
        let current = self.float_values.len();
        let target = current
            .saturating_mul(2)
            .max(needed)
            .clamp(FLOAT_SLOT_RESERVE, MAX_NATIVE_FLOATS);
        if target < needed {
            return false;
        }
        self.float_values.resize(target, 0.0);
        self.float_free_slots.resize(target, 0);
        self.float_mark.resize(target, 0);
        self.float_data = self.float_values.as_mut_ptr();
        self.float_free_data = self.float_free_slots.as_mut_ptr();
        self.float_limit = target as i64;
        true
    }

    /// Reserves an unboxed `f64` slot and returns its tag.
    ///
    /// Loop headers recycle slots that are no longer reachable from variable
    /// bindings, live SSA values, or the constant pool, so a long-running loop
    /// reuses a small bounded number of slots instead of growing to the hard
    /// [`MAX_NATIVE_FLOATS`] cap. A run that genuinely keeps more than the cap
    /// live at once reports a float-slot limit failure.
    fn allocate_float(&mut self, number: f64, span: Span) -> i64 {
        let index = if self.float_free_len > 0 {
            let position = (self.float_free_len - 1) as usize;
            let slot = self.float_free_slots.get(position).copied().unwrap_or(-1);
            self.float_free_len -= 1;
            slot
        } else {
            let index = self.float_count;
            if index < 0 || index as usize >= MAX_NATIVE_FLOATS {
                self.set_error(Error::Limit(
                    LimitKind::Native,
                    format!("Native float-slot limit of {MAX_NATIVE_FLOATS} reached"),
                    span,
                ));
                return TAG_NOTHING;
            }
            if !self.ensure_float_capacity(index as usize + 1) {
                self.set_error(Error::Limit(
                    LimitKind::Native,
                    format!("Native float-slot limit of {MAX_NATIVE_FLOATS} reached"),
                    span,
                ));
                return TAG_NOTHING;
            }
            self.float_count = index + 1;
            index
        };
        if index < 0 || index as usize >= self.float_values.len() {
            self.set_error(Error::Limit(
                LimitKind::Native,
                format!("Native float-slot limit of {MAX_NATIVE_FLOATS} reached"),
                span,
            ));
            return TAG_NOTHING;
        }
        self.float_values[index as usize] = number;
        (index << 3) | TAG_FLOAT
    }

    /// Whether a loop header should rebuild the float free stack now.
    ///
    /// Recycling is deferred while the free stack still has reusable slots and
    /// until the dynamic slot count has grown past the next watermark, instead
    /// of rescanning every binding and live SSA value on every loop turn.
    fn should_recycle_float_slots(&self) -> bool {
        self.float_count > self.float_base
            && self.float_free_len == 0
            && self.float_count >= self.float_recycle_at
    }

    fn maybe_recycle_float_slots(&mut self, values: &[i64], live: &[u32]) {
        if self.should_recycle_float_slots() {
            self.recycle_float_slots(values, live);
        }
    }

    /// Rebuilds the float free stack from slots no longer referenced by a
    /// variable binding, a live SSA value, or the constant pool.
    fn recycle_float_slots(&mut self, values: &[i64], live: &[u32]) {
        if self.float_count <= self.float_base {
            return;
        }
        let generation = self.float_generation.wrapping_add(1);
        let generation = if generation == 0 {
            self.float_mark.fill(0);
            1
        } else {
            generation
        };
        self.float_generation = generation;
        let mark_len = self.float_mark.len().min(self.float_values.len());
        fn mark_tag(mark: &mut [u32], tag: i64, generation: u32) {
            if tag & TAG_FLOAT_MASK == TAG_FLOAT {
                let slot = (tag >> 3) as usize;
                if slot < mark.len() {
                    mark[slot] = generation;
                }
            }
        }
        for &tag in &self.constants {
            mark_tag(&mut self.float_mark, tag, generation);
        }
        for &tag in &self.var_values {
            mark_tag(&mut self.float_mark, tag, generation);
        }
        for &value_id in live {
            if let Some(&tag) = values.get(value_id as usize) {
                mark_tag(&mut self.float_mark, tag, generation);
            }
        }
        let base = self.float_base.max(0) as usize;
        let count = (self.float_count.max(0) as usize).min(mark_len);
        let mut free_len = 0usize;
        if base < count {
            for slot in base..count {
                if self.float_mark[slot] != generation {
                    if let Some(target) = self.float_free_slots.get_mut(free_len) {
                        *target = slot as i64;
                        free_len += 1;
                    }
                }
            }
        }
        self.float_free_len = free_len as i64;
        self.float_recycle_at = self
            .float_count
            .saturating_add(FLOAT_RECYCLE_BATCH)
            .min(MAX_NATIVE_FLOATS as i64);
    }

    fn float_at(&self, tag: i64, span: Span) -> RedblueResult<f64> {
        let slot = (tag >> 3) as usize;
        self.float_values.get(slot).copied().ok_or_else(|| {
            Error::Runtime(
                format!("native code read float slot {slot} outside the float table"),
                span,
            )
        })
    }

    fn decode_value(&self, tag: i64, span: Span) -> RedblueResult<Value> {
        if tag == TAG_NOTHING {
            return Ok(Value::Nothing());
        }
        if tag == TAG_UNBOUND {
            return Err(Error::Runtime(
                "native code read an unbound variable".to_string(),
                span,
            ));
        }
        if let Some(integer) = inline_int(tag) {
            return Ok(Value::Number(integer as f64));
        }
        if tag & TAG_FLOAT_MASK == TAG_FLOAT {
            return Ok(Value::Number(self.float_at(tag, span)?));
        }
        if let Some(flag) = decode_bool(tag) {
            return Ok(Value::YesNo(flag));
        }
        let pointer = tag as *const Value;
        if pointer.is_null() {
            return Err(Error::Runtime(
                "native code produced a null value handle".to_string(),
                span,
            ));
        }
        // SAFETY: every non-integer tag is a pointer into `self.boxes`, whose
        // heap allocations remain stable for the duration of the run.
        let value = unsafe { &*pointer };
        Ok(value.clone())
    }
}

fn binary_runtime(state: &mut RuntimeState, op_id: u32, left: i64, right: i64, span: Span) -> i64 {
    state.runtime_calls += 1;
    let Some(op) = binary_op_from_id(op_id) else {
        state.runtime_error(span, format!("unknown binary operation id {op_id}"));
        return 0;
    };
    let left = match state.decode_value(left, span) {
        Ok(value) => value,
        Err(error) => {
            state.set_error(error);
            return 0;
        }
    };
    let right = match state.decode_value(right, span) {
        Ok(value) => value,
        Err(error) => {
            state.set_error(error);
            return 0;
        }
    };
    match runtime::binary_op(span, &op, left, right) {
        Ok(value) => state.tag_value_at(value, span),
        Err(error) => {
            state.set_error(error);
            0
        }
    }
}

#[allow(dead_code)]
fn binary_guarded_runtime(
    state: &mut RuntimeState,
    op_id: u32,
    left: i64,
    right: i64,
    offset: u32,
    span: Span,
) -> i64 {
    if state.osr_mode && matches!(op_id, 0..=2) {
        let opcode = binary_opcode_from_id(op_id).unwrap_or(Opcode::Add);
        let both_ints = inline_int(left).is_some() && inline_int(right).is_some();
        let reason = if both_ints {
            DeoptReason::NumericRange { opcode }
        } else {
            DeoptReason::TypeMismatch { opcode }
        };
        state.request_deopt(offset, reason);
        return 0;
    }
    binary_runtime(state, op_id, left, right, span)
}

fn unary_runtime(state: &mut RuntimeState, op_id: u32, operand: i64, span: Span) -> i64 {
    state.runtime_calls += 1;
    let Some(op) = unary_op_from_id(op_id) else {
        state.runtime_error(span, format!("unknown unary operation id {op_id}"));
        return 0;
    };
    let value = match state.decode_value(operand, span) {
        Ok(value) => value,
        Err(error) => {
            state.set_error(error);
            return 0;
        }
    };
    match runtime::unary_op(span, &op, value) {
        Ok(value) => state.tag_value_at(value, span),
        Err(error) => {
            state.set_error(error);
            0
        }
    }
}

fn truthy_runtime(state: &mut RuntimeState, value: i64, span: Span) -> i64 {
    if let Some(flag) = decode_bool(value) {
        return i64::from(flag);
    }
    match state.decode_value(value, span) {
        Ok(value) => i64::from(value.is_truthy()),
        Err(error) => {
            state.set_error(error);
            0
        }
    }
}

fn say_runtime(state: &mut RuntimeState, value: i64, span: Span) -> i64 {
    match state.decode_value(value, span) {
        Ok(value) => {
            let line = value.to_string();
            let limit = crate::wasm::MAX_OUTPUT_BYTES;
            let needed = line.len().saturating_add(1);
            if state.output_full || state.output_bytes.saturating_add(needed) > limit {
                state.output_full = true;
                state.set_error(Error::Limit(
                    LimitKind::OutputLimit,
                    format!(
                        "Output past the limit of {limit} bytes: this program said more than the \
                         interpreter will hold"
                    ),
                    span,
                ));
                return 0;
            }
            state.output_bytes += needed;
            state.output.push(line);
            0
        }
        Err(error) => {
            state.set_error(error);
            0
        }
    }
}

fn store_runtime(
    state: &mut RuntimeState,
    value: i64,
    slot: u32,
    declare: bool,
    span: Span,
) -> i64 {
    state.runtime_calls += 1;
    let slot = slot as usize;
    if slot >= state.var_values.len() || slot >= state.var_names.len() {
        state.runtime_error(span, format!("invalid variable slot {slot}"));
        return 0;
    }
    let name = state.var_names[slot].clone();
    if declare {
        if state.constant_flags[slot] != 0 {
            state.runtime_error(span, format!("Constant '{name}' is already declared"));
            return 0;
        }
        state.constant_flags[slot] = 1;
    } else if state.constant_flags[slot] != 0 {
        state.runtime_error(span, format!("Cannot assign to constant '{name}'"));
        return 0;
    }
    state.var_values[slot] = value;
    value
}

fn unknown_var_runtime(state: &mut RuntimeState, slot: u32, span: Span) -> i64 {
    let name = state
        .var_names
        .get(slot as usize)
        .cloned()
        .unwrap_or_else(|| format!("#{slot}"));
    state.runtime_error(span, format!("Unknown variable '{name}'"));
    0
}

fn charge_step_runtime(state: &mut RuntimeState, span: Span) -> i64 {
    if state.steps >= state.max_steps {
        state.set_error(Error::Limit(
            LimitKind::StepBudget,
            format!(
                "Step budget of {} reached before the program finished",
                state.max_steps
            ),
            span,
        ));
        return 0;
    }
    state.steps += 1;
    0
}

fn loop_turn_runtime(state: &mut RuntimeState, index: u32, span: Span) -> i64 {
    let index = index as usize;
    let Some(kind) = state.loop_kinds.get(index).copied() else {
        state.runtime_error(span, format!("native code entered unknown loop {index}"));
        return 0;
    };
    let max_iterations = state.max_iterations;
    let Some(&iterations) = state.loop_iterations.get(index) else {
        state.runtime_error(span, format!("native loop {index} has no counter"));
        return 0;
    };
    if iterations >= max_iterations {
        state.set_error(Error::Limit(
            LimitKind::IterationLimit,
            format!("Maximum of {max_iterations} iterations reached in a '{kind}' loop"),
            span,
        ));
        return 0;
    }
    if let Some(slot) = state.loop_iterations.get_mut(index) {
        *slot = iterations.saturating_add(1);
    }
    charge_step_runtime(state, span)
}

fn loop_reset_runtime(state: &mut RuntimeState, index: u32) -> i64 {
    if let Some(slot) = state.loop_iterations.get_mut(index as usize) {
        *slot = 0;
    }
    0
}

fn portable_binary(
    state: &mut RuntimeState,
    op_id: u32,
    left: i64,
    right: i64,
    offset: u32,
    span: Span,
) -> i64 {
    if matches!(op_id, 0..=2) {
        let both_ints = inline_int(left).is_some() && inline_int(right).is_some();
        if both_ints {
            if let (Some(left_int), Some(right_int)) = (inline_int(left), inline_int(right)) {
                let result = match op_id {
                    0 => left_int.checked_add(right_int),
                    1 => left_int.checked_sub(right_int),
                    _ => left_int.checked_mul(right_int),
                };
                if let Some(result) =
                    result.filter(|value| (MIN_SAFE_INT..=MAX_SAFE_INT).contains(value))
                {
                    state.int_fast_path_hits += 1;
                    return encode_int(result);
                }
                state.overflow_fallbacks += 1;
            }
        }
        if state.osr_mode {
            let opcode = binary_opcode_from_id(op_id).unwrap_or(Opcode::Add);
            let reason = if both_ints {
                DeoptReason::NumericRange { opcode }
            } else {
                DeoptReason::TypeMismatch { opcode }
            };
            state.request_deopt(offset, reason);
            return 0;
        }
        if let (Some(left_number), Some(right_number)) =
            (numeric_tag_f64(state, left), numeric_tag_f64(state, right))
        {
            let result = match op_id {
                0 => left_number + right_number,
                1 => left_number - right_number,
                _ => left_number * right_number,
            };
            let result = match crate::value::finite_number(result, span) {
                Ok(value) => value,
                Err(error) => {
                    state.set_error(error);
                    return 0;
                }
            };
            if let Some(integer) = exact_tag_int(result) {
                state.float_fast_path_hits += 1;
                return encode_int(integer);
            }
            let tag = state.allocate_float(result, span);
            if state.error_flag == 0 {
                state.float_fast_path_hits += 1;
            }
            return tag;
        }
    }
    binary_runtime(state, op_id, left, right, span)
}

fn portable_phi_copies(
    function: &IrFunction,
    values: &mut [i64],
    from: BlockId,
    to: BlockId,
) -> std::result::Result<(), JitError> {
    let Some(target) = function.blocks.get(to as usize) else {
        return Err(JitError::InvalidIr(format!("jump to missing block {to}")));
    };
    if target.phis.is_empty() {
        return Ok(());
    }
    let scratch_base = function.value_count as usize;
    let mut copies = Vec::with_capacity(target.phis.len());
    for (index, phi) in target.phis.iter().enumerate() {
        let source = phi
            .inputs
            .iter()
            .find(|(pred, _)| *pred == from)
            .map(|(_, value)| *value)
            .ok_or_else(|| {
                JitError::InvalidIr(format!(
                    "phi in block {to} has no input from predecessor block {from}"
                ))
            })?;
        let scratch = scratch_base + index;
        if scratch >= values.len() {
            return Err(JitError::InvalidIr(
                "phi scratch area is smaller than the phi count".to_string(),
            ));
        }
        values[scratch] = *values
            .get(source as usize)
            .ok_or_else(|| JitError::InvalidIr(format!("phi source {source} is out of range")))?;
        copies.push(phi.result);
    }
    for (index, result) in copies.into_iter().enumerate() {
        let value = values[scratch_base + index];
        let slot = values
            .get_mut(result as usize)
            .ok_or_else(|| JitError::InvalidIr(format!("phi result {result} is out of range")))?;
        *slot = value;
    }
    Ok(())
}

fn execute_portable(
    program: &NativeProgram,
    state: &mut RuntimeState,
    values: &mut [i64],
    entry_block: BlockId,
) -> std::result::Result<i64, JitError> {
    execute_portable_function(
        program,
        state,
        &program.function,
        &program.recycle_live,
        values,
        entry_block,
        PortableFrame::Main,
    )
}

enum PortableFrame<'a> {
    Main,
    Helper(&'a [ValueId]),
}

fn execute_portable_function(
    program: &NativeProgram,
    state: &mut RuntimeState,
    function: &IrFunction,
    recycle_live: &[Option<Box<[ValueId]>>],
    values: &mut [i64],
    entry_block: BlockId,
    frame: PortableFrame<'_>,
) -> std::result::Result<i64, JitError> {
    let is_helper = matches!(frame, PortableFrame::Helper(_));
    let arg_slots = match frame {
        PortableFrame::Main => None,
        PortableFrame::Helper(slots) => Some(slots),
    };
    let mut current_block: BlockId = entry_block;
    loop {
        let block: &IrBlock = function.blocks.get(current_block as usize).ok_or_else(|| {
            JitError::InvalidIr(format!("execution jumped to missing block {current_block}"))
        })?;
        if let Some(live) = recycle_live
            .get(current_block as usize)
            .and_then(|entry| entry.as_deref())
        {
            state.maybe_recycle_float_slots(values, live);
        }
        if !is_helper {
            if let Some(&loop_index) = program.loop_plan.entry_turns.get(&current_block) {
                let span = state.span_for_offset(block.offset);
                loop_turn_runtime(state, loop_index as u32, span);
                if state.error_flag != 0 {
                    return Ok(0);
                }
            }
        }
        for instruction in &block.instructions {
            let span = state.span_for_offset(instruction.offset);
            if program.charge_every_instruction
                || program.statement_offsets.contains(&instruction.offset)
            {
                charge_step_runtime(state, span);
                if state.error_flag != 0 {
                    return Ok(0);
                }
            }
            match &instruction.op {
                IrOp::Nop | IrOp::Pop(_) => {}
                IrOp::Parameter(index) => {
                    let slots = arg_slots.ok_or_else(|| {
                        JitError::InvalidIr(
                            "a helper parameter reached the main portable frame".to_string(),
                        )
                    })?;
                    let slot = *slots.get(*index as usize).ok_or_else(|| {
                        JitError::InvalidIr(format!(
                            "helper parameter index {index} is out of range for {} parameter(s)",
                            slots.len()
                        ))
                    })?;
                    if let Some(result) = instruction.result {
                        values[result as usize] = values[slot as usize];
                    }
                }
                IrOp::Const(index) => {
                    let tag = *state.constants.get(*index as usize).ok_or_else(|| {
                        JitError::InvalidIr(format!("constant {index} is out of range"))
                    })?;
                    if let Some(result) = instruction.result {
                        values[result as usize] = tag;
                    }
                }
                IrOp::Load { name, receiver } => {
                    let slot = name_slot(program, *name, instruction.offset)?;
                    let value = state.var_values[slot];
                    if value == TAG_UNBOUND {
                        if !*receiver {
                            unknown_var_runtime(state, slot as u32, span);
                            return Ok(0);
                        }
                        if let Some(result) = instruction.result {
                            values[result as usize] = TAG_NOTHING;
                        }
                    } else if let Some(result) = instruction.result {
                        values[result as usize] = value;
                    }
                }
                IrOp::Store { name, value } => {
                    let slot = name_slot(program, *name, instruction.offset)?;
                    store_runtime(state, values[*value as usize], slot as u32, false, span);
                    if state.error_flag != 0 {
                        return Ok(0);
                    }
                }
                IrOp::DeclareConst { name, value } => {
                    let slot = name_slot(program, *name, instruction.offset)?;
                    store_runtime(state, values[*value as usize], slot as u32, true, span);
                    if state.error_flag != 0 {
                        return Ok(0);
                    }
                }
                IrOp::DropBinding(name) => {
                    // A `DROP` releases a local binding (a loop turn, catch
                    // variable or function parameter). The supported native
                    // subset runs only main's top-level block, whose `STORE`s
                    // bind globals, and the VM's `DROP` never removes a
                    // global — so this is a no-op here until scoped locals are
                    // part of the lowered IR.
                    let _slot = name_slot(program, *name, instruction.offset)?;
                }
                IrOp::DefFunction { .. } => {
                    if let Some(result) = instruction.result {
                        values[result as usize] = TAG_NOTHING;
                    }
                }
                IrOp::Copy(value) => {
                    if let Some(result) = instruction.result {
                        values[result as usize] = values[*value as usize];
                    }
                }
                IrOp::Binary {
                    opcode,
                    left,
                    right,
                } => {
                    let op_id = binary_op_id(*opcode).ok_or(JitError::UnsupportedOpcode {
                        offset: instruction.offset,
                        opcode: *opcode,
                    })?;
                    let result = portable_binary(
                        state,
                        op_id,
                        values[*left as usize],
                        values[*right as usize],
                        instruction.offset,
                        span,
                    );
                    if state.error_flag != 0 {
                        return Ok(0);
                    }
                    if let Some(result_slot) = instruction.result {
                        values[result_slot as usize] = result;
                    }
                }
                IrOp::Unary { opcode, operand } => {
                    let op_id = unary_op_id(*opcode).ok_or(JitError::UnsupportedOpcode {
                        offset: instruction.offset,
                        opcode: *opcode,
                    })?;
                    let result = unary_runtime(state, op_id, values[*operand as usize], span);
                    if state.error_flag != 0 {
                        return Ok(0);
                    }
                    if let Some(result_slot) = instruction.result {
                        values[result_slot as usize] = result;
                    }
                }
                IrOp::Call { name, args } => {
                    let callee_name = match program.constants.get(*name as usize) {
                        Some(Constant::Text(text)) => text.clone(),
                        _ => {
                            return Err(JitError::InvalidIr(format!(
                                "call at offset {} does not name a text constant",
                                instruction.offset
                            )))
                        }
                    };
                    let helper = program
                        .helpers
                        .iter()
                        .find(|helper| helper.name == callee_name)
                        .ok_or_else(|| {
                            JitError::UnsupportedOperation(format!(
                                "call to '{callee_name}' has no portable helper"
                            ))
                        })?;
                    if args.len() != helper.arity {
                        return Err(JitError::InvalidIr(format!(
                            "call to '{callee_name}' passes {} argument(s), expected {}",
                            args.len(),
                            helper.arity
                        )));
                    }
                    if state.call_depth >= state.max_call_depth {
                        let span = state.span_for_offset(instruction.offset);
                        state.set_error(Error::Limit(
                            LimitKind::CallDepth,
                            format!(
                                "Maximum call depth of {} reached while calling '{}'",
                                state.max_call_depth, callee_name
                            ),
                            span,
                        ));
                        return Ok(0);
                    }
                    let mut helper_values =
                        vec![
                            0i64;
                            helper.function.value_count as usize + helper.max_phis + helper.arity
                        ];
                    for (index, arg) in args.iter().enumerate() {
                        helper_values[helper.arg_slots[index] as usize] = values[*arg as usize];
                    }
                    state.call_depth += 1;
                    let result = execute_portable_function(
                        program,
                        state,
                        &helper.function,
                        &[],
                        &mut helper_values,
                        0,
                        PortableFrame::Helper(&helper.arg_slots),
                    );
                    state.call_depth = state.call_depth.saturating_sub(1);
                    let result = result?;
                    if state.error_flag != 0 {
                        return Ok(0);
                    }
                    if let Some(result_slot) = instruction.result {
                        values[result_slot as usize] = result;
                    }
                }
                IrOp::Say(value) => {
                    say_runtime(state, values[*value as usize], span);
                    if state.error_flag != 0 {
                        return Ok(0);
                    }
                }
                IrOp::Print(_) => {
                    return Err(JitError::UnsupportedOpcode {
                        offset: instruction.offset,
                        opcode: Opcode::Print,
                    });
                }
                IrOp::LoopSetup { opcode, .. } => {
                    return Err(JitError::UnsupportedOpcode {
                        offset: instruction.offset,
                        opcode: *opcode,
                    });
                }
                IrOp::StoreLoopVariable(_) => {
                    return Err(JitError::UnsupportedOperation(
                        "loop-variable store has no explicit iterator state in the IR".to_string(),
                    ));
                }
            }
        }
        match &block.terminator {
            IrTerminator::Jump(target) => {
                if !is_helper {
                    if let Some(resets) = program
                        .loop_plan
                        .resets
                        .get(&(current_block, EdgeKind::Jump))
                    {
                        for &loop_index in resets {
                            loop_reset_runtime(state, loop_index as u32);
                        }
                    }
                }
                portable_phi_copies(function, values, current_block, *target)?;
                current_block = *target;
            }
            IrTerminator::Branch {
                condition,
                if_true,
                if_false,
            } => {
                let span = state.span_for_offset(block.offset);
                let truthy = truthy_runtime(state, values[*condition as usize], span);
                if state.error_flag != 0 {
                    return Ok(0);
                }
                let branch_true = truthy != 0;
                if !is_helper && branch_true {
                    if let Some(&loop_index) = program.loop_plan.true_turns.get(&current_block) {
                        loop_turn_runtime(state, loop_index as u32, span);
                        if state.error_flag != 0 {
                            return Ok(0);
                        }
                    }
                }
                let edge_kind = if branch_true {
                    EdgeKind::True
                } else {
                    EdgeKind::False
                };
                if !is_helper {
                    if let Some(resets) = program.loop_plan.resets.get(&(current_block, edge_kind))
                    {
                        for &loop_index in resets {
                            loop_reset_runtime(state, loop_index as u32);
                        }
                    }
                }
                let target = if branch_true { *if_true } else { *if_false };
                portable_phi_copies(function, values, current_block, target)?;
                current_block = target;
            }
            IrTerminator::Return(value) => {
                if !is_helper {
                    state.return_offset = Some(block.offset);
                }
                return Ok(value.map_or(TAG_NOTHING, |value| values[value as usize]));
            }
        }
    }
}

fn name_slot(
    program: &NativeProgram,
    name_constant: u32,
    offset: u32,
) -> std::result::Result<usize, JitError> {
    program
        .name_slots
        .get(name_constant as usize)
        .copied()
        .flatten()
        .ok_or_else(|| {
            JitError::InvalidIr(format!(
                "name constant {name_constant} at offset {offset} is not mapped to a variable slot"
            ))
        })
}

// ---------------------------------------------------------------------------
// x86-64 native emitter, executable page, and C-ABI trampolines
// ---------------------------------------------------------------------------

#[cfg(all(unix, target_arch = "x86_64"))]
mod native {
    use super::*;
    use std::ffi::c_void;
    use std::ptr;

    // RuntimeState's repr(C) prefix fields used by generated code.
    const OFF_ERROR: i32 = 0;
    const OFF_INT_HITS: i32 = 8;
    const OFF_OVERFLOW: i32 = 16;
    const OFF_FLOAT_HITS: i32 = 24;
    const OFF_FLOAT_DATA: i32 = 40;
    const OFF_FLOAT_COUNT: i32 = 48;
    const OFF_FLOAT_LIMIT: i32 = 56;
    const OFF_FLOAT_BASE: i32 = 64;
    const OFF_FLOAT_FREE_LEN: i32 = 72;
    const OFF_FLOAT_FREE_DATA: i32 = 80;
    const OFF_FLOAT_RECYCLE_AT: i32 = 88;
    const OFF_LOOP_DATA: i32 = std::mem::offset_of!(RuntimeState, loop_data) as i32;
    const OFF_STEPS: i32 = std::mem::offset_of!(RuntimeState, steps) as i32;
    const OFF_MAX_STEPS: i32 = std::mem::offset_of!(RuntimeState, max_steps) as i32;
    const OFF_MAX_ITERATIONS: i32 = std::mem::offset_of!(RuntimeState, max_iterations) as i32;
    const OFF_CONSTANT_FLAGS_PTR: i32 =
        std::mem::offset_of!(RuntimeState, constant_flags_ptr) as i32;
    const OFF_CALL_DEPTH: i32 = std::mem::offset_of!(RuntimeState, call_depth) as i32;
    const OFF_MAX_CALL_DEPTH: i32 = std::mem::offset_of!(RuntimeState, max_call_depth) as i32;

    const RAX: u8 = 0;
    const RCX: u8 = 1;
    const RDX: u8 = 2;
    const RBX: u8 = 3;
    const RSP: u8 = 4;
    const RBP: u8 = 5;
    const RSI: u8 = 6;
    const RDI: u8 = 7;
    const R8: u8 = 8;
    const R9: u8 = 9;
    const R10: u8 = 10;
    const R11: u8 = 11;
    const R12: u8 = 12;
    const R13: u8 = 13;
    const R14: u8 = 14;
    const R15: u8 = 15;
    const XMM0: u8 = 0;
    const XMM1: u8 = 1;

    /// First four integer argument registers of the platform C ABI.
    const ARG0: u8 = RDI;
    const ARG1: u8 = RSI;
    const ARG2: u8 = RDX;
    const ARG3: u8 = RCX;

    pub(crate) struct ExecutableMemory {
        ptr: *mut u8,
        mapped_len: usize,
    }

    // The mapping is owned outright by this value and has no thread affinity:
    // a detached worker VM can carry an executable page to another thread and
    // unmap it on drop there. The pointer is never aliased mutably while code
    // is executing, so moving the owner between threads is sound.
    unsafe impl Send for ExecutableMemory {}

    impl ExecutableMemory {
        fn new(code: &[u8]) -> std::result::Result<Self, JitError> {
            if code.is_empty() {
                return Err(JitError::Memory(
                    "refusing to map an empty executable page".to_string(),
                ));
            }
            let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            let page_size = if page_size > 0 {
                page_size as usize
            } else {
                4096
            };
            let mapped_len = code
                .len()
                .checked_add(page_size - 1)
                .map(|len| (len / page_size) * page_size)
                .ok_or_else(|| JitError::TooLarge("machine code length overflow".to_string()))?;
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "netbsd",
                target_os = "openbsd",
                target_os = "dragonfly"
            ))]
            let flags = libc::MAP_PRIVATE | libc::MAP_ANON;
            #[cfg(not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "netbsd",
                target_os = "openbsd",
                target_os = "dragonfly"
            )))]
            let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
            // SAFETY: anonymous mmap with a checked length; the mapping is
            // owned by this value and unmapped in Drop.
            let ptr = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    mapped_len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    flags,
                    -1,
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                return Err(JitError::Memory(
                    "mmap failed for the native code page".to_string(),
                ));
            }
            // SAFETY: `ptr` is a fresh mapping of at least `code.len()` bytes,
            // and `code` is a live immutable slice.
            unsafe {
                ptr::copy_nonoverlapping(code.as_ptr(), ptr as *mut u8, code.len());
            }
            // W^X: remove write permission after copying the emitted bytes.
            let protected =
                unsafe { libc::mprotect(ptr, mapped_len, libc::PROT_READ | libc::PROT_EXEC) };
            if protected != 0 {
                unsafe {
                    libc::munmap(ptr, mapped_len);
                }
                return Err(JitError::Memory(
                    "mprotect failed making the native code page executable".to_string(),
                ));
            }
            Ok(Self {
                ptr: ptr as *mut u8,
                mapped_len,
            })
        }

        fn function(&self) -> JitFn {
            // SAFETY: the page holds the emitted function for this ABI; it is
            // read/execute-only and outlives the returned function pointer
            // because `NativeProgram` owns this mapping.
            unsafe { std::mem::transmute::<*mut u8, JitFn>(self.ptr) }
        }
    }

    impl Drop for ExecutableMemory {
        fn drop(&mut self) {
            if !self.ptr.is_null() && self.mapped_len > 0 {
                unsafe {
                    libc::munmap(self.ptr as *mut c_void, self.mapped_len);
                }
            }
        }
    }

    type JitFn =
        unsafe extern "C" fn(*mut i64, *mut i64, *const i64, *mut RuntimeState, i64) -> i64;

    pub(crate) fn execute(
        program: &NativeProgram,
        state: &mut RuntimeState,
        values: &mut [i64],
        entry_block: BlockId,
    ) -> std::result::Result<i64, JitError> {
        let executable = program.executable.as_ref().ok_or_else(|| {
            JitError::InvalidIr("native program has no executable memory".to_string())
        })?;
        let function = executable.function();
        let values_ptr = values.as_mut_ptr();
        let vars_ptr = state.var_values.as_mut_ptr();
        let constants_ptr = state.constants.as_ptr();
        let state_ptr = state as *mut RuntimeState;
        // SAFETY: all four pointers stay valid for the duration of the call;
        // `values` and `state.var_values`/`constants` are not resized, and the
        // generated code only reads/writes them through these pointers.
        let result = unsafe {
            function(
                values_ptr,
                vars_ptr,
                constants_ptr,
                state_ptr,
                i64::from(entry_block),
            )
        };
        Ok(result)
    }

    fn ffi_guard<F: FnOnce(&mut RuntimeState, Span) -> i64>(
        ctx: *mut RuntimeState,
        offset: u32,
        body: F,
    ) -> i64 {
        if ctx.is_null() {
            return 0;
        }
        // SAFETY: generated code passes the live `RuntimeState` pointer it was
        // invoked with; no Rust reference aliases it across the call.
        let state = unsafe { &mut *ctx };
        let span = state.span_for_offset(offset);
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(state, span))) {
            Ok(value) => value,
            Err(_) => {
                state.runtime_error(span, "native JIT trampoline panicked");
                0
            }
        }
    }

    extern "C" fn rt_truthy(value: i64, offset: u32, ctx: *mut RuntimeState) -> i64 {
        ffi_guard(ctx, offset, |state, span| {
            truthy_runtime(state, value, span)
        })
    }

    extern "C" fn rt_binary(
        op_id: u32,
        left: i64,
        right: i64,
        offset: u32,
        ctx: *mut RuntimeState,
    ) -> i64 {
        ffi_guard(ctx, offset, |state, span| {
            binary_runtime(state, op_id, left, right, span)
        })
    }

    extern "C" fn rt_binary_guarded(
        op_id: u32,
        left: i64,
        right: i64,
        offset: u32,
        ctx: *mut RuntimeState,
    ) -> i64 {
        ffi_guard(ctx, offset, |state, span| {
            binary_guarded_runtime(state, op_id, left, right, offset, span)
        })
    }

    extern "C" fn rt_unary(op_id: u32, value: i64, offset: u32, ctx: *mut RuntimeState) -> i64 {
        ffi_guard(ctx, offset, |state, span| {
            unary_runtime(state, op_id, value, span)
        })
    }

    extern "C" fn rt_say(value: i64, offset: u32, ctx: *mut RuntimeState) -> i64 {
        ffi_guard(ctx, offset, |state, span| say_runtime(state, value, span))
    }

    extern "C" fn rt_store(
        value: i64,
        slot: u32,
        declare: u32,
        offset: u32,
        ctx: *mut RuntimeState,
    ) -> i64 {
        ffi_guard(ctx, offset, |state, span| {
            store_runtime(state, value, slot, declare != 0, span)
        })
    }

    extern "C" fn rt_unknown_var(slot: u32, offset: u32, ctx: *mut RuntimeState) -> i64 {
        ffi_guard(ctx, offset, |state, span| {
            unknown_var_runtime(state, slot, span)
        })
    }

    extern "C" fn rt_step(offset: u32, ctx: *mut RuntimeState) -> i64 {
        ffi_guard(ctx, offset, charge_step_runtime)
    }

    extern "C" fn rt_loop_turn(loop_index: u32, offset: u32, ctx: *mut RuntimeState) -> i64 {
        ffi_guard(ctx, offset, |state, span| {
            loop_turn_runtime(state, loop_index, span)
        })
    }

    extern "C" fn rt_loop_reset(loop_index: u32, ctx: *mut RuntimeState) -> i64 {
        if ctx.is_null() {
            return 0;
        }
        // SAFETY: generated code passes the live RuntimeState pointer it was
        // invoked with; no Rust reference aliases it across the call.
        let state = unsafe { &mut *ctx };
        loop_reset_runtime(state, loop_index)
    }

    extern "C" fn rt_call_depth(name_constant: u32, offset: u32, ctx: *mut RuntimeState) -> i64 {
        ffi_guard(ctx, offset, |state, span| {
            let called_as = match state.constants.get(name_constant as usize).copied() {
                Some(tag) => match state.decode_value(tag, span) {
                    Ok(value) => match value.kind() {
                        ValueKind::Text(text) => text.to_string(),
                        _ => "function".to_string(),
                    },
                    _ => "function".to_string(),
                },
                None => "function".to_string(),
            };
            let limit = state.max_call_depth;
            state.set_error(Error::Limit(
                LimitKind::CallDepth,
                format!("Maximum call depth of {limit} reached while calling '{called_as}'"),
                span,
            ));
            0
        })
    }

    extern "C" fn rt_recycle(
        values: *mut i64,
        live: *const u32,
        live_len: usize,
        ctx: *mut RuntimeState,
    ) -> i64 {
        if ctx.is_null() || values.is_null() || (live.is_null() && live_len != 0) {
            return 0;
        }
        // SAFETY: generated code passes the live values table and a static
        // list of value ids produced by liveness analysis for this program.
        let state = unsafe { &mut *ctx };
        let values = unsafe { std::slice::from_raw_parts(values, state.value_capacity) };
        let live = if live_len == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(live, live_len) }
        };
        state.maybe_recycle_float_slots(values, live);
        0
    }

    extern "C" fn rt_return_offset(offset: u32, ctx: *mut RuntimeState) -> i64 {
        if ctx.is_null() {
            return 0;
        }
        // SAFETY: generated code passes the live RuntimeState pointer it was
        // invoked with; no Rust reference aliases it across the call.
        let state = unsafe { &mut *ctx };
        state.return_offset = Some(offset);
        0
    }

    struct Patch {
        at: usize,
        label: usize,
    }

    struct Emitter {
        bytes: Vec<u8>,
        labels: Vec<Option<usize>>,
        patches: Vec<Patch>,
        relocations: Vec<AotRelocation>,
        unresolved_relocation: bool,
        overflow: Option<usize>,
    }

    impl Emitter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                labels: Vec::new(),
                patches: Vec::new(),
                relocations: Vec::new(),
                unresolved_relocation: false,
                overflow: None,
            }
        }

        fn new_label(&mut self) -> usize {
            let index = self.labels.len();
            self.labels.push(None);
            index
        }

        fn bind(&mut self, label: usize) {
            self.labels[label] = Some(self.bytes.len());
        }

        fn push_bytes(&mut self, bytes: &[u8]) {
            if self.overflow.is_some() {
                return;
            }
            let projected = self.bytes.len().saturating_add(bytes.len());
            if projected > MAX_NATIVE_CODE_BYTES {
                self.overflow = Some(projected);
                return;
            }
            self.bytes.extend_from_slice(bytes);
        }

        fn push(&mut self, byte: u8) {
            self.push_bytes(&[byte]);
        }

        fn push_slice(&mut self, bytes: &[u8]) {
            self.push_bytes(bytes);
        }

        fn push_i32(&mut self, value: i32) {
            self.push_bytes(&value.to_le_bytes());
        }

        fn push_i64(&mut self, value: i64) {
            self.push_bytes(&value.to_le_bytes());
        }

        fn rex_w(reg_field: u8, rm_field: u8) -> u8 {
            let mut rex = 0x48;
            if reg_field >= 8 {
                rex |= 0x04;
            }
            if rm_field >= 8 {
                rex |= 0x01;
            }
            rex
        }

        fn mov_rr(&mut self, dst: u8, src: u8) {
            self.push(Self::rex_w(src, dst));
            self.push(0x89);
            self.push(0xC0 | ((src & 7) << 3) | (dst & 7));
        }

        fn mov_ri(&mut self, reg: u8, immediate: i64) {
            let mut rex = 0x48;
            if reg >= 8 {
                rex |= 0x01;
            }
            self.push(rex);
            self.push(0xB8 + (reg & 7));
            self.push_i64(immediate);
        }

        fn mov_rm(&mut self, base: u8, displacement: i32, reg: u8) {
            self.push(Self::rex_w(reg, base));
            self.push(0x8B);
            self.push(0x80 | ((reg & 7) << 3) | (base & 7));
            if base & 7 == 4 {
                self.push(0x24);
            }
            self.push_i32(displacement);
        }

        fn mov_mr(&mut self, base: u8, displacement: i32, reg: u8) {
            self.push(Self::rex_w(reg, base));
            self.push(0x89);
            self.push(0x80 | ((reg & 7) << 3) | (base & 7));
            if base & 7 == 4 {
                self.push(0x24);
            }
            self.push_i32(displacement);
        }

        fn movzx_r64_mem8(&mut self, reg: u8, base: u8, displacement: i32) {
            self.push(Self::rex_w(reg, base));
            self.push(0x0F);
            self.push(0xB6);
            self.push(0x80 | ((reg & 7) << 3) | (base & 7));
            if base & 7 == 4 {
                self.push(0x24);
            }
            self.push_i32(displacement);
        }

        fn add_rr(&mut self, dst: u8, src: u8) {
            self.push(Self::rex_w(src, dst));
            self.push(0x01);
            self.push(0xC0 | ((src & 7) << 3) | (dst & 7));
        }

        fn sub_rr(&mut self, dst: u8, src: u8) {
            self.push(Self::rex_w(src, dst));
            self.push(0x29);
            self.push(0xC0 | ((src & 7) << 3) | (dst & 7));
        }

        fn imul_rr(&mut self, dst: u8, src: u8) {
            self.push(Self::rex_w(dst, src));
            self.push(0x0F);
            self.push(0xAF);
            self.push(0xC0 | ((dst & 7) << 3) | (src & 7));
        }

        fn and_rr(&mut self, dst: u8, src: u8) {
            self.push(Self::rex_w(src, dst));
            self.push(0x21);
            self.push(0xC0 | ((src & 7) << 3) | (dst & 7));
        }

        fn test_rr(&mut self, left: u8, right: u8) {
            self.push(Self::rex_w(right, left));
            self.push(0x85);
            self.push(0xC0 | ((right & 7) << 3) | (left & 7));
        }

        fn test_eax_eax(&mut self) {
            self.push(0x85);
            self.push(0xC0);
        }

        fn test_ri32(&mut self, reg: u8, immediate: i32) {
            let mut rex = 0x48;
            if reg >= 8 {
                rex |= 0x01;
            }
            self.push(rex);
            self.push(0xF7);
            self.push(0xC0 | (reg & 7)); // /0: test r/m64, imm32
            self.push_i32(immediate);
        }

        fn cmp_rr(&mut self, left: u8, right: u8) {
            self.push(Self::rex_w(right, left));
            self.push(0x39);
            self.push(0xC0 | ((right & 7) << 3) | (left & 7));
        }

        fn cmp_ri32(&mut self, reg: u8, immediate: i32) {
            let mut rex = 0x48;
            if reg >= 8 {
                rex |= 0x01;
            }
            self.push(rex);
            self.push(0x81);
            self.push(0xF8 | (reg & 7));
            self.push_i32(immediate);
        }

        fn sar_ri(&mut self, reg: u8, shift: u8) {
            let mut rex = 0x48;
            if reg >= 8 {
                rex |= 0x01;
            }
            self.push(rex);
            self.push(0xC1);
            self.push(0xF8 | (reg & 7));
            self.push(shift);
        }

        fn or_ri8(&mut self, reg: u8, immediate: u8) {
            let mut rex = 0x48;
            if reg >= 8 {
                rex |= 0x01;
            }
            self.push(rex);
            self.push(0x83);
            self.push(0xC8 | (reg & 7));
            self.push(immediate);
        }

        fn and_ri8(&mut self, reg: u8, immediate: u8) {
            let mut rex = 0x48;
            if reg >= 8 {
                rex |= 0x01;
            }
            self.push(rex);
            self.push(0x83);
            self.push(0xE0 | (reg & 7));
            self.push(immediate);
        }

        fn shl_ri(&mut self, reg: u8, shift: u8) {
            let mut rex = 0x48;
            if reg >= 8 {
                rex |= 0x01;
            }
            self.push(rex);
            self.push(0xC1);
            self.push(0xE0 | (reg & 7));
            self.push(shift);
        }

        fn rex_rb(reg_field: u8, rm_field: u8) -> Option<u8> {
            let rex =
                0x40 | if reg_field >= 8 { 0x04 } else { 0 } | if rm_field >= 8 { 0x01 } else { 0 };
            Some(rex).filter(|byte| *byte != 0x40)
        }

        /// Scalar double SSE2 arithmetic (`addsd`/`subsd`/`mulsd`).
        fn sse_binary(&mut self, opcode: u8, dst: u8, src: u8) {
            self.push(0xF2);
            if let Some(rex) = Self::rex_rb(dst, src) {
                self.push(rex);
            }
            self.push(0x0F);
            self.push(opcode);
            self.push(0xC0 | ((dst & 7) << 3) | (src & 7));
        }

        fn movsd_xmm_mem(&mut self, xmm: u8, base: u8, displacement: i32) {
            self.push(0xF2);
            if let Some(rex) = Self::rex_rb(xmm, base) {
                self.push(rex);
            }
            self.push(0x0F);
            self.push(0x10);
            self.push(0x80 | ((xmm & 7) << 3) | (base & 7));
            self.push_i32(displacement);
        }

        fn movsd_mem_xmm(&mut self, base: u8, displacement: i32, xmm: u8) {
            self.push(0xF2);
            if let Some(rex) = Self::rex_rb(xmm, base) {
                self.push(rex);
            }
            self.push(0x0F);
            self.push(0x11);
            self.push(0x80 | ((xmm & 7) << 3) | (base & 7));
            self.push_i32(displacement);
        }

        fn cvtsi2sd(&mut self, xmm: u8, gpr: u8) {
            self.push(0xF2);
            self.push(Self::rex_w(xmm, gpr));
            self.push(0x0F);
            self.push(0x2A);
            self.push(0xC0 | ((xmm & 7) << 3) | (gpr & 7));
        }

        fn cvttsd2si(&mut self, gpr: u8, xmm: u8) {
            self.push(0xF2);
            self.push(Self::rex_w(gpr, xmm));
            self.push(0x0F);
            self.push(0x2C);
            self.push(0xC0 | ((gpr & 7) << 3) | (xmm & 7));
        }

        fn movq_gpr_xmm(&mut self, gpr: u8, xmm: u8) {
            self.push(0x66);
            self.push(Self::rex_w(xmm, gpr));
            self.push(0x0F);
            self.push(0x7E);
            self.push(0xC0 | ((xmm & 7) << 3) | (gpr & 7));
        }

        fn ucomisd(&mut self, left: u8, right: u8) {
            self.push(0x66);
            if let Some(rex) = Self::rex_rb(left, right) {
                self.push(rex);
            }
            self.push(0x0F);
            self.push(0x2E);
            self.push(0xC0 | ((left & 7) << 3) | (right & 7));
        }

        fn xor_rr(&mut self, dst: u8, src: u8) {
            self.push(Self::rex_w(src, dst));
            self.push(0x31);
            self.push(0xC0 | ((src & 7) << 3) | (dst & 7));
        }

        fn add_mem_imm8(&mut self, base: u8, displacement: i32, immediate: u8) {
            let mut rex = 0x48;
            if base >= 8 {
                rex |= 0x01;
            }
            self.push(rex);
            self.push(0x83);
            self.push(0x80 | (base & 7));
            self.push_i32(displacement);
            self.push(immediate);
        }

        fn jmp_label(&mut self, label: usize) {
            self.push(0xE9);
            let at = self.bytes.len();
            self.push_i32(0);
            self.patches.push(Patch { at, label });
        }

        fn call_label(&mut self, label: usize) {
            self.push(0xE8);
            let at = self.bytes.len();
            self.push_i32(0);
            self.patches.push(Patch { at, label });
        }

        fn sub_rsp(&mut self, amount: i32) {
            if amount == 0 {
                return;
            }
            self.push_slice(&[0x48, 0x81, 0xEC]);
            self.push_i32(amount);
        }

        fn add_rsp(&mut self, amount: i32) {
            if amount == 0 {
                return;
            }
            self.push_slice(&[0x48, 0x81, 0xC4]);
            self.push_i32(amount);
        }

        fn jcc_label(&mut self, condition: u8, label: usize) {
            self.push(0x0F);
            self.push(condition);
            let at = self.bytes.len();
            self.push_i32(0);
            self.patches.push(Patch { at, label });
        }

        fn call_r11(&mut self) {
            self.push_slice(&[0x41, 0xFF, 0xD3]);
        }

        fn symbol_for_trampoline(address: usize) -> Option<AotSymbol> {
            let candidates = [
                (AotSymbol::Truthy, rt_truthy as *const () as usize),
                (AotSymbol::Binary, rt_binary as *const () as usize),
                (
                    AotSymbol::BinaryGuarded,
                    rt_binary_guarded as *const () as usize,
                ),
                (AotSymbol::Unary, rt_unary as *const () as usize),
                (AotSymbol::Say, rt_say as *const () as usize),
                (AotSymbol::Store, rt_store as *const () as usize),
                (AotSymbol::UnknownVar, rt_unknown_var as *const () as usize),
                (AotSymbol::Step, rt_step as *const () as usize),
                (AotSymbol::LoopTurn, rt_loop_turn as *const () as usize),
                (AotSymbol::LoopReset, rt_loop_reset as *const () as usize),
                (AotSymbol::Recycle, rt_recycle as *const () as usize),
                (
                    AotSymbol::ReturnOffset,
                    rt_return_offset as *const () as usize,
                ),
                (AotSymbol::CallDepth, rt_call_depth as *const () as usize),
            ];
            candidates
                .iter()
                .find(|(_, candidate)| *candidate == address)
                .map(|(symbol, _)| *symbol)
        }

        fn call_abs(&mut self, address: usize) {
            // `mov_ri` emits REX, opcode, then the eight-byte immediate.
            let offset = self.bytes.len().saturating_add(2);
            self.mov_ri(R11, address as i64);
            match Self::symbol_for_trampoline(address) {
                Some(symbol) if offset <= u32::MAX as usize => {
                    self.relocations.push(AotRelocation {
                        offset: offset as u32,
                        kind: AotRelocationKind::Trampoline(symbol),
                    });
                }
                _ => self.unresolved_relocation = true,
            }
            self.call_r11();
        }

        /// Emits a value immediate and records it as a relocation.
        fn mov_arg_ri_reloc(&mut self, index: u8, immediate: i64, kind: AotRelocationKind) {
            let offset = self.bytes.len().saturating_add(2);
            self.mov_arg_ri(index, immediate);
            if offset <= u32::MAX as usize {
                self.relocations.push(AotRelocation {
                    offset: offset as u32,
                    kind,
                });
            } else {
                self.unresolved_relocation = true;
            }
        }

        /// Places an immediate in ABI argument slot `index` (0-4).
        fn mov_arg_ri(&mut self, index: u8, immediate: i64) {
            match index {
                0 => self.mov_ri(ARG0, immediate),
                1 => self.mov_ri(ARG1, immediate),
                2 => self.mov_ri(ARG2, immediate),
                3 => self.mov_ri(ARG3, immediate),
                4 => self.mov_ri(R8, immediate),
                _ => unreachable!(),
            }
        }

        /// Places a register value in ABI argument slot `index` (0-4).
        fn mov_arg_rr(&mut self, index: u8, source: u8) {
            match index {
                0 => self.mov_rr(ARG0, source),
                1 => self.mov_rr(ARG1, source),
                2 => self.mov_rr(ARG2, source),
                3 => self.mov_rr(ARG3, source),
                4 => self.mov_rr(R8, source),
                _ => unreachable!(),
            }
        }

        /// Loads a memory operand into ABI argument slot `index` (0-4).
        fn mov_arg_rm(&mut self, index: u8, base: u8, displacement: i32) {
            match index {
                0 => self.mov_rm(base, displacement, ARG0),
                1 => self.mov_rm(base, displacement, ARG1),
                2 => self.mov_rm(base, displacement, ARG2),
                3 => self.mov_rm(base, displacement, ARG3),
                4 => self.mov_rm(base, displacement, R8),
                _ => unreachable!(),
            }
        }

        fn finish(mut self) -> std::result::Result<(Vec<u8>, Vec<AotRelocation>), JitError> {
            if self.unresolved_relocation {
                return Err(JitError::InvalidIr(
                    "native emitter referenced an unknown runtime trampoline".to_string(),
                ));
            }
            if let Some(projected) = self.overflow {
                return Err(JitError::TooLarge(format!(
                    "emitted native code would exceed limit {MAX_NATIVE_CODE_BYTES} (projected {projected} bytes)"
                )));
            }
            for patch in &self.patches {
                let target = self
                    .labels
                    .get(patch.label)
                    .copied()
                    .flatten()
                    .ok_or_else(|| {
                        JitError::InvalidIr(format!("unbound machine-code label {}", patch.label))
                    })?;
                let next = patch.at + 4;
                let relative = (target as isize) - (next as isize);
                let relative = i32::try_from(relative).map_err(|_| {
                    JitError::TooLarge("machine-code branch exceeds rel32 range".to_string())
                })?;
                self.bytes[patch.at..patch.at + 4].copy_from_slice(&relative.to_le_bytes());
            }
            Ok((self.bytes, self.relocations))
        }
    }

    #[derive(Clone, Copy)]
    struct EmitContext<'a> {
        constants: &'a [Constant],
        prepared: &'a Prepared,
        helpers: &'a [NativeHelper],
        helper_labels: &'a BTreeMap<String, usize>,
        arg_slots: Option<&'a [ValueId]>,
        register_vars: &'a [(usize, u8)],
    }

    /// Chooses up to two frequently accessed variable slots to keep in
    /// callee-saved registers for the whole native invocation. Slots touched by
    /// declaration/drop operations stay in memory so their slower semantics do
    /// not complicate the hot path.
    fn allocate_register_vars(
        function: &IrFunction,
        constants: &[Constant],
        prepared: &Prepared,
    ) -> Vec<(usize, u8)> {
        let mut weights: BTreeMap<usize, usize> = BTreeMap::new();
        let mut forbidden: BTreeSet<usize> = BTreeSet::new();
        for block in &function.blocks {
            for instruction in &block.instructions {
                match &instruction.op {
                    IrOp::Load { name, .. } => {
                        if let Ok(slot) =
                            name_slot_of(constants, prepared, *name, instruction.offset)
                        {
                            *weights.entry(slot).or_default() += 2;
                        }
                    }
                    IrOp::Store { name, .. } => {
                        if let Ok(slot) =
                            name_slot_of(constants, prepared, *name, instruction.offset)
                        {
                            *weights.entry(slot).or_default() += 3;
                        }
                    }
                    IrOp::DeclareConst { name, .. } => {
                        if let Ok(slot) =
                            name_slot_of(constants, prepared, *name, instruction.offset)
                        {
                            forbidden.insert(slot);
                        }
                    }
                    IrOp::DropBinding(name) => {
                        if let Ok(slot) =
                            name_slot_of(constants, prepared, *name, instruction.offset)
                        {
                            forbidden.insert(slot);
                        }
                    }
                    IrOp::StoreLoopVariable(name) => {
                        if let Ok(slot) =
                            name_slot_of(constants, prepared, *name, instruction.offset)
                        {
                            forbidden.insert(slot);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut ranked: Vec<(usize, usize)> = weights
            .into_iter()
            .filter(|(slot, _)| !forbidden.contains(slot))
            .collect();
        ranked.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
        ranked
            .into_iter()
            .take(2)
            .map(|(slot, _)| slot)
            .enumerate()
            .map(|(index, slot)| (slot, if index == 0 { RBP } else { R12 }))
            .collect()
    }

    pub(crate) fn compile(
        function: &IrFunction,
        constants: &[Constant],
        prepared: &Prepared,
        recycle_live: &[Option<Box<[ValueId]>>],
        helpers: &[NativeHelper],
    ) -> std::result::Result<(Vec<u8>, ExecutableMemory, Vec<AotRelocation>), JitError> {
        let mut emitter = Emitter::new();
        let register_vars = allocate_register_vars(function, constants, prepared);
        let block_labels: Vec<usize> = (0..function.blocks.len())
            .map(|_| emitter.new_label())
            .collect();
        let error_label = emitter.new_label();
        let epilogue_label = emitter.new_label();
        let helper_labels: BTreeMap<String, usize> = helpers
            .iter()
            .map(|helper| (helper.name.clone(), emitter.new_label()))
            .collect();

        // Prologue: preserve callee-saved registers and bind the ABI pointers:
        // rbx=values, r13=vars, r14=constants, r15=RuntimeState.
        emitter.push(0x55); // push rbp
        emitter.push(0x53); // push rbx
        emitter.push_slice(&[0x41, 0x55]); // push r13
        emitter.push_slice(&[0x41, 0x56]); // push r14
        emitter.push_slice(&[0x41, 0x57]); // push r15
        emitter.push_slice(&[0x41, 0x54]); // push r12
        emitter.sub_rsp(8); // keep the stack 16-byte aligned for runtime calls
        emitter.mov_rr(RBX, RDI);
        emitter.mov_rr(R13, RSI);
        emitter.mov_rr(R14, RDX);
        emitter.mov_rr(R15, RCX);
        emitter.mov_rr(RAX, R8);
        for &(slot, register) in &register_vars {
            emitter.mov_rm(R13, (slot as i32) * 8, register);
        }

        // OSR entry: the fifth ABI argument selects the basic block to enter.
        // Normal execution passes 0 and falls through to block 0.
        for (index, label) in block_labels.iter().enumerate().skip(1) {
            emitter.cmp_ri32(RAX, index as i32);
            emitter.jcc_label(0x84, *label); // je
        }
        emitter.jmp_label(block_labels[0]);

        for (index, block) in function.blocks.iter().enumerate() {
            emitter.bind(block_labels[index]);
            if let Some(live) = recycle_live.get(index).and_then(|entry| entry.as_deref()) {
                let skip_recycle = emitter.new_label();
                emitter.mov_rm(R15, OFF_FLOAT_COUNT, RDX);
                emitter.mov_rm(R15, OFF_FLOAT_BASE, RSI);
                emitter.cmp_rr(RDX, RSI);
                emitter.jcc_label(0x8E, skip_recycle); // jle: no dynamic floats
                emitter.mov_rm(R15, OFF_FLOAT_FREE_LEN, RSI);
                emitter.test_rr(RSI, RSI);
                emitter.jcc_label(0x85, skip_recycle); // jnz: free slots remain
                emitter.mov_rm(R15, OFF_FLOAT_RECYCLE_AT, RSI);
                emitter.cmp_rr(RDX, RSI);
                emitter.jcc_label(0x8C, skip_recycle); // jl: below watermark
                emitter.mov_arg_rr(0, RBX);
                emitter.mov_arg_ri_reloc(
                    1,
                    live.as_ptr() as usize as i64,
                    AotRelocationKind::LiveList(block.id),
                );
                emitter.mov_arg_ri(2, live.len() as i64);
                emitter.mov_arg_rr(3, R15);
                emitter.call_abs(rt_recycle as *const () as usize);
                emitter.bind(skip_recycle);
            }
            if let Some(&loop_index) = prepared.loop_plan.entry_turns.get(&block.id) {
                emit_loop_turn_guard(&mut emitter, loop_index as u32, block.offset, &error_label);
            }
            for instruction in &block.instructions {
                let context = EmitContext {
                    constants,
                    prepared,
                    helpers,
                    helper_labels: &helper_labels,
                    arg_slots: None,
                    register_vars: &register_vars,
                };
                emit_instruction(&mut emitter, &context, instruction, &error_label)?;
            }
            match &block.terminator {
                IrTerminator::Jump(target) => {
                    emit_loop_resets(
                        &mut emitter,
                        prepared.loop_plan.resets.get(&(block.id, EdgeKind::Jump)),
                    );
                    emit_edge(&mut emitter, function, block.id, *target, &block_labels)?;
                }
                IrTerminator::Branch {
                    condition,
                    if_true,
                    if_false,
                } => {
                    let false_edge = emitter.new_label();
                    emit_truthy_test(
                        &mut emitter,
                        *condition,
                        block.offset,
                        &error_label,
                        &false_edge,
                    );
                    if let Some(&loop_index) = prepared.loop_plan.true_turns.get(&block.id) {
                        emit_loop_turn_guard(
                            &mut emitter,
                            loop_index as u32,
                            block.offset,
                            &error_label,
                        );
                    }
                    emit_loop_resets(
                        &mut emitter,
                        prepared.loop_plan.resets.get(&(block.id, EdgeKind::True)),
                    );
                    emit_edge(&mut emitter, function, block.id, *if_true, &block_labels)?;
                    emitter.bind(false_edge);
                    emit_loop_resets(
                        &mut emitter,
                        prepared.loop_plan.resets.get(&(block.id, EdgeKind::False)),
                    );
                    emit_edge(&mut emitter, function, block.id, *if_false, &block_labels)?;
                }
                IrTerminator::Return(Some(value)) => {
                    emitter.mov_arg_ri(0, block.offset as i64);
                    emitter.mov_arg_rr(1, R15);
                    emitter.call_abs(rt_return_offset as *const () as usize);
                    emitter.mov_rm(RBX, (*value as i32) * 8, RAX);
                    emitter.jmp_label(epilogue_label);
                }
                IrTerminator::Return(None) => {
                    emitter.mov_arg_ri(0, block.offset as i64);
                    emitter.mov_arg_rr(1, R15);
                    emitter.call_abs(rt_return_offset as *const () as usize);
                    emitter.xor_rr(RAX, RAX);
                    emitter.jmp_label(epilogue_label);
                }
            }
        }

        emitter.bind(error_label);
        emitter.xor_rr(RAX, RAX);
        emitter.bind(epilogue_label);
        for &(slot, register) in &register_vars {
            emitter.mov_mr(R13, (slot as i32) * 8, register);
        }
        emitter.add_rsp(8);
        emitter.push_slice(&[0x41, 0x5C]); // pop r12
        emitter.push_slice(&[0x41, 0x5F]); // pop r15
        emitter.push_slice(&[0x41, 0x5E]); // pop r14
        emitter.push_slice(&[0x41, 0x5D]); // pop r13
        emitter.push(0x5B); // pop rbx
        emitter.push(0x5D); // pop rbp
        emitter.push(0xC3); // ret

        for helper in helpers {
            let helper_label = *helper_labels
                .get(&helper.name)
                .ok_or_else(|| JitError::InvalidIr("missing helper label".to_string()))?;
            emitter.bind(helper_label);
            let h_blocks: Vec<usize> = (0..helper.function.blocks.len())
                .map(|_| emitter.new_label())
                .collect();
            let h_error = emitter.new_label();
            let h_epilogue = emitter.new_label();

            emitter.push(0x55); // push rbp
            emitter.push(0x53); // push rbx
            emitter.push_slice(&[0x41, 0x55]); // push r13
            emitter.push_slice(&[0x41, 0x56]); // push r14
            emitter.push_slice(&[0x41, 0x57]); // push r15
            emitter.mov_rr(RBP, RSP);
            let frame_values =
                helper.function.value_count as usize + helper.max_phis + helper.arity;
            let frame_bytes = ((frame_values * 8).div_ceil(16) * 16) as i32;
            emitter.sub_rsp(frame_bytes);
            emitter.mov_rr(RBX, RSP);
            for (arg_index, slot) in helper.arg_slots.iter().enumerate() {
                emitter.mov_rm(RBP, 48 + (arg_index as i32) * 8, RAX);
                emitter.mov_mr(RBX, (*slot as i32) * 8, RAX);
            }
            emitter.jmp_label(h_blocks[0]);
            for (index, block) in helper.function.blocks.iter().enumerate() {
                emitter.bind(h_blocks[index]);
                for instruction in &block.instructions {
                    let context = EmitContext {
                        constants,
                        prepared,
                        helpers,
                        helper_labels: &helper_labels,
                        arg_slots: Some(&helper.arg_slots),
                        register_vars: &[],
                    };
                    emit_instruction(&mut emitter, &context, instruction, &h_error)?;
                }
                match &block.terminator {
                    IrTerminator::Jump(target) => {
                        emit_edge(&mut emitter, &helper.function, block.id, *target, &h_blocks)?;
                    }
                    IrTerminator::Branch {
                        condition,
                        if_true,
                        if_false,
                    } => {
                        let false_edge = emitter.new_label();
                        emit_truthy_test(
                            &mut emitter,
                            *condition,
                            block.offset,
                            &h_error,
                            &false_edge,
                        );
                        emit_edge(
                            &mut emitter,
                            &helper.function,
                            block.id,
                            *if_true,
                            &h_blocks,
                        )?;
                        emitter.bind(false_edge);
                        emit_edge(
                            &mut emitter,
                            &helper.function,
                            block.id,
                            *if_false,
                            &h_blocks,
                        )?;
                    }
                    IrTerminator::Return(Some(value)) => {
                        emitter.mov_rm(RBX, (*value as i32) * 8, RAX);
                        emitter.jmp_label(h_epilogue);
                    }
                    IrTerminator::Return(None) => {
                        emitter.xor_rr(RAX, RAX);
                        emitter.jmp_label(h_epilogue);
                    }
                }
            }
            emitter.bind(h_error);
            emitter.xor_rr(RAX, RAX);
            emitter.bind(h_epilogue);
            emitter.add_rsp(frame_bytes);
            emitter.push_slice(&[0x41, 0x5F]); // pop r15
            emitter.push_slice(&[0x41, 0x5E]); // pop r14
            emitter.push_slice(&[0x41, 0x5D]); // pop r13
            emitter.push(0x5B); // pop rbx
            emitter.push(0x5D); // pop rbp
            emitter.push(0xC3); // ret
        }

        let (code, relocations) = emitter.finish()?;
        if code.len() > MAX_NATIVE_CODE_BYTES {
            return Err(JitError::TooLarge(format!(
                "emitted {} bytes of native code, above limit {MAX_NATIVE_CODE_BYTES}",
                code.len()
            )));
        }
        let executable = ExecutableMemory::new(&code)?;
        Ok((code, executable, relocations))
    }

    fn trampoline_address(symbol: AotSymbol) -> usize {
        match symbol {
            AotSymbol::Truthy => rt_truthy as *const () as usize,
            AotSymbol::Binary => rt_binary as *const () as usize,
            AotSymbol::BinaryGuarded => rt_binary_guarded as *const () as usize,
            AotSymbol::Unary => rt_unary as *const () as usize,
            AotSymbol::Say => rt_say as *const () as usize,
            AotSymbol::Store => rt_store as *const () as usize,
            AotSymbol::UnknownVar => rt_unknown_var as *const () as usize,
            AotSymbol::Step => rt_step as *const () as usize,
            AotSymbol::LoopTurn => rt_loop_turn as *const () as usize,
            AotSymbol::LoopReset => rt_loop_reset as *const () as usize,
            AotSymbol::Recycle => rt_recycle as *const () as usize,
            AotSymbol::ReturnOffset => rt_return_offset as *const () as usize,
            AotSymbol::CallDepth => rt_call_depth as *const () as usize,
        }
    }

    pub(crate) fn map_code(code: &[u8]) -> std::result::Result<ExecutableMemory, JitError> {
        ExecutableMemory::new(code)
    }

    /// Patches an AOT machine-code buffer's absolute immediates for this
    /// process.
    pub(crate) fn relocate(
        code: &[u8],
        relocations: &[AotRelocation],
        recycle_live: &[Option<Box<[ValueId]>>],
    ) -> std::result::Result<Vec<u8>, JitError> {
        if code.is_empty() {
            return Err(JitError::InvalidIr(
                "AOT payload carries no machine code".to_string(),
            ));
        }
        let mut patched = code.to_vec();
        for relocation in relocations {
            let offset = relocation.offset as usize;
            let end = offset
                .checked_add(8)
                .ok_or_else(|| JitError::InvalidIr("AOT relocation offset overflow".to_string()))?;
            if end > patched.len() {
                return Err(JitError::InvalidIr(format!(
                    "AOT relocation at offset {} is outside {} code bytes",
                    relocation.offset,
                    patched.len()
                )));
            }
            let address = match relocation.kind {
                AotRelocationKind::Trampoline(symbol) => trampoline_address(symbol),
                AotRelocationKind::LiveList(block) => {
                    let live = recycle_live
                        .get(block as usize)
                        .and_then(|entry| entry.as_deref())
                        .ok_or_else(|| {
                            JitError::InvalidIr(format!(
                                "AOT live-list relocation names block {block}, which has no root list"
                            ))
                        })?;
                    live.as_ptr() as usize
                }
            };
            patched[offset..end].copy_from_slice(&(address as i64).to_le_bytes());
        }
        Ok(patched)
    }

    fn emit_loop_resets(emitter: &mut Emitter, resets: Option<&Vec<usize>>) {
        let Some(indices) = resets else {
            return;
        };
        for &loop_index in indices {
            emitter.mov_rm(R15, OFF_LOOP_DATA, R10);
            emitter.xor_rr(RDX, RDX);
            emitter.mov_mr(R10, loop_index as i32 * 8, RDX);
        }
    }

    /// Charges one statement step inline and only enters the runtime trampoline
    /// on the boundary where the exact Limit error must be produced.
    fn emit_step_guard(emitter: &mut Emitter, offset: u32, error_label: &usize) {
        let ok = emitter.new_label();
        let slow = emitter.new_label();
        let done = emitter.new_label();
        emitter.mov_rm(R15, OFF_STEPS, RDX);
        emitter.mov_rm(R15, OFF_MAX_STEPS, RSI);
        emitter.cmp_rr(RDX, RSI);
        emitter.jcc_label(0x82, ok); // jb: budget remains (unsigned)
        emitter.jmp_label(slow);
        emitter.bind(ok);
        emitter.add_mem_imm8(R15, OFF_STEPS, 1);
        emitter.jmp_label(done);
        emitter.bind(slow);
        emitter.mov_arg_ri(0, offset as i64);
        emitter.mov_arg_rr(1, R15);
        emitter.call_abs(rt_step as *const () as usize);
        emit_error_check(emitter, error_label);
        emitter.bind(done);
    }

    /// Enforces one loop turn (iteration cap + step charge) inline, taking the
    /// runtime trampoline only when an exact Limit error is actually due.
    fn emit_loop_turn_guard(
        emitter: &mut Emitter,
        loop_index: u32,
        offset: u32,
        error_label: &usize,
    ) {
        let ok = emitter.new_label();
        let slow = emitter.new_label();
        let step_ok = emitter.new_label();
        let step_slow = emitter.new_label();
        let done = emitter.new_label();
        emitter.mov_rm(R15, OFF_LOOP_DATA, R10);
        emitter.mov_rm(R10, loop_index as i32 * 8, RDX);
        emitter.mov_rm(R15, OFF_MAX_ITERATIONS, RSI);
        emitter.cmp_rr(RDX, RSI);
        emitter.jcc_label(0x82, ok); // jb: below iteration cap (unsigned)
        emitter.jmp_label(slow);
        emitter.bind(slow);
        emitter.mov_arg_ri(0, loop_index as i64);
        emitter.mov_arg_ri(1, offset as i64);
        emitter.mov_arg_rr(2, R15);
        emitter.call_abs(rt_loop_turn as *const () as usize);
        emit_error_check(emitter, error_label);
        emitter.jmp_label(done);
        emitter.bind(ok);
        emitter.add_mem_imm8(R10, loop_index as i32 * 8, 1);
        emitter.mov_rm(R15, OFF_STEPS, RDX);
        emitter.mov_rm(R15, OFF_MAX_STEPS, RSI);
        emitter.cmp_rr(RDX, RSI);
        emitter.jcc_label(0x82, step_ok); // jb: step budget remains (unsigned)
        emitter.jmp_label(step_slow);
        emitter.bind(step_ok);
        emitter.add_mem_imm8(R15, OFF_STEPS, 1);
        emitter.jmp_label(done);
        emitter.bind(step_slow);
        emitter.mov_arg_ri(0, offset as i64);
        emitter.mov_arg_rr(1, R15);
        emitter.call_abs(rt_step as *const () as usize);
        emit_error_check(emitter, error_label);
        emitter.bind(done);
    }

    fn emit_edge(
        emitter: &mut Emitter,
        function: &IrFunction,
        from: BlockId,
        to: BlockId,
        block_labels: &[usize],
    ) -> std::result::Result<(), JitError> {
        let target = function
            .blocks
            .get(to as usize)
            .ok_or_else(|| JitError::InvalidIr(format!("edge targets missing block {to}")))?;
        if !target.phis.is_empty() {
            let scratch_base = function.value_count as i32;
            let mut copies = Vec::with_capacity(target.phis.len());
            for (index, phi) in target.phis.iter().enumerate() {
                let source = phi
                    .inputs
                    .iter()
                    .find(|(pred, _)| *pred == from)
                    .map(|(_, value)| *value)
                    .ok_or_else(|| {
                        JitError::InvalidIr(format!(
                            "phi in block {to} has no input from predecessor block {from}"
                        ))
                    })?;
                let scratch = scratch_base + index as i32;
                emitter.mov_rm(RBX, (source as i32) * 8, RAX);
                emitter.mov_mr(RBX, scratch * 8, RAX);
                copies.push(phi.result);
            }
            for (index, result) in copies.into_iter().enumerate() {
                let scratch = scratch_base + index as i32;
                emitter.mov_rm(RBX, scratch * 8, RAX);
                emitter.mov_mr(RBX, (result as i32) * 8, RAX);
            }
        }
        let label = block_labels
            .get(to as usize)
            .copied()
            .ok_or_else(|| JitError::InvalidIr(format!("missing label for block {to}")))?;
        emitter.jmp_label(label);
        Ok(())
    }

    /// Tests a tagged SSA value for truthiness, jumping to `false_label` when
    /// it is falsey and falling through when it is truthy. The common integer
    /// and yes/no encodings are handled inline; boxed values (text/list/record)
    /// retain the exact runtime semantics through `rt_truthy`.
    fn emit_truthy_test(
        emitter: &mut Emitter,
        condition: ValueId,
        offset: u32,
        error_label: &usize,
        false_label: &usize,
    ) {
        let not_int = emitter.new_label();
        let not_bool = emitter.new_label();
        let done = emitter.new_label();
        emitter.mov_rm(RBX, (condition as i32) * 8, RAX);
        emitter.cmp_ri32(RAX, TAG_NOTHING as i32);
        emitter.jcc_label(0x84, *false_label); // je: nothing is falsey
        emitter.test_ri32(RAX, 1);
        emitter.jcc_label(0x84, not_int);
        emitter.cmp_ri32(RAX, TAG_INT as i32);
        emitter.jcc_label(0x84, *false_label); // je: integer zero
        emitter.jmp_label(done);
        emitter.bind(not_int);
        emitter.mov_rr(RDX, RAX);
        emitter.and_ri8(RDX, TAG_FLOAT_MASK as u8);
        emitter.cmp_ri32(RDX, TAG_BOOL as i32);
        emitter.jcc_label(0x85, not_bool); // jne: boxed or float
        emitter.cmp_ri32(RAX, TAG_BOOL as i32);
        emitter.jcc_label(0x84, *false_label); // je: false boolean
        emitter.jmp_label(done);
        emitter.bind(not_bool);
        emitter.mov_arg_rr(0, RAX);
        emitter.mov_arg_ri(1, offset as i64);
        emitter.mov_arg_rr(2, R15);
        emitter.call_abs(rt_truthy as *const () as usize);
        emit_error_check(emitter, error_label);
        emitter.test_eax_eax();
        emitter.jcc_label(0x84, *false_label);
        emitter.bind(done);
    }

    fn emit_error_check(emitter: &mut Emitter, error_label: &usize) {
        emitter.mov_rm(R15, OFF_ERROR, RDX);
        emitter.test_rr(RDX, RDX);
        emitter.jcc_label(0x85, *error_label); // jnz
    }

    fn store_result(emitter: &mut Emitter, result: Option<ValueId>) {
        if let Some(result) = result {
            emitter.mov_mr(RBX, (result as i32) * 8, RAX);
        }
    }

    fn emit_instruction(
        emitter: &mut Emitter,
        context: &EmitContext<'_>,
        instruction: &crate::bytecode::ir::IrInstruction,
        error_label: &usize,
    ) -> std::result::Result<(), JitError> {
        let constants = context.constants;
        let prepared = context.prepared;
        let helpers = context.helpers;
        let helper_labels = context.helper_labels;
        let arg_slots = context.arg_slots;
        let register_vars = context.register_vars;
        let offset = instruction.offset;
        if prepared.charge_every_instruction || prepared.statement_offsets.contains(&offset) {
            emit_step_guard(emitter, offset, error_label);
        }
        match &instruction.op {
            IrOp::Nop | IrOp::Pop(_) => {}
            IrOp::Parameter(index) => {
                let slots = arg_slots.ok_or_else(|| {
                    JitError::InvalidIr(
                        "a helper parameter reached main native emission".to_string(),
                    )
                })?;
                let slot = *slots.get(*index as usize).ok_or_else(|| {
                    JitError::InvalidIr(format!(
                        "helper parameter index {index} is out of range for {} parameter(s)",
                        slots.len()
                    ))
                })?;
                emitter.mov_rm(RBX, (slot as i32) * 8, RAX);
                store_result(emitter, instruction.result);
            }
            IrOp::Const(index) => {
                emitter.mov_rm(R14, (*index as i32) * 8, RAX);
                store_result(emitter, instruction.result);
            }
            IrOp::Load { name, receiver } => {
                let slot = name_slot_of(constants, prepared, *name, offset)?;
                let ok = emitter.new_label();
                if let Some(&(_, register)) = register_vars.iter().find(|(s, _)| *s == slot) {
                    emitter.mov_rr(RAX, register);
                } else {
                    emitter.mov_rm(R13, (slot as i32) * 8, RAX);
                }
                emitter.cmp_ri32(RAX, TAG_UNBOUND as i32);
                if *receiver {
                    emitter.jcc_label(0x85, ok); // jne: binding exists
                    emitter.mov_ri(RAX, TAG_NOTHING);
                    emitter.bind(ok);
                } else {
                    emitter.jcc_label(0x85, ok); // jne
                    emitter.mov_arg_ri(0, slot as i64);
                    emitter.mov_arg_ri(1, offset as i64);
                    emitter.mov_arg_rr(2, R15);
                    emitter.call_abs(rt_unknown_var as *const () as usize);
                    emitter.jmp_label(*error_label);
                    emitter.bind(ok);
                }
                store_result(emitter, instruction.result);
            }
            IrOp::Store { name, value } => {
                let slot = name_slot_of(constants, prepared, *name, offset)?;
                let mapped = register_vars
                    .iter()
                    .find(|(s, _)| *s == slot)
                    .map(|(_, register)| *register);
                let slow = emitter.new_label();
                let done = emitter.new_label();
                emitter.mov_rm(R15, OFF_CONSTANT_FLAGS_PTR, R10);
                emitter.movzx_r64_mem8(RDX, R10, slot as i32);
                emitter.test_rr(RDX, RDX);
                emitter.jcc_label(0x85, slow); // jnz: constant assignment error
                emitter.mov_rm(RBX, (*value as i32) * 8, RAX);
                if let Some(register) = mapped {
                    emitter.mov_rr(register, RAX);
                } else {
                    emitter.mov_mr(R13, (slot as i32) * 8, RAX);
                }
                emitter.jmp_label(done);
                emitter.bind(slow);
                emitter.mov_arg_rm(0, RBX, (*value as i32) * 8);
                emitter.mov_arg_ri(1, slot as i64);
                emitter.mov_arg_ri(2, 0);
                emitter.mov_arg_ri(3, offset as i64);
                emitter.mov_arg_rr(4, R15);
                emitter.call_abs(rt_store as *const () as usize);
                emit_error_check(emitter, error_label);
                if let Some(register) = mapped {
                    emitter.mov_rr(register, RAX);
                }
                emitter.bind(done);
            }
            IrOp::DeclareConst { name, value } => {
                let slot = name_slot_of(constants, prepared, *name, offset)?;
                emitter.mov_arg_rm(0, RBX, (*value as i32) * 8);
                emitter.mov_arg_ri(1, slot as i64);
                emitter.mov_arg_ri(2, 1);
                emitter.mov_arg_ri(3, offset as i64);
                emitter.mov_arg_rr(4, R15);
                emitter.call_abs(rt_store as *const () as usize);
                emit_error_check(emitter, error_label);
            }
            IrOp::DropBinding(name) => {
                // See the portable evaluator: top-level `DROP` is a no-op
                // because only globals exist in the supported native subset.
                let _slot = name_slot_of(constants, prepared, *name, offset)?;
            }
            IrOp::DefFunction { .. } => {
                emitter.mov_ri(RAX, TAG_NOTHING);
                store_result(emitter, instruction.result);
            }
            IrOp::Copy(value) => {
                emitter.mov_rm(RBX, (*value as i32) * 8, RAX);
                store_result(emitter, instruction.result);
            }
            IrOp::Binary {
                opcode,
                left,
                right,
            } => {
                let op_id = binary_op_id(*opcode).ok_or(JitError::UnsupportedOpcode {
                    offset,
                    opcode: *opcode,
                })?;
                if matches!(op_id, 0..=2) {
                    let guarded_fallback = emitter.new_label();
                    let runtime_fallback = emitter.new_label();
                    let not_both_ints = emitter.new_label();
                    let overflow = emitter.new_label();
                    let done = emitter.new_label();
                    emitter.mov_rm(RBX, (*left as i32) * 8, RAX);
                    emitter.mov_rm(RBX, (*right as i32) * 8, RCX);
                    emitter.mov_rr(RDX, RAX);
                    emitter.and_rr(RDX, RCX);
                    emitter.test_ri32(RDX, 1);
                    emitter.jcc_label(0x84, not_both_ints); // jz -> not both ints
                    emitter.sar_ri(RAX, 1);
                    emitter.sar_ri(RCX, 1);
                    match op_id {
                        0 => {
                            emitter.add_rr(RAX, RCX);
                            emitter.jcc_label(0x80, overflow); // jo
                        }
                        1 => {
                            emitter.sub_rr(RAX, RCX);
                            emitter.jcc_label(0x80, overflow); // jo
                        }
                        _ => {
                            emitter.imul_rr(RAX, RCX);
                            emitter.jcc_label(0x80, overflow); // jo
                        }
                    }
                    emitter.mov_ri(RDX, MAX_SAFE_INT);
                    emitter.cmp_rr(RAX, RDX);
                    emitter.jcc_label(0x8F, overflow); // jg
                    emitter.mov_ri(RDX, MIN_SAFE_INT);
                    emitter.cmp_rr(RAX, RDX);
                    emitter.jcc_label(0x8C, overflow); // jl
                    emitter.add_rr(RAX, RAX);
                    emitter.or_ri8(RAX, 1);
                    emitter.add_mem_imm8(R15, OFF_INT_HITS, 1);
                    emitter.jmp_label(done);

                    emitter.bind(overflow);
                    emitter.add_mem_imm8(R15, OFF_OVERFLOW, 1);
                    emitter.jmp_label(guarded_fallback);

                    emitter.bind(not_both_ints);
                    // A numeric operand is either an inline int (low bit set)
                    // or an unboxed float (low three bits `TAG_FLOAT`).
                    let left_is_int = emitter.new_label();
                    emitter.test_ri32(RAX, 1);
                    emitter.jcc_label(0x85, left_is_int);
                    emitter.mov_rr(RSI, RAX);
                    emitter.and_ri8(RSI, 7);
                    emitter.cmp_ri32(RSI, TAG_FLOAT as i32);
                    emitter.jcc_label(0x85, guarded_fallback);
                    emitter.bind(left_is_int);
                    let right_is_int = emitter.new_label();
                    emitter.test_ri32(RCX, 1);
                    emitter.jcc_label(0x85, right_is_int);
                    emitter.mov_rr(RSI, RCX);
                    emitter.and_ri8(RSI, 7);
                    emitter.cmp_ri32(RSI, TAG_FLOAT as i32);
                    emitter.jcc_label(0x85, guarded_fallback);
                    emitter.bind(right_is_int);

                    // Convert both operands to XMM0/XMM1 as unboxed `f64`.
                    let left_float = emitter.new_label();
                    let left_done = emitter.new_label();
                    emitter.test_ri32(RAX, 1);
                    emitter.jcc_label(0x84, left_float);
                    emitter.mov_rr(RSI, RAX);
                    emitter.sar_ri(RSI, 1);
                    emitter.cvtsi2sd(XMM0, RSI);
                    emitter.jmp_label(left_done);
                    emitter.bind(left_float);
                    emitter.mov_rm(R15, OFF_FLOAT_DATA, R10);
                    emitter.mov_rr(RSI, RAX);
                    emitter.sar_ri(RSI, 3);
                    emitter.shl_ri(RSI, 3);
                    emitter.add_rr(R10, RSI);
                    emitter.movsd_xmm_mem(XMM0, R10, 0);
                    emitter.bind(left_done);

                    let right_float = emitter.new_label();
                    let right_done = emitter.new_label();
                    emitter.test_ri32(RCX, 1);
                    emitter.jcc_label(0x84, right_float);
                    emitter.mov_rr(RSI, RCX);
                    emitter.sar_ri(RSI, 1);
                    emitter.cvtsi2sd(XMM1, RSI);
                    emitter.jmp_label(right_done);
                    emitter.bind(right_float);
                    emitter.mov_rm(R15, OFF_FLOAT_DATA, R10);
                    emitter.mov_rr(RSI, RCX);
                    emitter.sar_ri(RSI, 3);
                    emitter.shl_ri(RSI, 3);
                    emitter.add_rr(R10, RSI);
                    emitter.movsd_xmm_mem(XMM1, R10, 0);
                    emitter.bind(right_done);

                    match op_id {
                        0 => emitter.sse_binary(0x58, XMM0, XMM1),
                        1 => emitter.sse_binary(0x5C, XMM0, XMM1),
                        _ => emitter.sse_binary(0x59, XMM0, XMM1),
                    }

                    // A non-finite result must take the runtime path so the
                    // exact `Error::Runtime` message and span are produced.
                    emitter.movq_gpr_xmm(R10, XMM0);
                    emitter.mov_ri(R8, 0x7ff0_0000_0000_0000_u64 as i64);
                    emitter.mov_rr(R9, R10);
                    emitter.and_rr(R9, R8);
                    emitter.cmp_rr(R9, R8);
                    emitter.jcc_label(0x84, runtime_fallback);

                    // Encode an exact safe integer result inline, like
                    // `tag_value_at`, so long loops do not consume float slots
                    // for values that are integers.
                    let allocate_float = emitter.new_label();
                    emitter.mov_ri(R8, i64::MIN);
                    emitter.cmp_rr(R10, R8);
                    emitter.jcc_label(0x84, allocate_float); // -0.0 keeps its sign
                    emitter.cvttsd2si(R9, XMM0);
                    emitter.cvtsi2sd(XMM1, R9);
                    emitter.ucomisd(XMM0, XMM1);
                    emitter.jcc_label(0x85, allocate_float); // not integral
                    emitter.mov_ri(R8, MAX_SAFE_INT);
                    emitter.cmp_rr(R9, R8);
                    emitter.jcc_label(0x8F, allocate_float);
                    emitter.mov_ri(R8, MIN_SAFE_INT);
                    emitter.cmp_rr(R9, R8);
                    emitter.jcc_label(0x8C, allocate_float);
                    emitter.mov_rr(RAX, R9);
                    emitter.shl_ri(RAX, 1);
                    emitter.or_ri8(RAX, 1);
                    emitter.add_mem_imm8(R15, OFF_FLOAT_HITS, 1);
                    emitter.jmp_label(done);

                    emitter.bind(allocate_float);
                    let allocate_new = emitter.new_label();
                    let have_float_slot = emitter.new_label();
                    emitter.mov_rm(R15, OFF_FLOAT_FREE_LEN, RDX);
                    emitter.test_rr(RDX, RDX);
                    emitter.jcc_label(0x84, allocate_new); // jz: free stack empty
                    emitter.mov_rm(R15, OFF_FLOAT_FREE_DATA, R10);
                    emitter.mov_rr(RSI, RDX);
                    emitter.shl_ri(RSI, 3);
                    emitter.add_rr(R10, RSI);
                    emitter.mov_rm(R10, -8, RDX);
                    emitter.add_mem_imm8(R15, OFF_FLOAT_FREE_LEN, 0xFF); // len -= 1
                    emitter.jmp_label(have_float_slot);

                    emitter.bind(allocate_new);
                    emitter.mov_rm(R15, OFF_FLOAT_COUNT, RDX);
                    emitter.mov_rm(R15, OFF_FLOAT_LIMIT, RSI);
                    emitter.cmp_rr(RDX, RSI);
                    emitter.jcc_label(0x8D, runtime_fallback); // jge cap
                    emitter.add_mem_imm8(R15, OFF_FLOAT_COUNT, 1);

                    emitter.bind(have_float_slot);
                    emitter.mov_rm(R15, OFF_FLOAT_DATA, R10);
                    emitter.mov_rr(RSI, RDX);
                    emitter.shl_ri(RSI, 3);
                    emitter.add_rr(R10, RSI);
                    emitter.movsd_mem_xmm(R10, 0, XMM0);
                    emitter.add_mem_imm8(R15, OFF_FLOAT_HITS, 1);
                    emitter.mov_rr(RAX, RDX);
                    emitter.shl_ri(RAX, 3);
                    emitter.or_ri8(RAX, TAG_FLOAT as u8);
                    emitter.jmp_label(done);

                    emitter.bind(guarded_fallback);
                    emitter.mov_arg_ri(0, op_id as i64);
                    emitter.mov_arg_rm(1, RBX, (*left as i32) * 8);
                    emitter.mov_arg_rm(2, RBX, (*right as i32) * 8);
                    emitter.mov_arg_ri(3, offset as i64);
                    emitter.mov_arg_rr(4, R15);
                    emitter.call_abs(rt_binary_guarded as *const () as usize);
                    emitter.jmp_label(done);

                    emitter.bind(runtime_fallback);
                    emitter.mov_arg_ri(0, op_id as i64);
                    emitter.mov_arg_rm(1, RBX, (*left as i32) * 8);
                    emitter.mov_arg_rm(2, RBX, (*right as i32) * 8);
                    emitter.mov_arg_ri(3, offset as i64);
                    emitter.mov_arg_rr(4, R15);
                    emitter.call_abs(rt_binary as *const () as usize);

                    emitter.bind(done);
                    emit_error_check(emitter, error_label);
                } else if matches!(op_id, 5..=10) {
                    // Integer comparisons stay in registers and produce the
                    // canonical inline boolean tag; mixed/boxed operands take
                    // the exact runtime path for full coercion semantics.
                    let not_both_ints = emitter.new_label();
                    let true_value = emitter.new_label();
                    let fast_done = emitter.new_label();
                    let finished = emitter.new_label();
                    emitter.mov_rm(RBX, (*left as i32) * 8, RAX);
                    emitter.mov_rm(RBX, (*right as i32) * 8, RCX);
                    emitter.mov_rr(RDX, RAX);
                    emitter.and_rr(RDX, RCX);
                    emitter.test_ri32(RDX, 1);
                    emitter.jcc_label(0x84, not_both_ints);
                    emitter.sar_ri(RAX, 1);
                    emitter.sar_ri(RCX, 1);
                    emitter.cmp_rr(RAX, RCX);
                    let condition = match op_id {
                        5 => 0x84, // je
                        6 => 0x85, // jne
                        7 => 0x8C, // jl
                        8 => 0x8E, // jle
                        9 => 0x8F, // jg
                        _ => 0x8D, // jge
                    };
                    emitter.jcc_label(condition, true_value);
                    emitter.mov_ri(RAX, encode_bool(false));
                    emitter.jmp_label(fast_done);
                    emitter.bind(true_value);
                    emitter.mov_ri(RAX, encode_bool(true));
                    emitter.bind(fast_done);
                    emitter.add_mem_imm8(R15, OFF_INT_HITS, 1);
                    emitter.jmp_label(finished);
                    emitter.bind(not_both_ints);
                    emitter.mov_arg_ri(0, op_id as i64);
                    emitter.mov_arg_rm(1, RBX, (*left as i32) * 8);
                    emitter.mov_arg_rm(2, RBX, (*right as i32) * 8);
                    emitter.mov_arg_ri(3, offset as i64);
                    emitter.mov_arg_rr(4, R15);
                    emitter.call_abs(rt_binary as *const () as usize);
                    emitter.bind(finished);
                    emit_error_check(emitter, error_label);
                } else {
                    emitter.mov_arg_ri(0, op_id as i64);
                    emitter.mov_arg_rm(1, RBX, (*left as i32) * 8);
                    emitter.mov_arg_rm(2, RBX, (*right as i32) * 8);
                    emitter.mov_arg_ri(3, offset as i64);
                    emitter.mov_arg_rr(4, R15);
                    emitter.call_abs(rt_binary as *const () as usize);
                    emit_error_check(emitter, error_label);
                }
                store_result(emitter, instruction.result);
            }
            IrOp::Unary { opcode, operand } => {
                let op_id = unary_op_id(*opcode).ok_or(JitError::UnsupportedOpcode {
                    offset,
                    opcode: *opcode,
                })?;
                emitter.mov_arg_ri(0, op_id as i64);
                emitter.mov_arg_rm(1, RBX, (*operand as i32) * 8);
                emitter.mov_arg_ri(2, offset as i64);
                emitter.mov_arg_rr(3, R15);
                emitter.call_abs(rt_unary as *const () as usize);
                emit_error_check(emitter, error_label);
                store_result(emitter, instruction.result);
            }
            IrOp::Call { name, args } => {
                let callee_name = match constants.get(*name as usize) {
                    Some(Constant::Text(text)) => text.clone(),
                    _ => {
                        return Err(JitError::InvalidIr(format!(
                            "call at offset {offset} does not name a text constant"
                        )))
                    }
                };
                let label = helper_labels.get(&callee_name).copied().ok_or_else(|| {
                    JitError::UnsupportedOperation(format!(
                        "call to '{callee_name}' at offset {offset} has no compiled native helper"
                    ))
                })?;
                let helper = helpers
                    .iter()
                    .find(|helper| helper.name == callee_name)
                    .ok_or_else(|| {
                        JitError::UnsupportedOperation(format!(
                            "call to '{callee_name}' at offset {offset} has no helper metadata"
                        ))
                    })?;
                if args.len() != helper.arity {
                    return Err(JitError::InvalidIr(format!(
                        "call to '{callee_name}' at offset {offset} passes {} argument(s), expected {}",
                        args.len(),
                        helper.arity
                    )));
                }
                let depth_ok = emitter.new_label();
                emitter.mov_rm(R15, OFF_CALL_DEPTH, RDX);
                emitter.mov_rm(R15, OFF_MAX_CALL_DEPTH, RSI);
                emitter.cmp_rr(RDX, RSI);
                emitter.jcc_label(0x82, depth_ok); // jb: below call-depth cap (unsigned)
                emitter.mov_arg_ri(0, *name as i64);
                emitter.mov_arg_ri(1, offset as i64);
                emitter.mov_arg_rr(2, R15);
                emitter.call_abs(rt_call_depth as *const () as usize);
                emit_error_check(emitter, error_label);
                emitter.bind(depth_ok);
                emitter.add_mem_imm8(R15, OFF_CALL_DEPTH, 1);
                let slots = (args.len() + 1) & !1;
                let bytes = (slots * 8) as i32;
                emitter.sub_rsp(bytes);
                for (index, arg) in args.iter().enumerate() {
                    emitter.mov_rm(RBX, (*arg as i32) * 8, RAX);
                    emitter.mov_mr(RSP, (index * 8) as i32, RAX);
                }
                emitter.call_label(label);
                emitter.add_rsp(bytes);
                emitter.add_mem_imm8(R15, OFF_CALL_DEPTH, 0xFF); // depth -= 1
                emit_error_check(emitter, error_label);
                store_result(emitter, instruction.result);
            }
            IrOp::Say(value) => {
                emitter.mov_arg_rm(0, RBX, (*value as i32) * 8);
                emitter.mov_arg_ri(1, offset as i64);
                emitter.mov_arg_rr(2, R15);
                emitter.call_abs(rt_say as *const () as usize);
                emit_error_check(emitter, error_label);
            }
            IrOp::Print(_) => {
                return Err(JitError::UnsupportedOpcode {
                    offset,
                    opcode: Opcode::Print,
                });
            }
            IrOp::LoopSetup { opcode, .. } => {
                return Err(JitError::UnsupportedOpcode {
                    offset,
                    opcode: *opcode,
                });
            }
            IrOp::StoreLoopVariable(_) => {
                return Err(JitError::UnsupportedOperation(
                    "loop-variable store has no explicit iterator state in the IR".to_string(),
                ));
            }
        }
        Ok(())
    }

    fn name_slot_of(
        constants: &[Constant],
        prepared: &Prepared,
        name_constant: u32,
        offset: u32,
    ) -> std::result::Result<usize, JitError> {
        if !matches!(
            constants.get(name_constant as usize),
            Some(Constant::Text(_))
        ) {
            return Err(JitError::InvalidIr(format!(
                "name constant {name_constant} at offset {offset} is not text"
            )));
        }
        prepared
            .name_slots
            .get(name_constant as usize)
            .copied()
            .flatten()
            .ok_or_else(|| {
                JitError::InvalidIr(format!(
                    "name constant {name_constant} at offset {offset} has no variable slot"
                ))
            })
    }
}

#[cfg(all(unix, target_arch = "x86_64"))]
use native::ExecutableMemory;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::ir::IrInstruction;

    #[test]
    fn edge_inlined_callee_dropped_parameter_reload_is_refused() {
        use crate::bytecode::format::{Block, BlockKind, Instruction};

        let constants = vec![Constant::Text("x".to_string())];
        let callee_block = Block {
            name: "f".to_string(),
            kind: BlockKind::Function,
            arity: 1,
            params: vec!["x".to_string()],
            code: vec![
                Instruction {
                    opcode: Opcode::Drop,
                    arg: 0,
                    aux: 0,
                    line: 1,
                    column: 1,
                },
                Instruction {
                    opcode: Opcode::Load,
                    arg: 0,
                    aux: 0,
                    line: 2,
                    column: 5,
                },
                Instruction {
                    opcode: Opcode::Return,
                    arg: 0,
                    aux: 0,
                    line: 2,
                    column: 5,
                },
            ],
            blocks: Vec::new(),
        };
        let callee = IrFunction {
            name: "f".to_string(),
            value_count: 1,
            blocks: vec![IrBlock {
                id: 0,
                offset: 0,
                stack_depth: 0,
                phis: Vec::new(),
                instructions: vec![
                    IrInstruction {
                        offset: 0,
                        result: None,
                        op: IrOp::DropBinding(0),
                    },
                    IrInstruction {
                        offset: 1,
                        result: Some(0),
                        op: IrOp::Load {
                            name: 0,
                            receiver: false,
                        },
                    },
                ],
                terminator: IrTerminator::Return(Some(0)),
            }],
        };
        let args = [7];
        let site = InlineCallSite {
            offset: 0,
            line: 1,
            column: 1,
            result: Some(1),
        };
        let mut spans = Vec::new();
        let mut inline_offsets = BTreeMap::new();
        let mut next_value = 2;
        let mut emit = InlineEmitter {
            spans: &mut spans,
            inline_offsets: &mut inline_offsets,
            next_value: &mut next_value,
        };
        let inlined =
            inline_callee_body(&callee_block, &callee, &args, site, &constants, &mut emit);
        assert!(
            inlined.is_none(),
            "a parameter dropped before a later load must refuse inlining"
        );
    }

    #[test]
    fn edge_osr_region_rejects_value_defined_before_entry_block() {
        let constants = vec![Constant::Number(5.0), Constant::Number(1.0)];
        let function = IrFunction {
            name: "main".to_string(),
            value_count: 3,
            blocks: vec![
                IrBlock {
                    id: 0,
                    offset: 0,
                    stack_depth: 0,
                    phis: Vec::new(),
                    instructions: vec![
                        IrInstruction {
                            offset: 0,
                            result: Some(0),
                            op: IrOp::Const(0),
                        },
                        IrInstruction {
                            offset: 1,
                            result: Some(1),
                            op: IrOp::Const(1),
                        },
                    ],
                    terminator: IrTerminator::Jump(1),
                },
                IrBlock {
                    id: 1,
                    offset: 2,
                    stack_depth: 0,
                    phis: Vec::new(),
                    instructions: vec![IrInstruction {
                        offset: 2,
                        result: Some(2),
                        op: IrOp::Binary {
                            opcode: Opcode::Add,
                            left: 0,
                            right: 1,
                        },
                    }],
                    terminator: IrTerminator::Return(Some(2)),
                },
            ],
        };
        let stack_layout = vec![Vec::new(), Vec::new(), vec![0, 1], vec![2]];
        let program = compile_internal(
            &function,
            &constants,
            BackendKind::Portable,
            CompileSource {
                spans: None,
                source: None,
                source_sites: None,
                stack_layout: Some(stack_layout),
                inline_offsets: BTreeMap::new(),
            },
            Vec::new(),
        )
        .expect("the control-flow graph must compile");
        let entry = OsrEntry {
            entry_offset: 2,
            bindings: Vec::new(),
            constants: Vec::new(),
            loop_iterations: Vec::new(),
            initial_steps: 0,
        };
        let error = program
            .run_osr(&entry)
            .expect_err("a value defined before the OSR entry must not read as zero");
        assert!(
            matches!(error, JitError::InvalidIr(_)),
            "cross-block value reuse must reject the OSR entry: {error:?}"
        );
        assert_eq!(error.label(), "InvalidIr");
    }

    #[cfg(all(unix, target_arch = "x86_64"))]
    #[test]
    fn edge_aot_live_list_relocation_patches_loaded_root_pointer() {
        let chunk = crate::bytecode::compile_source(
            "set total to 0\n\
             set i to 0\n\
             while i < 10\n\
                 set total to total + i\n\
                 set i to i + 1\n\
             end\n\
             say total\n",
        )
        .expect("source should compile");
        let native = compile_chunk(&chunk).expect("native compile should succeed");
        assert!(!native.machine_code().is_empty());
        let live_relocations: Vec<AotRelocation> = native
            .aot_relocations()
            .iter()
            .copied()
            .filter(|relocation| matches!(relocation.kind, AotRelocationKind::LiveList(_)))
            .collect();
        assert!(
            !live_relocations.is_empty(),
            "a loop header must record a live-list relocation"
        );
        let loaded = load_aot_chunk(&chunk, native.machine_code(), native.aot_relocations())
            .expect("AOT load should succeed");
        for relocation in live_relocations {
            let AotRelocationKind::LiveList(block) = relocation.kind else {
                unreachable!("filtered to live-list relocations");
            };
            let live = loaded.recycle_live[block as usize]
                .as_deref()
                .expect("loop block must have a liveness root list");
            let offset = relocation.offset as usize;
            let patched = i64::from_le_bytes(
                loaded.machine_code()[offset..offset + 8]
                    .try_into()
                    .expect("eight-byte relocation immediate"),
            );
            assert_eq!(
                patched,
                live.as_ptr() as usize as i64,
                "LiveList relocation for block {block} must point at this process's root list"
            );
        }
        let output = loaded.run(&[]).expect("loaded AOT program should run");
        assert_eq!(output.output, vec!["45".to_string()]);
    }

    #[cfg(all(unix, target_arch = "x86_64"))]
    #[test]
    fn edge_aot_live_list_relocation_recycles_dynamic_float_slots() {
        let chunk = crate::bytecode::compile_source(
            "set total to 0.5\n\
             set i to 0\n\
             while i < 70000\n\
                 set total to total + 1.25\n\
                 set i to i + 1\n\
             end\n\
             say total\n",
        )
        .expect("source should compile");
        let native = compile_chunk(&chunk).expect("native compile should succeed");
        let loaded = load_aot_chunk(&chunk, native.machine_code(), native.aot_relocations())
            .expect("AOT load should succeed");
        let output = loaded
            .run(&[])
            .expect("AOT float loop past the slot cap must recycle, not fail");
        assert_eq!(output.output, vec!["87500.5".to_string()]);
    }

    #[cfg(all(unix, target_arch = "x86_64"))]
    #[test]
    fn edge_aot_load_rejects_oversized_machine_code_before_relocating() {
        let chunk = crate::bytecode::compile_source("say 1\n").expect("source should compile");
        let code = vec![0x90u8; MAX_NATIVE_CODE_BYTES + 1];
        let relocations = [AotRelocation {
            offset: u32::MAX,
            kind: AotRelocationKind::Trampoline(AotSymbol::Say),
        }];
        let error = match load_aot_chunk(&chunk, &code, &relocations) {
            Ok(_) => panic!("oversized AOT machine code must be refused"),
            Err(error) => error,
        };
        assert!(
            matches!(error, JitError::TooLarge(_)),
            "oversized AOT code must return TooLarge before relocation: {error:?}"
        );
        assert!(
            error.message().contains("above limit"),
            "size refusal must state the limit: {error}"
        );
    }
}
