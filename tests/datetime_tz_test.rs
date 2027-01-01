//! Nanosecond `time` conversions, monotonic clocks, and IANA timezones.

use chrono::Timelike;
use redblue::bytecode::compile_source;
use redblue::bytecode::vm::BytecodeVm;
use redblue::{Error, Value, ValueKind};

#[track_caller]
fn tree(source: &str) -> Result<Value, Error> {
    redblue::run_source_value(source)
}

#[track_caller]
fn eval(source: &str) -> Value {
    tree(source).unwrap_or_else(|error| panic!("`{source}` should run, got {error:?}"))
}

#[track_caller]
fn eval_text(source: &str) -> String {
    match eval(source).into_kind() {
        ValueKind::Text(text) => text.to_string(),
        other => panic!("expected text from `{source}`, got {other:?}"),
    }
}

#[track_caller]
fn bytecode(source: &str) -> Result<Value, Error> {
    let chunk = compile_source(source).expect("the source compiles");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk)
}

#[track_caller]
fn runtime_error_message(result: Result<Value, Error>, source: &str) -> String {
    match result {
        Err(Error::Runtime(message, span)) => {
            assert!(span.is_known(), "`{source}` failed without a source span");
            message
        }
        Err(other) => panic!("expected a Runtime error from `{source}`, got {other:?}"),
        Ok(value) => panic!("`{source}` should have failed, got {value:?}"),
    }
}

#[track_caller]
fn text_of(value: &Value) -> String {
    match value.kind() {
        ValueKind::Text(text) => text.to_string(),
        other => panic!("expected text, got {other:?}"),
    }
}

#[test]
fn edge_time_from_unix_preserves_pre_epoch_nanoseconds() {
    match eval("time.from_unix(-0.5)").into_kind() {
        ValueKind::Date(date) => {
            assert_eq!(date.date().to_string(), "1969-12-31");
            assert_eq!(date.time().to_string(), "23:59:59.500");
            assert_eq!(date.nanosecond(), 500_000_000);
        }
        other => panic!("expected a date, got {other:?}"),
    }
    assert_eq!(
        eval_text("to_text(time.from_unix(-0.5))"),
        "1969-12-31 23:59:59.500"
    );
    match eval("time.unix(time.from_unix(-0.5))").into_kind() {
        ValueKind::Number(seconds) => assert_eq!(seconds, -0.5),
        other => panic!("expected a number, got {other:?}"),
    }
}

#[test]
fn edge_time_from_unix_uses_euclidean_division_before_the_epoch() {
    for (timestamp, expected_text, expected_nanos) in [
        ("-0.5", "1969-12-31 23:59:59.500", 500_000_000),
        ("-0.001", "1969-12-31 23:59:59.999", 999_000_000),
        ("-1.9", "1969-12-31 23:59:58.100", 100_000_000),
        ("-0.0", "1970-01-01 00:00:00", 0),
        ("0.123456789", "1970-01-01 00:00:00.123456789", 123_456_789),
        ("1.000000001", "1970-01-01 00:00:01.000000001", 1),
    ] {
        let source = format!("time.from_unix({timestamp})");
        let ValueKind::Date(date) = eval(&source).into_kind() else {
            panic!("{source} should answer a date");
        };
        assert_eq!(
            date.nanosecond(),
            expected_nanos,
            "{source} must keep every nanosecond"
        );
        assert_eq!(
            eval_text(&format!("to_text(time.from_unix({timestamp}))")),
            expected_text,
            "{source} must name the exact instant"
        );
    }
    // A fractional number is not rounded toward zero. The pre-epoch second is
    // the floor and the remainder is non-negative, so these round-trip through
    // time.unix with their sign intact.
    for timestamp in ["-0.5", "-1.9", "-0.001", "0.123456789"] {
        let source = format!("time.unix(time.from_unix({timestamp}))");
        match eval(&source).into_kind() {
            ValueKind::Number(back) => {
                let expected: f64 = timestamp.parse().expect("literal number");
                assert!(
                    (back - expected).abs() < 1e-9,
                    "{source} should round-trip {expected}, got {back}"
                );
            }
            other => panic!("expected a number from {source}, got {other:?}"),
        }
    }
}

