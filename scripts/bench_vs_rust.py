#!/usr/bin/env python3
"""
Compare Redblue's default tiered bytecode/JIT engine (`rb run`), its
tree-walking fallback (`rb run --interpreter`), and typed AOT executables
(`rb build --native`) against `rustc -O` and `cc -O2` baselines on the same
machine. Measures median wall-clock of N runs, verifies that each timed run's
full stdout equals `<expected>\\n` on every engine, optionally enforces the
JIT/AOT speedup gate (at least 2.0x faster than `--interpreter` on every
workload except an explicit reviewed exemption table with documented reasons
and per-entry minimum ratios, printed as `GATE SKIPPED` lines), and prints a
Markdown table for docs/PERFORMANCE_HISTORY.md plus JSON results.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path


# A 1.0x cutoff accepts run-to-run noise as a speedup. Require a real margin.
SPEEDUP_GATE_MARGIN = 2.0


@dataclass(frozen=True)
class GateExemption:
    # The workload must still clear this ratio vs --interpreter. An exemption
    # waives the SPEEDUP_GATE_MARGIN target, never unbounded regression.
    min_ratio: float
    reason: str


# Reviewed exemptions from the >= SPEEDUP_GATE_MARGIN speedup gate, keyed by
# (benchmark name, engine). Every workload/engine pair NOT listed here MUST
# clear the gate margin; each exemption must carry a documented reason and a
# positive minimum acceptable ratio below the margin. An exemption is only
# honoured while the measured ratio stays in [min_ratio, SPEEDUP_GATE_MARGIN):
# a ratio below min_ratio is a GATE FAIL (real regression), while a ratio that
# clears the margin prints GATE PASS and the stale exemption is ignored. The
# script refuses unknown entries, invalid engines, non-positive/non-finite
# floors, floors at or above the margin, and empty reasons, and prints every
# honoured exemption as an explicit GATE SKIPPED line with its measured ratio,
# floor and reason.
EXEMPT_GATE_REASONS: dict[tuple[str, str], GateExemption] = {
    ("list_sum_50k", "jit"): GateExemption(
        0.5,
        "bytecode/list-builtin fallback path (Codegen: bytecode-fallback): the "
        "loop contains a builtin push call the native OSR subset rejects, and "
        "even with the in-place push store fast path the bytecode default engine "
        "still trails --interpreter (tracked in phases/phase-216/FINDINGS.md; "
        "measured release ratio 0.58x, floor 0.5x)",
    ),
    ("list_sum_50k", "aot"): GateExemption(
        0.5,
        "bytecode/list-builtin fallback path (Codegen: bytecode-fallback), not "
        "an AOT-native workload (measured release ratio 0.55x, floor 0.5x)",
    ),
}


BENCHMARKS: list[dict[str, object]] = [
    {
        "name": "tight_int_loop",
        "expected": "499999500000",
        "native": "aot",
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
        "c": """#include <stdio.h>
int main(void) {
    volatile long long n = 1000000;
    long long total = 0;
    for (long long i = 0; i < n; i++) {
        total += i;
    }
    printf("%lld\\n", total);
    return 0;
}
""",
    },
    {
        "name": "call_loop_500k",
        "expected": "500000",
        "native": "aot",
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
        "c": """#include <stdio.h>
__attribute__((noinline)) static long long add_one(long long x) { return x + 1; }
int main(void) {
    volatile long long n = 500000;
    long long total = 0;
    for (long long i = 0; i < n; i++) {
        total = add_one(total);
    }
    printf("%lld\\n", total);
    return 0;
}
""",
    },
    {
        "name": "fib_24",
        "expected": "46368",
        "native": "aot",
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
        "c": """#include <stdio.h>
static long long fib(long long n) {
    if (n <= 1) return n;
    return fib(n - 1) + fib(n - 2);
}
int main(void) {
    volatile long long n = 24;
    printf("%lld\\n", fib(n));
    return 0;
}
""",
    },
    {
        "name": "list_sum_50k",
        "expected": "1249975000",
        "native": "fallback",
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
        "c": """#include <stdio.h>
#include <stdlib.h>
int main(void) {
    volatile long long n = 50000;
    long long *items = malloc((size_t)n * sizeof(long long));
    long long total = 0;
    for (long long i = 0; i < n; i++) items[i] = i;
    for (long long i = 0; i < n; i++) total += items[i];
    printf("%lld\\n", total);
    free(items);
    return 0;
}
""",
    },
    {
        "name": "awfy_mandelbrot",
        "expected": "3963",
        "native": "auto",
        "rbl": """set size to 100
