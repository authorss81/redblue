//! The on-disk shape of a Redblue `.rbc` file.
//!
//! The format is documented in `docs/BYTECODE.md`. This module is the encoder
//! and the decoder for it, and the only place that knows the byte layout:
//! everything else works in terms of [`Chunk`], [`Block`] and [`Opcode`].
//!
//! Every field is read with a bounds check, and every declared count is
//! checked against the bytes actually left before anything is reserved, so a
//! corrupt or hostile file is a diagnostic rather than a panic or an
//! allocation of four billion elements.

use std::fmt;

use crate::bytecode::opcode::Opcode;
use crate::error::{Error, Result, Span};
use crate::lexer::Lexer;
use crate::parser;

/// The first four bytes of a `.rbc` file.
///
/// `0x1A` is the "end of text" control character, so a file that some tool
/// converted line endings on is detected rather than half-parsed.
pub const MAGIC: [u8; 4] = *b"RED\x1a";

/// The format version this build reads and writes.
///
/// A file whose version is anything else is refused rather than guessed at.
/// Changing anything that an older file would decode differently must bump
/// this.
///
/// Version 5 changed one thing a version-4 file reads differently, so a
/// version-4 file is refused rather than half-understood:
///
/// - every statement begins with a `NOP` whose operand is
///   [`STATEMENT_MARKER`](super::STATEMENT_MARKER), and that marker is where the
///   step budget is charged. A version-4 file has no marker, so it would be
///   charged nothing at all and a budget this build applies to every other file
///   would silently not apply to it.
///
/// Version 4 changed three things a version-3 file reads differently, so a
/// version-3 file is refused rather than half-understood:
///
/// - `IMPORT` carries the name it binds in its second operand, where version 3
///   wrote a filler `0`. An older file has no alias to say, so the `0` would be
///   read as `constants[0]` — the first name in the pool, whatever that
///   happened to be.
/// - `MODULE` names a `module NAME ... end` declaration's body block and the
///   module it declares. A version-3 file compiled the body's statements inline,
///   so a file written that way says nothing about where the module begins.
/// - `EXPORT` says what a module declaration publishes. A version-3 file has no
///   `MODULE` to read one for, so the two never meet; they are one change.
///
/// Version 3 changed three things a version-2 file reads differently, so a
/// version-2 file is refused rather than half-understood:
///
/// - a block record carries its parameter names after its arity, because a
///   `LOAD` in a function body names a parameter and a file that held only the
///   count could not say which name each argument is bound to.
/// - `CallMethod`'s constant is the dotted `receiver.method` when the receiver
///   is a name, and the bare method name when it is not. Version 2 wrote only
///   the method name, which cannot say whether `files.read` is the module
///   function `files_read` or a method on something called `files`.
/// - `SetProperty`'s constant is the dotted `object.property`, for the same
///   reason: the assignment writes the field back to the binding the name
///   denotes, and a file that held only the field name could not say which one.
///
/// Version 2 changed two operands a version-1 file reads differently, so a
/// version-1 file is refused rather than half-understood:
///
/// - `DefObject`'s secondary operand is the constant index of the object it
///   extends — [`NO_CONST`] when it extends nothing — where version 1 wrote a
///   flag that discarded the parent's name.
/// - `DefField` consumes the value pushed immediately before it, so a field's
///   `default` is compiled instead of being dropped.
///
/// Version 6 added `MIGHT_FAIL`, at byte 49, which no earlier version used, so
/// the numbers written into a file still mean what they meant. A version-5 file
/// carrying one is refused by the decoder as an unknown instruction — but the
/// version word is bumped as well, so the refusal names the version rather than
/// the instruction.
///
/// Version 7 added the three pattern-matching instructions — `MATCH`,
/// `END_MATCH` and `MATCH_FAIL`, at bytes 50, 51 and 52 — and the fourth
/// constant tag, `Constant::Pattern`. Like version 6, the earlier files read
/// the same and the new bytes are simply unknown to them, but the version word
/// is bumped so a version-6 reader refuses this file by its version rather than
/// by the first instruction it does not recognise.
///
/// Version 8 added `DROP`, at byte 53, which no earlier version used, for the
/// compiler's deterministic reclamation of a local binding after its last
/// use. A version-7 build has no instruction for that byte, and the version
/// word moves with the addition, as for every instruction added since version
/// 3, so a refusal names the version read rather than only the byte.
///
/// Version 9 added `ADD_INT` and `ADD_NUM`, at bytes 54 and 55, which no earlier
/// version used. They are the type-specialized numeric addition fast paths the
/// bytecode VM installs at monomorphic loop sites; each guards its own
/// operands and falls back to `ADD` when the guard does not hold.
///
/// Version 10 widened every instruction record from 13 to 17 bytes to add the
/// 1-based source column after the line, so runtime diagnostics name the exact
/// source position rather than only its line. A version-9 reader would read the
/// column bytes as the next instruction's opcode, so the version word moves and
/// an older file is refused by its version rather than misdecoded.
pub const FORMAT_VERSION: u16 = 10;

/// The operand that says "there is no block here".
///
/// `Try` names a catch body and a finally body; a `try` with neither writes
/// this value rather than inventing an empty block.
pub const NO_BLOCK: u32 = u32::MAX;

/// The operand that says "there is no constant here".
///
/// `DefObject` names the object it extends through its secondary operand and
/// writes this value when it extends nothing. It has to be a value the pool
/// can never hold: [`Chunk::decode`] refuses a pool that reaches it, so the
/// operand is never ambiguous.
pub const NO_CONST: u32 = u32::MAX;

