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
    lower_block, lower_block_with_calls_with_stack_layout, lower_block_with_stack_layout,
    verify_function, BlockId, IrBlock, IrFunction, IrOp, IrTerminator, LowerError, ValueId,
};
use crate::bytecode::opcode::Opcode;
use crate::error::{Error, Result as RedblueResult, Span};
use crate::parser::{BinaryOp, UnaryOp};
use crate::runtime;
use crate::value::{Value, ValueKind};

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
/// Mask selecting the low-bit tag class of a runtime value.
const TAG_FLOAT_MASK: i64 = 7;
/// Largest number of unboxed float slots a native program may reserve.
const MAX_NATIVE_FLOATS: usize = MAX_NATIVE_BOXES;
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
    pub const fn native_supported() -> bool {
        cfg!(all(any(unix, windows), target_arch = "x86_64"))
    }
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
    #[cfg(all(any(unix, windows), target_arch = "x86_64"))]
    pub(crate) executable: Option<ExecutableMemory>,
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
                    *flag = true;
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
                #[cfg(all(any(unix, windows), target_arch = "x86_64"))]
                {
                    native::execute(self, state, values, entry_block)
                }
                #[cfg(not(all(any(unix, windows), target_arch = "x86_64")))]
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
                    | IrOp::Load(_)
                    | IrOp::DefFunction { .. }
                    | IrOp::DropBinding(_)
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
                if let Some(layout) = stack_layout.get(instruction.offset as usize) {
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
                let layout = stack_layout.get(request.offset as usize).ok_or_else(|| {
                    JitError::InvalidIr(format!(
                        "deopt offset {} is outside the recorded stack layout",
                        request.offset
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
                    offset: request.offset,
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
    inline_direct_calls(&mut function, &chunk.main, &chunk.constants)?;
    verify_function(&function)?;
    let spans: Vec<Span> = chunk
        .main
        .code
        .iter()
        .map(|instruction| Span::new(instruction.line as usize, 1))
        .collect();
    let loop_sites = crate::bytecode::format::loop_sites(&chunk.main);
    compile_internal(
        &function,
        &chunk.constants,
        backend,
        Some(spans),
        Some(&chunk.main.code),
        Some(&loop_sites),
        Some(stack_layout),
    )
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
) -> std::result::Result<(), JitError> {
    let mut next_value = function.value_count;
    for block_index in 0..function.blocks.len() {
        let old = std::mem::take(&mut function.blocks[block_index].instructions);
        let mut replacement = Vec::with_capacity(old.len());
        for instruction in old {
            let call_offset = instruction.offset;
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
            let callee = lower_block(callee_block, constants).map_err(|_| {
                JitError::UnsupportedOperation(format!(
                    "'{callee_name}' at offset {call_offset} is not a pure inlineable function"
                ))
            })?;
            let inlined = inline_callee_body(
                callee_block,
                &callee,
                &args,
                call_offset,
                call_result,
                constants,
                &mut next_value,
            )
            .ok_or_else(|| {
                JitError::UnsupportedOperation(format!(
                    "'{callee_name}' at offset {call_offset} is not a pure inlineable function"
                ))
            })?;
            replacement.extend(inlined);
        }
        function.blocks[block_index].instructions = replacement;
    }
    function.value_count = next_value;
    prune_function_declarations(function, constants)?;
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
            if name_referenced_outside(function, constants, name, (block_index, store_index)) {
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
        | IrOp::Load(_)
        | IrOp::DefFunction { .. }
        | IrOp::DropBinding(_)
        | IrOp::StoreLoopVariable(_) => Vec::new(),
        IrOp::Copy(value)
        | IrOp::Store { value, .. }
        | IrOp::DeclareConst { value, .. }
        | IrOp::Pop(value)
        | IrOp::Say(value)
        | IrOp::Print(value)
        | IrOp::Unary { operand: value, .. } => vec![*value],
        IrOp::Binary { left, right, .. } => vec![*left, *right],
        IrOp::Call { args, .. } | IrOp::LoopSetup { operands: args, .. } => args.clone(),
    }
}

fn value_used_outside(
    function: &IrFunction,
    value: ValueId,
    skip: (usize, usize),
) -> bool {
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
                IrOp::Load(constant)
                | IrOp::Store { name: constant, .. }
                | IrOp::DeclareConst { name: constant, .. }
                | IrOp::DropBinding(constant)
                | IrOp::StoreLoopVariable(constant)
                | IrOp::Call { name: constant, .. } => matches_name(*constant),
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

fn inline_callee_body(
    callee_block: &crate::bytecode::format::Block,
    callee: &IrFunction,
    args: &[ValueId],
    call_offset: u32,
    call_result: Option<ValueId>,
    constants: &[Constant],
    next_value: &mut u32,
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
    let mut out = Vec::new();
    let result_for = |original: ValueId, next_value: &mut u32| -> Option<ValueId> {
        if original == returned {
            match call_result {
                Some(result) => Some(result),
                None => {
                    let fresh = *next_value;
                    *next_value += 1;
                    Some(fresh)
                }
            }
        } else {
            let fresh = *next_value;
            *next_value += 1;
            Some(fresh)
        }
    };
    for instruction in &block.instructions {
        let original = instruction.result;
        match &instruction.op {
            IrOp::Nop => {}
            IrOp::DropBinding(name) => {
                // Releasing a parameter binding has no effect on a pure inline.
                param_index(*name)?;
            }
            IrOp::Load(name) => {
                let index = param_index(*name)?;
                let argument = *args.get(index)?;
                let result = original?;
                map.insert(result, argument);
            }
            IrOp::Const(index) => {
                let result = original?;
                let mapped = result_for(result, next_value)?;
                out.push(crate::bytecode::ir::IrInstruction {
                    offset: call_offset,
                    result: Some(mapped),
                    op: IrOp::Const(*index),
                });
                map.insert(result, mapped);
            }
            IrOp::Binary { opcode, left, right } => {
                let result = original?;
                let left = *map.get(left)?;
                let right = *map.get(right)?;
                let mapped = result_for(result, next_value)?;
                out.push(crate::bytecode::ir::IrInstruction {
                    offset: call_offset,
                    result: Some(mapped),
                    op: IrOp::Binary {
                        opcode: *opcode,
                        left,
                        right,
                    },
                });
                map.insert(result, mapped);
            }
            IrOp::Unary { opcode, operand } => {
                let result = original?;
                let operand = *map.get(operand)?;
                let mapped = result_for(result, next_value)?;
                out.push(crate::bytecode::ir::IrInstruction {
                    offset: call_offset,
                    result: Some(mapped),
                    op: IrOp::Unary {
                        opcode: *opcode,
                        operand,
                    },
                });
                map.insert(result, mapped);
            }
            IrOp::Pop(_) => {}
            _ => return None,
        }
    }
    let mapped_return = *map.get(&returned)?;
    if let Some(expected) = call_result {
        if mapped_return != expected {
            out.push(crate::bytecode::ir::IrInstruction {
                offset: call_offset,
                result: Some(expected),
                op: IrOp::Copy(mapped_return),
            });
        }
    }
    Some(out)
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
    let (function, stack_layout) = lower_block_with_stack_layout(block, constants)?;
    let spans: Vec<Span> = block
        .code
        .iter()
        .map(|instruction| Span::new(instruction.line as usize, 1))
        .collect();
    let loop_sites = crate::bytecode::format::loop_sites(block);
    compile_internal(
        &function,
        constants,
        backend,
        Some(spans),
        Some(&block.code),
        Some(&loop_sites),
        Some(stack_layout),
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
pub fn compile_function_with_backend(
    function: &IrFunction,
    constants: &[Constant],
    backend: BackendKind,
) -> std::result::Result<NativeProgram, JitError> {
    compile_internal(function, constants, backend, None, None, None, None)
}

fn compile_internal(
    function: &IrFunction,
    constants: &[Constant],
    backend: BackendKind,
    spans: Option<Vec<Span>>,
    source: Option<&[Instruction]>,
    source_sites: Option<&[LoopSite]>,
    stack_layout: Option<Vec<Vec<ValueId>>>,
) -> std::result::Result<NativeProgram, JitError> {
    let prepared = prepare(function, constants, source, source_sites)?;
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
            #[cfg(all(any(unix, windows), target_arch = "x86_64"))]
            executable: None,
        }),
        BackendKind::X86_64Native => {
            #[cfg(all(any(unix, windows), target_arch = "x86_64"))]
            {
                let (machine_code, executable) = native::compile(function, constants, &prepared)?;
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
                    executable: Some(executable),
                })
            }
            #[cfg(not(all(any(unix, windows), target_arch = "x86_64")))]
            {
                let _ = prepared;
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

fn prepare(
    function: &IrFunction,
    constants: &[Constant],
    source: Option<&[Instruction]>,
    source_sites: Option<&[LoopSite]>,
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
                IrOp::Nop | IrOp::Pop(_) => {}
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
                }
                IrOp::Load(name) => {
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
                    return Err(JitError::UnsupportedOperation(format!(
                        "direct call at offset {offset} was not inlined into the native function"
                    )));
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
    let statement_offsets: BTreeSet<u32> = match source {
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
    constant_flags: Vec<bool>,
    steps: usize,
    max_steps: usize,
    max_iterations: usize,
    loop_iterations: Vec<usize>,
    loop_kinds: Vec<&'static str>,
    return_offset: Option<u32>,
    spans: Option<Vec<Span>>,
    osr_mode: bool,
    deopt: Option<DeoptRequest>,
}

#[derive(Debug, Clone, Copy)]
struct DeoptRequest {
    offset: u32,
    reason: DeoptReason,
}

impl RuntimeState {
    fn from_program(program: &NativeProgram) -> std::result::Result<Self, JitError> {
        let float_values = vec![0.0f64; MAX_NATIVE_FLOATS];
        let float_data = float_values.as_ptr() as *mut f64;
        let reserved_constants = program.constants.len().min(MAX_NATIVE_FLOATS);
        let mut state = Self {
            error_flag: 0,
            int_fast_path_hits: 0,
            overflow_fallbacks: 0,
            float_fast_path_hits: 0,
            runtime_calls: 0,
            float_data,
            float_count: reserved_constants as i64,
            float_limit: MAX_NATIVE_FLOATS as i64,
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
            constant_flags: vec![false; program.var_names.len()],
            steps: 0,
            max_steps: program.max_steps,
            max_iterations: program.max_iterations,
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
        Ok(state)
    }

    fn declared_constants(&self) -> Vec<String> {
        self.var_names
            .iter()
            .enumerate()
            .filter(|(slot, _)| self.constant_flags.get(*slot).copied().unwrap_or(false))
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
            ValueKind::Number(number) => {
                let number = *number;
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

    /// Reserves the next monotonic unboxed `f64` slot and returns its tag.
    ///
    /// Slots are never reused within one run: a value stored in several
    /// variables (or across loop iterations) keeps its own immutable slot just
    /// as a boxed value would. The monotonic table is bounded by
    /// [`MAX_NATIVE_FLOATS`] and reports the same limit failure as heap boxes.
    fn allocate_float(&mut self, number: f64, span: Span) -> i64 {
        let index = self.float_count;
        let limit = self.float_limit;
        if index < 0
            || index >= limit
            || index as usize >= self.float_values.len()
        {
            self.set_error(Error::Limit(
                format!("Native boxed-value limit of {MAX_NATIVE_BOXES} reached"),
                span,
            ));
            return TAG_NOTHING;
        }
        self.float_values[index as usize] = number;
        self.float_count = index + 1;
        (index << 3) | TAG_FLOAT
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
    let slot = slot as usize;
    if slot >= state.var_values.len() || slot >= state.var_names.len() {
        state.runtime_error(span, format!("invalid variable slot {slot}"));
        return 0;
    }
    let name = state.var_names[slot].clone();
    if declare {
        if state.constant_flags[slot] {
            state.runtime_error(span, format!("Constant '{name}' is already declared"));
            return 0;
        }
        state.constant_flags[slot] = true;
    } else if state.constant_flags[slot] {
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
        if let (Some(left_number), Some(right_number)) = (
            numeric_tag_f64(state, left),
            numeric_tag_f64(state, right),
        ) {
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
    let function = &program.function;
    let mut current_block: BlockId = entry_block;
    loop {
        let block: &IrBlock = function.blocks.get(current_block as usize).ok_or_else(|| {
            JitError::InvalidIr(format!("execution jumped to missing block {current_block}"))
        })?;
        if let Some(&loop_index) = program.loop_plan.entry_turns.get(&current_block) {
            let span = state.span_for_offset(block.offset);
            loop_turn_runtime(state, loop_index as u32, span);
            if state.error_flag != 0 {
                return Ok(0);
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
                IrOp::Const(index) => {
                    let tag = *state.constants.get(*index as usize).ok_or_else(|| {
                        JitError::InvalidIr(format!("constant {index} is out of range"))
                    })?;
                    if let Some(result) = instruction.result {
                        values[result as usize] = tag;
                    }
                }
                IrOp::Load(name) => {
                    let slot = name_slot(program, *name, instruction.offset)?;
                    let value = state.var_values[slot];
                    if value == TAG_UNBOUND {
                        unknown_var_runtime(state, slot as u32, span);
                        return Ok(0);
                    }
                    if let Some(result) = instruction.result {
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
                IrOp::Call { .. } => {
                    return Err(JitError::UnsupportedOperation(
                        "a direct CALL reached the portable evaluator without inlining"
                            .to_string(),
                    ));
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
                if let Some(resets) = program
                    .loop_plan
                    .resets
                    .get(&(current_block, EdgeKind::Jump))
                {
                    for &loop_index in resets {
                        loop_reset_runtime(state, loop_index as u32);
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
                if branch_true {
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
                if let Some(resets) = program.loop_plan.resets.get(&(current_block, edge_kind)) {
                    for &loop_index in resets {
                        loop_reset_runtime(state, loop_index as u32);
                    }
                }
                let target = if branch_true { *if_true } else { *if_false };
                portable_phi_copies(function, values, current_block, target)?;
                current_block = target;
            }
            IrTerminator::Return(value) => {
                state.return_offset = Some(block.offset);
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

#[cfg(all(any(unix, windows), target_arch = "x86_64"))]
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

    const RAX: u8 = 0;
    const RCX: u8 = 1;
    const RDX: u8 = 2;
    const RBX: u8 = 3;
    #[cfg(windows)]
    const RSP: u8 = 4;
    const RSI: u8 = 6;
    const RDI: u8 = 7;
    const R8: u8 = 8;
    const R9: u8 = 9;
    const R10: u8 = 10;
    const R11: u8 = 11;
    const R13: u8 = 13;
    const R14: u8 = 14;
    const R15: u8 = 15;
    const XMM0: u8 = 0;
    const XMM1: u8 = 1;

    /// First four integer argument registers of the platform C ABI.
    #[cfg(not(windows))]
    const ARG0: u8 = RDI;
    #[cfg(not(windows))]
    const ARG1: u8 = RSI;
    #[cfg(not(windows))]
    const ARG2: u8 = RDX;
    #[cfg(not(windows))]
    const ARG3: u8 = RCX;

    #[cfg(windows)]
    const ARG0: u8 = RCX;
    #[cfg(windows)]
    const ARG1: u8 = RDX;
    #[cfg(windows)]
    const ARG2: u8 = R8;
    #[cfg(windows)]
    const ARG3: u8 = R9;

    pub(crate) struct ExecutableMemory {
        ptr: *mut u8,
        mapped_len: usize,
    }

    #[cfg(not(windows))]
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

    #[cfg(windows)]
    mod winapi {
        use std::ffi::c_void;

        pub const MEM_COMMIT: u32 = 0x1000;
        pub const MEM_RESERVE: u32 = 0x2000;
        pub const MEM_RELEASE: u32 = 0x8000;
        pub const PAGE_READWRITE: u32 = 0x04;
        pub const PAGE_EXECUTE_READ: u32 = 0x20;

        extern "system" {
            pub fn VirtualAlloc(
                address: *mut c_void,
                size: usize,
                allocation_type: u32,
                protect: u32,
            ) -> *mut c_void;
            pub fn VirtualProtect(
                address: *mut c_void,
                size: usize,
                new_protect: u32,
                old_protect: *mut u32,
            ) -> i32;
            pub fn VirtualFree(address: *mut c_void, size: usize, free_type: u32) -> i32;
        }
    }

    #[cfg(windows)]
    impl ExecutableMemory {
        fn new(code: &[u8]) -> std::result::Result<Self, JitError> {
            if code.is_empty() {
                return Err(JitError::Memory(
                    "refusing to map an empty executable page".to_string(),
                ));
            }
            // SAFETY: VirtualAlloc reserves and commits a fresh read/write
            // page range owned by this value and released in Drop.
            let ptr = unsafe {
                winapi::VirtualAlloc(
                    ptr::null_mut(),
                    code.len(),
                    winapi::MEM_COMMIT | winapi::MEM_RESERVE,
                    winapi::PAGE_READWRITE,
                )
            };
            if ptr.is_null() {
                return Err(JitError::Memory(
                    "VirtualAlloc failed for the native code page".to_string(),
                ));
            }
            // SAFETY: `ptr` is a fresh mapping of at least `code.len()` bytes,
            // and `code` is a live immutable slice.
            unsafe {
                ptr::copy_nonoverlapping(code.as_ptr(), ptr as *mut u8, code.len());
            }
            let mut old_protect = 0u32;
            // W^X: remove write permission after copying the emitted bytes.
            let protected = unsafe {
                winapi::VirtualProtect(
                    ptr,
                    code.len(),
                    winapi::PAGE_EXECUTE_READ,
                    &mut old_protect,
                )
            };
            if protected == 0 {
                unsafe {
                    winapi::VirtualFree(ptr, 0, winapi::MEM_RELEASE);
                }
                return Err(JitError::Memory(
                    "VirtualProtect failed making the native code page executable".to_string(),
                ));
            }
            Ok(Self {
                ptr: ptr as *mut u8,
                mapped_len: code.len(),
            })
        }

        fn function(&self) -> JitFn {
            // SAFETY: the page holds the emitted function for this ABI; it is
            // read/execute-only and outlives the returned function pointer
            // because `NativeProgram` owns this mapping.
            unsafe { std::mem::transmute::<*mut u8, JitFn>(self.ptr) }
        }
    }

    #[cfg(not(windows))]
    impl Drop for ExecutableMemory {
        fn drop(&mut self) {
            if !self.ptr.is_null() && self.mapped_len > 0 {
                unsafe {
                    libc::munmap(self.ptr as *mut c_void, self.mapped_len);
                }
            }
        }
    }

    #[cfg(windows)]
    impl Drop for ExecutableMemory {
        fn drop(&mut self) {
            if !self.ptr.is_null() && self.mapped_len > 0 {
                unsafe {
                    winapi::VirtualFree(self.ptr as *mut c_void, 0, winapi::MEM_RELEASE);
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
        overflow: Option<usize>,
    }

    impl Emitter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                labels: Vec::new(),
                patches: Vec::new(),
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
            self.push_i32(displacement);
        }

        fn mov_mr(&mut self, base: u8, displacement: i32, reg: u8) {
            self.push(Self::rex_w(reg, base));
            self.push(0x89);
            self.push(0x80 | ((reg & 7) << 3) | (base & 7));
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
            let rex = 0x40
                | if reg_field >= 8 { 0x04 } else { 0 }
                | if rm_field >= 8 { 0x01 } else { 0 };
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

        fn call_abs(&mut self, address: usize) {
            self.mov_ri(R11, address as i64);
            self.call_r11();
        }

        #[cfg(windows)]
        fn mov_rm_rsp(&mut self, reg: u8, displacement: i32) {
            self.push(Self::rex_w(reg, RSP));
            self.push(0x8B);
            self.push(0x80 | ((reg & 7) << 3) | 0x04);
            self.push(0x24);
            self.push_i32(displacement);
        }

        #[cfg(windows)]
        fn mov_mr_rsp(&mut self, displacement: i32, reg: u8) {
            self.push(Self::rex_w(reg, RSP));
            self.push(0x89);
            self.push(0x80 | ((reg & 7) << 3) | 0x04);
            self.push(0x24);
            self.push_i32(displacement);
        }

        #[cfg(windows)]
        fn sub_rsp_imm8(&mut self, immediate: u8) {
            self.push(0x48);
            self.push(0x83);
            self.push(0xEC);
            self.push(immediate);
        }

        #[cfg(windows)]
        fn add_rsp_imm8(&mut self, immediate: u8) {
            self.push(0x48);
            self.push(0x83);
            self.push(0xC4);
            self.push(immediate);
        }

        /// Places an immediate in ABI argument slot `index` (0-4).
        fn mov_arg_ri(&mut self, index: u8, immediate: i64) {
            match index {
                0 => self.mov_ri(ARG0, immediate),
                1 => self.mov_ri(ARG1, immediate),
                2 => self.mov_ri(ARG2, immediate),
                3 => self.mov_ri(ARG3, immediate),
                4 => {
                    #[cfg(not(windows))]
                    self.mov_ri(R8, immediate);
                    #[cfg(windows)]
                    {
                        self.mov_ri(R10, immediate);
                        self.mov_mr_rsp(32, R10);
                    }
                }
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
                4 => {
                    #[cfg(not(windows))]
                    self.mov_rr(R8, source);
                    #[cfg(windows)]
                    {
                        self.mov_rr(R10, source);
                        self.mov_mr_rsp(32, R10);
                    }
                }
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
                4 => {
                    #[cfg(not(windows))]
                    self.mov_rm(base, displacement, R8);
                    #[cfg(windows)]
                    {
                        self.mov_rm(base, displacement, R10);
                        self.mov_mr_rsp(32, R10);
                    }
                }
                _ => unreachable!(),
            }
        }

        fn finish(mut self) -> std::result::Result<Vec<u8>, JitError> {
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
            Ok(self.bytes)
        }
    }

    pub(crate) fn compile(
        function: &IrFunction,
        constants: &[Constant],
        prepared: &Prepared,
    ) -> std::result::Result<(Vec<u8>, ExecutableMemory), JitError> {
        let mut emitter = Emitter::new();
        let block_labels: Vec<usize> = (0..function.blocks.len())
            .map(|_| emitter.new_label())
            .collect();
        let error_label = emitter.new_label();
        let epilogue_label = emitter.new_label();

        // Prologue: preserve callee-saved registers and bind the ABI pointers:
        // rbx=values, r13=vars, r14=constants, r15=RuntimeState.
        #[cfg(not(windows))]
        {
            emitter.push(0x55); // push rbp
            emitter.push(0x53); // push rbx
            emitter.push_slice(&[0x41, 0x55]); // push r13
            emitter.push_slice(&[0x41, 0x56]); // push r14
            emitter.push_slice(&[0x41, 0x57]); // push r15
            emitter.mov_rr(RBX, RDI);
            emitter.mov_rr(R13, RSI);
            emitter.mov_rr(R14, RDX);
            emitter.mov_rr(R15, RCX);
            emitter.mov_rr(RAX, R8);
        }
        #[cfg(windows)]
        {
            // Win64 passes values/vars/constants/state in rcx, rdx, r8, r9 and
            // the fifth argument on the stack at [rsp+40] on entry. rdi/rsi
            // are callee-saved on Windows and are saved because generated code
            // uses them as scratch registers.
            emitter.mov_rm_rsp(RAX, 40);
            emitter.push(0x55); // push rbp
            emitter.push(0x53); // push rbx
            emitter.push(0x56); // push rsi
            emitter.push(0x57); // push rdi
            emitter.push_slice(&[0x41, 0x55]); // push r13
            emitter.push_slice(&[0x41, 0x56]); // push r14
            emitter.push_slice(&[0x41, 0x57]); // push r15
            emitter.sub_rsp_imm8(32); // reserve Win64 shadow space
            emitter.mov_rr(RBX, RCX);
            emitter.mov_rr(R13, RDX);
            emitter.mov_rr(R14, R8);
            emitter.mov_rr(R15, R9);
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
            if let Some(&loop_index) = prepared.loop_plan.entry_turns.get(&block.id) {
                emitter.mov_arg_ri(0, loop_index as i64);
                emitter.mov_arg_ri(1, block.offset as i64);
                emitter.mov_arg_rr(2, R15);
                emitter.call_abs(rt_loop_turn as *const () as usize);
                emit_error_check(&mut emitter, &error_label);
            }
            for instruction in &block.instructions {
                emit_instruction(&mut emitter, constants, prepared, instruction, &error_label)?;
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
                    emitter.mov_arg_rm(0, RBX, (*condition as i32) * 8);
                    emitter.mov_arg_ri(1, block.offset as i64);
                    emitter.mov_arg_rr(2, R15);
                    emitter.call_abs(rt_truthy as *const () as usize);
                    emit_error_check(&mut emitter, &error_label);
                    emitter.test_eax_eax();
                    let false_edge = emitter.new_label();
                    emitter.jcc_label(0x84, false_edge); // jz
                    if let Some(&loop_index) = prepared.loop_plan.true_turns.get(&block.id) {
                        emitter.mov_arg_ri(0, loop_index as i64);
                        emitter.mov_arg_ri(1, block.offset as i64);
                        emitter.mov_arg_rr(2, R15);
                        emitter.call_abs(rt_loop_turn as *const () as usize);
                        emit_error_check(&mut emitter, &error_label);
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
        #[cfg(windows)]
        emitter.add_rsp_imm8(32);
        emitter.push_slice(&[0x41, 0x5F]); // pop r15
        emitter.push_slice(&[0x41, 0x5E]); // pop r14
        emitter.push_slice(&[0x41, 0x5D]); // pop r13
        #[cfg(windows)]
        {
            emitter.push(0x5F); // pop rdi
            emitter.push(0x5E); // pop rsi
        }
        emitter.push(0x5B); // pop rbx
        emitter.push(0x5D); // pop rbp
        emitter.push(0xC3); // ret

        let code = emitter.finish()?;
        if code.len() > MAX_NATIVE_CODE_BYTES {
            return Err(JitError::TooLarge(format!(
                "emitted {} bytes of native code, above limit {MAX_NATIVE_CODE_BYTES}",
                code.len()
            )));
        }
        let executable = ExecutableMemory::new(&code)?;
        Ok((code, executable))
    }

    fn emit_loop_resets(emitter: &mut Emitter, resets: Option<&Vec<usize>>) {
        let Some(indices) = resets else {
            return;
        };
        for &loop_index in indices {
            emitter.mov_arg_ri(0, loop_index as i64);
            emitter.mov_arg_rr(1, R15);
            emitter.call_abs(rt_loop_reset as *const () as usize);
        }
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
        constants: &[Constant],
        prepared: &Prepared,
        instruction: &crate::bytecode::ir::IrInstruction,
        error_label: &usize,
    ) -> std::result::Result<(), JitError> {
        let offset = instruction.offset;
        if prepared.charge_every_instruction || prepared.statement_offsets.contains(&offset) {
            emitter.mov_arg_ri(0, offset as i64);
            emitter.mov_arg_rr(1, R15);
            emitter.call_abs(rt_step as *const () as usize);
            emit_error_check(emitter, error_label);
        }
        match &instruction.op {
            IrOp::Nop | IrOp::Pop(_) => {}
            IrOp::Const(index) => {
                emitter.mov_rm(R14, (*index as i32) * 8, RAX);
                store_result(emitter, instruction.result);
            }
            IrOp::Load(name) => {
                let slot = name_slot_of(constants, prepared, *name, offset)?;
                let ok = emitter.new_label();
                emitter.mov_rm(R13, (slot as i32) * 8, RAX);
                emitter.cmp_ri32(RAX, TAG_UNBOUND as i32);
                emitter.jcc_label(0x85, ok); // jne
                emitter.mov_arg_ri(0, slot as i64);
                emitter.mov_arg_ri(1, offset as i64);
                emitter.mov_arg_rr(2, R15);
                emitter.call_abs(rt_unknown_var as *const () as usize);
                emitter.jmp_label(*error_label);
                emitter.bind(ok);
                store_result(emitter, instruction.result);
            }
            IrOp::Store { name, value } => {
                let slot = name_slot_of(constants, prepared, *name, offset)?;
                emitter.mov_arg_rm(0, RBX, (*value as i32) * 8);
                emitter.mov_arg_ri(1, slot as i64);
                emitter.mov_arg_ri(2, 0);
                emitter.mov_arg_ri(3, offset as i64);
                emitter.mov_arg_rr(4, R15);
                emitter.call_abs(rt_store as *const () as usize);
                emit_error_check(emitter, error_label);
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
                    emitter.mov_rm(R15, OFF_FLOAT_COUNT, RDX);
                    emitter.mov_rm(R15, OFF_FLOAT_LIMIT, RSI);
                    emitter.cmp_rr(RDX, RSI);
                    emitter.jcc_label(0x8D, runtime_fallback); // jge cap
                    emitter.mov_rm(R15, OFF_FLOAT_DATA, R10);
                    emitter.mov_rr(RSI, RDX);
                    emitter.shl_ri(RSI, 3);
                    emitter.add_rr(R10, RSI);
                    emitter.movsd_mem_xmm(R10, 0, XMM0);
                    emitter.add_mem_imm8(R15, OFF_FLOAT_COUNT, 1);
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
            IrOp::Call { .. } => {
                return Err(JitError::UnsupportedOperation(
                    "a direct CALL reached native emission without inlining".to_string(),
                ));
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

#[cfg(all(any(unix, windows), target_arch = "x86_64"))]
use native::ExecutableMemory;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::ir::IrInstruction;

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
            None,
            None,
            None,
            Some(stack_layout),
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
}
