//! Phase 183 — native `channel`, `send` and `receive` syntax on both engines.

use redblue::bytecode::vm::BytecodeVm;
use redblue::parser::{BinaryOp, Expr, Program, Statement, UnaryOp};

fn parse(source: &str) -> Result<redblue::parser::Program, String> {
    let tokens = redblue::lexer::Lexer::tokenize(source).map_err(|e| format!("{e:?}"))?;
    redblue::parser::parse(tokens).map_err(|e| format!("{e:?}"))
}

fn walker_output(source: &str) -> Result<Vec<String>, String> {
    let program = parse(source)?;
    let (mut vm, outcome) = redblue::run_isolated(&program);
    outcome.map_err(|e| e.to_string())?;
    Ok(vm.take_output())
}

fn vm_output(source: &str) -> Result<Vec<String>, String> {
    let program = parse(source)?;
    let chunk = redblue::bytecode::compile_program(&program).map_err(|e| format!("{e:?}"))?;
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let outcome = vm.run(&chunk);
    let output = vm.take_output();
    outcome.map_err(|e| e.to_string())?;
    Ok(output)
}

fn both_output(source: &str) -> Vec<String> {
    let walked = walker_output(source).unwrap_or_else(|e| panic!("walker failed: {e}\n{source}"));
    let vmmed = vm_output(source).unwrap_or_else(|e| panic!("bytecode VM failed: {e}\n{source}"));
    assert_eq!(walked, vmmed, "the two engines must agree on the output");
    walked
}

fn both_error(source: &str) -> String {
    let walked =
        walker_output(source).expect_err("the tree-walking engine must refuse the program");
    let vmmed = vm_output(source).expect_err("the bytecode VM must refuse the program");
    assert_eq!(
        walked, vmmed,
        "the two engines must refuse with the same message"
    );
    walked
}

#[test]
fn native_channel_send_and_receive_syntax_runs_on_both_engines() {
    let source = r#"
set c to new channel
send "hello" to c
send (40 + 2) to c
say receive from c
say receive from c
"#;
    assert_eq!(both_output(source), vec!["hello", "42"]);
}

#[test]
fn edge_native_channel_syntax_is_independent_of_declared_channel_module() {
    let source = r#"
module channel
  to create()
    give back "shadowed"
  end
  export all
end
set c to new channel
send 7 to c
say channel.create()
say receive from c
"#;
    assert_eq!(
        both_output(source),
        vec!["shadowed", "7"],
        "native channel syntax must still use the channel primitive while an explicit module call is shadowed"
    );
}

#[test]
fn edge_native_channel_send_evaluates_value_before_channel() {
    let source = r#"
set c to new channel
to value_operand()
  say "value"
  give back "payload"
end
to channel_operand()
  say "channel"
  give back c
end
send value_operand() to channel_operand()
say receive from c
"#;
    assert_eq!(
        both_output(source),
        vec!["value", "channel", "payload"],
        "send <value> to <channel> must evaluate its operands in written source order on both engines"
    );
}

#[test]
fn edge_native_channel_buffered_send_receive_order() {
    let source = r#"
set c to new channel
send "first" to c
send "second" to c
send "third" to c
say receive from c
say receive from c
say receive from c
"#;
    assert_eq!(
        both_output(source),
        vec!["first", "second", "third"],
        "a buffered channel must deliver messages in send order"
    );
}

#[test]
fn edge_native_channel_transfers_across_parallel_fibers_on_both_engines() {
    let source = r#"
set jobs to new channel
set results to new channel
to producer()
  send "alpha" to jobs
  send "beta" to jobs
  send "omega" to jobs
  give back "produced"
end
to consumer()
  set first to receive from jobs
  set second to receive from jobs
  set third to receive from jobs
  send first + "," + second + "," + third to results
  give back "consumed"
end
set outcomes to parallel.run([producer, consumer])
say to_text(outcomes[0]) + "/" + to_text(outcomes[1])
say receive from results
"#;
    assert_eq!(
        both_output(source),
        vec!["produced/consumed", "alpha,beta,omega"],
        "native channel syntax must transfer values between parallel fibers"
    );
}