/// Bytes per instruction record: opcode, `arg`, `aux`, `line`, `column`.
pub const INSTRUCTION_SIZE: usize = 17;

/// The deepest block nesting a file may declare.
///
/// The compiler refuses to nest deeper than this, so a file that does is not
/// one this build wrote.
pub const MAX_BLOCK_DEPTH: usize = 64;

/// A value the program puts in the constant pool.
///
/// Numbers are held as the `f64` the frontend produced, which
/// `Value::number` has already refused to make non-finite.
#[derive(Debug, Clone)]
pub enum Constant {
    /// A number literal.
    Number(f64),
    /// A text literal, or a name or module name.
    Text(String),
    /// `yes` or `no`.
    YesNo(bool),
    /// The keyword `nothing`, and the value a `return` with no value returns.
    Nothing,
    /// One `when ... matches` pattern, tested by `Opcode::Match`.
    ///
    /// A pattern is not a value a running program ever holds: the matcher reads
    /// it out of the pool by index. It lives in the same pool as the values
    /// because the pool is what an instruction already names by index, and
    /// because a `.rbc` file has to carry the pattern somewhere to run a `when`
    /// at all.
    Pattern(crate::parser::Pattern),
}

/// Compares numbers by their bits rather than by `f64` equality.
///
/// A derived `PartialEq` would report a `NaN` constant as different from
/// itself, so a decode of a chunk that holds one would not equal the chunk it
/// came from. No Redblue program can build a `NaN` constant — `Value::number`
/// refuses them — but `Constant` is public, so the identity a round trip needs
/// is defined here rather than assumed.
impl PartialEq for Constant {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Constant::Number(a), Constant::Number(b)) => a.to_bits() == b.to_bits(),
            (Constant::Text(a), Constant::Text(b)) => a == b,
            (Constant::YesNo(a), Constant::YesNo(b)) => a == b,
            (Constant::Nothing, Constant::Nothing) => true,
            (Constant::Pattern(a), Constant::Pattern(b)) => a == b,
            _ => false,
        }
    }
}

impl fmt::Display for Constant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Constant::Number(n) => write!(f, "{n}"),
            Constant::Text(text) => write!(f, "{}", text.escape_debug()),
            Constant::YesNo(b) => write!(f, "{}", if *b { "yes" } else { "no" }),
            Constant::Nothing => write!(f, "nothing"),
            Constant::Pattern(pattern) => write!(f, "{pattern}"),
        }
    }
}

/// One instruction: what to do, and where.
///
/// `arg` is the primary operand and `aux` the secondary one. Which of them
/// each opcode uses is documented per opcode and in `docs/BYTECODE.md`;
/// an opcode that uses one leaves the other at `0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instruction {
    pub opcode: Opcode,
    /// Primary operand: a constant index, a block index or a jump target.
    pub arg: u32,
    /// Secondary operand: an argument count or a second block index.
    pub aux: u32,
    /// The 1-based source line the instruction came from. `0` for a synthetic
    /// instruction the compiler inserted.
    pub line: u32,
    /// The 1-based source column the instruction came from. `0` for a
    /// synthetic instruction the compiler inserted.
    pub column: u32,
}

/// What a block is. The kind tells a reader what a block is for; the compiler
/// emits one kind per construct that owns a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum BlockKind {
    Main = 0,
    Function,
    Method,
    Object,
    Test,
    CatchBody,
    FinallyBody,
    /// The body of a `module ... end` declaration, whose leading run of
    /// `EXPORT`s is what the declaration publishes.
    Module,
}

impl BlockKind {
    fn from_byte(byte: u8) -> Option<BlockKind> {
        match byte {
            0 => Some(BlockKind::Main),
            1 => Some(BlockKind::Function),
            2 => Some(BlockKind::Method),
            3 => Some(BlockKind::Object),
            4 => Some(BlockKind::Test),
            5 => Some(BlockKind::CatchBody),
            6 => Some(BlockKind::FinallyBody),
            7 => Some(BlockKind::Module),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            BlockKind::Main => "main",
            BlockKind::Function => "function",
            BlockKind::Method => "method",
            BlockKind::Object => "object",
            BlockKind::Test => "test",
            BlockKind::CatchBody => "catch body",
            BlockKind::FinallyBody => "finally body",
            BlockKind::Module => "module body",
        }
    }
}

/// A stretch of instructions, and the blocks nested inside it.
///
/// One block is one `to ... end`, one `object ... end`, one `test ... end`, one
/// `module ... end` or one handler of a `try`, plus the program's own `main`.
/// Instructions in a block may only jump to instructions of that same block, so
/// a block is the unit a jump table is checked against.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// The declaration's name: the function, method, object or test name, and
    /// `main` for the program's own code.
    pub name: String,
    pub kind: BlockKind,
    /// How many parameters a function, method or test block takes. `0` for
    /// every other kind.
    pub arity: u32,
    /// The parameter names, in order, for a function or method block.
    ///
    /// Names and not slots, for the reason [`Opcode::Load`]
    /// keeps names: a body reads its own arguments by name, so the file has to
    /// say which name each argument is bound to. Empty for every other kind.
    pub params: Vec<String>,
    pub code: Vec<Instruction>,
    /// Nested blocks, in the order the compiler emitted them. An instruction
    /// refers to one by its index here, so this order is part of the format.
    pub blocks: Vec<Block>,
}

/// A compiled program: one constant pool and the block tree that uses it.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    /// Every value a `PUSH_CONST` can name, in the order they were first used.
    ///
    /// One pool for the whole file, shared by every block, so a name used in a
    /// function body is the same constant as the same name used outside it.
    pub constants: Vec<Constant>,
    /// The program's own instructions.
    pub main: Block,
}

