//! Phase 150: constant folding, dead literal branches and the peephole that
//! turns a run of literal arithmetic into the value the tree-walker would have
//! computed.
//!
//! Every test here compiles with the public frontend and reads the emitted
//! instructions, so it pins the *compiler's* behaviour rather than only the
//! value a program happens to print.

use redblue::bytecode::vm::BytecodeVm;
use redblue::bytecode::Constant;
use redblue::parser::MAX_NESTING_DEPTH;
use redblue::{compile_source, Chunk, Opcode};

fn run(chunk: &Chunk) -> (Vec<String>, Result<(), String>) {
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let result = vm.run(chunk).map(|_| ()).map_err(|error| error.to_string());
    (vm.take_output(), result)
}

fn has_constant(chunk: &Chunk, wanted: &Constant) -> bool {
    chunk.constants.iter().any(|constant| constant == wanted)
}

fn count(chunk: &Chunk, opcode: Opcode) -> usize {
    chunk
        .main
        .code
        .iter()
        .filter(|instruction| instruction.opcode == opcode)
        .count()
}

#[test]
fn constant_expressions_fold_at_compile_time() {
    let chunk = compile_source("say 2 + 3\n").expect("the program compiles");

    assert_eq!(
        count(&chunk, Opcode::Add),
        0,
        "`2 + 3` must be folded, so the file carries no ADD"
    );
    assert!(
        has_constant(&chunk, &Constant::Number(5.0)),
        "the folded result 5 must be in the constant pool: {:?}",
        chunk.constants
    );
    assert_eq!(
        run(&chunk).0,
        vec!["5".to_string()],
        "the folded program must print what the tree-walker prints"
    );
}

#[test]
fn a_chain_of_literal_arithmetic_folds_to_one_value() {
    let chunk = compile_source("say 1 + 2 - 3 * 4 / 5 mod 6\n").expect("the program compiles");

    for opcode in [
        Opcode::Add,
        Opcode::Sub,
        Opcode::Mul,
        Opcode::Div,
        Opcode::Mod,
    ] {
        assert_eq!(
            count(&chunk, opcode),
            0,
            "a fully literal chain must leave no {opcode:?}"
        );
    }
    let expected = 1.0 + 2.0 - 3.0 * 4.0 / 5.0 % 6.0;
    assert!(
        has_constant(&chunk, &Constant::Number(expected)),
        "the whole chain must fold to {expected}: {:?}",
        chunk.constants
    );
}

#[test]
fn folded_remainders_agree_with_the_vm_on_negative_and_fractional_operands() {
    // `mod` takes the dividend's sign (SPEC.md:224). The folder uses the same
    // `%` as the run-time operator, so a folded constant must be exactly what
    // the VM would have computed for a negative or fractional operand.
    //
    // Each row also compiles an *unfolded* program whose operands are variables.
    // That keeps the live `MOD` instruction, so the comparison is against the
    // VM's own remainder rather than against Rust's `%` twice.
    for (source, dividend, divisor, expected) in [
        ("say (0 - 7) mod 3\n", "0 - 7", "3", -7.0f64 % 3.0),
        ("say 7 mod (0 - 3)\n", "7", "0 - 3", 7.0f64 % -3.0),
        ("say (0 - 7.5) mod 2\n", "0 - 7.5", "2", -7.5f64 % 2.0),
    ] {
        let chunk = compile_source(source).expect("the program compiles");
        assert_eq!(
            count(&chunk, Opcode::Mod),
            0,
            "{source:?} must fold to a constant"
        );
        assert!(
            has_constant(&chunk, &Constant::Number(expected)),
            "{source:?} must fold to {expected}: {:?}",
            chunk.constants
        );
        let folded_output = run(&chunk).0;
        assert_eq!(
            folded_output,
            vec![redblue::Value::Number(expected).to_string()],
            "{source:?} must print the folded remainder"
        );

        let unfolded = format!(
            "set dividend to {dividend}\nset divisor to {divisor}\nsay dividend mod divisor\n"
        );
        let live = compile_source(&unfolded).expect("the unfolded program compiles");
        assert_eq!(
            count(&live, Opcode::Mod),
            1,
            "the unfolded program must keep its live MOD: {unfolded:?}"
        );
        let (live_output, live_result) = run(&live);
        assert!(
            live_result.is_ok(),
            "the live remainder must run: {live_result:?}"
        );
        assert_eq!(
            folded_output, live_output,
            "the folded {source:?} must print exactly what the VM's live MOD prints"
        );
    }
}

