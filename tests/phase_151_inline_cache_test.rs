//! Phase 151: inline caches for `LOAD_PROPERTY` sites.
//!
//! A record field read used to hash the field name against the record's
//! `IndexMap` on every execution of the site. These tests pin the cache's
//! observable behaviour: a repeated read of one shape hits, a site that sees
//! more than one shape stays correct, a mutated record is never served a stale
//! value, and a missing field or a non-record receiver keeps the exact
//! behaviour the uncached lookup had.

use redblue::bytecode::vm::BytecodeVm;
use redblue::{compile_source, Chunk, Error};

fn compile(source: &str) -> Chunk {
    compile_source(source).unwrap_or_else(|error| panic!("{source:?} must compile: {error}"))
}

fn run(source: &str) -> BytecodeVm {
    let chunk = compile(source);
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk)
        .unwrap_or_else(|error| panic!("{source:?} must run: {error}"));
    vm
}

#[test]
fn repeated_record_field_access_hits_the_inline_cache() {
    let mut vm = run("set p to {x: 1, y: 2}\n\
         set total to 0\n\
         repeat 1000 times\n\
             set total to total + p.x\n\
         end\n\
         say total\n");

    assert_eq!(vm.take_output(), vec!["1000".to_string()]);
    assert!(
        vm.inline_cache_hits() >= 999,
        "a monomorphic site must hit after the first read: hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
    assert!(
        vm.inline_cache_misses() >= 1,
        "the first read of a shape must be a miss: hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
}

#[test]
fn edge_polymorphic_shapes_reuse_and_stay_correct() {
    // `x` is field 0 in `a` and field 1 in `b`, so serving the wrong cached
    // index would print 3s and 4s from the wrong field rather than fail loudly.
    let mut vm = run("set a to {x: 1, y: 2}\n\
         set b to {y: 3, x: 4}\n\
         set total to 0\n\
         set turn to 0\n\
         repeat 1000 times\n\
             if turn mod 2 is 0 then\n\
                 set total to total + a.x\n\
             else\n\
                 set total to total + b.x\n\
             end\n\
             set turn to turn + 1\n\
         end\n\
         say total\n");

    assert_eq!(vm.take_output(), vec!["2500".to_string()]);
    assert!(
        vm.inline_cache_hits() >= 998,
        "both shapes must stay cached after their first reads: hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
}

#[test]
fn edge_mutated_shape_is_never_served_a_stale_value() {
    // The `p.x` read and the `p.x` write are different sites, but the record's
    // storage changes pointer on every write (`Arc::make_mut` copies because the
    // loop also holds the old value). A cache keyed only by site/index would
    // return 1 forever.
    let mut vm = run("set p to {x: 1}\n\
         set total to 0\n\
         repeat 3 times\n\
             set total to total + p.x\n\
             set p.x to p.x + 1\n\
         end\n\
         say total\n");

    assert_eq!(vm.take_output(), vec!["6".to_string()]);
}

#[test]
fn edge_missing_field_still_yields_nothing_and_is_not_cached() {
    let mut vm = run("set p to {}\n\
         set total to 0\n\
         repeat 5 times\n\
             set total to total + 1\n\
             set ignored to p.missing\n\
         end\n\
         say total\n");

    assert_eq!(vm.take_output(), vec!["5".to_string()]);
    assert!(
        vm.inline_cache_misses() >= 5,
        "a missing field has no index to cache, so every read is a miss: hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
}

#[test]
fn edge_nested_record_access_caches_each_level() {
    let mut vm = run("set tree to {a: {b: {c: 7}}}\n\
         set total to 0\n\
         repeat 50 times\n\
             set total to total + tree.a.b.c\n\
         end\n\
         say total\n");

    assert_eq!(vm.take_output(), vec!["350".to_string()]);
    assert!(
        vm.inline_cache_hits() >= 147,
        "each of the three property sites must hit after its first read: hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
}

#[test]
fn property_on_a_non_object_keeps_the_runtime_error() {
    let chunk = compile("set n to 5\nsay n.x\n");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);

    let error = vm.run(&chunk).expect_err("property on a number must fail");
    assert!(
        matches!(error, Error::Runtime(_, _)),
        "the failure kind must stay Runtime: {error:?}"
    );
    assert_eq!(error.label(), "RuntimeError");
    assert_eq!(
        error.message(),
        "Cannot access property on non-object",
        "the uncached lookup's exact message must be preserved"
    );
}

#[test]
fn edge_singleton_and_boundary_fields_hit_in_order() {
    // A one-field record is the smallest shape, and reading field 0 and the
    // last field of a three-field record pins both ends of the cached offset.
    let mut vm = run("set one to {only: 5}\n\
         set p to {first: 1, middle: 2, last: 3}\n\
         set total to 0\n\
         repeat 100 times\n\
             set total to total + one.only + p.first + p.last\n\
         end\n\
         say total\n");

    assert_eq!(vm.take_output(), vec!["900".to_string()]);
    assert!(
        vm.inline_cache_hits() >= 297,
        "the singleton and both boundary fields must hit: hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
}

#[test]
fn edge_duplicate_literal_keys_cache_the_surviving_field() {
    // `IndexMap::insert` keeps the position and replaces the value, so the
    // cached offset must name the surviving `x` rather than the first one.
    let mut vm = run("set p to {x: 1, x: 2}\n\
         set total to 0\n\
         repeat 10 times\n\
             set total to total + p.x\n\
         end\n\
         say total\n");

    assert_eq!(vm.take_output(), vec!["20".to_string()]);
    assert!(
        vm.inline_cache_hits() >= 9,
        "the surviving duplicate field must stay cached: hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
}