#[test]
fn edge_time_format_keeps_the_nanosecond_fraction_it_names() {
    assert_eq!(
        eval_text("time.format(-0.5, \"%Y-%m-%dT%H:%M:%S%.fZ\")"),
        "1969-12-31T23:59:59.500Z"
    );
    assert_eq!(
        eval_text("time.format(-0.5, \"%Y-%m-%d %H:%M:%S\")"),
        "1969-12-31 23:59:59",
        "a layout without a fraction still prints whole seconds"
    );
    assert_eq!(
        eval_text("time.format(0.123456789, \"%Y-%m-%dT%H:%M:%S%.fZ\")"),
        "1970-01-01T00:00:00.123456789Z"
    );
    assert_eq!(
        eval_text(
            "time.format(time.parse(\"2023-01-01T00:00:00.123456789Z\"), \"%Y-%m-%dT%H:%M:%S%.fZ\")"
        ),
        "2023-01-01T00:00:00.123456789Z"
    );
    assert_eq!(
        eval_text("time.format(time.parse(\"1969-12-31T23:59:59.5Z\"), \"%S%.f\")"),
        "59.500"
    );
}

#[test]
fn time_in_zone_resolves_the_required_zones_at_fixed_instants() {
    assert_eq!(
        eval_text("to_text(time.in_zone(time.datetime(2024, 7, 1, 0, 0, 0), \"UTC\"))"),
        "2024-07-01 00:00:00"
    );
    assert_eq!(
        eval_text(
            "to_text(time.in_zone(time.datetime(2024, 1, 15, 12, 0, 0), \"America/New_York\"))"
        ),
        "2024-01-15 07:00:00"
    );
    assert_eq!(
        eval_text(
            "to_text(time.in_zone(time.datetime(2024, 7, 15, 12, 0, 0), \"America/New_York\"))"
        ),
        "2024-07-15 08:00:00"
    );
    assert_eq!(
        eval_text("to_text(time.in_zone(time.datetime(2024, 7, 1, 0, 0, 0), \"Europe/Berlin\"))"),
        "2024-07-01 02:00:00"
    );
    assert_eq!(
        eval_text("to_text(time.in_zone(time.datetime(2024, 1, 1, 0, 0, 0), \"Europe/Berlin\"))"),
        "2024-01-01 01:00:00"
    );
    assert_eq!(
        eval_text("to_text(time.in_zone(time.datetime(2024, 7, 1, 0, 0, 0), \"Asia/Tokyo\"))"),
        "2024-07-01 09:00:00"
    );
    // Text and zone-first argument order are both accepted.
    assert_eq!(
        eval_text("to_text(time.in_zone(\"2024-03-10T07:00:00Z\", \"America/New_York\"))"),
        "2024-03-10 03:00:00"
    );
    assert_eq!(
        eval_text("to_text(time.in_zone(\"America/New_York\", 1704067200))"),
        "2023-12-31 19:00:00"
    );
    // The optional third argument renders the local reading with its offset.
    assert_eq!(
        eval_text("time.in_zone(0, \"Europe/Berlin\", \"%Y-%m-%dT%H:%M:%S%:z\")"),
        "1970-01-01T01:00:00+01:00"
    );
    assert_eq!(
        eval_text("time.format(0, \"%Y-%m-%d %H:%M:%S %:z\", \"America/New_York\")"),
        "1969-12-31 19:00:00 -05:00"
    );
    assert_eq!(
        eval_text("time.format(0.5, \"%Y-%m-%dT%H:%M:%S%.f%:z\", \"Asia/Tokyo\")"),
        "1970-01-01T09:00:00.500+09:00"
    );
    assert_eq!(
        eval_text("time.format(0, \"%+\", \"America/New_York\")"),
        "1969-12-31T19:00:00-05:00"
    );
}

