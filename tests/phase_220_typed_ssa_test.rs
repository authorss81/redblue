//! Phase 220: gradual type annotations lower annotated functions to typed,
//! unboxed SSA IR without dynamic tag dispatch on the typed paths.

use redblue::bytecode::typed_ir::{
    lower_typed_function, lower_typed_program, verify_typed_function, TypedBinaryOp, TypedIrError,
    TypedIrOp, TypedTerminator, TypedType,
};
use redblue::lexer::Lexer;
use redblue::parser::{Program, Statement};

fn parse(source: &str) -> Program {
    let tokens = Lexer::tokenize(source).expect("the program should lex");
    let program = redblue::parser::parse(tokens).expect("the program should parse");
    redblue::analyzer::analyze(&program).expect("the program should analyze");
    program
}

fn lower(source: &str, name: &str) -> redblue::bytecode::typed_ir::TypedIrFunction {
    let program = parse(source);
    let function = lower_typed_function(&program, name).expect("the function should lower");
    verify_typed_function(&function).expect("the typed IR should verify");
    function
}

fn ops(function: &redblue::bytecode::typed_ir::TypedIrFunction) -> Vec<&TypedIrOp> {
    function
        .blocks
        .iter()
        .flat_map(|block| block.instructions.iter().map(|instruction| &instruction.op))
        .collect()
}

#[test]
fn typed_number_function_lowers_to_unboxed_ops_without_dynamic_dispatch() {
    let source = "to add(a : number, b : number) : number\n\
                      give back a + b\n\
                  end\n\
                  say add(2, 3)\n";
    let function = lower(source, "add");

    assert_eq!(
        function
            .params
            .iter()
            .map(|p| p.ty.clone())
            .collect::<Vec<_>>(),
        vec![TypedType::Number, TypedType::Number]
    );
    assert_eq!(function.return_type, TypedType::Number);
    assert!(ops(&function).iter().any(|op| matches!(
        op,
        TypedIrOp::NumberBinary {
            op: TypedBinaryOp::Add,
            ..
        }
    )));
    assert!(
        !ops(&function).iter().any(|op| op.is_dynamic()),
        "a typed number path must not contain dynamic tag-dispatch ops: {:?}",
        ops(&function)
    );
    assert_eq!(function.dynamic_op_count(), 0);
    assert!(matches!(
        function.blocks[0].terminator,
        TypedTerminator::Return(Some(_))
    ));
}

#[test]
fn unannotated_functions_are_left_dynamic_and_not_typed_lowered() {
    let source = "to add(a, b)\n\
                      give back a + b\n\
                  end\n\
                  say add(2, 3)\n";
    let program = parse(source);
    let lowered = lower_typed_program(&program).expect("the program should lower");
    assert!(
        lowered.functions.is_empty(),
        "an unannotated function must keep its dynamic path, got: {:?}",
        lowered.functions
    );
    assert!(
        matches!(
            lower_typed_function(&program, "add"),
            Err(TypedIrError::NotAnnotated { .. })
        ),
        "asking for a typed lowering of an unannotated function must be refused clearly"
    );
}

#[test]
fn annotated_and_bare_functions_still_print_the_same_values() {
    let annotated = parse(
        "to add(a : number, b : number) : number\n\
             give back a + b\n\
         end\n\
         say add(2, 3)\n",
    );
    let bare = parse(
        "to add(a, b)\n\
             give back a + b\n\
         end\n\
         say add(2, 3)\n",
    );
    let (mut annotated_vm, annotated_result) = redblue::run_isolated(&annotated);
    let (mut bare_vm, bare_result) = redblue::run_isolated(&bare);
    annotated_result.expect("annotated program should run");
    bare_result.expect("bare program should run");
    let annotated_output = annotated_vm.take_output();
    let bare_output = bare_vm.take_output();
    assert_eq!(annotated_output, vec!["5".to_string()]);
    assert_eq!(annotated_output, bare_output);
}

