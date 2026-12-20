use redblue::{run_source_value, Error, Value};

fn contract_error(source: &str) -> String {
    match run_source_value(source) {
        Err(Error::Runtime(message, _)) => message,
        other => panic!("expected a runtime ContractError, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Preconditions (`needs`)
// ---------------------------------------------------------------------------

/// A violated `needs` fails before the body runs. The body sets `ran`, and the
/// Redblue program catches the contract failure so it can assert that `ran`
/// stayed `no` after the call.
#[test]
fn needs_violation_fails_before_the_body_runs() {
    let source = "\
set ran to no
to positive(x)
    needs x is greater than 0
    set ran to yes
    give back x
end
set caught to no
try
    positive(0)
catch error
    set caught to yes
end
expect ran to be no
expect caught to be yes
";
    run_source_value(source).expect("the contract failure should be catchable");
}

/// A violated precondition is a clean failure carrying the contract kind, the
/// function name and the condition text.
#[test]
fn needs_violation_reports_the_condition_text() {
    let message = contract_error(
        "\
to positive(x)
    needs x is greater than 0
    give back x
end
positive(-3)
",
    );

    assert!(
        message.contains("ContractError"),
        "condition failure must name ContractError, got: {message}"
    );
    assert!(
        message.contains("precondition"),
        "condition failure must say it is a precondition, got: {message}"
    );
    assert!(
        message.contains("positive"),
        "condition failure must name the function, got: {message}"
    );
    assert!(
        message.contains("x > 0"),
        "condition failure must carry the condition text, got: {message}"
    );
}

/// Zero-argument functions can carry contracts, and a precondition that reads
/// no parameter still gates the body.
#[test]
fn edge_zero_arg_function_contracts() {
    let source = "\
set ready to no
to run()
    needs ready is yes
    set ready to yes
end
run()
";
    let message = contract_error(source);
    assert!(
        message.contains("ContractError") && message.contains("ready is yes"),
        "zero-arg precondition must fail with its condition text, got: {message}"
    );

    let ok = run_source_value(
        "\
set ready to yes
to run()
    needs ready is yes
    give back 7
end
run()
",
    )
    .expect("a satisfied zero-arg contract should pass");
    assert_eq!(ok, Value::Number(7.0));
}

// ---------------------------------------------------------------------------
// Postconditions (`guarantees`)
// ---------------------------------------------------------------------------

/// A violated `guarantees` fails the call on return and includes the condition
/// text in the failure.
#[test]
fn guarantees_violation_fails_on_return_with_condition_text() {
    let message = contract_error(
        "\
to withdraw(balance, amount)
    give back balance - amount
    guarantees balance >= amount
end
withdraw(5, 10)
",
    );

    assert!(
        message.contains("ContractError"),
        "postcondition failure must name ContractError, got: {message}"
    );
    assert!(
        message.contains("postcondition"),
        "condition failure must say it is a postcondition, got: {message}"
    );
    assert!(
        message.contains("withdraw"),
        "postcondition failure must name the function, got: {message}"
    );
    assert!(
        message.contains("balance >= amount"),
        "postcondition failure must carry the condition text, got: {message}"
    );
}

/// Every `needs` and `guarantees` clause in a declaration is enforced, not just
/// the first one of each kind.
#[test]
fn edge_multiple_clauses_are_each_enforced() {
    let preconditions = "\
to bounded(x)
    needs x >= 0
    needs x <= 10
    give back x
end
bounded(-1)
";
    let message = contract_error(preconditions);
    assert!(
        message.contains("x >= 0"),
        "first precondition should be the one that fails, got: {message}"
    );

    let postconditions = "\
to bounded(x)
    needs x >= 0
    give back x + 1
    guarantees x >= 0
    guarantees x + 1 <= 10
end
bounded(10)
";
    let message = contract_error(postconditions);
    assert!(
        message.contains("x + 1 <= 10"),
        "the second guarantee should be the one that fails, got: {message}"
    );
}

/// Both `give back` and `return` exit paths are checked, including an early
/// return from inside a branch.
#[test]
fn edge_all_return_paths_check_guarantees() {
    let source = "\
to choose(x)
    if x > 0 then
        return 1
    end
    give back 2
    guarantees x < 100
end
choose(150)
";
    let message = contract_error(source);
    assert!(
        message.contains("postcondition") && message.contains("x < 100"),
        "an early `return` must still check guarantees, got: {message}"
    );

    let other_path = run_source_value(
        "\
to choose(x)
    if x > 0 then
        return 1
    end
    give back 2
    guarantees x < 100
end
choose(-5)
",
    )
    .expect("the give back path satisfies the guarantee");
    assert_eq!(other_path, Value::Number(2.0));
}

// ---------------------------------------------------------------------------
// Recursion, methods, and malformed input
// ---------------------------------------------------------------------------

/// A recursive function re-checks its contract on every nested call, and its
/// guarantee holds on all of its `give back` paths.
#[test]
fn edge_recursive_function_contracts() {
    let result = run_source_value(
        "\
to fact(n)
    needs n >= 0
    if n <= 1 then
        give back 1
    end
    give back n * fact(n - 1)
    guarantees n >= 0
end
fact(5)
",
    )
    .expect("a valid recursive call should satisfy its contracts");
    assert_eq!(result, Value::Number(120.0));

    let message = contract_error(
        "\
to fact(n)
    needs n >= 0
    if n <= 1 then
        give back 1
    end
    give back n * fact(n - 1)
    guarantees n >= 0
end
fact(-1)
",
    );
    assert!(
        message.contains("precondition") && message.contains("n >= 0"),
        "a recursive call with a bad argument must fail the precondition, got: {message}"
    );
}

/// A method declaration carries contracts just like a function.
#[test]
fn edge_method_contracts() {
    let result = run_source_value(
        "\
object Counter
    has value default 0
    to can add(amount)
        needs amount > 0
        set this.value to this.value + amount
        give back this.value
        guarantees amount > 0
    end
end
Counter.add(4)
",
    )
    .expect("a satisfied method contract should pass");
    assert_eq!(result, Value::Number(4.0));

    let message = contract_error(
        "\
object Counter
    has value default 0
    to can add(amount)
        needs amount > 0
        set this.value to this.value + amount
        give back this.value
        guarantees amount > 0
    end
end
Counter.add(0)
",
    );
    assert!(
        message.contains("precondition") && message.contains("amount > 0"),
        "a method precondition failure must be reported, got: {message}"
    );
}

/// A `needs` with no condition is a parser error rather than a panic.
#[test]
fn edge_malformed_contract_clause_is_refused() {
    let error = run_source_value(
        "\
to broken(x)
    needs
    give back x
end
broken(1)
",
    )
    .expect_err("an empty contract clause must be rejected");
    assert!(
        matches!(error, Error::Parser(_, _)),
        "an empty needs clause should be a parser error, got: {error:?}"
    );
}

/// A condition that itself fails while being checked surfaces as a clean
/// runtime failure, not a panic.
#[test]
fn edge_contract_condition_runtime_failure_is_clean() {
    let message = contract_error(
        "\
to compare(x)
    needs x > 0
    give back x
end
compare(\"not a number\")
",
    );
    assert!(
        !message.is_empty(),
        "a failing condition expression must report an error message"
    );
}

/// The formatter preserves contract clauses and stays idempotent on them.
#[test]
fn edge_formatter_preserves_contract_clauses() {
    let source = "\
to withdraw(balance, amount)
    needs amount > 0
    give back balance - amount
    guarantees balance >= amount
end
";
    let formatted =
        redblue::formatter::format(source).expect("contract source should format cleanly");
    assert!(
        formatted.contains("needs amount > 0"),
        "formatted source lost its needs clause: {formatted}"
    );
    assert!(
        formatted.contains("guarantees balance >= amount"),
        "formatted source lost its guarantees clause: {formatted}"
    );
    let again =
        redblue::formatter::format(&formatted).expect("formatted contract source should reparse");
    assert_eq!(again, formatted, "formatting contracts must be idempotent");
}
