//! Phase 156 — deterministic `DROP` insertion after a local's last use.
//!
//! A loop's per-turn variable, a function's parameters and a catch variable are
//! the bindings the compiler knows are local. Before this phase they stayed
//! alive until the frame or loop turn was torn down. These tests pin that a
//! `DROP` now follows the last reference, that branches and closures still see
//! the binding when they run, and that a malformed `DROP` is a clean error.

use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

use redblue::bytecode::vm::BytecodeVm;
use redblue::bytecode::{compile_source, Block, BlockKind, Chunk, Instruction, Opcode};
use redblue::Error;

fn run_bytecode(chunk: &Chunk) -> (Vec<String>, Result<(), String>) {
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let result = vm.run(chunk).map(|_| ()).map_err(|error| error.to_string());
    (vm.take_output(), result)
}

fn run_tree(source: &str) -> (Vec<String>, Result<(), String>) {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let program = redblue::parser::parse(tokens).expect("source should parse");
    redblue::analyzer::analyze(&program).expect("source should analyze");
    let (mut vm, result) = redblue::run_isolated(&program);
    (
        vm.take_output(),
        result.map(|_| ()).map_err(|error| error.to_string()),
    )
}

fn blocks_of_kind(block: &Block, kind: BlockKind) -> Vec<&Block> {
    let mut found: Vec<&Block> = block.blocks.iter().filter(|b| b.kind == kind).collect();
    for child in &block.blocks {
        found.extend(blocks_of_kind(child, kind));
    }
    found
}

fn names(block: &Block) -> Vec<&'static str> {
    block.code.iter().map(|i| i.opcode.name()).collect()
}

#[test]
fn edge_a_loop_variable_drops_after_its_last_use_before_the_turn_ends() {
    let chunk = compile_source("for each x in [1, 2, 3]\n    say x\nend\n")
        .expect("the program should compile");

    let code = &chunk.main.code;
    let load = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Load)
        .expect("the loop body reads its variable");
    let drop = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop)
        .unwrap_or_else(|| {
            panic!(
                "a loop variable must drop after its last use, got: {:?}",
                names(&chunk.main)
            )
        });
    assert!(
        drop > load,
        "the drop belongs after the read it follows: {drop} > {load}"
    );

    let back_edge = code
        .iter()
        .rposition(|instruction| instruction.opcode == Opcode::Jump)
        .expect("a sequence loop ends with a backward jump");
    assert!(
        drop < back_edge,
        "the drop must run before the turn jumps back, not after the loop"
    );
    assert_eq!(
        code[code[back_edge].arg as usize].opcode,
        Opcode::Store,
        "inserting the drop must leave the back edge pointing at the loop's store"
    );

    let (output, result) = run_bytecode(&chunk);
    assert_eq!(result, Ok(()));
    assert_eq!(output, vec!["1", "2", "3"]);
}

#[test]
fn edge_a_parameter_drops_before_an_early_return() {
    let source = concat!(
        "to pick(x)\n",
        "    if x is greater than 0 then\n",
        "        give back x\n",
        "    end\n",
        "    give back 0\n",
        "end\n",
        "say pick(5)\n",
        "say pick(-1)\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let functions = blocks_of_kind(&chunk.main, BlockKind::Function);
    let function = functions.first().expect("the function block exists");
    let code = &function.code;

    let early_drop = code
        .windows(2)
        .any(|pair| pair[0].opcode == Opcode::Drop && pair[1].opcode == Opcode::Return);
    assert!(
        early_drop,
        "a parameter dead at an early return drops before the return, got: {:?}",
        names(function)
    );

    let (output, result) = run_bytecode(&chunk);
    assert_eq!(result, Ok(()));
    assert_eq!(output, vec!["5", "0"]);
}

#[test]
fn edge_break_and_skip_keep_the_same_answer_on_both_engines() {
    let source = concat!(
        "to total(items)\n",
        "    set sum to 0\n",
        "    for each n in items\n",
        "        if n is 0 then\n",
        "            skip\n",
        "        end\n",
        "        if n is 9 then\n",
        "            break\n",
        "        end\n",
        "        set sum to sum + n\n",
        "    end\n",
        "    give back sum\n",
        "end\n",
        "say total([1, 0, 2, 9, 3])\n",
    );

    let chunk = compile_source(source).expect("the program should compile");
    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);

    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(tree_output, vec!["3"]);
}

