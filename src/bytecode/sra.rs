//! Escape analysis for non-escaping temporary records.
//!
//! The analysis runs over compiled bytecode, so it needs no extra field in the
//! on-disk format: a `.rbc` written by any compiler carrying a record literal
//! still encodes the same instructions. A block is given a plan only when one
//! binding in that block is assigned one record literal and every use of that
//! binding in the whole chunk is a field read or write whose field the literal
//! initially has. Any other use — returning it, putting it in a list, passing
//! it as a value, aliasing it, or mentioning it from a nested closure body,
//! even one written in a branch that need not run — leaves the block without a
//! plan so the VM builds a real record.
//!
//! A plan only names the instructions the VM intercepts; it never changes
//! instruction offsets or encoded bytes. The VM keeps the candidate's fields
//! in scalar slots for the life of its frame and materialises the record into
//! globals when that frame finishes, so values observed after the frame still
//! have their record shape.

use std::sync::Arc;

use crate::bytecode::format::{loop_sites, Block, BlockKind, Chunk, Constant, Instruction};
use crate::bytecode::opcode::Opcode;
use crate::bytecode::STATEMENT_MARKER;

/// The slot value that discards a duplicate field value in a literal.
pub(crate) const DISCARD_FIELD: u32 = u32::MAX;

/// What the VM should do at one instruction offset in a planned block.
#[derive(Clone, Copy)]
pub(crate) enum SraAction {
    /// A record literal's key push constant: do not allocate or push the key.
    SkipKey,
    /// A record literal's `BUILD_RECORD`: pop the field values straight into
    /// scalar slots and push no record.
    BuildRecord { candidate: u32 },
    /// The `STORE` binding the literal to the candidate name: mark the
    /// candidate active and do nothing else.
    SkipStore { candidate: u32 },
    /// A `LOAD` of the candidate used as the receiver of a field read.
    ReadLoad { candidate: u32 },
    /// The `LOAD_PROPERTY` paired with that read: push the slot value.
    ReadProperty { candidate: u32, field: u32 },
    /// A `LOAD` of the candidate used as the object of `SET_PROPERTY`.
    WriteLoad { candidate: u32 },
    /// The `SET_PROPERTY` paired with that write: pop the value into its slot.
    WriteProperty { candidate: u32, field: u32 },
}

/// One scalar-replaced record binding.
#[derive(Clone)]
pub(crate) struct SraCandidate {
    /// The binding written by the literal.
    pub(crate) name: String,
    /// The record's fields, in literal insertion order.
    pub(crate) fields: Vec<String>,
    /// For each source pair in the literal, the field slot it writes, or
    /// [`DISCARD_FIELD`] for an earlier duplicate whose value the later pair
    /// replaces.
    pub(crate) literal_slots: Vec<u32>,
}

/// The escape plan for one block.
#[derive(Clone)]
pub(crate) struct SraPlan {
    pub(crate) candidates: Vec<SraCandidate>,
    /// One entry per instruction in the planned block, for the actions the VM
    /// intercepts. Other instructions remain `None`.
    pub(crate) actions: Vec<Option<SraAction>>,
}

