//! Direct WebAssembly emitter for Redblue bytecode.
//!
//! This lowers a compiled [`Chunk`] straight to a core WebAssembly 1.0 (MVP)
//! binary module without a Rust toolchain, `wasm-bindgen`, or an intermediate
//! WAT file. The emitted module uses canonical LEB128 section encoding, a
//! linear-memory bump allocator for boxed runtime values and text buffers, wasm
//! locals for the statically resolved operand stack, structured `loop` control
//! flow for the bytecode dispatcher, and imported host I/O stubs.
//!
//! Two build targets are supported:
//!
//! - [`WasmTarget::UnknownUnknown`] (`wasm32-unknown-unknown`) imports
//!   `env.print(ptr, len) -> i32` (zero on success), `env.exit(code)`, and
//!   `env.error(ptr, len) -> i32` for failure diagnostics.
//! - [`WasmTarget::Wasip1`] (`wasm32-wasip1`) imports the WASI preview 1
//!   `wasi_snapshot_preview1.fd_write` and `wasi_snapshot_preview1.proc_exit`,
//!   writes failure diagnostics to fd 2, and exports `_start` for a WASI
//!   command runtime.
//!
//! `wasm32-wasip2` names the Component Model WASI preview 2 target, which this
//! MVP core-module emitter does not produce; it is refused by `rb build` and
//! tracked in the out-of-scope findings ledger rather than mislabelling a
//! preview 1 module.
//!
//! The supported language subset is the scalar bytecode core: numbers, text,
//! booleans and `nothing`; variables and parameters; arithmetic, comparison and
//! logical operations; direct calls including recursion; `if`, `while`,
//! `repeat`, range loops, `break` and `skip`; string literals, interpolation
//! and concatenation; `say`/`print`; `sys.exit`; and function returns.
//! Operations whose semantics need the full dynamic runtime (lists, records,
//! objects, modules, exceptions, patterns, method calls and standard-library
//! builtins) are refused at compile time with a diagnostic naming the opcode.
//! Runtime failures write a short diagnostic to stderr (`env.error` or WASI
//! `fd_write` on fd 2) before exiting with status 1.
//!
//! Runtime values are 16-byte boxes in linear memory: tag `0` is `nothing`,
//! tag `1` is a number with its `f64` bits at offset `8`, tag `2` is text with
//! a pointer at offset `4` and byte length at offset `8`, tag `3` is a boolean
//! with payload at offset `4`, and tag `4` is the internal unbound sentinel.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;

use crate::bytecode::format::{
    loop_sites, Block, BlockKind, Chunk, Constant, Instruction, LoopSite,
};
use crate::bytecode::opcode::Opcode;

/// Which WebAssembly target a module is emitted for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmTarget {
    /// `wasm32-unknown-unknown`, with `env` host I/O imports.
    UnknownUnknown,
    /// `wasm32-wasip1`, with WASI preview 1 CLI imports and `_start`.
    Wasip1,
}

impl WasmTarget {
    /// Canonical target triple.
    pub fn triple(self) -> &'static str {
        match self {
            WasmTarget::UnknownUnknown => "wasm32-unknown-unknown",
            WasmTarget::Wasip1 => "wasm32-wasip1",
        }
    }

    /// Parses the canonical target triple (case-insensitively).
    pub fn from_triple(triple: &str) -> Option<WasmTarget> {
        match triple.to_ascii_lowercase().as_str() {
            "wasm32-unknown-unknown" => Some(WasmTarget::UnknownUnknown),
            "wasm32-wasip1" => Some(WasmTarget::Wasip1),
            _ => None,
        }
    }

    /// Number of host imports placed before the helper functions.
    fn import_count(self) -> u32 {
        self.imports().len() as u32
    }
}

/// A compile-time refusal from the WebAssembly emitter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmEmitError(String);

impl WasmEmitError {
    fn new(message: impl Into<String>) -> Self {
        WasmEmitError(message.into())
    }

    /// The diagnostic text.
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WasmEmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WasmEmitError {}

type EmitResult<T> = Result<T, WasmEmitError>;
type HelperBody = (Vec<(u32, u8)>, Vec<u8>);

const MAGIC: [u8; 4] = *b"\0asm";
const VERSION: [u8; 4] = [1, 0, 0, 0];
const I32: u8 = 0x7f;
const I64: u8 = 0x7e;
const F64: u8 = 0x7c;

/// Static address of the internal unbound sentinel box.
const UNBOUND_BOX: u32 = 16;
/// Static address of the boxed `nothing` value.
const NOTHING_BOX: u32 = 0;
/// Static scratch for the WASI `iovec` and `nwritten` slot, shared by the
/// failure-diagnostic (fd 2) and print (fd 1) paths. The module is
/// single-threaded and neither `fd_write` nor the failure exit re-enters it, so
/// a single static scratch area keeps printing and diagnostics heap-free.
const ERROR_IOVEC: u32 = 32;
/// Static scratch address of the `nwritten` word in [`ERROR_IOVEC`].
const ERROR_NWRITTEN: u32 = ERROR_IOVEC + 8;
/// Global slot holding the active Redblue call depth.
const CALL_DEPTH_GLOBAL: u32 = 1;
/// Global slot holding the number of bytes printed so far.
const OUTPUT_BYTES_GLOBAL: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImportKind {
    Print,
    Exit,
    Error,
    FdWrite,
    ProcExit,
}

struct ImportSpec {
    kind: ImportKind,
    module: &'static str,
    name: &'static str,
    params: &'static [u8],
    results: &'static [u8],
}

const UNKNOWN_UNKNOWN_IMPORTS: &[ImportSpec] = &[
    ImportSpec {
        kind: ImportKind::Print,
        module: "env",
        name: "print",
        params: &[I32, I32],
        results: &[I32],
    },
    ImportSpec {
        kind: ImportKind::Exit,
        module: "env",
        name: "exit",
        params: &[I32],
        results: &[],
    },
    ImportSpec {
        kind: ImportKind::Error,
        module: "env",
        name: "error",
        params: &[I32, I32],
        results: &[I32],
    },
];

const WASIP1_IMPORTS: &[ImportSpec] = &[
    ImportSpec {
        kind: ImportKind::FdWrite,
        module: "wasi_snapshot_preview1",
        name: "fd_write",
        params: &[I32, I32, I32, I32],
        results: &[I32],
    },
    ImportSpec {
        kind: ImportKind::ProcExit,
        module: "wasi_snapshot_preview1",
        name: "proc_exit",
        params: &[I32],
        results: &[],
    },
];

impl WasmTarget {
    fn imports(self) -> &'static [ImportSpec] {
        match self {
            WasmTarget::UnknownUnknown => UNKNOWN_UNKNOWN_IMPORTS,
            WasmTarget::Wasip1 => WASIP1_IMPORTS,
        }
    }

    fn import_index(self, kind: ImportKind) -> EmitResult<u32> {
        self.imports()
            .iter()
            .position(|spec| spec.kind == kind)
            .map(|index| index as u32)
            .ok_or_else(|| {
                WasmEmitError::new(format!(
                    "internal wasm emitter error: target '{}' has no {kind:?} import",
                    self.triple()
                ))
            })
    }
}

fn align8(value: usize) -> usize {
    (value + 7) & !7
}