#[test]
fn edge_a_closure_capture_still_sees_a_dropped_loop_variable() {
    let source = concat!(
        "to outer()\n",
        "    for each x in [1, 2, 3]\n",
        "        to getter()\n",
        "            give back x\n",
        "        end\n",
        "        say getter()\n",
        "    end\n",
        "end\n",
        "outer()\n",
    );

    let chunk = compile_source(source).expect("the program should compile");
    let functions = blocks_of_kind(&chunk.main, BlockKind::Function);
    let outer = functions.first().expect("the outer function block exists");
    let code = &outer.code;
    let define = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::DefFunction)
        .unwrap_or_else(|| {
            panic!(
                "the closure must be declared inside the loop, got: {:?}",
                names(outer)
            )
        });
    let call = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Call)
        .unwrap_or_else(|| {
            panic!(
                "the closure must be called inside the loop, got: {:?}",
                names(outer)
            )
        });
    let drop = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop)
        .unwrap_or_else(|| {
            panic!(
                "the dropped loop variable must emit a DROP, got: {:?}",
                names(outer)
            )
        });
    assert!(
        drop > define,
        "the drop must follow the DEF_FUNCTION that captures the variable: drop {drop} > define {define}, code {:?}",
        names(outer)
    );
    assert!(
        drop < call,
        "the drop must precede the call that still reads the captured value: drop {drop} < call {call}, code {:?}",
        names(outer)
    );
    let back_edge = code
        .iter()
        .rposition(|instruction| instruction.opcode == Opcode::Jump)
        .expect("the loop ends with a backward jump");
    assert!(
        drop < back_edge,
        "the closure must observe its turn's value before the drop: drop {drop} < back edge {back_edge}"
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);

    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(
        tree_output,
        vec!["1", "2", "3"],
        "the closure captured its own turn's value before the drop"
    );
}

#[test]
fn edge_a_drop_naming_a_missing_constant_is_a_clean_error() {
    let mut chunk = compile_source("say 1\n").expect("the program should compile");
    chunk.main.code.push(Instruction {
        opcode: Opcode::Drop,
        arg: 9_999,
        aux: 0,
        line: 0,
        column: 0,
    });

    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let error: Error = vm
        .run(&chunk)
        .expect_err("a DROP with no constant behind it must fail, not panic");
    assert!(
        error.message().contains("constant") || error.message().contains("index"),
        "the error should name the bad operand, got: {error}"
    );
}