#[test]
fn a_long_left_deep_chain_whose_deepest_node_cannot_fold_compiles() {
    // The failing division sits at the bottom of the left spine, so every
    // ancestor's fold walk reaches it. `MAX_NESTING_DEPTH` caps a binary chain
    // at exactly this many additions, so this is the longest chain a program
    // can write.
    let chain = |additions: usize| {
        let mut source = String::from("say 1 / 0");
        for _ in 0..additions {
            source.push_str(" + 1");
        }
        source.push('\n');
        source
    };

    let chunk = compile_source(&chain(MAX_NESTING_DEPTH)).expect("the program compiles");

    assert_eq!(count(&chunk, Opcode::Div), 1, "`1 / 0` must stay a DIV");
    assert_eq!(
        count(&chunk, Opcode::Add),
        MAX_NESTING_DEPTH,
        "the additions must stay run-time operations"
    );

    // One more addition crosses the parser's limit, so the boundary is pinned
    // from both sides: the capped chain compiles and the next one does not.
    assert!(
        compile_source(&chain(MAX_NESTING_DEPTH + 1)).is_err(),
        "a chain past MAX_NESTING_DEPTH must be refused"
    );
}

#[test]
fn empty_literal_if_branches_are_pruned() {
    // The kept branch can be empty, not just non-empty: `if yes then end`
    // removes the whole statement, and no jump may be left pointing at an
    // instruction that is no longer there.
    let empty_then = compile_source("if yes then end\n").expect("the program compiles");
    assert_eq!(
        count(&empty_then, Opcode::Jump) + count(&empty_then, Opcode::JumpIfFalse),
        0,
        "an empty `if yes then end` must leave no jump behind"
    );
    assert_eq!(run(&empty_then).0, Vec::<String>::new());

    // `if no then ... end` keeps the (empty) else branch and must not compile
    // the dead then-branch.
    let empty_else = compile_source("if no then say \"dead\" end\n").expect("the program compiles");
    assert_eq!(
        count(&empty_else, Opcode::Jump) + count(&empty_else, Opcode::JumpIfFalse),
        0,
        "an empty kept else must leave no jump behind"
    );
    assert!(
        !has_constant(&empty_else, &Constant::Text("dead".to_string())),
        "the dead then-branch must not be compiled: {:?}",
        empty_else.constants
    );
    assert_eq!(run(&empty_else).0, Vec::<String>::new());

    // `if yes then else ... end` keeps the empty then-branch and drops the
    // non-empty else.
    let empty_then_with_else =
        compile_source("if yes then else say \"dead\" end\n").expect("the program compiles");
    assert_eq!(
        count(&empty_then_with_else, Opcode::Jump)
            + count(&empty_then_with_else, Opcode::JumpIfFalse),
        0,
        "`if yes then else ... end` must leave no jump behind"
    );
    assert!(
        !has_constant(&empty_then_with_else, &Constant::Text("dead".to_string())),
        "the dead else-branch must not be compiled: {:?}",
        empty_then_with_else.constants
    );
    assert_eq!(run(&empty_then_with_else).0, Vec::<String>::new());

    // `if no then else ... end` keeps the non-empty else even though the then
    // branch is empty.
    let empty_then_live_else =
        compile_source("if no then else say \"live\" end\n").expect("the program compiles");
    assert_eq!(
        count(&empty_then_live_else, Opcode::Jump)
            + count(&empty_then_live_else, Opcode::JumpIfFalse),
        0,
        "`if no then else ... end` must leave no jump behind"
    );
    assert_eq!(run(&empty_then_live_else).0, vec!["live".to_string()]);
}

#[test]
fn unreachable_literal_if_branches_are_pruned() {
    let false_then = compile_source("if no then say \"dead\" else say \"live\" end\n")
        .expect("the program compiles");
    assert_eq!(
        count(&false_then, Opcode::Jump) + count(&false_then, Opcode::JumpIfFalse),
        0,
        "an `if no` must leave no jump behind"
    );
    assert!(
        !has_constant(&false_then, &Constant::Text("dead".to_string())),
        "the unreachable then-branch must not be compiled: {:?}",
        false_then.constants
    );
    assert_eq!(run(&false_then).0, vec!["live".to_string()]);

    let true_else = compile_source("if yes then say \"live\" else say \"dead\" end\n")
        .expect("the program compiles");
    assert_eq!(
        count(&true_else, Opcode::Jump) + count(&true_else, Opcode::JumpIfFalse),
        0,
        "an `if yes` must leave no jump behind"
    );
    assert!(
        !has_constant(&true_else, &Constant::Text("dead".to_string())),
        "the unreachable else-branch must not be compiled: {:?}",
        true_else.constants
    );
    assert_eq!(run(&true_else).0, vec!["live".to_string()]);
}