set total to 0
set y to 0
while y < size
    set x to 0
    while x < size
        set cr to (2.0 * x / size) - 1.5
        set ci to (2.0 * y / size) - 1.0
        set zr to 0.0
        set zi to 0.0
        set i to 0
        set escaped to 0
        while i < 50
            set zr2 to zr * zr
            set zi2 to zi * zi
            if zr2 + zi2 > 4.0 then
                set escaped to 1
                break
            end
            set zi to 2.0 * zr * zi + ci
            set zr to zr2 - zi2 + cr
            set i to i + 1
        end
        if escaped == 0 then
            set total to total + 1
        end
        set x to x + 1
    end
    set y to y + 1
end
say total
""",
        "rs": """use std::hint::black_box;
fn main() {
    let size = black_box(100i64);
    let mut total: i64 = 0;
    let mut y: i64 = 0;
    while y < size {
        let mut x: i64 = 0;
        while x < size {
            let cr = (2.0 * (x as f64) / (size as f64)) - 1.5;
            let ci = (2.0 * (y as f64) / (size as f64)) - 1.0;
            let mut zr = 0.0f64;
            let mut zi = 0.0f64;
            let mut i: i64 = 0;
            let mut escaped: i64 = 0;
            while i < 50 {
                let zr2 = zr * zr;
                let zi2 = zi * zi;
                if zr2 + zi2 > 4.0 {
                    escaped = 1;
                    break;
                }
                zi = 2.0 * zr * zi + ci;
                zr = zr2 - zi2 + cr;
                i += 1;
            }
            if escaped == 0 {
                total += 1;
            }
            x += 1;
        }
        y += 1;
    }
    println!("{}", total);
}
""",
        "c": """#include <stdio.h>
int main(void) {
    volatile long long size = 100;
    long long total = 0;
    for (long long y = 0; y < size; y++) {
        for (long long x = 0; x < size; x++) {
            double cr = (2.0 * (double)x / (double)size) - 1.5;
            double ci = (2.0 * (double)y / (double)size) - 1.0;
            double zr = 0.0, zi = 0.0;
            int escaped = 0;
            for (int i = 0; i < 50; i++) {
                double zr2 = zr * zr;
                double zi2 = zi * zi;
                if (zr2 + zi2 > 4.0) {
                    escaped = 1;
                    break;
                }
                zi = 2.0 * zr * zi + ci;
                zr = zr2 - zi2 + cr;
            }
            if (!escaped) total++;
        }
    }
    printf("%lld\\n", total);
    return 0;
}
""",
    },
    {
        "name": "kostya_matmul",
        "expected": "-2874482688",
        "native": "auto",
        "rbl": """set n to 32
set total to 0
set i to 0
while i < n
    set j to 0
    while j < n
        set acc to 0
        set k to 0
        while k < n
            set a to (i - k) * (i + k)
            set b to (k - j) * (k + j)
            set acc to acc + a * b
            set k to k + 1
        end
        set total to total + acc
        set j to j + 1
    end
    set i to i + 1
end
say total
""",
        "rs": """use std::hint::black_box;
fn main() {
    let n = black_box(32i64);
    let mut total: i64 = 0;
    let mut i: i64 = 0;
    while i < n {
        let mut j: i64 = 0;
        while j < n {
            let mut acc: i64 = 0;
            let mut k: i64 = 0;
            while k < n {
                let a = (i - k) * (i + k);
                let b = (k - j) * (k + j);
                acc += a * b;
                k += 1;
            }
            total += acc;
            j += 1;
        }
        i += 1;
    }
    println!("{}", total);
}
""",
        "c": """#include <stdio.h>
