//! Generic declarations: type parameters on functions, objects, enums and
//! methods, with explicit instantiation and monomorphization.
//!
//! Both engine paths are compared on every execution test: the tree-walking
//! interpreter and the bytecode VM must produce the same output for generic
//! declarations, explicit instantiations, nested instantiations and dynamic
//! calls that omit type arguments.

use redblue::bytecode::compile_source;
use redblue::bytecode::vm::BytecodeVm;
use redblue::bytecode::{Block, Chunk};
use redblue::lexer::Lexer;
use redblue::parser::parse;
use redblue::Error;

fn front_end_error(source: &str) -> Option<Error> {
    let tokens = match Lexer::tokenize(source) {
        Ok(tokens) => tokens,
        Err(error) => return Some(error),
    };
    let ast = match parse(tokens) {
        Ok(ast) => ast,
        Err(error) => return Some(error),
    };
    redblue::analyzer::analyze(&ast).err()
}

fn analyzer_failure(source: &str) -> (String, redblue::Span) {
    match front_end_error(source) {
        Some(Error::Analyzer(message, span)) => (message, span),
        Some(other) => panic!("expected an analyzer error, got {other:?}"),
        None => panic!("expected the analyzer to reject the program"),
    }
}

fn run_bytecode(source: &str) -> (Chunk, Vec<String>) {
    let tokens = Lexer::tokenize(source).expect("lex");
    let ast = parse(tokens).expect("parse");
    redblue::analyzer::analyze(&ast).expect("analyze");
    let chunk = compile_source(source).expect("compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk).expect("bytecode run");
    (chunk, vm.take_output())
}

fn run_interpreter(source: &str) -> Vec<String> {
    let tokens = Lexer::tokenize(source).expect("lex");
    let ast = parse(tokens).expect("parse");
    redblue::analyzer::analyze(&ast).expect("analyze");
    let (mut vm, result) = redblue::run_isolated(&ast);
    result.expect("interpreter run");
    vm.take_output()
}

fn bytecode_runtime_error(source: &str) -> Error {
    let tokens = Lexer::tokenize(source).expect("lex");
    let ast = parse(tokens).expect("parse");
    redblue::analyzer::analyze(&ast).expect("analyze");
    let chunk = compile_source(source).expect("compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk)
        .expect_err("the bytecode VM must fail at runtime")
}

fn interpreter_runtime_error(source: &str) -> Error {
    let tokens = Lexer::tokenize(source).expect("lex");
    let ast = parse(tokens).expect("parse");
    redblue::analyzer::analyze(&ast).expect("analyze");
    let (_, result) = redblue::run_isolated(&ast);
    result.expect_err("the interpreter must fail at runtime")
}

fn collect_block_names(block: &Block, names: &mut Vec<String>) {
    for child in &block.blocks {
        names.push(child.name.clone());
        collect_block_names(child, names);
    }
}

fn block_names(chunk: &Chunk) -> Vec<String> {
    let mut names = Vec::new();
    collect_block_names(&chunk.main, &mut names);
    names
}

#[test]
fn generic_functions_monomorphize_to_distinct_typed_blocks() {
    let source = "\
to identity<T>(x : T) : T
    give back x
end
say identity<number>(42)
say identity<text>(\"hello\")
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec!["42".to_string(), "hello".to_string()];
    assert_eq!(run_interpreter(source), expected);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, expected);
    let names = block_names(&chunk);
    assert!(
        names.iter().any(|name| name == "identity$number"),
        "numeric specialization block missing: {names:?}"
    );
    assert!(
        names.iter().any(|name| name == "identity$text"),
        "text specialization block missing: {names:?}"
    );
    assert_eq!(
        names
            .iter()
            .filter(|name| *name == "identity$number")
            .count(),
        1,
        "numeric specialization must be one distinct block entry: {names:?}"
    );
    assert_eq!(
        names.iter().filter(|name| *name == "identity$text").count(),
        1,
        "text specialization must be one distinct block entry: {names:?}"
    );
}

#[test]
fn numeric_generic_specialization_uses_numeric_fast_path() {
    let source = "\
to accumulate<T>(seed : T, turns : number) : T
    set total to seed
    repeat turns times
        set total to total + 1
    end
    give back total
end
say accumulate<number>(0, 200)
";
    let tokens = Lexer::tokenize(source).expect("lex");
    let ast = parse(tokens).expect("parse");
    redblue::analyzer::analyze(&ast).expect("analyze");
    let chunk = compile_source(source).expect("compile");
    let names = block_names(&chunk);
    assert!(
        names.iter().any(|name| name == "accumulate$number"),
        "numeric specialization block missing: {names:?}"
    );
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk).expect("bytecode run");
    assert_eq!(vm.take_output(), vec!["200".to_string()]);
    assert!(
        vm.numeric_fast_path_hits() > 0,
        "a monomorphic numeric generic specialization must use the numeric fast path: hits={} fallbacks={}",
        vm.numeric_fast_path_hits(),
        vm.numeric_fast_path_fallbacks()
    );
    assert_eq!(run_interpreter(source), vec!["200".to_string()]);
}

#[test]
fn nested_generic_instantiation_box_of_list_of_number() {
    let source = "\
object Box<T>
    has value : T
    to create(seed : T) : T
        set this.value to seed
        give back this
    end
    to can unwrap() : T
        give back this.value
    end
end
set box to Box<list of number>.create([4, 5])
say box.value[1]
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    assert_eq!(run_interpreter(source), vec!["5".to_string()]);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, vec!["5".to_string()]);
    let names = block_names(&chunk);
    assert!(
        names.iter().any(|name| name == "Box$list_of_number"),
        "nested specialization block missing: {names:?}"
    );
}