#[test]
fn edge_catch_variable_drops_after_last_use_and_try_catch_matches_tree() {
    let source = concat!(
        "to boom()\n",
        "    give back 1 / 0\n",
        "end\n",
        "try\n",
        "    boom()\n",
        "catch e\n",
        "    say e\n",
        "end\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let catches = blocks_of_kind(&chunk.main, BlockKind::CatchBody);
    let catch = catches.first().expect("catch block exists");
    assert!(
        names(catch).contains(&"DROP"),
        "catch variable should be dropped after last use, got: {:?}",
        names(catch)
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);
    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert!(
        !tree_output.is_empty(),
        "catch should observe the error message"
    );
}

#[test]
fn edge_a_drop_naming_a_non_text_constant_is_a_clean_error() {
    let mut chunk = compile_source("say 1\n").expect("the program should compile");
    let number = chunk
        .constants
        .iter()
        .position(|constant| matches!(constant, redblue::bytecode::Constant::Number(_)))
        .expect("the literal 1 is in the constant pool");
    chunk.main.code.push(Instruction {
        opcode: Opcode::Drop,
        arg: number as u32,
        aux: 0,
        line: 0,
        column: 0,
    });

    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let error: Error = vm
        .run(&chunk)
        .expect_err("a DROP naming a number constant must fail, not panic");
    assert!(
        error.message().contains("name"),
        "the error should say a name was expected, got: {error}"
    );
}

#[test]
fn edge_a_drop_never_lands_inside_a_protected_try_region() {
    let source = concat!(
        "to guard(limit)\n",
        "    try\n",
        "        say 1 / limit\n",
        "    catch e\n",
        "        say \"caught\"\n",
        "    end\n",
        "    give back 0\n",
        "end\n",
        "say guard(1)\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let functions = blocks_of_kind(&chunk.main, BlockKind::Function);
    let function = functions.first().expect("the function block exists");
    let code = &function.code;

    let end_try = code
        .iter()
        .position(|instruction| {
            instruction.opcode == Opcode::Nop
                && instruction.arg == redblue::bytecode::END_TRY_MARKER
        })
        .unwrap_or_else(|| panic!("no END_TRY marker, got: {:?}", names(function)));
    let drop = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop)
        .unwrap_or_else(|| {
            panic!(
                "a parameter last used inside try must still drop, got: {:?}",
                names(function)
            )
        });
    assert!(
        drop > end_try,
        "the drop must wait for the protected region to close: drop {drop} > end_try {end_try}"
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);
    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(tree_output, vec!["1", "0"]);
}

#[test]
fn edge_nested_loops_drop_each_variable_before_its_own_back_edge() {
    let source = concat!(
        "for each x in [1, 2]\n",
        "    for each y in [10, 20]\n",
        "        say y\n",
        "    end\n",
        "    say x\n",
        "end\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let code = &chunk.main.code;
    let back_edges: Vec<usize> = code
        .iter()
        .enumerate()
        .filter(|(_, instruction)| {
            instruction.opcode == Opcode::Jump && (instruction.arg as usize) < code.len()
        })
        .map(|(index, _)| index)
        .filter(|index| code[*index].arg as usize <= *index)
        .collect();
    assert_eq!(back_edges.len(), 2, "two nested loops, two back edges");
    let drops: Vec<usize> = code
        .iter()
        .enumerate()
        .filter(|(_, instruction)| instruction.opcode == Opcode::Drop)
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        drops.len(),
        2,
        "each loop variable drops once, got: {:?}",
        names(&chunk.main)
    );
    assert!(
        drops[0] < back_edges[0],
        "the inner turn drops its variable before its own back edge"
    );
    assert!(
        drops[1] < back_edges[1],
        "the outer turn drops its variable before its own back edge"
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);
    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(tree_output, vec!["10", "20", "1", "10", "20", "2"]);
}

#[test]
fn edge_a_parameter_read_inside_a_loop_is_not_dropped_inside_it() {
    let source = concat!(
        "to scan(items)\n",
        "    for each n in [1, 2]\n",
        "        say items\n",
        "        say n\n",
        "    end\n",
        "    give back 0\n",
        "end\n",
        "say scan(7)\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let functions = blocks_of_kind(&chunk.main, BlockKind::Function);
    let function = functions.first().expect("the function block exists");
    let code = &function.code;

    let key_of = |name: &str| {
        chunk
            .constants
            .iter()
            .position(
                |constant| matches!(constant, redblue::bytecode::Constant::Text(text) if text == name),
            )
            .unwrap_or_else(|| panic!("the constant {name:?} must be in the pool"))
            as u32
    };
    let items_key = key_of("items");
    let n_key = key_of("n");

    let back_edge = code
        .iter()
        .rposition(|instruction| instruction.opcode == Opcode::Jump)
        .expect("the loop ends with a backward jump");
    let items_load = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Load && instruction.arg == items_key)
        .expect("the parameter is read inside the loop");
    assert!(
        items_load < back_edge,
        "the parameter read must occur inside the loop body"
    );

    let drops: Vec<u32> = code
        .iter()
        .filter(|instruction| instruction.opcode == Opcode::Drop)
        .map(|instruction| instruction.arg)
        .collect();
    assert!(
        drops.contains(&n_key),
        "the loop's own variable still drops, got: {:?}",
        names(function)
    );
    assert!(
        !drops.contains(&items_key),
        "a parameter last read inside another loop is conservatively left to \
         frame teardown: dropping inside the loop would make the next turn read \
         a stale outer binding, got drops {drops:?} in {:?}",
        names(function)
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);
    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(tree_output, vec!["7", "1", "7", "2", "0"]);
}

#[test]
fn edge_a_parameter_drop_waits_for_a_consecutive_store_run() {
    let source = concat!(
        "to single(x)\n",
        "    set y to x\n",
        "    give back y\n",
        "end\n",
        "to multi(x)\n",
        "    set a, b to 2, x\n",
        "    give back a + b\n",
        "end\n",
        "say single(5)\n",
        "say multi(5)\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let functions = blocks_of_kind(&chunk.main, BlockKind::Function);
    let key_of = |name: &str| {
        chunk
            .constants
            .iter()
            .position(
                |constant| matches!(constant, redblue::bytecode::Constant::Text(text) if text == name),
            )
            .unwrap_or_else(|| panic!("the constant {name:?} must be in the pool"))
            as u32
    };

    let single = functions
        .iter()
        .find(|block| block.name == "single")
        .expect("the single-assignment function exists");
    let x_key = key_of("x");
    let y_key = key_of("y");
    let code = &single.code;
    let load_x = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Load && instruction.arg == x_key)
        .unwrap_or_else(|| panic!("x is read, got: {:?}", names(single)));
    let store_y = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Store && instruction.arg == y_key)
        .unwrap_or_else(|| panic!("x is stored into y, got: {:?}", names(single)));
    let drop_x = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop && instruction.arg == x_key)
        .unwrap_or_else(|| panic!("the parameter x must drop, got: {:?}", names(single)));
    assert_eq!(
        store_y,
        load_x + 1,
        "`set y to x` loads x then stores y, got: {:?}",
        names(single)
    );
    assert_eq!(
        drop_x,
        store_y + 1,
        "the drop must wait until the whole store run finishes, got: {:?}",
        names(single)
    );

    let multi = functions
        .iter()
        .find(|block| block.name == "multi")
        .expect("the multiple-assignment function exists");
    let a_key = key_of("a");
    let b_key = key_of("b");
    let code = &multi.code;
    let stores: Vec<usize> = code
        .iter()
        .enumerate()
        .filter(|(_, instruction)| instruction.opcode == Opcode::Store)
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        stores.len(),
        2,
        "one multiple assignment emits two stores, got: {:?}",
        names(multi)
    );
    assert_eq!(
        stores[1],
        stores[0] + 1,
        "the stores are consecutive, got: {:?}",
        names(multi)
    );
    assert_eq!(code[stores[0]].arg, b_key);
    assert_eq!(code[stores[1]].arg, a_key);
    let drop_x = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop && instruction.arg == x_key)
        .unwrap_or_else(|| panic!("the parameter x must drop, got: {:?}", names(multi)));
    assert_eq!(
        drop_x,
        stores[1] + 1,
        "the drop must follow the entire store run, got: {:?}",
        names(multi)
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);
    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(tree_output, vec!["5", "7"]);
}