#[test]
fn edge_time_zone_dst_spring_forward_and_fall_back() {
    // America/New_York springs forward at 2024-03-10 07:00 UTC and falls back
    // at 2024-11-03 06:00 UTC. The wall clock jumps with the rule.
    assert_eq!(
        eval_text(
            "to_text(time.in_zone(time.datetime(2024, 3, 10, 6, 59, 59), \"America/New_York\"))"
        ),
        "2024-03-10 01:59:59"
    );
    assert_eq!(
        eval_text(
            "to_text(time.in_zone(time.datetime(2024, 3, 10, 7, 0, 0), \"America/New_York\"))"
        ),
        "2024-03-10 03:00:00"
    );
    assert_eq!(
        eval_text(
            "to_text(time.in_zone(time.datetime(2024, 11, 3, 5, 59, 59), \"America/New_York\"))"
        ),
        "2024-11-03 01:59:59"
    );
    assert_eq!(
        eval_text(
            "to_text(time.in_zone(time.datetime(2024, 11, 3, 6, 0, 0), \"America/New_York\"))"
        ),
        "2024-11-03 01:00:00"
    );
    // Europe/Berlin transitions at 01:00 UTC.
    assert_eq!(
        eval_text(
            "to_text(time.in_zone(time.datetime(2024, 3, 31, 0, 59, 59), \"Europe/Berlin\"))"
        ),
        "2024-03-31 01:59:59"
    );
    assert_eq!(
        eval_text("to_text(time.in_zone(time.datetime(2024, 3, 31, 1, 0, 0), \"Europe/Berlin\"))"),
        "2024-03-31 03:00:00"
    );
    assert_eq!(
        eval_text(
            "to_text(time.in_zone(time.datetime(2024, 10, 27, 0, 59, 59), \"Europe/Berlin\"))"
        ),
        "2024-10-27 02:59:59"
    );
    assert_eq!(
        eval_text("to_text(time.in_zone(time.datetime(2024, 10, 27, 1, 0, 0), \"Europe/Berlin\"))"),
        "2024-10-27 02:00:00"
    );
    // The offsets and the daylight-saving flag follow the same transitions.
    for (source, expected) in [
        (
            r#"time.offset_seconds(time.datetime(2024, 1, 15, 12, 0, 0), "America/New_York")"#,
            "-18000",
        ),
        (
            r#"time.offset_seconds(time.datetime(2024, 7, 15, 12, 0, 0), "America/New_York")"#,
            "-14400",
        ),
        (
            r#"time.offset_seconds(time.datetime(2024, 1, 15, 12, 0, 0), "Europe/Berlin")"#,
            "3600",
        ),
        (
            r#"time.offset_seconds(time.datetime(2024, 7, 15, 12, 0, 0), "Europe/Berlin")"#,
            "7200",
        ),
        (
            r#"time.offset_seconds(time.datetime(2024, 7, 15, 12, 0, 0), "Asia/Tokyo")"#,
            "32400",
        ),
        (
            r#"time.offset_seconds(time.datetime(2024, 7, 15, 12, 0, 0), "UTC")"#,
            "0",
        ),
    ] {
        assert_eq!(
            eval_text(&format!("to_text({source})")),
            expected,
            "{source} answered the wrong UTC offset"
        );
    }
    for (source, expected) in [
        (
            r#"time.is_dst(time.datetime(2024, 1, 15, 12, 0, 0), "America/New_York")"#,
            false,
        ),
        (
            r#"time.is_dst(time.datetime(2024, 7, 15, 12, 0, 0), "America/New_York")"#,
            true,
        ),
        (
            r#"time.is_dst(time.datetime(2024, 1, 15, 12, 0, 0), "Europe/Berlin")"#,
            false,
        ),
        (
            r#"time.is_dst(time.datetime(2024, 7, 15, 12, 0, 0), "Europe/Berlin")"#,
            true,
        ),
        (
            r#"time.is_dst(time.datetime(2024, 7, 15, 12, 0, 0), "Asia/Tokyo")"#,
            false,
        ),
        (
            r#"time.is_dst(time.datetime(2024, 7, 15, 12, 0, 0), "UTC")"#,
            false,
        ),
    ] {
        match eval(source).into_kind() {
            ValueKind::YesNo(answer) => {
                assert_eq!(answer, expected, "{source} has the wrong DST answer")
            }
            other => panic!("{source} should answer yes or no, got {other:?}"),
        }
    }
}

