//! Direct WebAssembly emitter for Redblue bytecode.
//!
//! This lowers a compiled [`Chunk`] straight to a core WebAssembly 1.0 (MVP)
//! binary module without a Rust toolchain, `wasm-bindgen`, or an intermediate
//! WAT file. The emitted module uses canonical LEB128 section encoding, a
//! linear-memory bump allocator for boxed runtime values, a linear-memory
//! operand stack, structured `loop` control flow for the bytecode dispatcher,
//! and imported host I/O stubs.
//!
//! Two build targets are supported:
//!
//! - [`WasmTarget::UnknownUnknown`] (`wasm32-unknown-unknown`) imports
//!   `env.print(ptr, len)` and `env.exit(code)`.
//! - [`WasmTarget::Wasip2`] (`wasm32-wasip2`) imports
//!   `wasi_snapshot_preview1.fd_write` and `wasi_snapshot_preview1.proc_exit`,
//!   and exports `_start` for a WASI command runtime.
//!
//! The supported language subset is the scalar bytecode core: numbers, text,
//! booleans and `nothing`; variables and parameters; arithmetic, comparison and
//! logical operations; direct calls including recursion; `if`, `while`,
//! `repeat`, range loops, `break` and `skip`; string literals, interpolation
//! and concatenation; `say`/`print`; `sys.exit`; and function returns.
//! Operations whose semantics need the full dynamic runtime (lists, records,
//! objects, modules, exceptions, patterns, method calls and standard-library
//! builtins) are refused at compile time with a diagnostic naming the opcode.
//!
//! Runtime values are 16-byte boxes in linear memory: tag `0` is `nothing`,
//! tag `1` is a number with its `f64` bits at offset `8`, tag `2` is text with
//! a pointer at offset `4` and byte length at offset `8`, tag `3` is a boolean
//! with payload at offset `4`, and tag `4` is the internal unbound sentinel.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;

use crate::bytecode::format::{loop_sites, Block, BlockKind, Chunk, Constant, Instruction, LoopSite};
use crate::bytecode::opcode::Opcode;

/// Which WebAssembly target a module is emitted for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmTarget {
    /// `wasm32-unknown-unknown`, with `env` host I/O imports.
    UnknownUnknown,
    /// `wasm32-wasip2`, with WASI preview 1 CLI imports and `_start`.
    Wasip2,
}