#[test]
fn edge_a_branch_target_at_a_drop_boundary_lands_on_the_drop() {
    let source = concat!(
        "to branch(x, flag)\n",
        "    if flag then\n",
        "        set y to x\n",
        "    end\n",
        "    give back 0\n",
        "end\n",
        "say branch(7, no)\n",
        "say branch(7, yes)\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let functions = blocks_of_kind(&chunk.main, BlockKind::Function);
    let function = functions.first().expect("the branch function exists");
    let x_key = chunk
        .constants
        .iter()
        .position(
            |constant| matches!(constant, redblue::bytecode::Constant::Text(text) if text == "x"),
        )
        .expect("x is in the constant pool") as u32;
    let code = &function.code;

    let drop_x = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop && instruction.arg == x_key)
        .unwrap_or_else(|| panic!("the parameter x must drop, got: {:?}", names(function)));
    let jump = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::JumpIfFalse)
        .unwrap_or_else(|| panic!("the if emits a false jump, got: {:?}", names(function)));
    assert_eq!(
        code[jump].arg as usize,
        drop_x,
        "a branch targeting the drop boundary must land on the drop so every path drops x, got: {:?}",
        names(function)
    );
    assert_eq!(
        code[code[jump].arg as usize].opcode,
        Opcode::Drop,
        "the branch target must land on the inserted drop, not after it"
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);
    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(tree_output, vec!["0", "0"]);
}