#[test]
fn typed_number_function_mixes_int_literals_and_explicit_widening() {
    let source = r#"
to scale(value : number) : number
    give back value * 2 + 0.5
end
say scale(3)
"#;
    let function = lower(source, "scale");
    let ops = ops(&function);

    assert!(
        ops.iter().any(|op| matches!(op, TypedIrOp::IntToNumber(_))),
        "an integral literal must widen explicitly to number: {ops:?}"
    );
    assert!(
        ops.iter().any(|op| matches!(
            op,
            TypedIrOp::NumberBinary {
                op: TypedBinaryOp::Mul,
                ..
            }
        )),
        "number arithmetic must stay unboxed: {ops:?}"
    );
    assert!(
        ops.iter().any(|op| matches!(
            op,
            TypedIrOp::NumberBinary {
                op: TypedBinaryOp::Add,
                ..
            }
        )),
        "fractional number arithmetic must stay unboxed: {ops:?}"
    );
    assert_eq!(function.dynamic_op_count(), 0);
    assert!(function.unboxed_op_count() >= 3);
}

#[test]
fn integral_only_typed_function_uses_int_ops_and_widens_at_boundary() {
    let source = r#"
to ones() : number
    give back 1 + 2 * 3
end
say ones()
"#;
    let function = lower(source, "ones");
    let ops = ops(&function);

    assert!(ops.iter().any(|op| matches!(
        op,
        TypedIrOp::IntCheckedBinary {
            op: TypedBinaryOp::Mul,
            ..
        }
    )));
    assert!(ops.iter().any(|op| matches!(op, TypedIrOp::IntToFloat(_))));
    assert!(ops.iter().any(|op| matches!(
        op,
        TypedIrOp::FloatBinary {
            op: TypedBinaryOp::Add,
            ..
        }
    )));
    assert!(!ops.iter().any(|op| matches!(
        op,
        TypedIrOp::IntBinary { .. } | TypedIrOp::NumberBinary { .. }
    )));
    assert_eq!(function.dynamic_op_count(), 0);
}

#[test]
fn typed_if_merges_branch_values_with_phi_and_no_dynamic_dispatch() {
    let source = r#"
to choose(flag : yes/no, a : number, b : number) : number
    set result to a
    if flag then
        set result to b
    end
    give back result
end
say choose(yes, 10, 20)
"#;
    let function = lower(source, "choose");

    assert!(function.blocks.iter().any(|block| !block.phis.is_empty()));
    assert!(function
        .blocks
        .iter()
        .any(|block| matches!(block.terminator, TypedTerminator::Branch { .. })));
    assert_eq!(function.dynamic_op_count(), 0);
    verify_typed_function(&function).expect("phi merge must verify");
}

#[test]
fn typed_while_loop_uses_header_phis_without_dynamic_dispatch() {
    let source = r#"
to sum_to(limit : number) : number
    set total to 0
    set index to 0
    while index < limit
        set total to total + index
        set index to index + 1
    end
    give back total
end
say sum_to(4)
"#;
    let function = lower(source, "sum_to");
    let ops = ops(&function);

    let header = function
        .blocks
        .iter()
        .find(|block| !block.phis.is_empty())
        .expect("the loop header must carry loop-carried phis");
    assert!(
        header.phis.iter().all(|phi| phi.inputs.len() == 2),
        "a loop-header phi needs an entry and a back-edge input: {:?}",
        header.phis
    );
    assert!(
        header.phis.iter().all(|phi| phi.ty == TypedType::Float),
        "loop-carried int variables must widen to Float for checked arithmetic: {:?}",
        header.phis
    );
    assert!(ops.iter().any(|op| matches!(
        op,
        TypedIrOp::NumberBinary {
            op: TypedBinaryOp::Less,
            ..
        }
    )));
    assert!(ops.iter().any(|op| matches!(
        op,
        TypedIrOp::FloatBinary {
            op: TypedBinaryOp::Add,
            ..
        }
    )));
    assert_eq!(function.dynamic_op_count(), 0);
    verify_typed_function(&function).expect("loop phis must verify");
}