#[test]
fn edge_time_to_zone_reads_local_wall_clock_and_refuses_the_gap() {
    assert_eq!(
        eval_text("to_text(time.to_zone(time.datetime(2024, 7, 1, 9, 0, 0), \"Asia/Tokyo\"))"),
        "2024-07-01 00:00:00"
    );
    assert_eq!(
        eval_text(
            "to_text(time.to_zone(time.datetime(2024, 1, 15, 7, 0, 0), \"America/New_York\"))"
        ),
        "2024-01-15 12:00:00"
    );
    assert_eq!(
        eval_text("to_text(time.to_zone(\"Europe/Berlin\", time.datetime(2024, 7, 1, 2, 0, 0)))"),
        "2024-07-01 00:00:00"
    );
    // The autumn hour happened twice; the earlier UTC instant is chosen
    // deterministically and a second later reading exists one hour later.
    assert_eq!(
        eval_text(
            "to_text(time.to_zone(time.datetime(2024, 11, 3, 1, 30, 0), \"America/New_York\"))"
        ),
        "2024-11-03 05:30:00"
    );
    // The spring-forward wall time never existed. Both engines report a
    // catchable Runtime error naming the zone and the local time.
    let gap = "time.to_zone(time.datetime(2024, 3, 10, 2, 30, 0), \"America/New_York\")";
    let tree_error = runtime_error_message(tree(gap), gap);
    let byte_error = runtime_error_message(bytecode(gap), gap);
    assert_eq!(
        tree_error, byte_error,
        "engines disagree about the gap error"
    );
    assert!(tree_error.contains("America/New_York"), "{tree_error}");
    assert!(tree_error.contains("2024-03-10 02:30:00"), "{tree_error}");
    assert!(tree_error.contains("sprang forward"), "{tree_error}");
}