#[test]
fn edge_might_fail_target_is_rewritten_when_a_drop_moves_its_recovery() {
    let source = concat!(
        "to divide(a, b)\n",
        "    if b is equal to 0 then\n",
        "        give back 1 / 0\n",
        "    end\n",
        "    give back a / b\n",
        "end\n",
        "to risky(a, x)\n",
        "    try\n",
        "        say a\n",
        "        say 1 / 0\n",
        "    catch e\n",
        "        say \"caught\"\n",
        "    end\n",
        "    say might fail divide(1, x)\n",
        "    give back 0\n",
        "end\n",
        "say risky(3, 0)\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let functions = blocks_of_kind(&chunk.main, BlockKind::Function);
    let function = functions
        .iter()
        .find(|block| block.name == "risky")
        .expect("the risky function block exists");
    let code = &function.code;
    let key = |name: &str| {
        chunk
            .constants
            .iter()
            .position(
                |constant| matches!(constant, redblue::bytecode::Constant::Text(text) if text == name),
            )
            .unwrap_or_else(|| panic!("{name} is in the constant pool")) as u32
    };
    let a_key = key("a");
    let x_key = key("x");

    // `a` is last read inside the protected region, so its drop sits at the
    // `END_TRY` boundary: the try body really throws below, and the handler must
    // not be able to see a binding the region released.
    let end_try = code
        .iter()
        .position(|instruction| {
            instruction.opcode == Opcode::Nop
                && instruction.arg == redblue::bytecode::END_TRY_MARKER
        })
        .unwrap_or_else(|| panic!("no END_TRY marker, got: {:?}", names(function)));
    let drop_a = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop && instruction.arg == a_key)
        .unwrap_or_else(|| panic!("the parameter a must drop, got: {:?}", names(function)));
    assert_eq!(
        drop_a,
        end_try + 1,
        "a parameter last read inside the protected region drops at the END_TRY boundary, got: {:?}",
        names(function)
    );

    // The `might fail` after the try throws at run time. Its guard must name the
    // recovery that pushes `nothing`, even though a drop for `x` moved that
    // recovery one instruction later.
    let guard = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::MightFail)
        .unwrap_or_else(|| panic!("the might fail emits a guard, got: {:?}", names(function)));
    let target = code[guard].arg as usize;
    let drop_x = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop && instruction.arg == x_key)
        .unwrap_or_else(|| panic!("the parameter x must drop, got: {:?}", names(function)));
    assert!(
        drop_x > guard && drop_x < target,
        "the drop for x sits between the guard and its recovery: guard {guard} < drop {drop_x} < target {target}"
    );
    assert_eq!(
        code[target].opcode,
        Opcode::PushConst,
        "the rewritten guard must land on the `nothing` recovery, got: {:?}",
        names(function)
    );
    assert!(
        matches!(
            chunk.constants[code[target].arg as usize],
            redblue::bytecode::Constant::Nothing
        ),
        "the recovery pushes `nothing`, got constant {:?}",
        chunk.constants[code[target].arg as usize]
    );
    assert_eq!(
        code[target - 1].opcode,
        Opcode::Jump,
        "the recovery is preceded by the over-jump; an unrewritten guard would land on it, got: {:?}",
        names(function)
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);
    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(tree_output, vec!["3", "caught", "nothing", "0"]);
}

#[test]
fn edge_a_store_run_at_a_loop_boundary_keeps_drops_inside_the_loop() {
    let source = concat!(
        "to scan(x)\n",
        "    for each n in [1, 2]\n",
        "        set a, b to x, n\n",
        "        say a + b\n",
        "    end\n",
        "    give back 0\n",
        "end\n",
        "say scan(5)\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let functions = blocks_of_kind(&chunk.main, BlockKind::Function);
    let function = functions.first().expect("the scan function exists");
    let key = |name: &str| {
        chunk
            .constants
            .iter()
            .position(
                |constant| matches!(constant, redblue::bytecode::Constant::Text(text) if text == name),
            )
            .unwrap_or_else(|| panic!("the constant {name:?} must be in the pool")) as u32
    };
    let n_key = key("n");
    let x_key = key("x");
    let a_key = key("a");
    let b_key = key("b");
    let code = &function.code;

    // The multiple assignment is one `STORE` run, and it is also the first
    // statement of the loop body: the run extension must not move a drop past
    // the loop's own back edge.
    let stores: Vec<usize> = code
        .iter()
        .enumerate()
        .filter(|(_, instruction)| {
            instruction.opcode == Opcode::Store
                && (instruction.arg == a_key || instruction.arg == b_key)
        })
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        stores.len(),
        2,
        "one multiple assignment emits two stores, got: {:?}",
        names(function)
    );
    assert_eq!(
        stores[1],
        stores[0] + 1,
        "the stores are consecutive, got: {:?}",
        names(function)
    );
    let drop_n = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop && instruction.arg == n_key)
        .unwrap_or_else(|| panic!("the loop variable n must drop, got: {:?}", names(function)));
    assert_eq!(
        drop_n,
        stores[1] + 1,
        "the loop variable drops after the whole store run, got: {:?}",
        names(function)
    );
    let back_edge = code
        .iter()
        .rposition(|instruction| instruction.opcode == Opcode::Jump)
        .expect("the loop ends with a backward jump");
    assert!(
        drop_n < back_edge,
        "the drop stays inside the loop that owns it: drop {drop_n} < back edge {back_edge}"
    );

    // `x` is a parameter last read inside the loop and is not the loop's own
    // variable, so the conservative guard leaves it to frame teardown rather
    // than dropping it inside the loop.
    assert!(
        !code
            .iter()
            .any(|instruction| instruction.opcode == Opcode::Drop && instruction.arg == x_key),
        "a parameter read inside another loop is not dropped inside it, got: {:?}",
        names(function)
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);
    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(tree_output, vec!["6", "7", "0"]);
}