int main(void) {
    volatile long long n = 32;
    long long total = 0;
    for (long long i = 0; i < n; i++) {
        for (long long j = 0; j < n; j++) {
            long long acc = 0;
            for (long long k = 0; k < n; k++) {
                long long a = (i - k) * (i + k);
                long long b = (k - j) * (k + j);
                acc += a * b;
            }
            total += acc;
        }
    }
    printf("%lld\\n", total);
    return 0;
}
""",
    },
]


def measure(cmd: list[str], expected: str, runs: int) -> tuple[float, list[float]]:
    times: list[float] = []
    for _ in range(runs):
        t0 = time.perf_counter()
        proc = subprocess.run(cmd, capture_output=True)
        if proc.returncode != 0:
            stderr = proc.stderr.decode("utf-8", errors="replace").strip()
            raise RuntimeError(f"{cmd} exited {proc.returncode}: {stderr}")
        dt = time.perf_counter() - t0
        wanted = expected + "\n"
        stdout = proc.stdout.decode("utf-8", errors="replace")
        normalized = stdout.replace("\r\n", "\n") if os.name == "nt" else stdout
        if normalized != wanted:
            raise AssertionError(
                f"{cmd} produced full stdout {normalized!r}, expected {wanted!r}"
            )
        times.append(dt)
    return statistics.median(times), times


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--rb", default="rb", help="Path to release rb binary")
    ap.add_argument(
        "--runs",
        type=int,
        default=5,
        help="Number of timed runs per benchmark (must be >= 1)",
    )
    ap.add_argument("--cc", default="cc", help="C compiler for the C baseline")
    ap.add_argument(
        "--no-c",
        action="store_true",
        help="Skip the C baseline (a missing C compiler is also skipped with a warning)",
    )
    ap.add_argument(
        "--check",
        action="store_true",
        help=(
            "Enforce full-stdout parity and the dynamic JIT / typed AOT speedup gate "
            f"(>= {SPEEDUP_GATE_MARGIN:.1f}x faster than --interpreter on every "
            "workload except the reviewed exemption table with documented reasons)"
        ),
    )
    ap.add_argument("--md-out", default="", help="Optional Markdown report output path")
    ap.add_argument("--json-out", default="", help="Optional JSON report output path")
    args = ap.parse_args()
    if args.runs < 1:
        ap.error("--runs must be at least 1")

    rb_ver = subprocess.check_output([args.rb, "version"], text=True).strip()
    rustc_ver = subprocess.check_output(["rustc", "--version"], text=True).strip()
    cc_path = None if args.no_c else shutil.which(args.cc)
    if not args.no_c and cc_path is None:
        print(
            f"warning: C compiler {args.cc!r} was not found on PATH; "
            "recording the C baseline as skipped",
            file=sys.stderr,
        )
    cc_ver = (
        subprocess.check_output([cc_path, "--version"], text=True).strip().splitlines()[0]
        if cc_path
        else "skipped"
    )

    benchmark_names = {str(bm["name"]) for bm in BENCHMARKS}
    for (exempt_name, engine), exemption in EXEMPT_GATE_REASONS.items():
        if exempt_name not in benchmark_names:
            raise SystemExit(
                f"stale gate exemption for unknown benchmark {exempt_name!r} ({engine})"
            )
        if engine not in ("jit", "aot"):
            raise SystemExit(
                f"invalid gate exemption engine {engine!r} for benchmark {exempt_name!r}"
            )
        if not (
            math.isfinite(exemption.min_ratio)
            and 0.0 < exemption.min_ratio < SPEEDUP_GATE_MARGIN
        ):
            raise SystemExit(
                f"gate exemption for {exempt_name} {engine} needs a finite "
                f"minimum ratio in (0, {SPEEDUP_GATE_MARGIN:.1f}), got "
                f"{exemption.min_ratio!r}"
            )
        if not exemption.reason.strip():
            raise SystemExit(
                f"gate exemption for {exempt_name} {engine} needs a documented reason"
            )

    results = []
    gate_passes: list[str] = []
    gate_skips: list[str] = []
    gate_failures: list[str] = []
    with tempfile.TemporaryDirectory(prefix="rb_bench_") as tmp:
        tdir = Path(tmp)
        for bm in BENCHMARKS:
            name = str(bm["name"])
            expected = str(bm["expected"])
            rbl_path = tdir / f"{name}.rbl"
            rs_path = tdir / f"{name}.rs"
            c_path = tdir / f"{name}.c"
            exe_ext = ".exe" if os.name == "nt" else ""
            rs_bin = tdir / (name + exe_ext)
            c_bin = tdir / (name + "-c" + exe_ext)
            aot_bin = tdir / (name + "-aot" + exe_ext)
            rbl_path.write_text(str(bm["rbl"]), encoding="utf-8")
            rs_path.write_text(str(bm["rs"]), encoding="utf-8")
            c_path.write_text(str(bm["c"]), encoding="utf-8")
            subprocess.run(["rustc", "-O", str(rs_path), "-o", str(rs_bin)], check=True)
            if cc_path:
                subprocess.run([cc_path, "-O2", str(c_path), "-o", str(c_bin)], check=True)
            build = subprocess.run(
                [args.rb, "build", "--native", str(rbl_path), "-o", str(aot_bin)],
                capture_output=True,
                text=True,
            )
            if build.returncode != 0:
                raise RuntimeError(
                    f"{args.rb} build --native exited {build.returncode}: {build.stderr.strip()}"
                )
            build_text = build.stdout + build.stderr
            if bm["native"] == "auto":
                codegen_kind = (
                    "aot-native"
                    if "Codegen: aot-native" in build_text
                    else ("bytecode-fallback" if "Codegen: bytecode-fallback" in build_text else "unknown")
                )
            else:
                wanted_codegen = (
                    "Codegen: aot-native"
                    if bm["native"] == "aot"
                    else "Codegen: bytecode-fallback"
                )
                codegen_kind = "aot-native" if bm["native"] == "aot" else "bytecode-fallback"
                if wanted_codegen not in build_text:
                    gate_failures.append(
                        f"{name}: build did not report {wanted_codegen!r}:\n{build_text.strip()}"
                    )

            rb_med, rb_all = measure([args.rb, "run", str(rbl_path)], expected, args.runs)
            interp_med, interp_all = measure(
                [args.rb, "run", "--interpreter", str(rbl_path)], expected, args.runs
            )
            aot_med, aot_all = measure([str(aot_bin)], expected, args.runs)
            rs_med, rs_all = measure([str(rs_bin)], expected, args.runs)
            if cc_path:
                c_med, c_all = measure([str(c_bin)], expected, args.runs)
            else:
                c_med, c_all = 0.0, []
            ratio = rb_med / max(rs_med, 1e-6)
            jit_vs_interp = interp_med / max(rb_med, 1e-6)
            aot_vs_interp = interp_med / max(aot_med, 1e-6)
            aot_vs_rb = aot_med / max(rb_med, 1e-6)
            aot_vs_rust = aot_med / max(rs_med, 1e-6)
            aot_vs_c = aot_med / max(c_med, 1e-6) if c_med > 0 else 0.0
            jit_exemption = EXEMPT_GATE_REASONS.get((name, "jit"))
            if jit_exemption is not None:
                if jit_vs_interp < jit_exemption.min_ratio:
                    gate_failures.append(
                        f"{name}: dynamic JIT speedup {jit_vs_interp:.3f}x is below "
                        f"the reviewed exemption floor {jit_exemption.min_ratio:.2f}x "
                        f"({rb_med:.4f}s vs {interp_med:.4f}s; exemption waives the "
                        f"{SPEEDUP_GATE_MARGIN:.1f}x target only: "
                        f"{jit_exemption.reason})"
                    )
                elif jit_vs_interp < SPEEDUP_GATE_MARGIN:
                    # An exemption is honoured only in
                    # [min_ratio, SPEEDUP_GATE_MARGIN); a workload that clears
                    # the margin takes the stale-exemption GATE PASS branch.
                    gate_skips.append(
                        f"{name}: dynamic JIT {jit_vs_interp:.3f}x vs --interpreter "
                        f"(reviewed exemption, floor {jit_exemption.min_ratio:.2f}x, "
                        f"not gated: {jit_exemption.reason})"
                    )
                else:
                    gate_passes.append(
                        f"{name}: dynamic JIT {jit_vs_interp:.3f}x >= "
                        f"{SPEEDUP_GATE_MARGIN:.1f}x (stale exemption ignored: "
                        f"{jit_exemption.reason})"
                    )
            elif jit_vs_interp < SPEEDUP_GATE_MARGIN:
                gate_failures.append(
                    f"{name}: dynamic JIT speedup {jit_vs_interp:.3f}x is below the "
                    f"{SPEEDUP_GATE_MARGIN:.1f}x gate margin "
                    f"({rb_med:.4f}s vs {interp_med:.4f}s)"
                )
            else:
                gate_passes.append(
                    f"{name}: dynamic JIT {jit_vs_interp:.3f}x >= "
                    f"{SPEEDUP_GATE_MARGIN:.1f}x"
                )
            aot_exemption = EXEMPT_GATE_REASONS.get((name, "aot"))
            if aot_exemption is not None:
                if aot_vs_interp < aot_exemption.min_ratio:
                    gate_failures.append(
                        f"{name}: typed AOT speedup {aot_vs_interp:.3f}x is below "
                        f"the reviewed exemption floor {aot_exemption.min_ratio:.2f}x "
                        f"({aot_med:.4f}s vs {interp_med:.4f}s; exemption waives the "
                        f"{SPEEDUP_GATE_MARGIN:.1f}x target only: "
                        f"{aot_exemption.reason})"
                    )
                elif aot_vs_interp < SPEEDUP_GATE_MARGIN:
                    gate_skips.append(
                        f"{name}: typed AOT {aot_vs_interp:.3f}x vs --interpreter "
                        f"(reviewed exemption, floor {aot_exemption.min_ratio:.2f}x, "
                        f"not gated: {aot_exemption.reason})"
                    )
                else:
                    gate_passes.append(
                        f"{name}: typed AOT {aot_vs_interp:.3f}x >= "
                        f"{SPEEDUP_GATE_MARGIN:.1f}x (stale exemption ignored: "
                        f"{aot_exemption.reason})"
                    )
            elif aot_vs_interp < SPEEDUP_GATE_MARGIN:
                gate_failures.append(
                    f"{name}: typed AOT speedup {aot_vs_interp:.3f}x is below the "
                    f"{SPEEDUP_GATE_MARGIN:.1f}x gate margin "
                    f"({aot_med:.4f}s vs {interp_med:.4f}s)"
                )
            else:
                gate_passes.append(
                    f"{name}: typed AOT {aot_vs_interp:.3f}x >= "
                    f"{SPEEDUP_GATE_MARGIN:.1f}x"
                )
            results.append(
                {
                    "name": name,
                    "expected": expected,
                    "codegen": codegen_kind,
                    "rb_median_s": round(rb_med, 4),
                    "interp_median_s": round(interp_med, 4),
                    "aot_median_s": round(aot_med, 4),
                    "rust_median_s": round(rs_med, 4),
                    "c_median_s": round(c_med, 4) if cc_path else None,
                    "jit_vs_interp_x": round(jit_vs_interp, 3),
                    "aot_vs_interp_x": round(aot_vs_interp, 3),
                    "ratio_x": round(ratio, 1),
                    "aot_vs_rb_x": round(aot_vs_rb, 3),
                    "aot_vs_rust_x": round(aot_vs_rust, 1),
                    "aot_vs_c_x": round(aot_vs_c, 1) if cc_path else None,
                    "rb_runs_s": [round(x, 4) for x in rb_all],
                    "interp_runs_s": [round(x, 4) for x in interp_all],
                    "aot_runs_s": [round(x, 4) for x in aot_all],
                    "rust_runs_s": [round(x, 4) for x in rs_all],
                    "c_runs_s": [round(x, 4) for x in c_all],
                }
            )

    md_lines = [
        f"## Redblue JIT/AOT vs Rust/C Baselines — {rb_ver} vs {rustc_ver} vs {cc_ver}",
        "",
        "| Benchmark | `rb run` JIT (median) | `--interpreter` (median) | JIT speedup | `rb build --native` AOT (median) | AOT speedup | `rustc -O` (median) | `cc -O2` (median) | AOT / rustc | AOT / C |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for r in results:
        c_cell = f"{r['c_median_s']:.4f} s" if r["c_median_s"] is not None else "n/a"
        c_ratio = f"**{r['aot_vs_c_x']:.1f}×**" if r["aot_vs_c_x"] is not None else "n/a"
        md_lines.append(
            f"| `{r['name']}` | {r['rb_median_s']:.4f} s | {r['interp_median_s']:.4f} s | "
            f"**{r['jit_vs_interp_x']:.2f}×** | {r['aot_median_s']:.4f} s | "
            f"**{r['aot_vs_interp_x']:.2f}×** | {r['rust_median_s']:.4f} s | {c_cell} | "
            f"**{r['aot_vs_rust_x']:.1f}×** | {c_ratio} |"
        )
    md_text = "\n".join(md_lines) + "\n"
    print(md_text)

    if args.md_out:
        Path(args.md_out).write_text(md_text, encoding="utf-8")
    if args.json_out:
        Path(args.json_out).write_text(
            json.dumps(
                {
                    "rb": rb_ver,
                    "rustc": rustc_ver,
                    "cc": cc_ver,
                    "check": bool(args.check),
                    "speedup_gate_margin": SPEEDUP_GATE_MARGIN,
                    "gate_exemptions": [
                        {
                            "workload": name,
                            "engine": engine,
                            "min_ratio": exemption.min_ratio,
                            "reason": exemption.reason,
                        }
                        for (name, engine), exemption in EXEMPT_GATE_REASONS.items()
                    ],
                    "gate_passes": gate_passes,
                    "gate_skips": gate_skips,
                    "gate_failures": gate_failures,
                    "results": results,
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
    if args.check:
        for passed in gate_passes:
            print(f"GATE PASS: {passed}")
        for skipped in gate_skips:
            print(f"GATE SKIPPED: {skipped}")
        for failure in gate_failures:
            print(f"GATE FAIL: {failure}")
        if gate_failures:
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