#[test]
fn edge_native_channel_closed_empty_receive_fails_cleanly() {
    let source = r#"
set c to new channel
channel.close(c)
say receive from c
"#;
    let message = both_error(source);
    assert!(
        message.contains("RuntimeError"),
        "a closed empty receive must be a RuntimeError, got: {message}"
    );
    assert!(
        message.to_lowercase().contains("closed"),
        "a closed empty receive must say the channel is closed, got: {message}"
    );
}

#[test]
fn edge_native_channel_syntax_errors_are_refused() {
    for (source, expected) in [
        ("send 1\n", "to"),
        ("send to c\n", "value"),
        ("set c to new channel\nreceive from\n", "channel"),
        ("set c to new channel(1, 2)\n", "rightparen"),
        ("set c to new channel(2,)\n", "rightparen"),
        ("set c to new channel()\n", "capacity"),
        ("send to\n", "value"),
    ] {
        let error = parse(source).expect_err("malformed channel syntax must fail to parse");
        assert!(
            error.to_lowercase().contains(expected),
            "expected a parse error mentioning {expected:?} for {source:?}, got: {error}"
        );
    }
}

#[test]
fn edge_native_channel_rejects_invalid_handles_and_capacities() {
    let message = both_error("send 1 to 42\n");
    assert!(
        message.contains("channel handle"),
        "sending to a non-channel must report a channel handle error, got: {message}"
    );
    let message = both_error("set c to new channel(0)\nsay receive from c\n");
    assert!(
        message.contains("capacity"),
        "creating a zero-capacity channel must report a capacity error, got: {message}"
    );
    let message = both_error("say receive from nothing\n");
    assert!(
        message.contains("channel handle"),
        "receiving from a non-channel must report a channel handle error, got: {message}"
    );
}

#[test]
fn edge_native_channel_words_remain_ordinary_identifiers() {
    let source = r#"
set send to 1
set receive to 2
set new to 3
set channel to 4
say to_text(send + receive + new + channel)
"#;
    assert_eq!(both_output(source), vec!["10"]);
}

#[test]
fn edge_send_statement_initial_expression_forms_remain_ordinary() {
    let plus_source = r#"
set send to 2
send + 1
say send + 1
"#;
    assert_eq!(
        both_output(plus_source),
        vec!["3"],
        "a statement-initial `send + 1` must remain an ordinary expression"
    );

    let index_source = r#"
set send to [4, 5]
send[0]
say send[0]
"#;
    assert_eq!(
        both_output(index_source),
        vec!["4"],
        "a statement-initial `send[0]` must remain an ordinary index expression"
    );

    let member_source = r#"
module send
  to foo()
    give back 6
  end
  export all
end
send.foo()
say send.foo()
"#;
    assert_eq!(
        both_output(member_source),
        vec!["6"],
        "a statement-initial `send.foo()` must remain an ordinary member call"
    );
}

#[test]
fn edge_send_parenthesized_value_prefix_forms_are_native_send() {
    let source = r#"
set c to new channel
send (1 + 1) * 2 to c
say receive from c
set xs to [10, 20]
send (xs)[0] to c
say receive from c
set rec to {n: 9}
send (rec).n to c
say receive from c
"#;
    assert_eq!(
        both_output(source),
        vec!["4", "10", "9"],
        "parenthesized value prefixes followed by operators or postfix forms must stay native sends"
    );
}

#[test]
fn edge_send_word_remains_a_callable_function() {
    let source = r#"
to send(x)
  give back x + 1
end
say send(1)
say send (1 + 1)
say to_text(send(1) is equal to 2)
"#;
    assert_eq!(
        both_output(source),
        vec!["2", "3", "yes"],
        "`send(...)` and `send (...)` without a trailing `to` must remain ordinary calls"
    );
}

