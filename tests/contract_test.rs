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

/// A `needs` clause with an incomplete condition is a parser error rather than
/// a panic. A bare `needs` word on its own is an expression statement naming
/// the variable, so the malformed shape has an operator with no right operand.
#[test]
fn edge_malformed_contract_clause_is_refused() {
    let error = run_source_value(
        "\
to broken(x)
    needs x >
    give back x
end
broken(1)
",
    )
    .expect_err("an incomplete contract clause must be rejected");
    assert!(
        matches!(error, Error::Parser(_, _)),
        "an incomplete needs clause should be a parser error, got: {error:?}"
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

/// A condition that names an unknown variable is refused by the analyzer in
/// the callable's scope rather than reaching the VM.
#[test]
fn edge_contract_condition_unknown_variable_is_refused_by_the_analyzer() {
    let error = run_source_value(
        "\
to positive(x)
    needs limit > 0
    give back x
end
positive(1)
",
    )
    .expect_err("an unknown variable in a contract condition must be refused");
    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "an unknown condition name must be an analyzer error, got: {error:?}"
    );
    assert!(
        error.to_string().contains("Unknown variable 'limit'"),
        "the refusal must name the unknown variable, got: {error}"
    );
}

/// A failed precondition unwinds cleanly: a later call with a satisfying
/// argument still runs and returns its value.
#[test]
fn edge_failed_precondition_leaves_later_calls_working() {
    let source = "\
to halve(x)
    needs x >= 0
    give back x / 2
end
set caught to no
try
    halve(-4)
catch error
    set caught to yes
end
expect caught to be yes
halve(8)
";
    let result = run_source_value(source).expect("the later valid call should succeed");
    assert_eq!(result, Value::Number(4.0));
}

/// A method's postcondition is checked on return and reports its condition
/// text, exactly like a function's.
#[test]
fn method_guarantees_violation_reports_postcondition() {
    let message = contract_error(
        "\
object Counter
    has value default 0
    to can add(amount)
        set this.value to this.value + amount
        give back this.value
        guarantees amount > 0
    end
end
Counter.add(0)
",
    );
    assert!(
        message.contains("ContractError") && message.contains("postcondition"),
        "a method postcondition failure must name ContractError and postcondition, got: {message}"
    );
    assert!(
        message.contains("add") && message.contains("amount > 0"),
        "a method postcondition failure must name the method and condition, got: {message}"
    );
}

/// A `guarantees` clause with an incomplete condition is a parser error rather
/// than a panic, just like an incomplete `needs` clause. A bare `guarantees`
/// word on its own is an expression statement, not an empty clause.
#[test]
fn edge_malformed_guarantees_clause_is_refused() {
    let error = run_source_value(
        "\
to broken(x)
    give back x
    guarantees x >
end
broken(1)
",
    )
    .expect_err("an incomplete guarantees clause must be rejected");
    assert!(
        matches!(error, Error::Parser(_, _)),
        "an incomplete guarantees clause should be a parser error, got: {error:?}"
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

// ---------------------------------------------------------------------------
// Contracts and the `lru_cache` decorator
// ---------------------------------------------------------------------------

/// A `needs` clause is enforced on a cache hit as well. The clause may name
/// state outside the frame, so a remembered answer is not a licence to skip the
/// caller's obligation: `spend(5)` twice must fail the second time, once the
/// budget the clause reads has been spent.
#[test]
fn edge_precondition_is_enforced_on_a_cache_hit() {
    let message = contract_error(
        "\
set budget to 1
lru_cache(8) to spend(x)
    needs budget is greater than 0
    set budget to budget - 1
    give back x
end
set first to spend(5)
expect first to be 5
spend(5)
",
    );
    assert!(
        message.contains("precondition"),
        "a spent budget must fail the precondition even on a cache hit, got: {message}"
    );
    assert!(
        message.contains("budget > 0"),
        "the failure must carry the clause text, got: {message}"
    );
}

/// A cache hit for a declaration with a satisfying precondition still answers
/// from memory without rerunning the body, while its postcondition is re-run
/// against the remembered answer in the current frame.
#[test]
fn edge_cache_hit_with_a_satisfied_precondition_still_answers() {
    let result = run_source_value(
        "\
set calls to 0
lru_cache(8) to cached(x)
    needs x >= 0
    set calls to calls + 1
    give back x + 1
    guarantees result is greater than x
end
set first to cached(2)
set second to cached(2)
expect calls to be 1
first + second
",
    )
    .expect("a satisfying precondition must let a cache hit through");

    assert_eq!(result, Value::Number(6.0));
}

/// A cache hit restores the body locals recorded with the answer, so an
/// `lru_cache` postcondition that names a local the body introduced resolves on
/// the second call even though the body did not execute again.
#[test]
fn edge_cache_hit_restores_body_locals_for_a_guarantee() {
    let result = run_source_value(
        "\
module Memo
    lru_cache(8) to cached(x)
        set y to x * 2
        give back y
        guarantees y is greater than 0
    end
    set first to cached(2)
    set second to cached(2)
    set total to first + second
    to result()
        give back total
    end
    export result
end
Memo.result()
",
    )
    .expect("a cache hit must restore the body-local frame for its postcondition");

    assert_eq!(result, Value::Number(8.0));
}

/// The restored body local is actually evaluated by the postcondition on a
/// cache hit, not merely resolved: lowering an external limit makes the second
/// identical call fail the body-local guarantee.
#[test]
fn edge_cache_hit_restored_body_local_fails_postcondition() {
    let message = contract_error(
        "\
set limit to 10
lru_cache(8) to cached(x)
    set y to x * 2
    give back y
    guarantees y < limit
end
set first to cached(2)
set limit to 3
cached(2)
",
    );
    assert!(
        message.contains("postcondition") && message.contains("y < limit"),
        "a cache hit must evaluate a restored body local against current state, got: {message}"
    );
}

// ---------------------------------------------------------------------------
// Postconditions read the frame the body ran in
// ---------------------------------------------------------------------------

/// The analyzer and the VM agree that a `guarantees` clause reads the frame the
/// body ran in, so a clause may name a binding the body introduced.
#[test]
fn edge_guarantees_may_name_a_body_local() {
    let result = run_source_value(
        "\
to bump(x)
    set y to x + 1
    give back y
    guarantees y is greater than 0
end
bump(4)
",
    )
    .expect("a postcondition naming a body local must be analyzed and evaluated");

    assert_eq!(result, Value::Number(5.0));
}

/// A postcondition naming a body local is really evaluated against that local,
/// so an unsatisfied one fails with the clause text.
#[test]
fn edge_guarantees_naming_a_body_local_can_fail() {
    let message = contract_error(
        "\
to shrink(x)
    set y to x - 10
    give back y
    guarantees y is greater than 0
end
shrink(4)
",
    );
    assert!(
        message.contains("postcondition") && message.contains("y > 0"),
        "a body-local postcondition must be evaluated, got: {message}"
    );
}

/// The value the call answers with is in scope as `result`, so the canonical
/// `guarantees result is greater than 0` is expressible.
#[test]
fn guarantees_may_name_the_answered_value_as_result() {
    let result = run_source_value(
        "\
to double(x)
    give back x * 2
    guarantees result is greater than 0
end
double(3)
",
    )
    .expect("`result` must be bound to the answered value");

    assert_eq!(result, Value::Number(6.0));

    let message = contract_error(
        "\
to negate(x)
    give back 0 - x
    guarantees result is greater than 0
end
negate(3)
",
    );
    assert!(
        message.contains("postcondition") && message.contains("result > 0"),
        "a failing `result` postcondition must be reported, got: {message}"
    );
}

// ---------------------------------------------------------------------------
// The clause words stay ordinary names
// ---------------------------------------------------------------------------

/// `guarantees` is not reserved: a callable may be named `guarantees`, and a
/// body statement that calls it stays a call rather than being rewritten into a
/// postcondition that drops it.
#[test]
fn edge_callable_named_guarantees_is_not_read_as_a_clause() {
    run_source_value(
        "\
set calls to 0
to guarantees(x)
    set calls to calls + 1
    give back x + 1
end
to use(x)
    guarantees(x)
    give back x
end
expect use(3) to be 3
expect calls to be 1
",
    )
    .expect("a call to a callable named guarantees must run");
}

/// A body whose last statement is a property/index expression on a variable
/// named `guarantees` stays an expression statement, not a postcondition.
#[test]
fn edge_callable_named_guarantees_may_be_used_with_postfix_operators() {
    let method_call = "\
object guarantees
    to can foo()
        give back 7
    end
end
to call()
    set seen to 0
    guarantees.foo()
    give back seen + 1
end
call()
";
    let answer = run_source_value(method_call).expect("a method call on `guarantees` must run");
    assert_eq!(answer, Value::Number(1.0));

    let indexed = "\
set guarantees to [9]
to pick()
    give back guarantees[0]
end
pick()
";
    let answer = run_source_value(indexed).expect("an index expression on `guarantees` must run");
    assert_eq!(answer, Value::Number(9.0));

    let last_statement = "\
object guarantees
    to can foo()
        give back 7
    end
end
to tail()
    guarantees.foo()
end
tail()
";
    let answer = run_source_value(last_statement)
        .expect("a trailing expression statement on `guarantees` must stay in the body");
    assert_eq!(answer, Value::Number(7.0));
}

/// A bare `guarantees` at the tail of a body is an expression statement naming
/// the variable, not a postcondition clause with a missing condition — whether
/// it stands alone before `end` or is part of a comparison expression.
#[test]
fn edge_bare_guarantees_at_tail_is_an_expression_statement() {
    let bare = "\
to answer()
    set guarantees to 7
    guarantees
end
answer()
";
    let answer = run_source_value(bare)
        .expect("a bare trailing `guarantees` must stay an expression statement");
    assert_eq!(answer, Value::Number(7.0));

    let compared = "\
to positive()
    set guarantees to 7
    guarantees is greater than 5
end
positive()
";
    let answer = run_source_value(compared)
        .expect("a comparison on a trailing `guarantees` must stay an expression");
    assert_eq!(answer, Value::YesNo(true));
}

/// A body statement indexing a list named `guarantees` with the worded `at`
/// operator stays an expression statement at the head, in the middle and at
/// the tail of the body, not a postcondition clause.
#[test]
fn edge_callable_named_guarantees_at_index_statement() {
    let head = "\
set guarantees to [9]
to read_head()
    guarantees at 0
    give back 5
end
read_head()
";
    let answer =
        run_source_value(head).expect("a head `guarantees at 0` statement must stay in the body");
    assert_eq!(answer, Value::Number(5.0));

    let middle = "\
set guarantees to [9]
to read_middle()
    set seen to 1
    guarantees at 0
    give back 5
end
read_middle()
";
    let answer = run_source_value(middle)
        .expect("a mid-body `guarantees at 0` statement must stay in the body");
    assert_eq!(answer, Value::Number(5.0));

    let tail = "\
set guarantees to [9]
to read_tail()
    set first to 0
    guarantees at 0
end
read_tail()
";
    let answer = run_source_value(tail)
        .expect("a trailing `guarantees at 0` statement must stay in the body");
    assert_eq!(answer, Value::Number(9.0));
}

/// A body statement indexing a list named `needs` with the worded `at`
/// operator stays an expression statement rather than being lifted out as a
/// precondition clause.
#[test]
fn edge_callable_named_needs_at_index_statement() {
    let head = "\
set needs to [9]
to read_head()
    needs at 0
    give back 5
end
read_head()
";
    let answer =
        run_source_value(head).expect("a head `needs at 0` statement must stay in the body");
    assert_eq!(answer, Value::Number(5.0));

    let middle = "\
set needs to [9]
to read_middle()
    set seen to 1
    needs at 0
    give back 5
end
read_middle()
";
    let answer =
        run_source_value(middle).expect("a mid-body `needs at 0` statement must stay in the body");
    assert_eq!(answer, Value::Number(5.0));

    let tail = "\
set needs to [9]
to read_tail()
    set first to 0
    needs at 0
end
read_tail()
";
    let answer =
        run_source_value(tail).expect("a trailing `needs at 0` statement must stay in the body");
    assert_eq!(answer, Value::Number(9.0));
}

/// A postcondition that reads state outside the frame is rechecked on a cache
/// hit, with and without a precondition that keeps the call in the frame.
#[test]
fn edge_guarantees_are_rechecked_on_a_cache_hit() {
    let without_needs = contract_error(
        "\
set limit to 10
lru_cache(8) to bounded(x)
    give back x
    guarantees x <= limit
end
set first to bounded(5)
set limit to 3
bounded(5)
",
    );
    assert!(
        without_needs.contains("postcondition") && without_needs.contains("x <= limit"),
        "a lowered limit must fail the postcondition on a cache hit, got: {without_needs}"
    );

    let with_needs = contract_error(
        "\
set limit to 10
lru_cache(8) to guarded(x)
    needs x >= 0
    give back x
    guarantees x <= limit
end
set first to guarded(5)
set limit to 3
guarded(5)
",
    );
    assert!(
        with_needs.contains("postcondition") && with_needs.contains("x <= limit"),
        "a cache hit in the frame must recheck the postcondition, got: {with_needs}"
    );
}

/// A bare `needs` at the head of a body is likewise an expression statement
/// naming the variable, not a precondition clause with a missing condition.
#[test]
fn edge_bare_needs_at_head_is_an_expression_statement() {
    let source = "\
set needs to 5
to head()
    needs
    give back 9
end
head()
";
    let answer = run_source_value(source)
        .expect("a bare `needs` at the head of a body must stay an expression statement");
    assert_eq!(answer, Value::Number(9.0));
}

/// A clause word followed by `-` is the subtraction expression on the variable
/// of that name, not a clause whose condition begins with a unary minus.
#[test]
fn edge_clause_word_followed_by_minus_stays_an_expression_statement() {
    let head = "\
set needs to 5
to subtract_at_head()
    needs - 1
    give back 9
end
subtract_at_head()
";
    let answer =
        run_source_value(head).expect("`needs - 1` at the head must stay an expression statement");
    assert_eq!(answer, Value::Number(9.0));

    let tail = "\
set guarantees to 5
to subtract_at_tail()
    set seen to 0
    guarantees - 1
end
subtract_at_tail()
";
    let answer = run_source_value(tail)
        .expect("`guarantees - 1` at the tail must stay an expression statement");
    assert_eq!(answer, Value::Number(4.0));
}

/// Comments around contract clauses stay attached to the line they were
/// written on: trailing a clause, between clauses and the body, and after the
/// last clause before `end`.
#[test]
fn edge_formatter_keeps_comments_around_contract_clauses() {
    let source = "\
to checked(x) // declaration
    // before the precondition
    needs x > 0 // positive input
    // about the body
    give back x
    // about the postcondition
    guarantees result > 0 // still positive
    // after the postcondition
end
";
    let formatted =
        redblue::formatter::format(source).expect("contract source should format cleanly");
    assert_eq!(
        formatted, source,
        "comments around contract clauses must stay on their own lines"
    );
    let again =
        redblue::formatter::format(&formatted).expect("formatted contract source should reparse");
    assert_eq!(again, formatted, "formatting contracts must be idempotent");
}

/// A contract failure points at the callable's declaration rather than at the
/// last body statement the interpreter happened to execute.
#[test]
fn edge_contract_failure_points_at_the_declaration() {
    let pre = run_source_value(
        "\
to positive(x)
    needs x > 0
    give back x
end
positive(0)
",
    )
    .expect_err("a precondition failure must be reported");
    assert_eq!(
        pre.span().map(|span| span.line),
        Some(1),
        "a precondition failure must point at the declaration, got: {pre:?}"
    );

    let post = run_source_value(
        "\
to small(x)
    give back x * 2
    guarantees result > 100
end
small(1)
",
    )
    .expect_err("a postcondition failure must be reported");
    assert_eq!(
        post.span().map(|span| span.line),
        Some(1),
        "a postcondition failure must point at the declaration, not a body line, got: {post:?}"
    );
}

/// A callable body claims the same block budget as every other `... end` form,
/// so nesting `to` declarations past the limit is the parser's own clean error
/// rather than a stack overflow.
#[test]
fn edge_contract_body_respects_the_block_nesting_limit() {
    let depth = redblue::parser::MAX_BLOCK_DEPTH + 2;
    let mut source = String::new();
    for index in 0..depth {
        source.push_str(&format!("to nested{index}()\n"));
    }
    source.push_str("    give back 1\n");
    for _ in 0..depth {
        source.push_str("end\n");
    }

    let error = run_source_value(&source).expect_err("nesting past the limit must be refused");
    assert!(
        matches!(error, Error::Parser(_, _)),
        "past MAX_BLOCK_DEPTH must be a parser error, got: {error:?}"
    );
    assert!(
        error.to_string().contains("Blocks nest more than"),
        "the refusal must be the block-depth limit, got: {error}"
    );
}

/// An empty string violates a text precondition, and the failure is a
/// catchable contract error that names the condition verbatim.
#[test]
fn edge_contract_empty_text_precondition_is_enforced() {
    let result = run_source_value(
        "\
to shout(name)
    needs name != \"\"
    give back uppercase(name)
end
shout(\"\")
",
    );
    assert!(
        result.is_err(),
        "an empty text argument must fail the precondition, got: {result:?}"
    );
    let message = match result {
        Err(Error::Runtime(message, _)) => message,
        other => panic!("expected a runtime ContractError, got {other:?}"),
    };

    assert!(
        message.contains("ContractError"),
        "an empty text argument must fail the precondition, got: {message}"
    );
    assert!(
        message.contains("precondition"),
        "the failure must say it is a precondition, got: {message}"
    );
    assert!(
        message.contains("name is not \"\""),
        "the failure must carry the empty-string condition text, got: {message}"
    );
}

/// Non-ASCII condition text is reported unchanged in the contract error.
#[test]
fn edge_contract_unicode_condition_is_reported_verbatim() {
    let message = contract_error(
        "\
to greet(name)
    needs name != \"🚀\"
    give back name
end
greet(\"🚀\")
",
    );

    assert!(
        message.contains("ContractError"),
        "a violated unicode condition must be a ContractError, got: {message}"
    );
    assert!(
        message.contains("name is not \"🚀\""),
        "unicode condition text must be reported verbatim, got: {message}"
    );
}

/// A postcondition that names `nothing` holds on a `nothing` return and fails
/// when another exit path returns a value.
#[test]
fn edge_contract_guarantees_checks_a_nothing_return() {
    let source = "\
to clear(flag)
    if flag then
        give back 1
    end
    give back nothing
    guarantees result is nothing
end
clear(no)
";
    run_source_value(source).expect("returning nothing must satisfy the postcondition");

    let message = contract_error(&source.replace("clear(no)", "clear(yes)"));
    assert!(
        message.contains("ContractError"),
        "returning a value must fail the nothing postcondition, got: {message}"
    );
    assert!(
        message.contains("postcondition"),
        "the failure must say it is a postcondition, got: {message}"
    );
    assert!(
        message.contains("result is nothing"),
        "the failure must carry the condition text, got: {message}"
    );
}

/// The terse `fn` declaration path carries `needs` just like `to`; a failing
/// precondition is enforced before the body runs and names the condition.
#[test]
fn edge_terse_fn_precondition_is_enforced() {
    let message = contract_error(
        "\
fn positive(x)
    needs x > 0
    give back x
end
positive(-1)
",
    );
    assert!(
        message.contains("ContractError"),
        "a terse fn precondition failure must name ContractError, got: {message}"
    );
    assert!(
        message.contains("precondition"),
        "a terse fn precondition failure must say precondition, got: {message}"
    );
    assert!(
        message.contains("positive") && message.contains("x > 0"),
        "a terse fn precondition failure must name the function and condition, got: {message}"
    );
}

/// The terse `fn` declaration path carries `guarantees` just like `to`; a
/// failing postcondition is enforced on return with `result` bound.
#[test]
fn edge_terse_fn_postcondition_is_enforced() {
    let message = contract_error(
        "\
fn identity(x)
    give back x
    guarantees result > 0
end
identity(-1)
",
    );
    assert!(
        message.contains("ContractError"),
        "a terse fn postcondition failure must name ContractError, got: {message}"
    );
    assert!(
        message.contains("postcondition"),
        "a terse fn postcondition failure must say postcondition, got: {message}"
    );
    assert!(
        message.contains("identity") && message.contains("result > 0"),
        "a terse fn postcondition failure must name the function and condition, got: {message}"
    );
}