/// Dropping a nested `Vec<Block>` would put one frame of drop glue on the stack
/// per level of nesting, so a tree deeper than the compiler emits — the public
/// fields let a caller build one — could abort the process in a destructor
/// rather than in a walk. The children are taken out and dropped here one at a
/// time, so the depth costs heap instead of stack.
impl Drop for Block {
    fn drop(&mut self) {
        let mut pending = std::mem::take(&mut self.blocks);
        while let Some(mut block) = pending.pop() {
            // Moved out before the block is dropped, so the drop below finds no
            // children and this implementation does not recurse.
            pending.append(&mut block.blocks);
        }
    }
}

/// A loop in a block, located from its backward jump.
#[derive(Clone, Copy)]
pub(crate) struct LoopSite {
    /// The instruction the loop jumps back to.
    pub(crate) top: u32,
    /// The `JUMP` that jumps back to it.
    pub(crate) back_edge: u32,
    /// Where the loop is left when the body is finished or `break` runs.
    pub(crate) exit: u32,
    /// Whether the loop draws its values from a sequence rather than
    /// re-evaluating a condition.
    pub(crate) iterator: bool,
    /// What the iteration limit calls this loop.
    pub(crate) kind: &'static str,
}

/// Every loop in `block`, found from its backward jumps.
///
/// Shared by the VM's loop execution and the scalar-replacement escape
/// analysis, so both agree on every loop's `top`, `back_edge`, `exit` and kind.
///
/// A loop is the backward jump the compiler writes at the end of every loop
/// body: it targets the `STORE` that binds the loop variable for `for each` and
/// `repeat`, and the first instruction of the condition for a `while`. No other
/// jump in the instruction set goes backwards, so that jump *is* the loop and
/// nothing in the file has to say where one begins.
///
/// A `while` is told from the other three by what precedes its `top`: a
/// `GET_ITER`, or a `GET_RANGE` whose operand count says whether it is a
/// `repeat` count or a pair of bounds. A `while` has neither, because its `top`
/// is its condition.
///
/// A `repeat ... until` reads its condition *after* its body, so the jump that
/// ends a turn is a conditional one — the only backward `JUMP_IF_FALSE` the
/// compiler writes. It targets the filler at the top of the loop, which is what
/// makes that filler the loop's `top`: a turn is charged there and a `skip` goes
/// back to it, exactly as a `while`'s turns are charged at and skipped to its
/// condition.
///
/// `exit` is where the loop is left. A sequence loop runs out at the instruction
/// after its backward jump. A `while` leaves through its own `JUMP_IF_FALSE`, so
/// that is the instruction sought: the one in the loop's body that jumps past the
/// backward jump. A post-test loop leaves by falling past its own, so it ends
/// there like a sequence loop does.
pub(crate) fn loop_sites(block: &Block) -> Vec<LoopSite> {
    let mut sites = Vec::new();
    for (index, instruction) in block.code.iter().enumerate() {
        if instruction.arg as usize >= index {
            continue;
        }
        match instruction.opcode {
            Opcode::Jump => {}
            Opcode::JumpIfFalse => {
                sites.push(LoopSite {
                    top: instruction.arg,
                    back_edge: index as u32,
                    exit: index as u32 + 1,
                    iterator: false,
                    kind: "repeat",
                });
                continue;
            }
            _ => continue,
        }
        let top = instruction.arg;
        let back_edge = index as u32;
        let (iterator, kind) = match top
            .checked_sub(1)
            .and_then(|at| block.code.get(at as usize))
        {
            Some(previous) if previous.opcode == Opcode::GetIter => (true, "for each"),
            Some(previous) if previous.opcode == Opcode::GetRange => {
                if previous.aux == 1 {
                    (true, "repeat")
                } else {
                    (true, "for each from")
                }
            }
            _ => (false, "while"),
        };
        let exit = if iterator {
            back_edge + 1
        } else {
            (top as usize..index)
                .find(|at| {
                    block.code[*at].opcode == Opcode::JumpIfFalse && block.code[*at].arg > back_edge
                })
                .map(|at| block.code[at].arg)
                // A `while` whose body cannot leave of its own accord — an empty
                // body — has no exit jump, so the end of the loop is the
                // instruction after the backward jump.
                .unwrap_or(back_edge + 1)
        };
        sites.push(LoopSite {
            top,
            back_edge,
            exit,
            iterator,
            kind,
        });
    }
    sites
}

impl Chunk {
    /// Compiles Redblue source to bytecode.
    ///
    /// Runs the whole frontend first, so a program that does not lex, parse or
    /// analyze is reported here rather than encoded.
    pub fn compile(source: &str) -> Result<Chunk> {
        let tokens = Lexer::tokenize(source)?;
        let program = parser::parse(tokens)?;
        crate::analyzer::analyze(&program)?;

        crate::bytecode::codegen::compile(&program)
    }

    /// The bytes of this chunk, in the format `docs/BYTECODE.md` specifies.
    ///
    /// Walks the block tree with an explicit stack, so a `Chunk` nested deeper
    /// than [`MAX_BLOCK_DEPTH`] — which the public fields let a caller build,
    /// and which neither the compiler nor the decoder produces — is encoded
    /// rather than being a stack overflow. The bytes are the same either way;
    /// a tree past the limit is a file this build's decoder refuses.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        write_u32(&mut out, self.constants.len() as u32);
        for constant in &self.constants {
            write_constant(&mut out, constant);
        }
        write_block_tree(&mut out, &self.main);