/// Builds a plan for the block at `path` of `chunk`, if it has an eligible
/// temporary record.
pub(crate) fn analyze(chunk: &Chunk, path: &[u32]) -> Option<Arc<SraPlan>> {
    let (current, ancestors) = block_and_ancestors(chunk, path)?;
    if !block_allows_sra(current) {
        return None;
    }
    // A block under a `module` has module-local binding semantics this plan's
    // global materialisation does not model. Object methods are ordinary
    // frames with global bindings and do participate.
    if ancestors
        .iter()
        .any(|block| block.kind == BlockKind::Module)
    {
        return None;
    }
    if current.kind == BlockKind::Module || current.kind == BlockKind::Object {
        return None;
    }

    let code = &current.code;
    // Most blocks have no record literal at all, and they are entered on every
    // call. Do not allocate per-instruction analysis storage until there is
    // something here worth analysing.
    if !code
        .iter()
        .any(|instruction| instruction.opcode == Opcode::BuildRecord)
    {
        return None;
    }
    let mut starts_cache: Option<Vec<Option<usize>>> = None;
    let loops = loop_sites(current);

    let mut candidates: Vec<SraCandidate> = Vec::new();
    let mut all_actions: Vec<Option<SraAction>> = Vec::new();

    for build_idx in 0..code.len() {
        let instruction = code.get(build_idx)?;
        if instruction.opcode != Opcode::BuildRecord {
            continue;
        }
        let store_idx = build_idx.checked_add(1)?;
        let Some(store) = code.get(store_idx) else {
            continue;
        };
        if store.opcode != Opcode::Store {
            continue;
        }
        // A `STORE` next to another `STORE` is part of a multiple assignment,
        // whose rollback semantics a scalar slot does not model. Check both
        // sides of the store even though a compiled literal always puts
        // `BUILD_RECORD` before it: a malformed chunk or a future compiler can
        // put a run entry there, and a multi-target literal must stay on the
        // heap so a refused sibling store rolls it back.
        let joins_store_run = store_idx
            .checked_sub(1)
            .and_then(|index| code.get(index))
            .is_some_and(|previous| previous.opcode == Opcode::Store)
            || code
                .get(store_idx + 1)
                .is_some_and(|next| next.opcode == Opcode::Store);
        if joins_store_run {
            continue;
        }
        let Some(name) = constant_text(&chunk.constants, store.arg) else {
            continue;
        };
        if name.starts_with('$') || name.is_empty() {
            continue;
        }
        if current.params.iter().any(|param| param == name) {
            continue;
        }
        let pair_count = instruction.arg as usize;
        if pair_count > 0 && pair_count.saturating_mul(2) > build_idx {
            continue;
        }
        let Some((key_indices, keys)) =
            record_literal(&chunk.constants, code, build_idx, pair_count)
        else {
            continue;
        };

        // A jump into the literal's instructions would arrive without the
        // stack shape the plan assumes.
        let region_start = key_indices.first().copied().unwrap_or(build_idx);
        if has_jump_into(code, region_start, store_idx) {
            continue;
        }

        let mut fields: Vec<String> = Vec::new();
        let mut literal_slots: Vec<u32> = Vec::new();
        let mut literal_valid = true;
        for key in &keys {
            let slot = match fields.iter().position(|field| field == key) {
                Some(slot) => slot,
                None => {
                    fields.push(key.clone());
                    fields.len() - 1
                }
            };
            match u32::try_from(slot) {
                Ok(slot) => literal_slots.push(slot),
                Err(_) => {
                    literal_valid = false;
                    break;
                }
            }
        }
        if !literal_valid {
            continue;
        }
        // Only the last pair for a duplicated key is kept by `Fields::insert`.
        let mut seen = vec![false; fields.len()];
        for slot in literal_slots.iter_mut().rev() {
            let index = *slot as usize;
            if let Some(already) = seen.get_mut(index) {
                if *already {
                    *slot = DISCARD_FIELD;
                } else {
                    *already = true;
                }
            } else {
                literal_valid = false;
                break;
            }
        }
        if !literal_valid {
            continue;
        }

        let candidate_index = match u32::try_from(candidates.len()) {
            Ok(index) => index,
            Err(_) => continue,
        };
        if candidates.iter().any(|candidate| candidate.name == name) {
            continue;
        }

        let mut planned: Vec<(usize, SraAction)> = Vec::new();
        let push_action =
            |index: usize, action: SraAction, planned: &mut Vec<(usize, SraAction)>| -> bool {
                if index >= code.len() || planned.iter().any(|(at, _)| *at == index) {
                    return false;
                }
                planned.push((index, action));
                true
            };

        if !push_action(
            build_idx,
            SraAction::BuildRecord {
                candidate: candidate_index,
            },
            &mut planned,
        ) || !push_action(
            store_idx,
            SraAction::SkipStore {
                candidate: candidate_index,
            },
            &mut planned,
        ) {
            continue;
        }
        let mut keys_valid = true;
        for key_idx in key_indices {
            if !push_action(key_idx, SraAction::SkipKey, &mut planned) {
                keys_valid = false;
                break;
            }
        }
        if !keys_valid {
            continue;
        }

        // Find all writes to the candidate's fields. A write's target `LOAD`
        // is the first instruction after its statement marker.
        let mut write_loads: Vec<(usize, u32)> = Vec::new();
        let mut write_props: Vec<(usize, u32)> = Vec::new();
        let mut sites_valid = true;
        for (idx, candidate_instruction) in code.iter().enumerate() {
            if candidate_instruction.opcode != Opcode::SetProperty {
                continue;
            }
            let Some(target) = constant_text(&chunk.constants, candidate_instruction.arg) else {
                continue;
            };
            let Some((object, property)) = target.split_once('.') else {
                continue;
            };
            if object != name {
                continue;
            }
            let Some(field) = fields.iter().position(|field| field == property) else {
                sites_valid = false;
                break;
            };
            let Some(field) = u32::try_from(field).ok() else {
                sites_valid = false;
                break;
            };
            let starts = starts_cache.get_or_insert_with(|| statement_starts(code));
            let Some(marker) = starts.get(idx).copied().flatten() else {
                sites_valid = false;
                break;
            };
            let Some(load_idx) = marker.checked_add(1) else {
                sites_valid = false;
                break;
            };
            let Some(load) = code.get(load_idx) else {
                sites_valid = false;
                break;
            };
            if load.opcode != Opcode::Load
                || constant_text(&chunk.constants, load.arg) != Some(name)
            {
                sites_valid = false;
                break;
            }
            if !push_action(
                load_idx,
                SraAction::WriteLoad {
                    candidate: candidate_index,
                },
                &mut planned,
            ) || !push_action(
                idx,
                SraAction::WriteProperty {
                    candidate: candidate_index,
                    field,
                },
                &mut planned,
            ) {
                sites_valid = false;
                break;
            }
            write_loads.push((load_idx, field));
            write_props.push((idx, field));
        }
        if !sites_valid {
            continue;
        }

        // Every remaining use of the name in this block must be a field read:
        // a `LOAD` immediately followed by `LOAD_PROPERTY` for a field the
        // literal has.
        for (idx, candidate_instruction) in code.iter().enumerate() {
            if key_indices_contains(&planned, idx) {
                continue;
            }
            if candidate_instruction.opcode == Opcode::Load
                && constant_text(&chunk.constants, candidate_instruction.arg) == Some(name)
            {
                if write_loads.iter().any(|(load_idx, _)| *load_idx == idx) {
                    continue;
                }
                let Some(next) = code.get(idx + 1) else {
                    sites_valid = false;
                    break;
                };
                if next.opcode != Opcode::LoadProperty {
                    sites_valid = false;
                    break;
                }
                let Some(property) = constant_text(&chunk.constants, next.arg) else {
                    sites_valid = false;
                    break;
                };
                let Some(field) = fields.iter().position(|field| field == property) else {
                    sites_valid = false;
                    break;
                };
                let Some(field) = u32::try_from(field).ok() else {
                    sites_valid = false;
                    break;
                };
                if !push_action(
                    idx,
                    SraAction::ReadLoad {
                        candidate: candidate_index,
                    },
                    &mut planned,
                ) || !push_action(
                    idx + 1,
                    SraAction::ReadProperty {
                        candidate: candidate_index,
                        field,
                    },
                    &mut planned,
                ) {
                    sites_valid = false;
                    break;
                }
                continue;
            }
            if write_props
                .iter()
                .any(|(property_idx, _)| *property_idx == idx)
            {
                continue;
            }
            if idx == build_idx || idx == store_idx {
                continue;
            }
            if instruction_references_name(*candidate_instruction, &chunk.constants, name) {
                sites_valid = false;
                break;
            }
        }
        if !sites_valid {
            continue;
        }
        // A jump straight to any intercepted instruction (for example a
        // `ReadProperty` without its paired `ReadLoad`) would enter with the
        // wrong stack shape. Reject every planned action offset, not only the
        // literal region checked above.
        if has_jump_to_planned(code, &planned) {
            continue;
        }
        // A `break` leaves a sequence or post-test loop at its computed `exit`,
        // which is not an encoded operand of the `BREAK` instruction. (A loop's
        // `top` and a `while` loop's `exit` are encoded jump operands, so a
        // planned action there is already rejected by `has_jump_to_planned`
        // above.) Reject a plan that puts an intercepted instruction at `exit`,
        // where the indirect transfer would enter with the wrong operand stack
        // shape.
        if planned
            .iter()
            .any(|(index, _)| loops.iter().any(|site| *index == site.exit as usize))
        {
            continue;
        }
        // A property access inside a loop that does not also contain the
        // literal is a hot field site on a record created outside that loop,
        // not a per-turn temporary record. Intercepting it would save no
        // allocation and would bypass the inline cache for the hot read, so
        // leave the binding on the heap.
        let crosses_loop_boundary = planned.iter().any(|(index, _)| {
            loops.iter().any(|site| {
                let top = site.top as usize;
                let back_edge = site.back_edge as usize;
                *index >= top
                    && *index <= back_edge
                    && !(build_idx >= top && build_idx <= back_edge)
            })
        });
        if crosses_loop_boundary {
            continue;
        }

        // A name used anywhere in another block could be read from a closure or
        // another function. That includes a closure written inside a branch
        // that does not run, because bytecode analysis sees every child block.
        let mut escaped = false;
        for block in chunk.all_blocks() {
            if std::ptr::eq(block, current) {
                continue;
            }
            if block.params.iter().any(|param| param == name) {
                escaped = true;
                break;
            }
            if block.kind == BlockKind::CatchBody && block.name == name {
                escaped = true;
                break;
            }
            if block.code.iter().any(|other_instruction| {
                instruction_references_name(*other_instruction, &chunk.constants, name)
            }) {
                escaped = true;
                break;
            }
        }
        if escaped {
            continue;
        }

        // Merge the candidate's actions; a conflict means overlapping plans are
        // not something this analysis understands, so leave the whole block
        // alone. Only allocate the per-instruction action table once a
        // candidate has survived every eligibility check.
        if !merge_planned_actions(&mut all_actions, code.len(), &planned) {
            return None;
        }
        candidates.push(SraCandidate {
            name: name.to_string(),
            fields,
            literal_slots,
        });
    }

    if candidates.is_empty() {
        return None;
    }
    Some(Arc::new(SraPlan {
        candidates,
        actions: all_actions,
    }))
}

