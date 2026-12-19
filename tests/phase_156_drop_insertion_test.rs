//! Phase 156 — deterministic `DROP` insertion after a local's last use.
//!
//! A loop's per-turn variable, a function's parameters and a catch variable are
//! the bindings the compiler knows are local. Before this phase they stayed
//! alive until the frame or loop turn was torn down. These tests pin that a
//! `DROP` now follows the last reference, that branches and closures still see
//! the binding when they run, and that a malformed `DROP` is a clean error.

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
