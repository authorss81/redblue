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
//! predecessor lists, stack-entry heights, dominance of every use, and the
//! operand shapes of each IR operation are all verified. The lowering and the
//! verifier are pure functions of the block and its constant pool.

use std::collections::BTreeSet;
use std::fmt;

use crate::bytecode::format::{Block, Constant, Instruction};
use crate::bytecode::opcode::Opcode;

/// The index of a basic block inside an [`IrFunction`].
pub type BlockId = u32;

/// The index of an SSA value inside an [`IrFunction`].
pub type ValueId = u32;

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
    Load(u32),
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
    let code = &block.code;
    let len = code.len();
    validate_instructions(code, constants)?;

    let loop_tops = loop_top_stores(code);
    let starts = block_starts(code);
    let block_of = |offset: usize| -> Result<BlockId, LowerError> {
        starts
            .binary_search(&offset)
            .map(|index| index as BlockId)
            .map_err(|_| LowerError::Verification(format!("offset {offset} has no basic block")))
    };
    let block_count = starts.len();

    let edges = block_edges(code, len, &starts, &block_of)?;
    let depths = stack_depths(code, len, &starts, &loop_tops, &edges)?;

    let mut predecessors: Vec<Vec<BlockId>> = vec![Vec::new(); block_count];
    for (from, successors) in edges.iter().enumerate() {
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
    let mut phis: Vec<Vec<IrPhi>> = Vec::with_capacity(block_count);
    for block_id in 0..block_count {
        let depth = depths[block_id];
        let mut block_phis = Vec::new();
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
        phis.push(block_phis);
    }

    let mut instructions: Vec<Vec<IrInstruction>> = vec![Vec::new(); block_count];
    let mut terminators: Vec<Option<IrTerminator>> = vec![None; block_count];
    let mut outgoing: Vec<Vec<(BlockId, Vec<ValueId>)>> = vec![Vec::new(); block_count];

    for block_id in 0..block_count {
        let start = starts[block_id];
        let end = starts.get(block_id + 1).copied().unwrap_or(len);
        let mut stack: Vec<ValueId> = phis[block_id].iter().map(|phi| phi.result).collect();
        let mut terminator = None;

        for offset in start..end {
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
                        op: IrOp::Load(instruction.arg),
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
            stack_depth: depths[block_id],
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
    Ok(function)
}

fn allocate(next_value: &mut ValueId) -> ValueId {
    let value = *next_value;
    *next_value += 1;
    value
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

fn validate_instructions(code: &[Instruction], constants: &[Constant]) -> Result<(), LowerError> {
    for (offset, instruction) in code.iter().enumerate() {
        let offset = offset as u32;
        let opcode = instruction.opcode;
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
                | Opcode::Return
        );
        if !supported {
            return Err(LowerError::UnsupportedOpcode { offset, opcode });
        }
        let names_constant = matches!(
            opcode,
            Opcode::PushConst | Opcode::Load | Opcode::Store | Opcode::Drop | Opcode::DeclareConst
        );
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

fn loop_top_stores(code: &[Instruction]) -> Vec<bool> {
    let mut tops = vec![false; code.len()];
    for (index, instruction) in code.iter().enumerate() {
        if !matches!(instruction.opcode, Opcode::Jump | Opcode::JumpIfFalse) {
            continue;
        }
        let target = instruction.arg as usize;
        if target < index
            && code
                .get(target)
                .is_some_and(|instruction| instruction.opcode == Opcode::Store)
        {
            tops[target] = true;
        }
    }
    tops
}

fn block_starts(code: &[Instruction]) -> Vec<usize> {
    let mut starts = BTreeSet::new();
    starts.insert(0);
    for (index, instruction) in code.iter().enumerate() {
        match instruction.opcode {
            Opcode::Jump | Opcode::JumpIfFalse => {
                starts.insert(instruction.arg as usize);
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

fn stack_effect(instruction: Instruction, is_loop_top: bool) -> Result<(usize, usize), LowerError> {
    let opcode = instruction.opcode;
    match opcode {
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
        Opcode::JumpIfFalse | Opcode::Return => Ok((1, 0)),
        _ => Err(LowerError::UnsupportedOpcode { offset: 0, opcode }),
    }
}

fn stack_depths(
    code: &[Instruction],
    len: usize,
    starts: &[usize],
    loop_tops: &[bool],
    edges: &[Vec<BlockId>],
) -> Result<Vec<usize>, LowerError> {
    let mut depths: Vec<Option<usize>> = vec![None; starts.len()];
    depths[0] = Some(0);
    let mut worklist = std::collections::VecDeque::new();
    worklist.push_back(0usize);

    while let Some(block_id) = worklist.pop_front() {
        let start = starts[block_id];
        let end = starts.get(block_id + 1).copied().unwrap_or(len);
        let mut depth = depths[block_id].unwrap_or(0);
        for offset in start..end {
            let instruction = code[offset];
            let (pop, push) = stack_effect(instruction, loop_tops[offset])?;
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
                Opcode::Jump | Opcode::JumpIfFalse | Opcode::Return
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

    Ok(depths.into_iter().map(|depth| depth.unwrap_or(0)).collect())
}

/// Verifies the SSA and CFG invariants of a lowered function.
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
                IrOp::Const(_) | IrOp::Load(_) | IrOp::Binary { .. } | IrOp::Unary { .. }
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

    let mut reachable = vec![false; block_count];
    let mut pending = vec![0usize];
    reachable[0] = true;
    while let Some(block) = pending.pop() {
        for &successor in &successors[block] {
            let successor = successor as usize;
            if !reachable[successor] {
                reachable[successor] = true;
                pending.push(successor);
            }
        }
    }

    let mut dominators = vec![vec![false; block_count]; block_count];
    for block in 0..block_count {
        if !reachable[block] {
            continue;
        }
        if block == 0 {
            dominators[block][0] = true;
        } else {
            dominators[block].copy_from_slice(&reachable);
        }
    }
    loop {
        let mut changed = false;
        for block in 1..block_count {
            if !reachable[block] {
                continue;
            }
            let reachable_preds: Vec<usize> = predecessors[block]
                .iter()
                .map(|pred| *pred as usize)
                .filter(|pred| reachable[*pred])
                .collect();
            if reachable_preds.is_empty() {
                continue;
            }
            let mut next = vec![false; block_count];
            for candidate in 0..block_count {
                if !reachable[candidate] {
                    continue;
                }
                let in_all = reachable_preds
                    .iter()
                    .all(|pred| dominators[*pred][candidate]);
                next[candidate] = candidate == block || in_all;
            }
            if next != dominators[block] {
                dominators[block] = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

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
            if definition.block != block && reachable[block] && !dominators[block][definition.block]
            {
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
        } else if reachable[block] && !dominators[block][definition.block] {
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
                | IrOp::Load(_)
                | IrOp::StoreLoopVariable(_)
                | IrOp::DropBinding(_) => Vec::new(),
                IrOp::Store { value, .. } => vec![*value],
                IrOp::Binary { left, right, .. } => vec![*left, *right],
                IrOp::Unary { operand, .. } => vec![*operand],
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