#[test]
fn edge_a_loop_variable_drops_on_the_break_path() {
    let source = concat!(
        "set seen to \"none\"\n",
        "set item to \"outer\"\n",
        "for each item in [1, 2]\n",
        "    if item is 1 then\n",
        "        break\n",
        "    end\n",
        "    say item\n",
        "end\n",
        "say seen\n",
        "say item\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let code = &chunk.main.code;
    let break_at = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Break)
        .unwrap_or_else(|| panic!("the break is compiled, got: {:?}", names(&chunk.main)));
    let drop_at = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop)
        .unwrap_or_else(|| {
            panic!(
                "the loop variable's last-use drop is compiled, got: {:?}",
                names(&chunk.main)
            )
        });
    assert!(
        break_at < drop_at,
        "this break precedes the last-use drop, so the release must come from \
         leaving the loop: break {break_at} < drop {drop_at}"
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);
    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(
        tree_output,
        vec!["none", "outer"],
        "the break leaves the loop, releases its own value and restores the outer binding"
    );
}

#[test]
fn edge_a_nested_helper_disables_an_earlier_loop_variable_drop() {
    // The loop sits above a nested helper. The helper may close over the loop's
    // variable, so the drop may not move inside the loop, and a `DROP` past the
    // back edge would remove the binding the loop shadowed, because leaving the
    // loop truncates the iteration scope. The conservative outcome is that the
    // nested helper disables the loop variable's drop: it is left to teardown.
    let source = concat!(
        "to scan(xs)\n",
        "    for each item in xs\n",
        "        say item\n",
        "    end\n",
        "    to helper()\n",
        "        give back 7\n",
        "    end\n",
        "    say helper()\n",
        "end\n",
        "say scan([1, 2])\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let functions = blocks_of_kind(&chunk.main, BlockKind::Function);
    let scan = functions
        .iter()
        .find(|block| block.name == "scan")
        .expect("the scan function block exists");
    let item_key = chunk
        .constants
        .iter()
        .position(|constant| {
            matches!(constant, redblue::bytecode::Constant::Text(text) if text == "item")
        })
        .expect("item is in the constant pool") as u32;
    let item_drop = scan
        .code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop && instruction.arg == item_key);
    assert_eq!(
        item_drop,
        None,
        "a helper after the loop disables the loop variable's drop rather than \
         emitting it outside the loop, got: {:?}",
        names(scan)
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);
    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(tree_output, vec!["1", "2", "7", "nothing"]);
    assert_stage2_matches_stage1("drop_loop_later_helper", source);
}