#[test]
fn edge_time_to_zone_refuses_text_with_an_explicit_offset() {
    // Zone-free text is a bare wall-clock reading and still works.
    assert_eq!(
        eval_text(r#"to_text(time.to_zone("2024-07-01 09:00:00", "Asia/Tokyo"))"#),
        "2024-07-01 00:00:00"
    );
    // Text carrying Z or ±HH:MM names a UTC instant, not a local wall time.
    // Reinterpreting it as a wall clock would be wrong by two offsets, so the
    // call is refused on both engines instead.
    for call in [
        r#"time.to_zone("2024-06-01T12:00:00-04:00", "America/New_York")"#,
        r#"time.to_zone("America/New_York", "2024-06-01T12:00:00-04:00")"#,
        r#"time.to_zone("2024-06-01T12:00:00+02:00", "Europe/Berlin")"#,
        r#"time.to_zone("2024-06-01T12:00:00Z", "UTC")"#,
        r#"time.to_zone(time.format(time.datetime(2024, 6, 1, 12, 0, 0), "%Y-%m-%dT%H:%M:%S%:z", "America/New_York"), "America/New_York")"#,
    ] {
        let tree_message = runtime_error_message(tree(call), call);
        let byte_message = runtime_error_message(bytecode(call), call);
        assert_eq!(tree_message, byte_message, "engines disagree on {call}");
        assert!(
            tree_message.contains("time.to_zone"),
            "{call} should name the builtin, got `{tree_message}`"
        );
        assert!(
            tree_message.contains("explicit offset"),
            "{call} should say why the text is refused, got `{tree_message}`"
        );
    }
    // The formatted text used above really does carry the offset. The date
    // value is a UTC instant, so 12:00Z is 08:00 at UTC-04:00.
    assert_eq!(
        eval_text(
            r#"time.format(time.datetime(2024, 6, 1, 12, 0, 0), "%Y-%m-%dT%H:%M:%S%:z", "America/New_York")"#
        ),
        "2024-06-01T08:00:00-04:00"
    );
}

#[test]
fn edge_unknown_timezone_errors_name_the_invalid_zone() {
    for call in [
        "time.in_zone(0, \"Mars/Olympus_Mons\")",
        "time.to_zone(time.datetime(2024, 1, 1, 0, 0, 0), \"Mars/Olympus_Mons\")",
        "time.offset_seconds(0, \"Mars/Olympus_Mons\")",
        "time.offset_seconds(\"Mars/Olympus_Mons\", 0)",
        "time.is_dst(0, \"Mars/Olympus_Mons\")",
        "time.format(0, \"%Y\", \"Mars/Olympus_Mons\")",
        "time.in_zone(\"2024-01-01T00:00:00Z\", \"Mars/Olympus_Mons\")",
        "time.in_zone(\"Mars/Olympus_Mons\", \"2024-01-01T00:00:00Z\")",
        "time.offset_seconds(\"2024-01-01T00:00:00Z\", \"Mars/Olympus_Mons\")",
        "time.to_zone(\"2024-01-01 00:00:00\", \"Mars/Olympus_Mons\")",
    ] {
        let source = format!(
            "try\n    set ignored to {call}\ncatch error of Runtime problem\n    set message to problem.message\nend\nmessage"
        );
        let tree_message = text_of(&eval(&source));
        let byte_message = text_of(&bytecode(&source).expect("the catch handler runs"));
        assert_eq!(tree_message, byte_message, "engines disagree on {call}");
        assert!(
            tree_message.contains("unknown timezone") && tree_message.contains("Mars/Olympus_Mons"),
            "{call} should name the invalid zone, got `{tree_message}`"
        );
    }
    // Empty and non-ASCII names are refused by name too, never looked up in a
    // host zoneinfo database.
    for invalid in ["", " América/New_York "] {
        let source = format!("time.in_zone(0, \"{invalid}\")");
        let message = runtime_error_message(tree(&source), &source);
        assert!(message.contains(invalid), "got `{message}`");
    }
    // A bad zone is reported before the instant beside it is validated, even
    // when the instant is also out of range or the wrong type.
    for call in [
        r#"time.format(1e300, "%Y", "Not/AZone")"#,
        r#"time.format("nope", "%Y", "Not/AZone")"#,
    ] {
        for message in [
            runtime_error_message(tree(call), call),
            runtime_error_message(bytecode(call), call),
        ] {
            assert!(
                message.contains("unknown timezone") && message.contains("Not/AZone"),
                "{call} should name the invalid zone first, got `{message}`"
            );
        }
    }
}

#[test]
fn time_zones_lists_the_embedded_iana_names_sorted() {
    let zones = eval("time.zones()");
    let ValueKind::List(items) = zones.kind() else {
        panic!("time.zones() should answer a list");
    };
    let names: Vec<String> = items
        .iter()
        .map(|item| match item.kind() {
            ValueKind::Text(text) => text.to_string(),
            other => panic!("time.zones() contained a non-text value: {other:?}"),
        })
        .collect();
    assert!(
        names.len() >= 100,
        "only {} zones are embedded",
        names.len()
    );
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "time.zones() must be sorted and unique");
    for required in ["UTC", "America/New_York", "Europe/Berlin", "Asia/Tokyo"] {
        assert!(
            names.iter().any(|name| name == required),
            "time.zones() is missing {required}"
        );
    }
    // Both engines answer the same list.
    assert_eq!(
        eval("time.zones()"),
        bytecode("time.zones()").expect("the bytecode VM answers zones"),
        "the two engines disagree about time.zones()"
    );
}

