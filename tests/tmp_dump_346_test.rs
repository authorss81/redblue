#[test]
fn dump_346() {
    let src = "set items to []\nset i to 0\nwhile i < 5000\n    set items to push(items, i)\n    set i to i + 1\nend\nsay length(items)\n";
    let chunk = redblue::compile_source(src).unwrap();
    let mut vm = redblue::bytecode::vm::BytecodeVm::new_in_with_profile(std::path::Path::new("."), redblue::stdlib::StdlibProfile::Full);
    let t0 = std::time::Instant::now();
    vm.run(&chunk).unwrap();
    println!("vm-only ms={}", t0.elapsed().as_secs_f64()*1000.0);
    println!("fast_push_stores={}", vm.fast_push_stores());
    println!("numeric_fast_path_hits={} fallbacks={}", vm.numeric_fast_path_hits(), vm.numeric_fast_path_fallbacks());
    println!("hot_loops_lowered={} fallbacks={} osr_entries={} osr_rejections={}", vm.hot_loops_lowered(), vm.hot_loop_lowering_fallbacks(), vm.osr_entries(), vm.osr_rejections());
}