#[test]
fn edge_a_parameter_called_after_its_last_load_is_not_dropped() {
    let source = concat!(
        "to double(n)\n",
        "    give back n * 2\n",
        "end\n",
        "to apply(f)\n",
        "    set copy to f\n",
        "    give back f(1)\n",
        "end\n",
        "say apply(double)\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let functions = blocks_of_kind(&chunk.main, BlockKind::Function);
    let apply = functions
        .iter()
        .find(|block| block.name == "apply")
        .expect("the apply function block exists");
    let f_key = chunk
        .constants
        .iter()
        .position(
            |constant| matches!(constant, redblue::bytecode::Constant::Text(text) if text == "f"),
        )
        .expect("f is in the constant pool") as u32;
    let code = &apply.code;

    let call = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Call && instruction.arg == f_key)
        .unwrap_or_else(|| {
            panic!(
                "f(1) must compile to CALL naming f, got: {:?}",
                names(apply)
            )
        });
    let drop = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop && instruction.arg == f_key)
        .unwrap_or_else(|| {
            panic!(
                "the parameter f must still drop after its last use, got: {:?}",
                names(apply)
            )
        });
    assert!(
        drop > call,
        "the CALL naming f is a use of the parameter, so the drop must follow it: \
         call {call} < drop {drop}, got: {:?}",
        names(apply)
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);
    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(tree_output, vec!["2"]);
}

#[test]
fn edge_an_object_parameter_method_call_after_a_load_is_not_dropped() {
    let source = concat!(
        "object Shape\n",
        "    has label default \"shape\"\n",
        "    to can describe()\n",
        "        give back this.label\n",
        "    end\n",
        "end\n",
        "to show(Shape)\n",
        "    set alias to Shape\n",
        "    give back Shape.describe()\n",
        "end\n",
        "say show({ label: \"parameter\" })\n",
    );
    let chunk = compile_source(source).expect("the program should compile");
    let functions = blocks_of_kind(&chunk.main, BlockKind::Function);
    let show = functions
        .iter()
        .find(|block| block.name == "show")
        .expect("the show function block exists");
    let shape_key = chunk
        .constants
        .iter()
        .position(
            |constant| matches!(constant, redblue::bytecode::Constant::Text(text) if text == "Shape"),
        )
        .expect("Shape is in the constant pool") as u32;
    let code = &show.code;

    let call_method = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::CallMethod)
        .unwrap_or_else(|| {
            panic!(
                "Shape.describe() must compile to CALL_METHOD, got: {:?}",
                names(show)
            )
        });
    let drop = code
        .iter()
        .position(|instruction| instruction.opcode == Opcode::Drop && instruction.arg == shape_key)
        .unwrap_or_else(|| {
            panic!(
                "the parameter Shape must still drop after its last use, got: {:?}",
                names(show)
            )
        });
    assert!(
        drop > call_method,
        "a dotted CALL_METHOD resolves its receiver name Shape against the \
         local scope, so the drop must follow it: call {call_method} < drop {drop}, \
         got: {:?}",
        names(show)
    );

    let (byte_output, byte_result) = run_bytecode(&chunk);
    let (tree_output, tree_result) = run_tree(source);
    assert_eq!(tree_result, Ok(()));
    assert_eq!(byte_result, Ok(()));
    assert_eq!(tree_output, byte_output);
    assert_eq!(tree_output, vec!["parameter"]);
}

fn stage2_compile_result(name: &str, source: &str) -> Result<Vec<u8>, String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/phase_156_stage2");
    fs::create_dir_all(&dir).expect("scratch directory");
    let input = dir.join(format!("{name}.rb"));
    let output = dir.join(format!("{name}.rbc"));
    fs::write(&input, source).expect("write the source program");
    match fs::remove_file(&output) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "the stale stage-2 output {} could not be removed: {error}",
                output.display()
            ))
        }
    }
    let compiler = Path::new(env!("CARGO_MANIFEST_DIR")).join("bootstrap/compiler.rbl");
    let run = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(&compiler)
        .arg(&input)
        .arg(&output)
        .output()
        .expect("the rb binary runs");
    if !run.status.success() {
        return Err(String::from_utf8_lossy(&run.stderr).into_owned());
    }
    fs::read(&output).map_err(|error| {
        format!(
            "stage 2 wrote no readable output at {}: {error}",
            output.display()
        )
    })
}

fn stage2_compile(name: &str, source: &str) -> Vec<u8> {
    match stage2_compile_result(name, source) {
        Ok(bytes) => bytes,
        Err(message) => panic!("stage 2 failed on {name}:\n{message}\nsource:\n{source}"),
    }
}