/// Whether the block uses only instructions whose execution cannot invoke
/// other code that might observe the candidate's global name.
fn block_allows_sra(block: &Block) -> bool {
    if !matches!(
        block.kind,
        BlockKind::Main | BlockKind::Function | BlockKind::Method | BlockKind::Test
    ) {
        return false;
    }
    block
        .code
        .iter()
        .all(|instruction| match instruction.opcode {
            Opcode::Call
            | Opcode::CallMethod
            | Opcode::Try
            | Opcode::Import
            | Opcode::Module
            | Opcode::DefObject
            | Opcode::DefMethod
            | Opcode::DefField
            | Opcode::Match
            | Opcode::EndMatch
            | Opcode::MatchFail
            | Opcode::Test
            | Opcode::MightFail => false,
            Opcode::Nop => instruction.arg == 0 || instruction.arg == STATEMENT_MARKER,
            _ => true,
        })
}

/// The block at `path` and the chain of blocks above it.
fn block_and_ancestors<'a>(chunk: &'a Chunk, path: &[u32]) -> Option<(&'a Block, Vec<&'a Block>)> {
    let mut block = &chunk.main;
    let mut ancestors = Vec::new();
    for index in path {
        ancestors.push(block);
        let next = block.blocks.get(*index as usize)?;
        block = next;
    }
    Some((block, ancestors))
}

