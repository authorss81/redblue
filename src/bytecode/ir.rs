//! A verified SSA/IR lowering skeleton over the core bytecode instructions.
//!
//! This is the first half of phase 191's bytecode-to-IR path: a block-local
//! control-flow graph builder and stack-to-SSA lowering for the opcodes a hot
//! loop is made of. It is deliberately a *skeleton*: execution still happens
//! in the bytecode VM, and the lowering pass runs only to prove that a hot block
//! can be translated and verified without mutating what a program observes.
//!
//! Supported instructions are the core stack, binding, arithmetic, branch and
//! loop-setup opcodes. Anything outside that set is refused with
//! [`LowerError::UnsupportedOpcode`] so the VM can fall back to interpreting the
//! bytecode unchanged instead of guessing at semantics.
//!
//! Every lowered function is checked by [`verify_function`] before
//! [`lower_block`] returns it: block targets, unique SSA definitions, phi
//! predecessor lists, dominance of every use (a use outside its own block in
//! an unreachable block has no dominator and is refused), and the operand
//! shapes of each IR operation are all verified. Stack-entry heights are
//! checked by the lowerer's dataflow pass before the IR is built. Unreachable
//! basic blocks are emitted empty with a `Return(None)` terminator so dead code
//! after a `Return` never aborts lowering. The lowering and the verifier are
//! pure functions of the block and its constant pool.
//!
//! Lowering runs synchronously inside a single VM step, so [`lower_block`]
//! refuses blocks above [`MAX_LOWERED_INSTRUCTIONS`] or [`MAX_LOWERED_BLOCKS`]
//! with [`LowerError::TooLarge`] and the VM falls back to interpretation
//! instead of running unbounded verification work in one step.

use std::collections::BTreeSet;
use std::fmt;

use crate::bytecode::format::{loop_sites, Block, Constant, Instruction, LoopSite};
use crate::bytecode::opcode::{Opcode, MODULE_PROPERTY_RECEIVER_LOAD, SET_PROPERTY_RECEIVER_LOAD};

/// The index of a basic block inside an [`IrFunction`].
pub type BlockId = u32;

/// The index of an SSA value inside an [`IrFunction`].
pub type ValueId = u32;

/// Maximum number of bytecode instructions [`lower_block`] will lower.
///
/// Lowering runs synchronously inside one VM step, so its cost is bounded
/// independently of the VM's step budget; larger blocks fall back to
/// interpretation.
pub const MAX_LOWERED_INSTRUCTIONS: usize = 4_096;

/// Maximum number of basic blocks [`lower_block`] will lower.
pub const MAX_LOWERED_BLOCKS: usize = 256;

/// Why a block could not be lowered into verified SSA IR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LowerError {
    /// The instruction is outside the core lowering skeleton and must be left
    /// to the bytecode VM interpreter.
    UnsupportedOpcode { offset: u32, opcode: Opcode },
    /// A jump targets an instruction past the end of its block.
    JumpTargetOutOfBounds {
        offset: u32,
        target: u32,
        len: usize,
    },
    /// A constant-pool operand names an entry the chunk does not have.
    ConstantOutOfBounds { offset: u32, index: u32, len: usize },
    /// An instruction needs more stack operands than the block has pushed.
    StackUnderflow {
        offset: u32,
        opcode: Opcode,
        needed: usize,
        available: usize,
    },
    /// Two control-flow paths arrive at a block with different stack heights.
    StackDepthMismatch {
        block: BlockId,
        offset: u32,
        expected: usize,
        found: usize,
    },
    /// A CFG edge the verifier or phi builder needed was not recorded.
    MissingEdge { from: BlockId, to: BlockId },
    /// The block is larger than the bounded lowering limits.
    TooLarge {
        instructions: usize,
        max_instructions: usize,
        blocks: usize,
        max_blocks: usize,
    },
    /// The produced IR failed an SSA or CFG verification rule.
    Verification(String),
}

impl fmt::Display for LowerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LowerError::UnsupportedOpcode { offset, opcode } => {
                write!(
                    formatter,
                    "unsupported opcode {} at offset {offset}",
                    opcode.name()
                )
            }
            LowerError::JumpTargetOutOfBounds {
                offset,
                target,
                len,
            } => write!(
                formatter,
                "jump at offset {offset} targets {target}, past block length {len}"
            ),
            LowerError::ConstantOutOfBounds { offset, index, len } => write!(
                formatter,
                "constant {index} at offset {offset} is out of range for {len} constants"
            ),
            LowerError::StackUnderflow {
                offset,
                opcode,
                needed,
                available,
            } => write!(
                formatter,
                "{} at offset {offset} needs {needed} stack value(s), only {available} available",
                opcode.name()
            ),
            LowerError::StackDepthMismatch {
                block,
                offset,
                expected,
                found,
            } => write!(
                formatter,
                "block {block} at offset {offset} expects stack depth {expected}, found {found}"
            ),
            LowerError::MissingEdge { from, to } => {
                write!(
                    formatter,
                    "missing CFG edge from block {from} to block {to}"
                )
            }
            LowerError::TooLarge {
                instructions,
                max_instructions,
                blocks,
                max_blocks,
            } => write!(
                formatter,
                "block has {instructions} instruction(s) and {blocks} basic block(s), \
                 above lowering limits {max_instructions} and {max_blocks}"
            ),
            LowerError::Verification(message) => {
                write!(formatter, "IR verification failed: {message}")
            }
        }
    }
}

impl std::error::Error for LowerError {}

/// A lowered, verified block in SSA form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrFunction {
    /// The name of the source block.
    pub name: String,
    /// Basic blocks in deterministic source-offset order.
    pub blocks: Vec<IrBlock>,
    /// Number of SSA values allocated: valid ids are `0..value_count`.
    pub value_count: u32,
}

impl IrFunction {
    /// How many instructions and phis the lowered function holds.
    pub fn instruction_count(&self) -> usize {
        self.blocks
            .iter()
            .map(|block| block.phis.len() + block.instructions.len())
            .sum()
    }
}

/// One basic block of an [`IrFunction`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrBlock {
    pub id: BlockId,
    /// The bytecode offset this block starts at.
    pub offset: u32,
    /// Operand stack depth when the block is entered.
    pub stack_depth: usize,
    /// Stack-slot phis at the entry of a block with predecessors.
    pub phis: Vec<IrPhi>,
    /// Straight-line instructions before the terminator.
    pub instructions: Vec<IrInstruction>,
    /// How control leaves the block.
    pub terminator: IrTerminator,
}