fn assert_stage2_matches_stage1(name: &str, source: &str) {
    let expected = compile_source(source)
        .unwrap_or_else(|error| panic!("stage 1 refuses {name}: {error:?}\nsource:\n{source}"))
        .encode();
    let actual = stage2_compile(name, source);
    assert!(
        !expected.is_empty() && !actual.is_empty(),
        "both compilers must emit a file for {name}"
    );
    assert_eq!(
        actual, expected,
        "stage 2's bytes differ from stage 1's for {name}\nsource:\n{source}"
    );
}

#[test]
fn edge_stage2_agrees_with_stage1_on_parameter_call_and_method_drop_branches() {
    let apply_source = concat!(
        "to double(n)\n",
        "    give back n * 2\n",
        "end\n",
        "to apply(f)\n",
        "    set copy to f\n",
        "    give back f(1)\n",
        "end\n",
        "say apply(double)\n",
    );
    assert_stage2_matches_stage1("drop_apply_call", apply_source);

    let show_source = concat!(
        "object Shape\n",
        "    has label default \"shape\"\n",
        "    to can describe()\n",
        "        give back this.label\n",
        "    end\n",
        "end\n",
        "to show(Shape)\n",
        "    set alias to Shape\n",
        "    give back Shape.describe()\n",
        "end\n",
        "say show({ label: \"parameter\" })\n",
    );
    assert_stage2_matches_stage1("drop_method_receiver", show_source);
}

#[test]
fn edge_stage2_agrees_with_stage1_on_a_store_run_abutting_a_loop_header() {
    let source = concat!(
        "to scan(x)\n",
        "    set a, b to 1, x\n",
        "    for each i in [1, 2]\n",
        "        set c, d to 1, 2\n",
        "        say a + b + c + d + i\n",
        "    end\n",
        "    give back 0\n",
        "end\n",
        "say scan(5)\n",
    );
    assert_stage2_matches_stage1("drop_store_run_loop", source);
}

#[test]
fn edge_stage2_refuses_malformed_multiple_assignment() {
    // Stage 1 reports the arity mismatch as a parser error at the last comma,
    // with both counts in the message. Stage 2 must refuse the same source at
    // stage 1's line with the same words, not at the statement with a wording
    // of its own.
    let arity_source = "set a, b to 1\n";
    let stage1_error = compile_source(arity_source)
        .expect_err("stage 1 must refuse a multiple assignment whose arity does not match");
    assert!(
        matches!(stage1_error, Error::Parser(..)),
        "stage 1 reports an arity mismatch as a parser error, got: {stage1_error:?}"
    );
    assert_eq!(
        stage1_error.message(),
        "Multiple assignment has 2 names but 1 values",
        "stage 1 names both counts"
    );
    let stage1_line = stage1_error
        .span()
        .map(|span| span.line)
        .expect("the arity mismatch has a source position");
    let stage2_error = stage2_compile_result("drop_bad_multiple_assignment", arity_source)
        .expect_err("stage 2 must refuse the same malformed multiple assignment");
    assert!(
        stage2_error.contains(&format!(
            "bootstrap/compiler.rbl: {stage1_line}: Multiple assignment has 2 names but 1 values"
        )),
        "stage 2 must report the arity mismatch at stage 1's line with stage 1's \
         wording, got:\n{stage2_error}"
    );

    // A duplicated name is reported at the offending name by stage 1; stage 2
    // carries that name's line and the same wording too.
    let duplicate_source = "set a, a to 1, 2\n";
    let stage1_duplicate = compile_source(duplicate_source)
        .expect_err("stage 1 must refuse a multiple assignment that declares a name twice");
    assert_eq!(
        stage1_duplicate.message(),
        "Multiple assignment declares 'a' more than once",
        "stage 1 names the duplicated name"
    );
    let stage1_duplicate_line = stage1_duplicate
        .span()
        .map(|span| span.line)
        .expect("the duplicate declaration has a source position");
    let stage2_duplicate =
        stage2_compile_result("drop_duplicate_multiple_assignment", duplicate_source)
            .expect_err("stage 2 must refuse the same duplicated name");
    assert!(
        stage2_duplicate.contains(&format!(
            "bootstrap/compiler.rbl: {stage1_duplicate_line}: Multiple assignment declares 'a' more than once"
        )),
        "stage 2 must report the duplicate at stage 1's line with stage 1's \
         wording, got:\n{stage2_duplicate}"
    );
}