#[test]
fn typed_text_and_boolean_paths_use_unboxed_operations() {
    let source = r#"
to greet(name : text) : text
    give back "hello " + name
end
to both(a : yes/no, b : yes/no) : yes/no
    give back a and b
end
say greet("Ada")
say both(yes, no)
"#;
    let greeting = lower(source, "greet");
    let both = lower(source, "both");

    assert!(ops(&greeting).iter().any(|op| matches!(
        op,
        TypedIrOp::TextBinary {
            op: TypedBinaryOp::Add,
            ..
        }
    )));
    assert_eq!(greeting.dynamic_op_count(), 0);
    assert!(ops(&both).iter().any(|op| matches!(
        op,
        TypedIrOp::BoolBinary {
            op: TypedBinaryOp::And,
            ..
        }
    )));
    assert_eq!(both.dynamic_op_count(), 0);
}

#[test]
fn typed_recursive_call_stays_typed_without_dynamic_dispatch() {
    let source = r#"
to factorial(value : number) : number
    if value <= 1 then
        give back 1
    end
    give back value * factorial(value - 1)
end
say factorial(5)
"#;
    let function = lower(source, "factorial");
    let ops = ops(&function);

    assert!(ops.iter().any(|op| matches!(
        op,
        TypedIrOp::Call {
            name,
            ..
        } if name == "factorial"
    )));
    assert!(ops
        .iter()
        .any(|op| matches!(op, TypedIrOp::NumberBinary { .. })));
    assert_eq!(function.dynamic_op_count(), 0);
}

#[test]
fn gradual_anything_parameter_keeps_explicit_dynamic_operations() {
    let source = r#"
to add_one(value : anything) : anything
    give back value + 1
end
say add_one(4)
"#;
    let function = lower(source, "add_one");

    assert!(ops(&function).iter().any(|op| matches!(
        op,
        TypedIrOp::DynamicBinary {
            op: TypedBinaryOp::Add,
            ..
        }
    )));
    assert_eq!(function.dynamic_op_count(), 1);
}

#[test]
fn edge_type_mismatch_in_typed_expression_is_rejected() {
    let program = parse(
        r#"
to bad(value : text) : text
    give back value + 1
end
"#,
    );
    let result = lower_typed_function(&program, "bad");

    assert!(
        result.is_err(),
        "text plus number must not lower as typed arithmetic"
    );
    assert!(matches!(result, Err(TypedIrError::TypeMismatch { .. })));
}

#[test]
fn edge_unsupported_statement_is_reported_as_fallback_not_rewritten() {
    let source = r#"
to total_numbers(values : list of number) : number
    set total to 0
    for each value in values
        set total to total + value
    end
    give back total
end
say total_numbers([1, 2, 3])
"#;
    let program = parse(source);
    let lowered = lower_typed_program(&program).expect("unsupported constructs must fall back");
    assert!(lowered.functions.is_empty());
    assert_eq!(lowered.fallbacks.len(), 1);
    assert_eq!(lowered.fallbacks[0].name, "total_numbers");
    assert!(
        lowered.fallbacks[0].reason.contains("for each"),
        "fallback should explain what it skipped: {:?}",
        lowered.fallbacks[0]
    );
    assert!(matches!(
        lower_typed_function(&program, "total_numbers"),
        Err(TypedIrError::Unsupported { .. })
    ));

    let (mut vm, result) = redblue::run_isolated(&program);
    result.expect("the dynamic interpreter must still run the original function");
    assert_eq!(vm.take_output(), vec!["6".to_string()]);
}

#[test]
fn edge_missing_function_is_reported_clearly() {
    let program = parse(
        r#"
to add(a : number, b : number) : number
    give back a + b
end
"#,
    );
    let result = lower_typed_function(&program, "missing");

    assert!(result.is_err());
    assert!(matches!(
        result,
        Err(TypedIrError::FunctionNotFound { name }) if name == "missing"
    ));
}

#[test]
fn edge_verifier_rejects_dynamic_dispatch_smuggled_into_typed_path() {
    let source = r#"
to add(a : number, b : number) : number
    give back a + b
end
say add(2, 3)
"#;
    let program = parse(source);
    let mut function = lower_typed_function(&program, "add").expect("function should lower");
    let instruction = function
        .blocks
        .iter_mut()
        .flat_map(|block| block.instructions.iter_mut())
        .find(|instruction| matches!(instruction.op, TypedIrOp::NumberBinary { .. }))
        .expect("typed addition should be a NumberBinary");

    let TypedIrOp::NumberBinary { op, left, right } = instruction.op.clone() else {
        unreachable!("the instruction was selected as NumberBinary");
    };
    instruction.op = TypedIrOp::DynamicBinary { op, left, right };

    let result = verify_typed_function(&function);
    assert!(
        result.is_err(),
        "the verifier must reject dynamic tag dispatch on statically typed numbers"
    );
}

