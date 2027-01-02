//! The Redblue bytecode format: compiler, `.rbc` encoding and disassembler.
//!
//! Bootstrap stage **S1a** defines the format: `rb compile` turns a `.rb`
//! program into a `.rbc` file and `rb dis` prints one back as text. Stage
//! **S1b** implements the bytecode VM (`rb vm`), so a `.rbc` can be run as well
//! as inspected.
//!
//! The format itself is written down in `docs/BYTECODE.md`, which is the
//! normative description; the submodules are the encoder, the decoder, the
//! disassembler and the bytecode VM for it.
//!
//! ```
//! use redblue::bytecode::{compile_source, disassemble, Chunk};
//!
//! let chunk = compile_source("say \"Hello, World!\"\n")?;
//! let bytes = chunk.encode();
//! assert_eq!(Chunk::decode(&bytes)?, chunk);
//! assert!(disassemble(&chunk).contains("SAY"));
//! # Ok::<(), redblue::Error>(())
//! ```

mod codegen;
mod disasm;
mod format;
pub mod ir;
#[cfg_attr(
    not(all(unix, target_arch = "x86_64")),
    allow(dead_code, unused_imports)
)]
pub mod jit;
mod opcode;
mod sra;
pub mod typed_ir;
pub mod vm;
pub mod wasm_emit;

pub use codegen::compile as compile_program;

/// Test support: runs the jump-threading pass on a caller-supplied block so
/// the Stage-2 Redblue mirror can be compared against the Rust implementation.
#[doc(hidden)]
pub fn thread_jumps_for_test(code: &mut [Instruction]) {
    codegen::thread_jumps(code);
}
pub use disasm::render as disassemble;
pub use disasm::render_annotated as disassemble_annotated;
pub use disasm::render_compact as disassemble_compact;
pub use format::{
    compile_source, Block, BlockKind, Chunk, Constant, Instruction, FORMAT_VERSION,
    INSTRUCTION_SIZE, MAGIC, MAX_BLOCK_DEPTH, NO_BLOCK, NO_CONST,
};
pub use opcode::Opcode;
pub use opcode::END_TRY_MARKER;
pub use opcode::MIGHT_FAIL_END_MARKER;
pub use opcode::MODULE_PROPERTY_RECEIVER_LOAD;
pub use opcode::SET_PROPERTY_RECEIVER_LOAD;
pub use opcode::STATEMENT_MARKER;