#[test]
fn generic_enums_execute_identically_on_both_engines() {
    let source = "\
enum Option<T>
    Some of T
    None
end
set some to Option<number>.Some(5)
say some.variant
say some.value
say Option<number>.None.variant
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec!["Some".to_string(), "5".to_string(), "None".to_string()];
    assert_eq!(run_interpreter(source), expected);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, expected);
    let names = block_names(&chunk);
    assert!(
        names.iter().any(|name| name == "Option$number"),
        "enum specialization block missing: {names:?}"
    );
}

#[test]
fn generic_methods_and_english_of_spelling_match_across_engines() {
    let source = "\
to identity of T(x : T) : T
    give back x
end
object Mapper
    to can keep<U>(value : U) : U
        give back identity of U(value)
    end
end
say identity of number(5)
say identity of text(\"hello\")
say Mapper.keep<number>(9)
say Mapper.keep<text>(\"ok\")
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec![
        "5".to_string(),
        "hello".to_string(),
        "9".to_string(),
        "ok".to_string(),
    ];
    assert_eq!(run_interpreter(source), expected);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, expected);
    let names = block_names(&chunk);
    for expected_block in [
        "identity$number",
        "identity$text",
        "keep$number",
        "keep$text",
    ] {
        assert!(
            names.iter().any(|name| name == expected_block),
            "specialized block {expected_block} missing: {names:?}"
        );
    }
}

#[test]
fn edge_generic_instantiations_handle_empty_unicode_and_boundaries() {
    let source = "\
to identity<T>(x : T) : T
    give back x
end
say identity<text>(\"\")
say identity<text>(\"héllo 😀\")
say identity<number>(0)
say length(identity<list of number>([]))
say length(identity<list of number>([42]))
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec![
        String::new(),
        "héllo 😀".to_string(),
        "0".to_string(),
        "0".to_string(),
        "1".to_string(),
    ];
    assert_eq!(run_interpreter(source), expected);
    assert_eq!(run_bytecode(source).1, expected);
}

#[test]
fn dynamic_unannotated_generic_calls_preserve_parity() {
    let source = "\
to identity<T>(x)
    give back x
end
object Box<T>
    has value default nothing
end
enum Option<T>
    Some of T
    None
end
say identity(5)
say identity(\"x\")
say Box.value is nothing
say Option.None.variant
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec![
        "5".to_string(),
        "x".to_string(),
        "yes".to_string(),
        "None".to_string(),
    ];
    assert_eq!(run_interpreter(source), expected);
    assert_eq!(run_bytecode(source).1, expected);
}

#[test]
fn analyzer_rejects_wrong_type_arity_naming_parameter() {
    let source = "\
to identity<T>(x : T) : T
    give back x
end
say identity<number and text>(5)
";
    let (message, span) = analyzer_failure(source);
    assert!(message.contains("'T'"), "message must name 'T': {message}");
    assert!(
        message.contains("1 type parameter"),
        "message must report the declared count: {message}"
    );
    assert!(
        message.contains("2 type argument"),
        "message must report the given count: {message}"
    );
    assert!(span.is_known(), "diagnostic must carry a source span");
    assert_eq!(span.line, 4, "span should point at the call line: {span}");
}

#[test]
fn analyzer_rejects_mismatched_concrete_argument_naming_parameter() {
    let function_source = "\
to identity<T>(x : T) : T
    give back x
end
say identity<number>(\"hi\")
";
    let (message, span) = analyzer_failure(function_source);
    assert!(message.contains("'T'"), "message must name 'T': {message}");
    assert!(message.contains("number"), "message: {message}");
    assert!(message.contains("text"), "message: {message}");
    assert!(span.is_known(), "diagnostic must carry a source span");

    let object_source = "\
object Box<T>
    has value : T
    to create(seed : T) : T
        set this.value to seed
        give back this
    end
end
set box to Box<number>.create(\"hi\")
";
    let (message, span) = analyzer_failure(object_source);
    assert!(message.contains("'T'"), "message must name 'T': {message}");
    assert!(message.contains("number"), "message: {message}");
    assert!(message.contains("text"), "message: {message}");
    assert!(span.is_known(), "diagnostic must carry a source span");

    let enum_source = "\
enum Option<T>
    Some of T
    None
end
set some to Option<number>.Some(\"hi\")
";
    let (message, span) = analyzer_failure(enum_source);
    assert!(message.contains("'T'"), "message must name 'T': {message}");
    assert!(message.contains("number"), "message: {message}");
    assert!(message.contains("text"), "message: {message}");
    assert!(span.is_known(), "diagnostic must carry a source span");
}

#[test]
fn edge_generic_type_application_arity_and_nested_mismatch_are_rejected() {
    let nested_source = "\
object Box<T>
    has value : T
    to create(seed : T) : T
        set this.value to seed
        give back this
    end
end
set box to Box<list of number>.create([\"text\"])
";
    let (message, span) = analyzer_failure(nested_source);
    assert!(message.contains("'T'"), "message must name 'T': {message}");
    assert!(
        message.contains("list of number"),
        "message should mention the substituted list type: {message}"
    );
    assert!(span.is_known(), "diagnostic must carry a source span");

    let arity_source = "\
object Box<T>
    has value : T
end
set box to Box<number and text>.create
";
    let (message, span) = analyzer_failure(arity_source);
    assert!(message.contains("'T'"), "message must name 'T': {message}");
    assert!(
        message.contains("2 type argument"),
        "message must report the given count: {message}"
    );
    assert!(span.is_known(), "diagnostic must carry a source span");
}

#[test]
fn generic_multi_parameter_objects_and_english_of_spelling() {
    let source = "\
object Pair of A and B
    has first : A
    has second : B
    to create(left : A, right : B)
        set this.first to left
        set this.second to right
        give back this
    end
end
enum Maybe of T
    Some of T
    None
end
set pair to Pair of number and text.create(7, \"seven\")
say pair.first
say pair.second
say Maybe of number.Some(3).variant
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec!["7".to_string(), "seven".to_string(), "Some".to_string()];
    assert_eq!(run_interpreter(source), expected);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, expected);
    let names = block_names(&chunk);
    assert!(
        names.iter().any(|name| name == "Pair$number$text"),
        "multi-parameter specialization missing: {names:?}"
    );
    assert!(
        names.iter().any(|name| name == "Maybe$number"),
        "english-spelled enum specialization missing: {names:?}"
    );
}

#[test]
fn analyzer_rejects_generic_method_arity_and_mismatch() {
    let arity_source = "\
object Mapper
    to can keep<U>(value : U) : U
        give back value
    end
end
say Mapper.keep<number and text>(5)
";
    let (message, span) = analyzer_failure(arity_source);
    assert!(message.contains("'U'"), "message must name 'U': {message}");
    assert!(
        message.contains("1 type parameter"),
        "message must report the declared count: {message}"
    );
    assert!(
        message.contains("2 type argument"),
        "message must report the given count: {message}"
    );
    assert!(span.is_known(), "diagnostic must carry a source span");

    let mismatch_source = "\
object Mapper
    to can keep<U>(value : U) : U
        give back value
    end
end
say Mapper.keep<number>(\"hi\")
";
    let (message, span) = analyzer_failure(mismatch_source);
    assert!(message.contains("'U'"), "message must name 'U': {message}");
    assert!(message.contains("number"), "message: {message}");
    assert!(message.contains("text"), "message: {message}");
    assert!(span.is_known(), "diagnostic must carry a source span");

    let non_generic_source = "\
to plain(x) : number
    give back x
end
say plain<number>(1)
";
    let (message, span) = analyzer_failure(non_generic_source);
    assert!(
        message.contains("not a generic function"),
        "non-generic declaration must refuse explicit type arguments: {message}"
    );
    assert!(span.is_known(), "diagnostic must carry a source span");
}

#[test]
fn edge_explicit_method_type_args_on_unresolved_receiver_are_rejected() {
    for call in [
        "say b.convert<number, text>(\"ok\")",
        "say b.convert<text>(\"ok\")",
    ] {
        let source = format!(
            "\
object Box<T>
    has value : T
    to can convert<U>(other : U) : U
        give back other
    end
end
set b to Box<number>.create(1)
{call}
"
        );
        let (message, span) = analyzer_failure(&source);
        assert!(
            message.contains("explicit type arguments"),
            "diagnostic must explain that explicit method type arguments need a static receiver: {message}"
        );
        assert!(
            message.contains("convert"),
            "diagnostic must name the method: {message}"
        );
        assert!(
            message.contains("declaring type"),
            "diagnostic must name the actual restriction instead of claiming the type is unknown: {message}"
        );
        assert!(span.is_known(), "diagnostic must carry a source span");
        assert_eq!(span.line, 8, "span should point at the call line: {span}");
    }
}

#[test]
fn edge_generic_value_argument_arity_is_checked_on_every_path() {
    let cases: [(&str, &str, usize, usize); 12] = [
        (
            "to identity<T>(x : T) : T\n    give back x\nend\nsay identity<number>()\n",
            "identity",
            1,
            0,
        ),
        (
            "to identity<T>(x : T) : T\n    give back x\nend\nsay identity<number>(1, 2)\n",
            "identity",
            1,
            2,
        ),
        (
            "object Mapper\n    to can keep<U>(value : U) : U\n        give back value\n    end\nend\nsay Mapper.keep<number>()\n",
            "keep",
            1,
            0,
        ),
        (
            "object Mapper\n    to can keep<U>(value : U) : U\n        give back value\n    end\nend\nsay Mapper.keep<number>(1, 2)\n",
            "keep",
            1,
            2,
        ),
        (
            "object Box<T>\n    has value : T\n    to can create(seed : T) : T\n        set this.value to seed\n        give back this\n    end\nend\nset box to Box<number>.create()\n",
            "create",
            1,
            0,
        ),
        (
            "object Box<T>\n    has value : T\n    to can create(seed : T) : T\n        set this.value to seed\n        give back this\n    end\nend\nset box to Box<number>.create(1, 2)\n",
            "create",
            1,
            2,
        ),
        (
            "enum Option<T>\n    Some of T\n    None\nend\nset some to Option<number>.Some()\n",
            "Some",
            1,
            0,
        ),
        (
            "enum Option<T>\n    Some of T\n    None\nend\nset some to Option<number>.Some(1, 2)\n",
            "Some",
            1,
            2,
        ),
        (
            "to identity<T>(x : T) : T\n    give back x\nend\nsay identity()\n",
            "identity",
            1,
            0,
        ),
        (
            "to identity<T>(x : T) : T\n    give back x\nend\nsay identity(1, 2)\n",
            "identity",
            1,
            2,
        ),
        (
            "object Mapper\n    to can keep<U>(value : U) : U\n        give back value\n    end\nend\nsay Mapper.keep()\n",
            "keep",
            1,
            0,
        ),
        (
            "object Mapper\n    to can keep<U>(value : U) : U\n        give back value\n    end\nend\nsay Mapper.keep(1, 2)\n",
            "keep",
            1,
            2,
        ),
    ];
    for (source, name, declared, given) in cases {
        let (message, span) = analyzer_failure(source);
        assert!(
            message.contains(name),
            "arity diagnostic must name the declaration '{name}': {message}"
        );
        assert!(
            message.contains(&format!("expects {declared} argument(s)")),
            "arity diagnostic must report the declared count {declared}: {message}"
        );
        assert!(
            message.contains(&format!("{given} argument(s) were given")),
            "arity diagnostic must report the given count {given}: {message}"
        );
        assert!(span.is_known(), "diagnostic must carry a source span");
    }
}

#[test]
fn edge_enum_payload_mismatch_uses_call_span_and_enum_arity_names_enum() {
    let payload_source = "\
enum Option<T>
    Some of T
    None
end
set some to Option<number>.Some(\"hi\")
";
    let (message, span) = analyzer_failure(payload_source);
    assert!(message.contains("'T'"), "message must name 'T': {message}");
    assert!(message.contains("number"), "message: {message}");
    assert!(message.contains("text"), "message: {message}");
    assert_eq!(
        span.line, 5,
        "an enum payload mismatch must point at the call line, not the enum declaration: {span}"
    );
    assert!(
        message.contains("declared at line 1"),
        "the parameter declaration belongs in a secondary note: {message}"
    );

    let arity_source = "\
enum Option<T>
    Some of T
    None
end
set some to Option<number and text>.Some(1)
";
    let (message, span) = analyzer_failure(arity_source);
    assert!(
        message.contains("Generic enum 'Option'"),
        "a generic enum arity error must name an enum: {message}"
    );
    assert!(
        !message.contains("Generic object"),
        "a generic enum must not be reported as an object: {message}"
    );
    assert!(message.contains("'T'"), "message must name 'T': {message}");
    assert!(span.is_known(), "diagnostic must carry a source span");
}

#[test]
fn edge_malformed_generic_declarations_are_rejected() {
    let cases = [
        (
            "to identity<T, T>(x : T) : T\n    give back x\nend\n",
            "Duplicate type parameter 'T'",
        ),
        (
            "to identity of T and T(x : T) : T\n    give back x\nend\n",
            "Duplicate type parameter 'T'",
        ),
        (
            "to identity<>(x : number) : number\n    give back x\nend\n",
            "Expected type parameter name",
        ),
    ];
    for (source, expected) in cases {
        match front_end_error(source) {
            Some(Error::Parser(message, span)) => {
                assert!(
                    message.contains(expected),
                    "expected {expected:?}, got {message:?}"
                );
                assert!(span.is_known(), "parser diagnostic must be spanned: {span}");
            }
            other => panic!("expected a parser error for {source:?}, got {other:?}"),
        }
    }
}

#[test]
fn edge_nested_generic_calls_and_recursion_preserve_parity() {
    let source = "\
to inner<T>(x : T) : T
    give back x
end
to outer<T>(x : T) : T
    give back inner<T>(x)
end
to countdown<T>(n : number, item : T) : T
    if n is 0 then
        give back item
    end
    give back countdown<T>(n - 1, item)
end
say outer<number>(8)
say countdown<number>(3, 7)
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec!["8".to_string(), "7".to_string()];
    assert_eq!(run_interpreter(source), expected);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, expected);
    let names = block_names(&chunk);
    for expected_block in ["inner$number", "outer$number", "countdown$number"] {
        assert!(
            names.iter().any(|name| name == expected_block),
            "specialized block {expected_block} missing: {names:?}"
        );
    }
}

#[test]
fn generic_object_and_method_specializations_run_on_both_engines() {
    let source = "\
object Box<T>
    has value : T
    to create(seed : T) : T
        set this.value to seed
        give back this
    end
    to can convert<U>(other : U) : U
        give back other
    end
end
set box to Box<number>.create(4)
say box.value
say Box<number>.convert<text>(\"ok\")
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec!["4".to_string(), "ok".to_string()];
    assert_eq!(run_interpreter(source), expected);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, expected);
    let names = block_names(&chunk);
    assert!(
        names.iter().any(|name| name == "Box$number"),
        "object specialization block missing: {names:?}"
    );
    assert!(
        names.iter().any(|name| name == "convert$text"),
        "generic method specialization block missing: {names:?}"
    );
}

#[test]
fn edge_generic_method_specializations_stay_on_declaring_object() {
    let source = "\
object First
    to can convert<U>(value : U) : U
        give back value
    end
end
object Second
    to can convert<U>(value : U) : U
        give back value
    end
end
say First.convert<text>(\"ok\")
say Second.convert(\"dynamic\")
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec!["ok".to_string(), "dynamic".to_string()];
    assert_eq!(run_interpreter(source), expected);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, expected);
    let names = block_names(&chunk);
    assert_eq!(
        names.iter().filter(|name| *name == "convert$text").count(),
        1,
        "only the declaring object may emit the specialization block: {names:?}"
    );
}

#[test]
fn edge_inherited_generic_method_across_extends_preserves_parity() {
    let source = "\
object Parent
    to can convert<U>(value : U) : U
        give back value
    end
end
object Child extends Parent
    to can label() : text
        give back \"child\"
    end
end
say Child.label()
say Child.convert<number>(1)
say Child.convert<text>(\"ok\")
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec!["child".to_string(), "1".to_string(), "ok".to_string()];
    assert_eq!(run_interpreter(source), expected);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, expected);
    let names = block_names(&chunk);
    for expected_block in ["convert$number", "convert$text"] {
        assert!(
            names.iter().any(|name| name == expected_block),
            "inherited method specialization {expected_block} missing: {names:?}"
        );
        assert_eq!(
            names.iter().filter(|name| *name == expected_block).count(),
            1,
            "inherited specialization must be emitted once on the declaring object: {names:?}"
        );
    }
}

#[test]
fn edge_generic_declaration_inside_when_branches_preserves_parity() {
    let source = "\
set mode to \"first\"
when mode matches \"first\" then
    to identity<T>(x : T) : T
        give back x
    end
    say identity<number>(5)
matches \"second\" then
    say \"second\"
end
set mode2 to \"other\"
when mode2 matches \"known\" then
    say \"known\"
otherwise
    to describe<T>(x : T) : T
        give back x
    end
    say describe<text>(\"fallback\")
end
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec!["5".to_string(), "fallback".to_string()];
    assert_eq!(run_interpreter(source), expected);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, expected);
    let names = block_names(&chunk);
    for expected_block in ["identity$number", "describe$text"] {
        assert!(
            names.iter().any(|name| name == expected_block),
            "when-branch specialization {expected_block} missing: {names:?}"
        );
    }
}

#[test]
fn edge_generic_numeric_boundaries_preserve_parity() {
    let source = "\
to identity<T>(x : T) : T
    give back x
end
say identity<number>(-0.0)
say identity<number>(0.1)
say identity<number>(9007199254740992)
say identity<number>(1e308)
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let interpreter = run_interpreter(source);
    let (_, bytecode) = run_bytecode(source);
    assert_eq!(bytecode, interpreter);
    assert_eq!(interpreter.len(), 4, "one output line per boundary value");
    assert_eq!(
        interpreter[1], "0.1",
        "fractional precision must round-trip"
    );
    assert!(
        interpreter[3].parse::<f64>().ok() == Some(1e308),
        "large finite exponent must round-trip, got {}",
        interpreter[3]
    );
}

#[test]
fn edge_generic_runtime_failures_match_across_engines() {
    let bounds_source = "\
object Box<T>
    has value : T
    to create(seed : T) : T
        set this.value to seed
        give back this
    end
end
set box to Box<list of number>.create([1, 2])
say box.value[9]
";
    let bytecode = bytecode_runtime_error(bounds_source);
    let interpreter = interpreter_runtime_error(bounds_source);
    assert!(matches!(bytecode, Error::Runtime(_, _)), "{bytecode:?}");
    assert!(
        matches!(interpreter, Error::Runtime(_, _)),
        "{interpreter:?}"
    );
    assert!(
        bytecode.message().contains("out of bounds"),
        "bytecode failure should name the bound: {bytecode}"
    );
    assert_eq!(
        bytecode.message(),
        interpreter.message(),
        "both engines must report the same index failure"
    );

    let missing_probe = "\
enum Option<T>
    Some of T
    None
end
say Option<number>.Missing is nothing
";
    assert_eq!(run_interpreter(missing_probe), vec!["yes".to_string()]);
    assert_eq!(run_bytecode(missing_probe).1, vec!["yes".to_string()]);

    let missing_source = "\
enum Option<T>
    Some of T
    None
end
say Option<number>.Missing.variant
";
    let bytecode = bytecode_runtime_error(missing_source);
    let interpreter = interpreter_runtime_error(missing_source);
    assert!(matches!(bytecode, Error::Runtime(_, _)), "{bytecode:?}");
    assert!(
        matches!(interpreter, Error::Runtime(_, _)),
        "{interpreter:?}"
    );
    assert_eq!(
        bytecode.message(),
        interpreter.message(),
        "both engines must report the same missing-property chain failure"
    );
    assert!(
        bytecode.message().contains("non-object"),
        "missing field yields nothing, and reading a property of nothing must say so: {bytecode}"
    );
}

#[test]
fn edge_recursive_growing_generic_monomorphization_is_bounded() {
    let source = "\
to expand<T>(x : T) : T
    give back expand<list of T>(x)
end
say expand<number>(1)
";
    assert!(
        front_end_error(source).is_none(),
        "the analyzer admits the recursive generic body: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let error = compile_source(source)
        .expect_err("growing recursive monomorphization must be refused, not loop forever");
    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "a compile-time budget failure must be a spanned compiler/analyzer error: {error:?}"
    );
    assert!(
        error
            .message()
            .contains("generic monomorphization exceeded"),
        "failure should explain the specialization budget: {error}"
    );
    assert!(
        error.message().contains("recursive generic"),
        "failure should name the recursive cause: {error}"
    );
    assert!(
        error.span().is_some_and(redblue::Span::is_known),
        "failure must carry a source span: {error}"
    );
}

#[test]
fn edge_monomorphization_budget_points_at_instantiation_not_first_declaration() {
    let source = "\
to identity<T>(x : T) : T
    give back x
end
to expand<T>(x : T) : T
    give back expand<list of T>(x)
end
say expand<number>(1)
";
    assert!(
        front_end_error(source).is_none(),
        "the analyzer admits the recursive generic body: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let error = compile_source(source)
        .expect_err("growing recursive monomorphization must be refused, not loop forever");
    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "a compile-time budget failure must not be reported as a parse error: {error:?}"
    );
    let span = error
        .span()
        .expect("budget failure must carry a known source span");
    assert_eq!(
        span.line, 5,
        "budget span must point at the recursive instantiation that crossed it, not the unrelated first declaration: {span}"
    );
}

#[test]
fn generic_async_function_specialization_runs_on_both_engines() {
    let source = "\
async to relay<T>(x : T) : T
    give back x
end
set task to relay<number>(12)
say await task
set task2 to relay<text>(\"done\")
say await task2
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec!["12".to_string(), "done".to_string()];
    assert_eq!(run_interpreter(source), expected);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, expected);
    let names = block_names(&chunk);
    for expected_block in ["relay$number", "relay$text"] {
        assert!(
            names.iter().any(|name| name == expected_block),
            "specialized async block {expected_block} missing: {names:?}"
        );
    }
}

#[test]
fn generic_spawned_function_specializes_on_both_engines() {
    let source = "\
async to relay<T>(x : T) : T
    give back x
end
set first to spawn relay<number>(12)
say await first
set second to spawn relay<text>(\"spawned\")
say await second
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec!["12".to_string(), "spawned".to_string()];
    assert_eq!(run_interpreter(source), expected);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, expected);
    let names = block_names(&chunk);
    for expected_block in ["relay$number", "relay$text"] {
        assert!(
            names.iter().any(|name| name == expected_block),
            "spawned specialization block {expected_block} missing: {names:?}"
        );
    }
}

#[test]
fn edge_type_vocabulary_variables_stay_comparisons_before_generic_suffix() {
    let source = "\
set a to 1
set number to 5
set d to 0
set first to a < number > (d)
set backend to 2
set text to 4
set e to 1
set second to backend < text > (e)
";
    assert!(
        front_end_error(source).is_none(),
        "type vocabulary words must stay ordinary variables in comparison chains: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
}

#[test]
fn edge_multiple_enums_keep_their_own_bindings() {
    let source = "\
enum First
    One
    Two
end
enum Second
    Three
end
say First.One.variant
say Second.Three.variant
";
    assert!(
        front_end_error(source).is_none(),
        "two enums in one program must analyze: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec!["One".to_string(), "Three".to_string()];
    assert_eq!(run_interpreter(source), expected);
    assert_eq!(run_bytecode(source).1, expected);
}

#[test]
fn edge_colliding_generic_type_arguments_get_distinct_specializations() {
    let source = "\
object a<T>
    has value default nothing
end
object list_of_a<T>
    has value default nothing
end
object Box<T>
    has value default nothing
    to create(seed)
        set this.value to seed
        give back this
    end
end
set nested to Box<list of a<number>>.create(7)
set flat to Box<list_of_a<number>>.create(9)
say nested.value
say flat.value
";
    assert!(
        front_end_error(source).is_none(),
        "front end rejected: {:?}",
        front_end_error(source).map(|error| error.to_string())
    );
    let expected = vec!["7".to_string(), "9".to_string()];
    assert_eq!(run_interpreter(source), expected);
    let (chunk, output) = run_bytecode(source);
    assert_eq!(output, expected);
    let names = block_names(&chunk);
    let box_blocks: Vec<String> = names
        .iter()
        .filter(|name| name.starts_with("Box$"))
        .cloned()
        .collect();
    assert_eq!(
        box_blocks.len(),
        2,
        "distinct type arguments must emit two Box specializations: {names:?}"
    );
    assert_ne!(
        box_blocks[0], box_blocks[1],
        "colliding type arguments must not share one mangled block name: {box_blocks:?}"
    );
}