        out
    }

    /// Reads a `.rbc` file.
    ///
    /// Refuses a file whose magic, version, opcode or constant is not one this
    /// build knows, and a file that ends in the middle of a record, rather
    /// than reading past the end or trusting a declared count.
    pub fn decode(bytes: &[u8]) -> Result<Chunk> {
        let mut reader = Reader { bytes, pos: 0 };

        let magic = reader.take(MAGIC.len())?;
        if magic != MAGIC {
            return Err(Error::Parser(
                format!(
                    "not a Redblue bytecode file: magic is {:?}, expected {:?}",
                    String::from_utf8_lossy(magic),
                    String::from_utf8_lossy(&MAGIC)
                ),
                Span::unknown(),
            ));
        }

        let version = u16::from_le_bytes(reader.array::<2>()?);
        if version != FORMAT_VERSION {
            return Err(Error::Parser(
                format!(
                    "unknown bytecode format version {version}: this build reads version {}",
                    FORMAT_VERSION
                ),
                Span::unknown(),
            ));
        }

        // `NO_CONST` is a reserved index, so a pool that could reach it would make the
        // operand ambiguous. It is the maximum `u32`, so equality is the whole
        // of this check; it is refused from the declared count, before any
        // entry is read or anything is allocated.
        let constant_count = reader.u32()?;
        if constant_count == NO_CONST {
            return Err(Error::Parser(
                format!(
                    "a file claims {constant_count} constants, which reaches the reserved index \
                     {NO_CONST} that means 'no constant'",
                ),
                Span::unknown(),
            ));
        }
        let constants = reader.count(constant_count, "constant", 1, |reader: &mut Reader| {
            reader.constant()
        })?;

        let main = reader.block(0)?;

        if reader.pos != bytes.len() {
            return Err(Error::Parser(
                format!(
                    "{} bytes follow the last block of a Redblue bytecode file",
                    bytes.len() - reader.pos
                ),
                Span::unknown(),
            ));
        }

        Ok(Chunk { constants, main })
    }

    /// The text form of this chunk. See
    /// [`disassemble`](crate::bytecode::disassemble).
    pub fn disassemble(&self) -> String {
        crate::bytecode::disasm::render(self)
    }

    /// Every block of the tree, `main` first, then each block's own children in
    /// order.
    ///
    /// Walks with an explicit stack, so the depth of the tree is bounded by the
    /// heap rather than by the call stack.
    pub fn all_blocks(&self) -> Vec<&Block> {
        let mut all = Vec::new();
        let mut pending = vec![&self.main];
        while let Some(block) = pending.pop() {
            all.push(block);
            pending.extend(block.blocks.iter().rev());
        }
        all
    }

    /// Whether any block contains an `import`.
    ///
    /// The bytecode VM has no syntax tree, so this is how its pre-run manifest
    /// check knows whether a malformed manifest has an `import` at which to be
    /// reported, exactly as the tree-walking VM asks the program.
    pub fn has_import(&self) -> bool {
        self.all_blocks().iter().any(|block| {
            block
                .code
                .iter()
                .any(|instruction| instruction.opcode == Opcode::Import)
        })
    }
}

/// Compiles Redblue source to bytecode: the whole frontend, then codegen.
pub fn compile_source(source: &str) -> Result<Chunk> {
    Chunk::compile(source)
}

// ---------------------------------------------------------------------------
// Encoding
// ---------------------------------------------------------------------------

fn write_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_string(out: &mut Vec<u8>, text: &str) {
    write_u32(out, text.len() as u32);
    out.extend_from_slice(text.as_bytes());
}

fn write_constant(out: &mut Vec<u8>, constant: &Constant) {
    match constant {
        Constant::Nothing => out.push(0),
        Constant::Number(n) => {
            out.push(1);
            out.extend_from_slice(&n.to_le_bytes());
        }
        Constant::YesNo(b) => {
            out.push(2);
            out.push(u8::from(*b));
        }
        Constant::Text(text) => {
            out.push(3);
            write_string(out, text);
        }
        Constant::Pattern(pattern) => {
            out.push(4);
            write_pattern(out, pattern);
        }
    }
}

/// Writes one pattern, tag first, in the shape [`Reader::pattern`] reads.
///
/// The recursion is bounded by the pattern the parser accepted: it refuses to
/// build one deeper than [`crate::parser::MAX_PATTERN_DEPTH`], so the tree this
/// walks cannot be deeper than the tree that already fits on the stack.
fn write_pattern(out: &mut Vec<u8>, pattern: &crate::parser::Pattern) {
    use crate::parser::Pattern;
    match pattern {
        Pattern::Number(number) => {
            out.push(0);
            out.extend_from_slice(&number.to_le_bytes());
        }
        Pattern::Text(text) => {
            out.push(1);
            write_string(out, text);
        }
        Pattern::YesNo(flag) => {
            out.push(2);
            out.push(u8::from(*flag));
        }
        Pattern::Nothing => out.push(3),
        Pattern::Bind(name) => {
            out.push(4);
            write_string(out, name);
        }
        Pattern::List { items, rest } => {
            out.push(5);
            write_u32(out, items.len() as u32);
            for item in items {
                write_pattern(out, item);
            }
            match rest {
                Some(name) => {
                    out.push(1);
                    write_string(out, name);
                }
                None => out.push(0),
            }
        }
        Pattern::Record { fields } => {
            out.push(6);
            write_u32(out, fields.len() as u32);
            for (key, pattern) in fields {
                write_string(out, key);
                write_pattern(out, pattern);
            }
        }
    }
}