#[test]
fn edge_native_channel_positive_capacity_and_postfix_operands() {
    let source = r#"
set c to new channel(2)
send "a" to c
send "b" to c
say receive from c
say receive from c
set xs to [new channel(1)]
send "indexed" to xs[0]
say receive from xs[0]
set shared to new channel
to get()
  give back shared
end
send "called" to get()
say receive from get()
"#;
    assert_eq!(
        both_output(source),
        vec!["a", "b", "indexed", "called"],
        "positive-capacity channels and postfix channel operands must work on both engines"
    );
}

#[test]
fn edge_native_channel_words_coexist_with_user_bindings() {
    let source = r#"
set send to "s"
set receive to "r"
set new to "n"
set channel to "c"
set handle to new channel(1)
send "native" to handle
say receive from handle
set direct to channel.create()
send "module" to direct
say receive from direct
say send + receive + new + channel
"#;
    assert_eq!(
        both_output(source),
        vec!["native", "module", "srnc"],
        "native channel syntax and channel.create must coexist with user bindings that spell channel words"
    );
}

#[test]
fn edge_native_channel_syntax_is_refused_by_core_profile_on_both_engines() {
    use std::path::Path;

    use redblue::stdlib::{profile_binds_module, StdlibProfile};

    assert!(
        !profile_binds_module(StdlibProfile::Core, "channel"),
        "the core profile must withhold the channel primitive"
    );
    assert!(
        profile_binds_module(StdlibProfile::Full, "channel"),
        "the full profile must bind the channel primitive"
    );

    let cases = [
        ("create", "set c to new channel\n"),
        (
            "create with capacity",
            "to bump(label)\n  say label\n  give back label\nend\nset c to new channel(bump(\"capacity\"))\n",
        ),
        (
            "send",
            "to bump(label)\n  say label\n  give back label\nend\nsend bump(\"value\") to bump(\"channel\")\n",
        ),
        (
            "receive",
            "to bump(label)\n  say label\n  give back label\nend\nsay receive from bump(\"channel\")\n",
        ),
    ];
    for (name, source) in cases {
        let program = parse(source).expect("source should parse");

        let mut walker = redblue::Vm::new_in_with_profile(Path::new("."), StdlibProfile::Core);
        walker.set_echo(false);
        let walked = walker
            .run_quietly(&program)
            .expect_err("the core profile must refuse native channel syntax in the walker")
            .to_string();
        let walked_output = walker.take_output();

        let chunk = redblue::bytecode::compile_program(&program).expect("source should compile");
        let mut vm = BytecodeVm::new_in_with_profile(Path::new("."), StdlibProfile::Core);
        vm.set_echo(false);
        let vmmed = vm
            .run(&chunk)
            .expect_err("the core profile must refuse native channel syntax in the bytecode VM")
            .to_string();
        let vm_output = vm.take_output();

        assert_eq!(
            walked, vmmed,
            "both engines must refuse {name} under the core profile with the same message"
        );
        assert_eq!(
            walked_output, vm_output,
            "both engines must evaluate {name} operands identically before refusing"
        );
        assert!(
            walked.contains("channel") && walked.contains("core"),
            "the refusal for {name} must name the withheld channel module and core profile, got: {walked}"
        );
    }
}

fn same_program(a: &Program, b: &Program) -> bool {
    a.statements.len() == b.statements.len()
        && a.statements
            .iter()
            .zip(b.statements.iter())
            .all(|(x, y)| same_statement(&x.statement, &y.statement))
}

fn same_statement(a: &Statement, b: &Statement) -> bool {
    match (a, b) {
        (Statement::Say(x), Statement::Say(y)) => same_expr(x, y),
        (Statement::Expr(x), Statement::Expr(y)) => same_expr(x, y),
        (
            Statement::Set {
                name: n1,
                value: v1,
            },
            Statement::Set {
                name: n2,
                value: v2,
            },
        ) => n1 == n2 && same_expr(v1, v2),
        (
            Statement::Send {
                value: v1,
                channel: c1,
            },
            Statement::Send {
                value: v2,
                channel: c2,
            },
        ) => same_expr(v1, v2) && same_expr(c1, c2),
        _ => false,
    }
}