#[test]
fn edge_empty_body_for_typed_return_is_rejected() {
    let program = parse(
        r#"
to nothing_number() : number
end
"#,
    );
    let result = lower_typed_function(&program, "nothing_number");

    assert!(
        result.is_err(),
        "a function typed to return number must not lower an implicit nothing return"
    );
}

#[test]
fn edge_unknown_annotation_is_rejected_with_a_clear_parse_error() {
    let tokens = Lexer::tokenize(
        r#"
to bad(value : notatype) : number
    give back 1
end
"#,
    )
    .expect("the tokenizer does not judge the type name");
    let result = redblue::parser::parse(tokens);

    assert!(
        result.is_err(),
        "an unknown annotation type must be refused"
    );
    let message = format!("{}", result.expect_err("parse must fail"));
    assert!(
        message.contains("notatype"),
        "the diagnostic should name the unknown annotation: {message}"
    );
}

#[test]
fn edge_anything_value_cannot_flow_into_concrete_return_slot() {
    let program = parse(
        r#"
to bad(value : anything) : number
    give back value
end
say bad(4)
"#,
    );
    let result = lower_typed_function(&program, "bad");
    assert!(
        result.is_err(),
        "a boxed anything value must not be accepted in an unboxed number return slot"
    );
    assert!(matches!(result, Err(TypedIrError::Unsupported { .. })));

    let lowered = lower_typed_program(&program).expect("a gradual function must fall back cleanly");
    assert!(lowered.functions.is_empty());
    assert_eq!(lowered.fallbacks.len(), 1);
    assert_eq!(lowered.fallbacks[0].name, "bad");

    let (mut vm, run) = redblue::run_isolated(&program);
    run.expect("the dynamic interpreter still runs the gradual function");
    assert_eq!(vm.take_output(), vec!["4".to_string()]);
}

#[test]
fn edge_branch_only_binding_is_order_independent() {
    let first = parse(
        r#"
to pick(flag : yes/no) : anything
    if flag then
        set chosen to 1
    else
        say "no binding"
    end
    give back chosen
end
"#,
    );
    let second = parse(
        r#"
to pick(flag : yes/no) : anything
    if flag then
        say "no binding"
    else
        set chosen to 1
    end
    give back chosen
end
"#,
    );
    let first_program = lower_typed_program(&first).expect("first branch order should lower");
    let second_program = lower_typed_program(&second).expect("second branch order should lower");
    assert_eq!(first_program.functions.len(), 1);
    assert_eq!(second_program.functions.len(), 1);
    assert!(first_program.fallbacks.is_empty());
    assert!(second_program.fallbacks.is_empty());

    for function in [&first_program.functions[0], &second_program.functions[0]] {
        verify_typed_function(function).expect("branch merge phi must verify");
        let phi = function
            .blocks
            .iter()
            .flat_map(|block| &block.phis)
            .find(|phi| phi.ty == TypedType::Anything)
            .expect("a branch-missing binding must produce an anything phi");
        assert_eq!(phi.inputs.len(), 2);
        for (_, incoming) in &phi.inputs {
            assert_eq!(
                function.value_types[*incoming as usize],
                TypedType::Anything,
                "every phi input must use the boxed anything representation"
            );
        }
        assert!(
            ops(function)
                .iter()
                .any(|op| matches!(op, TypedIrOp::BoxValue(_))),
            "a concrete branch input must be boxed explicitly for the anything phi"
        );
        assert!(
            !ops(function)
                .iter()
                .any(|op| matches!(op, TypedIrOp::LoadGlobal { .. })),
            "a branch-bound local must not silently degrade to LoadGlobal"
        );
    }
}