fn write_uleb(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn write_sleb_i32(out: &mut Vec<u8>, mut value: i32) {
    loop {
        let byte = (value as u8) & 0x7f;
        value >>= 7;
        let sign = byte & 0x40 != 0;
        let done = (value == 0 && !sign) || (value == -1 && sign);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

fn write_sleb_i64(out: &mut Vec<u8>, mut value: i64) {
    loop {
        let byte = (value as u8) & 0x7f;
        value >>= 7;
        let sign = byte & 0x40 != 0;
        let done = (value == 0 && !sign) || (value == -1 && sign);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

fn write_name(out: &mut Vec<u8>, name: &str) {
    write_uleb(out, name.len() as u64);
    out.extend_from_slice(name.as_bytes());
}

fn section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    write_uleb(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

struct Code {
    bytes: Vec<u8>,
}

impl Code {
    fn new() -> Self {
        Code { bytes: Vec::new() }
    }

    fn op(&mut self, opcode: u8) -> &mut Self {
        self.bytes.push(opcode);
        self
    }

    fn u32(&mut self, value: u32) -> &mut Self {
        write_uleb(&mut self.bytes, value as u64);
        self
    }

    fn i32_const(&mut self, value: i32) -> &mut Self {
        self.bytes.push(0x41);
        write_sleb_i32(&mut self.bytes, value);
        self
    }

    fn i64_const(&mut self, value: i64) -> &mut Self {
        self.bytes.push(0x42);
        write_sleb_i64(&mut self.bytes, value);
        self
    }

    fn f64_const(&mut self, value: f64) -> &mut Self {
        self.bytes.push(0x44);
        self.bytes.extend_from_slice(&value.to_le_bytes());
        self
    }

    fn local_get(&mut self, index: u32) -> &mut Self {
        self.bytes.push(0x20);
        self.u32(index)
    }

    fn local_set(&mut self, index: u32) -> &mut Self {
        self.bytes.push(0x21);
        self.u32(index)
    }

    fn global_get(&mut self, index: u32) -> &mut Self {
        self.bytes.push(0x23);
        self.u32(index)
    }

    fn global_set(&mut self, index: u32) -> &mut Self {
        self.bytes.push(0x24);
        self.u32(index)
    }

    fn call(&mut self, index: u32) -> &mut Self {
        self.bytes.push(0x10);
        self.u32(index)
    }

    fn memarg(&mut self, opcode: u8, align: u32, offset: u32) -> &mut Self {
        self.bytes.push(opcode);
        self.u32(align);
        self.u32(offset)
    }

    fn i32_load(&mut self, offset: u32) -> &mut Self {
        self.memarg(0x28, 2, offset)
    }

    fn f64_load(&mut self, offset: u32) -> &mut Self {
        self.memarg(0x2b, 3, offset)
    }

    fn i32_load8_u(&mut self, offset: u32) -> &mut Self {
        self.memarg(0x2d, 0, offset)
    }

    fn i32_store(&mut self, offset: u32) -> &mut Self {
        self.memarg(0x36, 2, offset)
    }

    fn f64_store(&mut self, offset: u32) -> &mut Self {
        self.memarg(0x39, 3, offset)
    }

    fn i32_store8(&mut self, offset: u32) -> &mut Self {
        self.memarg(0x3a, 0, offset)
    }

    fn block(&mut self) -> &mut Self {
        self.op(0x02).op(0x40)
    }

    fn loop_(&mut self) -> &mut Self {
        self.op(0x03).op(0x40)
    }

    fn if_(&mut self) -> &mut Self {
        self.op(0x04).op(0x40)
    }

    fn else_(&mut self) -> &mut Self {
        self.op(0x05)
    }

    fn end(&mut self) -> &mut Self {
        self.op(0x0b)
    }

    fn br(&mut self, depth: u32) -> &mut Self {
        self.op(0x0c).u32(depth)
    }

    fn br_if(&mut self, depth: u32) -> &mut Self {
        self.op(0x0d).u32(depth)
    }

    fn ret(&mut self) -> &mut Self {
        self.op(0x0f)
    }

    fn drop_(&mut self) -> &mut Self {
        self.op(0x1a)
    }

    fn unreachable(&mut self) -> &mut Self {
        self.op(0x00)
    }
}

#[derive(Clone, PartialEq, Eq)]
struct FuncSig {
    params: Vec<u8>,
    results: Vec<u8>,
}

struct TypeTable {
    types: Vec<FuncSig>,
}

impl TypeTable {
    fn new() -> Self {
        TypeTable { types: Vec::new() }
    }

    fn intern(&mut self, params: &[u8], results: &[u8]) -> u32 {
        let sig = FuncSig {
            params: params.to_vec(),
            results: results.to_vec(),
        };
        if let Some(index) = self.types.iter().position(|entry| *entry == sig) {
            return index as u32;
        }
        self.types.push(sig);
        (self.types.len() - 1) as u32
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        write_uleb(&mut out, self.types.len() as u64);
        for sig in &self.types {
            out.push(0x60);
            write_uleb(&mut out, sig.params.len() as u64);
            out.extend_from_slice(&sig.params);
            write_uleb(&mut out, sig.results.len() as u64);
            out.extend_from_slice(&sig.results);
        }
        out
    }
}

struct FuncPlan {
    type_idx: u32,
    /// `(count, valtype)` local declarations, excluding parameters.
    locals: Vec<(u32, u8)>,
    body: Vec<u8>,
}

/// Helper ordinal (before the two imports and before user functions).
#[derive(Clone, Copy)]
enum Helper {
    Alloc = 0,
    BoxNumber,
    BoxBool,
    BoxText,
    Truthy,
    ToText,
    ConcatText,
    PrintText,
    SayValue,
    PrintValue,
    RawEqual,
    EqValue,
    NeValue,
    AddValue,
    SubValue,
    MulValue,
    DivValue,
    ModValue,
    LtValue,
    LeValue,
    GtValue,
    GeValue,
    AndValue,
    OrValue,
    NegValue,
    NotValue,
    Fail,
    ExpectNumber,
    InitRepeat,
    RangeHasNext,
    RequireFinite,
    ExitCode,
    EnsureBound,
    WriteU64,
    BigZero,
    BigSetU64,
    BigMulSmall,
    BigAddSmall,
    BigShiftCopy,
    BigCmp,
    BigIsZero,
}

const HELPER_COUNT: u32 = 41;

/// Maximum number of bytes the emitted module's bump allocator may hand out.
///
/// The scalar WebAssembly subset has no garbage collector, so every box and
/// text buffer lives until the instance exits. A fixed ceiling turns a loop
/// such as `set s to s + "x"` into a deterministic, clean non-zero exit through
/// the host exit import instead of an unbounded linear-memory grow that traps
/// with `unreachable` at the wasm32 limit.
pub const MAX_HEAP_BYTES: usize = 32 * 1024 * 1024;

/// Number of 32-bit limbs in each scratch big integer used by the formatter.
const BIG_LIMBS: u32 = 96;
/// Bytes reserved in each scratch big integer (96 limbs * 4 bytes).
const BIG_BYTES: u32 = BIG_LIMBS * 4;
/// Bytes reserved in each scratch decimal digit buffer.
const DIGIT_BYTES: u32 = 384;
/// Scratch offsets, relative to the emitter's `scratch_base`.
const SCRATCH_D: u32 = 0;
const SCRATCH_LEFT: u32 = SCRATCH_D + BIG_BYTES;
const SCRATCH_LOW_R: u32 = SCRATCH_LEFT + BIG_BYTES;
const SCRATCH_UP_R: u32 = SCRATCH_LOW_R + BIG_BYTES;
const SCRATCH_DIGITS: u32 = SCRATCH_UP_R + BIG_BYTES;
const SCRATCH_ROUND: u32 = SCRATCH_DIGITS + DIGIT_BYTES;
/// Total static scratch memory reserved after the data segment and before the
/// bump heap: four big integers plus two 384-byte digit buffers
/// (4 * 384 + 2 * 384 = 2304 bytes).
const SCRATCH_BYTES: u32 = SCRATCH_ROUND + DIGIT_BYTES;

// Locals of `helper_to_text` beyond the original twelve.
const L_BITS: u32 = 13;
const L_K: u32 = 14;
const L_LEAD: u32 = 15;
const L_GEN: u32 = 16;
const L_REM: u32 = 17;
const L_P: u32 = 18;
const L_F: u32 = 19;
const L_PMAX: u32 = 20;
const L_TMP64: u32 = 21;
const L_TMP32: u32 = 22;
const L_IDX: u32 = 23;
const L_CARRY: u32 = 25;
const L_CANDINT: u32 = 26;
const L_FOUND: u32 = 27;
const L_BLOW: u32 = 28;
const L_KLOW: u32 = 29;
const L_BUP: u32 = 30;
const L_KUP: u32 = 31;
const L_MX: u32 = 32;
const L_EX: u32 = 33;
const L_ME: u32 = 34;
const L_EE: u32 = 35;
const L_EMIN: u32 = 36;
const L_PARITY: u32 = 37;
const L_CMP: u32 = 38;
const L_ROUNDUP: u32 = 39;
const L_ANY: u32 = 40;
const L_Q: u32 = 41;
const L_BIT: u32 = 42;
const L_DIGIT: u32 = 43;
const L_SEEN: u32 = 44;

/// Emits code decoding positive finite f64 bits (`bits`) into its exact
/// integer significand (`out_m`) and power-of-two exponent (`out_e`):
/// value = out_m * 2^out_e.
fn emit_decode_bits(c: &mut Code, bits: u32, out_m: u32, out_e: u32, tmp: u32) {
    // mantissa = bits & ((1 << 52) - 1)
    c.local_get(bits)
        .i64_const((1i64 << 52) - 1)
        .op(0x83)
        .local_set(out_m);
    // exponent field = (bits >> 52) & 0x7ff
    c.local_get(bits)
        .i64_const(52)
        .op(0x88)
        .i64_const(0x7ff)
        .op(0x83)
        .op(0xa7)
        .local_set(tmp);
    c.local_get(tmp).op(0x45).if_();
    c.i32_const(-1074).local_set(out_e);
    c.else_();
    c.local_get(out_m)
        .i64_const(1i64 << 52)
        .op(0x84)
        .local_set(out_m);
    c.local_get(tmp).i32_const(1075).op(0x6b).local_set(out_e);
    c.end();
}

fn user_wasm_index(import_count: u32, user_ordinal: usize) -> u32 {
    import_count + HELPER_COUNT + user_ordinal as u32
}

/// Emits a WebAssembly binary module for `chunk`.
pub fn emit(chunk: &Chunk, target: WasmTarget) -> EmitResult<Vec<u8>> {
    let mut emitter = Emitter::plan(chunk, target)?;
    emitter.emit_helpers()?;
    emitter.emit_user_functions()?;
    emitter.emit_entry_points()?;
    Ok(emitter.finish())
}

/// Alias for [`emit`], matching the bytecode module's explicit naming style.
pub fn emit_chunk(chunk: &Chunk, target: WasmTarget) -> EmitResult<Vec<u8>> {
    emit(chunk, target)
}

/// Alias for [`emit`] used by callers that prefer a module-oriented name.
pub fn emit_module(chunk: &Chunk, target: WasmTarget) -> EmitResult<Vec<u8>> {
    emit(chunk, target)
}

fn helper_signature(helper: Helper) -> (&'static [u8], &'static [u8]) {
    use Helper::*;
    match helper {
        Alloc | BoxBool | Truthy | ToText | NegValue | NotValue | ExitCode | EnsureBound => {
            (&[I32], &[I32])
        }
        BoxNumber => (&[F64], &[I32]),
        BoxText => (&[I32, I32], &[I32]),
        ConcatText | RawEqual | EqValue | NeValue | AddValue | SubValue | MulValue | DivValue
        | ModValue | LtValue | LeValue | GtValue | GeValue | AndValue | OrValue => {
            (&[I32, I32], &[I32])
        }
        PrintText => (&[I32, I32], &[]),
        SayValue | PrintValue => (&[I32], &[]),
        Fail => (&[I32, I32], &[]),
        ExpectNumber => (&[I32], &[F64]),
        InitRepeat => (&[I32], &[I64]),
        RangeHasNext => (&[F64, F64, F64], &[I32]),
        RequireFinite => (&[F64], &[]),
        WriteU64 => (&[I64, I32], &[I32]),
        BigZero => (&[I32], &[]),
        BigSetU64 => (&[I32, I64], &[]),
        BigMulSmall => (&[I32, I32], &[]),
        BigAddSmall => (&[I32, I32], &[]),
        BigShiftCopy => (&[I32, I32, I32], &[]),
        BigCmp => (&[I32, I32], &[I32]),
        BigIsZero => (&[I32], &[I32]),
    }
}

fn helper_from_ordinal(ordinal: u32) -> Helper {
    use Helper::*;
    match ordinal {
        0 => Alloc,
        1 => BoxNumber,
        2 => BoxBool,
        3 => BoxText,
        4 => Truthy,
        5 => ToText,
        6 => ConcatText,
        7 => PrintText,
        8 => SayValue,
        9 => PrintValue,
        10 => RawEqual,
        11 => EqValue,
        12 => NeValue,
        13 => AddValue,
        14 => SubValue,
        15 => MulValue,
        16 => DivValue,
        17 => ModValue,
        18 => LtValue,
        19 => LeValue,
        20 => GtValue,
        21 => GeValue,
        22 => AndValue,
        23 => OrValue,
        24 => NegValue,
        25 => NotValue,
        26 => Fail,
        27 => ExpectNumber,
        28 => InitRepeat,
        29 => RangeHasNext,
        30 => RequireFinite,
        31 => ExitCode,
        32 => EnsureBound,
        33 => WriteU64,
        34 => BigZero,
        35 => BigSetU64,
        36 => BigMulSmall,
        37 => BigAddSmall,
        38 => BigShiftCopy,
        39 => BigCmp,
        _ => BigIsZero,
    }
}

struct Emitter {
    target: WasmTarget,
    import_count: u32,
    chunk: Chunk,
    types: TypeTable,
    import_types: Vec<u32>,
    funcs: Vec<FuncPlan>,
    /// Initial i32 values of every wasm global, in declaration order.
    globals: Vec<u32>,
    heap_global: u32,
    /// Address one byte past the largest heap end the bump allocator allows.
    /// This is the initial heap start plus [`MAX_HEAP_BYTES`], so the ceiling
    /// counts bytes handed out rather than the absolute linear-memory address.
    heap_limit: u32,
    /// Base address of the formatter's static scratch region.
    scratch_base: u32,
    var_globals: HashMap<String, u32>,
    exports: Vec<(String, u8, u32)>,
    data: Vec<u8>,
    strings: BTreeMap<String, (u32, u32)>,
    constant_boxes: Vec<Option<u32>>,
    memory_pages: u32,
    user_blocks: Vec<Block>,
    user_indices: HashMap<String, usize>,
    main_internal_idx: u32,
    main_wrapper_idx: u32,
    start_wrapper_idx: u32,
}

fn collect_named_strings(chunk: &Chunk) -> Vec<String> {
    let mut order = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |text: &str| {
        if seen.insert(text.to_string()) {
            order.push(text.to_string());
        }
    };
    for constant in &chunk.constants {
        if let Constant::Text(text) = constant {
            push(text);
        }
    }
    for special in [
        "",
        "\n",
        "nothing",
        "yes",
        "no",
        "not a number",
        "infinity",
        "negative infinity",
        "heap exhausted",
        "type mismatch",
        "division by zero",
        "output limit exceeded",
        "output write failed",
        "unsupported value",
        "number out of range",
        "number formatting failed",
        "number is not a finite number",
        "sys.exit requires a number",
        "sys.exit requires a finite number",
        "sys.exit requires a whole number",
        "sys.exit code out of range",
        "uninitialized variable",
        "call depth exceeded",
        "iteration guard exceeded",
    ] {
        push(special);
    }
    order
}

fn constant_text(chunk: &Chunk, index: u32) -> EmitResult<&str> {
    match chunk.constants.get(index as usize) {
        Some(Constant::Text(text)) => Ok(text.as_str()),
        Some(other) => Err(WasmEmitError::new(format!(
            "bytecode constant {index} is {other}, expected a text name"
        ))),
        None => Err(WasmEmitError::new(format!(
            "bytecode names constant {index}, but the pool has only {} entries",
            chunk.constants.len()
        ))),
    }
}

fn collect_block_vars(
    block: &Block,
    chunk: &Chunk,
    order: &mut Vec<String>,
    seen: &mut HashSet<String>,
) -> EmitResult<()> {
    for instruction in &block.code {
        if matches!(
            instruction.opcode,
            Opcode::Load | Opcode::Store | Opcode::DeclareConst | Opcode::Drop
        ) {
            let name = constant_text(chunk, instruction.arg)?.to_string();
            if seen.insert(name.clone()) {
                order.push(name);
            }
        }
    }
    Ok(())
}

/// Collects a function block and its nested function declarations, returning
/// the function's ordinal in the user-function table.
fn collect_function(block: &Block, out: &mut Vec<Block>) -> EmitResult<usize> {
    let ordinal = out.len();
    out.push(block.clone());
    collect_children(block, out, false)?;
    Ok(ordinal)
}

/// Collects each child block of `block` that is a function declaration.
/// Non-function child blocks belong to constructs that the lowering step
/// refuses by opcode, so they are left uncollected.
fn collect_children(block: &Block, out: &mut Vec<Block>, allow_functions: bool) -> EmitResult<()> {
    for child in &block.blocks {
        if child.kind == BlockKind::Function {
            if !allow_functions {
                return Err(WasmEmitError::new(format!(
                    "nested function declarations (closure '{}') are not supported by the WebAssembly emitter",
                    child.name
                )));
            }
            collect_function(child, out)?;
        }
    }
    Ok(())
}

impl Emitter {
    fn plan(chunk: &Chunk, target: WasmTarget) -> EmitResult<Self> {
        if chunk.main.kind != BlockKind::Main {
            return Err(WasmEmitError::new(
                "WebAssembly emitter requires the chunk's top block to be main",
            ));
        }

        let string_order = collect_named_strings(chunk);
        let mut data = vec![0u8; 48];
        data[UNBOUND_BOX as usize..UNBOUND_BOX as usize + 4].copy_from_slice(&4u32.to_le_bytes());
        let mut strings = BTreeMap::new();
        for text in &string_order {
            let offset = data.len() as u32;
            data.extend_from_slice(text.as_bytes());
            strings.insert(text.clone(), (offset, text.len() as u32));
        }
        data.resize(align8(data.len()), 0);

        let mut constant_boxes = Vec::with_capacity(chunk.constants.len());
        for constant in &chunk.constants {
            match constant {
                Constant::Nothing => constant_boxes.push(Some(NOTHING_BOX)),
                Constant::Number(number) => {
                    data.resize(align8(data.len()), 0);
                    let offset = data.len() as u32;
                    let mut bytes = [0u8; 16];
                    bytes[0..4].copy_from_slice(&1u32.to_le_bytes());
                    bytes[8..16].copy_from_slice(&number.to_le_bytes());
                    data.extend_from_slice(&bytes);
                    constant_boxes.push(Some(offset));
                }
                Constant::Text(text) => {
                    let (ptr, len) = strings
                        .get(text)
                        .copied()
                        .ok_or_else(|| WasmEmitError::new("internal string table miss"))?;
                    data.resize(align8(data.len()), 0);
                    let offset = data.len() as u32;
                    let mut bytes = [0u8; 16];
                    bytes[0..4].copy_from_slice(&2u32.to_le_bytes());
                    bytes[4..8].copy_from_slice(&ptr.to_le_bytes());
                    bytes[8..12].copy_from_slice(&len.to_le_bytes());
                    data.extend_from_slice(&bytes);
                    constant_boxes.push(Some(offset));
                }
                Constant::YesNo(value) => {
                    data.resize(align8(data.len()), 0);
                    let offset = data.len() as u32;
                    let mut bytes = [0u8; 16];
                    bytes[0..4].copy_from_slice(&3u32.to_le_bytes());
                    bytes[4..8].copy_from_slice(&u32::from(*value).to_le_bytes());
                    data.extend_from_slice(&bytes);
                    constant_boxes.push(Some(offset));
                }
                Constant::Pattern(_) => constant_boxes.push(None),
            }
        }
        data.resize(align8(data.len()), 0);

        // The operand stack lives in wasm locals. A fixed scratch region for
        // the number formatter sits between the static data and the bump heap,
        // so formatting never has to allocate scratch.
        let scratch_base = u32::try_from(data.len())
            .map_err(|_| WasmEmitError::new("program data segment is too large for wasm32"))?;
        let heap_start = scratch_base
            .checked_add(SCRATCH_BYTES)
            .ok_or_else(|| WasmEmitError::new("program data segment is too large for wasm32"))?;
        let heap_limit = heap_start
            .checked_add(u32::try_from(MAX_HEAP_BYTES).expect("MAX_HEAP_BYTES fits in u32"))
            .ok_or_else(|| WasmEmitError::new("program data segment is too large for wasm32"))?;
        let memory_pages = ((heap_start as usize).div_ceil(65536)).max(1) as u32;

        let mut user_blocks = Vec::new();
        collect_children(&chunk.main, &mut user_blocks, true)?;
        let import_count = target.import_count();
        let mut user_indices = HashMap::new();
        for (ordinal, block) in user_blocks.iter().enumerate() {
            if block.kind != BlockKind::Function {
                return Err(WasmEmitError::new(format!(
                    "WebAssembly emitter only supports main and function blocks, not {} block '{}'",
                    block.kind.name(),
                    block.name
                )));
            }
            if user_indices.insert(block.name.clone(), ordinal).is_some() {
                return Err(WasmEmitError::new(format!(
                    "WebAssembly emitter does not support duplicate function '{}'",
                    block.name
                )));
            }
        }

        let mut var_order = Vec::new();
        let mut seen_vars = HashSet::new();
        collect_block_vars(&chunk.main, chunk, &mut var_order, &mut seen_vars)?;
        for block in &user_blocks {
            collect_block_vars(block, chunk, &mut var_order, &mut seen_vars)?;
        }
        let heap_global = 0;
        let mut var_globals = HashMap::new();
        let mut globals = Vec::with_capacity(var_order.len() + 3);
        globals.push(heap_start); // heap_global = 0
        globals.push(0); // CALL_DEPTH_GLOBAL = 1
        globals.push(0); // OUTPUT_BYTES_GLOBAL = 2
        for (position, name) in var_order.iter().enumerate() {
            var_globals.insert(name.clone(), 3 + position as u32);
            globals.push(UNBOUND_BOX);
        }

        let mut types = TypeTable::new();
        let import_types: Vec<u32> = target
            .imports()
            .iter()
            .map(|spec| types.intern(spec.params, spec.results))
            .collect();

        let mut funcs = Vec::new();
        for ordinal in 0..HELPER_COUNT {
            let helper = helper_from_ordinal(ordinal);
            let (params, results) = helper_signature(helper);
            let type_idx = types.intern(params, results);
            funcs.push(FuncPlan {
                type_idx,
                locals: Vec::new(),
                body: Vec::new(),
            });
        }
        for block in &user_blocks {
            let params = vec![I32; block.arity as usize];
            let type_idx = types.intern(&params, &[I32]);
            funcs.push(FuncPlan {
                type_idx,
                locals: Vec::new(),
                body: Vec::new(),
            });
        }
        let main_internal_idx = user_wasm_index(import_count, user_blocks.len());
        let main_type = types.intern(&[], &[I32]);
        funcs.push(FuncPlan {
            type_idx: main_type,
            locals: Vec::new(),
            body: Vec::new(),
        });
        let main_wrapper_idx = main_internal_idx + 1;
        let wrapper_type = types.intern(&[], &[I32]);
        funcs.push(FuncPlan {
            type_idx: wrapper_type,
            locals: Vec::new(),
            body: Vec::new(),
        });
        let start_wrapper_idx = main_wrapper_idx + 1;
        let start_type = types.intern(&[], &[]);
        funcs.push(FuncPlan {
            type_idx: start_type,
            locals: Vec::new(),
            body: Vec::new(),
        });

        let mut exports = vec![
            ("memory".to_string(), 0x02, 0),
            ("main".to_string(), 0x00, main_wrapper_idx),
            ("_start".to_string(), 0x00, start_wrapper_idx),
        ];
        // Redblue does not reserve `main`, `memory`, or `_start` as function
        // names, so a valid Redblue program must still build for WebAssembly.
        // Claim every non-colliding user name first so a mangled collision
        // never steals another function's plain export, then mangle the
        // remaining names deterministically with the `rb_` prefix.
        let mut export_names: HashSet<String> =
            exports.iter().map(|(name, _, _)| name.clone()).collect();
        let plain_names: Vec<Option<String>> = user_blocks
            .iter()
            .map(|block| {
                if export_names.insert(block.name.clone()) {
                    Some(block.name.clone())
                } else {
                    None
                }
            })
            .collect();
        for (ordinal, block) in user_blocks.iter().enumerate() {
            let export_name = match &plain_names[ordinal] {
                Some(name) => name.clone(),
                None => {
                    let mut candidate = format!("rb_{}", block.name);
                    while !export_names.insert(candidate.clone()) {
                        candidate.push('_');
                    }
                    candidate
                }
            };
            exports.push((export_name, 0x00, user_wasm_index(import_count, ordinal)));
        }

        let emitter = Emitter {
            target,
            import_count,
            chunk: chunk.clone(),
            types,
            import_types,
            funcs,
            globals,
            heap_global,
            heap_limit,
            scratch_base,
            var_globals,
            exports,
            data,
            strings,
            constant_boxes,
            memory_pages,
            user_blocks,
            user_indices,
            main_internal_idx,
            main_wrapper_idx,
            start_wrapper_idx,
        };
        emitter.validate()?;
        Ok(emitter)
    }

    fn string_ref(&self, text: &str) -> EmitResult<(u32, u32)> {
        self.strings.get(text).copied().ok_or_else(|| {
            WasmEmitError::new(format!(
                "internal wasm emitter error: string {text:?} has no data offset"
            ))
        })
    }

    fn finish(self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&VERSION);

        section(&mut out, 1, &self.types.encode());

        let mut imports = Vec::new();
        let import_specs = self.target.imports();
        write_uleb(&mut imports, import_specs.len() as u64);
        for (index, spec) in import_specs.iter().enumerate() {
            write_name(&mut imports, spec.module);
            write_name(&mut imports, spec.name);
            imports.push(0x00);
            write_uleb(&mut imports, self.import_types[index] as u64);
        }
        section(&mut out, 2, &imports);

        let mut functions = Vec::new();
        write_uleb(&mut functions, self.funcs.len() as u64);
        for func in &self.funcs {
            write_uleb(&mut functions, func.type_idx as u64);
        }
        section(&mut out, 3, &functions);

        let mut memory = Vec::new();
        write_uleb(&mut memory, 1);
        memory.push(0x00);
        write_uleb(&mut memory, self.memory_pages as u64);
        section(&mut out, 5, &memory);

        let mut globals = Vec::new();
        write_uleb(&mut globals, self.globals.len() as u64);
        for init in &self.globals {
            globals.push(I32);
            globals.push(0x01);
            globals.push(0x41);
            write_sleb_i32(&mut globals, *init as i32);
            globals.push(0x0b);
        }
        section(&mut out, 6, &globals);

        let mut exports = Vec::new();
        write_uleb(&mut exports, self.exports.len() as u64);
        for (name, kind, index) in &self.exports {
            write_name(&mut exports, name);
            exports.push(*kind);
            write_uleb(&mut exports, *index as u64);
        }
        section(&mut out, 7, &exports);

        let mut code = Vec::new();
        write_uleb(&mut code, self.funcs.len() as u64);
        for func in &self.funcs {
            let mut body = Vec::new();
            write_uleb(&mut body, func.locals.len() as u64);
            for (count, valtype) in &func.locals {
                write_uleb(&mut body, *count as u64);
                body.push(*valtype);
            }
            body.extend_from_slice(&func.body);
            body.push(0x0b);
            write_uleb(&mut code, body.len() as u64);
            code.extend_from_slice(&body);
        }
        section(&mut out, 10, &code);

        let mut data_section = Vec::new();
        write_uleb(&mut data_section, 1);
        data_section.push(0x00);
        data_section.push(0x41);
        write_sleb_i32(&mut data_section, 0);
        data_section.push(0x0b);
        write_uleb(&mut data_section, self.data.len() as u64);
        data_section.extend_from_slice(&self.data);
        section(&mut out, 11, &data_section);

        out
    }
}

impl Emitter {
    fn helper_index(&self, helper: Helper) -> u32 {
        self.import_count + helper as u32
    }

    fn import_index(&self, kind: ImportKind) -> EmitResult<u32> {
        self.target.import_index(kind)
    }

    fn fail_code(&self, c: &mut Code, message: &str) -> EmitResult<()> {
        let (ptr, len) = self.strings.get(message).copied().ok_or_else(|| {
            WasmEmitError::new(format!(
                "internal wasm emitter error: failure message {message:?} has no data offset"
            ))
        })?;
        c.i32_const(ptr as i32)
            .i32_const(len as i32)
            .call(self.helper_index(Helper::Fail));
        c.unreachable();
        Ok(())
    }

    fn emit_helpers(&mut self) -> EmitResult<()> {
        for ordinal in 0..HELPER_COUNT {
            let helper = helper_from_ordinal(ordinal);
            let (locals, body) = match helper {
                Helper::Alloc => self.helper_alloc()?,
                Helper::BoxNumber => self.helper_box_number(),
                Helper::BoxBool => self.helper_box_bool(),
                Helper::BoxText => self.helper_box_text(),
                Helper::Truthy => self.helper_truthy(),
                Helper::ToText => self.helper_to_text()?,
                Helper::ConcatText => self.helper_concat_text(),
                Helper::PrintText => self.helper_print_text()?,
                Helper::SayValue => self.helper_say_or_print(true)?,
                Helper::PrintValue => self.helper_say_or_print(false)?,
                Helper::RawEqual => self.helper_raw_equal(),
                Helper::EqValue => self.helper_eq_ne(false),
                Helper::NeValue => self.helper_eq_ne(true),
                Helper::AddValue => self.helper_add()?,
                Helper::SubValue => self.helper_arith(Opcode::Sub)?,
                Helper::MulValue => self.helper_arith(Opcode::Mul)?,
                Helper::DivValue => self.helper_arith(Opcode::Div)?,
                Helper::ModValue => self.helper_arith(Opcode::Mod)?,
                Helper::LtValue => self.helper_compare(Opcode::Less)?,
                Helper::LeValue => self.helper_compare(Opcode::LessEqual)?,
                Helper::GtValue => self.helper_compare(Opcode::Greater)?,
                Helper::GeValue => self.helper_compare(Opcode::GreaterEqual)?,
                Helper::AndValue => self.helper_logic(false),
                Helper::OrValue => self.helper_logic(true),
                Helper::NegValue => self.helper_neg()?,
                Helper::NotValue => self.helper_not(),
                Helper::Fail => self.helper_fail()?,
                Helper::ExpectNumber => self.helper_expect_number()?,
                Helper::InitRepeat => self.helper_init_repeat()?,
                Helper::RangeHasNext => self.helper_range_has_next(),
                Helper::RequireFinite => self.helper_require_finite()?,
                Helper::ExitCode => self.helper_exit_code()?,
                Helper::EnsureBound => self.helper_ensure_bound()?,
                Helper::WriteU64 => self.helper_write_u64(),
                Helper::BigZero => self.helper_big_zero(),
                Helper::BigSetU64 => self.helper_big_set_u64(),
                Helper::BigMulSmall => self.helper_big_mul_small(),
                Helper::BigAddSmall => self.helper_big_add_small(),
                Helper::BigShiftCopy => self.helper_big_shift_copy(),
                Helper::BigCmp => self.helper_big_cmp(),
                Helper::BigIsZero => self.helper_big_is_zero(),
            };
            self.funcs[ordinal as usize].locals = locals;
            self.funcs[ordinal as usize].body = body;
        }
        Ok(())
    }

    fn helper_alloc(&self) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        // param 0 = size; locals 1 = start, 2 = new heap end, 3 = grow result.
        c.global_get(self.heap_global).local_set(1);
        c.local_get(1)
            .local_get(0)
            .op(0x6a)
            .i32_const(7)
            .op(0x6a)
            .i32_const(-8)
            .op(0x71)
            .local_set(2);
        // Reject wraparound (new end below start) and the explicit heap
        // ceiling before asking the host to grow memory.
        c.local_get(2).local_get(1).op(0x49).if_();
        self.fail_code(&mut c, "heap exhausted")?;
        c.end();
        c.local_get(2)
            .i32_const(self.heap_limit as i32)
            .op(0x4b)
            .if_();
        self.fail_code(&mut c, "heap exhausted")?;
        c.end();
        c.block();
        c.loop_();
        c.op(0x3f).u32(0);
        c.i32_const(65536).op(0x6c);
        c.local_get(2).op(0x4f);
        c.br_if(1);
        c.i32_const(1).op(0x40).u32(0).local_set(3);
        c.local_get(3).i32_const(-1).op(0x46).if_();
        // The host refused to grow: fail through the exit import cleanly
        // instead of trapping with `unreachable`.
        self.fail_code(&mut c, "heap exhausted")?;
        c.end();
        c.br(0);
        c.end();
        c.end();
        c.local_get(2).global_set(self.heap_global);
        c.local_get(1);
        Ok((vec![(3, I32)], c.bytes))
    }

    fn helper_big_zero(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // param 0 = addr; local 1 = index.
        c.i32_const(0).local_set(1);
        c.block();
        c.loop_();
        c.local_get(1).i32_const(BIG_LIMBS as i32).op(0x4f).br_if(1);
        c.local_get(0)
            .local_get(1)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_const(0)
            .i32_store(0);
        c.local_get(1).i32_const(1).op(0x6a).local_set(1);
        c.br(0);
        c.end();
        c.end();
        (vec![(1, I32)], c.bytes)
    }

    fn helper_big_set_u64(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // params 0 = addr, 1 = i64 value.
        c.local_get(0).call(self.helper_index(Helper::BigZero));
        c.local_get(0).local_get(1).op(0xa7).i32_store(0);
        c.local_get(0)
            .local_get(1)
            .i64_const(32)
            .op(0x88)
            .op(0xa7)
            .i32_store(4);
        (Vec::new(), c.bytes)
    }

    fn helper_big_mul_small(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // params 0 = addr, 1 = factor; locals 2 index, 3 carry(i64), 4 tmp(i64).
        c.i64_const(0).local_set(3);
        c.i32_const(0).local_set(2);
        c.block();
        c.loop_();
        c.local_get(2).i32_const(BIG_LIMBS as i32).op(0x4f).br_if(1);
        // tmp = limb * factor + carry
        c.local_get(0)
            .local_get(2)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .op(0xad) // i64.extend_i32_u
            .local_get(1)
            .op(0xad)
            .op(0x7e) // i64.mul
            .local_get(3)
            .op(0x7c) // i64.add
            .local_set(4);
        // store low 32 bits
        c.local_get(0)
            .local_get(2)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .local_get(4)
            .op(0xa7)
            .i32_store(0);
        // carry = tmp >> 32
        c.local_get(4).i64_const(32).op(0x88).local_set(3);
        c.local_get(2).i32_const(1).op(0x6a).local_set(2);
        c.br(0);
        c.end();
        c.end();
        (vec![(1, I32), (2, I64)], c.bytes)
    }

    fn helper_big_add_small(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // params 0 = addr, 1 = addend; locals 2 index, 3 carry(i64), 4 tmp(i64).
        c.local_get(1).op(0xad).local_set(3);
        c.i32_const(0).local_set(2);
        c.block();
        c.loop_();
        c.local_get(2).i32_const(BIG_LIMBS as i32).op(0x4f).br_if(1);
        c.local_get(0)
            .local_get(2)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .op(0xad)
            .local_get(3)
            .op(0x7c)
            .local_set(4);
        c.local_get(0)
            .local_get(2)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .local_get(4)
            .op(0xa7)
            .i32_store(0);
        c.local_get(4).i64_const(32).op(0x88).local_set(3);
        c.local_get(2).i32_const(1).op(0x6a).local_set(2);
        c.br(0);
        c.end();
        c.end();
        (vec![(1, I32), (2, I64)], c.bytes)
    }

    fn helper_big_shift_copy(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // params 0 = dst, 1 = src, 2 = bits; locals 3 = copy index,
        // 4 = word shift, 5 = bit shift, 6 = value(i64), 7 = temp(i64).
        // Copy the limbs first so the shift can run in place, high to low.
        c.i32_const(0).local_set(3);
        c.block();
        c.loop_();
        c.local_get(3).i32_const(BIG_LIMBS as i32).op(0x4f).br_if(1);
        c.local_get(0)
            .local_get(3)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .local_get(1)
            .local_get(3)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .i32_store(0);
        c.local_get(3).i32_const(1).op(0x6a).local_set(3);
        c.br(0);
        c.end();
        c.end();

        c.local_get(2).i32_const(5).op(0x76).local_set(4);
        c.local_get(2).i32_const(31).op(0x71).local_set(5);
        // idx = 63
        c.i32_const(BIG_LIMBS as i32 - 1).local_set(3);
        c.block();
        c.loop_();
        c.local_get(3).i32_const(0).op(0x48).br_if(1); // idx < 0 -> done
        c.i64_const(0).local_set(6);
        // if idx >= word_shift: val = limb[idx - word_shift] << bit_shift
        c.local_get(3).local_get(4).op(0x4e).if_();
        c.local_get(0)
            .local_get(3)
            .local_get(4)
            .op(0x6b)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .op(0xad)
            .local_get(5)
            .op(0xad)
            .op(0x86) // i64.shl
            .local_set(6);
        // if idx > word_shift and bit_shift != 0:
        //   val |= limb[idx - word_shift - 1] >> (32 - bit_shift)
        c.local_get(3)
            .local_get(4)
            .op(0x4a) // idx > word_shift (i32.gt_s)
            .if_();
        c.local_get(5).op(0x45).op(0x45).if_(); // bit_shift != 0
        c.local_get(6)
            .local_get(0)
            .local_get(3)
            .local_get(4)
            .op(0x6b)
            .i32_const(1)
            .op(0x6b)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .op(0xad)
            .i32_const(32)
            .local_get(5)
            .op(0x6b)
            .op(0xad)
            .op(0x88) // i64.shr_u
            .op(0x84) // i64.or
            .local_set(6);
        c.end();
        c.end();
        c.end();
        // store dst[idx] = low32(val)
        c.local_get(0)
            .local_get(3)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .local_get(6)
            .op(0xa7)
            .i32_store(0);
        c.local_get(3).i32_const(1).op(0x6b).local_set(3);
        c.br(0);
        c.end();
        c.end();
        let _ = (7, I64);
        (vec![(3, I32), (2, I64)], c.bytes)
    }

    fn helper_big_cmp(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // params 0 = a, 1 = b; locals 2 = index, 3 = result.
        c.i32_const(0).local_set(3);
        c.i32_const(BIG_LIMBS as i32 - 1).local_set(2);
        c.block();
        c.loop_();
        c.local_get(2).i32_const(0).op(0x48).br_if(1);
        c.local_get(0)
            .local_get(2)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .local_get(1)
            .local_get(2)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .op(0x4b) // gt_u
            .if_();
        c.i32_const(1).local_set(3);
        c.br(2);
        c.end();
        c.local_get(0)
            .local_get(2)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .local_get(1)
            .local_get(2)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .op(0x49) // lt_u
            .if_();
        c.i32_const(-1).local_set(3);
        c.br(2);
        c.end();
        c.local_get(2).i32_const(1).op(0x6b).local_set(2);
        c.br(0);
        c.end();
        c.end();
        c.local_get(3);
        (vec![(2, I32)], c.bytes)
    }

    fn helper_big_is_zero(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // param 0 = addr; local 1 = index.
        c.i32_const(0).local_set(1);
        c.block();
        c.loop_();
        c.local_get(1).i32_const(BIG_LIMBS as i32).op(0x4f).br_if(1);
        c.local_get(0)
            .local_get(1)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .if_();
        c.i32_const(0).ret();
        c.end();
        c.local_get(1).i32_const(1).op(0x6a).local_set(1);
        c.br(0);
        c.end();
        c.end();
        c.i32_const(1);
        (vec![(1, I32)], c.bytes)
    }

    fn helper_box_number(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // param 0 = f64; local 1 = box pointer.
        c.local_get(0)
            .call(self.helper_index(Helper::RequireFinite));
        c.i32_const(16)
            .call(self.helper_index(Helper::Alloc))
            .local_set(1);
        c.local_get(1).i32_const(1).i32_store(0);
        c.local_get(1).local_get(0).f64_store(8);
        c.local_get(1);
        (vec![(1, I32)], c.bytes)
    }

    fn helper_box_bool(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.i32_const(16)
            .call(self.helper_index(Helper::Alloc))
            .local_set(1);
        c.local_get(1).i32_const(3).i32_store(0);
        c.local_get(1)
            .local_get(0)
            .i32_const(0)
            .op(0x47)
            .i32_store(4);
        c.local_get(1);
        (vec![(1, I32)], c.bytes)
    }

    fn helper_box_text(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // params 0 = ptr, 1 = len; local 2 = box.
        c.i32_const(16)
            .call(self.helper_index(Helper::Alloc))
            .local_set(2);
        c.local_get(2).i32_const(2).i32_store(0);
        c.local_get(2).local_get(0).i32_store(4);
        c.local_get(2).local_get(1).i32_store(8);
        c.local_get(2);
        (vec![(1, I32)], c.bytes)
    }

    fn helper_truthy(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // param 0 = box; local 1 = tag.
        c.local_get(0).i32_load(0).local_set(1);
        c.local_get(1).op(0x45).if_();
        c.i32_const(0).ret();
        c.end();
        c.local_get(1).i32_const(1).op(0x46).if_();
        c.local_get(0).f64_load(8).f64_const(0.0).op(0x62).ret();
        c.end();
        c.local_get(1).i32_const(2).op(0x46).if_();
        c.local_get(0).i32_load(8).i32_const(0).op(0x47).ret();
        c.end();
        c.local_get(1).i32_const(3).op(0x46).if_();
        c.local_get(0).i32_load(4).i32_const(0).op(0x47).ret();
        c.end();
        c.i32_const(1);
        (vec![(1, I32)], c.bytes)
    }

    fn helper_raw_equal(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // params 0,1 = boxes; locals 2 tagA 3 tagB 4 pA 5 lenA 6 pB 7 lenB 8 i.
        c.local_get(0).i32_load(0).local_set(2);
        c.local_get(1).i32_load(0).local_set(3);
        c.local_get(2).local_get(3).op(0x47).if_();
        c.i32_const(0).ret();
        c.end();
        c.local_get(2).op(0x45).if_();
        c.i32_const(1).ret();
        c.end();
        c.local_get(2).i32_const(1).op(0x46).if_();
        c.local_get(0).f64_load(8);
        c.local_get(1).f64_load(8);
        c.op(0x61).ret();
        c.end();
        c.local_get(2).i32_const(3).op(0x46).if_();
        c.local_get(0).i32_load(4);
        c.local_get(1).i32_load(4);
        c.op(0x46).ret();
        c.end();
        c.local_get(2).i32_const(2).op(0x47).if_();
        c.i32_const(0).ret();
        c.end();
        c.local_get(0).i32_load(4).local_set(4);
        c.local_get(0).i32_load(8).local_set(5);
        c.local_get(1).i32_load(4).local_set(6);
        c.local_get(1).i32_load(8).local_set(7);
        c.local_get(5).local_get(7).op(0x47).if_();
        c.i32_const(0).ret();
        c.end();
        c.i32_const(0).local_set(8);
        c.block();
        c.loop_();
        c.local_get(8).local_get(5).op(0x4f).br_if(1);
        c.local_get(4).local_get(8).op(0x6a).i32_load8_u(0);
        c.local_get(6).local_get(8).op(0x6a).i32_load8_u(0);
        c.op(0x47).if_();
        c.i32_const(0).ret();
        c.end();
        c.local_get(8).i32_const(1).op(0x6a).local_set(8);
        c.br(0);
        c.end();
        c.end();
        c.i32_const(1);
        (vec![(7, I32)], c.bytes)
    }

    fn helper_eq_ne(&self, invert: bool) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(0)
            .local_get(1)
            .call(self.helper_index(Helper::RawEqual));
        if invert {
            c.op(0x45);
        }
        c.call(self.helper_index(Helper::BoxBool));
        (Vec::new(), c.bytes)
    }

    fn helper_add(&self) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        c.local_get(0).i32_load(0).i32_const(1).op(0x46);
        c.local_get(1).i32_load(0).i32_const(1).op(0x46);
        c.op(0x71).if_();
        c.local_get(0).f64_load(8);
        c.local_get(1).f64_load(8);
        c.op(0xa0).call(self.helper_index(Helper::BoxNumber)).ret();
        c.end();
        c.local_get(0).i32_load(0).i32_const(2).op(0x46);
        c.local_get(1).i32_load(0).i32_const(2).op(0x46);
        c.op(0x71).if_();
        c.local_get(0)
            .local_get(1)
            .call(self.helper_index(Helper::ConcatText))
            .ret();
        c.end();
        self.fail_code(&mut c, "type mismatch")?;
        Ok((Vec::new(), c.bytes))
    }

    fn helper_arith(&self, opcode: Opcode) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        c.local_get(0).i32_load(0).i32_const(1).op(0x46);
        c.local_get(1).i32_load(0).i32_const(1).op(0x46);
        c.op(0x71).op(0x45).if_();
        self.fail_code(&mut c, "type mismatch")?;
        c.end();
        if matches!(opcode, Opcode::Div | Opcode::Mod) {
            c.local_get(1).f64_load(8).f64_const(0.0).op(0x61).if_();
            self.fail_code(&mut c, "division by zero")?;
            c.end();
        }
        match opcode {
            Opcode::Sub => {
                c.local_get(0).f64_load(8);
                c.local_get(1).f64_load(8);
                c.op(0xa1);
            }
            Opcode::Mul => {
                c.local_get(0).f64_load(8);
                c.local_get(1).f64_load(8);
                c.op(0xa2);
            }
            Opcode::Div => {
                c.local_get(0).f64_load(8);
                c.local_get(1).f64_load(8);
                c.op(0xa3);
            }
            _ => {
                c.local_get(0).f64_load(8);
                c.local_get(0).f64_load(8);
                c.local_get(1).f64_load(8);
                c.op(0xa3);
                c.op(0x9d);
                c.local_get(1).f64_load(8);
                c.op(0xa2);
                c.op(0xa1);
            }
        }
        c.call(self.helper_index(Helper::BoxNumber));
        Ok((Vec::new(), c.bytes))
    }

    fn helper_compare(&self, opcode: Opcode) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        c.local_get(0).i32_load(0).i32_const(1).op(0x46);
        c.local_get(1).i32_load(0).i32_const(1).op(0x46);
        c.op(0x71).op(0x45).if_();
        self.fail_code(&mut c, "type mismatch")?;
        c.end();
        c.local_get(0).f64_load(8);
        c.local_get(1).f64_load(8);
        let compare_opcode = match opcode {
            Opcode::Less => 0x63,
            Opcode::LessEqual => 0x65,
            Opcode::Greater => 0x64,
            _ => 0x66,
        };
        c.op(compare_opcode);
        c.call(self.helper_index(Helper::BoxBool));
        Ok((Vec::new(), c.bytes))
    }

    fn helper_logic(&self, is_or: bool) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(0).call(self.helper_index(Helper::Truthy));
        c.local_get(1).call(self.helper_index(Helper::Truthy));
        c.op(if is_or { 0x72 } else { 0x71 });
        c.call(self.helper_index(Helper::BoxBool));
        (Vec::new(), c.bytes)
    }

    fn helper_neg(&self) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        c.local_get(0)
            .i32_load(0)
            .i32_const(1)
            .op(0x46)
            .op(0x45)
            .if_();
        self.fail_code(&mut c, "type mismatch")?;
        c.end();
        c.local_get(0)
            .f64_load(8)
            .op(0x9a)
            .call(self.helper_index(Helper::BoxNumber));
        Ok((Vec::new(), c.bytes))
    }

    fn helper_not(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(0)
            .call(self.helper_index(Helper::Truthy))
            .op(0x45)
            .call(self.helper_index(Helper::BoxBool));
        (Vec::new(), c.bytes)
    }

    fn helper_fail(&self) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        // params 0 ptr, 1 len: write the diagnostic to stderr before exiting.
        match self.target {
            WasmTarget::UnknownUnknown => {
                let error = self.import_index(ImportKind::Error)?;
                c.local_get(0).local_get(1).call(error).drop_();
            }
            WasmTarget::Wasip1 => {
                let fd_write = self.import_index(ImportKind::FdWrite)?;
                // Retry partial fd 2 writes until all diagnostic bytes are
                // written, or until the host reports an error/zero progress;
                // any such failure still falls through to `proc_exit(1)`.
                // params 0 cursor, 1 remaining; locals 2 nwritten, 3 errno.
                c.block();
                c.loop_();
                c.local_get(1).i32_const(0).op(0x4c).br_if(1);
                c.i32_const(ERROR_IOVEC as i32).local_get(0).i32_store(0);
                c.i32_const(ERROR_IOVEC as i32).local_get(1).i32_store(4);
                c.i32_const(2)
                    .i32_const(ERROR_IOVEC as i32)
                    .i32_const(1)
                    .i32_const(ERROR_NWRITTEN as i32)
                    .call(fd_write)
                    .local_set(3);
                c.local_get(3).if_();
                c.br(2);
                c.end();
                c.i32_const(ERROR_NWRITTEN as i32).i32_load(0).local_set(2);
                c.local_get(2).op(0x45).if_();
                c.br(2);
                c.end();
                c.local_get(0).local_get(2).op(0x6a).local_set(0);
                c.local_get(1).local_get(2).op(0x6b).local_set(1);
                c.br(0);
                c.end();
                c.end();
            }
        }
        let exit = match self.target {
            WasmTarget::UnknownUnknown => self.import_index(ImportKind::Exit)?,
            WasmTarget::Wasip1 => self.import_index(ImportKind::ProcExit)?,
        };
        c.i32_const(1).call(exit).unreachable();
        Ok((vec![(2, I32)], c.bytes))
    }

    fn helper_print_text(&self) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        // Bound total output to the same default budget as the native runtime.
        c.global_get(OUTPUT_BYTES_GLOBAL);
        c.local_get(1);
        c.op(0x6a);
        c.global_set(OUTPUT_BYTES_GLOBAL);
        c.global_get(OUTPUT_BYTES_GLOBAL);
        c.i32_const(crate::wasm::MAX_OUTPUT_BYTES as i32);
        c.op(0x4a);
        c.if_();
        self.fail_code(&mut c, "output limit exceeded")?;
        c.end();
        match self.target {
            WasmTarget::UnknownUnknown => {
                // The host print hook returns zero on success and non-zero on
                // failure, so a failed write is never reported as success.
                let print = self.import_index(ImportKind::Print)?;
                c.local_get(0).local_get(1).call(print).local_set(2);
                c.local_get(2).if_();
                self.fail_code(&mut c, "output write failed")?;
                c.end();
                Ok((vec![(1, I32)], c.bytes))
            }
            WasmTarget::Wasip1 => {
                // WASI fd_write(fd=1, iovec, 1, nwritten), retried until every
                // byte is written. A non-zero errno, or a zero-byte write,
                // fails through the host exit import instead of silently
                // truncating output.
                //
                // The iovec/nwritten live in the shared static header scratch
                // rather than the bump heap, so printing is O(1) heap no
                // matter how many calls a program makes.
                //
                // params 0 ptr, 1 len; locals 2 iovec, 3 remaining, 4 cursor,
                // 5 errno, 6 nwritten.
                let fd_write = self.import_index(ImportKind::FdWrite)?;
                c.i32_const(ERROR_IOVEC as i32).local_set(2);
                c.local_get(1).local_set(3);
                c.local_get(0).local_set(4);
                c.block();
                c.loop_();
                c.local_get(3).op(0x45).br_if(1);
                c.local_get(2).local_get(4).i32_store(0);
                c.local_get(2).local_get(3).i32_store(4);
                c.local_get(2).i32_const(0).i32_store(8);
                c.i32_const(1);
                c.local_get(2);
                c.i32_const(1);
                c.local_get(2).i32_const(8).op(0x6a);
                c.call(fd_write).local_set(5);
                c.local_get(5).if_();
                self.fail_code(&mut c, "output write failed")?;
                c.end();
                c.local_get(2).i32_load(8).local_set(6);
                c.local_get(6).op(0x45).if_();
                self.fail_code(&mut c, "output write failed")?;
                c.end();
                c.local_get(4).local_get(6).op(0x6a).local_set(4);
                c.local_get(3).local_get(6).op(0x6b).local_set(3);
                c.br(0);
                c.end();
                c.end();
                Ok((vec![(5, I32)], c.bytes))
            }
        }
    }

    fn helper_say_or_print(&self, newline: bool) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        // param 0 = value box; local 1 = text box.
        c.local_get(0)
            .call(self.helper_index(Helper::ToText))
            .local_set(1);
        c.local_get(1).i32_load(4);
        c.local_get(1).i32_load(8);
        c.call(self.helper_index(Helper::PrintText));
        if newline {
            let (ptr, len) = self.string_ref("\n")?;
            c.i32_const(ptr as i32)
                .i32_const(len as i32)
                .call(self.helper_index(Helper::PrintText));
        }
        Ok((vec![(1, I32)], c.bytes))
    }

    fn helper_concat_text(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // params 0,1 = boxed text; locals 2 pA,3 lenA,4 pB,5 lenB,6 i,7 newptr.
        c.local_get(0).i32_load(4).local_set(2);
        c.local_get(0).i32_load(8).local_set(3);
        c.local_get(1).i32_load(4).local_set(4);
        c.local_get(1).i32_load(8).local_set(5);
        c.local_get(3)
            .local_get(5)
            .op(0x6a)
            .call(self.helper_index(Helper::Alloc))
            .local_set(7);
        c.i32_const(0).local_set(6);
        c.block();
        c.loop_();
        c.local_get(6).local_get(3).op(0x4f).br_if(1);
        c.local_get(7).local_get(6).op(0x6a);
        c.local_get(2).local_get(6).op(0x6a).i32_load8_u(0);
        c.i32_store8(0);
        c.local_get(6).i32_const(1).op(0x6a).local_set(6);
        c.br(0);
        c.end();
        c.end();
        c.i32_const(0).local_set(6);
        c.block();
        c.loop_();
        c.local_get(6).local_get(5).op(0x4f).br_if(1);
        c.local_get(7).local_get(3).op(0x6a);
        c.local_get(6).op(0x6a);
        c.local_get(4).local_get(6).op(0x6a).i32_load8_u(0);
        c.i32_store8(0);
        c.local_get(6).i32_const(1).op(0x6a).local_set(6);
        c.br(0);
        c.end();
        c.end();
        c.local_get(7);
        c.local_get(3).local_get(5).op(0x6a);
        c.call(self.helper_index(Helper::BoxText));
        (vec![(6, I32)], c.bytes)
    }

    fn helper_write_u64(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // params 0 = i64 value, 1 = ptr; locals 2 len,3 start,4 end,5 t1,6 t2.
        c.local_get(0).op(0x50).if_();
        c.local_get(1).i32_const(48).i32_store8(0);
        c.i32_const(1).ret();
        c.end();
        c.block();
        c.loop_();
        c.local_get(0).op(0x50).br_if(1);
        c.local_get(1).local_get(2).op(0x6a);
        c.local_get(0)
            .i64_const(10)
            .op(0x82)
            .op(0xa7)
            .i32_const(48)
            .op(0x6a);
        c.i32_store8(0);
        c.local_get(2).i32_const(1).op(0x6a).local_set(2);
        c.local_get(0).i64_const(10).op(0x80).local_set(0);
        c.br(0);
        c.end();
        c.end();
        c.i32_const(0).local_set(3);
        c.local_get(2).i32_const(1).op(0x6b).local_set(4);
        c.block();
        c.loop_();
        c.local_get(3).local_get(4).op(0x4f).br_if(1);
        c.local_get(1)
            .local_get(3)
            .op(0x6a)
            .i32_load8_u(0)
            .local_set(5);
        c.local_get(1)
            .local_get(4)
            .op(0x6a)
            .i32_load8_u(0)
            .local_set(6);
        c.local_get(1)
            .local_get(3)
            .op(0x6a)
            .local_get(6)
            .i32_store8(0);
        c.local_get(1)
            .local_get(4)
            .op(0x6a)
            .local_get(5)
            .i32_store8(0);
        c.local_get(3).i32_const(1).op(0x6a).local_set(3);
        c.local_get(4).i32_const(1).op(0x6b).local_set(4);
        c.br(0);
        c.end();
        c.end();
        c.local_get(2);
        (vec![(5, I32)], c.bytes)
    }

    fn helper_to_text(&self) -> EmitResult<HelperBody> {
        let (nothing_ptr, nothing_len) = self.string_ref("nothing")?;
        let (yes_ptr, yes_len) = self.string_ref("yes")?;
        let (no_ptr, no_len) = self.string_ref("no")?;
        let (nan_ptr, nan_len) = self.string_ref("not a number")?;
        let (inf_ptr, inf_len) = self.string_ref("infinity")?;
        let (neg_inf_ptr, neg_inf_len) = self.string_ref("negative infinity")?;
        let mut c = Code::new();
        // param 0 box; locals 1 tag,2 n(f64),3 buf,4 pos,5 len,6 unused,
        // 7 unused,8 intval(i64),9 frac(f64),10 unused,11 unused,12 intpart(f64),
        // followed by the formatting locals declared below.
        let locals = vec![
            (1, I32),
            (1, F64),
            (1, I32),
            (1, I32),
            (1, I32),
            (1, I32),
            (1, I32),
            (1, I64),
            (1, F64),
            (1, F64),
            (1, I32),
            (1, F64),
            // L_BITS
            (1, I64),
            // L_K, L_LEAD, L_GEN, L_REM, L_P, L_F, L_PMAX
            (7, I32),
            // L_TMP64
            (1, I64),
            // L_TMP32, L_IDX, L_LIMB
            (3, I32),
            // L_CARRY, L_CANDINT
            (2, I64),
            // L_FOUND
            (1, I32),
            // L_BLOW
            (1, I64),
            // L_KLOW
            (1, I32),
            // L_BUP
            (1, I64),
            // L_KUP
            (1, I32),
            // L_MX
            (1, I64),
            // L_EX
            (1, I32),
            // L_ME
            (1, I64),
            // L_EE, L_EMIN, L_PARITY, L_CMP, L_ROUNDUP, L_ANY, L_Q, L_BIT,
            // L_DIGIT, L_SEEN
            (10, I32),
        ];
        c.local_get(0).i32_load(0).local_set(1);

        // nothing
        c.local_get(1).i32_const(0).op(0x46).if_();
        c.i32_const(nothing_ptr as i32)
            .i32_const(nothing_len as i32)
            .call(self.helper_index(Helper::BoxText))
            .ret();
        c.end();
        // text
        c.local_get(1).i32_const(2).op(0x46).if_();
        c.local_get(0).ret();
        c.end();
        // yes/no
        c.local_get(1).i32_const(3).op(0x46).if_();
        c.local_get(0).i32_load(4).i32_const(0).op(0x47).if_();
        c.i32_const(yes_ptr as i32)
            .i32_const(yes_len as i32)
            .call(self.helper_index(Helper::BoxText))
            .ret();
        c.end();
        c.i32_const(no_ptr as i32)
            .i32_const(no_len as i32)
            .call(self.helper_index(Helper::BoxText))
            .ret();
        c.end();
        // unknown tag: fail
        c.local_get(1).i32_const(1).op(0x46).op(0x45).if_();
        self.fail_code(&mut c, "unsupported value")?;
        c.end();

        c.local_get(0).f64_load(8).local_set(2);
        // Non-finite numbers render with the same words as `Value`'s Display:
        // NaN, +infinity and -infinity. Programs cannot compute these through
        // `Value::number`, but raw constants and boundary callers can carry
        // them, and they must not fall through into the finite formatter.
        c.local_get(2).local_get(2).op(0x61).op(0x45).if_();
        c.i32_const(nan_ptr as i32)
            .i32_const(nan_len as i32)
            .call(self.helper_index(Helper::BoxText))
            .ret();
        c.end();
        c.local_get(2).f64_const(f64::INFINITY).op(0x61).if_();
        c.i32_const(inf_ptr as i32)
            .i32_const(inf_len as i32)
            .call(self.helper_index(Helper::BoxText))
            .ret();
        c.end();
        c.local_get(2).f64_const(f64::NEG_INFINITY).op(0x61).if_();
        c.i32_const(neg_inf_ptr as i32)
            .i32_const(neg_inf_len as i32)
            .call(self.helper_index(Helper::BoxText))
            .ret();
        c.end();
        // Large enough for the longest shortest-roundtrip decimal output of a
        // subnormal number under 2^63 (sign + "0." + 323 zeros + 17 digits).
        c.i32_const(512)
            .call(self.helper_index(Helper::Alloc))
            .local_set(3);

        // Whole numbers within the exact integer range.
        c.local_get(2).local_get(2).op(0x9d).op(0x61);
        c.local_get(2)
            .op(0x99)
            .f64_const(9_007_199_254_740_992.0)
            .op(0x65);
        c.op(0x71).if_();
        c.local_get(2).f64_const(0.0).op(0x63).if_();
        c.local_get(3).i32_const(45).i32_store8(0);
        c.i32_const(1).local_set(4);
        c.local_get(2).op(0x9a).local_set(2);
        c.else_();
        c.i32_const(0).local_set(4);
        c.end();
        c.local_get(2).op(0xb0).local_set(8);
        c.local_get(8);
        c.local_get(3).local_get(4).op(0x6a);
        c.call(self.helper_index(Helper::WriteU64)).local_set(5);
        c.local_get(4).local_get(5).op(0x6a).local_set(4);
        c.local_get(3)
            .local_get(4)
            .call(self.helper_index(Helper::BoxText))
            .ret();
        c.end();

        // Fractional / large numbers within the i64 integer-part range below
        // 2^63. Fractional text is produced by generating the exact decimal
        // digits from the f64 significand with integer arithmetic, then picking
        // the shortest decimal that falls inside the value's round-to-nearest
        // interval (ties-to-even on the f64 significand), matching Rust's
        // `Display` output. Values whose integer part is at or above 2^63 are
        // refused rather than printing a wrong digit.
        c.local_get(2).f64_const(0.0).op(0x63).if_();
        c.local_get(3).i32_const(45).i32_store8(0);
        c.i32_const(1).local_set(4);
        c.local_get(2).op(0x9a).local_set(2);
        c.else_();
        c.i32_const(0).local_set(4);
        c.end();
        c.local_get(2).op(0x9d).local_set(12);
        // A magnitude whose integer part cannot be held in an i64 is refused
        // cleanly rather than printing a placeholder digit.
        c.local_get(12)
            .f64_const(9_223_372_036_854_775_808.0)
            .op(0x63)
            .if_();
        c.local_get(12).op(0xb0).local_set(8);
        c.local_get(8);
        c.local_get(3).local_get(4).op(0x6a);
        c.call(self.helper_index(Helper::WriteU64)).local_set(5);
        c.local_get(4).local_get(5).op(0x6a).local_set(4);
        c.else_();
        self.fail_code(&mut c, "number out of range")?;
        c.end();

        c.local_get(2).local_get(12).op(0xa1).local_set(9);
        c.local_get(9).f64_const(0.0).op(0x62).if_();
        let sd = (self.scratch_base + SCRATCH_D) as i32;
        let sl = (self.scratch_base + SCRATCH_LEFT) as i32;
        let slr = (self.scratch_base + SCRATCH_LOW_R) as i32;
        let sur = (self.scratch_base + SCRATCH_UP_R) as i32;
        let sdg = (self.scratch_base + SCRATCH_DIGITS) as i32;
        let sr = (self.scratch_base + SCRATCH_ROUND) as i32;

        // Decode |n| = M * 2^-k and seed the exact fractional numerator.
        c.local_get(2).op(0xbd).local_set(L_BITS);
        c.local_get(L_BITS)
            .i64_const(52)
            .op(0x88)
            .i64_const(0x7ff)
            .op(0x83)
            .op(0xa7)
            .local_set(L_TMP32);
        c.local_get(L_BITS)
            .i64_const((1i64 << 52) - 1)
            .op(0x83)
            .local_set(L_TMP64);
        c.local_get(L_TMP32).op(0x45).if_();
        c.i32_const(1074).local_set(L_K);
        c.else_();
        c.local_get(L_TMP64)
            .i64_const(1i64 << 52)
            .op(0x84)
            .local_set(L_TMP64);
        c.i32_const(1075).local_get(L_TMP32).op(0x6b).local_set(L_K);
        c.end();
        // Fractional numerator: M mod 2^k (M itself when k >= 53).
        c.local_get(L_K).i32_const(53).op(0x4e).if_();
        c.else_();
        c.local_get(L_TMP64);
        c.i64_const(1);
        c.local_get(L_K).op(0xad);
        c.op(0x86);
        c.i64_const(1).op(0x7d);
        c.op(0x83);
        c.local_set(L_TMP64);
        c.end();
        c.i32_const(sd)
            .local_get(L_TMP64)
            .call(self.helper_index(Helper::BigSetU64));

        // Generate exact fractional digits until the dyadic expansion
        // terminates or we have 18 significant digits plus the tail flag.
        c.i32_const(0).local_set(L_LEAD);
        c.i32_const(0).local_set(L_GEN);
        c.i32_const(0).local_set(L_REM);
        c.i32_const(0).local_set(L_SEEN);
        c.block();
        c.loop_();
        c.local_get(L_GEN)
            .local_get(L_LEAD)
            .i32_const(18)
            .op(0x6a)
            .op(0x4e)
            .br_if(1);
        c.i32_const(sd)
            .i32_const(10)
            .call(self.helper_index(Helper::BigMulSmall));
        c.local_get(L_K).i32_const(5).op(0x76).local_set(L_Q);
        c.local_get(L_K).i32_const(31).op(0x71).local_set(L_BIT);
        c.local_get(L_BIT).op(0x45).if_();
        c.i32_const(sd)
            .local_get(L_Q)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .local_set(L_DIGIT);
        c.else_();
        c.i32_const(sd)
            .local_get(L_Q)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .local_get(L_BIT)
            .op(0x76);
        c.i32_const(sd)
            .local_get(L_Q)
            .i32_const(1)
            .op(0x6a)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_load(0)
            .i32_const(32)
            .local_get(L_BIT)
            .op(0x6b)
            .op(0x74);
        c.op(0x72).local_set(L_DIGIT);
        c.end();
        c.local_get(L_DIGIT)
            .i32_const(15)
            .op(0x71)
            .local_set(L_DIGIT);
        // Keep only the low k bits of the multiplied numerator.
        c.local_get(L_Q).i32_const(1).op(0x6a).local_set(L_IDX);
        c.block();
        c.loop_();
        c.local_get(L_IDX)
            .i32_const(BIG_LIMBS as i32)
            .op(0x4f)
            .br_if(1);
        c.i32_const(sd)
            .local_get(L_IDX)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_const(0)
            .i32_store(0);
        c.local_get(L_IDX).i32_const(1).op(0x6a).local_set(L_IDX);
        c.br(0);
        c.end();
        c.end();
        c.local_get(L_BIT).op(0x45).if_();
        c.i32_const(sd)
            .local_get(L_Q)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .i32_const(0)
            .i32_store(0);
        c.else_();
        c.i32_const(sd)
            .local_get(L_Q)
            .i32_const(2)
            .op(0x74)
            .op(0x6a)
            .local_set(L_TMP32);
        c.local_get(L_TMP32);
        c.local_get(L_TMP32).i32_load(0);
        c.i32_const(1)
            .local_get(L_BIT)
            .op(0x74)
            .i32_const(1)
            .op(0x6b)
            .op(0x71);
        c.i32_store(0);
        c.end();
        // Track leading fractional zeros and the first significant digit.
        c.local_get(L_SEEN).op(0x45).if_();
        c.local_get(L_DIGIT).op(0x45).if_();
        c.local_get(L_LEAD).i32_const(1).op(0x6a).local_set(L_LEAD);
        c.else_();
        c.i32_const(1).local_set(L_SEEN);
        c.end();
        c.end();
        c.i32_const(sdg)
            .local_get(L_GEN)
            .op(0x6a)
            .local_get(L_DIGIT)
            .i32_store8(0);
        c.local_get(L_GEN).i32_const(1).op(0x6a).local_set(L_GEN);
        c.i32_const(sd)
            .call(self.helper_index(Helper::BigIsZero))
            .if_();
        c.i32_const(0).local_set(L_REM);
        c.br(2);
        c.else_();
        c.i32_const(1).local_set(L_REM);
        c.end();
        c.br(0);
        c.end();
        c.end();

        // Significant digits available determine the longest candidate we test.
        c.i32_const(17).local_set(L_PMAX);
        c.local_get(L_REM).op(0x45).if_();
        c.local_get(L_GEN)
            .local_get(L_LEAD)
            .op(0x6b)
            .local_set(L_TMP32);
        c.local_get(L_TMP32).i32_const(17).op(0x48).if_();
        c.local_get(L_TMP32).local_set(L_PMAX);
        c.end();
        c.end();

        // Round-to-nearest interval boundaries (midpoints to the adjacent
        // floats) as B * 2^(emin - 1), i.e. B / 2^k.
        emit_decode_bits(&mut c, L_BITS, L_MX, L_EX, L_TMP32);
        c.local_get(L_MX)
            .i64_const(1)
            .op(0x83)
            .op(0xa7)
            .local_set(L_PARITY);
        c.local_get(L_BITS).i64_const(1).op(0x7d).local_set(L_TMP64);
        emit_decode_bits(&mut c, L_TMP64, L_ME, L_EE, L_TMP32);
        c.local_get(L_EX).local_get(L_EE).op(0x4c).if_();
        c.local_get(L_EX).local_set(L_EMIN);
        c.else_();
        c.local_get(L_EE).local_set(L_EMIN);
        c.end();
        c.local_get(L_MX)
            .local_get(L_EX)
            .local_get(L_EMIN)
            .op(0x6b)
            .op(0xad)
            .op(0x86);
        c.local_get(L_ME)
            .local_get(L_EE)
            .local_get(L_EMIN)
            .op(0x6b)
            .op(0xad)
            .op(0x86);
        c.op(0x7c).local_set(L_BLOW);
        c.i32_const(1).local_get(L_EMIN).op(0x6b).local_set(L_KLOW);

        c.local_get(L_BITS).i64_const(1).op(0x7c).local_set(L_TMP64);
        emit_decode_bits(&mut c, L_TMP64, L_ME, L_EE, L_TMP32);
        c.local_get(L_EX).local_get(L_EE).op(0x4c).if_();
        c.local_get(L_EX).local_set(L_EMIN);
        c.else_();
        c.local_get(L_EE).local_set(L_EMIN);
        c.end();
        c.local_get(L_MX)
            .local_get(L_EX)
            .local_get(L_EMIN)
            .op(0x6b)
            .op(0xad)
            .op(0x86);
        c.local_get(L_ME)
            .local_get(L_EE)
            .local_get(L_EMIN)
            .op(0x6b)
            .op(0xad)
            .op(0x86);
        c.op(0x7c).local_set(L_BUP);
        c.i32_const(1).local_get(L_EMIN).op(0x6b).local_set(L_KUP);

        c.i32_const(slr)
            .local_get(L_BLOW)
            .call(self.helper_index(Helper::BigSetU64));
        c.i32_const(sur)
            .local_get(L_BUP)
            .call(self.helper_index(Helper::BigSetU64));
        // Right-hand comparison operands start at 10^(lead + 1).
        c.i32_const(0).local_set(L_IDX);
        c.block();
        c.loop_();
        c.local_get(L_IDX)
            .local_get(L_LEAD)
            .i32_const(1)
            .op(0x6a)
            .op(0x4e)
            .br_if(1);
        c.i32_const(slr)
            .i32_const(10)
            .call(self.helper_index(Helper::BigMulSmall));
        c.i32_const(sur)
            .i32_const(10)
            .call(self.helper_index(Helper::BigMulSmall));
        c.local_get(L_IDX).i32_const(1).op(0x6a).local_set(L_IDX);
        c.br(0);
        c.end();
        c.end();

        // Try increasing significant-digit lengths until the rounded decimal
        // falls inside the f64's round-to-nearest interval.
        c.i32_const(0).local_set(L_FOUND);
        c.i32_const(1).local_set(L_P);
        c.block();
        c.loop_();
        c.local_get(L_FOUND).br_if(1);
        c.local_get(L_P).local_get(L_PMAX).op(0x4a).br_if(1);
        c.local_get(L_LEAD).local_get(L_P).op(0x6a).local_set(L_F);
        c.i32_const(0).local_set(L_ROUNDUP);
        c.local_get(L_F).local_get(L_GEN).op(0x48).if_();
        c.i32_const(sdg)
            .local_get(L_F)
            .op(0x6a)
            .i32_load8_u(0)
            .local_set(L_TMP32);
        c.local_get(L_TMP32).i32_const(5).op(0x4a).if_();
        c.i32_const(1).local_set(L_ROUNDUP);
        c.else_();
        c.local_get(L_TMP32).i32_const(5).op(0x46).if_();
        c.local_get(L_REM).local_set(L_ANY);
        c.local_get(L_F).i32_const(1).op(0x6a).local_set(L_IDX);
        c.block();
        c.loop_();
        c.local_get(L_IDX).local_get(L_GEN).op(0x4f).br_if(1);
        c.i32_const(sdg)
            .local_get(L_IDX)
            .op(0x6a)
            .i32_load8_u(0)
            .if_();
        c.i32_const(1).local_set(L_ANY);
        c.end();
        c.local_get(L_IDX).i32_const(1).op(0x6a).local_set(L_IDX);
        c.br(0);
        c.end();
        c.end();
        c.local_get(L_ANY).if_();
        c.i32_const(1).local_set(L_ROUNDUP);
        c.else_();
        c.i32_const(sdg)
            .local_get(L_F)
            .i32_const(1)
            .op(0x6b)
            .op(0x6a)
            .i32_load8_u(0)
            .i32_const(1)
            .op(0x71)
            .local_set(L_ROUNDUP);
        c.end();
        c.end();
        c.end();
        c.end();

        // Copy the kept digits and apply any rounding carry.
        c.i32_const(0).local_set(L_IDX);
        c.block();
        c.loop_();
        c.local_get(L_IDX).local_get(L_F).op(0x4f).br_if(1);
        c.i32_const(sr)
            .local_get(L_IDX)
            .op(0x6a)
            .i32_const(sdg)
            .local_get(L_IDX)
            .op(0x6a)
            .i32_load8_u(0)
            .i32_store8(0);
        c.local_get(L_IDX).i32_const(1).op(0x6a).local_set(L_IDX);
        c.br(0);
        c.end();
        c.end();
        c.local_get(8).local_set(L_CANDINT);
        c.local_get(L_ROUNDUP).if_();
        c.i64_const(1).local_set(L_CARRY);
        c.local_get(L_F).i32_const(1).op(0x6b).local_set(L_IDX);
        c.block();
        c.loop_();
        c.local_get(L_IDX).i32_const(0).op(0x48).br_if(1);
        c.local_get(L_CARRY).op(0x50).br_if(1);
        c.i32_const(sr)
            .local_get(L_IDX)
            .op(0x6a)
            .i32_load8_u(0)
            .i32_const(1)
            .op(0x6a)
            .local_set(L_TMP32);
        c.local_get(L_TMP32).i32_const(10).op(0x46).if_();
        c.i32_const(sr)
            .local_get(L_IDX)
            .op(0x6a)
            .i32_const(0)
            .i32_store8(0);
        c.local_get(L_IDX).i32_const(1).op(0x6b).local_set(L_IDX);
        c.else_();
        c.i32_const(sr)
            .local_get(L_IDX)
            .op(0x6a)
            .local_get(L_TMP32)
            .i32_store8(0);
        c.i64_const(0).local_set(L_CARRY);
        c.end();
        c.br(0);
        c.end();
        c.end();
        c.local_get(L_CARRY).op(0x50).op(0x45).if_();
        c.local_get(L_CANDINT)
            .i64_const(1)
            .op(0x7c)
            .local_set(L_CANDINT);
        c.end();
        c.end();

        // Build D = candint followed by the f fractional digits.
        c.i32_const(sd)
            .local_get(L_CANDINT)
            .call(self.helper_index(Helper::BigSetU64));
        c.i32_const(0).local_set(L_IDX);
        c.block();
        c.loop_();
        c.local_get(L_IDX).local_get(L_F).op(0x4f).br_if(1);
        c.i32_const(sd)
            .i32_const(10)
            .call(self.helper_index(Helper::BigMulSmall));
        c.i32_const(sd)
            .i32_const(sr)
            .local_get(L_IDX)
            .op(0x6a)
            .i32_load8_u(0)
            .call(self.helper_index(Helper::BigAddSmall));
        c.local_get(L_IDX).i32_const(1).op(0x6a).local_set(L_IDX);
        c.br(0);
        c.end();
        c.end();

        // Lower boundary test: D * 2^klow ? Blow * 10^f. When klow is
        // negative the power of two lives on the boundary side, so shift that
        // side instead and compare against D directly.
        c.local_get(L_KLOW).i32_const(0).op(0x4e).if_();
        c.i32_const(sl)
            .i32_const(sd)
            .local_get(L_KLOW)
            .call(self.helper_index(Helper::BigShiftCopy));
        c.i32_const(sl)
            .i32_const(slr)
            .call(self.helper_index(Helper::BigCmp))
            .local_set(L_CMP);
        c.else_();
        c.i32_const(sl)
            .i32_const(slr)
            .i32_const(0)
            .local_get(L_KLOW)
            .op(0x6b)
            .call(self.helper_index(Helper::BigShiftCopy));
        c.i32_const(sd)
            .i32_const(sl)
            .call(self.helper_index(Helper::BigCmp))
            .local_set(L_CMP);
        c.end();
        c.local_get(L_CMP).i32_const(0).op(0x4a).if_();
        c.i32_const(1).local_set(L_ANY);
        c.else_();
        c.local_get(L_CMP)
            .op(0x45)
            .local_get(L_PARITY)
            .op(0x45)
            .op(0x71)
            .local_set(L_ANY);
        c.end();
        // Upper boundary test: D * 2^kup ? Bup * 10^f.
        c.local_get(L_KUP).i32_const(0).op(0x4e).if_();
        c.i32_const(sl)
            .i32_const(sd)
            .local_get(L_KUP)
            .call(self.helper_index(Helper::BigShiftCopy));
        c.i32_const(sl)
            .i32_const(sur)
            .call(self.helper_index(Helper::BigCmp))
            .local_set(L_CMP);
        c.else_();
        c.i32_const(sl)
            .i32_const(sur)
            .i32_const(0)
            .local_get(L_KUP)
            .op(0x6b)
            .call(self.helper_index(Helper::BigShiftCopy));
        c.i32_const(sd)
            .i32_const(sl)
            .call(self.helper_index(Helper::BigCmp))
            .local_set(L_CMP);
        c.end();
        c.local_get(L_CMP).i32_const(0).op(0x48).if_();
        c.i32_const(1).local_set(L_TMP32);
        c.else_();
        c.local_get(L_CMP)
            .op(0x45)
            .local_get(L_PARITY)
            .op(0x45)
            .op(0x71)
            .local_set(L_TMP32);
        c.end();
        c.local_get(L_ANY).local_get(L_TMP32).op(0x71).if_();
        c.i32_const(1).local_set(L_FOUND);
        c.end();
        c.local_get(L_FOUND).op(0x45).if_();
        c.local_get(L_P).local_get(L_PMAX).op(0x48).if_();
        c.i32_const(slr)
            .i32_const(10)
            .call(self.helper_index(Helper::BigMulSmall));
        c.i32_const(sur)
            .i32_const(10)
            .call(self.helper_index(Helper::BigMulSmall));
        c.end();
        c.end();
        c.local_get(L_P).i32_const(1).op(0x6a).local_set(L_P);
        c.br(0);
        c.end();
        c.end();
        c.local_get(L_FOUND).op(0x45).if_();
        self.fail_code(&mut c, "number formatting failed")?;
        c.end();

        // Trim trailing fractional zeros and emit the decimal point only when a
        // nonzero fractional digit remains.
        c.local_get(L_F).local_set(L_GEN);
        c.block();
        c.loop_();
        c.local_get(L_GEN).i32_const(0).op(0x4c).br_if(1);
        c.i32_const(sr)
            .local_get(L_GEN)
            .op(0x6a)
            .i32_const(1)
            .op(0x6b)
            .i32_load8_u(0)
            .br_if(1);
        c.local_get(L_GEN).i32_const(1).op(0x6b).local_set(L_GEN);
        c.br(0);
        c.end();
        c.end();
        c.local_get(L_GEN).i32_const(0).op(0x4a).if_();
        c.local_get(3)
            .local_get(4)
            .op(0x6a)
            .i32_const(46)
            .i32_store8(0);
        c.local_get(4).i32_const(1).op(0x6a).local_set(4);
        c.i32_const(0).local_set(L_IDX);
        c.block();
        c.loop_();
        c.local_get(L_IDX).local_get(L_GEN).op(0x4f).br_if(1);
        c.local_get(3)
            .local_get(4)
            .op(0x6a)
            .local_get(L_IDX)
            .op(0x6a);
        c.i32_const(sr)
            .local_get(L_IDX)
            .op(0x6a)
            .i32_load8_u(0)
            .i32_const(48)
            .op(0x6a);
        c.i32_store8(0);
        c.local_get(L_IDX).i32_const(1).op(0x6a).local_set(L_IDX);
        c.br(0);
        c.end();
        c.end();
        c.local_get(4).local_get(L_GEN).op(0x6a).local_set(4);
        c.end();
        c.end();
        c.local_get(3)
            .local_get(4)
            .call(self.helper_index(Helper::BoxText));
        Ok((locals, c.bytes))
    }

    fn helper_expect_number(&self) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        c.local_get(0).i32_load(0).i32_const(1).op(0x47).if_();
        self.fail_code(&mut c, "type mismatch")?;
        c.end();
        c.local_get(0).f64_load(8);
        Ok((Vec::new(), c.bytes))
    }

    fn helper_init_repeat(&self) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        // param 0 box; local 1 f64 count.
        // A non-number count runs zero turns, matching
        // `value::expect_repeat_count` and the tree-walking interpreter.
        c.local_get(0).i32_load(0).i32_const(1).op(0x47).if_();
        c.i64_const(0).ret();
        c.end();
        c.local_get(0).f64_load(8).op(0x9d).local_set(1);
        // Reject NaN and +/-infinity before truncation and the sign/range
        // comparisons, matching `expect_repeat_count` -> `finite_number`.
        // Without this a NaN would reach the trapping `i64.trunc_f64_s`.
        c.local_get(1)
            .call(self.helper_index(Helper::RequireFinite));
        c.local_get(1).f64_const(0.0).op(0x65).if_();
        c.i64_const(0).ret();
        c.end();
        c.local_get(1)
            .f64_const(9_223_372_036_854_775_808.0)
            .op(0x66)
            .if_();
        c.i64_const(i64::MAX).ret();
        c.end();
        c.local_get(1).op(0xb0);
        Ok((vec![(1, F64)], c.bytes))
    }

    fn helper_range_has_next(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // Same policy as `value::range_has_next`: a negative step counts down
        // and a zero step is not special-cased; the loop iteration guard stops
        // a zero-step range.
        c.local_get(2).f64_const(0.0).op(0x63).if_();
        c.local_get(0).local_get(1).op(0x66).ret();
        c.end();
        c.local_get(0).local_get(1).op(0x65);
        (Vec::new(), c.bytes)
    }

    fn helper_require_finite(&self) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        c.local_get(0)
            .op(0x99)
            .f64_const(f64::INFINITY)
            .op(0x63)
            .op(0x45)
            .if_();
        self.fail_code(&mut c, "number is not a finite number")?;
        c.end();
        Ok((Vec::new(), c.bytes))
    }

    fn helper_exit_code(&self) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        // param 0 box; local 1 f64 n.
        c.local_get(0).i32_load(0).i32_const(1).op(0x47).if_();
        self.fail_code(&mut c, "sys.exit requires a number")?;
        c.end();
        c.local_get(0).f64_load(8).local_set(1);
        // Reject NaN and +/-infinity exactly as `helper_require_finite` does.
        c.local_get(1)
            .op(0x99)
            .f64_const(f64::INFINITY)
            .op(0x63)
            .op(0x45)
            .if_();
        self.fail_code(&mut c, "sys.exit requires a finite number")?;
        c.end();
        // `sys.exit` accepts only whole-number statuses, matching the runtime.
        c.local_get(1).local_get(1).op(0x9d).op(0x61).op(0x45).if_();
        self.fail_code(&mut c, "sys.exit requires a whole number")?;
        c.end();
        c.local_get(1).f64_const(-2_147_483_648.0).op(0x63).if_();
        self.fail_code(&mut c, "sys.exit code out of range")?;
        c.end();
        c.local_get(1).f64_const(2_147_483_647.0).op(0x64).if_();
        self.fail_code(&mut c, "sys.exit code out of range")?;
        c.end();
        c.local_get(1).op(0xaa);
        Ok((vec![(1, F64)], c.bytes))
    }

    fn helper_ensure_bound(&self) -> EmitResult<HelperBody> {
        let mut c = Code::new();
        c.local_get(0).i32_load(0).i32_const(4).op(0x46).if_();
        self.fail_code(&mut c, "uninitialized variable")?;
        c.end();
        c.local_get(0);
        Ok((Vec::new(), c.bytes))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NameLocation {
    Param(u32),
    Local(u32),
    Global(u32),
}

struct LoopPlan {
    site: LoopSite,
    get_range_pc: Option<u32>,
    get_range_aux: u32,
    var_name: Option<String>,
    var_local: Option<u32>,
    remaining_local: Option<u32>,
    current_local: Option<u32>,
    end_local: Option<u32>,
    step_local: Option<u32>,
    iterations_local: u32,
}

struct BlockPlan {
    locals: Vec<(u32, u8)>,
    /// Wasm locals that hold Redblue variable bindings (per-turn loop
    /// variables). They are seeded to `UNBOUND_BOX` in the prologue so a read
    /// before their first binding reports the same uninitialized-variable
    /// failure as the VMs instead of dereferencing a zero address.
    unbound_locals: Vec<u32>,
    pc_local: u32,
    tmp_i32: [u32; 4],
    stack_base: u32,
    depths: Vec<Option<u32>>,
    loops: Vec<LoopPlan>,
    arity: u32,
}

fn alloc_local(locals: &mut Vec<(u32, u8)>, next: &mut u32, ty: u8) -> u32 {
    let index = *next;
    *next += 1;
    locals.push((1, ty));
    index
}

fn set_depth(
    depths: &mut [Option<u32>],
    queue: &mut VecDeque<(u32, u32)>,
    pc: u32,
    depth: u32,
) -> EmitResult<()> {
    let Some(slot) = depths.get_mut(pc as usize) else {
        return Err(WasmEmitError::new(format!(
            "bytecode jumps to instruction {pc}, past the end of the block"
        )));
    };
    match *slot {
        Some(existing) if existing != depth => Err(WasmEmitError::new(format!(
            "bytecode reaches instruction {pc} with inconsistent operand stack depths {existing} and {depth}"
        ))),
        Some(_) => Ok(()),
        None => {
            *slot = Some(depth);
            queue.push_back((pc, depth));
            Ok(())
        }
    }
}

impl Emitter {
    fn validate(&self) -> EmitResult<()> {
        self.plan_block(&self.chunk.main)?;
        for block in &self.user_blocks {
            self.plan_block(block)?;
        }
        Ok(())
    }

    fn unsupported_opcode(&self, instruction: Instruction) -> WasmEmitError {
        let op = instruction.opcode;
        let feature = match op {
            Opcode::LoadProperty => "records and property access",
            Opcode::SetProperty => "records and property assignment",
            Opcode::Index => "lists and indexing",
            Opcode::BuildList => "list construction",
            Opcode::BuildRecord => "record construction",
            Opcode::In => "membership tests over dynamic containers",
            Opcode::DefMethod => "object methods",
            Opcode::DefObject => "object declarations",
            Opcode::DefField => "object fields",
            Opcode::Try => "exceptions and try/catch",
            Opcode::Import => "module imports",
            Opcode::Test => "test blocks",
            Opcode::Expect => "expect assertions",
            Opcode::Module => "module declarations",
            Opcode::Export => "module exports",
            Opcode::MightFail => "might-fail recovery",
            Opcode::Match => "pattern matching",
            Opcode::EndMatch => "pattern matching",
            Opcode::MatchFail => "pattern matching",
            Opcode::GetIter => "dynamic iterators over lists",
            _ => "dynamic runtime feature",
        };
        WasmEmitError::new(format!(
            "WebAssembly emitter does not support bytecode opcode {} ({feature})",
            op.name()
        ))
    }

    fn check_instruction_supported(
        &self,
        block: &Block,
        instruction: Instruction,
        pc: usize,
    ) -> EmitResult<()> {
        let op = instruction.opcode;
        match op {
            Opcode::Nop
            | Opcode::PushConst
            | Opcode::Pop
            | Opcode::Load
            | Opcode::Store
            | Opcode::Say
            | Opcode::Print
            | Opcode::BuildText
            | Opcode::Add
            | Opcode::Sub
            | Opcode::Mul
            | Opcode::Div
            | Opcode::Mod
            | Opcode::Equal
            | Opcode::NotEqual
            | Opcode::Less
            | Opcode::LessEqual
            | Opcode::Greater
            | Opcode::GreaterEqual
            | Opcode::And
            | Opcode::Or
            | Opcode::Neg
            | Opcode::Not
            | Opcode::Return
            | Opcode::Break
            | Opcode::Skip
            | Opcode::Jump
            | Opcode::JumpIfFalse
            | Opcode::GetRange
            | Opcode::DefFunction
            | Opcode::DeclareConst
            | Opcode::Drop
            | Opcode::AddInt
            | Opcode::AddNum => {}
            Opcode::Call => {
                let name = constant_text(&self.chunk, instruction.arg)?;
                if !self.user_indices.contains_key(name) {
                    return Err(WasmEmitError::new(format!(
                        "WebAssembly emitter does not support bytecode opcode CALL to '{}' (only direct calls to Redblue functions are supported; builtins and modules are unsupported)",
                        name
                    )));
                }
            }
            Opcode::CallMethod => {
                let dotted = constant_text(&self.chunk, instruction.arg)?;
                if dotted != "sys.exit" || instruction.aux != 1 {
                    return Err(WasmEmitError::new(format!(
                        "WebAssembly emitter does not support bytecode opcode CALL_METHOD '{}' with {} argument(s) (only sys.exit(code) is supported)",
                        dotted, instruction.aux
                    )));
                }
            }
            Opcode::GetIter => {
                return Err(WasmEmitError::new(
                    "WebAssembly emitter does not support bytecode opcode GET_ITER (iteration over lists is a dynamic runtime feature)",
                ));
            }
            _ => return Err(self.unsupported_opcode(instruction)),
        }
        match op {
            Opcode::PushConst => {
                if instruction.arg as usize >= self.chunk.constants.len() {
                    return Err(WasmEmitError::new(format!(
                        "PUSH_CONST names constant {}, but the pool has only {} entries",
                        instruction.arg,
                        self.chunk.constants.len()
                    )));
                }
                if self.constant_boxes[instruction.arg as usize].is_none() {
                    return Err(WasmEmitError::new(
                        "WebAssembly emitter does not support pushing a pattern constant",
                    ));
                }
            }
            Opcode::Load | Opcode::Store | Opcode::DeclareConst | Opcode::Drop => {
                let name = constant_text(&self.chunk, instruction.arg)?;
                if op == Opcode::Load && self.user_indices.contains_key(name) {
                    return Err(WasmEmitError::new(format!(
                        "WebAssembly emitter does not support bytecode opcode LOAD of function '{}' (first-class function values are unsupported)",
                        name
                    )));
                }
            }
            Opcode::GetRange => {
                if !(1..=3).contains(&instruction.aux) {
                    return Err(WasmEmitError::new(format!(
                        "WebAssembly emitter does not support bytecode opcode GET_RANGE with {} operands",
                        instruction.aux
                    )));
                }
            }
            Opcode::DefFunction => {
                let Some(child) = block.blocks.get(instruction.arg as usize) else {
                    return Err(WasmEmitError::new(format!(
                        "DEF_FUNCTION names child block {}, which does not exist",
                        instruction.arg
                    )));
                };
                if child.kind != BlockKind::Function {
                    return Err(WasmEmitError::new(format!(
                        "DEF_FUNCTION at instruction {pc} names a {} block instead of a function",
                        child.kind.name()
                    )));
                }
                // A named `to f ... end` declaration emits DEF_FUNCTION
                // immediately followed by STORE f; that declaration form is
                // accepted because direct calls lower to wasm functions and
                // LOAD of a function name is refused. Any other use produces a
                // first-class function value, which the scalar subset does not
                // support, so refuse it instead of letting NOTHING flow on.
                let declares_function = block
                    .code
                    .get(pc + 1)
                    .filter(|next| next.opcode == Opcode::Store)
                    .and_then(|next| constant_text(&self.chunk, next.arg).ok())
                    .is_some_and(|name| name == child.name);
                if !declares_function {
                    return Err(WasmEmitError::new(
                        "WebAssembly emitter does not support bytecode opcode DEF_FUNCTION producing a first-class function value (first-class function values are unsupported)",
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn check_block_supported(&self, block: &Block) -> EmitResult<Vec<LoopSite>> {
        let sites = loop_sites(block);
        for (pc, instruction) in block.code.iter().enumerate() {
            self.check_instruction_supported(block, *instruction, pc)?;
        }
        for site in &sites {
            if !site.iterator {
                continue;
            }
            let Some(store) = block.code.get(site.top as usize) else {
                return Err(WasmEmitError::new(
                    "malformed bytecode: iterator loop top lies past the end of the block",
                ));
            };
            if store.opcode != Opcode::Store {
                return Err(WasmEmitError::new(format!(
                    "WebAssembly emitter requires an iterator loop to start at STORE, found {} at instruction {}",
                    store.opcode.name(),
                    site.top
                )));
            }
            constant_text(&self.chunk, store.arg)?;
            let Some(previous) = site
                .top
                .checked_sub(1)
                .and_then(|at| block.code.get(at as usize))
            else {
                return Err(WasmEmitError::new(format!(
                    "iterator loop at instruction {} has no preceding GET_RANGE",
                    site.top
                )));
            };
            if previous.opcode != Opcode::GetRange {
                return Err(WasmEmitError::new(format!(
                    "WebAssembly emitter does not support iterator loop at instruction {} opened by {} (only GET_RANGE loops are supported)",
                    site.top,
                    previous.opcode.name()
                )));
            }
        }
        Ok(sites)
    }

    fn find_loop_at(&self, plan: &BlockPlan, pc: u32) -> Option<usize> {
        plan.loops
            .iter()
            .enumerate()
            .filter(|(_, lp)| lp.site.top <= pc && pc <= lp.site.back_edge)
            .max_by_key(|(_, lp)| lp.site.top)
            .map(|(index, _)| index)
    }

    fn find_iter_top(&self, plan: &BlockPlan, pc: u32) -> Option<usize> {
        plan.loops
            .iter()
            .position(|lp| lp.site.iterator && lp.site.top == pc)
    }

    fn resolve_name(
        &self,
        block: &Block,
        plan: &BlockPlan,
        pc: u32,
        name: &str,
    ) -> EmitResult<NameLocation> {
        // Resolution order matches the bytecode VM's live scope stack: the
        // innermost iterator turn scope is pushed above the function parameter
        // scope, so a `for each` variable shadows a same-named parameter (and a
        // parameter shadows a program global). Every parameter and loop binder
        // is a wasm local of its own, so nested and recursive calls each get a
        // fresh frame slot rather than sharing a module global.
        let mut active: Option<&LoopPlan> = None;
        for lp in &plan.loops {
            if !lp.site.iterator {
                continue;
            }
            if pc > lp.site.top
                && pc <= lp.site.back_edge
                && lp.var_name.as_deref() == Some(name)
                && active.is_none_or(|current| lp.site.top > current.site.top)
            {
                active = Some(lp);
            }
        }
        if let Some(lp) = active {
            if let Some(local) = lp.var_local {
                return Ok(NameLocation::Local(local));
            }
        }
        if let Some(position) = block.params.iter().position(|param| param == name) {
            if position < plan.arity as usize {
                return Ok(NameLocation::Param(position as u32));
            }
        }
        // A `set` inside a function that is neither a parameter nor a loop
        // binder writes the program-level binding in both VMs (see
        // tests/closure_capture_test.rs and SPEC.md's scope rules), so those
        // names live in module globals.
        if let Some(global) = self.var_globals.get(name) {
            return Ok(NameLocation::Global(*global));
        }
        Err(WasmEmitError::new(format!(
            "WebAssembly emitter cannot resolve variable '{name}' at instruction {pc}"
        )))
    }

    fn plan_block(&self, block: &Block) -> EmitResult<BlockPlan> {
        if block.params.len() != block.arity as usize {
            return Err(WasmEmitError::new(format!(
                "block '{}' declares arity {} but {} parameter names",
                block.name,
                block.arity,
                block.params.len()
            )));
        }
        let sites = self.check_block_supported(block)?;
        let length = block.code.len();
        let mut depths: Vec<Option<u32>> = vec![None; length + 1];
        let mut queue: VecDeque<(u32, u32)> = VecDeque::new();
        set_depth(&mut depths, &mut queue, 0, 0)?;
        while let Some((pc, depth)) = queue.pop_front() {
            if pc as usize >= length {
                continue;
            }
            let instruction = block.code[pc as usize];
            let op = instruction.opcode;
            let mut pop = 0u32;
            let mut push = 0u32;
            let mut next_depth: Option<u32> = None;
            let mut jump_false_target = false;
            let mut is_jump = false;
            let mut is_terminator = false;
            let mut iterator_top_exit: Option<u32> = None;
            match op {
                Opcode::Nop | Opcode::Drop => {}
                Opcode::PushConst | Opcode::Load | Opcode::DefFunction => push = 1,
                Opcode::Pop | Opcode::Say | Opcode::Print | Opcode::DeclareConst => pop = 1,
                Opcode::Store => {
                    if self.find_iter_top_from_sites(&sites, pc).is_some() {
                        iterator_top_exit = sites
                            .iter()
                            .find(|site| site.iterator && site.top == pc)
                            .map(|site| site.exit);
                    } else {
                        pop = 1;
                    }
                }
                Opcode::BuildText => {
                    pop = instruction.arg;
                    push = 1;
                }
                Opcode::Add
                | Opcode::Sub
                | Opcode::Mul
                | Opcode::Div
                | Opcode::Mod
                | Opcode::Equal
                | Opcode::NotEqual
                | Opcode::Less
                | Opcode::LessEqual
                | Opcode::Greater
                | Opcode::GreaterEqual
                | Opcode::And
                | Opcode::Or
                | Opcode::AddInt
                | Opcode::AddNum => {
                    pop = 2;
                    push = 1;
                }
                Opcode::Neg | Opcode::Not => {
                    pop = 1;
                    push = 1;
                }
                Opcode::Call => {
                    pop = instruction.aux;
                    push = 1;
                }
                Opcode::CallMethod => {
                    // Only sys.exit(code), which never returns.
                    pop = 1;
                    is_terminator = true;
                }
                Opcode::Return => {
                    pop = 1;
                    is_terminator = true;
                }
                Opcode::Break => {
                    let Some(loop_index) = self.find_loop_at_sites(&sites, pc) else {
                        return Err(WasmEmitError::new(format!(
                            "bytecode BREAK at instruction {pc} is not inside a loop"
                        )));
                    };
                    let exit = sites[loop_index].exit;
                    set_depth(&mut depths, &mut queue, exit, depth)?;
                    is_terminator = true;
                }
                Opcode::Skip => {
                    let Some(loop_index) = self.find_loop_at_sites(&sites, pc) else {
                        return Err(WasmEmitError::new(format!(
                            "bytecode SKIP at instruction {pc} is not inside a loop"
                        )));
                    };
                    let top = sites[loop_index].top;
                    set_depth(&mut depths, &mut queue, top, depth)?;
                    is_terminator = true;
                }
                Opcode::Jump => {
                    is_jump = true;
                }
                Opcode::JumpIfFalse => {
                    pop = 1;
                    jump_false_target = true;
                }
                Opcode::GetRange => {
                    pop = instruction.aux;
                }
                _ => {}
            }
            if depth < pop {
                return Err(WasmEmitError::new(format!(
                    "bytecode opcode {} at instruction {pc} pops {pop} value(s) but the operand stack has only {depth}",
                    op.name()
                )));
            }
            if !is_jump && !jump_false_target && !is_terminator {
                next_depth = Some(depth - pop + push);
            }
            if let Some(out) = next_depth {
                if (pc as usize) < length {
                    set_depth(&mut depths, &mut queue, pc + 1, out)?;
                }
                if let Some(exit) = iterator_top_exit {
                    set_depth(&mut depths, &mut queue, exit, out)?;
                }
            }
            if is_jump {
                let target = instruction.arg;
                set_depth(&mut depths, &mut queue, target, depth)?;
            }
            if jump_false_target {
                let out = depth - pop;
                if (pc as usize) < length {
                    set_depth(&mut depths, &mut queue, pc + 1, out)?;
                }
                set_depth(&mut depths, &mut queue, instruction.arg, out)?;
            }
        }
        let max_depth = depths.iter().filter_map(|depth| *depth).max().unwrap_or(0);

        let mut locals = Vec::new();
        let mut next_local = block.arity;
        let pc_local = alloc_local(&mut locals, &mut next_local, I32);
        let tmp_i32 = [
            alloc_local(&mut locals, &mut next_local, I32),
            alloc_local(&mut locals, &mut next_local, I32),
            alloc_local(&mut locals, &mut next_local, I32),
            alloc_local(&mut locals, &mut next_local, I32),
        ];
        let stack_base = next_local;
        for _ in 0..max_depth {
            alloc_local(&mut locals, &mut next_local, I32);
        }

        let mut loops = Vec::with_capacity(sites.len());
        let mut unbound_locals = Vec::new();
        for site in &sites {
            let mut lp = LoopPlan {
                site: *site,
                get_range_pc: None,
                get_range_aux: 0,
                var_name: None,
                var_local: None,
                remaining_local: None,
                current_local: None,
                end_local: None,
                step_local: None,
                iterations_local: 0,
            };
            if site.iterator {
                let top_instruction = &block.code[site.top as usize];
                lp.var_name = Some(constant_text(&self.chunk, top_instruction.arg)?.to_string());
                let previous = &block.code[(site.top - 1) as usize];
                lp.get_range_pc = Some(site.top - 1);
                lp.get_range_aux = previous.aux;
            }
            loops.push(lp);
        }
        for lp in &mut loops {
            lp.iterations_local = alloc_local(&mut locals, &mut next_local, I32);
            if !lp.site.iterator {
                continue;
            }
            let var_local = alloc_local(&mut locals, &mut next_local, I32);
            lp.var_local = Some(var_local);
            unbound_locals.push(var_local);
            if lp.get_range_pc.is_some() {
                if lp.get_range_aux == 1 {
                    lp.remaining_local = Some(alloc_local(&mut locals, &mut next_local, I64));
                } else {
                    lp.current_local = Some(alloc_local(&mut locals, &mut next_local, F64));
                    lp.end_local = Some(alloc_local(&mut locals, &mut next_local, F64));
                    lp.step_local = Some(alloc_local(&mut locals, &mut next_local, F64));
                }
            }
        }
        Ok(BlockPlan {
            locals,
            unbound_locals,
            pc_local,
            tmp_i32,
            stack_base,
            depths,
            loops,
            arity: block.arity,
        })
    }

    fn find_iter_top_from_sites(&self, sites: &[LoopSite], pc: u32) -> Option<usize> {
        sites
            .iter()
            .position(|site| site.iterator && site.top == pc)
    }

    fn find_loop_at_sites(&self, sites: &[LoopSite], pc: u32) -> Option<usize> {
        sites
            .iter()
            .enumerate()
            .filter(|(_, site)| site.top <= pc && pc <= site.back_edge)
            .max_by_key(|(_, site)| site.top)
            .map(|(index, _)| index)
    }
}

impl Emitter {
    fn emit_user_functions(&mut self) -> EmitResult<()> {
        for ordinal in 0..self.user_blocks.len() {
            let block = self.user_blocks[ordinal].clone();
            let plan = self.plan_block(&block)?;
            let body = self.compile_block_body(&block, &plan)?;
            let index = HELPER_COUNT as usize + ordinal;
            self.funcs[index].locals = plan.locals.clone();
            self.funcs[index].body = body;
        }
        Ok(())
    }

    fn emit_entry_points(&mut self) -> EmitResult<()> {
        let main_block = self.chunk.main.clone();
        let main_plan = self.plan_block(&main_block)?;
        let main_body = self.compile_block_body(&main_block, &main_plan)?;
        let main_index = HELPER_COUNT as usize + self.user_blocks.len();
        self.funcs[main_index].locals = main_plan.locals;
        self.funcs[main_index].body = main_body;

        let mut wrapper = Code::new();
        wrapper.call(self.main_internal_idx);
        self.funcs[(self.main_wrapper_idx - self.import_count) as usize].body = wrapper.bytes;

        let mut start = Code::new();
        start.call(self.main_wrapper_idx);
        start.drop_();
        self.funcs[(self.start_wrapper_idx - self.import_count) as usize].body = start.bytes;
        Ok(())
    }

    fn compile_block_body(&self, block: &Block, plan: &BlockPlan) -> EmitResult<Vec<u8>> {
        // Only user functions are frames. Top-level `main` runs outside the
        // call-depth counter, exactly as it does in the tree-walking
        // interpreter and the bytecode VM, so entering the program never costs
        // one of the `MAX_CALL_DEPTH` user frames.
        let is_function = block.kind == BlockKind::Function;
        let mut c = Code::new();
        if is_function {
            self.emit_enter_call(&mut c)?;
        }
        c.i32_const(0).local_set(plan.pc_local);
        for local in &plan.unbound_locals {
            c.i32_const(UNBOUND_BOX as i32).local_set(*local);
        }
        c.loop_();
        for (pc, instruction) in block.code.iter().enumerate() {
            let Some(depth) = plan.depths.get(pc).copied().flatten() else {
                continue;
            };
            c.local_get(plan.pc_local);
            c.i32_const(pc as i32);
            c.op(0x46);
            c.if_();
            self.emit_instruction(&mut c, block, plan, *instruction, pc as u32, depth)?;
            c.end();
        }
        if is_function {
            self.emit_leave_call(&mut c);
        }
        c.i32_const(0).ret();
        c.end();
        c.unreachable();
        Ok(c.bytes)
    }

    fn emit_enter_call(&self, c: &mut Code) -> EmitResult<()> {
        // `0x4e` is `i32.ge_s`: fail once the active depth is already at the
        // cap, then increment. The tree-walking interpreter and bytecode VM
        // charge only user-function calls (`call_depth >= max_call_depth`
        // before incrementing), and `main` starts at depth zero; with the same
        // rule here all three engines admit exactly `MAX_CALL_DEPTH` active
        // user-function frames.
        c.global_get(CALL_DEPTH_GLOBAL);
        c.i32_const(crate::MAX_CALL_DEPTH as i32);
        c.op(0x4e);
        c.if_();
        self.fail_code(c, "call depth exceeded")?;
        c.end();
        c.global_get(CALL_DEPTH_GLOBAL);
        c.i32_const(1);
        c.op(0x6a);
        c.global_set(CALL_DEPTH_GLOBAL);
        Ok(())
    }

    fn emit_leave_call(&self, c: &mut Code) {
        c.global_get(CALL_DEPTH_GLOBAL);
        c.i32_const(1);
        c.op(0x6b);
        c.global_set(CALL_DEPTH_GLOBAL);
    }

    fn emit_charge_iteration(&self, c: &mut Code, counter: u32) -> EmitResult<()> {
        // `0x4e` is `i32.ge_s`: fail once the counter already reached the cap,
        // then increment, matching `charge_iteration`/`charge_loop`'s `>=`
        // check so exactly `MAX_ITERATIONS` turns are permitted.
        c.local_get(counter);
        c.i32_const(crate::MAX_ITERATIONS as i32);
        c.op(0x4e);
        c.if_();
        self.fail_code(c, "iteration guard exceeded")?;
        c.end();
        c.local_get(counter);
        c.i32_const(1);
        c.op(0x6a);
        c.local_set(counter);
        Ok(())
    }

    fn stack_local(plan: &BlockPlan, offset: u32) -> u32 {
        plan.stack_base + offset
    }

    fn set_pc_and_loop(&self, c: &mut Code, plan: &BlockPlan, target: u32) {
        c.i32_const(target as i32).local_set(plan.pc_local);
        c.br(1);
    }

    fn emit_instruction(
        &self,
        c: &mut Code,
        block: &Block,
        plan: &BlockPlan,
        instruction: Instruction,
        pc: u32,
        depth: u32,
    ) -> EmitResult<()> {
        let op = instruction.opcode;
        let next_pc = pc + 1;
        match op {
            Opcode::Nop | Opcode::Pop => {
                if let Some(loop_index) = self.repeat_until_loop_at_top(plan, block, pc) {
                    self.emit_charge_iteration(c, plan.loops[loop_index].iterations_local)?;
                }
                self.set_pc_and_loop(c, plan, next_pc);
            }
            Opcode::PushConst => {
                let offset = self
                    .constant_boxes
                    .get(instruction.arg as usize)
                    .copied()
                    .flatten()
                    .ok_or_else(|| {
                        WasmEmitError::new(format!(
                            "bytecode constant {} cannot be pushed",
                            instruction.arg
                        ))
                    })?;
                c.i32_const(offset as i32)
                    .local_set(Self::stack_local(plan, depth));
                self.set_pc_and_loop(c, plan, next_pc);
            }
            Opcode::Load => {
                let name = constant_text(&self.chunk, instruction.arg)?;
                let location = self.resolve_name(block, plan, pc, name)?;
                match location {
                    NameLocation::Param(index) | NameLocation::Local(index) => {
                        c.local_get(index);
                    }
                    NameLocation::Global(index) => {
                        c.global_get(index);
                    }
                }
                c.call(self.helper_index(Helper::EnsureBound));
                c.local_set(Self::stack_local(plan, depth));
                self.set_pc_and_loop(c, plan, next_pc);
            }
            Opcode::Store | Opcode::DeclareConst => {
                if let Some(loop_index) = self.find_iter_top(plan, pc) {
                    self.emit_loop_bind(c, plan, loop_index)?;
                    return Ok(());
                }
                let name = constant_text(&self.chunk, instruction.arg)?;
                let location = self.resolve_name(block, plan, pc, name)?;
                c.local_get(Self::stack_local(plan, depth - 1));
                match location {
                    NameLocation::Param(index) | NameLocation::Local(index) => {
                        c.local_set(index);
                    }
                    NameLocation::Global(index) => {
                        c.global_set(index);
                    }
                }
                self.set_pc_and_loop(c, plan, next_pc);
            }
            Opcode::Drop => {
                let name = constant_text(&self.chunk, instruction.arg)?;
                let location = self.resolve_name(block, plan, pc, name)?;
                c.i32_const(UNBOUND_BOX as i32);
                match location {
                    NameLocation::Param(index) | NameLocation::Local(index) => {
                        c.local_set(index);
                    }
                    NameLocation::Global(index) => {
                        c.global_set(index);
                    }
                }
                self.set_pc_and_loop(c, plan, next_pc);
            }
            Opcode::Say | Opcode::Print => {
                c.local_get(Self::stack_local(plan, depth - 1));
                c.call(if op == Opcode::Say {
                    self.helper_index(Helper::SayValue)
                } else {
                    self.helper_index(Helper::PrintValue)
                });
                self.set_pc_and_loop(c, plan, next_pc);
            }
            Opcode::BuildText => {
                let count = instruction.arg;
                if count == 0 {
                    let (ptr, len) = self.string_ref("")?;
                    c.i32_const(ptr as i32)
                        .i32_const(len as i32)
                        .call(self.helper_index(Helper::BoxText))
                        .local_set(Self::stack_local(plan, depth));
                } else {
                    for part in 0..count {
                        if part == 0 {
                            c.local_get(Self::stack_local(plan, depth - count));
                            c.call(self.helper_index(Helper::ToText));
                            c.local_set(plan.tmp_i32[0]);
                        } else {
                            c.local_get(plan.tmp_i32[0]);
                            c.local_get(Self::stack_local(plan, depth - count + part));
                            c.call(self.helper_index(Helper::ToText));
                            c.call(self.helper_index(Helper::ConcatText));
                            c.local_set(plan.tmp_i32[0]);
                        }
                    }
                    c.local_get(plan.tmp_i32[0])
                        .local_set(Self::stack_local(plan, depth - count));
                }
                self.set_pc_and_loop(c, plan, next_pc);
            }
            Opcode::Add
            | Opcode::AddInt
            | Opcode::AddNum
            | Opcode::Sub
            | Opcode::Mul
            | Opcode::Div
            | Opcode::Mod
            | Opcode::Equal
            | Opcode::NotEqual
            | Opcode::Less
            | Opcode::LessEqual
            | Opcode::Greater
            | Opcode::GreaterEqual
            | Opcode::And
            | Opcode::Or => {
                let helper = match op {
                    Opcode::Add | Opcode::AddInt | Opcode::AddNum => Helper::AddValue,
                    Opcode::Sub => Helper::SubValue,
                    Opcode::Mul => Helper::MulValue,
                    Opcode::Div => Helper::DivValue,
                    Opcode::Mod => Helper::ModValue,
                    Opcode::Equal => Helper::EqValue,
                    Opcode::NotEqual => Helper::NeValue,
                    Opcode::Less => Helper::LtValue,
                    Opcode::LessEqual => Helper::LeValue,
                    Opcode::Greater => Helper::GtValue,
                    Opcode::GreaterEqual => Helper::GeValue,
                    Opcode::And => Helper::AndValue,
                    _ => Helper::OrValue,
                };
                c.local_get(Self::stack_local(plan, depth - 2));
                c.local_get(Self::stack_local(plan, depth - 1));
                c.call(self.helper_index(helper));
                c.local_set(Self::stack_local(plan, depth - 2));
                self.set_pc_and_loop(c, plan, next_pc);
            }
            Opcode::Neg | Opcode::Not => {
                c.local_get(Self::stack_local(plan, depth - 1));
                c.call(if op == Opcode::Neg {
                    self.helper_index(Helper::NegValue)
                } else {
                    self.helper_index(Helper::NotValue)
                });
                c.local_set(Self::stack_local(plan, depth - 1));
                self.set_pc_and_loop(c, plan, next_pc);
            }
            Opcode::Call => {
                let name = constant_text(&self.chunk, instruction.arg)?;
                let ordinal = *self.user_indices.get(name).ok_or_else(|| {
                    WasmEmitError::new(format!(
                        "WebAssembly emitter does not support bytecode opcode CALL to '{name}'"
                    ))
                })?;
                let arg_count = instruction.aux;
                for argument in 0..arg_count {
                    c.local_get(Self::stack_local(plan, depth - arg_count + argument));
                }
                c.call(user_wasm_index(self.import_count, ordinal));
                c.local_set(Self::stack_local(plan, depth - arg_count));
                self.set_pc_and_loop(c, plan, next_pc);
            }
            Opcode::CallMethod => {
                let dotted = constant_text(&self.chunk, instruction.arg)?;
                if dotted != "sys.exit" || instruction.aux != 1 {
                    return Err(WasmEmitError::new(format!(
                        "WebAssembly emitter does not support bytecode opcode CALL_METHOD '{dotted}'"
                    )));
                }
                let exit_import = match self.target {
                    WasmTarget::UnknownUnknown => self.import_index(ImportKind::Exit)?,
                    WasmTarget::Wasip1 => self.import_index(ImportKind::ProcExit)?,
                };
                c.local_get(Self::stack_local(plan, depth - 1));
                c.call(self.helper_index(Helper::ExitCode));
                c.call(exit_import);
                c.unreachable();
            }
            Opcode::Return => {
                c.local_get(Self::stack_local(plan, depth - 1));
                if block.kind == BlockKind::Function {
                    self.emit_leave_call(c);
                }
                c.ret();
            }
            Opcode::Break | Opcode::Skip => {
                let loop_index = self.find_loop_at(plan, pc).ok_or_else(|| {
                    WasmEmitError::new(format!(
                        "bytecode {} at instruction {pc} is not inside a loop",
                        op.name()
                    ))
                })?;
                let target = if op == Opcode::Break {
                    // Leaving a loop discards its VM loop entry, so a later
                    // entry into the same statement starts at zero again. A
                    // `while` has no opening instruction that resets its
                    // counter (unlike `GET_RANGE`), so reset it on `break` too.
                    c.i32_const(0)
                        .local_set(plan.loops[loop_index].iterations_local);
                    plan.loops[loop_index].site.exit
                } else {
                    plan.loops[loop_index].site.top
                };
                self.set_pc_and_loop(c, plan, target);
            }
            Opcode::Jump => {
                self.set_pc_and_loop(c, plan, instruction.arg);
            }
            Opcode::JumpIfFalse => {
                c.local_get(Self::stack_local(plan, depth - 1));
                c.call(self.helper_index(Helper::Truthy));
                if let Some(loop_index) =
                    self.while_condition_loop(plan, block, pc, instruction.arg)
                {
                    let counter = plan.loops[loop_index].iterations_local;
                    c.if_();
                    self.emit_charge_iteration(c, counter)?;
                    c.i32_const(next_pc as i32).local_set(plan.pc_local);
                    c.else_();
                    c.i32_const(0).local_set(counter);
                    c.i32_const(instruction.arg as i32).local_set(plan.pc_local);
                    c.end();
                } else if let Some(loop_index) =
                    self.repeat_until_exit_loop(plan, block, pc, instruction.arg)
                {
                    let counter = plan.loops[loop_index].iterations_local;
                    c.if_();
                    c.i32_const(0).local_set(counter);
                    c.i32_const(next_pc as i32).local_set(plan.pc_local);
                    c.else_();
                    c.i32_const(instruction.arg as i32).local_set(plan.pc_local);
                    c.end();
                } else {
                    c.if_();
                    c.i32_const(next_pc as i32).local_set(plan.pc_local);
                    c.else_();
                    c.i32_const(instruction.arg as i32).local_set(plan.pc_local);
                    c.end();
                }
                c.br(1);
            }
            Opcode::GetRange => {
                let loop_index = plan
                    .loops
                    .iter()
                    .position(|lp| lp.get_range_pc == Some(pc))
                    .ok_or_else(|| {
                        WasmEmitError::new(format!(
                            "bytecode GET_RANGE at instruction {pc} does not open a loop"
                        ))
                    })?;
                let lp = &plan.loops[loop_index];
                c.i32_const(0).local_set(lp.iterations_local);
                if instruction.aux == 1 {
                    let remaining = lp.remaining_local.ok_or_else(|| {
                        WasmEmitError::new("repeat loop is missing its counter local")
                    })?;
                    c.local_get(Self::stack_local(plan, depth - 1));
                    c.call(self.helper_index(Helper::InitRepeat));
                    c.local_set(remaining);
                } else {
                    let current = lp.current_local.ok_or_else(|| {
                        WasmEmitError::new("range loop is missing its current local")
                    })?;
                    let end = lp
                        .end_local
                        .ok_or_else(|| WasmEmitError::new("range loop is missing its end local"))?;
                    let step_local = lp.step_local.ok_or_else(|| {
                        WasmEmitError::new("range loop is missing its step local")
                    })?;
                    if instruction.aux == 2 {
                        c.local_get(Self::stack_local(plan, depth - 2));
                        c.call(self.helper_index(Helper::ExpectNumber));
                        c.local_set(current);
                        c.local_get(Self::stack_local(plan, depth - 1));
                        c.call(self.helper_index(Helper::ExpectNumber));
                        c.local_set(end);
                        c.f64_const(1.0).local_set(step_local);
                    } else {
                        c.local_get(Self::stack_local(plan, depth - 3));
                        c.call(self.helper_index(Helper::ExpectNumber));
                        c.local_set(current);
                        c.local_get(Self::stack_local(plan, depth - 2));
                        c.call(self.helper_index(Helper::ExpectNumber));
                        c.local_set(end);
                        c.local_get(Self::stack_local(plan, depth - 1));
                        c.call(self.helper_index(Helper::ExpectNumber));
                        c.local_set(step_local);
                    }
                }
                self.set_pc_and_loop(c, plan, next_pc);
            }
            Opcode::DefFunction => {
                // Validation admits only the declaration form (`DEF_FUNCTION`
                // followed by `STORE` under the same name), whose stored value
                // LOAD refuses as a first-class function value. Direct calls
                // lower to the generated wasm function instead, so this
                // placeholder is never observable.
                c.i32_const(0).local_set(Self::stack_local(plan, depth));
                self.set_pc_and_loop(c, plan, next_pc);
            }
            _ => {
                return Err(self.unsupported_opcode(instruction));
            }
        }
        Ok(())
    }

    fn while_condition_loop(
        &self,
        plan: &BlockPlan,
        block: &Block,
        pc: u32,
        target: u32,
    ) -> Option<usize> {
        plan.loops
            .iter()
            .enumerate()
            .filter(|(_, lp)| {
                !lp.site.iterator
                    && lp.site.top < pc
                    && pc <= lp.site.back_edge
                    && lp.site.exit == target
                    && block
                        .code
                        .get(lp.site.back_edge as usize)
                        .is_some_and(|instr| instr.opcode == Opcode::Jump)
            })
            .max_by_key(|(_, lp)| lp.site.top)
            .map(|(index, _)| index)
    }

    fn repeat_until_exit_loop(
        &self,
        plan: &BlockPlan,
        block: &Block,
        pc: u32,
        target: u32,
    ) -> Option<usize> {
        plan.loops
            .iter()
            .enumerate()
            .filter(|(_, lp)| {
                !lp.site.iterator
                    && lp.site.back_edge == pc
                    && lp.site.top == target
                    && block
                        .code
                        .get(pc as usize)
                        .is_some_and(|instr| instr.opcode == Opcode::JumpIfFalse)
            })
            .map(|(index, _)| index)
            .next()
    }

    fn repeat_until_loop_at_top(&self, plan: &BlockPlan, block: &Block, pc: u32) -> Option<usize> {
        plan.loops
            .iter()
            .enumerate()
            .filter(|(_, lp)| {
                !lp.site.iterator
                    && lp.site.top == pc
                    && block
                        .code
                        .get(lp.site.back_edge as usize)
                        .is_some_and(|instr| instr.opcode == Opcode::JumpIfFalse)
            })
            .map(|(index, _)| index)
            .next()
    }

    fn emit_loop_bind(&self, c: &mut Code, plan: &BlockPlan, loop_index: usize) -> EmitResult<()> {
        let lp = &plan.loops[loop_index];
        let top = lp.site.top;
        let exit = lp.site.exit;
        let next_pc = top + 1;
        let var_local = lp
            .var_local
            .ok_or_else(|| WasmEmitError::new("iterator loop is missing its variable local"))?;
        if lp.get_range_aux == 1 {
            let remaining = lp
                .remaining_local
                .ok_or_else(|| WasmEmitError::new("repeat loop is missing its counter local"))?;
            c.local_get(remaining);
            c.i64_const(0);
            c.op(0x55);
            c.if_();
            self.emit_charge_iteration(c, lp.iterations_local)?;
            c.local_get(remaining);
            c.i64_const(1);
            c.op(0x7d);
            c.local_set(remaining);
            c.i32_const(0).local_set(var_local);
            c.i32_const(next_pc as i32).local_set(plan.pc_local);
            c.else_();
            c.i32_const(exit as i32).local_set(plan.pc_local);
            c.end();
            c.br(1);
        } else {
            let current = lp
                .current_local
                .ok_or_else(|| WasmEmitError::new("range loop is missing its current local"))?;
            let end = lp
                .end_local
                .ok_or_else(|| WasmEmitError::new("range loop is missing its end local"))?;
            let step = lp
                .step_local
                .ok_or_else(|| WasmEmitError::new("range loop is missing its step local"))?;
            c.local_get(current);
            c.local_get(end);
            c.local_get(step);
            c.call(self.helper_index(Helper::RangeHasNext));
            c.if_();
            self.emit_charge_iteration(c, lp.iterations_local)?;
            c.local_get(current);
            c.call(self.helper_index(Helper::BoxNumber));
            c.local_set(var_local);
            c.local_get(current);
            c.local_get(step);
            c.op(0xa0);
            c.local_set(current);
            c.local_get(current);
            c.call(self.helper_index(Helper::RequireFinite));
            c.i32_const(next_pc as i32).local_set(plan.pc_local);
            c.else_();
            c.i32_const(exit as i32).local_set(plan.pc_local);
            c.end();
            c.br(1);
        }
        Ok(())
    }
}
