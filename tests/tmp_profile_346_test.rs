use std::time::Instant;

fn best<F: FnMut()>(mut f: F) -> f64 {
    let mut min = f64::MAX;
    for _ in 0..3 {
        let t = Instant::now();
        f();
        let e = t.elapsed().as_secs_f64();
        if e < min { min = e; }
    }
    min
}

#[test]
fn profile_346() {
    let direct = best(|| {
        let mut v = redblue::Value::list(vec![]);
        for i in 0..50_000 {
            let _ = v.append(redblue::Value::Number(i as f64));
        }
        std::hint::black_box(&v);
    });
    println!("direct Value::append x50k: {:.3} ms", direct * 1000.0);
    let clone_drop = best(|| {
        let mut v = redblue::Value::list(vec![]);
        for i in 0..50_000 {
            let _ = v.append(redblue::Value::Number(i as f64));
            let c = v.clone();
            std::hint::black_box(&c);
            drop(c);
        }
        std::hint::black_box(&v);
    });
    println!("append+clone/drop x50k: {:.3} ms", clone_drop * 1000.0);
    let clone_drop_only = best(|| {
        let v = redblue::Value::list(vec![redblue::Value::Number(1.0)]);
        for _ in 0..50_000 {
            let c = v.clone();
            std::hint::black_box(&c);
            drop(c);
        }
        std::hint::black_box(&v);
    });
    println!("clone/drop list x50k: {:.3} ms", clone_drop_only * 1000.0);
    let srcs = [
        ("push_5k", "set items to []\nset i to 0\nwhile i < 5000\n    set items to push(items, i)\n    set i to i + 1\nend\nsay length(items)\n"),
        ("push_50k", "set items to []\nset i to 0\nwhile i < 50000\n    set items to push(items, i)\n    set i to i + 1\nend\nsay length(items)\n"),
        ("count_50k", "set i to 0\nwhile i < 50000\n    set i to i + 1\nend\nsay i\n"),
        ("full_50k", "set items to []\nset i to 0\nwhile i < 50000\n    set items to push(items, i)\n    set i to i + 1\nend\nset total to 0\nfor each v in items\n    set total to total + v\nend\nsay total\n"),
    ];
    for (name, src) in srcs {
        let chunk = redblue::compile_source(src).unwrap();
        let secs = best(|| {
            let mut vm = redblue::bytecode::vm::BytecodeVm::new_tiered_in(std::path::Path::new("."));
            vm.run(&chunk).unwrap();
        });
        println!("{}: {:.3} ms", name, secs * 1000.0);
    }
}