#[test]
fn edge_variable_bound_only_in_loop_body_is_carried_by_header_phi() {
    let source = r#"
to last_number(limit : number) : anything
    set index to 0
    while index < limit
        set last to index
        set index to index + 1
    end
    give back last
end
say last_number(3)
"#;
    let program = parse(source);
    let lowered = lower_typed_program(&program).expect("body-only loop binding should lower");
    assert_eq!(lowered.functions.len(), 1);
    assert!(lowered.fallbacks.is_empty());
    let function = &lowered.functions[0];
    verify_typed_function(function).expect("loop phi must verify");
    assert!(
        !ops(function)
            .iter()
            .any(|op| matches!(op, TypedIrOp::LoadGlobal { .. })),
        "a loop-body-only binding must not be read as a global"
    );
    let phi = function
        .blocks
        .iter()
        .flat_map(|block| &block.phis)
        .find(|phi| phi.ty == TypedType::Anything)
        .expect("a body-only loop binding needs an anything header phi");
    assert_eq!(
        phi.inputs.len(),
        2,
        "the header phi needs an entry undefined input and a back-edge input"
    );
    for (_, incoming) in &phi.inputs {
        assert_eq!(
            function.value_types[*incoming as usize],
            TypedType::Anything
        );
    }
    assert!(
        function.blocks.iter().any(|block| matches!(
            block.terminator,
            TypedTerminator::Return(Some(value)) if value == phi.result
        )),
        "the read after the loop must use the header phi"
    );

    let concrete_source = r#"
to last_number(limit : number) : number
    set index to 0
    while index < limit
        set last to index
        set index to index + 1
    end
    give back last
end
"#;
    let concrete = parse(concrete_source);
    assert!(
        lower_typed_function(&concrete, "last_number").is_err(),
        "a boxed loop-body-only value must not silently enter a number return slot"
    );
    let fallback =
        lower_typed_program(&concrete).expect("concrete body-only loop should fall back");
    assert!(fallback.functions.is_empty());
    assert_eq!(fallback.fallbacks.len(), 1);
    assert_eq!(fallback.fallbacks[0].name, "last_number");
}

#[test]
fn edge_verifier_rejects_gradual_value_in_concrete_return_and_phi() {
    let identity_program = parse(
        r#"
to identity(value : anything) : anything
    give back value
end
"#,
    );
    let mut identity =
        lower_typed_function(&identity_program, "identity").expect("identity should lower");
    identity.return_type = TypedType::Number;
    let result = verify_typed_function(&identity);
    assert!(
        result.is_err(),
        "the verifier must reject an anything return operand in a number return slot"
    );

    let branch_program = parse(
        r#"
to pick(flag : yes/no) : anything
    if flag then
        set chosen to 1
    else
        say "no binding"
    end
    give back chosen
end
"#,
    );
    let mut pick = lower_typed_function(&branch_program, "pick").expect("pick should lower");
    let (block_index, phi_index, phi_result) = pick
        .blocks
        .iter()
        .enumerate()
        .find_map(|(block_index, block)| {
            block
                .phis
                .iter()
                .enumerate()
                .find(|(_, phi)| phi.ty == TypedType::Anything)
                .map(|(phi_index, phi)| (block_index, phi_index, phi.result))
        })
        .expect("pick must have an anything phi");
    pick.return_type = TypedType::Int;
    pick.blocks[block_index].phis[phi_index].ty = TypedType::Int;
    pick.value_types[phi_result as usize] = TypedType::Int;
    let result = verify_typed_function(&pick);
    assert!(
        matches!(result, Err(TypedIrError::Verification(ref message)) if message.contains("phi")),
        "the verifier must reject an anything phi input in an int phi, got: {result:?}"
    );
}