#[test]
fn edge_monotonic_clocks_never_go_backwards_and_refuse_bad_arguments() {
    let source = "\
        set first to time.monotonic_ns()\n\
        set second to time.monotonic_ns()\n\
        set elapsed to time.elapsed_ms(first)\n\
        {first: first, second: second, elapsed: elapsed, now: time.elapsed_ms(), \
         number: is_number(first)}\n";
    for value in [
        tree(source).expect("the tree-walker answers monotonic calls"),
        bytecode(source).expect("the bytecode VM answers monotonic calls"),
    ] {
        let ValueKind::Record(record) = value.kind() else {
            panic!("expected a record from monotonic calls");
        };
        let number = |field: &str| match record.get(field).map(Value::kind) {
            Some(ValueKind::Number(value)) => value,
            other => panic!("field {field} should be a number, got {other:?}"),
        };
        assert!(number("first") >= 0.0, "monotonic_ns must be non-negative");
        assert!(number("second") >= number("first"));
        assert!(number("elapsed") >= 0.0);
        assert!(number("now") >= 0.0);
        match record.get("number").map(Value::kind) {
            Some(ValueKind::YesNo(true)) => {}
            other => panic!("monotonic_ns must answer a number, got {other:?}"),
        }
    }
    let progressed = "\
        set start to time.monotonic_ns()\n\
        time.sleep(0.005)\n\
        set finish to time.monotonic_ns()\n\
        finish > start and time.elapsed_ms(start) > 0\n";
    for result in [
        tree(progressed).expect("the tree-walker waits"),
        bytecode(progressed).expect("the bytecode VM waits"),
    ] {
        assert!(
            matches!(result.kind(), ValueKind::YesNo(true)),
            "sleep must advance the monotonic clock, got {result:?}"
        );
    }
    // Repeated calls from the outside stay non-decreasing too.
    let mut previous = 0.0;
    for _ in 0..5 {
        let value = match eval("time.monotonic_ns()").into_kind() {
            ValueKind::Number(value) => value,
            other => panic!("monotonic_ns should answer a number, got {other:?}"),
        };
        assert!(value >= previous);
        previous = value;
    }
    for bad in [
        "time.monotonic_ns(1)",
        "time.elapsed_ms(\"x\")",
        "time.elapsed_ms(-1)",
        "time.elapsed_ms(1e300)",
        "time.elapsed_ms(1, 2)",
    ] {
        let message = runtime_error_message(tree(bad), bad);
        assert!(
            message.contains("time.monotonic_ns") || message.contains("time.elapsed_ms"),
            "{bad} should name the builtin, got `{message}`"
        );
        let byte_message = runtime_error_message(bytecode(bad), bad);
        assert_eq!(message, byte_message, "engines disagree on {bad}");
    }
}