/// An SSA phi for one operand-stack slot at a control-flow merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrPhi {
    pub result: ValueId,
    /// One incoming value per unique predecessor block, sorted by block id.
    pub inputs: Vec<(BlockId, ValueId)>,
}

/// One non-terminator IR instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrInstruction {
    /// The bytecode offset the instruction was lowered from.
    pub offset: u32,
    /// The result value this instruction defines, when it produces one.
    pub result: Option<ValueId>,
    pub op: IrOp,
}

/// The core operations the lowering skeleton understands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrOp {
    /// A filler or statement marker; no observable IR effect.
    Nop,
    /// Pushes `constants[arg]`.
    Const(u32),
    /// Reads the named variable.
    ///
    /// `receiver` is true when the load supplies the object of a
    /// `set OBJECT.field to value` statement. An unbound receiver yields
    /// `nothing` instead of `Unknown variable`, matching the bytecode VM and
    /// tree-walking interpreter; every other load keeps failing on a miss.
    Load { name: u32, receiver: bool },
    /// Binds the named variable to a value.
    Store { name: u32, value: ValueId },
    /// Binds a loop header's variable from the active loop sequence.
    StoreLoopVariable(u32),
    /// Releases a named binding after its last use.
    DropBinding(u32),
    /// A binary arithmetic, comparison or membership opcode.
    Binary {
        opcode: Opcode,
        left: ValueId,
        right: ValueId,
    },
    /// A unary `NEG` or `NOT` opcode.
    Unary { opcode: Opcode, operand: ValueId },
    /// A direct function call retained only in the call-aware lowering pass
    /// before direct-call inlining.
    Call { name: u32, args: Vec<ValueId> },
    /// Reads a helper routine's incoming parameter `index` from the native or
    /// portable frame. Produced only by direct-call helper lowering.
    Parameter(u32),
    /// Declares a function value for `DEF_FUNCTION`. `template` indexes the
    /// compile-time function declaration table.
    DefFunction {
        template: u32,
        name: String,
        params: Vec<String>,
    },
    /// Copies one SSA value into a fresh result slot.
    Copy(ValueId),
    /// Discards a stack value.
    Pop(ValueId),
    /// Prints a line to the program output.
    Say(ValueId),
    /// Prints a value in internal form.
    Print(ValueId),
    /// Initializes a loop sequence (`GET_ITER` / `GET_RANGE`).
    LoopSetup {
        opcode: Opcode,
        operands: Vec<ValueId>,
        aux: u32,
    },
    /// Declares a read-only constant binding.
    DeclareConst { name: u32, value: ValueId },
    /// Starts an object declaration whose fields follow before `FinishObject`.
    DefObject {
        name: u32,
        parent: Option<u32>,
    },
    /// Declares one field on the object currently being assembled.
    DefField { name: u32, value: ValueId },
    /// Completes the object declaration and produces its record value.
    FinishObject { name: u32 },
    /// Builds a record from `(key, value)` pairs.
    BuildRecord { pairs: Vec<(ValueId, ValueId)> },
    /// Reads `constants[name]` off the record or object in `receiver`.
    LoadProperty { receiver: ValueId, name: u32 },
}

/// How a basic block leaves to another block or returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrTerminator {
    /// Unconditional transfer to one block.
    Jump(BlockId),
    /// Pops `condition`: `if_true` when truthy, `if_false` otherwise.
    Branch {
        condition: ValueId,
        if_true: BlockId,
        if_false: BlockId,
    },
    /// Ends the block with an optional value.
    Return(Option<ValueId>),
}

/// Lowers `block` to verified SSA IR, or explains why it must stay interpreted.
pub fn lower_block(block: &Block, constants: &[Constant]) -> Result<IrFunction, LowerError> {
    lower_block_with_stack_layout(block, constants).map(|(function, _)| function)
}

/// Lowers `block` to verified SSA IR and records the SSA operand stack
/// immediately before every bytecode instruction.
///
/// The stack layout is used by deoptimization snapshots to reconstruct the
/// bytecode VM's operand stack at the exact instruction a native guard bailed
/// out from. Unreachable instructions keep an empty stack entry.
pub fn lower_block_with_stack_layout(
    block: &Block,
    constants: &[Constant],
) -> Result<(IrFunction, Vec<Vec<ValueId>>), LowerError> {
    lower_block_internal(block, constants, false)
}

/// Lowers a block that may contain direct `CALL` instructions, leaving them as
/// [`IrOp::Call`] so the JIT can inline monomorphic targets.
pub fn lower_block_with_calls_with_stack_layout(
    block: &Block,
    constants: &[Constant],
) -> Result<(IrFunction, Vec<Vec<ValueId>>), LowerError> {
    lower_block_internal(block, constants, true)
}