/// Writes `main` and every block nested in it, in the order a depth-first walk
/// visits them.
///
/// The pending blocks sit on the heap, not on the call stack: the walk costs
/// the same whether the tree is two deep or two hundred, and nothing here can
/// overflow. Children are pushed in reverse because the stack is popped from
/// its end, which makes them come out first-to-last.
fn write_block_tree(out: &mut Vec<u8>, main: &Block) {
    let mut pending = vec![main];
    while let Some(block) = pending.pop() {
        out.push(block.kind as u8);
        write_u32(out, block.arity);
        write_u32(out, block.params.len() as u32);
        for param in &block.params {
            write_string(out, param);
        }
        write_string(out, &block.name);
        write_u32(out, block.code.len() as u32);
        for instruction in &block.code {
            out.push(instruction.opcode.to_byte());
            write_u32(out, instruction.arg);
            write_u32(out, instruction.aux);
            write_u32(out, instruction.line);
            write_u32(out, instruction.column);
        }
        write_u32(out, block.blocks.len() as u32);
        pending.extend(block.blocks.iter().rev());
    }
}

// ---------------------------------------------------------------------------
// Decoding
// ---------------------------------------------------------------------------

/// A cursor over the file that cannot be read past its end.
///
/// `count` is what keeps a declared length from becoming an allocation: the
/// smallest thing a single entry can be is one byte, so a count larger than
/// the bytes left is refused before `Vec::with_capacity` is reached.
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

/// The failure for any field that runs off the end of the file, or that claims
/// more entries than the file has bytes for.
fn shortfall(what: &str, remaining: usize) -> Error {
    Error::Parser(
        format!("truncated bytecode file: {what} needs more than the {remaining} bytes left"),
        Span::unknown(),
    )
}

impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        if count > self.remaining() {
            return Err(shortfall(&format!("{count} bytes"), self.remaining()));
        }
        let slice = &self.bytes[self.pos..self.pos + count];
        self.pos += count;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut bytes = [0u8; N];
        bytes.copy_from_slice(self.take(N)?);
        Ok(bytes)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// Reads `count` entries, refusing a count the file cannot hold.
    ///
    /// `per_entry` is the smallest number of bytes one entry can occupy; a
    /// count above `remaining / per_entry` is malformed, not merely large. The
    /// count itself is read by the caller, which is what lets a caller bound it
    /// before this is reached.
    fn count<T>(
        &mut self,
        count: u32,
        what: &str,
        per_entry: usize,
        mut read: impl FnMut(&mut Reader<'a>) -> Result<T>,
    ) -> Result<Vec<T>> {
        if per_entry > 0 && count as usize > self.remaining() / per_entry {
            return Err(shortfall(&format!("{count} {what}s"), self.remaining()));
        }

        let mut items = Vec::new();
        for index in 0..count {
            items.push(read(self).map_err(|e| annotate(what, index, e))?);
        }
        Ok(items)
    }

    fn string(&mut self, what: &str) -> Result<String> {
        let len = self.u32()? as usize;
        if len > self.remaining() {
            return Err(shortfall(
                &format!("a {what} of {len} bytes"),
                self.remaining(),
            ));
        }
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| {
            Error::Parser(
                format!("bytecode {what} is not valid UTF-8"),
                Span::unknown(),
            )
        })
    }

    fn constant(&mut self) -> Result<Constant> {
        match self.u8()? {
            0 => Ok(Constant::Nothing),
            1 => Ok(Constant::Number(f64::from_le_bytes(self.array()?))),
            2 => match self.u8()? {
                0 => Ok(Constant::YesNo(false)),
                1 => Ok(Constant::YesNo(true)),
                other => Err(Error::Parser(
                    format!("unknown yes/no constant byte {other}"),
                    Span::unknown(),
                )),
            },
            3 => Ok(Constant::Text(self.string("text constant")?)),
            4 => Ok(Constant::Pattern(self.pattern(0)?)),
            other => Err(Error::Parser(
                format!("unknown constant tag {other}"),
                Span::unknown(),
            )),
        }
    }

    /// Reads one pattern out of the pool, refusing one nested deeper than the
    /// parser would ever have written.
    ///
    /// A pattern nests by its own shape rather than by a declared count, so the
    /// depth is tracked here and checked before the recursion: a hostile file
    /// of nothing but `[` tags is refused as a diagnostic rather than turned
    /// into a stack overflow.
    fn pattern(&mut self, depth: usize) -> Result<crate::parser::Pattern> {
        use crate::parser::Pattern;
        if depth > crate::parser::MAX_PATTERN_DEPTH {
            return Err(Error::Parser(
                format!(
                    "bytecode pattern nests more than {} levels deep",
                    crate::parser::MAX_PATTERN_DEPTH
                ),
                Span::unknown(),
            ));
        }
        match self.u8()? {
            0 => Ok(Pattern::Number(f64::from_le_bytes(self.array()?))),
            1 => Ok(Pattern::Text(self.string("pattern text")?)),
            2 => match self.u8()? {
                0 => Ok(Pattern::YesNo(false)),
                1 => Ok(Pattern::YesNo(true)),
                other => Err(Error::Parser(
                    format!("unknown yes/no byte {other} in a pattern"),
                    Span::unknown(),
                )),
            },
            3 => Ok(Pattern::Nothing),
            4 => Ok(Pattern::Bind(self.string("pattern binding")?)),
            5 => {
                let count = self.u32()?;
                let items = self.count(count, "pattern item", 1, |reader: &mut Reader| {
                    reader.pattern(depth + 1)
                })?;
                let rest = match self.u8()? {
                    0 => None,
                    1 => Some(self.string("rest pattern binding")?),
                    other => {
                        return Err(Error::Parser(
                            format!("unknown rest-pattern marker {other}"),
                            Span::unknown(),
                        ))
                    }
                };
                Ok(Pattern::List { items, rest })
            }
            6 => {
                let count = self.u32()?;
                // A field is a length-prefixed key (at least four bytes for the
                // length) plus a one-byte pattern tag.
                let fields = self.count(count, "pattern field", 5, |reader: &mut Reader| {
                    let key = reader.string("pattern field name")?;
                    let pattern = reader.pattern(depth + 1)?;
                    Ok((key, pattern))
                })?;
                Ok(Pattern::Record { fields })
            }
            other => Err(Error::Parser(
                format!("unknown pattern tag {other}"),
                Span::unknown(),
            )),
        }
    }

    fn block(&mut self, depth: usize) -> Result<Block> {
        if depth > MAX_BLOCK_DEPTH {
            return Err(Error::Parser(
                format!("bytecode nests blocks more than {MAX_BLOCK_DEPTH} levels deep"),
                Span::unknown(),
            ));
        }

        let kind_byte = self.u8()?;
        let kind = BlockKind::from_byte(kind_byte).ok_or_else(|| {
            Error::Parser(format!("unknown block kind {kind_byte}"), Span::unknown())
        })?;

        let arity = self.u32()?;
        let param_count = self.u32()?;
        let params = self.count(param_count, "parameter name", 4, |reader: &mut Reader| {
            reader.string("parameter name")
        })?;
        let name = self.string("block name")?;
        let instruction_count = self.u32()?;
        let code = self.count(
            instruction_count,
            "instruction",
            INSTRUCTION_SIZE,
            |reader: &mut Reader| reader.instruction(),
        )?;
        let child_count = self.u32()?;
        let blocks = self.count(child_count, "block", 1, |reader: &mut Reader| {
            reader.block(depth + 1)
        })?;

        Ok(Block {
            name,
            kind,
            arity,
            params,
            code,
            blocks,
        })
    }

    fn instruction(&mut self) -> Result<Instruction> {
        let opcode_byte = self.u8()?;
        let opcode = Opcode::from_byte(opcode_byte).ok_or_else(|| {
            Error::Parser(
                format!(
                    "unknown opcode byte {opcode_byte} in bytecode format version {FORMAT_VERSION}"
                ),
                Span::unknown(),
            )
        })?;
        Ok(Instruction {
            opcode,
            arg: self.u32()?,
            aux: self.u32()?,
            line: self.u32()?,
            column: self.u32()?,
        })
    }
}

