use std::time::Instant;
fn best<F: FnMut()>(mut f: F) -> f64 {
    let mut min = f64::MAX;
    for _ in 0..3 { let t = Instant::now(); f(); let e = t.elapsed().as_secs_f64(); if e < min { min = e; } }
    min
}
#[test]
fn debug_interval_346() {
    let src = "set items to []\nset i to 0\nwhile i < 5000\n    set items to push(items, i)\n    set i to i + 1\nend\nsay length(items)\n";
    let chunk = redblue::compile_source(src).unwrap();
    let secs = best(|| {
        let mut vm = redblue::bytecode::vm::BytecodeVm::new_tiered_in(std::path::Path::new("."));
        vm.run(&chunk).unwrap();
    });
    println!("push_5k no-cadence: {:.3} ms", secs * 1000.0);
}