#[test]
fn edge_monotonic_clock_is_independent_of_wall_clock_adjustments() {
    // HostClock is the WASI-style host adapter with independent wall and
    // monotonic clocks. Moving the wall clock forwards or backwards must not
    // move monotonic time at all.
    let mut clock = redblue::wasm::HostClock::new();
    assert_eq!(clock.monotonic_now(), 0);
    clock
        .set_wall_clock(1_700_000_000.0)
        .expect("a valid wall clock installs");
    assert_eq!(
        clock.advance_monotonic(1_000_000).expect("advance"),
        1_000_000
    );
    let before = clock.monotonic_now();
    clock
        .set_wall_clock(100.0)
        .expect("an earlier wall clock installs");
    assert_eq!(
        clock.monotonic_now(),
        before,
        "moving the wall clock backwards must not move monotonic time"
    );
    clock.clear_wall_clock();
    assert_eq!(
        clock.monotonic_now(),
        before,
        "clearing the wall clock must not move monotonic time"
    );
    clock
        .set_wall_clock(1_900_000_000.0)
        .expect("a later wall clock installs");
    assert_eq!(clock.monotonic_now(), before);
    assert_eq!(
        clock.advance_monotonic(500).expect("advance"),
        before + 500,
        "the monotonic counter only moves when advanced"
    );
    // The process-wide WASI host clock exposes wall and monotonic time
    // through the C ABI. Adjusting its wall clock cannot move the runtime's
    // monotonic reading backwards, and advancing the host monotonic counter
    // keeps it non-decreasing as well.
    let mut previous = 0.0;
    let record_wasi_monotonic = |clock: &mut [u8; 32]| -> i32 {
        unsafe {
            redblue::wasm::rb_wasi_advance_monotonic(clock.as_mut_ptr(), clock.len() as i32, 0, 1)
        }
    };
    assert_eq!(redblue::wasm::rb_wasi_set_wall_clock(1_700_000_000.0), 0);
    let mut previous_after = match eval("time.monotonic_ns()").into_kind() {
        ValueKind::Number(value) => value,
        other => panic!("monotonic_ns should answer a number, got {other:?}"),
    };
    assert!(previous_after >= previous);
    previous = previous_after;
    assert_eq!(redblue::wasm::rb_wasi_set_wall_clock(100.0), 0);
    previous_after = match eval("time.monotonic_ns()").into_kind() {
        ValueKind::Number(value) => value,
        other => panic!("monotonic_ns should answer a number, got {other:?}"),
    };
    assert!(
        previous_after >= previous,
        "moving the WASI wall clock backwards must not move monotonic time"
    );
    previous = previous_after;
    redblue::wasm::rb_wasi_clear_wall_clock();
    previous_after = match eval("time.monotonic_ns()").into_kind() {
        ValueKind::Number(value) => value,
        other => panic!("monotonic_ns should answer a number, got {other:?}"),
    };
    assert!(previous_after >= previous);
    previous = previous_after;
    // The host's monotonic counter only advances when asked, and the wasm
    // host adapter reports the advanced value at the requested address.
    let mut memory = [0u8; 32];
    assert_eq!(record_wasi_monotonic(&mut memory), 0);
    assert_eq!(
        u64::from_le_bytes(memory[..8].try_into().expect("eight monotonic bytes")),
        1,
        "advancing the WASI monotonic clock writes the new reading"
    );
    let after_wasi_advance = match eval("time.monotonic_ns()").into_kind() {
        ValueKind::Number(value) => value,
        other => panic!("monotonic_ns should answer a number, got {other:?}"),
    };
    assert!(after_wasi_advance >= previous);
}

#[test]
fn edge_time_builtin_argument_and_boundary_errors_are_catchable() {
    for (source, needle) in [
        ("time.from_unix(\"1\")", "time.from_unix"),
        ("time.from_unix()", "time.from_unix"),
        ("time.from_unix(1e300)", "time.from_unix"),
        ("time.from_unix(-1e300)", "time.from_unix"),
        ("time.from_unix(253402300800.5)", "time.from_unix"),
        ("time.from_unix(-253402300800.5)", "time.from_unix"),
        ("time.in_zone(0)", "time.in_zone"),
        ("time.in_zone([], \"UTC\")", "time.in_zone"),
        ("time.in_zone(0, 5)", "time.in_zone"),
        ("time.in_zone(0, \"UTC\", 1)", "time.in_zone"),
        ("time.in_zone(\"not a date\", \"UTC\")", "time.in_zone"),
        ("time.to_zone()", "time.to_zone"),
        ("time.to_zone(0)", "time.to_zone"),
        ("time.offset_seconds(\"UTC\")", "time.offset_seconds"),
        ("time.offset_seconds(0, 5)", "time.offset_seconds"),
        ("time.is_dst(0, 5)", "time.is_dst"),
        ("time.is_dst(\"UTC\")", "time.is_dst"),
        ("time.zones(1)", "time.zones"),
    ] {
        let message = runtime_error_message(tree(source), source);
        assert!(
            message.contains(needle),
            "{source} should name `{needle}` in its error, got `{message}`"
        );
        let byte_message = runtime_error_message(bytecode(source), source);
        assert_eq!(message, byte_message, "engines disagree on {source}");
    }
    // Caught by the language-level handler, the error is an ordinary value.
    let caught = "set caught to \"no\"\ntry\n    set x to time.in_zone(0, \"Mars/Olympus\")\ncatch error of Runtime problem\n    set caught to problem.message\nend\ncaught";
    for result in [
        tree(caught).expect("the tree-walker catches the zone error"),
        bytecode(caught).expect("the bytecode VM catches the zone error"),
    ] {
        let message = text_of(&result);
        assert!(message.contains("Mars/Olympus"), "got `{message}`");
    }
    // The top of the supported window is still an exact instant when it has no
    // fraction, and the first fractional instant past it is refused.
    assert_eq!(
        eval_text("to_text(time.from_unix(253402300800))"),
        "+10000-01-01 00:00:00"
    );
}