fn lower_block_internal(
    block: &Block,
    constants: &[Constant],
    allow_calls: bool,
) -> Result<(IrFunction, Vec<Vec<ValueId>>), LowerError> {
    let code = &block.code;
    let len = code.len();
    if len > MAX_LOWERED_INSTRUCTIONS {
        return Err(LowerError::TooLarge {
            instructions: len,
            max_instructions: MAX_LOWERED_INSTRUCTIONS,
            blocks: 0,
            max_blocks: MAX_LOWERED_BLOCKS,
        });
    }
    validate_instructions(code, constants, allow_calls)?;

    let loop_tops = loop_top_stores(code);
    let sites = loop_sites(block);
    let break_targets = break_skip_targets(code, &sites)?;
    let starts = block_starts(code, &break_targets, &sites);
    if starts.len() > MAX_LOWERED_BLOCKS {
        return Err(LowerError::TooLarge {
            instructions: len,
            max_instructions: MAX_LOWERED_INSTRUCTIONS,
            blocks: starts.len(),
            max_blocks: MAX_LOWERED_BLOCKS,
        });
    }
    let block_of = |offset: usize| -> Result<BlockId, LowerError> {
        starts
            .binary_search(&offset)
            .map(|index| index as BlockId)
            .map_err(|_| LowerError::Verification(format!("offset {offset} has no basic block")))
    };
    let block_count = starts.len();

    let edges = block_edges(code, len, &starts, &break_targets, &block_of)?;
    let depths = stack_depths(code, len, &starts, &loop_tops, &edges, allow_calls)?;

    let mut predecessors: Vec<Vec<BlockId>> = vec![Vec::new(); block_count];
    for (from, successors) in edges.iter().enumerate() {
        // Edges from unreachable blocks vanish with them: emitting those
        // blocks empty must not make a live block wait on a dead predecessor.
        if depths[from].is_none() {
            continue;
        }
        for &to in successors {
            let list = &mut predecessors[to as usize];
            if !list.contains(&(from as BlockId)) {
                list.push(from as BlockId);
            }
        }
    }
    for list in &mut predecessors {
        list.sort_unstable();
    }

    let mut next_value: ValueId = 0;
    let mut next_template: u32 = 0;
    let mut phis: Vec<Vec<IrPhi>> = Vec::with_capacity(block_count);
    for block_id in 0..block_count {
        let mut block_phis = Vec::new();
        if let Some(depth) = depths[block_id] {
            if !predecessors[block_id].is_empty() {
                for _ in 0..depth {
                    let result = next_value;
                    next_value += 1;
                    block_phis.push(IrPhi {
                        result,
                        inputs: Vec::new(),
                    });
                }
            }
        }
        phis.push(block_phis);
    }

    let mut instructions: Vec<Vec<IrInstruction>> = vec![Vec::new(); block_count];
    let mut terminators: Vec<Option<IrTerminator>> = vec![None; block_count];
    let mut outgoing: Vec<Vec<(BlockId, Vec<ValueId>)>> = vec![Vec::new(); block_count];
    let mut stack_before: Vec<Vec<ValueId>> = vec![Vec::new(); len];

    for block_id in 0..block_count {
        if depths[block_id].is_none() {
            // Dead code after a return (or another unreachable block) is not
            // lowered; its stack height is undefined, not zero.
            terminators[block_id] = Some(IrTerminator::Return(None));
            continue;
        }
        let start = starts[block_id];
        let end = starts.get(block_id + 1).copied().unwrap_or(len);
        let mut stack: Vec<ValueId> = phis[block_id].iter().map(|phi| phi.result).collect();
        let mut terminator = None;

        for offset in start..end {
            stack_before[offset] = stack.clone();
            let instruction = code[offset];
            let opcode = instruction.opcode;
            let offset_u32 = offset as u32;
            match opcode {
                Opcode::Nop => {
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: None,
                        op: IrOp::Nop,
                    });
                }
                Opcode::PushConst => {
                    let result = allocate(&mut next_value);
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: Some(result),
                        op: IrOp::Const(instruction.arg),
                    });
                    stack.push(result);
                }
                Opcode::Load => {
                    let result = allocate(&mut next_value);
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: Some(result),
                        op: IrOp::Load {
                            name: instruction.arg,
                            receiver: instruction.aux == SET_PROPERTY_RECEIVER_LOAD,
                        },
                    });
                    stack.push(result);
                }
                Opcode::Store => {
                    if loop_tops[offset] {
                        instructions[block_id].push(IrInstruction {
                            offset: offset_u32,
                            result: None,
                            op: IrOp::StoreLoopVariable(instruction.arg),
                        });
                    } else {
                        let values = pop_values(&mut stack, 1, offset_u32, opcode)?;
                        instructions[block_id].push(IrInstruction {
                            offset: offset_u32,
                            result: None,
                            op: IrOp::Store {
                                name: instruction.arg,
                                value: values[0],
                            },
                        });
                    }
                }
                Opcode::Drop => {
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: None,
                        op: IrOp::DropBinding(instruction.arg),
                    });
                }
                Opcode::DefFunction if allow_calls => {
                    let child = block.blocks.get(instruction.arg as usize).ok_or_else(|| {
                        LowerError::Verification(format!(
                            "DEF_FUNCTION at offset {offset_u32} names missing block {}",
                            instruction.arg
                        ))
                    })?;
                    let result = allocate(&mut next_value);
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: Some(result),
                        op: IrOp::DefFunction {
                            template: next_template,
                            name: child.name.clone(),
                            params: child.params.clone(),
                        },
                    });
                    next_template += 1;
                    stack.push(result);
                }
                Opcode::DeclareConst => {
                    let values = pop_values(&mut stack, 1, offset_u32, opcode)?;
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: None,
                        op: IrOp::DeclareConst {
                            name: instruction.arg,
                            value: values[0],
                        },
                    });
                }
                Opcode::DefObject => {
                    let name = following_store_name(code, offset, constants)?;
                    let parent = if instruction.aux == crate::bytecode::NO_CONST {
                        None
                    } else {
                        constant_text(constants, instruction.aux, offset_u32)?;
                        Some(instruction.aux)
                    };
                    let child = block.blocks.get(instruction.arg as usize).ok_or_else(|| {
                        LowerError::Verification(format!(
                            "DEF_OBJECT at offset {offset_u32} names missing block {}",
                            instruction.arg
                        ))
                    })?;
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: None,
                        op: IrOp::DefObject { name, parent },
                    });
                    lower_object_body(
                        child,
                        constants,
                        offset_u32,
                        &mut instructions[block_id],
                        &mut next_value,
                    )?;
                    let result = allocate(&mut next_value);
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: Some(result),
                        op: IrOp::FinishObject { name },
                    });
                    stack.push(result);
                }
                Opcode::DefField => {
                    let names = constant_text(constants, instruction.arg, offset_u32)?;
                    let _ = names;
                    let values = pop_values(&mut stack, 1, offset_u32, opcode)?;
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: None,
                        op: IrOp::DefField {
                            name: instruction.arg,
                            value: values[0],
                        },
                    });
                }
                Opcode::BuildRecord => {
                    let count = instruction.arg as usize;
                    let needed = count.checked_mul(2).ok_or(LowerError::TooLarge {
                        instructions: len,
                        max_instructions: MAX_LOWERED_INSTRUCTIONS,
                        blocks: 0,
                        max_blocks: MAX_LOWERED_BLOCKS,
                    })?;
                    let values = pop_values(&mut stack, needed, offset_u32, opcode)?;
                    let pairs = values
                        .chunks_exact(2)
                        .map(|pair| (pair[0], pair[1]))
                        .collect();
                    let result = allocate(&mut next_value);
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: Some(result),
                        op: IrOp::BuildRecord { pairs },
                    });
                    stack.push(result);
                }
                Opcode::LoadProperty => {
                    constant_text(constants, instruction.arg, offset_u32)?;
                    let values = pop_values(&mut stack, 1, offset_u32, opcode)?;
                    let result = allocate(&mut next_value);
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: Some(result),
                        op: IrOp::LoadProperty {
                            receiver: values[0],
                            name: instruction.arg,
                        },
                    });
                    stack.push(result);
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
                | Opcode::Or
                | Opcode::In => {
                    let values = pop_values(&mut stack, 2, offset_u32, opcode)?;
                    let result = allocate(&mut next_value);
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: Some(result),
                        op: IrOp::Binary {
                            opcode,
                            left: values[0],
                            right: values[1],
                        },
                    });
                    stack.push(result);
                }
                Opcode::Neg | Opcode::Not => {
                    let values = pop_values(&mut stack, 1, offset_u32, opcode)?;
                    let result = allocate(&mut next_value);
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: Some(result),
                        op: IrOp::Unary {
                            opcode,
                            operand: values[0],
                        },
                    });
                    stack.push(result);
                }
                Opcode::Call if allow_calls => {
                    let values =
                        pop_values(&mut stack, instruction.aux as usize, offset_u32, opcode)?;
                    let result = allocate(&mut next_value);
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: Some(result),
                        op: IrOp::Call {
                            name: instruction.arg,
                            args: values,
                        },
                    });
                    stack.push(result);
                }
                Opcode::Pop => {
                    let values = pop_values(&mut stack, 1, offset_u32, opcode)?;
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: None,
                        op: IrOp::Pop(values[0]),
                    });
                }
                Opcode::Say => {
                    let values = pop_values(&mut stack, 1, offset_u32, opcode)?;
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: None,
                        op: IrOp::Say(values[0]),
                    });
                }
                Opcode::Print => {
                    let values = pop_values(&mut stack, 1, offset_u32, opcode)?;
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: None,
                        op: IrOp::Print(values[0]),
                    });
                }
                Opcode::GetIter => {
                    let values = pop_values(&mut stack, 1, offset_u32, opcode)?;
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: None,
                        op: IrOp::LoopSetup {
                            opcode,
                            operands: values,
                            aux: instruction.aux,
                        },
                    });
                }
                Opcode::GetRange => {
                    let count = instruction.aux as usize;
                    let values = pop_values(&mut stack, count, offset_u32, opcode)?;
                    instructions[block_id].push(IrInstruction {
                        offset: offset_u32,
                        result: None,
                        op: IrOp::LoopSetup {
                            opcode,
                            operands: values,
                            aux: instruction.aux,
                        },
                    });
                }
                Opcode::Jump => {
                    let target = block_of(instruction.arg as usize)?;
                    terminator = Some(IrTerminator::Jump(target));
                    outgoing[block_id].push((target, stack.clone()));
                    break;
                }
                Opcode::JumpIfFalse => {
                    let values = pop_values(&mut stack, 1, offset_u32, opcode)?;
                    let target = block_of(instruction.arg as usize)?;
                    let fallthrough = block_of(end)?;
                    terminator = Some(IrTerminator::Branch {
                        condition: values[0],
                        if_true: fallthrough,
                        if_false: target,
                    });
                    outgoing[block_id].push((fallthrough, stack.clone()));
                    outgoing[block_id].push((target, stack.clone()));
                    break;
                }
                Opcode::Break | Opcode::Skip => {
                    let target = break_targets[offset].ok_or(LowerError::UnsupportedOpcode {
                        offset: offset_u32,
                        opcode,
                    })?;
                    let target = block_of(target)?;
                    terminator = Some(IrTerminator::Jump(target));
                    outgoing[block_id].push((target, stack.clone()));
                    break;
                }
                Opcode::Return => {
                    let values = pop_values(&mut stack, 1, offset_u32, opcode)?;
                    terminator = Some(IrTerminator::Return(Some(values[0])));
                    break;
                }
                // validate_instructions refused every opcode outside this list.
                _ => {
                    return Err(LowerError::UnsupportedOpcode {
                        offset: offset_u32,
                        opcode,
                    });
                }
            }
        }

        if terminator.is_none() {
            if end == len {
                terminator = Some(IrTerminator::Return(stack.last().copied()));
            } else {
                let next = block_of(end)?;
                terminator = Some(IrTerminator::Jump(next));
                outgoing[block_id].push((next, stack));
            }
        }
        terminators[block_id] = terminator;
    }

    for (block_id, block_phis) in phis.iter_mut().enumerate() {
        for (slot, phi) in block_phis.iter_mut().enumerate() {
            let mut inputs = Vec::with_capacity(predecessors[block_id].len());
            for &pred in &predecessors[block_id] {
                let stack = outgoing[pred as usize]
                    .iter()
                    .find(|(to, _)| *to == block_id as BlockId)
                    .map(|(_, values)| values)
                    .ok_or(LowerError::MissingEdge {
                        from: pred,
                        to: block_id as BlockId,
                    })?;
                let value = stack
                    .get(slot)
                    .copied()
                    .ok_or(LowerError::Verification(format!(
                        "predecessor block {pred} carries {} stack values, phi for slot {slot} \
                         in block {block_id} needs more",
                        stack.len()
                    )))?;
                inputs.push((pred, value));
            }
            phi.inputs = inputs;
        }
    }

    let mut ir_blocks = Vec::with_capacity(block_count);
    for block_id in 0..block_count {
        ir_blocks.push(IrBlock {
            id: block_id as BlockId,
            offset: starts[block_id] as u32,
            stack_depth: depths[block_id].unwrap_or(0),
            phis: std::mem::take(&mut phis[block_id]),
            instructions: std::mem::take(&mut instructions[block_id]),
            terminator: terminators[block_id]
                .clone()
                .unwrap_or(IrTerminator::Return(None)),
        });
    }

    let function = IrFunction {
        name: block.name.clone(),
        blocks: ir_blocks,
        value_count: next_value,
    };
    verify_function(&function)?;
    Ok((function, stack_before))
}