/// Names the entry a failure happened in, so a bad constant says which one.
fn annotate(what: &str, index: u32, error: Error) -> Error {
    match error {
        Error::Parser(message, span) => Error::Parser(format!("{what} {index}: {message}"), span),
        other => other,
    }
}

#[cfg(test)]
mod native_study_tests {
    use std::fs;
    use std::path::Path;

    use super::{compile_source, BlockKind, Chunk, FORMAT_VERSION, INSTRUCTION_SIZE, MAGIC};

    const RECOMMENDATION: &str = "## Recommendation

**Defer it.**

Build the native backend after the bytecode VM has slot-resolved names and some
form of type or shape feedback, and use Cranelift for the first implementation.
Do not build an LLVM AOT backend now, and do not describe the native backend as
the next step merely because it is the only remaining way to improve speed.

The deferral is not a rejection. The existing pipeline has already reached the
point where a backend is technically possible: the tree-walking frontend,
bytecode compiler, stable file format, disassembler, bytecode VM and
self-hosted fixed point all exist. What is missing is not a code generator
framework. It is the semantic layer a code generator needs to produce code that
is actually faster than the interpreter: resolved variables, closure layout,
object shape feedback, and a runtime ABI that preserves Redblue's visible
behaviour. Building machine-code emission before those exists would produce a
faster instruction decoder attached to the same dynamic hash lookups.

The concrete trigger for reversing the deferral is in
[When the recommendation would be wrong](#when-the-recommendation-would-be-wrong).";

    fn native_document() -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("NATIVE.md");
        let raw = fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!(
                "NATIVE.md should be readable at {}: {error}",
                path.display()
            )
        });
        raw.replace("\r\n", "\n")
    }

    #[test]
    fn native_study_records_a_recommendation_and_the_components_it_cites() {
        let document = native_document();

        let start = document
            .find("## Recommendation")
            .expect("NATIVE.md has no Recommendation section");
        let end = document
            .find("## What already exists")
            .expect("NATIVE.md has no section after Recommendation");
        assert!(
            start < end,
            "the Recommendation section should precede What already exists"
        );
        assert_eq!(
            document[start..end].trim_end(),
            RECOMMENDATION,
            "NATIVE.md's Recommendation section changed; update the study and this test together"
        );

        for (path, symbol) in [
            ("src/lib.rs", "run_source_in"),
            ("src/bytecode/format.rs", "compile"),
            ("src/bytecode/codegen.rs", "compile"),
            ("src/bytecode/codegen.rs", "Names"),
            ("src/bytecode/opcode.rs", "Opcode"),
            ("src/bytecode/opcode.rs", "from_byte"),
            ("src/bytecode/opcode.rs", "name"),
            ("src/bytecode/format.rs", "Chunk"),
            ("src/bytecode/format.rs", "Block"),
            ("src/bytecode/format.rs", "Instruction"),
            ("src/bytecode/format.rs", "Constant"),
            ("src/bytecode/format.rs", "encode"),
            ("src/bytecode/format.rs", "decode"),
            ("src/bytecode/format.rs", "FORMAT_VERSION"),
            ("src/bytecode/disasm.rs", "render"),
            ("src/bytecode/disasm.rs", "render_compact"),
            ("src/bytecode/disasm.rs", "redblue bytecode"),
            ("src/bytecode/vm.rs", "BytecodeVm"),
            ("src/bytecode/vm.rs", "run"),
            ("src/bytecode/vm.rs", "charge_step"),
            ("src/bytecode/vm.rs", "call_function"),
            ("src/interpreter.rs", "Vm"),
            ("src/interpreter.rs", "run"),
            ("src/interpreter.rs", "captured"),
            ("src/runtime.rs", "binary_op"),
            ("src/runtime.rs", "index"),
            ("src/runtime.rs", "property"),
            ("src/runtime.rs", "builtin"),
            ("src/value.rs", "Value"),
            ("src/value.rs", "Fields"),
            ("src/value.rs", "Captured"),
            ("src/value.rs", "FunctionBody"),
            ("src/value.rs", "FunctionValue"),
            ("src/value.rs", "Shared"),
            ("src/stdlib.rs", "builtins"),
            ("docs/BOOTSTRAP.md", "S3"),
            ("docs/BOOTSTRAP.md", "S4"),
            ("docs/BOOTSTRAP.md", "Rust fast path"),
            ("src/lib.rs", "compile"),
            ("src/lib.rs", "dis"),
            ("src/lib.rs", "vm"),
            ("src/lib.rs", "compile_command"),
            ("src/lib.rs", "dis_command"),
            ("src/lib.rs", "vm_command"),
            ("docs/BYTECODE.md", "A byte value already written"),
            ("docs/BYTECODE.md", "reads and writes"),
            ("Cargo.toml", "[dependencies]"),
            ("docs/PERFORMANCE_HISTORY.md", "Cranelift"),
            ("docs/FUTURE_ROADMAP_AND_DEFERRED.md", "Rust"),
            ("docs/FUTURE_ROADMAP_AND_DEFERRED.md", "LuaJIT"),
            ("LIBRARIES.md", "readability"),
            ("LIBRARIES.md", "The rule"),
            ("LIBRARIES.md", "native backend"),
        ] {
            let prefix = format!("{path}:");
            assert!(
                document.contains(prefix.as_str()),
                "NATIVE.md does not cite {path}"
            );
            let source_path = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
            let source = fs::read_to_string(&source_path).unwrap_or_else(|error| {
                panic!(
                    "the cited file should be readable at {}: {error}",
                    source_path.display()
                )
            });
            let line_count = source.lines().count();
            for segment in document.split(prefix.as_str()).skip(1) {
                let digits: String = segment.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(line) = digits.parse::<usize>() {
                    assert!(
                        line >= 1 && line <= line_count,
                        "NATIVE.md cites {path}:{line}, past the end of {path} ({line_count} lines)"
                    );
                }
            }
            assert!(
                source.lines().any(|line| line.contains(symbol)),
                "NATIVE.md cites {path} for `{symbol}`, which is missing from {path}"
            );
        }

        let value_source =
            fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/value.rs"))
                .expect("src/value.rs should be readable");
        let enum_start = value_source
            .find("pub enum ValueKind {")
            .expect("src/value.rs should define the ValueKind enum");
        let enum_body = &value_source[enum_start..];
        let enum_body = &enum_body[..enum_body
            .find("\n}")
            .expect("the Value enum should close at column zero")];
        let variant_count = enum_body
            .lines()
            .skip(1)
            .filter(|line| {
                let trimmed = line.trim();
                !trimmed.is_empty()
                    && !trimmed.starts_with("///")
                    && !trimmed.starts_with("#[")
                    && line.starts_with("    ")
                    && !line.starts_with("     ")
                    && trimmed
                        .chars()
                        .next()
                        .is_some_and(|character| character.is_ascii_uppercase())
            })
            .count();
        assert_eq!(
            variant_count, 14,
            "the ValueKind enum should have exactly fourteen variants"
        );
        assert!(
            document.contains("`ValueKind` is a Rust enum with fourteen variants"),
            "NATIVE.md should say ValueKind has fourteen variants"
        );
        assert!(
            document.contains("`ValueKind` is an enum of fourteen\n  variants"),
            "NATIVE.md should repeat the fourteen-variant count in its speedup analysis"
        );
    }

    #[test]
    fn native_study_pins_the_bytecode_surface_a_backend_would_consume() {
        let document = native_document();
        let marker = "## Effect on `.rbc` version ";
        let version_at = document
            .find(marker)
            .map(|index| index + marker.len())
            .expect("NATIVE.md should describe the .rbc version a backend consumes");
        let documented_version: String = document[version_at..]
            .chars()
            .take_while(|character| character.is_ascii_digit())
            .collect();
        let documented_version: u16 = documented_version
            .parse()
            .expect("the .rbc version heading should start with a number");
        assert_eq!(
            FORMAT_VERSION, documented_version,
            "the build must implement the .rbc version the study documents"
        );
        assert_eq!(INSTRUCTION_SIZE, 17);
        assert_eq!(MAGIC, *b"RED\x1a");

        let chunk =
            compile_source("set x to 2 + 3\nsay x\n").expect("the sample program should compile");
        assert!(!chunk.main.code.is_empty());

        let bytes = chunk.encode();
        let decoded = Chunk::decode(&bytes).expect("a chunk this module wrote should decode");
        assert_eq!(decoded, chunk);

        let listing = decoded.disassemble();
        assert!(
            listing.contains("SAY"),
            "the disassembly should name the SAY instruction, got:\n{listing}"
        );
        assert!(
            listing.contains(&format!("v{FORMAT_VERSION}")),
            "the disassembly should name format version {FORMAT_VERSION}, got:\n{listing}"
        );
    }

    #[test]
    fn edge_native_study_rejects_an_unknown_future_bytecode_version() {
        let chunk = compile_source("say 1\n").expect("the sample program should compile");
        let mut bytes = chunk.encode();
        let version_at = MAGIC.len();
        let future = FORMAT_VERSION + 1;
        bytes[version_at..version_at + 2].copy_from_slice(&future.to_le_bytes());

        let error = Chunk::decode(&bytes)
            .expect_err("a bytecode file from a future format version must be refused");
        let message = error.to_string();

        assert!(
            message.contains("unknown bytecode format version"),
            "the refusal should name the version problem, got: {message}"
        );
        assert!(
            message.contains(&future.to_string()),
            "the refusal should name version {future}, got: {message}"
        );
    }

    #[test]
    fn edge_native_study_rejects_a_truncated_chunk() {
        let chunk = compile_source("say 1\n").expect("the sample program should compile");
        let bytes = chunk.encode();
        let truncated = &bytes[..bytes.len() - 1];

        let result = Chunk::decode(truncated);
        assert!(
            result.is_err(),
            "a chunk that ends one byte early must be refused, not decoded"
        );
        let message = result.unwrap_err().to_string();
        assert!(
            message.contains("truncated bytecode file"),
            "the refusal should name the truncation, got: {message}"
        );
    }

    #[test]
    fn edge_native_study_rejects_a_foreign_magic() {
        let chunk = compile_source("say 1\n").expect("the sample program should compile");
        let mut bytes = chunk.encode();
        bytes[0] = b'X';

        let result = Chunk::decode(&bytes);
        assert!(
            result.is_err(),
            "a file whose magic is not RED\\x1a must be refused"
        );
        let message = result.unwrap_err().to_string();
        assert!(
            message.contains("not a Redblue bytecode file"),
            "the refusal should name the bad magic, got: {message}"
        );
    }

    #[test]
    fn edge_native_study_empty_source_compiles_to_an_empty_chunk() {
        let chunk = compile_source("").expect("an empty program should compile");
        assert!(
            chunk.main.code.is_empty(),
            "an empty program should emit no instructions, got {:?}",
            chunk.main.code
        );

        let decoded = Chunk::decode(&chunk.encode()).expect("an empty chunk should round trip");
        assert_eq!(decoded, chunk);
        assert!(
            decoded
                .disassemble()
                .contains(&format!("v{FORMAT_VERSION}")),
            "the empty chunk should still disassemble with the format version"
        );
    }

    /// A minimal file at the current format version whose one constant is a
    /// pattern with the given bytes, followed by an empty `main` block.
    fn raw_chunk_with_pattern(pattern_bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        super::write_u32(&mut out, 1); // one constant
        out.push(4); // Constant::Pattern
        out.extend_from_slice(pattern_bytes);
        out.push(BlockKind::Main as u8);
        super::write_u32(&mut out, 0); // arity
        super::write_u32(&mut out, 0); // parameter count
        super::write_string(&mut out, "main");
        super::write_u32(&mut out, 0); // instruction count
        super::write_u32(&mut out, 0); // child count
        out
    }

    #[test]
    fn edge_pattern_constant_nested_past_limit_is_refused() {
        // The decoder is the only reader of a hostile `.rbc` file, so a pattern
        // nested past the parser's limit has to be refused here rather than
        // turned into a stack overflow. This builds the file by hand because the
        // parser would never have written one.
        let mut pattern = Vec::new();
        for _ in 0..(crate::parser::MAX_PATTERN_DEPTH + 6) {
            pattern.push(5); // a list pattern
            pattern.extend_from_slice(&1u32.to_le_bytes()); // with one item
        }
        pattern.push(3); // the innermost pattern: `nothing`

        let bytes = raw_chunk_with_pattern(&pattern);
        let error = Chunk::decode(&bytes)
            .expect_err("a pattern nested past the limit must be refused, not recursed into");
        let message = error.to_string();
        assert!(
            message.contains("pattern")
                && message.contains("nests")
                && message.contains(&crate::parser::MAX_PATTERN_DEPTH.to_string()),
            "the refusal should name the pattern depth and its limit, got: {message}"
        );
    }

    #[test]
    fn edge_pattern_constant_unknown_tags_are_refused() {
        // Rest marker `2` is neither "no rest" (0) nor "rest follows" (1).
        let mut rest_marker = vec![5]; // a list pattern
        rest_marker.extend_from_slice(&0u32.to_le_bytes()); // no items
        rest_marker.push(2); // an unknown rest marker
        let error = Chunk::decode(&raw_chunk_with_pattern(&rest_marker))
            .expect_err("an unknown rest marker must be refused");
        let message = error.to_string();
        assert!(
            message.contains("rest-pattern marker") && message.contains('2'),
            "the refusal should name the rest marker, got: {message}"
        );

        // Yes/no tag `2` is neither `no` (0) nor `yes` (1).
        let error = Chunk::decode(&raw_chunk_with_pattern(&[2, 2]))
            .expect_err("an unknown yes/no pattern byte must be refused");
        let message = error.to_string();
        assert!(
            message.contains("yes/no") && message.contains('2'),
            "the refusal should name the yes/no byte, got: {message}"
        );

        // Pattern tag `7` is not a form this build writes.
        let error = Chunk::decode(&raw_chunk_with_pattern(&[7]))
            .expect_err("an unknown pattern tag must be refused");
        let message = error.to_string();
        assert!(
            message.contains("pattern tag") && message.contains('7'),
            "the refusal should name the pattern tag, got: {message}"
        );
    }
}