#[test]
fn edge_division_by_zero_is_left_for_the_runtime() {
    let chunk = compile_source("say 1 / 0\n").expect("the program compiles");

    assert_eq!(
        count(&chunk, Opcode::Div),
        1,
        "`1 / 0` must stay a DIV instruction, or the runtime refusal disappears"
    );
    let (output, result) = run(&chunk);
    assert!(
        result.is_err(),
        "running `1 / 0` must fail; it printed {output:?} instead"
    );
    assert!(
        result.unwrap_err().contains("Division by zero"),
        "the failure must be the tree-walker's division-by-zero refusal"
    );
}

#[test]
fn edge_zero_dividends_fold_while_a_zero_divisor_does_not() {
    let folded = compile_source("say 0 - 0\n").expect("the program compiles");
    assert_eq!(count(&folded, Opcode::Sub), 0);
    assert!(has_constant(&folded, &Constant::Number(0.0)));
    assert_eq!(run(&folded).0, vec!["0".to_string()]);

    for source in ["say 0 / 0\n", "say 1 mod 0\n"] {
        let chunk = compile_source(source).expect("the program compiles");
        assert!(
            count(&chunk, Opcode::Div) + count(&chunk, Opcode::Mod) == 1,
            "{source:?} must keep its run-time operation"
        );
        assert!(run(&chunk).1.is_err(), "{source:?} must fail at run time");
    }
}

#[test]
fn edge_side_effecting_conditions_are_not_pruned() {
    let source = "to f()\n    give back yes\nend\nif f() then\n    say \"yes\"\nend\n";
    let chunk = compile_source(source).expect("the program compiles");

    assert_eq!(count(&chunk, Opcode::Call), 1, "the call must stay");
    assert_eq!(
        count(&chunk, Opcode::JumpIfFalse),
        1,
        "a non-literal condition keeps its jump"
    );
    assert_eq!(run(&chunk).0, vec!["yes".to_string()]);
}

#[test]
fn edge_overflowing_literal_arithmetic_stays_a_runtime_failure() {
    let chunk = compile_source("say 1e308 * 10\n").expect("the program compiles");

    assert_eq!(
        count(&chunk, Opcode::Mul),
        1,
        "an infinite result must not be folded into a constant"
    );
    let (output, result) = run(&chunk);
    assert!(
        result.is_err(),
        "overflow must fail at run time; it printed {output:?} instead"
    );
}

#[test]
fn edge_nested_literal_arithmetic_folds_to_a_single_constant() {
    let chunk = compile_source("say (2 + 3) * (10 - 4)\n").expect("the program compiles");

    for opcode in [Opcode::Add, Opcode::Sub, Opcode::Mul] {
        assert_eq!(
            count(&chunk, opcode),
            0,
            "a fully literal parenthesised tree must leave no {opcode:?}"
        );
    }
    assert!(
        has_constant(&chunk, &Constant::Number(30.0)),
        "the whole tree must fold to 30: {:?}",
        chunk.constants
    );
    assert_eq!(run(&chunk).0, vec!["30".to_string()]);
}

#[test]
fn edge_text_concatenation_is_not_folded() {
    let chunk = compile_source("say \"héllo\" + \"世界\"\n").expect("the program compiles");

    assert_eq!(
        count(&chunk, Opcode::Add),
        1,
        "text + must stay a run-time ADD, not be folded to a literal"
    );
    assert!(
        !has_constant(&chunk, &Constant::Text("héllo世界".to_string())),
        "text concatenation must not become a constant: {:?}",
        chunk.constants
    );
    assert_eq!(run(&chunk).0, vec!["héllo世界".to_string()]);
}

#[test]
fn edge_non_folding_literal_condition_keeps_evaluation_and_failure() {
    let chunk =
        compile_source("if 1 / 0 then\n    say \"live\"\nend\n").expect("the program compiles");

    assert_eq!(
        count(&chunk, Opcode::Div),
        1,
        "a condition that cannot fold must keep its DIV"
    );
    assert_eq!(
        count(&chunk, Opcode::JumpIfFalse),
        1,
        "a non-literal condition must keep its jump"
    );
    let (output, result) = run(&chunk);
    assert!(
        result.is_err(),
        "evaluating the condition must fail; it printed {output:?} instead"
    );
    assert!(
        result.unwrap_err().contains("Division by zero"),
        "the failure must be the condition's division-by-zero refusal"
    );
    assert!(
        output.is_empty(),
        "no branch may run when the condition faults: {output:?}"
    );
}

#[test]
fn edge_comparison_condition_is_not_pruned_as_a_literal() {
    let chunk = compile_source("if 2 is greater than 1 then\n    say \"live\"\nend\n")
        .expect("the program compiles");

    assert_eq!(
        count(&chunk, Opcode::JumpIfFalse),
        1,
        "a comparison is not a literal `yes`/`no` and must keep its jump"
    );
    assert_eq!(
        count(&chunk, Opcode::Greater),
        1,
        "the comparison itself must still run"
    );
    assert_eq!(run(&chunk).0, vec!["live".to_string()]);
}