fn constant_text(constants: &[Constant], index: u32) -> Option<&str> {
    match constants.get(index as usize) {
        Some(Constant::Text(text)) => Some(text.as_str()),
        _ => None,
    }
}

fn statement_starts(code: &[Instruction]) -> Vec<Option<usize>> {
    let mut starts = vec![None; code.len()];
    let mut last = None;
    for (index, instruction) in code.iter().enumerate() {
        if instruction.opcode == Opcode::Nop && instruction.arg == STATEMENT_MARKER {
            last = Some(index);
        }
        if let Some(slot) = starts.get_mut(index) {
            *slot = last;
        }
    }
    starts
}

fn key_indices_contains(planned: &[(usize, SraAction)], index: usize) -> bool {
    planned
        .iter()
        .any(|(at, action)| *at == index && matches!(action, SraAction::SkipKey))
}

/// Walks backwards over one record literal, returning its key constant
/// instructions and key texts in source order.
fn record_literal(
    constants: &[Constant],
    code: &[Instruction],
    build_idx: usize,
    pair_count: usize,
) -> Option<(Vec<usize>, Vec<String>)> {
    if pair_count == 0 {
        return Some((Vec::new(), Vec::new()));
    }
    let mut position = build_idx;
    let mut key_indices_rev = Vec::new();
    let mut keys_rev = Vec::new();
    for _ in 0..pair_count {
        let mut cumulative: i32 = 0;
        let mut value_start = None;
        while position > 0 {
            position -= 1;
            let instruction = code.get(position)?;
            let delta = expression_delta(*instruction, constants)?;
            cumulative = cumulative.checked_add(delta)?;
            if cumulative == 1 {
                value_start = Some(position);
                break;
            }
            if cumulative > 1 {
                return None;
            }
        }
        let start = value_start?;
        let key_idx = start.checked_sub(1)?;
        let key_instruction = code.get(key_idx)?;
        if key_instruction.opcode != Opcode::PushConst {
            return None;
        }
        let key = constant_text(constants, key_instruction.arg)?;
        keys_rev.push(key.to_string());
        key_indices_rev.push(key_idx);
        position = key_idx;
    }
    keys_rev.reverse();
    key_indices_rev.reverse();
    Some((key_indices_rev, keys_rev))
}

