//! Reproduction harness for the phase-191 hot-loop profiling overhead figures
//! recorded in `docs/PERFORMANCE_HISTORY.md`.
//!
//! Run with:
//!
//! ```text
//! cargo run --example phase_191_hot_loop_overhead
//! ```
//!
//! All three timings are taken against the same build: profiling off (the
//! baseline for the overhead comparison, not a pre-phase build), counters on
//! with lowering disabled, and counters on with one lowering.

use std::time::Instant;

use redblue::bytecode::vm::BytecodeVm;
use redblue::compile_source;

const SOURCE: &str = "set i to 0\n\
    set total to 0\n\
    while i is less than 300000\n\
        set total to total + i\n\
        set i to i + 1\n\
    end\n\
    say total\n";

fn median(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[samples.len() / 2]
}

fn measure(profiling: bool, threshold: u32) -> (f64, Vec<String>) {
    let chunk = compile_source(SOURCE).expect("measurement program must compile");
    let mut samples = Vec::with_capacity(5);
    let mut output = Vec::new();
    for _ in 0..5 {
        let mut vm = BytecodeVm::with_hot_loop_profiling(profiling);
        vm.set_hot_loop_threshold(threshold);
        vm.set_echo(false);
        let started = Instant::now();
        let result = vm.run(&chunk);
        let elapsed = started.elapsed().as_secs_f64();
        result.expect("measurement program must run");
        output = vm.take_output();
        samples.push(elapsed);
    }
    (median(samples), output)
}

fn main() {
    let (off, off_output) = measure(false, 1);
    let (counters, counters_output) = measure(true, 0);
    let (lowered, lowered_output) = measure(true, 1);

    assert_eq!(off_output, vec!["44999850000".to_string()]);
    assert_eq!(counters_output, off_output);
    assert_eq!(lowered_output, off_output);

    println!("profiling off (same-build baseline): {off:.9} s");
    println!("counters on, lowering disabled:       {counters:.9} s");
    println!("counters on, one lowering:            {lowered:.9} s");
    println!(
        "overhead vs profiling off: counters {:.4}%, one lowering {:.4}%",
        (counters / off - 1.0) * 100.0,
        (lowered / off - 1.0) * 100.0
    );
}