impl WasmTarget {
    /// Canonical target triple.
    pub fn triple(self) -> &'static str {
        match self {
            WasmTarget::UnknownUnknown => "wasm32-unknown-unknown",
            WasmTarget::Wasip2 => "wasm32-wasip2",
        }
    }

    /// Parses the canonical target triple (case-insensitively).
    pub fn from_triple(triple: &str) -> Option<WasmTarget> {
        match triple.to_ascii_lowercase().as_str() {
            "wasm32-unknown-unknown" => Some(WasmTarget::UnknownUnknown),
            "wasm32-wasip2" => Some(WasmTarget::Wasip2),
            _ => None,
        }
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

const MAGIC: [u8; 4] = *b"\0asm";
const VERSION: [u8; 4] = [1, 0, 0, 0];
const I32: u8 = 0x7f;
const I64: u8 = 0x7e;
const F64: u8 = 0x7c;

/// Reserved linear-memory operand-stack bytes (32768 boxed-value slots).
const STACK_BYTES: u32 = 131_072;
/// Static address of the internal unbound sentinel box.
const UNBOUND_BOX: u32 = 16;
/// Static address of the boxed `nothing` value.
const NOTHING_BOX: u32 = 0;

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

    fn i64_load(&mut self, offset: u32) -> &mut Self {
        self.memarg(0x29, 3, offset)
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

    fn compute(&mut self, opcode: u8) -> &mut Self {
        self.op(opcode)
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
}

const HELPER_COUNT: u32 = 34;
const IMPORT_COUNT: u32 = 2;

impl Helper {
    fn wasm_index(self) -> u32 {
        IMPORT_COUNT + self as u32
    }
}

fn user_wasm_index(user_ordinal: usize) -> u32 {
    IMPORT_COUNT + HELPER_COUNT + user_ordinal as u32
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
        Fail => (&[], &[]),
        ExpectNumber => (&[I32], &[F64]),
        InitRepeat => (&[I32], &[I64]),
        RangeHasNext => (&[F64, F64, F64], &[I32]),
        RequireFinite => (&[F64], &[]),
        WriteU64 => (&[I64, I32], &[I32]),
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
        _ => WriteU64,
    }
}

struct Emitter {
    target: WasmTarget,
    chunk: Chunk,
    types: TypeTable,
    import_types: [u32; 2],
    funcs: Vec<FuncPlan>,
    /// Initial i32 values of every wasm global, in declaration order.
    globals: Vec<u32>,
    heap_global: u32,
    stack_global: u32,
    var_globals: HashMap<String, u32>,
    exports: Vec<(String, u8, u32)>,
    data: Vec<u8>,
    strings: BTreeMap<String, (u32, u32)>,
    constant_boxes: Vec<Option<u32>>,
    memory_pages: u32,
    user_blocks: Vec<Block>,
    user_children: Vec<Vec<Option<usize>>>,
    main_children: Vec<Option<usize>>,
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
    for special in ["", "\n", "nothing", "yes", "no"] {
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
fn collect_function(
    block: &Block,
    out: &mut Vec<Block>,
    children: &mut Vec<Vec<Option<usize>>>,
) -> EmitResult<usize> {
    let ordinal = out.len();
    out.push(block.clone());
    children.push(Vec::new());
    let map = collect_children(block, out, children, false)?;
    children[ordinal] = map;
    Ok(ordinal)
}

/// Maps each child block of `block` to its user-function ordinal when it is a
/// function block. Non-function child blocks belong to constructs that the
/// lowering step refuses by opcode, so they are left uncollected.
fn collect_children(
    block: &Block,
    out: &mut Vec<Block>,
    children: &mut Vec<Vec<Option<usize>>>,
    allow_functions: bool,
) -> EmitResult<Vec<Option<usize>>> {
    let mut map = Vec::with_capacity(block.blocks.len());
    for child in &block.blocks {
        if child.kind == BlockKind::Function {
            if !allow_functions {
                return Err(WasmEmitError::new(format!(
                    "nested function declarations (closure '{}') are not supported by the WebAssembly emitter",
                    child.name
                )));
            }
            map.push(Some(collect_function(child, out, children)?));
        } else {
            map.push(None);
        }
    }
    Ok(map)
}

impl Emitter {
    fn plan(chunk: &Chunk, target: WasmTarget) -> EmitResult<Self> {
        if chunk.main.kind != BlockKind::Main {
            return Err(WasmEmitError::new(
                "WebAssembly emitter requires the chunk's top block to be main",
            ));
        }

        let string_order = collect_named_strings(chunk);
        let mut data = vec![0u8; 32];
        data[UNBOUND_BOX as usize..UNBOUND_BOX as usize + 4]
            .copy_from_slice(&4u32.to_le_bytes());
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

        let stack_base = data.len() as u32;
        let heap_start = stack_base
            .checked_add(STACK_BYTES)
            .ok_or_else(|| WasmEmitError::new("program data segment is too large for wasm32"))?;
        let memory_pages = ((heap_start as usize).div_ceil(65536)).max(1) as u32;

        let mut user_blocks = Vec::new();
        let mut user_children = Vec::new();
        let main_children = collect_children(&chunk.main, &mut user_blocks, &mut user_children, true)?;
        let mut user_indices = HashMap::new();
        for (ordinal, block) in user_blocks.iter().enumerate() {
            if block.kind != BlockKind::Function {
                return Err(WasmEmitError::new(format!(
                    "WebAssembly emitter only supports main and function blocks, not {} block '{}'",
                    block.kind.name(),
                    block.name
                )));
            }
            if user_indices
                .insert(block.name.clone(), ordinal)
                .is_some()
            {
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
        let stack_global = 1;
        let mut var_globals = HashMap::new();
        let mut globals = Vec::with_capacity(var_order.len() + 2);
        globals.push(heap_start);
        globals.push(stack_base);
        for (position, name) in var_order.iter().enumerate() {
            var_globals.insert(name.clone(), 2 + position as u32);
            globals.push(UNBOUND_BOX);
        }

        let mut types = TypeTable::new();
        let import_types = match target {
            WasmTarget::UnknownUnknown => [
                types.intern(&[I32, I32], &[]),
                types.intern(&[I32], &[]),
            ],
            WasmTarget::Wasip2 => [
                types.intern(&[I32, I32, I32, I32], &[I32]),
                types.intern(&[I32], &[]),
            ],
        };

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
        let main_internal_idx = user_wasm_index(user_blocks.len());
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
        let mut export_names: HashSet<String> =
            exports.iter().map(|(name, _, _)| name.clone()).collect();
        for (ordinal, block) in user_blocks.iter().enumerate() {
            if !export_names.insert(block.name.clone()) {
                return Err(WasmEmitError::new(format!(
                    "function name '{}' collides with a reserved WebAssembly export",
                    block.name
                )));
            }
            exports.push((block.name.clone(), 0x00, user_wasm_index(ordinal)));
        }

        let emitter = Emitter {
            target,
            chunk: chunk.clone(),
            types,
            import_types,
            funcs,
            globals,
            heap_global,
            stack_global,
            var_globals,
            exports,
            data,
            strings,
            constant_boxes,
            memory_pages,
            user_blocks,
            user_children,
            main_children,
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
        write_uleb(&mut imports, 2);
        let (module, print_name, exit_module, exit_name) = match self.target {
            WasmTarget::UnknownUnknown => ("env", "print", "env", "exit"),
            WasmTarget::Wasip2 => (
                "wasi_snapshot_preview1",
                "fd_write",
                "wasi_snapshot_preview1",
                "proc_exit",
            ),
        };
        write_name(&mut imports, module);
        write_name(&mut imports, print_name);
        imports.push(0x00);
        write_uleb(&mut imports, self.import_types[0] as u64);
        write_name(&mut imports, exit_module);
        write_name(&mut imports, exit_name);
        imports.push(0x00);
        write_uleb(&mut imports, self.import_types[1] as u64);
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
    fn fail_code(&self, c: &mut Code) {
        c.call(Helper::Fail.wasm_index());
        c.unreachable();
    }

    fn emit_helpers(&mut self) -> EmitResult<()> {
        for ordinal in 0..HELPER_COUNT {
            let helper = helper_from_ordinal(ordinal);
            let (locals, body) = match helper {
                Helper::Alloc => self.helper_alloc(),
                Helper::BoxNumber => self.helper_box_number(),
                Helper::BoxBool => self.helper_box_bool(),
                Helper::BoxText => self.helper_box_text(),
                Helper::Truthy => self.helper_truthy(),
                Helper::ToText => self.helper_to_text()?,
                Helper::ConcatText => self.helper_concat_text(),
                Helper::PrintText => self.helper_print_text(),
                Helper::SayValue => self.helper_say_or_print(true)?,
                Helper::PrintValue => self.helper_say_or_print(false)?,
                Helper::RawEqual => self.helper_raw_equal(),
                Helper::EqValue => self.helper_eq_ne(false),
                Helper::NeValue => self.helper_eq_ne(true),
                Helper::AddValue => self.helper_add(),
                Helper::SubValue => self.helper_arith(Opcode::Sub),
                Helper::MulValue => self.helper_arith(Opcode::Mul),
                Helper::DivValue => self.helper_arith(Opcode::Div),
                Helper::ModValue => self.helper_arith(Opcode::Mod),
                Helper::LtValue => self.helper_compare(Opcode::Less),
                Helper::LeValue => self.helper_compare(Opcode::LessEqual),
                Helper::GtValue => self.helper_compare(Opcode::Greater),
                Helper::GeValue => self.helper_compare(Opcode::GreaterEqual),
                Helper::AndValue => self.helper_logic(false),
                Helper::OrValue => self.helper_logic(true),
                Helper::NegValue => self.helper_neg(),
                Helper::NotValue => self.helper_not(),
                Helper::Fail => self.helper_fail(),
                Helper::ExpectNumber => self.helper_expect_number(),
                Helper::InitRepeat => self.helper_init_repeat(),
                Helper::RangeHasNext => self.helper_range_has_next(),
                Helper::RequireFinite => self.helper_require_finite(),
                Helper::ExitCode => self.helper_exit_code(),
                Helper::EnsureBound => self.helper_ensure_bound(),
                Helper::WriteU64 => self.helper_write_u64(),
            };
            self.funcs[ordinal as usize].locals = locals;
            self.funcs[ordinal as usize].body = body;
        }
        Ok(())
    }

    fn helper_alloc(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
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
        c.block();
        c.loop_();
        c.op(0x3f).u32(0);
        c.i32_const(65536).op(0x6c);
        c.local_get(2).op(0x4f);
        c.br_if(1);
        c.i32_const(1).op(0x40).u32(0).local_set(3);
        c.local_get(3).i32_const(-1).op(0x46).if_();
        c.unreachable();
        c.end();
        c.br(0);
        c.end();
        c.end();
        c.local_get(2).global_set(self.heap_global);
        c.local_get(1);
        (vec![(3, I32)], c.bytes)
    }

    fn helper_box_number(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // param 0 = f64; local 1 = box pointer.
        c.local_get(0).call(Helper::RequireFinite.wasm_index());
        c.i32_const(16).call(Helper::Alloc.wasm_index()).local_set(1);
        c.local_get(1).i32_const(1).i32_store(0);
        c.local_get(1).local_get(0).f64_store(8);
        c.local_get(1);
        (vec![(1, I32)], c.bytes)
    }

    fn helper_box_bool(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.i32_const(16).call(Helper::Alloc.wasm_index()).local_set(1);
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
        c.i32_const(16).call(Helper::Alloc.wasm_index()).local_set(2);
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
        c.local_get(0)
            .f64_load(8)
            .f64_const(0.0)
            .op(0x62)
            .ret();
        c.end();
        c.local_get(1).i32_const(2).op(0x46).if_();
        c.local_get(0)
            .i32_load(8)
            .i32_const(0)
            .op(0x47)
            .ret();
        c.end();
        c.local_get(1).i32_const(3).op(0x46).if_();
        c.local_get(0)
            .i32_load(4)
            .i32_const(0)
            .op(0x47)
            .ret();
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
            .call(Helper::RawEqual.wasm_index());
        if invert {
            c.op(0x45);
        }
        c.call(Helper::BoxBool.wasm_index());
        (Vec::new(), c.bytes)
    }

    fn helper_add(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(0).i32_load(0).i32_const(1).op(0x46);
        c.local_get(1).i32_load(0).i32_const(1).op(0x46);
        c.op(0x71).if_();
        c.local_get(0).f64_load(8);
        c.local_get(1).f64_load(8);
        c.op(0xa0)
            .call(Helper::BoxNumber.wasm_index())
            .ret();
        c.end();
        c.local_get(0).i32_load(0).i32_const(2).op(0x46);
        c.local_get(1).i32_load(0).i32_const(2).op(0x46);
        c.op(0x71).if_();
        c.local_get(0)
            .local_get(1)
            .call(Helper::ConcatText.wasm_index())
            .ret();
        c.end();
        self.fail_code(&mut c);
        (Vec::new(), c.bytes)
    }

    fn helper_arith(&self, opcode: Opcode) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(0).i32_load(0).i32_const(1).op(0x46);
        c.local_get(1).i32_load(0).i32_const(1).op(0x46);
        c.op(0x71).op(0x45).if_();
        self.fail_code(&mut c);
        c.end();
        if matches!(opcode, Opcode::Div | Opcode::Mod) {
            c.local_get(1).f64_load(8).f64_const(0.0).op(0x61).if_();
            self.fail_code(&mut c);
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
        c.call(Helper::BoxNumber.wasm_index());
        (Vec::new(), c.bytes)
    }

    fn helper_compare(&self, opcode: Opcode) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(0).i32_load(0).i32_const(1).op(0x46);
        c.local_get(1).i32_load(0).i32_const(1).op(0x46);
        c.op(0x71).op(0x45).if_();
        self.fail_code(&mut c);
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
        c.call(Helper::BoxBool.wasm_index());
        (Vec::new(), c.bytes)
    }

    fn helper_logic(&self, is_or: bool) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(0).call(Helper::Truthy.wasm_index());
        c.local_get(1).call(Helper::Truthy.wasm_index());
        c.op(if is_or { 0x72 } else { 0x71 });
        c.call(Helper::BoxBool.wasm_index());
        (Vec::new(), c.bytes)
    }

    fn helper_neg(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(0)
            .i32_load(0)
            .i32_const(1)
            .op(0x46)
            .op(0x45)
            .if_();
        self.fail_code(&mut c);
        c.end();
        c.local_get(0)
            .f64_load(8)
            .op(0x9a)
            .call(Helper::BoxNumber.wasm_index());
        (Vec::new(), c.bytes)
    }

    fn helper_not(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(0)
            .call(Helper::Truthy.wasm_index())
            .op(0x45)
            .call(Helper::BoxBool.wasm_index());
        (Vec::new(), c.bytes)
    }

    fn helper_fail(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.i32_const(1).call(IMPORT_COUNT - 1).unreachable();
        (Vec::new(), c.bytes)
    }

    fn helper_print_text(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        match self.target {
            WasmTarget::UnknownUnknown => {
                c.local_get(0).local_get(1).call(0);
                (Vec::new(), c.bytes)
            }
            WasmTarget::Wasip2 => {
                // WASI fd_write(fd=1, iovec, 1, nwritten).
                c.i32_const(16).call(Helper::Alloc.wasm_index()).local_set(2);
                c.local_get(2).local_get(0).i32_store(0);
                c.local_get(2).local_get(1).i32_store(4);
                c.i32_const(1);
                c.local_get(2);
                c.i32_const(1);
                c.local_get(2).i32_const(8).op(0x6a);
                c.call(0).drop_();
                (vec![(1, I32)], c.bytes)
            }
        }
    }

    fn helper_say_or_print(&self, newline: bool) -> EmitResult<(Vec<(u32, u8)>, Vec<u8>)> {
        let mut c = Code::new();
        // param 0 = value box; local 1 = text box.
        c.local_get(0)
            .call(Helper::ToText.wasm_index())
            .local_set(1);
        c.local_get(1).i32_load(4);
        c.local_get(1).i32_load(8);
        c.call(Helper::PrintText.wasm_index());
        if newline {
            let (ptr, len) = self.string_ref("\n")?;
            c.i32_const(ptr as i32)
                .i32_const(len as i32)
                .call(Helper::PrintText.wasm_index());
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
            .call(Helper::Alloc.wasm_index())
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
        c.local_get(7).local_get(6).op(0x6a);
        c.local_get(4).local_get(6).op(0x6a).i32_load8_u(0);
        c.i32_store8(0);
        c.local_get(6).i32_const(1).op(0x6a).local_set(6);
        c.br(0);
        c.end();
        c.end();
        c.local_get(7);
        c.local_get(3).local_get(5).op(0x6a);
        c.call(Helper::BoxText.wasm_index());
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
        c.local_get(0)
            .i64_const(10)
            .op(0x80)
            .local_set(0);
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

    fn helper_to_text(&self) -> EmitResult<(Vec<(u32, u8)>, Vec<u8>)> {
        let (nothing_ptr, nothing_len) = self.string_ref("nothing")?;
        let (yes_ptr, yes_len) = self.string_ref("yes")?;
        let (no_ptr, no_len) = self.string_ref("no")?;
        let mut c = Code::new();
        // param 0 box; locals 1 tag,2 n(f64),3 buf,4 pos,5 len,6 first_digit_pos,
        // 7 count,8 intval(i64),9 frac(f64),10 digitf(f64),11 digit,12 intpart(f64).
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
        ];
        c.local_get(0).i32_load(0).local_set(1);

        // nothing
        c.local_get(1).i32_const(0).op(0x46).if_();
        c.i32_const(nothing_ptr as i32)
            .i32_const(nothing_len as i32)
            .call(Helper::BoxText.wasm_index())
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
            .call(Helper::BoxText.wasm_index())
            .ret();
        c.end();
        c.i32_const(no_ptr as i32)
            .i32_const(no_len as i32)
            .call(Helper::BoxText.wasm_index())
            .ret();
        c.end();
        // unknown tag: fail
        c.local_get(1).i32_const(1).op(0x46).op(0x45).if_();
        self.fail_code(&mut c);
        c.end();

        c.local_get(0).f64_load(8).local_set(2);
        c.i32_const(128).call(Helper::Alloc.wasm_index()).local_set(3);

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
        c.call(Helper::WriteU64.wasm_index()).local_set(5);
        c.local_get(4).local_get(5).op(0x6a).local_set(4);
        c.local_get(3)
            .local_get(4)
            .call(Helper::BoxText.wasm_index())
            .ret();
        c.end();

        // Fractional / large numbers.
        c.local_get(2).f64_const(0.0).op(0x63).if_();
        c.local_get(3).i32_const(45).i32_store8(0);
        c.i32_const(1).local_set(4);
        c.local_get(2).op(0x9a).local_set(2);
        c.else_();
        c.i32_const(0).local_set(4);
        c.end();
        c.local_get(2).op(0x9d).local_set(12);
        c.local_get(12)
            .f64_const(9_223_372_036_854_775_808.0)
            .op(0x63)
            .if_();
        c.local_get(12).op(0xb0).local_set(8);
        c.local_get(8);
        c.local_get(3).local_get(4).op(0x6a);
        c.call(Helper::WriteU64.wasm_index()).local_set(5);
        c.local_get(4).local_get(5).op(0x6a).local_set(4);
        c.else_();
        c.local_get(3).local_get(4).op(0x6a).i32_const(48).i32_store8(0);
        c.local_get(4).i32_const(1).op(0x6a).local_set(4);
        c.end();

        c.local_get(2).local_get(12).op(0xa1).local_set(9);
        c.local_get(9).f64_const(0.0).op(0x62).if_();
        c.local_get(3).local_get(4).op(0x6a).i32_const(46).i32_store8(0);
        c.local_get(4).i32_const(1).op(0x6a).local_set(4);
        c.local_get(4).local_set(6);
        c.i32_const(0).local_set(7);
        c.block();
        c.loop_();
        c.local_get(7).i32_const(17).op(0x4f).br_if(1);
        c.local_get(9).f64_const(0.0).op(0x61).br_if(1);
        c.local_get(9).f64_const(10.0).op(0xa2).local_set(9);
        c.local_get(9).op(0x9d).local_set(10);
        c.local_get(9).local_get(10).op(0xa1).local_set(9);
        c.local_get(10).op(0xab).local_set(11);
        c.local_get(3).local_get(4).op(0x6a);
        c.local_get(11).i32_const(48).op(0x6a);
        c.i32_store8(0);
        c.local_get(4).i32_const(1).op(0x6a).local_set(4);
        c.local_get(7).i32_const(1).op(0x6a).local_set(7);
        c.br(0);
        c.end();
        c.end();
        c.block();
        c.loop_();
        c.local_get(4)
            .local_get(6)
            .i32_const(1)
            .op(0x6a)
            .op(0x4d)
            .br_if(1);
        c.local_get(3)
            .local_get(4)
            .op(0x6a)
            .i32_const(1)
            .op(0x6b)
            .i32_load8_u(0)
            .i32_const(48)
            .op(0x47)
            .br_if(1);
        c.local_get(4).i32_const(1).op(0x6b).local_set(4);
        c.br(0);
        c.end();
        c.end();
        c.end();
        c.local_get(3)
            .local_get(4)
            .call(Helper::BoxText.wasm_index());
        Ok((locals, c.bytes))
    }

    fn helper_expect_number(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(0).i32_load(0).i32_const(1).op(0x47).if_();
        self.fail_code(&mut c);
        c.end();
        c.local_get(0).f64_load(8);
        (Vec::new(), c.bytes)
    }

    fn helper_init_repeat(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // param 0 box; local 1 f64 count.
        c.local_get(0).i32_load(0).i32_const(1).op(0x47).if_();
        c.i64_const(0).ret();
        c.end();
        c.local_get(0).f64_load(8).op(0x9d).local_set(1);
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
        (vec![(1, F64)], c.bytes)
    }

    fn helper_range_has_next(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(2).f64_const(0.0).op(0x63).if_();
        c.local_get(0).local_get(1).op(0x66).ret();
        c.end();
        c.local_get(0).local_get(1).op(0x65);
        (Vec::new(), c.bytes)
    }

    fn helper_require_finite(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(0)
            .op(0x99)
            .f64_const(f64::INFINITY)
            .op(0x63)
            .op(0x45)
            .if_();
        self.fail_code(&mut c);
        c.end();
        (Vec::new(), c.bytes)
    }

    fn helper_exit_code(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        // param 0 box; local 1 f64 n.
        c.local_get(0).i32_load(0).i32_const(1).op(0x47).if_();
        self.fail_code(&mut c);
        c.end();
        c.local_get(0).f64_load(8).local_set(1);
        c.local_get(1)
            .local_get(1)
            .op(0x9d)
            .op(0x61)
            .op(0x45)
            .if_();
        self.fail_code(&mut c);
        c.end();
        c.local_get(1)
            .f64_const(-2_147_483_648.0)
            .op(0x63)
            .if_();
        self.fail_code(&mut c);
        c.end();
        c.local_get(1)
            .f64_const(2_147_483_647.0)
            .op(0x64)
            .if_();
        self.fail_code(&mut c);
        c.end();
        c.local_get(1).op(0xaa);
        (vec![(1, F64)], c.bytes)
    }

    fn helper_ensure_bound(&self) -> (Vec<(u32, u8)>, Vec<u8>) {
        let mut c = Code::new();
        c.local_get(0)
            .i32_load(0)
            .i32_const(4)
            .op(0x46)
            .if_();
        self.fail_code(&mut c);
        c.end();
        c.local_get(0);
        (Vec::new(), c.bytes)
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
}

struct BlockPlan {
    locals: Vec<(u32, u8)>,
    pc_local: u32,
    tmp_i32: [u32; 4],
    tmp_f64: [u32; 2],
    stack_base: u32,
    max_depth: u32,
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
        if let Some(position) = block
            .params
            .iter()
            .position(|param| param == name)
        {
            if position < plan.arity as usize {
                return Ok(NameLocation::Param(position as u32));
            }
        }
        let mut active: Option<&LoopPlan> = None;
        for lp in &plan.loops {
            if !lp.site.iterator {
                continue;
            }
            if pc > lp.site.top
                && pc <= lp.site.back_edge
                && lp.var_name.as_deref() == Some(name)
            {
                if active.is_none_or(|current| lp.site.top > current.site.top) {
                    active = Some(lp);
                }
            }
        }
        if let Some(lp) = active {
            if let Some(local) = lp.var_local {
                return Ok(NameLocation::Local(local));
            }
        }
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
                if pc as usize + 1 <= length {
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
                if pc as usize + 1 <= length {
                    set_depth(&mut depths, &mut queue, pc + 1, out)?;
                }
                set_depth(&mut depths, &mut queue, instruction.arg, out)?;
            }
        }
        let max_depth = depths
            .iter()
            .filter_map(|depth| *depth)
            .max()
            .unwrap_or(0);

        let mut locals = Vec::new();
        let mut next_local = block.arity;
        let pc_local = alloc_local(&mut locals, &mut next_local, I32);
        let tmp_i32 = [
            alloc_local(&mut locals, &mut next_local, I32),
            alloc_local(&mut locals, &mut next_local, I32),
            alloc_local(&mut locals, &mut next_local, I32),
            alloc_local(&mut locals, &mut next_local, I32),
        ];
        let tmp_f64 = [
            alloc_local(&mut locals, &mut next_local, F64),
            alloc_local(&mut locals, &mut next_local, F64),
        ];
        let stack_base = next_local;
        for _ in 0..max_depth {
            alloc_local(&mut locals, &mut next_local, I32);
        }

        let mut loops = Vec::with_capacity(sites.len());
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
            if !lp.site.iterator {
                continue;
            }
            lp.var_local = Some(alloc_local(&mut locals, &mut next_local, I32));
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
            pc_local,
            tmp_i32,
            tmp_f64,
            stack_base,
            max_depth,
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
