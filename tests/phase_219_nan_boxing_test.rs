//! Phase 219 — allocation-free inline NaN-boxed scalars.
//!
//! A scalar `Value` (number, yes/no, nothing) must live entirely inside the
//! eight-byte word, so constructing one must not touch the heap. NaN payloads
//! are canonicalized into the reserved quiet-NaN space, while `-0.0`, the
//! infinities and exact 53-bit integers must round-trip bit for bit.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::mem::size_of;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use redblue::{Error, Span, Value, ValueKind};

static SERIAL: Mutex<()> = Mutex::new(());
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static TRACK_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
}

struct CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if TRACK_THIS_THREAD.try_with(Cell::get).unwrap_or(false) {
            ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Runs `source` on the tree-walker and the bytecode VM, asserting that both
/// answer or fail identically, and returns the shared answer.
fn both_engines(source: &str) -> Result<Value, Error> {
    let root = Path::new(".");
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");

    let (mut walker, walked) = redblue::run_isolated_in(&ast, root);
    let _ = walker.take_output();

    let chunk = redblue::bytecode::compile_program(&ast).expect("source should compile");
    let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(root);
    vm.set_echo(false);
    let compiled = vm.run(&chunk);
    let _ = vm.take_output();

    match (&walked, &compiled) {
        (Ok(left), Ok(right)) => {
            if !(left == right) {
                panic!("the two engines disagreed on `{source}`: {left:?} vs {right:?}");
            }
        }
        (Err(left), Err(right)) => assert_eq!(
            left.to_string(),
            right.to_string(),
            "the two engines refused `{source}` differently"
        ),
        _ => {
            panic!("the engines disagreed on `{source}`: walker {walked:?}, bytecode {compiled:?}")
        }
    }
    walked
}

fn number_bits(value: &Value) -> u64 {
    match value.kind() {
        ValueKind::Number(number) => number.to_bits(),
        other => panic!("expected a number, got {other:?}"),
    }
}

#[test]
fn edge_scalar_construction_is_allocation_free() {
    let _guard = SERIAL.lock().expect("allocation tests share one counter");
    TRACK_THIS_THREAD.with(|flag| flag.set(true));
    let before = ALLOCATIONS.load(Ordering::SeqCst);
    let number = Value::Number(42.0);
    let nan = Value::Number(f64::NAN);
    let negative_zero = Value::Number(-0.0);
    let infinity = Value::Number(f64::INFINITY);
    let big = Value::Number((1u64 << 53) as f64);
    let flag = Value::YesNo(true);
    let no = Value::YesNo(false);
    let nothing = Value::Nothing();
    let from_number = Value::from_kind(ValueKind::Number(7.5));
    let from_flag = Value::from_kind(ValueKind::YesNo(false));
    let from_nothing = Value::from_kind(ValueKind::Nothing);
    let after = ALLOCATIONS.load(Ordering::SeqCst);
    TRACK_THIS_THREAD.with(|flag| flag.set(false));

    assert_eq!(
        after, before,
        "constructing Number, YesNo and Nothing must not allocate"
    );
    assert_eq!(size_of::<Value>(), 8);
    assert!(matches!(number.kind(), ValueKind::Number(_)));
    assert!(matches!(flag.kind(), ValueKind::YesNo(true)));
    assert!(matches!(no.kind(), ValueKind::YesNo(false)));
    assert!(matches!(nothing.kind(), ValueKind::Nothing));
    assert!(matches!(from_number.kind(), ValueKind::Number(_)));
    assert!(matches!(from_flag.kind(), ValueKind::YesNo(false)));
    assert!(matches!(from_nothing.kind(), ValueKind::Nothing));
    assert!(matches!(nan.kind(), ValueKind::Number(_)));
    assert_eq!(number_bits(&negative_zero), (-0.0_f64).to_bits());
    assert_eq!(number_bits(&infinity), f64::INFINITY.to_bits());
    assert_eq!(number_bits(&big), ((1u64 << 53) as f64).to_bits());
}

/// Reading a heap-backed text's type name or truthiness must borrow the
/// stored variant rather than cloning its bytes into an owned `ValueKind`
/// snapshot. A long text (past the 24-byte inline capacity) previously
/// allocated a copy of the whole string on every `type_of`/`if <text>`.
#[test]
fn edge_heap_text_introspection_is_allocation_free() {
    let _guard = SERIAL.lock().expect("allocation tests share one counter");
    let long = Value::Text("a".repeat(4096));
    let empty = Value::Text(String::new());
    assert!(long.heap_identity().is_some(), "a long text is heap-backed");
    TRACK_THIS_THREAD.with(|flag| flag.set(true));
    let before = ALLOCATIONS.load(Ordering::SeqCst);
    let long_name = long.type_name();
    let long_truthy = long.is_truthy();
    let empty_name = empty.type_name();
    let empty_truthy = empty.is_truthy();
    let after = ALLOCATIONS.load(Ordering::SeqCst);
    TRACK_THIS_THREAD.with(|flag| flag.set(false));

    assert_eq!(long_name, "text");
    assert!(long_truthy);
    assert_eq!(empty_name, "text");
    assert!(!empty_truthy);
    assert_eq!(
        after, before,
        "type_name and is_truthy must borrow heap text without cloning its payload"
    );
}

#[test]
fn edge_nan_is_canonicalized_and_never_equal_to_itself() {
    let quiet = f64::from_bits(0x7FF8_0000_0000_0000);
    let payload = f64::from_bits(0x7FF8_0000_0000_1234);
    let signalling = f64::from_bits(0x7FF0_0000_0000_0001);
    let negative = f64::from_bits(0xFFF8_0000_0000_4321);

    let canonical = Value::Number(quiet);
    let canonical_bits = number_bits(&canonical);
    for nan in [f64::NAN, quiet, payload, signalling, negative] {
        let value = Value::Number(nan);
        assert_eq!(
            number_bits(&value),
            canonical_bits,
            "every NaN payload must canonicalize into the reserved space"
        );
        assert!(
            matches!(value.kind(), ValueKind::Number(number) if number.is_nan()),
            "a canonical NaN must still read back as a number NaN"
        );
        assert_ne!(value, Value::Number(f64::NAN), "NaN must not equal itself");
        assert_ne!(value, value.clone(), "cloning must not make NaN equal");
    }
    assert_eq!(
        canonical_bits,
        f64::from_bits(0x7FF8_0000_0000_0000).to_bits(),
        "canonical bits must stay in the quiet-NaN range outside the inline tags"
    );
    assert_ne!(canonical, Value::Number(0.0));
    assert_ne!(Value::Nothing(), canonical);
    assert_ne!(Value::YesNo(false), canonical);
}

#[test]
fn edge_negative_zero_and_infinities_keep_exact_bits() {
    for number in [
        -0.0,
        0.0,
        f64::MIN_POSITIVE,
        f64::from_bits(1),
        f64::MAX,
        f64::MIN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        let value = Value::Number(number);
        assert_eq!(
            number_bits(&value),
            number.to_bits(),
            "{number} must round-trip bit for bit through the inline word"
        );
    }
    assert_eq!(
        Value::Number(0.0),
        Value::Number(-0.0),
        "zero and negative zero compare equal as numbers"
    );
    assert_ne!(
        number_bits(&Value::Number(0.0)),
        number_bits(&Value::Number(-0.0)),
        "negative zero must keep its sign bit"
    );
    assert_eq!(Value::Number(f64::INFINITY), Value::Number(f64::INFINITY));
    assert_eq!(
        Value::Number(f64::NEG_INFINITY),
        Value::Number(f64::NEG_INFINITY)
    );
    assert_ne!(
        Value::Number(f64::INFINITY),
        Value::Number(f64::NEG_INFINITY)
    );
    assert_ne!(Value::Number(-0.0), Value::Nothing());
    assert_ne!(Value::Number(0.0), Value::YesNo(false));
}

#[test]
fn edge_53_bit_integers_and_boundaries_are_exact() {
    let exact = (1u64 << 53) as f64;
    let just_below = (1u64 << 53) as f64 - 1.0;
    assert_eq!(number_bits(&Value::Number(exact)), exact.to_bits());
    assert_eq!(
        number_bits(&Value::Number(just_below)),
        just_below.to_bits()
    );
    assert_ne!(Value::Number(exact), Value::Number(exact + 2.0));
    assert_eq!(
        Value::Number(exact),
        Value::Number(exact + 1.0),
        "adding one past 2^53 rounds back to the same representable integer"
    );
    for boundary in [
        -2147483648.0_f64,
        2147483647.0_f64,
        9007199254740991.0_f64,
        i64::MAX as f64,
        i64::MIN as f64,
    ] {
        assert_eq!(
            number_bits(&Value::Number(boundary)),
            boundary.to_bits(),
            "{boundary} must keep its exact double bits"
        );
    }
    let result = both_engines(
        "set big to 9007199254740992\nset next to big + 1\n[big == next, big == big + 2]",
    )
    .expect("exact integer arithmetic should run on both engines");
    assert_eq!(
        result,
        Value::list(vec![Value::YesNo(true), Value::YesNo(false)]),
        "both engines must agree that only +2 is distinct past 2^53"
    );
}

#[test]
fn edge_scalar_semantics_agree_on_both_engines() {
    let negative_zero = both_engines("-0.0").expect("-0.0 should evaluate on both engines");
    assert_eq!(
        number_bits(&negative_zero),
        (-0.0_f64).to_bits(),
        "both engines must preserve the negative-zero sign bit"
    );

    let comparison = both_engines("0.0 == -0.0").expect("zero comparison should run");
    assert_eq!(
        comparison,
        Value::YesNo(true),
        "zero and negative zero must compare equal on both engines"
    );

    let precision = both_engines("set x to 1\nset y to x / 3\nset z to y * 3\n[z, y]")
        .expect("floating-point arithmetic should run on both engines");
    assert_eq!(
        precision,
        Value::list(vec![Value::Number(1.0), Value::Number(1.0_f64 / 3.0),]),
        "both engines must produce identical IEEE-754 rounding"
    );

    let error =
        both_engines("1 / 0").expect_err("division by zero must be refused on both engines");
    assert!(
        error.to_string().contains("Division by zero"),
        "the non-finite result must be refused cleanly, got: {error}"
    );
}

#[test]
fn failure_guarded_number_refuses_non_finite() {
    let span = Span::new(1, 1);
    for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let result = Value::number(number, span);
        assert!(
            result.is_err(),
            "Value::number must refuse non-finite {number}"
        );
    }
    assert!(
        Value::number(-0.0, span).is_ok(),
        "negative zero is finite and must stay allowed"
    );
    assert!(
        Value::number((1u64 << 53) as f64, span).is_ok(),
        "the 53-bit exact integer boundary must stay allowed"
    );
}