fn allocate(next_value: &mut ValueId) -> ValueId {
    let value = *next_value;
    *next_value += 1;
    value
}

fn constant_text(constants: &[Constant], index: u32, offset: u32) -> Result<String, LowerError> {
    match constants.get(index as usize) {
        Some(Constant::Text(text)) => Ok(text.clone()),
        Some(_) => Err(LowerError::Verification(format!(
            "constant {index} at offset {offset} is not text"
        ))),
        None => Err(LowerError::ConstantOutOfBounds {
            offset,
            index,
            len: constants.len(),
        }),
    }
}

fn following_store_name(
    code: &[Instruction],
    offset: usize,
    constants: &[Constant],
) -> Result<u32, LowerError> {
    match code.get(offset + 1) {
        Some(next) if next.opcode == Opcode::Store => {
            constant_text(constants, next.arg, offset as u32)?;
            Ok(next.arg)
        }
        _ => Err(LowerError::UnsupportedOpcode {
            offset: offset as u32,
            opcode: Opcode::DefObject,
        }),
    }
}

/// Lowers the straight-line field initializer portion of an object body into
/// the enclosing block. Nested control flow or calls stay on the VM.
fn lower_object_body(
    child: &crate::bytecode::format::Block,
    constants: &[Constant],
    parent_offset: u32,
    instructions: &mut Vec<IrInstruction>,
    next_value: &mut ValueId,
) -> Result<(), LowerError> {
    let mut stack = Vec::new();
    for instruction in &child.code {
        let opcode = instruction.opcode;
        let stack_op = |stack: &mut Vec<ValueId>,
                        pop: usize,
                        push: bool,
                        code: impl FnOnce(Vec<ValueId>) -> IrOp|
         -> Result<(), LowerError> {
            if stack.len() < pop {
                return Err(LowerError::StackUnderflow {
                    offset: parent_offset,
                    opcode,
                    needed: pop,
                    available: stack.len(),
                });
            }
            let start = stack.len() - pop;
            let values = stack.split_off(start);
            let result = if push {
                let result = allocate(next_value);
                instructions.push(IrInstruction {
                    offset: parent_offset,
                    result: Some(result),
                    op: code(values),
                });
                Some(result)
            } else {
                instructions.push(IrInstruction {
                    offset: parent_offset,
                    result: None,
                    op: code(values),
                });
                None
            };
            if let Some(result) = result {
                stack.push(result);
            }
            Ok(())
        };
        match opcode {
            Opcode::Nop => {}
            Opcode::PushConst => {
                if instruction.arg as usize >= constants.len() {
                    return Err(LowerError::ConstantOutOfBounds {
                        offset: parent_offset,
                        index: instruction.arg,
                        len: constants.len(),
                    });
                }
                let result = allocate(next_value);
                instructions.push(IrInstruction {
                    offset: parent_offset,
                    result: Some(result),
                    op: IrOp::Const(instruction.arg),
                });
                stack.push(result);
            }
            Opcode::Load => {
                if instruction.aux == MODULE_PROPERTY_RECEIVER_LOAD {
                    return Err(LowerError::UnsupportedOpcode {
                        offset: parent_offset,
                        opcode,
                    });
                }
                constant_text(constants, instruction.arg, parent_offset)?;
                stack_op(&mut stack, 0, true, |_| IrOp::Load {
                    name: instruction.arg,
                    receiver: instruction.aux == SET_PROPERTY_RECEIVER_LOAD,
                })?;
            }
            Opcode::DefField => {
                constant_text(constants, instruction.arg, parent_offset)?;
                stack_op(&mut stack, 1, false, |values| IrOp::DefField {
                    name: instruction.arg,
                    value: values[0],
                })?;
            }
            // Methods live on the object type, which the native subset does not
            // expose; the declaration itself still needs no field record entry.
            Opcode::DefMethod => {}
            Opcode::Binary => {
                stack_op(&mut stack, 2, true, |values| IrOp::Binary {
                    opcode,
                    left: values[0],
                    right: values[1],
                })?;
            }
            Opcode::Unary => {
                stack_op(&mut stack, 1, true, |values| IrOp::Unary {
                    opcode,
                    operand: values[0],
                })?;
            }
            Opcode::BuildRecord => {
                let count = instruction.arg as usize;
                let needed = count.checked_mul(2).ok_or(LowerError::UnsupportedOpcode {
                    offset: parent_offset,
                    opcode,
                })?;
                stack_op(&mut stack, needed, true, |values| IrOp::BuildRecord {
                    pairs: values
                        .chunks_exact(2)
                        .map(|pair| (pair[0], pair[1]))
                        .collect(),
                })?;
            }
            Opcode::LoadProperty => {
                constant_text(constants, instruction.arg, parent_offset)?;
                stack_op(&mut stack, 1, true, |values| IrOp::LoadProperty {
                    receiver: values[0],
                    name: instruction.arg,
                })?;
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
            | Opcode::Or
            | Opcode::In => {
                stack_op(&mut stack, 2, true, |values| IrOp::Binary {
                    opcode,
                    left: values[0],
                    right: values[1],
                })?;
            }
            Opcode::Neg | Opcode::Not => {
                stack_op(&mut stack, 1, true, |values| IrOp::Unary {
                    opcode,
                    operand: values[0],
                })?;
            }
            _ => {
                return Err(LowerError::UnsupportedOpcode {
                    offset: parent_offset,
                    opcode,
                })
            }
        }
    }
    if let Some(extra) = stack.last() {
        return Err(LowerError::Verification(format!(
            "object body at offset {parent_offset} left SSA value {extra} on its expression stack"
        )));
    }
    Ok(())
}

fn pop_values(
    stack: &mut Vec<ValueId>,
    count: usize,
    offset: u32,
    opcode: Opcode,
) -> Result<Vec<ValueId>, LowerError> {
    if stack.len() < count {
        return Err(LowerError::StackUnderflow {
            offset,
            opcode,
            needed: count,
            available: stack.len(),
        });
    }
    let start = stack.len() - count;
    Ok(stack.split_off(start))
}

fn validate_instructions(
    code: &[Instruction],
    constants: &[Constant],
    allow_calls: bool,
) -> Result<(), LowerError> {
    for (offset, instruction) in code.iter().enumerate() {
        let offset = offset as u32;
        let opcode = instruction.opcode;
        // The native/JIT/portable tiers do not model a module-namespace property
        // receiver: their `Load` lowering has no `MODULE_PROPERTY_RECEIVER_LOAD`
        // path and would read an unbound module name as an ordinary variable.
        // Refuse it here so those tiers fall back to the bytecode VM instead.
        if opcode == Opcode::Load && instruction.aux == MODULE_PROPERTY_RECEIVER_LOAD {
            return Err(LowerError::UnsupportedOpcode { offset, opcode });
        }
        let supported = matches!(
            opcode,
            Opcode::Nop
                | Opcode::PushConst
                | Opcode::Pop
                | Opcode::Load
                | Opcode::Store
                | Opcode::Drop
                | Opcode::DeclareConst
                | Opcode::Say
                | Opcode::Print
                | Opcode::Add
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
                | Opcode::Or
                | Opcode::In
                | Opcode::Neg
                | Opcode::Not
                | Opcode::GetIter
                | Opcode::GetRange
                | Opcode::Jump
                | Opcode::JumpIfFalse
                | Opcode::Break
                | Opcode::Skip
                | Opcode::Return
        ) || (allow_calls && matches!(opcode, Opcode::Call | Opcode::DefFunction));
        if !supported {
            return Err(LowerError::UnsupportedOpcode { offset, opcode });
        }
        let names_constant = matches!(
            opcode,
            Opcode::PushConst | Opcode::Load | Opcode::Store | Opcode::Drop | Opcode::DeclareConst
        ) || (opcode == Opcode::Call && allow_calls);
        if names_constant && instruction.arg as usize >= constants.len() {
            return Err(LowerError::ConstantOutOfBounds {
                offset,
                index: instruction.arg,
                len: constants.len(),
            });
        }
        if matches!(opcode, Opcode::Jump | Opcode::JumpIfFalse) {
            let target = instruction.arg as usize;
            if target > code.len() {
                return Err(LowerError::JumpTargetOutOfBounds {
                    offset,
                    target: instruction.arg,
                    len: code.len(),
                });
            }
        }
    }
    Ok(())
}

/// The `GET_ITER` / `GET_RANGE` that opens a sequence loop immediately above
/// its loop-variable `STORE`, if `top` is such a loop's header.
pub(crate) fn loop_iterator_setup(code: &[Instruction], top: u32) -> Option<&Instruction> {
    let previous = top.checked_sub(1).and_then(|at| code.get(at as usize))?;
    matches!(previous.opcode, Opcode::GetIter | Opcode::GetRange).then_some(previous)
}

fn loop_top_stores(code: &[Instruction]) -> Vec<bool> {
    let mut tops = vec![false; code.len()];
    for (index, instruction) in code.iter().enumerate() {
        // Mirror the VM's `store`: only an iterator loop's backward `JUMP`
        // whose target is the `STORE` immediately below `GET_ITER` /
        // `GET_RANGE` is a loop-variable store. A `JumpIfFalse` backedge is a
        // `repeat ... until` loop whose header is a filler, never a `STORE`.
        if instruction.opcode != Opcode::Jump {
            continue;
        }
        let target = instruction.arg as usize;
        if target < index
            && code
                .get(target)
                .is_some_and(|instruction| instruction.opcode == Opcode::Store)
            && loop_iterator_setup(code, instruction.arg).is_some()
        {
            tops[target] = true;
        }
    }
    tops
}

/// Resolves every `BREAK` / `SKIP` to the target instruction offset of its
/// innermost enclosing loop, mirroring the VM's loop lookup.
fn break_skip_targets(
    code: &[Instruction],
    sites: &[LoopSite],
) -> Result<Vec<Option<usize>>, LowerError> {
    let mut targets = vec![None; code.len()];
    for (offset, instruction) in code.iter().enumerate() {
        if !matches!(instruction.opcode, Opcode::Break | Opcode::Skip) {
            continue;
        }
        let site = sites
            .iter()
            .filter(|site| site.top as usize <= offset && offset <= site.back_edge as usize)
            .max_by_key(|site| site.top)
            .ok_or(LowerError::UnsupportedOpcode {
                offset: offset as u32,
                opcode: instruction.opcode,
            })?;
        targets[offset] = Some(if instruction.opcode == Opcode::Break {
            site.exit as usize
        } else {
            site.top as usize
        });
    }
    Ok(targets)
}

fn block_starts(
    code: &[Instruction],
    break_targets: &[Option<usize>],
    sites: &[LoopSite],
) -> Vec<usize> {
    let mut starts = BTreeSet::new();
    starts.insert(0);
    // A loop whose body always exits has no backward jump in the lowered
    // CFG, but its loop site still has to anchor a basic block at `top` so
    // the native loop plan can resolve the header.
    for site in sites {
        if !site.iterator {
            starts.insert(site.top as usize);
        }
    }
    for (index, instruction) in code.iter().enumerate() {
        match instruction.opcode {
            Opcode::Jump | Opcode::JumpIfFalse => {
                starts.insert(instruction.arg as usize);
                starts.insert(index + 1);
            }
            Opcode::Break | Opcode::Skip => {
                if let Some(target) = break_targets.get(index).copied().flatten() {
                    starts.insert(target);
                }
                starts.insert(index + 1);
            }
            Opcode::Return => {
                starts.insert(index + 1);
            }
            _ => {}
        }
    }
    starts.into_iter().collect()
}

fn block_edges(
    code: &[Instruction],
    len: usize,
    starts: &[usize],
    break_targets: &[Option<usize>],
    block_of: &impl Fn(usize) -> Result<BlockId, LowerError>,
) -> Result<Vec<Vec<BlockId>>, LowerError> {
    let mut edges = Vec::with_capacity(starts.len());
    for (block_id, &start) in starts.iter().enumerate() {
        let end = starts.get(block_id + 1).copied().unwrap_or(len);
        let mut successors = Vec::new();
        let last = if end > start {
            Some(code[end - 1])
        } else {
            None
        };
        match last.map(|instruction| instruction.opcode) {
            Some(Opcode::Jump) => {
                successors.push(block_of(code[end - 1].arg as usize)?);
            }
            Some(Opcode::JumpIfFalse) => {
                successors.push(block_of(code[end - 1].arg as usize)?);
                successors.push(block_of(end)?);
            }
            Some(Opcode::Break | Opcode::Skip) => {
                let target = break_targets.get(end - 1).copied().flatten().ok_or(
                    LowerError::UnsupportedOpcode {
                        offset: (end - 1) as u32,
                        opcode: code[end - 1].opcode,
                    },
                )?;
                successors.push(block_of(target)?);
            }
            Some(Opcode::Return) => {}
            _ => {
                if end < len {
                    successors.push(block_of(end)?);
                }
            }
        }
        successors.sort_unstable();
        successors.dedup();
        edges.push(successors);
    }
    Ok(edges)
}

fn stack_effect(
    instruction: Instruction,
    is_loop_top: bool,
    offset: u32,
    allow_calls: bool,
) -> Result<(usize, usize), LowerError> {
    let opcode = instruction.opcode;
    match opcode {
        Opcode::Call if allow_calls => Ok((instruction.aux as usize, 1)),
        Opcode::DefFunction if allow_calls => Ok((0, 1)),
        Opcode::Nop | Opcode::Drop => Ok((0, 0)),
        Opcode::PushConst | Opcode::Load => Ok((0, 1)),
        Opcode::Pop | Opcode::Say | Opcode::Print | Opcode::DeclareConst => Ok((1, 0)),
        Opcode::Store => {
            if is_loop_top {
                Ok((0, 0))
            } else {
                Ok((1, 0))
            }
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
        | Opcode::Or
        | Opcode::In => Ok((2, 1)),
        Opcode::Neg | Opcode::Not => Ok((1, 1)),
        Opcode::GetIter => Ok((1, 0)),
        Opcode::GetRange => Ok((instruction.aux as usize, 0)),
        Opcode::Jump => Ok((0, 0)),
        Opcode::Break | Opcode::Skip => Ok((0, 0)),
        Opcode::JumpIfFalse | Opcode::Return => Ok((1, 0)),
        _ => Err(LowerError::UnsupportedOpcode { offset, opcode }),
    }
}

fn stack_depths(
    code: &[Instruction],
    len: usize,
    starts: &[usize],
    loop_tops: &[bool],
    edges: &[Vec<BlockId>],
    allow_calls: bool,
) -> Result<Vec<Option<usize>>, LowerError> {
    let mut depths: Vec<Option<usize>> = vec![None; starts.len()];
    depths[0] = Some(0);
    let mut worklist = std::collections::VecDeque::new();
    worklist.push_back(0usize);

    while let Some(block_id) = worklist.pop_front() {
        let start = starts[block_id];
        let end = starts.get(block_id + 1).copied().unwrap_or(len);
        let Some(mut depth) = depths[block_id] else {
            continue;
        };
        for offset in start..end {
            let instruction = code[offset];
            let (pop, push) =
                stack_effect(instruction, loop_tops[offset], offset as u32, allow_calls)?;
            if depth < pop {
                return Err(LowerError::StackUnderflow {
                    offset: offset as u32,
                    opcode: instruction.opcode,
                    needed: pop,
                    available: depth,
                });
            }
            depth = depth - pop + push;
            if matches!(
                instruction.opcode,
                Opcode::Jump | Opcode::JumpIfFalse | Opcode::Break | Opcode::Skip | Opcode::Return
            ) {
                break;
            }
        }
        for &successor in &edges[block_id] {
            match depths[successor as usize] {
                None => {
                    depths[successor as usize] = Some(depth);
                    worklist.push_back(successor as usize);
                }
                Some(expected) if expected != depth => {
                    return Err(LowerError::StackDepthMismatch {
                        block: successor,
                        offset: starts[successor as usize] as u32,
                        expected,
                        found: depth,
                    });
                }
                Some(_) => {}
            }
        }
    }

    Ok(depths)
}

/// Verifies the SSA and CFG invariants of a lowered function.
///
/// Blocks must be stored in id order (`blocks[i].id == i`), the invariant the
/// JIT backends rely on when indexing block tables directly.
pub fn verify_function(function: &IrFunction) -> Result<(), LowerError> {
    let block_count = function.blocks.len();
    if block_count == 0 {
        return Err(LowerError::Verification(
            "function has no basic blocks".to_string(),
        ));
    }

    let mut predecessors: Vec<Vec<BlockId>> = vec![Vec::new(); block_count];
    let mut successors: Vec<Vec<BlockId>> = vec![Vec::new(); block_count];
    for (index, block) in function.blocks.iter().enumerate() {
        if block.id as usize != index {
            return Err(LowerError::Verification(format!(
                "block at index {index} has id {}",
                block.id
            )));
        }
        let mut add_edge = |to: BlockId| -> Result<(), LowerError> {
            let target = function.blocks.get(to as usize).ok_or_else(|| {
                LowerError::Verification(format!("block {index} targets missing block {to}"))
            })?;
            if target.id != to {
                return Err(LowerError::Verification(format!(
                    "block {index} targets block id {to} at the wrong slot"
                )));
            }
            if !successors[index].contains(&to) {
                successors[index].push(to);
            }
            if !predecessors[to as usize].contains(&(index as BlockId)) {
                predecessors[to as usize].push(index as BlockId);
            }
            Ok(())
        };
        match &block.terminator {
            IrTerminator::Jump(target) => add_edge(*target)?,
            IrTerminator::Branch {
                if_true, if_false, ..
            } => {
                add_edge(*if_true)?;
                add_edge(*if_false)?;
            }
            IrTerminator::Return(_) => {}
        }
    }
    for list in &mut predecessors {
        list.sort_unstable();
    }
    for list in &mut successors {
        list.sort_unstable();
    }

    #[derive(Clone, Copy)]
    struct DefSite {
        block: usize,
        position: usize,
    }

    let definition_sites: usize = function
        .blocks
        .iter()
        .map(|block| {
            block.phis.len()
                + block
                    .instructions
                    .iter()
                    .filter(|instruction| {
                        matches!(
                            instruction.op,
                            IrOp::Const(_)
                                | IrOp::Load { .. }
                                | IrOp::DefFunction { .. }
                                | IrOp::Copy(_)
                                | IrOp::Binary { .. }
                                | IrOp::Unary { .. }
                                | IrOp::Call { .. }
                                | IrOp::Parameter(_)
                        )
                    })
                    .count()
        })
        .sum();
    if function.value_count as usize > definition_sites {
        return Err(LowerError::Verification(format!(
            "value_count {} exceeds the {definition_sites} definition site(s) in the function",
            function.value_count
        )));
    }
    let mut definitions: Vec<Option<DefSite>> = vec![None; function.value_count as usize];
    let mut define = |value: ValueId, block: usize, position: usize| -> Result<(), LowerError> {
        let slot = definitions.get_mut(value as usize).ok_or_else(|| {
            LowerError::Verification(format!(
                "value {value} is past value_count {}",
                function.value_count
            ))
        })?;
        if slot.is_some() {
            return Err(LowerError::Verification(format!(
                "value {value} is defined more than once"
            )));
        }
        *slot = Some(DefSite { block, position });
        Ok(())
    };

    for (block_index, block) in function.blocks.iter().enumerate() {
        if !predecessors[block_index].is_empty() && block.phis.len() != block.stack_depth {
            return Err(LowerError::Verification(format!(
                "block {block_index} has {} phi(s) for stack depth {}",
                block.phis.len(),
                block.stack_depth
            )));
        }
        if predecessors[block_index].is_empty()
            && (!block.phis.is_empty() || block.stack_depth != 0)
        {
            return Err(LowerError::Verification(format!(
                "entry block {block_index} must have depth 0 and no phis"
            )));
        }
        for phi in &block.phis {
            define(phi.result, block_index, 0)?;
            if phi.inputs.len() != predecessors[block_index].len() {
                return Err(LowerError::Verification(format!(
                    "phi {} in block {block_index} has {} input(s) for {} predecessor(s)",
                    phi.result,
                    phi.inputs.len(),
                    predecessors[block_index].len()
                )));
            }
            let mut seen = BTreeSet::new();
            for &(pred, _) in &phi.inputs {
                if !predecessors[block_index].contains(&pred) {
                    return Err(LowerError::Verification(format!(
                        "phi {} in block {block_index} names non-predecessor {pred}",
                        phi.result
                    )));
                }
                if !seen.insert(pred) {
                    return Err(LowerError::Verification(format!(
                        "phi {} in block {block_index} repeats predecessor {pred}",
                        phi.result
                    )));
                }
            }
        }
        for (position, instruction) in block.instructions.iter().enumerate() {
            let produces = matches!(
                instruction.op,
                IrOp::Const(_)
                    | IrOp::Load { .. }
                    | IrOp::DefFunction { .. }
                    | IrOp::Copy(_)
                    | IrOp::Binary { .. }
                    | IrOp::Unary { .. }
                    | IrOp::Call { .. }
                    | IrOp::Parameter(_)
            );
            match (instruction.result, produces) {
                (Some(result), true) => define(result, block_index, position + 1)?,
                (None, false) => {}
                _ => {
                    return Err(LowerError::Verification(format!(
                        "instruction at offset {} has result {:?} but produces={produces}",
                        instruction.offset, instruction.result
                    )));
                }
            }
        }
    }

    for (value, definition) in definitions.iter().enumerate() {
        if definition.is_none() {
            return Err(LowerError::Verification(format!(
                "value {value} has no definition"
            )));
        }
    }

    // Cooper-Harvey-Kennedy dominators over the reverse postorder of the
    // reachable CFG: O(n) memory and near-linear time in practice, instead of
    // a boolean dominance matrix re-scanned to a fixed point (O(n²) memory,
    // O(n³) worst-case time). Lowering runs inside one VM step, so keeping the
    // per-call work small matters.
    let mut visited = vec![false; block_count];
    let mut postorder = Vec::with_capacity(block_count);
    let mut dfs: Vec<(usize, usize)> = vec![(0, 0)];
    visited[0] = true;
    while let Some((block, next_successor)) = dfs.last_mut() {
        let block = *block;
        if let Some(&successor) = successors[block].get(*next_successor) {
            *next_successor += 1;
            let successor = successor as usize;
            if !visited[successor] {
                visited[successor] = true;
                dfs.push((successor, 0));
            }
        } else {
            postorder.push(block);
            dfs.pop();
        }
    }
    let mut rpo_order = postorder;
    rpo_order.reverse();
    let mut rpo_number = vec![usize::MAX; block_count];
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

    let mut immediate_dominator = vec![None::<usize>; block_count];
    immediate_dominator[0] = Some(0);
    let mut changed = true;
    while changed {
        changed = false;
        for &block in rpo_order.iter().skip(1) {
            let mut new_dominator = None;
            for &pred in &predecessors[block] {
                let pred = pred as usize;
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

    // Build the dominator tree and assign DFS entry/exit times so dominance
    // queries are O(1): `a` dominates `b` iff `a`'s interval contains `b`'s.
    let mut dominator_children: Vec<Vec<usize>> = vec![Vec::new(); block_count];
    for (block, dominator) in immediate_dominator.iter().enumerate().skip(1) {
        if let Some(parent) = *dominator {
            dominator_children[parent].push(block);
        }
    }
    let mut entry = vec![0usize; block_count];
    let mut exit = vec![0usize; block_count];
    let mut timer = 0usize;
    let mut dominator_dfs: Vec<(usize, usize)> = vec![(0, 0)];
    entry[0] = timer;
    timer += 1;
    while let Some((block, next_child)) = dominator_dfs.last_mut() {
        let block = *block;
        if let Some(&child) = dominator_children[block].get(*next_child) {
            *next_child += 1;
            entry[child] = timer;
            timer += 1;
            dominator_dfs.push((child, 0));
        } else {
            exit[block] = timer;
            dominator_dfs.pop();
        }
    }
    let dominates = |a: usize, b: usize| -> bool {
        rpo_number[a] != usize::MAX
            && rpo_number[b] != usize::MAX
            && entry[a] <= entry[b]
            && exit[b] <= exit[a]
    };

    let definition_of = |value: ValueId| -> Result<DefSite, LowerError> {
        definitions
            .get(value as usize)
            .copied()
            .flatten()
            .ok_or_else(|| LowerError::Verification(format!("use of undefined value {value}")))
    };
    let check_use = |value: ValueId,
                     block: usize,
                     position: usize,
                     is_phi_input: bool|
     -> Result<(), LowerError> {
        let definition = definition_of(value)?;
        if is_phi_input {
            if definition.block != block && !dominates(definition.block, block) {
                return Err(LowerError::Verification(format!(
                    "value {value} is defined in block {} which does not dominate predecessor \
                     block {block}",
                    definition.block
                )));
            }
            return Ok(());
        }
        if definition.block == block {
            if definition.position >= position {
                return Err(LowerError::Verification(format!(
                    "value {value} is used before its definition in block {block}"
                )));
            }
        } else if !dominates(definition.block, block) {
            return Err(LowerError::Verification(format!(
                "value {value} is defined in block {} which does not dominate block {block}",
                definition.block
            )));
        }
        Ok(())
    };

    for (block_index, block) in function.blocks.iter().enumerate() {
        for phi in &block.phis {
            for &(pred, value) in &phi.inputs {
                check_use(value, pred as usize, usize::MAX, true)?;
            }
        }
        for (position, instruction) in block.instructions.iter().enumerate() {
            let position = position + 1;
            let uses: Vec<ValueId> = match &instruction.op {
                IrOp::Nop
                | IrOp::Const(_)
                | IrOp::Load { .. }
                | IrOp::DefFunction { .. }
                | IrOp::StoreLoopVariable(_)
                | IrOp::DropBinding(_)
                | IrOp::Parameter(_) => Vec::new(),
                IrOp::Copy(value) => vec![*value],
                IrOp::Store { value, .. } => vec![*value],
                IrOp::Binary { left, right, .. } => vec![*left, *right],
                IrOp::Unary { operand, .. } => vec![*operand],
                IrOp::Call { args, .. } => args.clone(),
                IrOp::Pop(value)
                | IrOp::Say(value)
                | IrOp::Print(value)
                | IrOp::DeclareConst { value, .. } => vec![*value],
                IrOp::LoopSetup { operands, .. } => operands.clone(),
            };
            for value in uses {
                check_use(value, block_index, position, false)?;
            }
        }
        let terminator_position = block.instructions.len() + 1;
        match &block.terminator {
            IrTerminator::Jump(_) => {}
            IrTerminator::Branch { condition, .. } => {
                check_use(*condition, block_index, terminator_position, false)?;
            }
            IrTerminator::Return(Some(value)) => {
                check_use(*value, block_index, terminator_position, false)?;
            }
            IrTerminator::Return(None) => {}
        }
    }

    Ok(())
}
