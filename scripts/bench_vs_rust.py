#!/usr/bin/env python3
"""
Compare Redblue (`rb run` and `rb build --native` AOT executables) against
`rustc -O` Rust on the same machine. Measures median wall-clock of N runs,
verifies exact output parity, and prints a Markdown table for
docs/PERFORMANCE_HISTORY.md and JSON results.
"""

from __future__ import annotations

import argparse
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path


BENCHMARKS: list[dict[str, str]] = [
    {
        "name": "tight_int_loop",
        "expected": "499999500000",
        "rbl": """set total to 0
set i to 0
while i < 1000000
    set total to total + i
    set i to i + 1
end
say total
""",
        "rs": """use std::hint::black_box;
fn main() {
    let n = black_box(1_000_000i64);
    let mut total: i64 = 0;
    let mut i: i64 = 0;
    while i < n {
        total += i;
        i += 1;
    }
    println!("{}", total);
}
""",
    },
    {
        "name": "call_loop_500k",
        "expected": "500000",
        "rbl": """to add_one(x)
    give back x + 1
end
set total to 0
set i to 0
while i < 500000
    set total to add_one(total)
    set i to i + 1
end
say total
""",
        "rs": """use std::hint::black_box;
#[inline(never)]
fn add_one(x: i64) -> i64 { x + 1 }
fn main() {
    let n = black_box(500_000i64);
    let mut total: i64 = 0;
    let mut i: i64 = 0;
    while i < n {
        total = add_one(total);
        i += 1;
    }
    println!("{}", total);
}
""",
    },
    {
        "name": "fib_24",
        "expected": "46368",
        "rbl": """to fib(n)
    if n <= 1 then
        give back n
    end
    give back fib(n - 1) + fib(n - 2)
end
say fib(24)
""",
        "rs": """use std::hint::black_box;
fn fib(n: i64) -> i64 {
    if n <= 1 { return n; }
    fib(n - 1) + fib(n - 2)
}
fn main() {
    println!("{}", fib(black_box(24)));
}
""",
    },
    {
        "name": "list_sum_50k",
        "expected": "1249975000",
        "rbl": """set items to []
set i to 0
while i < 50000
    set items to push(items, i)
    set i to i + 1
end
set total to 0
for each v in items
    set total to total + v
end
say total
""",
        "rs": """use std::hint::black_box;
fn main() {
    let n = black_box(50_000i64);
    let mut items = Vec::with_capacity(n as usize);
    for i in 0..n {
        items.push(i);
    }
    let total: i64 = items.iter().sum();
    println!("{}", total);
}
""",
    },
]


def measure(cmd: list[str], expected: str, runs: int) -> tuple[float, list[float]]:
    times: list[float] = []
    for _ in range(runs):
        t0 = time.perf_counter()
        proc = subprocess.run(cmd, capture_output=True, text=True)
        if proc.returncode != 0:
            raise RuntimeError(f"{cmd} exited {proc.returncode}: {proc.stderr.strip()}")
        dt = time.perf_counter() - t0
        out = proc.stdout.strip().splitlines()[-1].strip() if proc.stdout.strip() else ""
        if out != expected:
            raise AssertionError(f"{cmd} produced {out!r}, expected {expected!r}")
        times.append(dt)
    return statistics.median(times), times


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--rb", default="rb", help="Path to release rb binary")
    ap.add_argument("--runs", type=int, default=5, help="Number of timed runs per benchmark")
    ap.add_argument("--md-out", default="", help="Optional Markdown report output path")
    ap.add_argument("--json-out", default="", help="Optional JSON report output path")
    args = ap.parse_args()

    rb_ver = subprocess.check_output([args.rb, "version"], text=True).strip()
    rustc_ver = subprocess.check_output(["rustc", "--version"], text=True).strip()

    results = []
    with tempfile.TemporaryDirectory(prefix="rb_bench_") as tmp:
        tdir = Path(tmp)
        for bm in BENCHMARKS:
            rbl_path = tdir / f"{bm['name']}.rbl"
            rs_path = tdir / f"{bm['name']}.rs"
            exe_ext = ".exe" if os.name == "nt" else ""
            rs_bin = tdir / (bm["name"] + exe_ext)
            aot_bin = tdir / (bm["name"] + "-aot" + exe_ext)
            rbl_path.write_text(bm["rbl"], encoding="utf-8")
            rs_path.write_text(bm["rs"], encoding="utf-8")
            subprocess.run(["rustc", "-O", str(rs_path), "-o", str(rs_bin)], check=True)
            build = subprocess.run(
                [args.rb, "build", "--native", str(rbl_path), "-o", str(aot_bin)],
                capture_output=True,
                text=True,
            )
            if build.returncode != 0:
                raise RuntimeError(
                    f"{args.rb} build --native exited {build.returncode}: {build.stderr.strip()}"
                )

            rb_med, rb_all = measure([args.rb, "run", str(rbl_path)], bm["expected"], args.runs)
            aot_med, aot_all = measure([str(aot_bin)], bm["expected"], args.runs)
            rs_med, rs_all = measure([str(rs_bin)], bm["expected"], args.runs)
            ratio = rb_med / max(rs_med, 1e-6)
            aot_vs_rb = aot_med / max(rb_med, 1e-6)
            aot_vs_rust = aot_med / max(rs_med, 1e-6)
            results.append(
                {
                    "name": bm["name"],
                    "expected": bm["expected"],
                    "rb_median_s": round(rb_med, 4),
                    "aot_median_s": round(aot_med, 4),
                    "rust_median_s": round(rs_med, 4),
                    "ratio_x": round(ratio, 1),
                    "aot_vs_rb_x": round(aot_vs_rb, 3),
                    "aot_vs_rust_x": round(aot_vs_rust, 1),
                    "rb_runs_s": [round(x, 4) for x in rb_all],
                    "aot_runs_s": [round(x, 4) for x in aot_all],
                    "rust_runs_s": [round(x, 4) for x in rs_all],
                }
            )

    md_lines = [
        f"## Compiler vs Rust (`--release`) Benchmark — {rb_ver} vs {rustc_ver}",
        "",
        "| Benchmark | `rb run` (median) | `rb build --native` AOT (median) | `rustc -O` (median) | AOT / `rb run` | AOT / `rustc -O` |",
        "|---|---:|---:|---:|---:|---:|",
    ]
    for r in results:
        md_lines.append(
            f"| `{r['name']}` | {r['rb_median_s']:.4f} s | {r['aot_median_s']:.4f} s | "
            f"{r['rust_median_s']:.4f} s | **{r['aot_vs_rb_x']:.3f}×** | "
            f"**{r['aot_vs_rust_x']:.1f}×** |"
        )
    md_text = "\n".join(md_lines) + "\n"
    print(md_text)

    if args.md_out:
        Path(args.md_out).write_text(md_text, encoding="utf-8")
    if args.json_out:
        Path(args.json_out).write_text(
            json.dumps({"rb": rb_ver, "rustc": rustc_ver, "results": results}, indent=2) + "\n",
            encoding="utf-8",
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