/// The operand-stack delta of an instruction that can appear inside an
/// expression, or `None` for control flow and anything the analysis does not
/// model.
fn expression_delta(instruction: Instruction, constants: &[Constant]) -> Option<i32> {
    let delta = match instruction.opcode {
        Opcode::PushConst | Opcode::Load | Opcode::DefFunction => 1,
        Opcode::LoadProperty | Opcode::Neg | Opcode::Not => 0,
        Opcode::Index => -1,
        Opcode::BuildList | Opcode::BuildText => {
            1i32.checked_sub(i32::try_from(instruction.arg).ok()?)?
        }
        Opcode::BuildRecord => {
            let pairs = i32::try_from(instruction.arg).ok()?;
            1i32.checked_sub(pairs.checked_mul(2)?)?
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
        | Opcode::In => -1,
        Opcode::Call => {
            let args = i32::try_from(instruction.aux).ok()?;
            1i32.checked_sub(args)?
        }
        Opcode::CallMethod => {
            let args = i32::try_from(instruction.aux).ok()?;
            let text = constant_text(constants, instruction.arg)?;
            if text.contains('.') {
                1i32.checked_sub(args)?
            } else {
                args.checked_neg()?
            }
        }
        Opcode::Expect => -1,
        _ => return None,
    };
    Some(delta)
}

/// Merges one candidate's planned actions into the block's action table.
///
/// Returns `false` when two planned actions target the same instruction, or
/// when the table cannot be allocated; the caller then discards the whole plan
/// so the block stays on ordinary heap records.
fn merge_planned_actions(
    all_actions: &mut Vec<Option<SraAction>>,
    instruction_count: usize,
    planned: &[(usize, SraAction)],
) -> bool {
    if all_actions.len() != instruction_count {
        if all_actions
            .try_reserve(instruction_count.saturating_sub(all_actions.len()))
            .is_err()
        {
            return false;
        }
        all_actions.resize(instruction_count, None);
    }
    if planned
        .iter()
        .any(|(index, _)| all_actions.get(*index).is_some_and(|slot| slot.is_some()))
    {
        return false;
    }
    for &(index, action) in planned {
        let Some(slot) = all_actions.get_mut(index) else {
            return false;
        };
        *slot = Some(action);
    }
    true
}

fn has_jump_into(code: &[Instruction], start: usize, end: usize) -> bool {
    code.iter().any(|instruction| {
        matches!(instruction.opcode, Opcode::Jump | Opcode::JumpIfFalse)
            && (instruction.arg as usize) >= start
            && (instruction.arg as usize) <= end
    })
}

fn has_jump_to_planned(code: &[Instruction], planned: &[(usize, SraAction)]) -> bool {
    code.iter().any(|instruction| {
        matches!(instruction.opcode, Opcode::Jump | Opcode::JumpIfFalse)
            && planned
                .iter()
                .any(|(index, _)| *index == instruction.arg as usize)
    })
}

fn instruction_references_name(
    instruction: Instruction,
    constants: &[Constant],
    name: &str,
) -> bool {
    match instruction.opcode {
        Opcode::Load | Opcode::Store | Opcode::Drop | Opcode::DeclareConst => {
            constant_text(constants, instruction.arg) == Some(name)
        }
        Opcode::Call => {
            constant_text(constants, instruction.arg).is_some_and(|called| called == name)
        }
        Opcode::CallMethod | Opcode::SetProperty => constant_text(constants, instruction.arg)
            .and_then(|target| target.split_once('.'))
            .is_some_and(|(object, _)| object == name),
        Opcode::Import => {
            constant_text(constants, instruction.arg) == Some(name)
                || constant_text(constants, instruction.aux) == Some(name)
        }
        Opcode::Export => constant_text(constants, instruction.arg) == Some(name),
        Opcode::Match => match constants.get(instruction.arg as usize) {
            Some(Constant::Pattern(pattern)) => pattern.binding_names().contains(&name),
            _ => false,
        },
        // `PUSH_CONST` may push the same interned text as the candidate's name
        // for an unrelated string literal or record key.
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::compile_program;
    use crate::lexer::Lexer;
    use crate::parser;

    #[test]
    fn edge_sra_conflicting_planned_actions_are_rejected() {
        let mut actions: Vec<Option<SraAction>> = Vec::new();
        let first = [(0usize, SraAction::SkipKey)];
        assert!(
            merge_planned_actions(&mut actions, 2, &first),
            "the first planned action must merge into an empty table"
        );
        let conflict = [(0usize, SraAction::SkipStore { candidate: 1 })];
        assert!(
            !merge_planned_actions(&mut actions, 2, &conflict),
            "an action overlapping an already planned instruction must be rejected"
        );
        assert!(
            matches!(actions.first(), Some(Some(SraAction::SkipKey))),
            "a rejected conflicting merge must not overwrite the existing action"
        );
        let disjoint = [(1usize, SraAction::BuildRecord { candidate: 1 })];
        assert!(
            merge_planned_actions(&mut actions, 2, &disjoint),
            "disjoint actions must merge normally"
        );
        assert!(
            matches!(
                actions.get(1),
                Some(Some(SraAction::BuildRecord { candidate: 1 }))
            ),
            "the disjoint action must be stored in its own slot"
        );
    }

    #[test]
    fn edge_sra_loop_exit_action_rejects_plan() {
        let tokens = Lexer::tokenize("repeat 3 times\n    set p to {x: 1}\nend\nsay p.x\n")
            .expect("the loop fixture must lex");
        let program = parser::parse(tokens).expect("the loop fixture must parse");
        let mut chunk = compile_program(&program).expect("the loop fixture must compile");
        assert!(
            analyze(&chunk, &[]).is_some(),
            "with a statement marker at the loop exit the candidate must be planned"
        );
        let back_edge = chunk
            .main
            .code
            .iter()
            .enumerate()
            .find_map(|(index, instruction)| {
                (instruction.opcode == Opcode::Jump && (instruction.arg as usize) < index)
                    .then_some(index)
            })
            .expect("the repeat loop must have a backward jump");
        let exit = back_edge + 1;
        assert_eq!(
            chunk.main.code[exit].opcode,
            Opcode::Nop,
            "the compiled loop exit starts at a statement marker"
        );
        chunk.main.code.remove(exit);
        assert!(
            analyze(&chunk, &[]).is_none(),
            "a loop exit that lands on a planned read must be rejected because \
             `break` would enter the paired action indirectly"
        );
    }
}
