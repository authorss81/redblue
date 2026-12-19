use redblue::Value;
use std::time::Instant;

fn bench(n: usize, collect_every: usize) {
    let mut xs = Value::list(Vec::new());
    let start = Instant::now();
    for i in 0..n {
        xs.append(Value::Number(i as f64));
        if collect_every != 0 && i % collect_every == 0 {
            redblue::collect_cycles();
        }
    }
    println!("n={n} collect_every={collect_every} elapsed={:?} len={}", start.elapsed(), match xs.kind() { redblue::ValueKind::List(l) => l.len(), _ => 0 });
    std::mem::forget(xs);
}

#[test]
fn zz_tmp_bench() {
    for n in [12500, 25000, 50000] {
        bench(n, 0);
    }
    for n in [12500, 25000, 50000] {
        bench(n, 1024);
    }
}