#[test]
fn edge_int_arithmetic_overflow_widens_instead_of_wrapping() {
    let source = r#"
to overflowing() : number
    give back 9007199254740992 * 9007199254740992
end
say overflowing()
"#;
    let function = lower(source, "overflowing");
    let ops = ops(&function);
    assert!(
        ops.iter().any(|op| matches!(
            op,
            TypedIrOp::IntCheckedBinary {
                op: TypedBinaryOp::Mul,
                ..
            }
        )),
        "large integer multiply must use the checked widening op: {ops:?}"
    );
    assert!(
        !ops.iter().any(|op| matches!(
            op,
            TypedIrOp::IntBinary {
                op: TypedBinaryOp::Add | TypedBinaryOp::Sub | TypedBinaryOp::Mul,
                ..
            }
        )),
        "raw wrapping IntBinary arithmetic must not be emitted: {ops:?}"
    );
    assert_eq!(function.dynamic_op_count(), 0);

    let tampered = {
        let mut clone = function.clone();
        let instruction = clone
            .blocks
            .iter_mut()
            .flat_map(|block| block.instructions.iter_mut())
            .find(|instruction| matches!(instruction.op, TypedIrOp::IntCheckedBinary { .. }))
            .expect("the overflow multiply should be IntCheckedBinary");
        let TypedIrOp::IntCheckedBinary { op, left, right } = instruction.op.clone() else {
            unreachable!("the instruction was selected as IntCheckedBinary");
        };
        instruction.op = TypedIrOp::IntBinary { op, left, right };
        clone
    };
    assert!(
        verify_typed_function(&tampered).is_err(),
        "the verifier must reject raw IntBinary arithmetic with no overflow guard"
    );

    let program = parse(source);
    let (mut vm, result) = redblue::run_isolated(&program);
    result.expect("the dynamic engine should evaluate the finite f64 product");
    let expected = format!("{}", 9007199254740992.0_f64 * 9007199254740992.0_f64);
    assert_eq!(vm.take_output(), vec![expected]);
}

#[test]
fn edge_multiple_assignment_arity_mismatch_is_rejected() {
    let mut program = parse(
        r#"
to bad(a : number) : number
    set a, b to 1, 2
    give back a + b
end
"#,
    );
    let body = program
        .statements
        .iter_mut()
        .find_map(|statement| match &mut statement.statement {
            Statement::Function { name, body, .. } if name == "bad" => Some(body),
            _ => None,
        })
        .expect("the function declaration should be at top level");
    let multiple = body
        .iter_mut()
        .find_map(|statement| match &mut statement.statement {
            Statement::SetMultiple { names, values } => Some((names, values)),
            _ => None,
        })
        .expect("the function should contain a multiple assignment");
    assert_eq!(multiple.0.len(), 2);
    multiple.1.pop();

    let result = lower_typed_function(&program, "bad");
    assert!(
        matches!(
            result,
            Err(TypedIrError::ArityMismatch {
                ref name,
                expected: 2,
                found: 1,
                ..
            }) if name == "multiple assignment"
        ),
        "mismatched multiple-assignment arity must be rejected, got: {result:?}"
    );
}

#[test]
fn multiple_assignment_coerces_declared_rhs_values() {
    let source = r#"
to combine(a : number, b : number) : number
    set a, b to 1, 2
    give back a + b
end
say combine(0, 0)
"#;
    let function = lower(source, "combine");
    let ops = ops(&function);
    let coercions = ops
        .iter()
        .filter(|op| matches!(op, TypedIrOp::IntToNumber(_)))
        .count();
    assert_eq!(
        coercions, 2,
        "both RHS literals of the multiple assignment must coerce to the declared number type: {ops:?}"
    );
    assert_eq!(function.dynamic_op_count(), 0);

    let program = parse(source);
    let (mut vm, result) = redblue::run_isolated(&program);
    result.expect("the dynamic engine should run the multiple assignment");
    assert_eq!(vm.take_output(), vec!["3".to_string()]);
}

