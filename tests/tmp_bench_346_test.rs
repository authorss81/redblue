fn bench(name: &str, src: &str, iters: usize) -> f64 {
    let chunk = redblue::compile_source(src).unwrap();
    let mut best = f64::MAX;
    for _ in 0..3 {
        let mut vm = redblue::bytecode::vm::BytecodeVm::new_tiered_in(std::path::Path::new("."));
        let t0 = std::time::Instant::now();
        vm.run(&chunk).unwrap();
        let secs = t0.elapsed().as_secs_f64();
        if secs < best { best = secs; }
    }
    println!("{name}: {:.3} ms ({} iters)", best * 1000.0, iters);
    best
}
#[test]
fn bench_346() {
    let push = "set items to []\nset i to 0\nwhile i < 50000\n    set items to push(items, i)\n    set i to i + 1\nend\nsay length(items)\n";
    let each = "set items to []\nset i to 0\nwhile i < 50000\n    set items to push(items, i)\n    set i to i + 1\nend\nset total to 0\nfor each v in items\n    set total to total + v\nend\nsay total\n";
    let prepop = "set items to []\nset i to 0\nwhile i < 50000\n    set items to push(items, i)\n    set i to i + 1\nend\nsay length(items)\n";
    bench("full", each, 50000);
    bench("prepop", prepop, 50000);
    let sum = "set items to []\nfor each v from 1 to 50000\n    set items to push(items, v)\nend\nsay length(items)\n";
    bench("range_push", sum, 50000);
    let addloop = "set total to 0\nset i to 0\nwhile i < 50000\n    set total to total + i\n    set i to i + 1\nend\nsay total\n";
    bench("while_add", addloop, 50000);
}