/// Every inline scalar is a present second argument, so `create_exclusive`
/// must refuse it rather than mistaking the `kind_ref() == None` inline word
/// for an omitted argument and silently creating an empty file.
#[test]
fn edge_create_exclusive_rejects_inline_scalar_content_on_both_engines() {
    let path = "target/tmp/phase219/create_exclusive_inline_scalar.lock";
    let _ = std::fs::remove_file(path);
    std::fs::create_dir_all(Path::new(path).parent().expect("scratch parent"))
        .expect("scratch directory");

    for literal in ["5", "yes", "nothing"] {
        let source = format!(r#"say files.create_exclusive("{path}", {literal})"#);
        let error = both_engines(&source)
            .expect_err("inline scalar content must be refused on both engines");
        assert!(
            error.to_string().contains("content must be text"),
            "{literal}: {error}"
        );
        assert!(
            !Path::new(path).exists(),
            "{literal}: refused creation must not leave a file behind"
        );
    }
}

/// A refusal is a clean `Runtime` error, not a silent `no`, and the file is
/// never created.
#[test]
fn failure_create_exclusive_refuses_numeric_content_without_creating_file() {
    let path = "target/tmp/phase219/create_exclusive_refusal.lock";
    let _ = std::fs::remove_file(path);
    std::fs::create_dir_all(Path::new(path).parent().expect("scratch parent"))
        .expect("scratch directory");

    let error = both_engines(&format!(r#"say files.create_exclusive("{path}", 5)"#))
        .expect_err("numeric content must fail");
    assert!(matches!(error, Error::Runtime(..)), "{error:?}");
    assert!(
        error.to_string().contains("content must be text"),
        "{error}"
    );
    assert!(
        !Path::new(path).exists(),
        "a refused create_exclusive must not touch the filesystem"
    );
}

/// Missing content and text content still create on both engines.
#[test]
fn edge_create_exclusive_accepts_missing_and_text_content_on_both_engines() {
    let dir = "target/tmp/phase219";
    std::fs::create_dir_all(dir).expect("scratch directory");
    for (name, argument) in [
        ("missing.lock", ""),
        ("empty.lock", r#", """#),
        ("owner.lock", r#", "owner""#),
    ] {
        let path = format!("{dir}/{name}");
        let _ = std::fs::remove_file(&path);
        let source = format!(
            "if files.exists(\"{path}\") then\n    files.delete(\"{path}\")\nend\nfiles.create_exclusive(\"{path}\"{argument})"
        );
        let result = both_engines(&source).expect("missing or text content is valid");
        assert_eq!(
            result,
            Value::YesNo(true),
            "{name}: both engines must report creation"
        );
        let _ = std::fs::remove_file(&path);
    }
}

/// A scalar only stays inline while `kind_mut` keeps it inline. The guard must
/// write a scalar scratch variant back into the same word without allocating a
/// `CycleCell`, and failed `append`/`set_field` attempts must not promote the
/// receiver into a heap node either. A scalar actually changed to a heap kind
/// still becomes a normal heap-backed value on guard drop.
#[test]
fn edge_kind_mut_and_append_keep_inline_scalars_inline() {
    let _guard = SERIAL.lock().expect("allocation tests share one counter");
    let mut number = Value::Number(1.5);
    let mut flag = Value::YesNo(true);
    let mut nothing = Value::Nothing();
    assert_eq!(number.heap_identity(), None);
    assert_eq!(flag.heap_identity(), None);
    assert_eq!(nothing.heap_identity(), None);

    TRACK_THIS_THREAD.with(|flag| flag.set(true));
    let before = ALLOCATIONS.load(Ordering::SeqCst);
    match &mut *number.kind_mut() {
        ValueKind::Number(value) => *value += 1.0,
        other => panic!("expected a number, got {other:?}"),
    }
    match &mut *flag.kind_mut() {
        ValueKind::YesNo(value) => *value = false,
        other => panic!("expected a yes/no, got {other:?}"),
    }
    {
        let kind = nothing.kind_mut();
        assert!(matches!(&*kind, ValueKind::Nothing));
    }
    assert!(
        !number.append(Value::Number(9.0)),
        "append on a non-list scalar must report refusal"
    );
    assert!(
        !flag.set_field("field", Value::Number(9.0)),
        "set_field on a scalar must report refusal"
    );
    let after = ALLOCATIONS.load(Ordering::SeqCst);
    TRACK_THIS_THREAD.with(|flag| flag.set(false));

    assert_eq!(
        after, before,
        "inline scalar kind_mut and refused writes must not allocate a heap node"
    );
    assert_eq!(number.heap_identity(), None);
    assert_eq!(flag.heap_identity(), None);
    assert_eq!(nothing.heap_identity(), None);
    assert_eq!(number, Value::Number(2.5));
    assert_eq!(flag, Value::YesNo(false));
    assert_eq!(nothing, Value::Nothing());

    let mut promoted = Value::Number(1.0);
    {
        let mut write = promoted.kind_mut();
        *write = ValueKind::Text("promoted".to_string().into());
    }
    assert!(
        promoted.heap_identity().is_some(),
        "a scalar changed to a heap kind must become a heap-backed value"
    );
    assert_eq!(promoted, Value::Text("promoted".to_string()));
}