#[test]
fn edge_logical_operators_evaluate_rhs_eagerly_matching_dynamic_engine() {
    let source = r#"
to noisy() : yes/no
    say "rhs"
    give back yes
end
to both(flag : yes/no) : yes/no
    give back flag and noisy()
end
to either(flag : yes/no) : yes/no
    give back flag or noisy()
end
say both(no)
say either(yes)
"#;
    for (name, expected_op) in [("both", TypedBinaryOp::And), ("either", TypedBinaryOp::Or)] {
        let function = lower(source, name);
        let instructions: Vec<&TypedIrOp> = function
            .blocks
            .iter()
            .flat_map(|block| block.instructions.iter().map(|instruction| &instruction.op))
            .collect();
        let call_index = instructions
            .iter()
            .position(|op| matches!(op, TypedIrOp::Call { name, .. } if name == "noisy"))
            .expect("the side-effecting RHS call must be preserved");
        let binary_index = instructions
            .iter()
            .position(|op| matches!(op, TypedIrOp::BoolBinary { op, .. } if *op == expected_op))
            .expect("the logical operator must stay a typed BoolBinary");
        assert!(
            call_index < binary_index,
            "the RHS must be evaluated before the logical op, not short-circuited"
        );
        assert_eq!(function.dynamic_op_count(), 0);
    }

    let program = parse(source);
    let (mut vm, result) = redblue::run_isolated(&program);
    result.expect("the dynamic engine should run the eager logical operators");
    assert_eq!(
        vm.take_output(),
        vec![
            "rhs".to_string(),
            "no".to_string(),
            "rhs".to_string(),
            "yes".to_string()
        ],
        "Redblue evaluates both operands of `and`/`or`"
    );

    let failing = r#"
to failing(flag : yes/no) : yes/no
    give back flag and 1 / 0 > 0
end
say failing(no)
"#;
    let failing_function = lower(failing, "failing");
    let failing_ops = ops(&failing_function);
    assert!(failing_ops.iter().any(|op| matches!(
        op,
        TypedIrOp::FloatBinary {
            op: TypedBinaryOp::Div,
            ..
        }
    )));
    assert!(failing_ops.iter().any(|op| matches!(
        op,
        TypedIrOp::BoolBinary {
            op: TypedBinaryOp::And,
            ..
        }
    )));
    let failing_program = parse(failing);
    let (_vm, result) = redblue::run_isolated(&failing_program);
    assert!(
        result.is_err(),
        "the dynamic engine evaluates the failing RHS instead of short-circuiting"
    );
}

#[test]
fn typed_membership_lowers_to_typed_list_check_without_dynamic_dispatch() {
    let source = r#"
to member(items : list of text, needle : text) : yes/no
    give back needle is in items
end
say member(["a", "b"], "b")
"#;
    let function = lower(source, "member");
    let ops = ops(&function);
    assert!(
        ops.iter()
            .any(|op| matches!(op, TypedIrOp::ListContains { .. })),
        "typed membership must lower to ListContains: {ops:?}"
    );
    assert!(
        !ops.iter().any(|op| matches!(
            op,
            TypedIrOp::DynamicBinary {
                op: TypedBinaryOp::In,
                ..
            }
        )),
        "typed membership must not fall back to dynamic dispatch: {ops:?}"
    );
    assert_eq!(function.dynamic_op_count(), 0);

    let tampered = {
        let mut clone = function.clone();
        let instruction = clone
            .blocks
            .iter_mut()
            .flat_map(|block| block.instructions.iter_mut())
            .find(|instruction| matches!(instruction.op, TypedIrOp::ListContains { .. }))
            .expect("typed membership should be ListContains");
        let TypedIrOp::ListContains { item, list } = instruction.op.clone() else {
            unreachable!("the instruction was selected as ListContains");
        };
        instruction.op = TypedIrOp::DynamicBinary {
            op: TypedBinaryOp::In,
            left: item,
            right: list,
        };
        clone
    };
    assert!(
        verify_typed_function(&tampered).is_err(),
        "the verifier must reject dynamic membership dispatch on statically typed operands"
    );

    let program = parse(source);
    let (mut vm, result) = redblue::run_isolated(&program);
    result.expect("the dynamic engine should run membership");
    assert_eq!(vm.take_output(), vec!["yes".to_string()]);
}

#[test]
fn edge_typed_membership_with_text_haystack_is_rejected() {
    let program = parse(
        r#"
to bad(needle : text) : yes/no
    give back needle is in "abc"
end
"#,
    );
    let result = lower_typed_function(&program, "bad");
    assert!(
        matches!(
            result,
            Err(TypedIrError::TypeMismatch { ref context, .. })
                if context.contains("membership")
        ),
        "`in` over a statically typed text haystack must be rejected at lowering, got: {result:?}"
    );
}