#[test]
fn edge_the_tree_walker_and_bytecode_agree_on_datetime_timezone_features() {
    let source = "\
        set instant to time.from_unix(-0.5)\n\
        {instant: instant,\n\
         unix: time.unix(instant),\n\
         formatted: time.format(instant, \"%Y-%m-%dT%H:%M:%S%.fZ\"),\n\
         utc: time.in_zone(instant, \"UTC\"),\n\
         ny: time.in_zone(instant, \"America/New_York\"),\n\
         berlin: time.in_zone(instant, \"Europe/Berlin\"),\n\
         tokyo: time.in_zone(instant, \"Asia/Tokyo\"),\n\
         offset: time.offset_seconds(instant, \"America/New_York\"),\n\
         dst: time.is_dst(instant, \"America/New_York\"),\n\
         local: time.to_zone(time.datetime(2024, 7, 1, 9, 0, 0), \"Asia/Tokyo\"),\n\
         zone_count: length(time.zones()),\n\
         monotonic_number: is_number(time.monotonic_ns()),\n\
         elapsed_nonnegative: time.elapsed_ms() >= 0}\n";
    let tree_value = tree(source).expect("the tree-walker runs every new builtin");
    let byte_value = bytecode(source).expect("the bytecode VM runs every new builtin");
    assert_eq!(
        tree_value, byte_value,
        "the two engines disagree about the datetime/timezone surface"
    );
}

#[test]
fn edge_time_format_with_zone_localizes_date_values_as_utc_instants() {
    assert_eq!(
        eval_text(
            r#"time.format(time.datetime(2024, 6, 1, 12, 0, 0), "%Y-%m-%dT%H:%M:%S%:z", "America/New_York")"#
        ),
        "2024-06-01T08:00:00-04:00"
    );
    assert_eq!(
        eval_text(
            r#"time.format(time.parse("2024-06-01T12:00:00.123456789Z"), "%Y-%m-%dT%H:%M:%S%.f%:z", "Asia/Tokyo")"#
        ),
        "2024-06-01T21:00:00.123456789+09:00"
    );
}

#[test]
fn edge_timezone_queries_refuse_bad_arguments() {
    for call in [
        r#"time.format(0, "%Y", "Not/AZone")"#,
        r#"time.format(0, 123, "UTC")"#,
        r#"time.format(0, "%Y", 123)"#,
        r#"time.in_zone(0, "UTC", 123)"#,
        r#"time.in_zone("not a timestamp", "UTC")"#,
        r#"time.to_zone("2024-01-01T00:00:00Z", "UTC")"#,
    ] {
        assert!(tree(call).is_err(), "{call} should fail on the tree-walker");
        assert!(
            bytecode(call).is_err(),
            "{call} should fail on the bytecode VM"
        );
    }
}

#[test]
fn edge_casablanca_is_embedded_as_a_fixed_utc_plus_one_zone() {
    for instant in [0, 1_704_067_200] {
        assert_eq!(
            eval_text(&format!(
                r#"to_text(time.offset_seconds({instant}, "Africa/Casablanca"))"#
            )),
            "3600"
        );
        match eval(&format!(r#"time.is_dst({instant}, "Africa/Casablanca")"#)).into_kind() {
            ValueKind::YesNo(false) => {}
            other => panic!("Casablanca should never be DST, got {other:?}"),
        }
    }
}
