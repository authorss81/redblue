//! Tiered standard-library profiles: `core` is the small, stable surface and
//! `full` is the default every existing program gets.
//!
//! The profile is selected per run. A call into an optional module under `core`
//! must fail with a message naming the module and the profile, not with a
//! generic missing-function error, and an unknown profile flag must be refused
//! rather than silently selecting the default.

use std::path::Path;

use redblue::stdlib::{self, StdlibProfile};
use redblue::Error;

fn core_contains(name: &str) -> bool {
    stdlib::builtins_for(StdlibProfile::Core).contains_key(name)
}

#[test]
fn core_profile_binds_core_modules_and_omits_optional_ones() {
    for name in [
        "files_read",
        "files_write",
        "json_parse",
        "json_stringify",
        "uppercase",
        "sqrt",
    ] {
        assert!(core_contains(name), "core profile should bind {name}");
    }
    for name in [
        "regex_match",
        "network_get",
        "time_now",
        "csv_parse",
        "matrix_zeros",
        "uuid_generate",
    ] {
        assert!(
            !core_contains(name),
            "core profile must not bind optional {name}"
        );
    }
}

#[test]
fn full_profile_is_the_default_and_keeps_every_module() {
    let full = stdlib::builtins();
    let explicit = stdlib::builtins_for(StdlibProfile::Full);
    assert_eq!(full.len(), explicit.len());
    for name in ["regex_match", "network_get", "time_now", "csv_parse"] {
        assert!(
            full.contains_key(name),
            "default profile should bind {name}"
        );
    }
}

#[test]
fn core_profile_runs_its_core_surface_cleanly() {
    for (source, expected) in [
        ("uppercase(\"hello\")", "HELLO"),
        ("sqrt(9)", "3"),
        ("json.stringify(1)", "1"),
        ("files.exists(\"definitely-not-here\")", "no"),
    ] {
        let value =
            redblue::run_source_value_in_with_profile(source, Path::new("."), StdlibProfile::Core)
                .unwrap_or_else(|error| panic!("core profile failed on {source}: {error:?}"));
        assert_eq!(
            value.to_string(),
            expected,
            "core profile computed the wrong value for {source}"
        );
    }
}

#[test]
fn edge_core_profile_reports_a_disabled_optional_module_by_name() {
    let result = redblue::run_source_in_with_profile(
        "say regex.is_match(\"abc\", \"a\")",
        Path::new("."),
        StdlibProfile::Core,
    );
    match result {
        Err(Error::Runtime(message, _)) => {
            let message = message.to_lowercase();
            assert!(
                message.contains("regex"),
                "message should name regex: {message}"
            );
            assert!(
                message.contains("core"),
                "message should name core: {message}"
            );
        }
        other => panic!("expected a runtime profile error, got {other:?}"),
    }
}

#[test]
fn edge_unknown_profile_flag_is_refused_with_the_valid_names() {
    for flag in ["", "turbo", "CORE ", "--core"] {
        let error = StdlibProfile::parse(flag).expect_err("unknown profile must be refused");
        assert!(
            error.contains("core") && error.contains("full"),
            "error should list the valid profiles: {error}"
        );
    }
}

#[test]
fn edge_profile_names_parse_case_insensitively() {
    assert_eq!(StdlibProfile::parse("core").unwrap(), StdlibProfile::Core);
    assert_eq!(StdlibProfile::parse("FULL").unwrap(), StdlibProfile::Full);
}