#[test]
fn edge_mismatched_type_equality_lowers_to_constant_false_and_runs_equal() {
    let source = r#"
to differs(value : text) : yes/no
    give back value is 5
end
to same(value : text) : yes/no
    give back value is not 5
end
say differs("x")
say same("x")
"#;
    let differs = lower(source, "differs");
    let differs_ops = ops(&differs);
    assert!(
        differs_ops
            .iter()
            .any(|op| matches!(op, TypedIrOp::ConstBool(false))),
        "mismatched-type equality must lower to constant false: {differs_ops:?}"
    );
    assert_eq!(differs.dynamic_op_count(), 0);

    let same = lower(source, "same");
    let same_ops = ops(&same);
    assert!(
        same_ops
            .iter()
            .any(|op| matches!(op, TypedIrOp::ConstBool(true))),
        "mismatched-type inequality must lower to constant true: {same_ops:?}"
    );
    assert_eq!(same.dynamic_op_count(), 0);

    let program = parse(source);
    let (mut vm, result) = redblue::run_isolated(&program);
    result.expect("the dynamic engine should run mismatched-type equality");
    assert_eq!(vm.take_output(), vec!["no".to_string(), "yes".to_string()]);
}

#[test]
fn edge_typed_list_equality_keeps_numeric_representations_dynamic() {
    let source = r#"
to matches_declared(items : list of number) : yes/no
    give back items is [1]
end
to mixed_numeric_literals() : yes/no
    give back [1] is [1.0]
end
say matches_declared([1])
say mixed_numeric_literals()
"#;
    for name in ["matches_declared", "mixed_numeric_literals"] {
        let function = lower(source, name);
        let function_ops = ops(&function);
        assert!(
            function_ops.iter().any(|op| matches!(
                op,
                TypedIrOp::DynamicBinary {
                    op: TypedBinaryOp::Equal,
                    ..
                }
            )),
            "{name} must compare numeric-typed lists dynamically, not as a constant: {function_ops:?}"
        );
        assert!(
            !function_ops
                .iter()
                .any(|op| matches!(op, TypedIrOp::ConstBool(_))),
            "{name} must not fold equality of runtime-compatible numeric lists: {function_ops:?}"
        );
    }

    let program = parse(source);
    let (mut vm, result) = redblue::run_isolated(&program);
    result.expect("the dynamic engine should run typed list equality");
    assert_eq!(vm.take_output(), vec!["yes".to_string(), "yes".to_string()]);
}

#[test]
fn typed_number_membership_against_integer_literal_list_lowers_and_runs() {
    let source = r#"
to contains(needle : number) : yes/no
    give back needle is in [1, 2]
end
say contains(2)
say contains(3.5)
say contains(1.0)
"#;
    let program = parse(source);
    let function = lower_typed_function(&program, "contains")
        .expect("numeric membership against an integer literal list must lower");
    verify_typed_function(&function).expect("the lowered numeric membership must verify");
    let lowered = lower_typed_program(&program).expect("the program must lower");
    assert_eq!(lowered.functions.len(), 1);
    assert!(lowered.fallbacks.is_empty());

    let (mut vm, result) = redblue::run_isolated(&program);
    result.expect("the dynamic engine should execute numeric membership");
    assert_eq!(
        vm.take_output(),
        vec!["yes".to_string(), "no".to_string(), "yes".to_string()]
    );
}

#[test]
fn edge_typed_function_with_function_literal_falls_back_instead_of_fake_ir() {
    let source = r#"
to apply(x : number) : number
    set double to to (y) give back y * 2
    give back double(x)
end
say apply(3)
"#;
    let program = parse(source);
    let direct = lower_typed_function(&program, "apply");
    assert!(
        matches!(
            direct,
            Err(TypedIrError::Unsupported { ref feature, .. })
                if feature.contains("function literal")
        ),
        "a function literal must be reported as unsupported rather than lowered to fake IR, got: {direct:?}"
    );

    let lowered = lower_typed_program(&program).expect("the program should lower with a fallback");
    assert!(
        lowered.functions.is_empty(),
        "a function using a function literal must stay dynamic: {:?}",
        lowered.functions
    );
    assert!(
        lowered.fallbacks.iter().any(
            |fallback| fallback.name == "apply" && fallback.reason.contains("function literal")
        ),
        "the function using a function literal must be recorded as a fallback: {:?}",
        lowered.fallbacks
    );

    let (mut vm, result) = redblue::run_isolated(&program);
    result.expect("the dynamic engine should still execute the function literal");
    assert_eq!(vm.take_output(), vec!["6".to_string()]);
}