fn same_expr(a: &Expr, b: &Expr) -> bool {
    match (a, b) {
        (Expr::Number(x), Expr::Number(y)) => x.to_bits() == y.to_bits(),
        (Expr::Text(x), Expr::Text(y)) => x == y,
        (Expr::YesNo(x), Expr::YesNo(y)) => x == y,
        (Expr::Nothing, Expr::Nothing) => true,
        (Expr::Variable(x, _), Expr::Variable(y, _)) => x == y,
        (
            Expr::Binary {
                op: o1,
                left: l1,
                right: r1,
            },
            Expr::Binary {
                op: o2,
                left: l2,
                right: r2,
            },
        ) => same_binary_op(o1, o2) && same_expr(l1, l2) && same_expr(r1, r2),
        (Expr::Unary { op: o1, expr: e1 }, Expr::Unary { op: o2, expr: e2 }) => {
            same_unary_op(o1, o2) && same_expr(e1, e2)
        }
        (
            Expr::Index {
                object: o1,
                index: i1,
            },
            Expr::Index {
                object: o2,
                index: i2,
            },
        ) => same_expr(o1, o2) && same_expr(i1, i2),
        (
            Expr::Property {
                object: o1,
                property: p1,
            },
            Expr::Property {
                object: o2,
                property: p2,
            },
        ) => same_expr(o1, o2) && p1 == p2,
        (Expr::List(x), Expr::List(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(x, y)| same_expr(x, y))
        }
        (Expr::ChannelCreate { capacity: c1 }, Expr::ChannelCreate { capacity: c2 }) => {
            match (c1, c2) {
                (Some(c1), Some(c2)) => same_expr(c1, c2),
                (None, None) => true,
                _ => false,
            }
        }
        (Expr::ChannelReceive { channel: c1 }, Expr::ChannelReceive { channel: c2 }) => {
            same_expr(c1, c2)
        }
        _ => false,
    }
}

fn same_binary_op(a: &BinaryOp, b: &BinaryOp) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

fn same_unary_op(a: &UnaryOp, b: &UnaryOp) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

fn assert_format_round_trip(source: &str) -> String {
    let before = parse(source).expect("source should parse");
    let formatted = redblue::formatter::format(source).expect("source should format");
    let after = parse(&formatted).expect("formatted source should parse");
    assert!(
        same_program(&before, &after),
        "formatting changed the program\n--- source ---\n{source}\n--- formatted ---\n{formatted}"
    );
    let twice = redblue::formatter::format(&formatted).expect("second format should succeed");
    assert_eq!(
        formatted, twice,
        "formatting channel syntax must be idempotent"
    );
    formatted
}

#[test]
fn edge_send_statement_final_function_value_is_nothing_on_both_engines() {
    let source = r#"
set c to new channel
to forward(x)
  send x to c
end
set outcome to forward(7)
say to_text(outcome)
say outcome is nothing
say receive from c
"#;
    assert_eq!(
        both_output(source),
        vec!["nothing", "yes", "7"],
        "a function whose last statement is `send` must return nothing on both engines"
    );
}

#[test]
fn edge_native_channel_syntax_formats_and_round_trips() {
    let source = r#"
set c to new channel
set buffered to new channel(2)
set xs to [c]
send (1 + 1) * 2 to c
send 4 * 2 to c
send not yes to c
send -3 to c
say receive from receive from c
say receive from xs[0]
"#;
    let formatted = assert_format_round_trip(source);
    assert!(
        formatted.contains("send (1 + 1) * 2 to c"),
        "the formatter must preserve grouping in binary send values:\n{formatted}"
    );
    assert!(
        formatted.contains("send not yes to c") && formatted.contains("send -3 to c"),
        "the formatter must write unary send values:\n{formatted}"
    );
    assert!(
        formatted.contains("new channel(2)"),
        "the formatter must preserve channel capacity:\n{formatted}"
    );
    assert!(
        formatted.contains("receive from (receive from c)"),
        "the formatter must parenthesize a nested receive channel:\n{formatted}"
    );
    assert!(
        formatted.contains("receive from xs[0]"),
        "the formatter must preserve a postfix receive channel:\n{formatted}"
    );
}
