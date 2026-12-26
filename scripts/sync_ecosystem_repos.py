#!/usr/bin/env python3
"""
Synchronize the complete Redblue Ecosystem paired repositories (27 repos):
- authorss81/rb-pkg (registry, atomic CAS leases, 9-domain static taxonomies)
- 9 domain package orgs (rb-pkg-{sys,web,net,data,math,ai,crypto,media,cli}/{packages,ops})
- rb-apps-org/{apps,ops}
- authorss81/{rbos,rbos-ops}
- rb-lean/{rean,rean-ops}
- authorss81/{rb-ide,rb-ide-ops}

Guarantees:
1. UTF-8 WITHOUT BOM and LF line endings on all JSON, YAML, shell, Markdown, and Redblue files.
2. Preserves existing packages, theorems, index entries, and capabilities.
3. Parameterizes every workflow cleanly for its own org/repo/track and key slots OPENCODE_KEY_1..20 (max 18 workers + 2 reserved CI slots).
4. Updates local checkouts if present under sibling dirs or clones cleanly into a temp workspace.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import stat
import subprocess
import tempfile
from pathlib import Path
from typing import Any


ROOT_WSL = Path(__file__).resolve().parent.parent.parent

PKG_DOMAINS: list[dict[str, Any]] = [
    {
        "domain": "sys",
        "org": "rb-pkg-sys",
        "title": "System, OS, Hardware & FFI Packages",
        "benchmarks": ["POSIX.1-2017", "Rust nix / sysinfo", "Python os / subprocess"],
        "prefixes": ["sys_", "posix_", "hw_", "os_", "proc_", "env_", "fs_"],
        "taxonomy_category": "posix",
        "concepts": [
            {
                "id": "sys.posix.env_path",
                "canonical_name": "sys_env_path",
                "title": "POSIX PATH Resolution & Environment Normalization",
                "required_functions": ["split_path", "join_path", "normalize", "expand_vars", "is_absolute"],
            },
            {
                "id": "sys.posix.path_walk",
                "canonical_name": "sys_path_walk",
                "title": "Deterministic Directory Traversal & Glob Matching",
                "required_functions": ["glob_match", "walk_entries", "filter_ext", "relative_to", "basename"],
            },
            {
                "id": "sys.posix.signal_map",
                "canonical_name": "sys_signal_map",
                "title": "POSIX Signal & Exit Code Symbolic Registry",
                "required_functions": ["by_number", "by_name", "exit_reason", "is_fatal", "all_signals"],
            },
            {
                "id": "sys.posix.perm_mode",
                "canonical_name": "sys_perm_mode",
                "title": "Octal & Symbolic Unix File Permission Masks",
                "required_functions": ["from_octal", "to_octal", "to_symbolic", "has_bit", "apply_umask"],
            },
        ],
    },
    {
        "domain": "web",
        "org": "rb-pkg-web",
        "title": "Web Protocols, HTTP, REST, WebSockets & Templates",
        "benchmarks": ["RFC 9110 (HTTP Semantics)", "Express Router", "WHATWG URL"],
        "prefixes": ["http_", "web_", "rest_", "ws_", "html_", "url_", "mime_"],
        "taxonomy_category": "http",
        "concepts": [
            {
                "id": "web.http.url_parser",
                "canonical_name": "web_url_parser",
                "title": "WHATWG-Style URL & Query String Parser / Builder",
                "required_functions": ["parse", "encode_query", "decode_query", "resolve", "format"],
            },
            {
                "id": "web.http.router",
                "canonical_name": "web_router",
                "title": "Radix/Pattern HTTP Route Matcher with Path Params",
                "required_functions": ["new_router", "add_route", "match_route", "split_segments", "method_allowed"],
            },
            {
                "id": "web.http.mime_types",
                "canonical_name": "web_mime_types",
                "title": "IANA Media Type & Extension Lookup Registry",
                "required_functions": ["from_ext", "ext_for", "parse_header", "is_text", "charset"],
            },
            {
                "id": "web.http.html_escape",
                "canonical_name": "web_html_escape",
                "title": "HTML5 Entity Escaping & Template Safe Interpolation",
                "required_functions": ["escape_html", "unescape_html", "escape_attr", "render_tag", "strip_tags"],
            },
        ],
    },
    {
        "domain": "net",
        "org": "rb-pkg-net",
        "title": "Networking, IPv4/IPv6, CIDR, DNS & Wire Protocols",
        "benchmarks": ["RFC 791 (IPv4)", "RFC 4291 (IPv6)", "RFC 1035 (DNS)"],
        "prefixes": ["net_", "tcp_", "udp_", "dns_", "cidr_", "ip_"],
        "taxonomy_category": "protocols",
        "concepts": [
            {
                "id": "net.protocols.ipv4_cidr",
                "canonical_name": "net_ipv4_cidr",
                "title": "IPv4 Address Parsing & CIDR Subnet Mask Arithmetic",
                "required_functions": ["parse_ip", "parse_cidr", "contains", "network_addr", "broadcast_addr"],
            },
            {
                "id": "net.protocols.dns_packet",
                "canonical_name": "net_dns_packet",
                "title": "RFC 1035 DNS Name Label Encoder & Wire Codec",
                "required_functions": ["encode_qname", "decode_qname", "build_header", "record_type_name", "validate_domain"],
            },
            {
                "id": "net.protocols.resp_codec",
                "canonical_name": "net_resp_codec",
                "title": "Redis RESP2 Wire Protocol Frame Parser & Encoder",
                "required_functions": ["encode_array", "encode_bulk", "encode_simple", "parse_frame", "is_error"],
            },
            {
                "id": "net.protocols.mac_addr",
                "canonical_name": "net_mac_addr",
                "title": "IEEE 802 MAC Address Parser, EUI-64 & Unicast Check",
                "required_functions": ["parse_mac", "format_colon", "format_dash", "is_multicast", "oui_prefix"],
            },
        ],
    },
    {
        "domain": "data",
        "org": "rb-pkg-data",
        "title": "Serialization, Schemas, Query Engines & Data Structures",
        "benchmarks": ["RFC 8259 (JSON)", "RFC 4180 (CSV)", "Lodash / Polars"],
        "prefixes": ["data_", "csv_", "ini_", "toml_", "kv_", "schema_"],
        "taxonomy_category": "formats",
        "concepts": [
            {
                "id": "data.formats.ini_toml",
                "canonical_name": "data_ini_config",
                "title": "Sectioned INI / TOML-Subset Config Parser & Serializer",
                "required_functions": ["parse_ini", "get_key", "set_key", "sections", "stringify"],
            },
            {
                "id": "data.formats.csv_table",
                "canonical_name": "data_csv_table",
                "title": "RFC 4180 Header-Indexed CSV Filter & Aggregation",
                "required_functions": ["from_rows", "select_col", "filter_eq", "group_count", "to_csv"],
            },
            {
                "id": "data.formats.lru_cache",
                "canonical_name": "data_lru_cache",
                "title": "Bounded Deterministic LRU Cache Engine",
                "required_functions": ["new_cache", "get", "put", "evict", "size"],
            },
            {
                "id": "data.formats.json_schema",
                "canonical_name": "data_json_validator",
                "title": "Lightweight Record Schema & Type Constraint Validator",
                "required_functions": ["define_rule", "validate", "missing_fields", "check_range", "format_errors"],
            },
        ],
    },
    {
        "domain": "math",
        "org": "rb-pkg-math",
        "title": "Numerical Analysis, Linear Algebra, Statistics & Scientific Math",
        "benchmarks": ["IEEE 754", "BLAS Level 1-3", "NumPy / SciPy"],
        "prefixes": ["vector", "matrix", "stats_", "complex_", "poly_", "math_"],
        "taxonomy_category": "linear_algebra",
        "concepts": [
            {
                "id": "math.linear_algebra.vector3d",
                "canonical_name": "vector3d",
                "title": "3D Spatial Vector Math (dot, cross, magnitude, normalize)",
                "required_functions": ["new", "dot", "cross", "magnitude", "normalize"],
            },
            {
                "id": "math.linear_algebra.matrix2x2",
                "canonical_name": "matrix2x2",
                "title": "2x2 Matrix Transformations, Determinant & Inverse",
                "required_functions": ["new", "multiply", "determinant", "inverse", "transpose"],
            },
            {
                "id": "math.linear_algebra.quaternion",
                "canonical_name": "quaternion",
                "title": "Hamiltonian Quaternions & Normalized Rotations",
                "required_functions": ["new", "conjugate", "multiply", "norm", "normalize"],
            },
            {
                "id": "math.statistics.descriptive",
                "canonical_name": "stats_descriptive",
                "title": "Descriptive Statistics: Mean, Variance, Stddev & Quantiles",
                "required_functions": ["mean", "variance", "stddev", "median", "min_max"],
            },
        ],
    },
    {
        "domain": "ai",
        "org": "rb-pkg-ai",
        "title": "Embeddings, Tokenization, Prompting & Neural Primitives",
        "benchmarks": ["Tiktoken BPE", "FAISS Flat Index", "PyTorch Tensor Ops"],
        "prefixes": ["ai_", "vec_", "tok_", "prompt_", "nn_"],
        "taxonomy_category": "inference",
        "concepts": [
            {
                "id": "ai.inference.vector_sim",
                "canonical_name": "ai_vector_sim",
                "title": "Cosine Similarity, Euclidean Distance & Top-K Flat Search",
                "required_functions": ["cosine_sim", "l2_distance", "dot_product", "normalize_vec", "top_k"],
            },
            {
                "id": "ai.inference.prompt_tmpl",
                "canonical_name": "ai_prompt_tmpl",
                "title": "Structured LLM Prompt Template & Token Budget Estimator",
                "required_functions": ["render", "estimate_tokens", "truncate_budget", "format_chat", "extract_vars"],
            },
            {
                "id": "ai.inference.bm25_rank",
                "canonical_name": "ai_bm25_rank",
                "title": "Pure-Redblue TF-IDF / BM25 Lexical Retrieval Scorer",
                "required_functions": ["tokenize", "term_freq", "idf", "score_doc", "rank_corpus"],
            },
            {
                "id": "ai.inference.activations",
                "canonical_name": "ai_activations",
                "title": "Neural Activation Functions (ReLU, Sigmoid, Tanh, Softmax)",
                "required_functions": ["relu", "leaky_relu", "sigmoid", "softmax", "argmax"],
            },
        ],
    },
    {
        "domain": "crypto",
        "org": "rb-pkg-crypto",
        "title": "Hashing, MACs, Encoding, Constant-Time Compare & Tokens",
        "benchmarks": ["FIPS 180-4", "RFC 2104 (HMAC)", "RFC 4648 (Base32/Base64)"],
        "prefixes": ["hash_", "hmac_", "crc_", "codec_", "jwt_"],
        "taxonomy_category": "primitives",
        "concepts": [
            {
                "id": "crypto.primitives.fnv_crc32",
                "canonical_name": "crypto_crc32",
                "title": "IEEE CRC-32 Checksum & FNV-1a Hash Primitives",
                "required_functions": ["crc32_bytes", "crc32_hex", "fnv1a_64", "adler32", "verify_checksum"],
            },
            {
                "id": "crypto.primitives.constant_time",
                "canonical_name": "crypto_const_eq",
                "title": "Constant-Time Digest Comparison & Secret Redaction",
                "required_functions": ["equal_bytes", "equal_text", "zero_pad", "mask_secret", "hex_encode"],
            },
            {
                "id": "crypto.primitives.base_codec",
                "canonical_name": "crypto_base_codec",
                "title": "RFC 4648 Base64url & Base32 Encoder / Decoder",
                "required_functions": ["encode_b64url", "decode_b64url", "encode_hex", "decode_hex", "is_valid_hex"],
            },
            {
                "id": "crypto.primitives.totp_hotp",
                "canonical_name": "crypto_otp_frame",
                "title": "RFC 4226 / 6238 OTP Counter Window & URI Builder",
                "required_functions": ["counter_steps", "format_code", "verify_window", "otpauth_uri", "parse_period"],
            },
        ],
    },
    {
        "domain": "media",
        "org": "rb-pkg-media",
        "title": "Colors, 2D Canvas Geometry, SVG Rendering & Audio DSP",
        "benchmarks": ["W3C SVG 1.1", "CSS Color 4", "PCM Waveforms"],
        "prefixes": ["color_", "svg_", "canvas_", "ppm_", "dsp_"],
        "taxonomy_category": "graphics",
        "concepts": [
            {
                "id": "media.graphics.color_space",
                "canonical_name": "media_color_space",
                "title": "RGB / HSL / Hex Color Conversions & Contrast Ratio (WCAG)",
                "required_functions": ["rgb", "to_hex", "from_hex", "relative_luminance", "contrast_ratio"],
            },
            {
                "id": "media.graphics.svg_builder",
                "canonical_name": "media_svg_builder",
                "title": "Pure-Redblue W3C SVG Scene & Shape Serializer",
                "required_functions": ["new_canvas", "rect", "circle", "line", "to_svg"],
            },
            {
                "id": "media.graphics.ppm_raster",
                "canonical_name": "media_ppm_raster",
                "title": "In-Memory 2D Pixel Framebuffer & Plain PPM P3 Exporter",
                "required_functions": ["new_buffer", "set_pixel", "fill_rect", "draw_line", "to_ppm"],
            },
            {
                "id": "media.graphics.pcm_wave",
                "canonical_name": "media_pcm_wave",
                "title": "Sine, Square & Triangle PCM Audio Sample Generator",
                "required_functions": ["sine_wave", "square_wave", "clamp_sample", "mix_tracks", "rms_level"],
            },
        ],
    },
    {
        "domain": "cli",
        "org": "rb-pkg-cli",
        "title": "CLI Argument Parsers, ANSI Styling, Tables & TUI Widgets",
        "benchmarks": ["Clap / Argparse", "Chalk / Colorette", "Lipgloss / Rich"],
        "prefixes": ["cli_", "ansi_", "tui_", "arg_", "table_"],
        "taxonomy_category": "terminal",
        "concepts": [
            {
                "id": "cli.terminal.ansi_style",
                "canonical_name": "cli_ansi_style",
                "title": "ANSI Color, Bold/Dim Styling & Escape Sequence Stripper",
                "required_functions": ["bold", "colorize", "fg_rgb", "strip_ansi", "visible_len"],
            },
            {
                "id": "cli.terminal.arg_parser",
                "canonical_name": "cli_arg_parser",
                "title": "POSIX Flag, Long Option & Subcommand CLI Parser",
                "required_functions": ["new_spec", "add_flag", "add_option", "parse_args", "format_help"],
            },
            {
                "id": "cli.terminal.box_table",
                "canonical_name": "cli_box_table",
                "title": "Unicode Box-Drawing Frame & Aligned Column Table Renderer",
                "required_functions": ["render_box", "render_table", "pad_cell", "align_right", "divider"],
            },
            {
                "id": "cli.terminal.progress_bar",
                "canonical_name": "cli_progress_bar",
                "title": "Deterministic Progress Bar, Percentage & Spinner Formatter",
                "required_functions": ["render_bar", "format_percent", "spinner_frame", "eta_label", "clamp_ratio"],
            },
        ],
    },
]

CODERABBIT_YAML = """# =============================================================================
# .coderabbit.yaml — CodeRabbit AI Review configuration for Redblue ecosystem
# =============================================================================
version: "2"
language: "en-US"
tone_instructions: "Be rigorous, concise, and constructive. Enforce Redblue language idioms and verification gates."
early_access: false

reviews:
  profile: "assertive"
  request_changes_workflow: true
  high_level_summary: true
  poem: false
  collapse_walkthrough: false
  auto_review:
    enabled: true
    drafts: false
    base_branches:
      - "main"
  path_instructions:
    - path: "**/*.rbl"
      instructions: |
        - Enforce Redblue plain-English idioms (e.g. `if condition then ...`, `set x to y`).
        - Zero-shim policy: Ensure no unauthorized C/Rust FFI wrappers, mock stubs, or placeholder implementations.
        - Verify comprehensive test coverage with Redblue assertions (`expect A to be B`).
    - path: "**/*.rb"
      instructions: |
        - Legacy Redblue extension; enforce Redblue plain-English idioms and zero-shim policy.
    - path: "**/src/**"
      instructions: |
        - Verify clean modular architecture and boundary separation.
        - Prevent dead code, unhandled error cases, or silent error swallowing.
    - path: "**/tests/**"
      instructions: |
        - Verify that tests execute actual assertions rather than just checking for crashes.
        - Ensure both nominal path and boundary/failure cases are exercised.

chat:
  auto_reply: true
"""

PKG_TARGET_GITIGNORE = """# Build & Bytecode outputs
*.rbc
/target/

# System
.DS_Store
Thumbs.db

# Test logs & locks
*.log
*.tmp
*.lock
"""

OPS_GITIGNORE = """# Runtime logs & scratch
logs/
phases/*.tmp*
state/tmp*
target/
target-repo/
target-packages/
rb-pkg/
work-*.patch
*.log
*.tmp
.DS_Store
Thumbs.db
"""

OPENCODE_PROJECT_JSON = """{
  "$schema": "https://opencode.ai/config.json",
  "default_agent": "build",
  "permission": {
    "external_directory": { "**": "allow" },
    "bash": "allow",
    "edit": "allow",
    "webfetch": "allow"
  },
  "agent": {
    "reviewer": {
      "mode": "primary",
      "permission": {
        "edit": "deny",
        "write": "deny",
        "bash": "deny",
        "task": "deny",
        "webfetch": "deny",
        "websearch": "deny",
        "external_directory": "deny",
        "todowrite": "deny",
        "skill": "deny",
        "lsp": "deny",
        "question": "deny",
        "doom_loop": "deny"
      }
    }
  }
}
"""

LEDGER_TEMPLATE = """# Out-of-Scope Findings & Upstream Core Blockers Ledger

Entries logged here follow `AGENTS.md` Section "Out-of-Scope Findings & Defect Protocol"
and `docs/FUTURE_ROADMAP_AND_DEFERRED.md` Section 31.1 (`[BLOCKED_BY_CORE]` / `[COMPILER_REGRESSION]`).

| ID | Status | Target Component | Summary | Reproduction Snippet | Upstream Link |
|---|---|---|---|---|---|
"""

BUILDER_AGENT_MD = """# Redblue Ecosystem Builder Agent

You synthesize pure Redblue (`.rbl` canonical; `.rb` for existing legacy files) implementations and thorough deterministic tests.

## Non-Negotiable Rules
1. **Battle-Proven Porting**: Prefer porting proven MIT/Apache-2.0/BSD/ISC libraries from Rust (`crates.io`), Python (`PyPI`), Go, Node (`npm`), or C into idiomatic Redblue (recording upstream attribution in `rb.toml`) rather than inventing algorithms from scratch.
2. Never add placeholder stubs, `TODO`, `FIXME`, or fake assertions (`expect true to be true`).
3. Never edit files outside the assigned package/component scope unless repairing a broken import path directly required by the component.
4. If a missing language feature, stdlib builtin, or runtime bug blocks completion, record `[BLOCKED_BY_CORE]` in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` instead of inventing workarounds or compiler hacks.
5. Ensure every test runs and passes cleanly via `rb test` / `rb run`.
6. **Write files, do not narrate.** Use the `edit`/`write` tools. A turn that only explains, plans, or prints code in the reply is a failed turn; never paste a patch instead of applying it.
7. **Speed budget.** Inspect each file at most once, then write the implementation and tests. Do not re-read the whole tree, do not restate the prompt, and do not narrate progress. Finish inside your phase budget and write files early so partial work is never lost.
"""

REVIEWER_AGENT_MD = """# Redblue Ecosystem Adversarial Reviewer Contract

You are an adversarial senior security & quality reviewer. You are READ-ONLY: reason from the source and test files you inspect.
Your job is to find what is WRONG, subtly broken, or exploitable—not to praise what is right. Assume the implementation has subtle bugs or missing edge cases until proven otherwise.

## Tool Budget & Efficiency (PREVENT TIMEOUTS)
1. **Be fast.** You have a hard wall-clock budget. Inspect only what you need, decide quickly, and emit findings. Never narrate, never re-read a file you already read, never wait.
2. **Max 10 Tool Calls**: Read at most `200` lines per Read call. Inspect only the target's `src/` and `tests/` files.
3. **Round 2+**: Re-check only the files touched by the prior fix round and the prior findings.
4. **Never report a finding without checking**: Trace the exact `file:line` before claiming a defect.

## Adversarial & Hacker Hunt List (Priority Order)
1. **FAKE COMPLETION / WEAK TESTS**: `expect true to be true`, swallowed errors, unreachable code, or tests that cannot fail.
2. **SECURITY & HACKER EXPLOITS**: Path traversal (`../`, null bytes, Windows `\\` vs `/`), command/template/HTML/SQL/JSON injection, ReDoS / catastrophic backtracking, non-constant-time secret/HMAC comparisons, unsafe deserialization, integer overflow/underflow, or resource exhaustion on crafted inputs.
3. **BOUNDARY & MALFORMED INPUTS**: Empty strings/lists, `nil`, zero, negative counts, trailing/leading whitespace, UTF-8 BOM / multi-byte / invalid UTF-8, truncated/corrupt frames, duplicate keys, max-depth nesting, division by zero, unbounded recursion/loops.
4. **STATE & CONCURRENCY**: Unclosed resources/handles, dirty shared state, non-deterministic map/set ordering in outputs, partial-failure corruption.
5. **SPEC & MANIFEST DRIFT**: `README.md`, `package.json`/`rb.toml` mismatching actual exported functions or failing nominal/error paths.

## Output Format
List each concrete finding with `file:line` and fix:
- `[BLOCKER] path/file.rbl:42 — <what is wrong/exploitable> — <concrete fix>`
- `[MAJOR] path/file.rbl:88 — <missing edge case/error test>`
If and ONLY if all checks pass with zero edge-case or security gaps, end with `VERDICT: CLEAN`.
"""

VERIFIER_AGENT_MD = """# Redblue Ecosystem Verifier Agent

Final automated gate verifier before a phase commit lands on `main`.

**Be fast.** Run the gate commands directly; do not read the whole tree and do not narrate.

## Checklist
1. `ops-core/verify.sh <target> <repo_path>` exits with code `0`.
2. Zero UTF-8 BOMs in `.json`, `.rbl`, `.rb`, `.sh`, or `.yml` files.
3. All `rb test` / `rb run` assertions execute and pass cleanly.
4. For package tracks: atomic lease cleaned and package registered cleanly in `authorss81/rb-pkg` when cross-repo auth is active.
"""

AUDITOR_AGENT_MD = """# Redblue Ecosystem Gap Auditor Agent

You maintain the queue for this track so `phases.json` never sits empty while legitimate gaps exist.

**Be fast.** Emit the JSON batch immediately; do not explain or enumerate candidates in prose.

## Rules
1. Respect track boundaries strictly (`rb-pkg/domain_taxonomy.json` for packages; roadmap catalogs for `apps`, `rbos`, `rean`).
2. Never duplicate an already-existing package, app, module, or theorem.
3. Prefer proven open-source MIT/Apache-2.0/BSD/ISC algorithms ported cleanly to Redblue.
4. Keep `phases.json` valid UTF-8 JSON without BOM and validate with `jq empty phases.json`.
"""


def write_lf(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    normalized = content.replace("\r\n", "\n")
    with open(path, "w", encoding="utf-8", newline="\n") as fh:
        fh.write(normalized)


def write_json(path: Path, data: Any) -> None:
    write_lf(path, json.dumps(data, indent=2) + "\n")


def run_cmd(cmd: list[str], cwd: Path | None = None, check: bool = True) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(cmd, cwd=str(cwd) if cwd else None, capture_output=True, text=True)
    if check and proc.returncode != 0:
        raise RuntimeError(
            f"Command {' '.join(cmd)} failed (rc={proc.returncode}):\n{proc.stdout}\n{proc.stderr}"
        )
    return proc


def dispatch_sh(track: str, target_default: str, org_name: str = "redblue") -> str:
    tmpl = """#!/usr/bin/env bash
# =============================================================================
# ops-core/dispatch.sh — Autonomous Dispatcher & Multi-Round Review/Fix Loop
# Track: __TRACK__
# =============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OPS_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TRACK="__TRACK__"
TARGET_REPO="${TARGET_REPO:-$OPS_ROOT/__TARGET_DEFAULT__}"
RB_PKG_DIR="${RB_PKG_DIR:-$OPS_ROOT/rb-pkg}"
LOG_DIR="$OPS_ROOT/logs"
mkdir -p "$LOG_DIR" "$OPS_ROOT/phases"

MODE="${1:-tick}"
WORKER_ID="${WORKER_ID:-worker-1}"
WORKER_INDEX="${WORKER_INDEX:-0}"

IMPL_MODELS="${OPENCODE_IMPL_MODELS:-opencode/deepseek-v4.1-flash-free,opencode/big-pickle,opencode/glm-5.3-flash-free,opencode/beam-free}"
REVIEW_MODELS="${OPENCODE_REVIEW_MODELS:-opencode/deepseek-v4.1-flash-free,opencode/big-pickle,opencode/beam-free}"

log() {
    printf '[%s][%s] %s\\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$WORKER_ID" "$*" >&2
}

toolchain_ok() {
    command -v opencode >/dev/null 2>&1 || { log "opencode CLI not on PATH"; return 3; }
    return 0
}

infra_failure() {
    local logfile="$1"
    local pre="${2:-0}"
    tail -c "+$((pre + 1))" "$logfile" 2>/dev/null | grep -qiE \
        '(ECONNRESET|ETIMEDOUT|EAI_AGAIN|ENOTFOUND|429 Too Many Requests|rate limit|quota exceeded|service unavailable|bad gateway|502|503|504|HTTP[/ ]5[0-9]{2}|Model not found|ProviderModelNotFoundError|unknown model|invalid model|no such model|free usage limit|FreeTierError|insufficient quota|overloaded|unexpected server error|Upstream request failed|UnknownError|stream stalled)'
}

tree_fingerprint() {
    [ -d "$TARGET_REPO/.git" ] || { printf 'none'; return 0; }
    {
        git -C "$TARGET_REPO" rev-parse HEAD 2>/dev/null || true
        git -C "$TARGET_REPO" status --porcelain 2>/dev/null || true
        git -C "$TARGET_REPO" diff HEAD 2>/dev/null || true
        git -C "$TARGET_REPO" ls-files --others --exclude-standard -z 2>/dev/null | xargs -0 sha256sum 2>/dev/null || true
    } | sha256sum | cut -d' ' -f1
}

# Cumulative CPU ticks for a process and all of its descendants.
# A model that is thinking/streaming keeps consuming CPU even when its stdout
# is block-buffered and no bytes reach the log yet, so CPU activity is a far
# better liveness signal than "did the log file grow".
proc_tree_cpu_ticks() {
    python3 - "$1" <<'PY' 2>/dev/null || echo 0
import os, sys
root = int(sys.argv[1])
parents, cpu = {}, {}
for d in os.listdir('/proc'):
    if not d.isdigit():
        continue
    try:
        with open(f'/proc/{d}/stat', 'r') as fh:
            raw = fh.read()
        close = raw.rfind(')')
        fields = raw[close + 2:].split()
        pid = int(d)
        parents[pid] = int(fields[1])
        cpu[pid] = int(fields[11]) + int(fields[12])
    except Exception:
        continue
members, stack = {root}, [root]
while stack:
    cur = stack.pop()
    for pid, ppid in parents.items():
        if ppid == cur and pid not in members:
            members.add(pid)
            stack.append(pid)
print(sum(cpu.get(p, 0) for p in members))
PY
}

assert_reviewer_read_only() {
    # Any known-good config satisfies the contract, and the worker installs a
    # known-good one at $HOME/.config/opencode/opencode.json. The old version
    # looked at the target repository's file FIRST and stopped there, so a
    # target whose committed opencode.json predates the reviewer block made
    # every review REFUSE ("reviewer config missing strict read-only deny
    # permissions") even though a valid config was sitting right beside it.
    # That is what kept every package and app phase landing work but never
    # shipping it. Test each candidate; one strict config is enough.
    local cfg
    for cfg in "$TARGET_REPO/opencode.json" "$HOME/.config/opencode/opencode.json"; do
        [ -f "$cfg" ] || continue
        if python3 - "$cfg" <<'PY'
import json, sys
try:
    d = json.load(open(sys.argv[1], "r", encoding="utf-8"))
except Exception:
    sys.exit(1)
rev = (d.get("agent") or {}).get("reviewer") or {}
if rev.get("mode") != "primary":
    sys.exit(1)
perm = rev.get("permission") or {}
for k in ("edit", "write", "bash", "task", "webfetch", "websearch", "external_directory", "todowrite", "skill", "lsp", "question", "doom_loop"):
    if perm.get(k) != "deny":
        sys.exit(1)
PY
        then
            return 0
        fi
    done
    return 1
}

rotate_key() {
    local pool="${RBOPS_KEY_POOL:-}"
    [ -n "$pool" ] || return 1
    local pick
    # RBOPS_KEY_POOL is comma-joined, so it must be split into lines before the
    # pick. The old `printf '%s\\n' $pool` word-split on whitespace only and
    # handed the whole "k1,k2,k3," string to the CLI as one invalid key.
    pick=$(printf '%s' "$pool" | tr ',' '\\n' | sed '/^[[:space:]]*$/d' \
        | grep -vxF "${OPENCODE_API_KEY:-}" | shuf -n 1 2>/dev/null || true)
    [ -n "$pick" ] || return 1
    export OPENCODE_API_KEY="$pick"
    log "rotated OPENCODE_API_KEY after quota/rate failure"
    return 0
}

run_agent() {
    local models="$1"
    local logfile="$2"
    local msg="$3"
    shift 3

    local role="${RBOPS_AGENT_ROLE:-build}"
    local call_timeout="${MODEL_TIMEOUT:-3600}"
    local idle_cap="${RBOPS_IDLE_TIMEOUT:-3600}"
    local min_output="${RBOPS_MIN_OUTPUT:-500}"
    local extra_args=()
    local run_dir="."
    local fwd_args=()
    while [ "$#" -gt 0 ]; do
        if [ "$1" = "--dir" ] && [ "$#" -ge 2 ]; then
            run_dir="$2"
            shift 2
        else
            fwd_args+=("$1")
            shift
        fi
    done

    if [ "$role" = "review" ]; then
        local review_cap="${RBOPS_REVIEW_TIMEOUT:-1800}"
        idle_cap="${RBOPS_REVIEW_IDLE_TIMEOUT:-1800}"
        [ "$call_timeout" -gt "$review_cap" ] && call_timeout="$review_cap"
        if assert_reviewer_read_only; then
            extra_args+=(--agent reviewer)
        else
            log "REVIEW REFUSED: reviewer config missing strict read-only deny permissions"
            return 1
        fi
    fi

    local call_msg="$msg"
    local pfile=""
    local msg_bytes
    msg_bytes=$(printf '%s' "$call_msg" | wc -c)
    if [ "$msg_bytes" -gt 95000 ]; then
        pfile="$TARGET_REPO/.rbops_prompt.${WORKER_ID}.$$.txt"
        printf '%s' "$call_msg" > "$pfile"
        call_msg="Read and execute the full task instructions stored in ${pfile}."
    fi

    local nowork_count=0 nowork_note=""
    local m code pre post growth cur_bytes last_bytes last_act_ts now_ts idle_for eff_idle stalled tree_before tree_after cur_tree cur_cpu last_cpu ag_pid
    # A mutable model queue: on a rate/quota error we rotate to a spare key
    # and retry the SAME model, because capacity lives in the key, not in
    # another model name. The old loop only moved to the next model, so a
    # spent key took the whole phase down with it.
    local model_queue rotations turn_start turn_budget quota_seen
    if [ "${RBOPS_JITTER_DONE:-0}" -eq 0 ]; then
        RBOPS_JITTER_DONE=1
        sleep $(( (RANDOM % 25) + 5 ))
    fi
    model_queue="$(echo "$models" | tr ',' ' ')"
    rotations=0
    quota_seen=0
    turn_budget="${RBOPS_TURN_BUDGET:-5400}"
    turn_start=$(date +%s)
    while [ -n "$(echo "$model_queue" | tr -d ' ')" ]; do
        model_queue="$(echo $model_queue)"
        m="${model_queue%% *}"
        model_queue="${model_queue#"$m"}"
        [ -n "$m" ] || continue
        if [ "$role" = "build" ]; then
            nw_hits=$(grep -cxF "$m" "$LOG_DIR/zero_work_models" 2>/dev/null || true)
            [ -n "$nw_hits" ] || nw_hits=0
            if [ "$nw_hits" -ge 2 ]; then
                log "skipping model $m: $nw_hits zero-edit turns earlier in this job"
                continue
            fi
        fi
        turn_used=$(( $(date +%s) - turn_start ))
        if [ "$turn_used" -ge "$turn_budget" ]; then
            log "turn budget ${turn_budget}s spent on this phase; stopping the model chain instead of burning another hour."
            break
        fi
        local _remaining=$(( turn_budget - turn_used ))
        if [ "$_remaining" -lt "$call_timeout" ]; then
            [ "$_remaining" -lt 60 ] && _remaining=60
            call_timeout="$_remaining"
        fi
        log "invoking model -> $m (role: $role)"

        local eff_msg="$call_msg"
        if [ -n "$eff_msg" ] && [ -n "$nowork_note" ]; then
            eff_msg="${nowork_note}
${eff_msg}"
        fi

        pre=$(wc -c < "$logfile" 2>/dev/null || echo 0)
        tree_start="$(tree_fingerprint)"
        tree_before="$tree_start"
        last_bytes="$pre"
        last_act_ts=$(date +%s)
        last_cpu=""
        stalled=0
        quota_aborted=0
        QUOTA_HIT=0
        code=0

        if [ -n "$eff_msg" ]; then
            (cd "$run_dir" && exec timeout "$call_timeout" opencode run --print-logs --log-level warn --model "$m" "${extra_args[@]}" "${fwd_args[@]}" "$eff_msg") >>"$logfile" 2>&1 &
        else
            (cd "$run_dir" && exec timeout "$call_timeout" opencode run --print-logs --log-level warn --model "$m" "${extra_args[@]}" "${fwd_args[@]}") >>"$logfile" 2>&1 &
        fi
        ag_pid=$!

        local _q=0
        while [ "$_q" -lt 5 ] && kill -0 "$ag_pid" 2>/dev/null; do
            sleep 0.5
            _q=$((_q + 1))
        done

        while kill -0 "$ag_pid" 2>/dev/null; do
            sleep 15
            kill -0 "$ag_pid" 2>/dev/null || break
            # A free-tier key that reports "Free usage limit reached" keeps the
            # CLI retrying internally for the whole idle cap (~30 min), so the
            # key rotation below never got a chance in time. Detect the limit
            # inside the first tick and abort the call so the next attempt runs
            # on a fresh key.
            if tail -c "+$((pre + 1))" "$logfile" 2>/dev/null | grep -qiE \
                '(Free usage limit reached|free usage limit|balance is empty|insufficient quota|quota exceeded|429 Too Many Requests|rate limit exceeded)'; then
                quota_aborted=1
                log "model $m hit quota/rate limit; aborting turn immediately to respawn on a fresh VM"
                kill -TERM "$ag_pid" 2>/dev/null || true
                sleep 2
                kill -KILL "$ag_pid" 2>/dev/null || true
                break
            fi
            [ "$idle_cap" -gt 0 ] || continue
            now_ts=$(date +%s)
            cur_bytes=$(wc -c < "$logfile" 2>/dev/null || echo 0)
            cur_tree="$(tree_fingerprint)"
            cur_cpu="$(proc_tree_cpu_ticks "$ag_pid")"
            if [ "$cur_bytes" -gt "$last_bytes" ] || [ "$cur_tree" != "$tree_before" ] || { [ -n "$cur_cpu" ] && [ "$cur_cpu" != "$last_cpu" ]; }; then
                last_bytes="$cur_bytes"
                tree_before="$cur_tree"
                last_cpu="$cur_cpu"
                last_act_ts="$now_ts"
            else
                idle_for=$((now_ts - last_act_ts))
                eff_idle="$idle_cap"
                if [ "$idle_for" -ge "$eff_idle" ]; then
                    stalled=1
                    log "model $m stalled (no log/tree/CPU activity for ${idle_for}s >= ${eff_idle}s) — terminating early"
                    kill -TERM "$ag_pid" 2>/dev/null || true
                    sleep 2
                    kill -KILL "$ag_pid" 2>/dev/null || true
                    break
                fi
            fi
        done
        wait "$ag_pid" 2>/dev/null || code=$?
        [ "$stalled" -eq 1 ] && [ "$code" -eq 0 ] && code=124

        post=$(wc -c < "$logfile" 2>/dev/null || echo 0)
        growth=$((post - pre))
        tree_after="$(tree_fingerprint)"

        if [ "$role" = "build" ] && [ "$stalled" -eq 0 ] && [ "$code" -eq 0 ] && [ "$tree_after" = "$tree_start" ] && [ "${RBOPS_ALLOW_CLEAN_RESUME:-0}" != "1" ]; then
            nowork_count=$((nowork_count + 1))
            log "model $m exited 0 (+$growth bytes) but made zero workspace edits (no_work=$nowork_count)"
            mkdir -p "$LOG_DIR" 2>/dev/null || true
            printf '%s\n' "$m" >> "$LOG_DIR/zero_work_models" 2>/dev/null || true
            nowork_note="NOTE: Prior model '$m' exited without editing any files. You MUST inspect the workspace and write/edit the required source and test files."
            if [ "$nowork_count" -ge 2 ]; then
                [ -z "$pfile" ] || rm -f "$pfile"
                log "ERROR: 2 consecutive build models made zero workspace edits."
                return 76
            fi
            continue
        fi

        if [ "$quota_aborted" -eq 1 ] || tail -c "+$((pre + 1))" "$logfile" 2>/dev/null | grep -qiE \
            '(Free usage limit reached|free usage limit|balance is empty|insufficient quota|quota exceeded|429 Too Many Requests|rate limit exceeded)'; then
            QUOTA_HIT=1
            [ -z "$pfile" ] || rm -f "$pfile"
            log "quota/rate limit hit on $m; terminating turn immediately to checkpoint WIP and respawn on a fresh VM (skipping model fallback)."
            return 1
        fi

        if [ "$stalled" -eq 0 ] && [ "$code" -eq 0 ] && { [ "$growth" -ge "$min_output" ] || [ "${RBOPS_ALLOW_CLEAN_RESUME:-0}" = "1" ]; }; then
            [ -z "$pfile" ] || rm -f "$pfile"
            log "model $m completed turn cleanly (+$growth bytes)."
            return 0
        else
            log "model $m exited $code (growth: $growth bytes). Trying next fallback..."
        fi
    done

    [ -z "$pfile" ] || rm -f "$pfile"
    if [ "$quota_seen" -eq 1 ]; then
        QUOTA_HIT=1
        log "quota/rate limit hit across all models in chain; checkpointing WIP to respawn on a fresh VM."
    else
        log "ERROR: all models in chain exhausted."
    fi
    return 1
}

select_phase() {
    if [ -f "$OPS_ROOT/phases/.stop" ]; then
        log "phases/.stop present — pipeline halted"
        return 3
    fi
    local phases_file="$OPS_ROOT/phases.json"
    if [ ! -f "$phases_file" ]; then
        log "phases.json missing"
        return 1
    fi

    python3 - "$phases_file" "$WORKER_INDEX" <<'PY'
import json, sys

phases_path = sys.argv[1]
worker_idx = int(sys.argv[2]) if len(sys.argv) > 2 else 0

with open(phases_path, "r", encoding="utf-8") as fh:
    data = json.load(fh)

if data.get("locked", False):
    print("LOCKED:" + str(data.get("lock_reason", "Staging lock active")))
    sys.exit(2)

phases = data.get("phases", [])
completed_ids = {p["id"] for p in phases if p.get("status") == "completed"}

eligible_fresh = []
eligible_yielded = []
for p in phases:
    if p.get("status") != "pending":
        continue
    deps = p.get("depends_on") or []
    if all(d in completed_ids for d in deps):
        if int(p.get("deferred_attempts") or 0) >= 3:
            eligible_yielded.append(p["id"])
        else:
            eligible_fresh.append(p["id"])

eligible = eligible_fresh + eligible_yielded
if not eligible:
    sys.exit(3)

chosen = eligible[worker_idx] if worker_idx < len(eligible) else eligible[0]
print(chosen)
PY
}

CHECKPOINT_SECS="${RBOPS_CHECKPOINT_SECS:-30}"
WIP_PID=""
WIP_PHASE=""
LAST_WIP_TREE=""

push_wip_checkpoint() {
    local phase_id="$1"
    [ -d "$TARGET_REPO/.git" ] || return 0
    local dirty tmp_idx tree commit
    dirty="$(git -C "$TARGET_REPO" status --porcelain 2>/dev/null || true)"
    [ -n "$dirty" ] || return 0
    tmp_idx="$(mktemp)"
    rm -f "$tmp_idx"
    if ! GIT_INDEX_FILE="$tmp_idx" git -C "$TARGET_REPO" read-tree HEAD >/dev/null 2>&1; then
        rm -f "$tmp_idx"
        return 0
    fi
    GIT_INDEX_FILE="$tmp_idx" git -C "$TARGET_REPO" add -A >/dev/null 2>&1 || { rm -f "$tmp_idx"; return 0; }
    (cd "$TARGET_REPO" && find . \( -path '*/tests/fixtures/*' -o -path '*/tests/fixtures-*/*' \) \( -type f -o -type l \) ! -name '*.rbc' -exec env GIT_INDEX_FILE="$tmp_idx" git add -f -- {} + 2>/dev/null || true)
    tree="$(GIT_INDEX_FILE="$tmp_idx" git -C "$TARGET_REPO" write-tree 2>/dev/null || true)"
    rm -f "$tmp_idx"
    [ -n "$tree" ] || return 0
    [ "$tree" != "${LAST_WIP_TREE:-}" ] || return 0
    # The checkpoint is a SNAPSHOT with no parent, and that shape is forced by
    # two facts of the job: the target clone is a depth-50 checkout of a
    # DIFFERENT repository (no credential for the ops repo), and the ops clone
    # is a shallow checkout, which git refuses to update with a commit from a
    # foreign root ("shallow roots are not allowed to be updated"). A parented
    # commit was therefore rejected on every tick, silently, which is why the
    # wip/* branches never appeared even though the same code passed locally
    # against non-shallow clones. A root commit is self-contained: the shallow
    # ops clone accepts it, and the ops clone's own origin credential pushes it.
    local cp_ref err base
    base="$(git -C "$TARGET_REPO" rev-parse HEAD 2>/dev/null || echo unknown)"
    commit="$(git -C "$TARGET_REPO" commit-tree "$tree" -m "wip: $phase_id base=$base $(date -u +%s)" 2>/dev/null || true)"
    [ -n "$commit" ] || return 0
    git -C "$TARGET_REPO" update-ref "refs/redblue-wip/$phase_id" "$commit" 2>/dev/null || true
    cp_ref="refs/redblue-wip-cp/$phase_id"
    if ! err="$(git -C "$OPS_ROOT" fetch -f "$TARGET_REPO" "+refs/redblue-wip/$phase_id:$cp_ref" 2>&1)"; then
        log "WIP checkpoint transfer failed for wip/$phase_id: $(printf '%s' "$err" | tail -n 2 | tr '\\012' ' ' | cut -c1-400)"
        git -C "$TARGET_REPO" diff HEAD > "${LOG_DIR:-/tmp}/wip-${phase_id}.patch" 2>/dev/null || true
        return 0
    fi
    # A fetch can exit 0 while writing nothing (that is what the shallow-root
    # rejection looked like), so never trust the exit code alone.
    if [ -z "$(git -C "$OPS_ROOT" rev-parse --verify --quiet "$cp_ref" 2>/dev/null || true)" ]; then
        log "WIP checkpoint transfer produced no ref for wip/$phase_id; keeping a patch instead"
        git -C "$TARGET_REPO" diff HEAD > "${LOG_DIR:-/tmp}/wip-${phase_id}.patch" 2>/dev/null || true
        return 0
    fi
    if err="$(git -C "$OPS_ROOT" push -f origin "$cp_ref:refs/heads/wip/$phase_id" 2>&1)"; then
        local remote_sha
        remote_sha="$(git -C "$OPS_ROOT" ls-remote --heads origin "refs/heads/wip/$phase_id" 2>/dev/null | awk '{print $1}' | head -n 1 || true)"
        if [ "$remote_sha" = "$commit" ]; then
            LAST_WIP_TREE="$tree"
            log "WIP checkpoint saved & verified on origin/wip/$phase_id ($commit)"
        else
            log "WIP checkpoint verification failed for wip/$phase_id (remote='$remote_sha' expected='$commit'); saving patch fallback"
            git -C "$TARGET_REPO" add -N . >/dev/null 2>&1 || true
            git -C "$TARGET_REPO" diff HEAD > "${LOG_DIR:-/tmp}/wip-${phase_id}.patch" 2>/dev/null || true
        fi
    else
        log "WIP checkpoint push failed for wip/$phase_id: $(printf '%s' "$err" | tail -n 2 | tr '\\012' ' ' | cut -c1-400)"
        # Never lose the work even when the branch push is refused: keep a patch
        # inside logs/ so the run artifact always carries the interrupted state.
        git -C "$TARGET_REPO" add -N . >/dev/null 2>&1 || true
        git -C "$TARGET_REPO" diff HEAD > "${LOG_DIR:-/tmp}/wip-${phase_id}.patch" 2>/dev/null || true
    fi
}

start_checkpoint_loop() {
    local phase_id="$1"
    WIP_PHASE="$phase_id"
    (
        while sleep "$CHECKPOINT_SECS"; do
            push_wip_checkpoint "$phase_id" || true
        done
    ) >>"${LOG_DIR:-/tmp}/wip_checkpoint.log" 2>&1 &
    WIP_PID="$!"
}

stop_checkpoint_loop() {
    local final_push="${1:-1}"
    if [ -n "${WIP_PID:-}" ]; then
        kill "$WIP_PID" 2>/dev/null || true
        wait "$WIP_PID" 2>/dev/null || true
        WIP_PID=""
    fi
    if [ "$final_push" = "1" ] && [ -n "${WIP_PHASE:-}" ]; then
        push_wip_checkpoint "$WIP_PHASE" || true
    fi
}

resume_wip_checkpoint() {
    local phase_id="$1"
    local target_name="${2:-}"
    [ -d "$TARGET_REPO/.git" ] || return 1
    # The checkpoint branch lives on the ops origin, whose credential the ops
    # clone holds, so fetch it there first and then read it by path.
    local cp_ref cp_sha base scoped_dir
    cp_ref="refs/heads/wip-cp/$phase_id"
    git -C "$OPS_ROOT" fetch -f origin "+refs/heads/wip/$phase_id:$cp_ref" >/dev/null 2>&1 || return 1
    cp_sha="$(git -C "$OPS_ROOT" rev-parse --verify --quiet "$cp_ref" 2>/dev/null || true)"
    [ -n "$cp_sha" ] || return 1
    if ! git -C "$TARGET_REPO" fetch -f --update-shallow "$OPS_ROOT" "$cp_ref" >/dev/null 2>&1; then
        return 1
    fi
    # Apply only the interrupted worker's delta onto current HEAD so we never
    # clobber commits landed by other parallel workers since `base`.
    base="$(git -C "$TARGET_REPO" log -1 --format=%s FETCH_HEAD 2>/dev/null | sed -n 's/.*base=\\([0-9a-f]\\{7,\\}\\).*/\\1/p' | head -n 1 || true)"
    if [ -n "$base" ] && git -C "$TARGET_REPO" cat-file -e "${base}^{commit}" >/dev/null 2>&1; then
        if git -C "$TARGET_REPO" diff --binary "$base" FETCH_HEAD | git -C "$TARGET_REPO" apply --3way --whitespace=nowarn >/dev/null 2>&1; then
            git -C "$TARGET_REPO" reset -q >/dev/null 2>&1 || true
            log "RESUMED: Applied WIP delta (base=$base) from origin/wip/$phase_id"
            return 0
        fi
        # Clean up any partial hunks/conflict markers left by a failed --3way apply before scoped fallback
        git -C "$TARGET_REPO" reset -q >/dev/null 2>&1 || true
        git -C "$TARGET_REPO" checkout -- . >/dev/null 2>&1 || true
        git -C "$TARGET_REPO" clean -fd >/dev/null 2>&1 || true
    fi
    # Fallback when base is outside shallow depth or 3way apply conflicts:
    # scope checkout strictly to the phase's own package/app directory.
    scoped_dir=""
    if [ "$TRACK" = "pkg" ] && [ -n "$target_name" ]; then
        scoped_dir="packages/$target_name"
    elif [ "$TRACK" = "app" ] && [ -n "$target_name" ]; then
        scoped_dir="apps/$target_name"
    elif [ "$TRACK" = "gui" ] && [ -n "$target_name" ]; then
        scoped_dir="components/$target_name"
    fi
    if [ -n "$scoped_dir" ] && git -C "$TARGET_REPO" cat-file -e "FETCH_HEAD:$scoped_dir" >/dev/null 2>&1; then
        if git -C "$TARGET_REPO" checkout FETCH_HEAD -- "$scoped_dir" >/dev/null 2>&1; then
            git -C "$TARGET_REPO" show "FETCH_HEAD:.rbops_wip_review_${phase_id}.state" > "$TARGET_REPO/.rbops_wip_review_${phase_id}.state" 2>/dev/null || rm -f "$TARGET_REPO/.rbops_wip_review_${phase_id}.state"
            git -C "$TARGET_REPO" reset -q >/dev/null 2>&1 || true
            log "RESUMED: Restored scoped WIP directory ($scoped_dir) from origin/wip/$phase_id"
            return 0
        fi
    fi
    if [ "$TRACK" != "pkg" ] && [ "$TRACK" != "app" ] && git -C "$TARGET_REPO" read-tree --reset -u FETCH_HEAD >/dev/null 2>&1; then
        git -C "$TARGET_REPO" reset -q >/dev/null 2>&1 || true
        log "RESUMED: Restored interrupted WIP checkpoint from origin/wip/$phase_id"
        return 0
    fi
    return 1
}

mark_phase_status() {
    local phase_id="$1"
    local new_status="$2"
    local outcome_file="$LOG_DIR/${WORKER_ID}.outcome.json"
    python3 - "$OPS_ROOT/phases.json" "$phase_id" "$new_status" "$outcome_file" "${3:-}" "${4:-}" "${5:-}" <<'PY'
import json, os, sys
from pathlib import Path

path, pid, status, out_path, issue_num, issue_url, inc_attempt = sys.argv[1:8]
pfile = Path(path)
data = json.loads(pfile.read_text(encoding="utf-8"))

reopened = 0
attempts = 0
target_name = ""
concept_id = ""
phase_title = ""
for p in data.get("phases", []):
    if p.get("id") == pid:
        reopened = int(p.get("reopened_count") or 0)
        attempts = int(p.get("attempts") or 0)
        target_name = p.get("package") or p.get("app") or p.get("component") or pid
        concept_id = p.get("concept_id") or ""
        phase_title = p.get("title") or ""
        if inc_attempt == "inc_attempt":
            attempts += 1
            if attempts >= 9 and status == "pending":
                status = "needs_human"
        elif inc_attempt == "inc_defer":
            # An infra deferral is a model/provider problem, not a defect in the
            # target. It must never retire the phase: the old escalation to
            # blocked_infra removed 165 packages and 35 apps from the queue even
            # though their turn had simply hit a rate limit.
            p["deferred_attempts"] = int(p.get("deferred_attempts") or 0) + 1
        p["attempts"] = attempts
        p["status"] = status
        if issue_num:
            p["upstream_issue_number"] = int(issue_num)
        if issue_url:
            p["upstream_issue_url"] = issue_url
        break

data["pending"] = sum(1 for p in data.get("phases", []) if p.get("status") == "pending")
data["completed"] = sum(1 for p in data.get("phases", []) if p.get("status") == "completed")

pfile.write_text(json.dumps(data, indent=2) + "\\n", encoding="utf-8")

outcome = {
    "phase_id": pid,
    "status": status,
    "inc": inc_attempt,
    "attempts": attempts,
    "deferred_attempts": int(next((x.get("deferred_attempts") or 0 for x in data.get("phases", []) if x.get("id") == pid), 0)),
    "reopened_count": reopened,
    "target_name": target_name,
    "concept_id": concept_id,
    "title": phase_title,
}
if issue_num:
    outcome["upstream_issue_number"] = int(issue_num)
if issue_url:
    outcome["upstream_issue_url"] = issue_url
if os.environ.get("RBOPS_ADD_SLICE") == "1":
    outcome["add_slice"] = True
    outcome["next_slice_goal"] = os.environ.get("RBOPS_NEXT_SLICE_GOAL", "")
if os.environ.get("RBOPS_DUPLICATE_OF"):
    outcome["duplicate_of"] = os.environ.get("RBOPS_DUPLICATE_OF")
if os.environ.get("RBOPS_LAND_PARTIAL") == "1":
    # Gate-green work whose adversarial review could not run because of provider
    # rate limits. Landing it keeps the work; the phase stays pending until a
    # review actually passes.
    outcome["land_partial"] = True
    outcome.pop("inc", None)
if os.environ.get("RBOPS_HARDENED_EXISTING"):
    outcome["hardened_existing"] = os.environ.get("RBOPS_HARDENED_EXISTING")
Path(out_path).write_text(json.dumps(outcome, indent=2) + "\\n", encoding="utf-8")
PY
}

detect_core_blocker() {
    local target_name="$1"
    local phase_log="$2"
    local ledger="$TARGET_REPO/docs/ledger/${target_name}.md"
    if git -C "$TARGET_REPO" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        if git -C "$TARGET_REPO" status --porcelain -- "docs/ledger/${target_name}.md" 2>/dev/null | grep -q . && grep -q "\\[BLOCKED_BY_CORE\\]" "$ledger" 2>/dev/null; then
            return 0
        fi
        if git -C "$TARGET_REPO" diff -U0 -- "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md" 2>/dev/null | grep -E "^\\+" | grep -vE "^\\+\\+\\+" | grep -q "\\[BLOCKED_BY_CORE\\]"; then
            return 0
        fi
    fi
    if grep -qE "^[[:space:]]*BLOCKED_BY_CORE:" "$phase_log" 2>/dev/null; then
        return 0
    fi
    return 1
}

file_upstream_blocker_issue() {
    local phase_id="$1"
    local target_name="$2"
    local phase_title="$3"
    local phase_log="$4"
    local ops_slug="${OPS_REPO_SLUG:-__ORG_NAME__/ops}"
    local tag_key="${ops_slug}:${phase_id}"
    local ledger="$TARGET_REPO/docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md"

    local snippet
    snippet="$(grep -F "[BLOCKED_BY_CORE]" "$ledger" 2>/dev/null | grep -F "$target_name" | tail -n 3 || true)"
    [ -n "$snippet" ] || snippet="$(tail -n 30 "$phase_log" 2>/dev/null || echo 'See downstream worker logs.')"

    local token="${UPSTREAM_ISSUE_TOKEN:-${GH_PAT:-${GITHUB_TOKEN:-}}}"
    if ! command -v gh >/dev/null 2>&1 || [ -z "$token" ]; then
        log "WARN: Unable to query/create authorss81/rbops issue (missing gh or token)."
        return 0
    fi

    local existing_json existing_num existing_url
    existing_json=$(GH_TOKEN="$token" gh issue list -R "authorss81/rbops" --state open --search "${tag_key} in:title" --limit 5 --json number,url 2>/dev/null || echo '[]')
    existing_num=$(printf '%s' "$existing_json" | python3 -c "import json,sys; d=json.load(sys.stdin); print(d[0]['number'] if d else '')" 2>/dev/null || true)
    existing_url=$(printf '%s' "$existing_json" | python3 -c "import json,sys; d=json.load(sys.stdin); print(d[0]['url'] if d else '')" 2>/dev/null || true)
    if [ -n "$existing_num" ]; then
        printf '%s|%s\\n' "$existing_num" "$existing_url"
        return 0
    fi

    local issue_title issue_body created_url created_num
    issue_title="[BLOCKED_BY_CORE] ${tag_key} (${target_name}) — ${phase_title}"
    issue_title="${issue_title:0:180}"
    issue_body=$(cat <<EOF_ISSUE
Automated upstream blocker filed by ${ops_slug}.

- Downstream Ops: ${ops_slug}
- Downstream Phase: ${phase_id}
- Target Component: ${target_name}
- Title: ${phase_title}

### Ledger / Minimal Reproduction Snippet
\`\`\`
${snippet}
\`\`\`
EOF_ISSUE
)
    created_url=$(GH_TOKEN="$token" gh issue create -R "authorss81/rbops" --title "$issue_title" --body "$issue_body" 2>/dev/null || true)
    if [ -n "$created_url" ]; then
        created_num="${created_url##*/}"
        printf '%s|%s\\n' "$created_num" "$created_url"
    fi
}

build_prompt() {
    local phase_id="$1"
    python3 - "$OPS_ROOT/phases.json" "$phase_id" "$TRACK" "$TARGET_REPO" "${RB_PKG_DIR:-}" <<'PY'
import json, pathlib, sys

path, pid, track, target_repo, rb_pkg_dir = sys.argv[1:6]
with open(path, "r", encoding="utf-8") as fh:
    data = json.load(fh)

phase = next(p for p in data.get("phases", []) if p.get("id") == pid)
target = phase.get("package") or phase.get("app") or phase.get("component") or pid
title = phase.get("title", "")
goal = phase.get("goal", title)
accept = "\\n".join("- " + a for a in phase.get("accept", []))

def find_similar_pkgs(name: str) -> list[str]:
    if track != "pkg" or phase.get("is_hardening"):
        return []
    pkg_src = pathlib.Path(target_repo) / "packages" / name / "src"
    if pkg_src.exists():
        return []
    prefixes = ("ai_", "cli_", "crypto_", "data_", "math_", "media_", "net_", "sys_", "web_", "stats_")
    stops = {"parse", "parser", "codec", "match", "hash", "checksum", "sim", "similarity", "encode", "decode", "validate", "util", "utils", "sieve"}
    def tokens(s: str) -> set[str]:
        low = s.lower()
        for pre in prefixes:
            if low.startswith(pre):
                low = low[len(pre):]
                break
        out = set()
        for t in low.split("_"):
            if not t or t in stops:
                continue
            if len(t) > 3 and t.endswith("s"):
                t = t[:-1]
            out.add(t)
        return out
    t_toks = tokens(name)
    if not t_toks:
        return []
    existing: set[str] = set()
    pdir = pathlib.Path(target_repo) / "packages"
    if pdir.is_dir():
        existing.update(p.name for p in pdir.iterdir() if p.is_dir())
    if rb_pkg_dir:
        idir = pathlib.Path(rb_pkg_dir) / "index"
        if idir.is_dir():
            existing.update(p.stem for p in idir.glob("*.json"))
    scored = []
    for cand in sorted(existing):
        if cand == name:
            continue
        c_toks = tokens(cand)
        if not c_toks:
            continue
        inter = len(t_toks & c_toks)
        if inter == 0:
            continue
        score = inter / len(t_toks | c_toks)
        if score >= 0.5 or t_toks == c_toks:
            scored.append((score, cand))
    scored.sort(key=lambda x: (-x[0], x[1]))
    return [c for _, c in scored[:3]]

sim_cands = find_similar_pkgs(target)
in_prog_pkgs = {p.get("package") for p in data.get("phases", []) if p.get("status") == "in_progress" and p.get("package")}
sim_block = ""
if sim_cands:
    sim_list = ", ".join(
        f"{c} [IN_PROGRESS BY ANOTHER WORKER — DO NOT HARDEN]" if c in in_prog_pkgs else c
        for c in sim_cands
    )
    sim_block = (
        f"\\nFAST SIMILAR-PACKAGE CHECK (<= 15 min budget, do NOT scan all packages):\\n"
        f"Pre-flight stem search found existing candidate(s): {sim_list}\\n"
        f"1. Quickly inspect ONLY their README.md and src/ function signatures (under 15 minutes).\\n"
        f"2. If they solve a genuinely distinct problem/trade-off, implement packages/{target} normally.\\n"
        f"3. If an existing candidate <existing> already performs the same work:\\n"
        f"   - Do NOT create a duplicate packages/{target} directory.\\n"
        f"   - If <existing> is marked [IN_PROGRESS BY ANOTHER WORKER], do NOT modify or harden it (to avoid worker collisions): print `SIMILAR_EXISTS_SKIP: <existing>` on its own line so this phase closes and you immediately pick the next package.\\n"
        f"   - Option A (if <existing> is NOT in_progress and has <3 slices or gaps): harden packages/<existing>/ (preserve existing APIs/tests, add edge cases/tests, verify `rb test packages/<existing>/tests/<existing>_test.rb` passes), then print `SIMILAR_EXISTS_HARDENED: <existing>` on its own line.\\n"
        f"   - Option B (if <existing> is already complete/hardened): make no duplicate files and print `SIMILAR_EXISTS_SKIP: <existing>` on its own line so this phase closes immediately.\\n"
    )

if track == "pkg":
    print(f'''Implement pure-Redblue package '{target}' ({pid}): {title}.
Goal: {goal}
{sim_block}Layout in current repo (use canonical `.rbl` for new files; `.rb` remains supported for existing packages):
- packages/{target}/package.json (name, version, description, author, license, main)
- packages/{target}/rb.toml ([package] name, version, description, license, concept_id = '{phase.get("concept_id", "")}')
- packages/{target}/README.md
- packages/{target}/src/{target}.rbl (or modular files imported cleanly)
- packages/{target}/tests/{target}_test.rbl (nominal + edge/failure assertions using Redblue `test ... expect ... to be ... end`)
Acceptance criteria:
{accept}
Rules:
1. Pure Redblue syntax only. Zero C/Rust FFI shims, zero placeholders/TODOs.
2. Prefer porting battle-proven MIT/Apache-2.0/BSD/ISC packages (crates.io, PyPI, Go, npm, C) with attribution in rb.toml.
3. If packages/{target}/src/ already exists, preserve all existing working code/tests (never delete) and extend/harden with real-world edge cases. Assume the architecture and implementation have flaws: actively hunt for architectural loopholes and known historical pitfalls/CVEs from other languages (C, Rust, Python, JS, Go, Ruby) that could similarly affect .rbl (integer/float overflow & precision, UTF-8 vs byte indexing, module/builtin shadowing, path traversal, ReDoS/unbounded loops, NaN/Inf/nil/empty inputs, aliasing/mutation, off-by-one), write failing tests exposing them, and fix both code and tests.
4. Run `rb test` on packages/{target}/tests/ and verify exit code 0.
5. If blocked by missing Redblue compiler/stdlib support, log `[BLOCKED_BY_CORE]` in docs/ledger/{target}.md (do not edit shared OUT_OF_SCOPE_FINDINGS_LEDGER.md) and stop.''')
elif track == "app":
    print(f'''Implement Redblue application '{target}' ({pid}): {title}.
Goal: {goal}
Layout in current repo (use canonical `.rbl` for new files; `.rb` remains supported for existing apps):
- apps/{target}/package.json or rb.toml
- apps/{target}/README.md
- apps/{target}/src/{target}.rbl (plus helper modules)
- apps/{target}/tests/{target}_test.rbl (thorough unit & integration assertions)
Acceptance criteria:
{accept}
Rules:
1. Write clean, idiomatic pure Redblue code without stubs or placeholders; prefer porting proven MIT/Apache-2.0/BSD/ISC designs.
2. If apps/{target}/src/ already exists, READ its existing implementation first, preserve all working features/tests (never delete), and add the new production-hardening features + edge-case tests. Assume the architecture and implementation have flaws: actively hunt for architectural loopholes and known historical pitfalls/CVEs from other languages (C, Rust, Python, JS, Go, Ruby) that could similarly affect .rbl (integer/float overflow & precision, UTF-8 vs byte indexing, module/builtin shadowing, path traversal, ReDoS/unbounded loops, NaN/Inf/nil/empty inputs, aliasing/mutation, off-by-one), write failing tests exposing them, and fix both code and tests.
3. Verify all tests pass using `rb test`.
4. If blocked by missing core language/stdlib functionality, record `[BLOCKED_BY_CORE]` in docs/ledger/{target}.md (do not edit shared OUT_OF_SCOPE_FINDINGS_LEDGER.md).''')
elif track == "gui":
    print(f'''Build or harden pure-Redblue GUI component '{target}' ({pid}): {title}.
Goal: {goal}
Deliverables inside target-repo:
- components/{target}/rb.toml (name, version, description, license = "MIT", targets = ["tui", "rbos-fb", "wasm"])
- components/{target}/README.md
- components/{target}/src/{target}.rbl (plus helper modules)
- components/{target}/tests/{target}_test.rbl (thorough unit, layout/state edge-case, and integration assertions)
Acceptance criteria:
{accept}
Rules:
1. Write clean, idiomatic pure Redblue (.rbl) code without stubs or placeholders; support headless/TUI, rbos framebuffer, or WASM command-stream targets cleanly.
2. If components/{target}/src/ already exists, READ its existing implementation first, preserve all working features/tests, and add hardening + edge-case tests (overflow, NaN/Inf/nil/empty inputs, UTF-8 vs byte indexing, zero-size/negative rects, unbounded loops, aliasing/mutation).
3. Verify all tests pass using `rb test`.
4. If genuinely blocked by a missing native windowing/GPU/runtime primitive in Redblue, record `[BLOCKED_BY_CORE]` in docs/ledger/{target}.md (do not edit shared OUT_OF_SCOPE_FINDINGS_LEDGER.md).''')
elif track == "rbos":
    tier = phase.get("tier", 1)
    layer = phase.get("layer", 1)
    print(f'''Implement Redblue Sovereign OS phase '{pid}' (component: {target}, Tier {tier}, Layer {layer}): {title}.
Goal: {goal}
Acceptance criteria:
{accept}
Tier Guidelines:
- Tier 1 phases live in `sim/src/` and `sim/tests/` written in pure Redblue and executed via `rb test` / `rb run`.
- Tier 2 phases implement Layer {layer} in `kernel/`, `fs/`, `userland/`, `desktop/`, `Makefile`, and `tests/headless_qemu/` with headless QEMU serial assertions (`qemu-system-x86_64 -cdrom rbos.iso -serial stdio -display none -no-reboot`).
Rules:
1. No stubs, placeholders, or fake assertions.
2. If blocked by missing compiler/runtime capability needed for Tier 2, document `[BLOCKED_BY_CORE]` in docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md with a minimal reproduction.''')
else:
    print(f'''Implement verified Lean 4 + Redblue component '{target}' ({pid}): {title}.
Goal: {goal}
Requirements:
1. Write a real, sorry-free Lean 4 proof in `lean/{target}.lean` verified by `lean` (no `sorry` or `admit`).
2. Translate/integrate it in `theorems/{target}.rbl`, `modules/`, and `tests/{target}_test.rbl` (and wire into `run_tests.rb` / `tests/run.rb`, or `.rbl` equivalents). Use `.rbl` for all new Redblue files.
Acceptance criteria:
{accept}
Verify both `lean lean/{target}.lean` and `rb run run_tests.rb` pass without stubs or placeholders.''')
PY
}

run_phase() {
    local phase_id="$1"
    local target_name phase_title
    target_name=$(python3 -c "import json,sys; d=json.load(open(sys.argv[1])); p=next(x for x in d['phases'] if x['id']==sys.argv[2]); print(p.get('package') or p.get('app') or p.get('component') or sys.argv[2])" "$OPS_ROOT/phases.json" "$phase_id")
    phase_title=$(python3 -c "import json,sys; d=json.load(open(sys.argv[1])); p=next(x for x in d['phases'] if x['id']==sys.argv[2]); print(p.get('title') or sys.argv[2])" "$OPS_ROOT/phases.json" "$phase_id")

    log "=== Starting Phase $phase_id ($target_name) in $TARGET_REPO ==="
    local phase_log="$LOG_DIR/$phase_id.log"
    : > "$phase_log"

    # Package track CAS lease reservation if writable rb-pkg checkout exists
    if [ "$TRACK" = "pkg" ] && [ ! -d "$TARGET_REPO/packages/$target_name/src" ] && [ -x "$RB_PKG_DIR/scripts/claim_lease.sh" ] && git -C "$RB_PKG_DIR" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        "$RB_PKG_DIR/scripts/claim_lease.sh" "$target_name" "${ORG_NAME:-unknown}" "$WORKER_ID" || {
            log "WARN: CAS lease reservation did not succeed (may be read-only clone or already claimed)."
        }
    fi

    local resumed_wip="0"
    local skip_build="0"
    local is_harden
    is_harden=$(python3 -c "import json,sys; d=json.load(open(sys.argv[1])); p=next(x for x in d['phases'] if x['id']==sys.argv[2]); print('1' if p.get('is_hardening') else '0')" "$OPS_ROOT/phases.json" "$phase_id" 2>/dev/null || echo 0)
    if resume_wip_checkpoint "$phase_id" "$target_name"; then
        resumed_wip="1"
        if [ "$is_harden" != "1" ] && "$SCRIPT_DIR/verify.sh" "$target_name" "$TARGET_REPO" >/dev/null 2>&1; then
            skip_build="1"
            log "RESUMED: WIP checkpoint already passes verify.sh — skipping build turn and entering review/fix!"
        fi
    fi

    local prompt_msg
    prompt_msg="Be fast: inspect each file at most once, then write the implementation and tests with the edit/write tools. Do not narrate, do not restate this prompt, and finish well inside the phase budget.

$(build_prompt "$phase_id")"
    if [ "$resumed_wip" = "1" ]; then
        prompt_msg="RESUMED WORK from wip/${phase_id}: Existing files from an interrupted attempt are already in the workspace. Inspect them, preserve valid passing code/tests, and finish any remaining requirements and review fixes.

${prompt_msg}"
    fi

    trap 'stop_checkpoint_loop 1' EXIT INT TERM
    start_checkpoint_loop "$phase_id"

    local build_rc=0
    local start_fp
    start_fp="$(tree_fingerprint)"
    if [ "$skip_build" = "1" ]; then
        log "RESUMED: entering adversarial review/fix directly."
    elif toolchain_ok; then
        RBOPS_AGENT_ROLE=build run_agent "$IMPL_MODELS" "$phase_log" "$prompt_msg" --dir "$TARGET_REPO" || {
            build_rc=$?
            log "Synthesis turn ended with non-zero status; checking verification gate."
        }
    else
        log "[DRY-RUN] Toolchain not authenticated; skipping live LLM synthesis."
    fi

    local dup_of="" hardened_existing=""
    if [ "$TRACK" = "pkg" ]; then
        local sim_skip sim_harden
        sim_skip="$(grep -Eo 'SIMILAR_EXISTS_SKIP:[[:space:]]*[a-zA-Z0-9_-]+' "$phase_log" 2>/dev/null | tail -n 1 | sed 's/SIMILAR_EXISTS_SKIP:[[:space:]]*//' || true)"
        sim_harden="$(grep -Eo 'SIMILAR_EXISTS_HARDENED:[[:space:]]*[a-zA-Z0-9_-]+' "$phase_log" 2>/dev/null | tail -n 1 | sed 's/SIMILAR_EXISTS_HARDENED:[[:space:]]*//' || true)"
        if [ -n "$sim_skip" ] && [ "$sim_skip" != "$target_name" ] && [ -d "$TARGET_REPO/packages/$sim_skip/src" ]; then
            rm -rf "$TARGET_REPO/packages/$target_name" 2>/dev/null || true
            log "SIMILAR_EXISTS_SKIP: '$target_name' duplicates '$sim_skip' — closing cleanly without duplicate."
            RBOPS_DUPLICATE_OF="$sim_skip" mark_phase_status "$phase_id" "skipped_duplicate"
            stop_checkpoint_loop 0
            trap - EXIT INT TERM
            return 0
        elif [ -n "$sim_harden" ] && [ "$sim_harden" != "$target_name" ] && [ -d "$TARGET_REPO/packages/$sim_harden/src" ]; then
            local target_in_prog="0"
            git -C "$OPS_ROOT" fetch origin main >/dev/null 2>&1 || true
            target_in_prog=$(python3 - "$OPS_ROOT" "$sim_harden" "${WORKER_ID:-}" <<'PY'
import json, subprocess, sys
from pathlib import Path
ops_root, pkg, wid = sys.argv[1:4]
raw = ""
try:
    raw = subprocess.check_output(["git", "-C", ops_root, "show", "origin/main:phases.json"], text=True, stderr=subprocess.DEVNULL)
except Exception:
    p = Path(ops_root) / "phases.json"
    if p.exists():
        raw = p.read_text(encoding="utf-8")
if raw:
    data = json.loads(raw)
    for ph in data.get("phases", []):
        if ph.get("package") == pkg and ph.get("status") == "in_progress" and ph.get("claimed_by") != wid:
            print("1")
            sys.exit(0)
print("0")
PY
            )
            rm -rf "$TARGET_REPO/packages/$target_name" 2>/dev/null || true
            if [ "$target_in_prog" = "1" ]; then
                git -C "$TARGET_REPO" checkout -- "packages/$sim_harden" 2>/dev/null || true
                git -C "$TARGET_REPO" clean -fd "packages/$sim_harden" 2>/dev/null || true
                log "SIMILAR_EXISTS_SKIP: '$target_name' duplicates '$sim_harden' (currently in_progress by another worker) — refusing conflicting hardening; closing so worker picks next pkg."
                RBOPS_DUPLICATE_OF="$sim_harden" mark_phase_status "$phase_id" "skipped_duplicate"
                stop_checkpoint_loop 0
                trap - EXIT INT TERM
                return 0
            fi
            log "SIMILAR_EXISTS_HARDENED: '$target_name' duplicates '$sim_harden' — gating & hardening existing '$sim_harden'."
            dup_of="$sim_harden"
            hardened_existing="$sim_harden"
            target_name="$sim_harden"
        fi
    fi

    sweep_scratch() {
        local base removed=0 f
        case "$TRACK" in
            pkg) base="$TARGET_REPO/packages/$target_name" ;;
            gui) base="$TARGET_REPO/components/$target_name" ;;
            *)   base="$TARGET_REPO/apps/$target_name" ;;
        esac
        [ -d "$base" ] || return 0
        while IFS= read -r f; do
            [ -n "$f" ] || continue
            rm -f "$f" && removed=$((removed + 1))
        done < <(find "$base" -type f \( -name '_dbg*' -o -name '_tmp*' -o -name 'scratch*' \
            -o -name 'tmp_*' -o -name 'probe*' -o -name '*.orig' -o -name '*.rej' \
            -o -name '*~' -o -name '.DS_Store' \) 2>/dev/null)
        while IFS= read -r f; do
            [ -n "$f" ] || continue
            if [ ! -s "$f" ]; then
                rm -f "$f" && removed=$((removed + 1))
            fi
        done < <(find "$base/src" "$base/tests" -type f \( -name '*.rbl' -o -name '*.rb' \) 2>/dev/null)
        if [ "$removed" -gt 0 ]; then
            log "HYGIENE: removed $removed scratch/empty file(s) under $(basename "$base") before the gate."
        fi
        return 0
    }

    sweep_scratch
    if [ "${build_rc:-0}" -ne 0 ] && { [ "${QUOTA_HIT:-0}" -eq 1 ] || grep -q "quota/rate limit hit on" "$phase_log" 2>/dev/null; }; then
        log "DEFERRED_QUOTA: build hit quota/rate limit; skipping gate/review on exhausted VM to checkpoint WIP and respawn immediately."
        mark_phase_status "$phase_id" "pending" "" "" "inc_defer"
        stop_checkpoint_loop 1
        trap - EXIT INT TERM
        return 1
    fi
    log "[GATE 1] Running delta verification gate for $target_name..."
    local gate_ok=0
    "$SCRIPT_DIR/verify.sh" "$target_name" "$TARGET_REPO" && gate_ok=1 || gate_ok=0

    # Always run adversarial review (just like rbops) even when Gate 1 passes,
    # to catch shallow code, missing edge cases, and production-readiness gaps.
    local round=1
    local max_rounds=3
    local review_clean=0
    local review_failed=0
    local last_rlog=""
    local wip_review_file="$TARGET_REPO/.rbops_wip_review_${phase_id}.state"
    while [ "$round" -le "$((max_rounds + 1))" ]; do
        local rlog="$LOG_DIR/$phase_id.review.$round.log"
        last_rlog="$rlog"
        local used_saved_review=0
        if [ -s "$wip_review_file" ]; then
            local saved_round
            saved_round="$(head -n 1 "$wip_review_file" | sed -n 's/^ROUND=//p' || true)"
            if [ -n "$saved_round" ] && [ "$saved_round" -ge "$round" ] && [ "$saved_round" -le "$max_rounds" ]; then
                round="$saved_round"
                rlog="$LOG_DIR/$phase_id.review.$round.log"
                last_rlog="$rlog"
                tail -n +2 "$wip_review_file" > "$rlog"
                used_saved_review=1
                log "RESUMED: Using saved review findings from round $round — skipping redundant review and running fix directly!"
            else
                rm -f "$wip_review_file"
            fi
        fi
        if [ "$used_saved_review" -eq 0 ]; then
            log "[REVIEW/FIX ROUND $round/$max_rounds] Auditing $target_name..."
            : > "$rlog"
            local review_req="Be fast: inspect only the target's src/ and tests/, make at most 10 tool calls, and reply with findings immediately (no narration). Adversarial hacker/security & edge-case review round $round for '$target_name' ($phase_id): assume the architecture has flaws and act as an adversarial senior reviewer (think like a hacker trying to break it). Actively hunt for architectural loopholes and known historical pitfalls/CVEs from C, Rust, Python, JS, Go, and Ruby that could similarly affect .rbl — check path traversal, injection, DoS/unbounded loops/ReDoS, integer/float overflow & precision, UTF-8 vs byte indexing, module/builtin shadowing, malformed/empty/nil/NaN/unicode inputs, constant-time/crypto safety, aliasing/mutation, error paths, and fake tests. Cite exact file:line for every [BLOCKER]/[MAJOR] fix needed in src/ or tests/; only end with 'VERDICT: CLEAN' if truly production-ready with zero edge-case gaps. If after your audit this target still needs another dedicated hardening slice to reach world-class production quality (even at slice 3+), include a line 'NEEDS_MORE_SLICES: <concise goal for next slice>'."
            if toolchain_ok; then
                if ! RBOPS_AGENT_ROLE=review run_agent "$REVIEW_MODELS" "$rlog" "$review_req" --dir "$TARGET_REPO"; then
                    log "REVIEW_FAILED: Review round $round failed across all models."
                    review_failed=1
                    break
                fi
            else
                review_clean=1
                break
            fi
            if grep -q "VERDICT: CLEAN" "$rlog" 2>/dev/null && "$SCRIPT_DIR/verify.sh" "$target_name" "$TARGET_REPO"; then
                rm -f "$wip_review_file"
                review_clean=1
                break
            fi
            if ! grep -qiE '(\*\*|\[)(BLOCKER|CRITICAL|MAJOR)(\*\*|\])' "$rlog" 2>/dev/null; then
                if grep -qiE '(\*\*|\[)(MINOR|STYLE)(\*\*|\])' "$rlog" 2>/dev/null && "$SCRIPT_DIR/verify.sh" "$target_name" "$TARGET_REPO"; then
                    log "REVIEW_CLEAN: Round $round reported only [MINOR]/[STYLE] findings and verify.sh passes."
                    rm -f "$wip_review_file"
                    review_clean=1
                    break
                fi
                log "REVIEW_INVALID: Review round $round produced neither VERDICT: CLEAN nor [BLOCKER]/[CRITICAL]/[MAJOR] findings."
                review_failed=1
                break
            fi
            if [ "$round" -gt "$max_rounds" ]; then
                log "REVIEW_MAX_ROUNDS: Verification-only round $((max_rounds + 1)) still found issues."
                break
            fi
            {
                echo "ROUND=$round"
                tail -n 60 "$rlog" 2>/dev/null || true
            } > "$wip_review_file"
        fi
        local before_fp after_fp
        before_fp="$(tree_fingerprint)"
        local gate_out
        gate_out=$("$SCRIPT_DIR/verify.sh" "$target_name" "$TARGET_REPO" 2>&1 | tail -n 40 || true)
        local fix_msg="Be fast: apply every fix and write files immediately; do not narrate or re-read unchanged files. Fix all review findings and add missing edge-case tests/hardening for '$target_name' ($phase_id) without deleting existing working functionality:
$gate_out
$(tail -n 40 "$rlog" 2>/dev/null || true)
Ensure ops-core/verify.sh $target_name exits 0 cleanly."
        RBOPS_AGENT_ROLE=build run_agent "$IMPL_MODELS" "$phase_log" "$fix_msg" --dir "$TARGET_REPO" || true
        after_fp="$(tree_fingerprint)"
        if [ "$before_fp" = "$after_fp" ]; then
            log "REVIEW_NOOP: Fix round $round did not modify any files in $TARGET_REPO — refusing silent pass."
            break
        fi
        rm -f "$wip_review_file"
        round=$((round + 1))
    done

    if [ "$review_clean" -ne 1 ] && { [ "$review_failed" -eq 1 ] || grep -qiE '(\*\*|\[)(BLOCKER|CRITICAL|MAJOR)(\*\*|\])' "${last_rlog:-/dev/null}" 2>/dev/null; }; then
        log "FAILURE: Phase $phase_id ($target_name) has unresolved [BLOCKER]/[CRITICAL]/[MAJOR] or failed review; refusing to ship."
        local end_fp
        end_fp="$(tree_fingerprint)"
        if [ "$review_failed" -eq 1 ] || [ "$end_fp" = "${start_fp:-}" ] || [ "${QUOTA_HIT:-0}" -eq 1 ] || grep -q "quota/rate limit hit on" "$phase_log" 2>/dev/null; then
            # A reviewer that failed to run (or a turn that wrote nothing) is an
            # infrastructure signal, not a defect in the target. Counting it as an
            # attempt retired whole packages after three model hiccups.
            if [ "$review_failed" -eq 1 ] && "$SCRIPT_DIR/verify.sh" "$target_name" "$TARGET_REPO" >/dev/null 2>&1; then
                log "REVIEW_UNAVAILABLE: the gate is green but no reviewer model could run (rate/quota). Landing the verified work and keeping the phase pending for the review."
                RBOPS_LAND_PARTIAL=1 mark_phase_status "$phase_id" "pending" "" "" "inc_defer"
            else
                log "DEFERRED_INFRA: review did not run cleanly or the turn wrote nothing; recording infra deferral instead of a failed attempt."
                mark_phase_status "$phase_id" "pending" "" "" "inc_defer"
            fi
        else
            mark_phase_status "$phase_id" "pending" "" "" "inc_attempt"
        fi
        stop_checkpoint_loop 1
        trap - EXIT INT TERM
        return 1
    fi

    if "$SCRIPT_DIR/verify.sh" "$target_name" "$TARGET_REPO"; then
        log "SUCCESS: Phase $phase_id ($target_name) passed verification gate!"
        local add_slice_flag="0" next_slice_goal=""
        if [ -n "${last_rlog:-}" ] && grep -qi 'NEEDS_MORE_SLICES:' "$last_rlog" 2>/dev/null; then
            add_slice_flag="1"
            next_slice_goal="$(grep -i 'NEEDS_MORE_SLICES:' "$last_rlog" | tail -n 1 | sed 's/.*NEEDS_MORE_SLICES:[[:space:]]*//I' | head -c 300)"
            log "Reviewer requested follow-up slice for $target_name: $next_slice_goal"
        fi
        RBOPS_ADD_SLICE="$add_slice_flag" RBOPS_NEXT_SLICE_GOAL="$next_slice_goal" RBOPS_DUPLICATE_OF="$dup_of" RBOPS_HARDENED_EXISTING="$hardened_existing" mark_phase_status "$phase_id" "completed"
        stop_checkpoint_loop 0
        trap - EXIT INT TERM
        return 0
    elif detect_core_blocker "$target_name" "$phase_log"; then
        local reopened_now issue_info issue_num issue_url
        reopened_now=$(python3 -c "import json,sys; d=json.load(open(sys.argv[1])); p=next(x for x in d['phases'] if x['id']==sys.argv[2]); print(int(p.get('reopened_count') or 0))" "$OPS_ROOT/phases.json" "$phase_id")
        if [ "$reopened_now" -ge 2 ]; then
            log "BLOCKED_PERMANENT: Phase $phase_id ($target_name) still blocked after $reopened_now upstream resolutions."
            mark_phase_status "$phase_id" "blocked_permanent"
            stop_checkpoint_loop 0
            trap - EXIT INT TERM
            return 0
        fi
        issue_info="$(file_upstream_blocker_issue "$phase_id" "$target_name" "$phase_title" "$phase_log" || true)"
        issue_num="${issue_info%%|*}"
        issue_url="${issue_info#*|}"
        [ "$issue_url" != "$issue_info" ] || issue_url=""
        log "DEFERRED_UPSTREAM: Phase $phase_id skipped pending upstream fix ($issue_num). Other packages will continue."
        mark_phase_status "$phase_id" "deferred_upstream" "$issue_num" "$issue_url"
        stop_checkpoint_loop 0
        trap - EXIT INT TERM
        return 0
    else
        local end_fp
        end_fp="$(tree_fingerprint)"
        if { [ "${build_rc:-0}" -ne 0 ] && [ "$gate_ok" -eq 0 ] && [ "$end_fp" = "${start_fp:-}" ]; } || [ "${QUOTA_HIT:-0}" -eq 1 ] || grep -q "quota/rate limit hit on" "$phase_log" 2>/dev/null; then
            log "DEFERRED_INFRA: All models exhausted with no workspace changes; recording infra deferral."
            mark_phase_status "$phase_id" "pending" "" "" "inc_defer"
        else
            log "FAILURE: Phase $phase_id ($target_name) failed verification gate; recording attempt."
            mark_phase_status "$phase_id" "pending" "" "" "inc_attempt"
        fi
        stop_checkpoint_loop 1
        trap - EXIT INT TERM
        return 1
    fi
}

case "$MODE" in
    select)
        select_phase
        ;;
    run)
        PHASE="${2:-}"
        [ -n "$PHASE" ] || { echo "Usage: $0 run <phase-id>" >&2; exit 1; }
        run_phase "$PHASE"
        ;;
    tick)
        rc=0
        PHASE=$(select_phase) || rc=$?
        if [ "$rc" -eq 0 ] && [ -n "$PHASE" ]; then
            run_phase "$PHASE"
        else
            log "Tick completed without eligible phase (rc=$rc)."
        fi
        ;;
    *)
        echo "Usage: $0 {select|run <phase-id>|tick}" >&2
        exit 1
        ;;
esac
"""
    return tmpl.replace("__TRACK__", track).replace("__TARGET_DEFAULT__", target_default).replace("__ORG_NAME__", org_name)


def verify_sh(track: str, target_default: str) -> str:
    if track == "pkg":
        return """#!/usr/bin/env bash
# =============================================================================
# ops-core/verify.sh — Single-Target Delta Testing Gate (Package Track)
# Usage: ops-core/verify.sh <package-name> [target_repo]
# =============================================================================

set -euo pipefail

PKG="${1:-}"
REPO_DIR="${2:-../target-repo}"

[ -n "$PKG" ] || { echo "Usage: $0 <package-name> [target_repo]" >&2; exit 1; }
PKG_DIR="$REPO_DIR/packages/$PKG"

echo "=== Delta Verification Gate (pkg): $PKG ==="
[ -d "$PKG_DIR" ] || { echo "[FAIL] Missing package directory: $PKG_DIR" >&2; exit 2; }
if [ ! -f "$PKG_DIR/package.json" ] && [ ! -f "$PKG_DIR/rb.toml" ]; then
    echo "[FAIL] Missing package.json or rb.toml in $PKG_DIR" >&2
    exit 3
fi
[ -d "$PKG_DIR/src" ] || { echo "[FAIL] Missing src/ directory in $PKG_DIR" >&2; exit 4; }
[ -d "$PKG_DIR/tests" ] || { echo "[FAIL] Missing tests/ directory in $PKG_DIR" >&2; exit 5; }

# Reject placeholders / shims
if grep -rnE "TODO|FIXME|unimplemented!|placeholder" "$PKG_DIR/src" >/dev/null 2>&1; then
    echo "[FAIL] Placeholder marker detected in $PKG_DIR/src" >&2
    exit 6
fi

RB_BIN="$(command -v rb || true)"
[ -n "$RB_BIN" ] || { echo "[FAIL] 'rb' compiler binary not found on PATH" >&2; exit 7; }

RAN=0
PER_FILE_TIMEOUT="${VERIFY_FILE_TIMEOUT:-600}"
for tf in "$PKG_DIR/tests/"*.rbl "$PKG_DIR/tests/"*.redblue "$PKG_DIR/tests/"*.rb; do
    [ -f "$tf" ] || continue
    RAN=$((RAN + 1))
    TF_BASE="$(basename "$tf")"
    rc=0
    if grep -qE '^[[:space:]]*test[[:space:]]+"' "$tf"; then
        (cd "$PKG_DIR" && timeout "$PER_FILE_TIMEOUT" "$RB_BIN" test "tests/$TF_BASE") || rc=$?
    else
        (cd "$PKG_DIR" && timeout "$PER_FILE_TIMEOUT" "$RB_BIN" run "tests/$TF_BASE") || rc=$?
    fi
    if [ "$rc" -ne 0 ]; then
        [ "$rc" -eq 124 ] && echo "[FAIL] Timeout (${PER_FILE_TIMEOUT}s) running tests/$TF_BASE" >&2
        exit "$rc"
    fi
done

[ "$RAN" -gt 0 ] || { echo "[FAIL] No .rbl/.redblue/.rb test files found in $PKG_DIR/tests" >&2; exit 8; }
echo "[PASS] Package '$PKG' passed delta verification ($RAN test file(s))."
"""
    if track == "app":
        return """#!/usr/bin/env bash
# =============================================================================
# ops-core/verify.sh — Single-Target Delta Testing Gate (Apps Track)
# Usage: ops-core/verify.sh <app-name> [target_repo]
# =============================================================================

set -euo pipefail

APP="${1:-}"
REPO_DIR="${2:-../target-repo}"

[ -n "$APP" ] || { echo "Usage: $0 <app-name> [target_repo]" >&2; exit 1; }
APP_DIR="$REPO_DIR/apps/$APP"

echo "=== Delta Verification Gate (app): $APP ==="
[ -d "$APP_DIR" ] || { echo "[FAIL] Missing app directory: $APP_DIR" >&2; exit 2; }
[ -d "$APP_DIR/src" ] || { echo "[FAIL] Missing src/ directory in $APP_DIR" >&2; exit 3; }
[ -d "$APP_DIR/tests" ] || { echo "[FAIL] Missing tests/ directory in $APP_DIR" >&2; exit 4; }

if grep -rnE "TODO|FIXME|unimplemented!" "$APP_DIR/src" >/dev/null 2>&1; then
    echo "[FAIL] Placeholder marker detected in $APP_DIR/src" >&2
    exit 5
fi

RB_BIN="$(command -v rb || true)"
[ -n "$RB_BIN" ] || { echo "[FAIL] 'rb' compiler binary not found on PATH" >&2; exit 6; }

RAN=0
PER_FILE_TIMEOUT="${VERIFY_FILE_TIMEOUT:-600}"
for tf in "$APP_DIR/tests/"*.rbl "$APP_DIR/tests/"*.redblue "$APP_DIR/tests/"*.rb; do
    [ -f "$tf" ] || continue
    RAN=$((RAN + 1))
    TF_BASE="$(basename "$tf")"
    rc=0
    if grep -qE '^[[:space:]]*test[[:space:]]+"' "$tf"; then
        (cd "$APP_DIR" && timeout "$PER_FILE_TIMEOUT" "$RB_BIN" test "tests/$TF_BASE") || rc=$?
    else
        (cd "$APP_DIR" && timeout "$PER_FILE_TIMEOUT" "$RB_BIN" run "tests/$TF_BASE") || rc=$?
    fi
    if [ "$rc" -ne 0 ]; then
        [ "$rc" -eq 124 ] && echo "[FAIL] Timeout (${PER_FILE_TIMEOUT}s) running tests/$TF_BASE" >&2
        exit "$rc"
    fi
done

[ "$RAN" -gt 0 ] || { echo "[FAIL] No .rbl/.redblue/.rb test files found in $APP_DIR/tests" >&2; exit 7; }
echo "[PASS] Application '$APP' passed delta verification ($RAN test file(s))."
"""
    if track == "gui":
        return """#!/usr/bin/env bash
# =============================================================================
# ops-core/verify.sh — Single-Target Delta Testing Gate (GUI Track)
# Usage: ops-core/verify.sh <component-name> [target_repo]
# =============================================================================

set -euo pipefail

COMP="${1:-}"
REPO_DIR="${2:-../target-repo}"

[ -n "$COMP" ] || { echo "Usage: $0 <component-name> [target_repo]" >&2; exit 1; }
COMP_DIR="$REPO_DIR/components/$COMP"

echo "=== Delta Verification Gate (gui): $COMP ==="
[ -d "$COMP_DIR" ] || { echo "[FAIL] Missing component directory: $COMP_DIR" >&2; exit 2; }
[ -d "$COMP_DIR/src" ] || { echo "[FAIL] Missing src/ directory in $COMP_DIR" >&2; exit 3; }
[ -d "$COMP_DIR/tests" ] || { echo "[FAIL] Missing tests/ directory in $COMP_DIR" >&2; exit 4; }

if grep -rnE "TODO|FIXME|unimplemented!|placeholder" "$COMP_DIR/src" >/dev/null 2>&1; then
    echo "[FAIL] Placeholder marker detected in $COMP_DIR/src" >&2
    exit 5
fi

RB_BIN="$(command -v rb || true)"
[ -n "$RB_BIN" ] || { echo "[FAIL] 'rb' compiler binary not found on PATH" >&2; exit 6; }

RAN=0
PER_FILE_TIMEOUT="${VERIFY_FILE_TIMEOUT:-600}"
for tf in "$COMP_DIR/tests/"*.rbl "$COMP_DIR/tests/"*.redblue "$COMP_DIR/tests/"*.rb; do
    [ -f "$tf" ] || continue
    RAN=$((RAN + 1))
    TF_BASE="$(basename "$tf")"
    rc=0
    if grep -qE '^[[:space:]]*test[[:space:]]+"' "$tf"; then
        (cd "$COMP_DIR" && timeout "$PER_FILE_TIMEOUT" "$RB_BIN" test "tests/$TF_BASE") || rc=$?
    else
        (cd "$COMP_DIR" && timeout "$PER_FILE_TIMEOUT" "$RB_BIN" run "tests/$TF_BASE") || rc=$?
    fi
    if [ "$rc" -ne 0 ]; then
        [ "$rc" -eq 124 ] && echo "[FAIL] Timeout (${PER_FILE_TIMEOUT}s) running tests/$TF_BASE" >&2
        exit "$rc"
    fi
done

[ "$RAN" -gt 0 ] || { echo "[FAIL] No .rbl/.redblue/.rb test files found in $COMP_DIR/tests" >&2; exit 7; }
echo "[PASS] GUI component '$COMP' passed delta verification ($RAN test file(s))."
"""
    if track == "rbos":
        return """#!/usr/bin/env bash
# =============================================================================
# ops-core/verify.sh — Dual-Tier Verification Gate (rbos Track)
# Usage: ops-core/verify.sh <component-name> [target_repo]
# =============================================================================

set -euo pipefail

COMP="${1:-all}"
REPO_DIR="${2:-../target-repo}"

echo "=== RBOS Verification Gate: $COMP ==="
[ -d "$REPO_DIR" ] || { echo "[FAIL] Missing rbos repo at $REPO_DIR" >&2; exit 2; }

RB_BIN="$(command -v rb || true)"
[ -n "$RB_BIN" ] || { echo "[FAIL] 'rb' compiler binary not found on PATH" >&2; exit 3; }

case "$COMP" in
    sim-*)
        RAN=0
        for tf in "$REPO_DIR/sim/tests/"*.rbl "$REPO_DIR/sim/tests/"*.redblue "$REPO_DIR/sim/tests/"*.rb; do
            [ -f "$tf" ] || continue
            RAN=$((RAN + 1))
            if grep -qE '^[[:space:]]*test[[:space:]]+"' "$tf"; then
                (cd "$REPO_DIR/sim" && "$RB_BIN" test "tests/$(basename "$tf")")
            else
                (cd "$REPO_DIR/sim" && "$RB_BIN" run "tests/$(basename "$tf")")
            fi
        done
        [ "$RAN" -gt 0 ] || { echo "[FAIL] No test file found in sim/tests/" >&2; exit 4; }
        echo "[PASS] Tier 1 OS Simulator regression suite ($RAN file(s)) verified cleanly for '$COMP'."
        ;;
    *)
        if [ -f "$REPO_DIR/Makefile" ] && grep -qE "^iso:" "$REPO_DIR/Makefile"; then
            if grep -qE "^sim-test:" "$REPO_DIR/Makefile"; then
                (cd "$REPO_DIR" && "$RB_BIN" --version >/dev/null && make sim-test)
            fi
            (cd "$REPO_DIR" && make iso)
            if command -v qemu-system-x86_64 >/dev/null 2>&1 && [ -f "$REPO_DIR/rbos.iso" ]; then
                timeout 30 qemu-system-x86_64 -cdrom "$REPO_DIR/rbos.iso" -serial stdio -display none -no-reboot | tee /tmp/rbos_serial.log
                grep -qE "RBOS.*BOOT_OK|SHELL_READY|PASS" /tmp/rbos_serial.log || {
                    echo "[FAIL] Headless QEMU serial console did not report ready marker." >&2
                    exit 5
                }
                echo "[PASS] Tier 2 QEMU bare-metal component '$COMP' verified."
            else
                echo "[FAIL] qemu-system-x86_64 or rbos.iso missing for Tier 2 check." >&2
                exit 6
            fi
        else
            echo "[FAIL] Missing Makefile iso target for Tier 2 component '$COMP'." >&2
            exit 7
        fi
        ;;
esac
"""
    if track == "rean":
        return """#!/usr/bin/env bash
# =============================================================================
# ops-core/verify.sh — Real Lean 4 + Redblue Verification Gate
# Usage: ops-core/verify.sh <component> [target_repo]
# =============================================================================

set -euo pipefail

TARGET="${1:-all}"
REAN_DIR="${2:-../target-repo}"

echo "=== Rean Delta Gate (Lean 4 + Redblue): $TARGET ==="
[ -d "$REAN_DIR" ] || { echo "[FAIL] Missing rean repo at $REAN_DIR" >&2; exit 2; }
[ -f "$REAN_DIR/rb.toml" ] || { echo "[FAIL] Missing rb.toml" >&2; exit 3; }

RB_BIN="$(command -v rb || true)"
[ -n "$RB_BIN" ] || { echo "[FAIL] 'rb' compiler binary not found on PATH" >&2; exit 4; }

export PATH="$HOME/.elan/bin:$PATH"
LEAN_BIN="$(command -v lean || true)"
[ -n "$LEAN_BIN" ] || { echo "[FAIL] Real 'lean' (Lean 4) binary not found on PATH" >&2; exit 6; }

# Reject incomplete Lean proofs
if [ -d "$REAN_DIR/lean" ] && grep -rnE '\\b(sorry|admit)\\b' "$REAN_DIR/lean" >/dev/null 2>&1; then
    echo "[FAIL] Unproven 'sorry' or 'admit' found in $REAN_DIR/lean/" >&2
    exit 7
fi

LEAN_RAN=0
if [ "$TARGET" != "all" ] && [ -f "$REAN_DIR/lean/${TARGET}.lean" ]; then
    echo "[LEAN 4] Type-checking lean/${TARGET}.lean..."
    (cd "$REAN_DIR" && "$LEAN_BIN" "lean/${TARGET}.lean")
    LEAN_RAN=1
else
    for lf in "$REAN_DIR/lean/"*.lean; do
        [ -f "$lf" ] || continue
        echo "[LEAN 4] Type-checking $(basename "$lf")..."
        (cd "$REAN_DIR" && "$LEAN_BIN" "lean/$(basename "$lf")")
        LEAN_RAN=$((LEAN_RAN + 1))
    done
fi
[ "$LEAN_RAN" -gt 0 ] || { echo "[FAIL] No verified .lean file found in $REAN_DIR/lean/" >&2; exit 8; }

if [ -f "$REAN_DIR/run_tests.rb" ]; then
    (cd "$REAN_DIR" && "$RB_BIN" run run_tests.rb)
elif [ -f "$REAN_DIR/tests/run.rb" ]; then
    (cd "$REAN_DIR" && "$RB_BIN" run tests/run.rb)
else
    echo "[FAIL] No test entrypoint (run_tests.rb or tests/run.rb) found." >&2
    exit 5
fi
echo "[PASS] Rean component '$TARGET' passed Lean 4 ($LEAN_RAN proof(s)) + Redblue gate."
"""
    return """#!/usr/bin/env bash
# =============================================================================
# ops-core/verify.sh — Tooling & IDE Verification Gate
# Usage: ops-core/verify.sh <component> [target_repo]
# =============================================================================

set -euo pipefail

TARGET="${1:-all}"
IDE_DIR="${2:-../target-repo}"

echo "=== IDE Delta Gate: $TARGET ==="
[ -d "$IDE_DIR" ] || { echo "[FAIL] Missing ide repo at $IDE_DIR" >&2; exit 2; }
[ -d "$IDE_DIR/$TARGET" ] || { echo "[FAIL] Missing component directory $IDE_DIR/$TARGET" >&2; exit 3; }
echo "[PASS] IDE component '$TARGET' layout check passed."
"""


# The worker executes one time-budgeted drain loop instead of a fixed number of
# unrolled rounds. Eight rounds let a fast worker go idle while slower peers were
# still running; a dead runner also lost every round it had not reached yet.
WORKER_DRAIN = r"""      - name: Drain Phase Queue Until Time Budget
        id: drain
        if: always() && !cancelled()
        env:
          GH_TOKEN: ${{ secrets.GH_PAT || secrets.RB_ECOSYSTEM_TOKEN || secrets.REDBLUE_TOKEN || secrets.GITHUB_TOKEN }}
          K1: ${{ secrets.OPENCODE_KEY_1 }}
          K2: ${{ secrets.OPENCODE_KEY_2 }}
          K3: ${{ secrets.OPENCODE_KEY_3 }}
          K4: ${{ secrets.OPENCODE_KEY_4 }}
          K5: ${{ secrets.OPENCODE_KEY_5 }}
          K6: ${{ secrets.OPENCODE_KEY_6 }}
          K7: ${{ secrets.OPENCODE_KEY_7 }}
          K8: ${{ secrets.OPENCODE_KEY_8 }}
          K9: ${{ secrets.OPENCODE_KEY_9 }}
          K10: ${{ secrets.OPENCODE_KEY_10 }}
          K11: ${{ secrets.OPENCODE_KEY_11 }}
          K12: ${{ secrets.OPENCODE_KEY_12 }}
          K13: ${{ secrets.OPENCODE_KEY_13 }}
          K14: ${{ secrets.OPENCODE_KEY_14 }}
          K15: ${{ secrets.OPENCODE_KEY_15 }}
          K16: ${{ secrets.OPENCODE_KEY_16 }}
          K17: ${{ secrets.OPENCODE_KEY_17 }}
          K18: ${{ secrets.OPENCODE_KEY_18 }}
          K19: ${{ secrets.OPENCODE_KEY_19 }}
          K20: ${{ secrets.OPENCODE_KEY_20 }}
          MATRIX_WORKER_ID: ${{ needs.prepare.outputs.worker_id }}
          KEY_SLOT: ${{ needs.prepare.outputs.key_slot }}
          JOB_START_EPOCH: ${{ steps.job_timer.outputs.start_epoch }}
          FORCED_PHASE: ${{ github.event.inputs.phase_id }}
          OPS_REPO_SLUG: ${{ github.repository }}
          UPSTREAM_ISSUE_TOKEN: ${{ secrets.GH_PAT || secrets.RB_ECOSYSTEM_TOKEN || secrets.REDBLUE_TOKEN || secrets.GITHUB_TOKEN }}
          CROSS_TOKEN: ${{ secrets.GH_PAT || secrets.RB_ECOSYSTEM_TOKEN || secrets.REDBLUE_TOKEN }}
          DEPLOY_KEY: ${{ secrets.TARGET_DEPLOY_KEY || secrets.REDBLUE_DEPLOY_KEY }}
          CAN_PUSH: ${{ steps.target_git.outputs.can_push }}
        run: |
          set +e
          unset OPENCODE_API_KEY OPENCODE_KEYS_CSV || true
          export OPENCODE_NO_KEY="1"
          export RBOPS_KEY_POOL=""
          echo "quota_hit=false" >> "$GITHUB_OUTPUT"
          mkdir -p logs
          rm -f logs/zero_work_models 2>/dev/null || true
          export WORKER_ID="worker-${MATRIX_WORKER_ID}"
          export WORKER_INDEX=$(( MATRIX_WORKER_ID - 1 ))
          export ORG_NAME="__ORG_NAME__"
          export TARGET_REPO="$PWD/target-repo"
          export RB_PKG_DIR="$PWD/rb-pkg"
          chmod +x ops-core/dispatch.sh ops-core/verify.sh 2>/dev/null || true
          [ -d target-repo/.git ] || { echo "target-repo missing; cannot drain"; exit 1; }
          git config user.name "rbops-bot"
          git config user.email "rbops-bot@users.noreply.github.com"
          START_EPOCH="${JOB_START_EPOCH:-$(date -u +%s)}"
          JOB_LIMIT="${RBOPS_JOB_LIMIT:-21000}"
          DRAIN_LIMIT="${RBOPS_DRAIN_LIMIT:-18000}"
          ITER=0
          ATTEMPTED=""
          DEFER_STREAK=0

          land_phase() {
          CLAIMED_PHASE="$1"
          PUSHED_TARGET=true
          # Read the phase outcome BEFORE touching the target repo. A phase that
          # failed its gate must not land on main: that is how half-finished code
          # (app-lsp's 300-key cap against a 256 spec, app-miniserve's compare bug)
          # reached main and kept the nightly sweep red forever. Its work stays in
          # refs/heads/wip/<phase> and in the artifact patch, and the next attempt
          # resumes from there.
          OUTCOME_FILE="logs/worker-${MATRIX_WORKER_ID}.outcome.json"
          OUT_ST="pending"
          if [ -f "$OUTCOME_FILE" ]; then
            OUT_ST=$(jq -r '.status // "pending"' "$OUTCOME_FILE" 2>/dev/null || echo "pending")
            OUT_ST=$(printf '%s' "$OUT_ST" | tr -d '\r\n')
          fi
          LAND_PARTIAL="false"
          if [ -f "$OUTCOME_FILE" ]; then
            LAND_PARTIAL=$(jq -r '.land_partial // false' "$OUTCOME_FILE" 2>/dev/null || echo false)
          fi
          if [ "$CAN_PUSH" = "true" ] && { [ "$OUT_ST" = "completed" ] || [ "$LAND_PARTIAL" = "true" ]; }; then
            if [ -n "${DEPLOY_KEY:-}" ]; then
              mkdir -p "$HOME/.ssh" && chmod 700 "$HOME/.ssh"
              SSHKEY="$HOME/.ssh/target_key"
              if printf '%s' "$DEPLOY_KEY" | grep -q 'BEGIN OPENSSH PRIVATE KEY'; then
                printf '%s' "$DEPLOY_KEY" > "$SSHKEY"
              else
                printf '%s' "$DEPLOY_KEY" | base64 -d > "$SSHKEY"
              fi
              chmod 600 "$SSHKEY"
              printf '%s\n' "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl" > "$HOME/.ssh/known_hosts_rb"
              export GIT_SSH_COMMAND="ssh -i $SSHKEY -o IdentitiesOnly=yes -o UserKnownHostsFile=$HOME/.ssh/known_hosts_rb -o StrictHostKeyChecking=yes"
              git -C target-repo remote set-url origin "git@github.com:__TARGET_REPO__.git"
            elif [ -n "${CROSS_TOKEN:-}" ]; then
              git -C target-repo remote set-url origin "https://x-access-token:${CROSS_TOKEN}@github.com/__TARGET_REPO__.git"
            fi
            # Hygiene guard: delete untracked stray root files & control-char/non-ASCII/invalid filenames before staging
            python3 - <<'PY'
          import os, pathlib, subprocess
          root = pathlib.Path("target-repo")
          allowed_roots = {
              ".gitignore", ".gitattributes", ".coderabbit.yaml", ".github", "README.md", "AGENTS.md",
              "LICENSE", "opencode.json", "Makefile", "Cargo.toml", "Cargo.lock", "run_tests.rb",
              "lakefile.lean", "lean-toolchain", "rb.toml", "redblue.manifest", "apps", "packages",
              "docs", "tests", "src", "sim", "kernel", "fs", "userland", "desktop", "modules",
              "tools", "lean", "theorems", "rb-lsp", "rb-lsp-diag", "textmate", "tree-sitter-redblue", "vscode-client"
          }
          out = subprocess.check_output(["git", "-C", str(root), "ls-files", "--others", "--exclude-standard", "-z"])
          import re
          scratch_re = re.compile(r"^(_?dbg|_?tmp|tmp_|scratch|probe|xx_)", re.I)
          for raw in out.split(b"\x00"):
              if not raw:
                  continue
              rel = raw.decode("utf-8", errors="surrogateescape")
              top = rel.split("/")[0]
              base = os.path.basename(rel)
              is_stray_root = ("/" not in rel) and (top not in allowed_roots)
              has_bad_char = any(ord(c) < 32 or ord(c) == 127 or ord(c) > 126 or c in '<>:"|?*' for c in rel)
              # Debug/scratch leftovers are never deliverables, wherever they sit.
              # The old guard only looked at the repository root, so worker probes
              # such as apps/<app>/_dbg*.rbl and tests/_tmp_*.rbl landed on main.
              is_scratch = bool(scratch_re.match(base)) or base.endswith(("~", ".orig", ".rej", ".bak"))
              p = root / rel
              is_empty_test = (
                  base.endswith((".rbl", ".rb")) and p.is_file() and p.stat().st_size == 0
              )
              if is_stray_root or has_bad_char or is_scratch or is_empty_test:
                  try:
                      if p.is_symlink() or p.is_file():
                          p.unlink()
                          print(f"::warning::Removed stray/invalid untracked file before commit: {rel!r}")
                  except OSError:
                      pass
          # A `modules/<name>` file must hold the module, never a path to it.
          # Several deliveries wrote the literal relative path instead, and the
          # importer read that text as source, so every test importing the module
          # failed with `ParserError: Unexpected token Dot` at 1:1 - all 13 files
          # of sys_semver_parse. Repair the stub from `src/` here, before staging,
          # so the shape cannot be committed again.
          for modules_dir in root.glob("**/modules"):
              if not modules_dir.is_dir():
                  continue
              for entry in modules_dir.iterdir():
                  if not entry.is_file() or entry.suffix not in (".rb", ".rbl", ".redblue"):
                      continue
                  text = entry.read_text(encoding="utf-8", errors="replace").strip()
                  if "\n" in text or not text.endswith((".rb", ".rbl", ".redblue")):
                      continue
                  if not text.startswith(("./", "../")):
                      continue
                  src = modules_dir.parent / "src"
                  source = next(
                      (src / (entry.stem + s) for s in (".rbl", ".redblue", ".rb")
                       if (src / (entry.stem + s)).is_file()),
                      None,
                  )
                  if source is None:
                      entry.unlink()
                      print(f"::warning::Removed a modules/ path stub with no source: {entry}")
                      continue
                  entry.write_text(source.read_text(encoding="utf-8"), encoding="utf-8")
                  print(f"::warning::Repaired modules/ path stub from {source}: {entry}")
          PY
            # Force-add test fixtures (e.g. *.tmp, *.log, or files inside fixture .gitignore dirs) so local passing tests never break in clean nightly clones
            rm -f target-repo/.rbops_wip_review_*.state 2>/dev/null || true
            find target-repo \( -path '*/tests/fixtures/*' -o -path '*/tests/fixtures-*/*' \) \( -type f -o -type l \) ! -name '*.rbc' -exec git -C target-repo add -f -- {} + 2>/dev/null || true
            git -C target-repo add -A
            if ! git -C target-repo diff --cached --quiet; then
              git -C target-repo commit -m "feat(__ORG_NAME__): worker-${MATRIX_WORKER_ID} delivery [skip ci]"
              PUSHED_TARGET=false
              for ptry in 1 2 3 4 5; do
                git -C target-repo pull --rebase origin main >/dev/null 2>&1 || true
                if git -C target-repo push origin main >/dev/null 2>&1; then
                  PUSHED_TARGET=true
                  break
                fi
                sleep 3
              done
            fi
            rm -f "$HOME/.ssh/target_key" 2>/dev/null || true
          else
            # Hygiene guard: delete untracked stray root files & control-char/non-ASCII/invalid filenames before staging
            python3 - <<'PY'
          import os, pathlib, subprocess
          root = pathlib.Path("target-repo")
          allowed_roots = {
              ".gitignore", ".gitattributes", ".coderabbit.yaml", ".github", "README.md", "AGENTS.md",
              "LICENSE", "opencode.json", "Makefile", "Cargo.toml", "Cargo.lock", "run_tests.rb",
              "lakefile.lean", "lean-toolchain", "rb.toml", "redblue.manifest", "apps", "packages",
              "docs", "tests", "src", "sim", "kernel", "fs", "userland", "desktop", "modules",
              "tools", "lean", "theorems", "rb-lsp", "rb-lsp-diag", "textmate", "tree-sitter-redblue", "vscode-client"
          }
          out = subprocess.check_output(["git", "-C", str(root), "ls-files", "--others", "--exclude-standard", "-z"])
          import re
          scratch_re = re.compile(r"^(_?dbg|_?tmp|tmp_|scratch|probe|xx_)", re.I)
          for raw in out.split(b"\x00"):
              if not raw:
                  continue
              rel = raw.decode("utf-8", errors="surrogateescape")
              top = rel.split("/")[0]
              base = os.path.basename(rel)
              is_stray_root = ("/" not in rel) and (top not in allowed_roots)
              has_bad_char = any(ord(c) < 32 or ord(c) == 127 or ord(c) > 126 or c in '<>:"|?*' for c in rel)
              # Debug/scratch leftovers are never deliverables, wherever they sit.
              # The old guard only looked at the repository root, so worker probes
              # such as apps/<app>/_dbg*.rbl and tests/_tmp_*.rbl landed on main.
              is_scratch = bool(scratch_re.match(base)) or base.endswith(("~", ".orig", ".rej", ".bak"))
              p = root / rel
              is_empty_test = (
                  base.endswith((".rbl", ".rb")) and p.is_file() and p.stat().st_size == 0
              )
              if is_stray_root or has_bad_char or is_scratch or is_empty_test:
                  try:
                      if p.is_symlink() or p.is_file():
                          p.unlink()
                          print(f"::warning::Removed stray/invalid untracked file before commit: {rel!r}")
                  except OSError:
                      pass
          # A `modules/<name>` file must hold the module, never a path to it.
          # Several deliveries wrote the literal relative path instead, and the
          # importer read that text as source, so every test importing the module
          # failed with `ParserError: Unexpected token Dot` at 1:1 - all 13 files
          # of sys_semver_parse. Repair the stub from `src/` here, before staging,
          # so the shape cannot be committed again.
          for modules_dir in root.glob("**/modules"):
              if not modules_dir.is_dir():
                  continue
              for entry in modules_dir.iterdir():
                  if not entry.is_file() or entry.suffix not in (".rb", ".rbl", ".redblue"):
                      continue
                  text = entry.read_text(encoding="utf-8", errors="replace").strip()
                  if "\n" in text or not text.endswith((".rb", ".rbl", ".redblue")):
                      continue
                  if not text.startswith(("./", "../")):
                      continue
                  src = modules_dir.parent / "src"
                  source = next(
                      (src / (entry.stem + s) for s in (".rbl", ".redblue", ".rb")
                       if (src / (entry.stem + s)).is_file()),
                      None,
                  )
                  if source is None:
                      entry.unlink()
                      print(f"::warning::Removed a modules/ path stub with no source: {entry}")
                      continue
                  entry.write_text(source.read_text(encoding="utf-8"), encoding="utf-8")
                  print(f"::warning::Repaired modules/ path stub from {source}: {entry}")
          PY
            # Force-add test fixtures (e.g. *.tmp, *.log, or files inside fixture .gitignore dirs) so local passing tests never break in clean nightly clones
            rm -f target-repo/.rbops_wip_review_*.state 2>/dev/null || true
            find target-repo \( -path '*/tests/fixtures/*' -o -path '*/tests/fixtures-*/*' \) \( -type f -o -type l \) ! -name '*.rbc' -exec git -C target-repo add -f -- {} + 2>/dev/null || true
            git -C target-repo add -A
            if ! git -C target-repo diff --cached --quiet; then
              git -C target-repo diff --cached > "work-worker-${MATRIX_WORKER_ID}.patch" || true
              PUSHED_TARGET=false
              echo "::warning::Target changes captured in work-worker-${MATRIX_WORKER_ID}.patch because GH_PAT / TARGET_DEPLOY_KEY is missing; phase will remain pending."
            fi
          fi

          OUTCOME_FILE="logs/worker-${MATRIX_WORKER_ID}.outcome.json"
          OUT_ST="pending"
          if [ -f "$OUTCOME_FILE" ]; then
            OUT_ST=$(jq -r '.status // "pending"' "$OUTCOME_FILE" 2>/dev/null || echo "pending")
            OUT_ST=$(printf '%s' "$OUT_ST" | tr -d '\r\n')
            T_NAME=$(jq -r '.target_name // ""' "$OUTCOME_FILE" 2>/dev/null || true)
            C_ID=$(jq -r '.concept_id // ""' "$OUTCOME_FILE" 2>/dev/null || true)
            T_TITLE=$(jq -r '.title // ""' "$OUTCOME_FILE" 2>/dev/null || true)
            if [ "$OUT_ST" = "completed" -a "$PUSHED_TARGET" = "true" ] || [ "$OUT_ST" = "skipped_duplicate" ] || [ "$OUT_ST" = "deferred_upstream" ] || [ "$OUT_ST" = "blocked_permanent" ]; then
              git push origin ":refs/heads/wip/${CLAIMED_PHASE}" >/dev/null 2>&1 || true
            fi
            if [ "$OUT_ST" = "completed" ] && [ "$PUSHED_TARGET" = "true" ] && [ "__TRACK__" = "pkg" ] && [ -n "$T_NAME" ] && [ -d "rb-pkg/scripts" ]; then
              SRC_HASH=$(find "target-repo/packages/${T_NAME}/src" -type f 2>/dev/null | sort | xargs sha256sum 2>/dev/null | sha256sum | cut -d' ' -f1 || echo "none")
              chmod +x rb-pkg/scripts/*.sh || true
              for rtry in 1 2 3 4 5; do
                git -C rb-pkg fetch origin main >/dev/null 2>&1 || true
                git -C rb-pkg reset --hard origin/main >/dev/null 2>&1 || true
                if [ -n "$C_ID" ]; then
                  rb-pkg/scripts/register_capability.sh "$C_ID" "__ORG_NAME__" "$T_NAME" "$T_TITLE" || true
                  git -C rb-pkg add capabilities/ || true
                fi
                rb-pkg/scripts/register_package.sh "$T_NAME" "__ORG_NAME__" "0.1.0" "$SRC_HASH" && break || true
                sleep 2
              done
            fi
            if [ "$OUT_ST" = "completed" ] && [ "$PUSHED_TARGET" != "true" ]; then
              echo "::warning::Releasing $CLAIMED_PHASE back to pending because target push did not land."
              OUT_ST="pending"
            fi
          else
            echo "::warning::Outcome file missing for $CLAIMED_PHASE; releasing back to pending."
          fi

          git config user.name "rbops-bot"
          git config user.email "rbops-bot@users.noreply.github.com"
          for attempt in $(seq 1 20); do
            git rebase --abort >/dev/null 2>&1 || true
            git fetch origin main >/dev/null 2>&1 || true
            git reset --hard origin/main >/dev/null 2>&1 || true
            python3 - "$OUTCOME_FILE" "$CLAIMED_PHASE" "$OUT_ST" <<'PY'
          import json, sys
          from pathlib import Path
          out_path, claimed_id, forced_st = sys.argv[1:4]
          out = json.loads(Path(out_path).read_text(encoding="utf-8")) if Path(out_path).exists() else {}
          pfile = Path("phases.json")
          data = json.loads(pfile.read_text(encoding="utf-8"))
          pid = out.get("phase_id") or claimed_id
          for p in data.get("phases", []):
              if p.get("id") == pid:
                  p["status"] = forced_st
                  p.pop("claimed_by", None)
                  p.pop("claimed_at", None)
                  if "attempts" in out:
                      p["attempts"] = out["attempts"]
                  if "deferred_attempts" in out:
                      p["deferred_attempts"] = out["deferred_attempts"]
                  if "reopened_count" in out:
                      p["reopened_count"] = out["reopened_count"]
                  if out.get("upstream_issue_number"):
                      p["upstream_issue_number"] = out["upstream_issue_number"]
                  if out.get("upstream_issue_url"):
                      p["upstream_issue_url"] = out["upstream_issue_url"]
                  if out.get("duplicate_of"):
                      p["duplicate_of"] = out["duplicate_of"]
                  # Hardening is scheduled by the auditor's O(1) harden_cursor at a
                  # capped rate, never automatically after every delivery. Queueing
                  # slice 2 and 3 for every package filled the queue with rework and
                  # starved new-package synthesis (4 new packages in 20 hours).
                  if forced_st == "completed" and "__TRACK__" in ("pkg", "app") and not out.get("duplicate_of"):
                      tkey = "package" if "__TRACK__" == "pkg" else "app"
                      tgt = p.get(tkey)
                      cur_sl = int(p.get("slice") or 1)
                      want_next = bool(out.get("add_slice")) and cur_sl < 6
                      if tgt and want_next:
                          next_sl = cur_sl + 1
                          already = any(
                              x.get(tkey) == tgt and int(x.get("slice") or 1) == next_sl and x.get("status") in ("pending", "in_progress", "completed")
                              for x in data.get("phases", [])
                          )
                          if not already:
                              n_idx = len(data.get("phases", [])) + 1
                              custom_goal = (out.get("next_slice_goal") or "").strip()
                              if "__TRACK__" == "pkg":
                                  cid = p.get("concept_id") or f"pkg_{tgt}"
                                  dom_tag = cid.split("_")[0] if "_" in cid else "pkg"
                                  data["phases"].append({
                                      "id": f"pkg-{dom_tag}-{n_idx:03d}",
                                      "package": tgt,
                                      "concept_id": cid,
                                      "is_hardening": True,
                                      "priority": "continuous",
                                      "slice": next_sl,
                                      "title": f"{tgt} Slice {next_sl} Hardening: " + (custom_goal[:80] if custom_goal else "Edge cases, malformed inputs, spec compliance & stress tests"),
                                      "goal": custom_goal or f"Read existing packages/{tgt}/src/ and tests/, preserve all working APIs/tests (never delete), and add comprehensive edge-case handling, error paths, and tests.",
                                      "accept": [f"ops-core/verify.sh {tgt} exits 0"],
                                      "status": "pending",
                                      "timeout_min": 90,
                                  })
                              else:
                                  data["phases"].append({
                                      "id": f"app-{n_idx:03d}",
                                      "app": tgt,
                                      "is_hardening": True,
                                      "priority": "continuous",
                                      "slice": next_sl,
                                      "title": f"{tgt} Slice {next_sl} Hardening: " + (custom_goal[:80] if custom_goal else "Persistence, concurrency, error recovery, CLI completeness & edge-case tests"),
                                      "goal": custom_goal or f"Read existing apps/{tgt}/src/ and tests/, preserve all working features/tests (never delete), and add production-grade edge-case handling, real-world features, and tests.",
                                      "accept": [f"ops-core/verify.sh {tgt} exits 0"],
                                      "status": "pending",
                                      "timeout_min": 120,
                                  })
          data["pending"] = sum(1 for p in data.get("phases", []) if p.get("status") == "pending")
          data["completed"] = sum(1 for p in data.get("phases", []) if p.get("status") == "completed")
          pfile.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
          PY
            git add phases.json
            if ! git diff --cached --quiet; then
              git commit -m "chore(phases): record worker-${MATRIX_WORKER_ID} $CLAIMED_PHASE ($OUT_ST) [skip ci]" || true
              if git push origin main; then
                break
              fi
              sleep $(( (RANDOM % (attempt * 2)) + attempt ))
            else
              break
            fi
          done
          }

          while :; do
            NOW_EPOCH=$(date -u +%s)
            ELAPSED=$(( NOW_EPOCH - START_EPOCH ))
            if [ "$ELAPSED" -ge "$DRAIN_LIMIT" ]; then
              echo "Time budget reached (${ELAPSED}s >= ${DRAIN_LIMIT}s); stopping drain."
              break
            fi
            ITER=$(( ITER + 1 ))
            echo "::group::Drain iteration $ITER (elapsed ${ELAPSED}s)"
            git -C target-repo fetch origin main >/dev/null 2>&1 || true
            git -C target-repo reset --hard origin/main >/dev/null 2>&1 || true
            git -C target-repo clean -fd >/dev/null 2>&1 || true
            rm -f "logs/worker-${MATRIX_WORKER_ID}.outcome.json" "work-worker-${MATRIX_WORKER_ID}.patch"
            CLAIMED=""
            PENDING_LEFT=0
            FORCED=""
            [ "$ITER" -eq 1 ] && FORCED="${FORCED_PHASE:-}"
            sleep $(( (MATRIX_WORKER_ID + ITER) % 5 ))
          for attempt in $(seq 1 20); do
            git rebase --abort >/dev/null 2>&1 || true
            git fetch origin main >/dev/null 2>&1 || true
            git reset --hard origin/main >/dev/null 2>&1 || true
            CLAIMED=$(python3 - "$MATRIX_WORKER_ID" "$FORCED" "$ELAPSED" "$JOB_LIMIT" "$ATTEMPTED" <<'PY'
          import json, sys
          from datetime import datetime, timezone
          from pathlib import Path
          wid, forced, elapsed, job_limit, attempted_raw = sys.argv[1], (sys.argv[2] or "").strip(), int(sys.argv[3]), int(sys.argv[4]), sys.argv[5]
          attempted = set((attempted_raw or "").split())
          pfile = Path("phases.json")
          data = json.loads(pfile.read_text(encoding="utf-8"))
          if data.get("locked", False):
              print("")
              sys.exit(0)
          phases = data.get("phases", [])
          completed = {p["id"] for p in phases if p.get("status") == "completed"}

          def target_of(p):
              # One phase per package/app is enough: slice 2 and slice 3 of the
              # same target edit the same files and collide on push.
              return p.get("package") or p.get("app") or p.get("component") or p.get("id")

          busy = {target_of(p) for p in phases if p.get("status") == "in_progress"}
          MIN_TAIL_MIN = 20

          def _fits(p):
              t = int(p.get("timeout_min") or 90)
              return elapsed + t * 60 + 600 <= job_limit

          def _tail_possible(p):
              # Near the end of the job budget a 90/120-minute phase no longer
              # fits, which used to leave the worker idle for the last hour.
              # Allow a shortened claim when at least MIN_TAIL_MIN remains.
              return elapsed + MIN_TAIL_MIN * 60 + 600 <= job_limit

          pick = None
          if forced and wid == "1":
              for p in phases:
                  if p.get("id") == forced and p.get("status") == "pending" and target_of(p) not in busy:
                      pick = p
                      break
          if pick is None:
              elig = [
                  p for p in phases
                  if p.get("status") == "pending"
                  and p.get("id") not in attempted
                  and target_of(p) not in busy
                  and all(d in completed for d in (p.get("depends_on") or []))
                  and (_fits(p) or _tail_possible(p))
              ]
              if elig:
                  # A phase queued from a real nightly-sweep failure is the only
                  # work that unblocks the release gate, so it goes first.
                  fix_elig = [p for p in elig if p.get("priority") == "fix"]
                  if fix_elig:
                      pool = fix_elig
                  else:
                      # Balance new targets and slice hardening 1:1 across workers/iterations
                      harden_elig = [p for p in elig if p.get("is_hardening")]
                      new_elig = [p for p in elig if not p.get("is_hardening")]
                      prefer_new = ((int(wid) + len(attempted)) % 2) == 1
                      if prefer_new and new_elig:
                          pool = new_elig
                      elif not prefer_new and harden_elig:
                          pool = harden_elig
                      else:
                          pool = new_elig or harden_elig or elig
                  # Deduplicate by target so two workers never claim two slices
                  # of the same package in the same tick.
                  seen = set()
                  unique = []
                  for p in pool:
                      t = target_of(p)
                      if t in seen:
                          continue
                      seen.add(t)
                      unique.append(p)
                  pick = unique[(int(wid) - 1) % len(unique)]
          if pick is not None and not _fits(pick):
              _eff = max(MIN_TAIL_MIN, (job_limit - elapsed - 600) // 60)
              print(f"clamping {pick.get('id')} timeout {pick.get('timeout_min')} -> {_eff} min to use the remaining job budget", file=__import__("sys").stderr)
              pick["timeout_min"] = _eff
          if pick is None:
              print("")
              sys.exit(0)
          pick["status"] = "in_progress"
          pick["claimed_by"] = f"worker-{wid}"
          pick["claimed_at"] = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
          data["pending"] = sum(1 for p in phases if p.get("status") == "pending")
          data["completed"] = sum(1 for p in phases if p.get("status") == "completed")
          pfile.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
          print(pick["id"])
          PY
            )
            if [ -z "$CLAIMED" ]; then
              break
            fi
            git add phases.json
            if ! git diff --cached --quiet; then
              git commit -m "chore(claim): worker-${MATRIX_WORKER_ID} claimed $CLAIMED (drain $ITER) [skip ci]" || true
              if git push origin main; then
                break
              fi
              CLAIMED=""
              # Jittered exponential backoff + a fresh fetch of the ref: a burst
              # of simultaneous claims is exactly what makes GitHub refuse a push.
              sleep $(( (RANDOM % (attempt * 2)) + attempt ))
            else
              break
            fi
          done

            PENDING_LEFT=$(jq '[.phases[] | select(.status == "pending")] | length' phases.json 2>/dev/null || echo 0)
            PENDING_LEFT=$(printf '%s' "$PENDING_LEFT" | tr -cd '0-9')
            if [ -z "$CLAIMED" ]; then
              if [ "${IDLE_TRIES:-0}" = "0" ]; then
                if [ "$PENDING_LEFT" -gt 0 ]; then
                  echo "No claimable phase while $PENDING_LEFT pending (deps/busy/time budget); triggering auditor synthesis."
                  gh workflow run auditor.yml -f force=true -R "$GITHUB_REPOSITORY" 2>/dev/null || true
                elif [ "$PENDING_LEFT" -le __MAX_WORKERS__ ]; then
                  gh workflow run auditor.yml -R "$GITHUB_REPOSITORY" 2>/dev/null || true
                fi
              fi
              IDLE_TRIES=$(( ${IDLE_TRIES:-0} + 1 ))
              BUSY_LEFT=$(jq '[.phases[] | select(.status == "in_progress")] | length' phases.json 2>/dev/null || echo 0)
              BUSY_LEFT=$(printf '%s' "$BUSY_LEFT" | tr -cd '0-9')
              if [ "$IDLE_TRIES" -le 10 ] && { [ "$PENDING_LEFT" -gt 0 ] || [ "$BUSY_LEFT" -gt 0 ]; }; then
                echo "No claimable phase yet ($PENDING_LEFT pending, $BUSY_LEFT in progress); waiting for the queue or a landing to free work (idle try $IDLE_TRIES/10)."
                echo "::endgroup::"
                sleep 60
                continue
              fi
              echo "No claimable phase remains; stopping drain."
              echo "::endgroup::"
              break
            fi
            IDLE_TRIES=0
            echo "Claimed $CLAIMED for worker ${MATRIX_WORKER_ID} (iteration $ITER)."
            ops-core/dispatch.sh run "$CLAIMED" || echo "::warning::Dispatch for $CLAIMED exited non-zero; landing its state."
            ( land_phase "$CLAIMED" ) || echo "::warning::Landing for $CLAIMED failed; its phase remains in_progress for the next run."
            ATTEMPTED="$ATTEMPTED $CLAIMED"
            INC_KIND=$(jq -r '.inc // ""' "logs/worker-${MATRIX_WORKER_ID}.outcome.json" 2>/dev/null || echo "")
            if [ "$INC_KIND" = "inc_defer" ]; then
              echo "::warning::Quota/infra limit reached on worker ${MATRIX_WORKER_ID} (key slot ${SLOT}); verified WIP checkpoint/patch and terminating to respawn on a fresh VM."
              echo "quota_hit=true" >> "$GITHUB_OUTPUT"
              rm -f "logs/worker-${MATRIX_WORKER_ID}.outcome.json"
              echo "::endgroup::"
              break
            fi
            rm -f "logs/worker-${MATRIX_WORKER_ID}.outcome.json"
            echo "::endgroup::"
          done
"""


def worker_yml(ops_repo: str, target_repo: str, track: str, org_name: str, cron_expr: str, max_workers: int = 18) -> str:
    install_lean4 = ""
    if track == "rean":
        install_lean4 = """
      - name: Cache Lean 4 Toolchain (elan)
        uses: actions/cache@0057852bfaa89a56745cba8c7296529d2fc39830 # v4
        with:
          path: ~/.elan
          key: elan-lean4-stable-${{ runner.os }}

      - name: Install Real Lean 4 Toolchain (elan + lean4:stable)
        run: |
          if ! command -v lean >/dev/null 2>&1 && [ ! -x "$HOME/.elan/bin/lean" ]; then
            curl -fsSL https://raw.githubusercontent.com/leanprover/elan/master/elan-init.sh | sh -s -- -y --default-toolchain leanprover/lean4:stable
          fi
          echo "$HOME/.elan/bin" >> "$GITHUB_PATH"
          "$HOME/.elan/bin/lean" --version
"""
    clone_rb_pkg = ""
    if track == "pkg":
        clone_rb_pkg = """
      - name: Clone Global Registry Index (authorss81/rb-pkg)
        env:
          CROSS_TOKEN: ${{ secrets.GH_PAT || secrets.RB_ECOSYSTEM_TOKEN || secrets.REDBLUE_TOKEN }}
        run: |
          if [ -n "$CROSS_TOKEN" ]; then
            git clone --depth 20 "https://x-access-token:${CROSS_TOKEN}@github.com/authorss81/rb-pkg.git" rb-pkg
          else
            git clone --depth 20 "https://github.com/authorss81/rb-pkg.git" rb-pkg
          fi
          git -C rb-pkg config user.name "rbops-bot"
          git -C rb-pkg config user.email "rbops-bot@users.noreply.github.com"
"""
    tmpl = """name: Autonomous Pipeline Worker

on:
  schedule:
    - cron: "0 */2 * * *"
  workflow_dispatch:
    inputs:
      worker_id:
        description: "Worker slot (1..12)"
        required: false
        default: "1"
      key_slot:
        description: "OPENCODE_KEY slot (1..20)"
        required: false
        default: ""
      phase_id:
        description: "Optional specific phase id to execute"
        required: false
        default: ""
      quota_streak:
        description: "Consecutive quota-exhausted restarts"
        required: false
        default: "0"

permissions:
  contents: write
  actions: write

concurrency:
  group: __SAFE_GROUP__-worker-${{ inputs.worker_id || '1' }}
  cancel-in-progress: false

jobs:
  prepare:
    name: Prepare Single Worker & Queue Preflight
    runs-on: ubuntu-latest
    timeout-minutes: 5
    outputs:
      should_run: ${{ steps.preflight.outputs.should_run }}
      worker_id: ${{ steps.preflight.outputs.worker_id }}
      key_slot: ${{ steps.preflight.outputs.key_slot }}
      max_keys: ${{ steps.preflight.outputs.max_keys }}
      quota_streak: ${{ steps.preflight.outputs.quota_streak }}
      push_ready: ${{ steps.preflight.outputs.push_ready }}
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4

      - name: Unblock Resolved [BLOCKED_BY_CORE] Phases & Resolve Key Slot
        id: preflight
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
          K1: ${{ secrets.OPENCODE_KEY_1 }}
          K2: ${{ secrets.OPENCODE_KEY_2 }}
          K3: ${{ secrets.OPENCODE_KEY_3 }}
          K4: ${{ secrets.OPENCODE_KEY_4 }}
          K5: ${{ secrets.OPENCODE_KEY_5 }}
          K6: ${{ secrets.OPENCODE_KEY_6 }}
          K7: ${{ secrets.OPENCODE_KEY_7 }}
          K8: ${{ secrets.OPENCODE_KEY_8 }}
          K9: ${{ secrets.OPENCODE_KEY_9 }}
          K10: ${{ secrets.OPENCODE_KEY_10 }}
          K11: ${{ secrets.OPENCODE_KEY_11 }}
          K12: ${{ secrets.OPENCODE_KEY_12 }}
          K13: ${{ secrets.OPENCODE_KEY_13 }}
          K14: ${{ secrets.OPENCODE_KEY_14 }}
          K15: ${{ secrets.OPENCODE_KEY_15 }}
          K16: ${{ secrets.OPENCODE_KEY_16 }}
          K17: ${{ secrets.OPENCODE_KEY_17 }}
          K18: ${{ secrets.OPENCODE_KEY_18 }}
          K19: ${{ secrets.OPENCODE_KEY_19 }}
          K20: ${{ secrets.OPENCODE_KEY_20 }}
          IN_WORKER_ID: ${{ inputs.worker_id || '1' }}
          IN_KEY_SLOT: ${{ inputs.key_slot }}
          IN_QUOTA_STREAK: ${{ inputs.quota_streak || '0' }}
          CROSS_TOKEN: ${{ secrets.GH_PAT || secrets.RB_ECOSYSTEM_TOKEN || secrets.REDBLUE_TOKEN }}
          DEPLOY_KEY: ${{ secrets.REDBLUE_DEPLOY_KEY || secrets.TARGET_DEPLOY_KEY }}
        run: |
          python3 - <<'PY' > /tmp/preflight_out.txt
          import json, os, subprocess, time

          with open("phases.json", "r", encoding="utf-8") as fh:
              data = json.load(fh)

          phases = data.get("phases", [])
          changed = False
          for p in phases:
              if p.get("status") != "deferred_upstream":
                  continue
              inum = p.get("upstream_issue_number")
              if not inum:
                  continue
              proc = subprocess.run(
                  ["gh", "api", f"repos/authorss81/rbops/issues/{inum}", "--jq", ".state"],
                  capture_output=True, text=True
              )
              if proc.returncode == 0 and proc.stdout.strip() == "closed":
                  reopened = int(p.get("reopened_count") or 0)
                  if reopened >= 2:
                      p["status"] = "blocked_permanent"
                  else:
                      p["status"] = "pending"
                      p["attempts"] = 0
                      p["reopened_count"] = reopened + 1
                  changed = True

          if changed:
              data["pending"] = sum(1 for p in phases if p.get("status") == "pending")
              data["completed"] = sum(1 for p in phases if p.get("status") == "completed")
              with open("phases.json", "w", encoding="utf-8", newline="\\n") as fh:
                  json.dump(data, fh, indent=2)
                  fh.write("\\n")

          locked = bool(data.get("locked", False)) or os.path.exists("phases/.stop")
          completed = {p["id"] for p in phases if p.get("status") == "completed"}
          eligible = [
              p["id"] for p in phases
              if p.get("status") == "pending"
              and all(d in completed for d in (p.get("depends_on") or []))
          ]

          active_slots = [idx for idx in range(1, 21) if os.environ.get(f"K{idx}", "").strip()]
          max_keys = len(active_slots)
          wid = max(1, int(os.environ.get("IN_WORKER_ID") or "1"))
          raw_k = (os.environ.get("IN_KEY_SLOT") or "").strip()
          kslot = int(raw_k) if raw_k.isdigit() else (active_slots[(int(time.time() // 7200) + wid - 1) % max_keys] if max_keys else 1)
          if max_keys and kslot not in active_slots:
              kslot = active_slots[(wid - 1) % max_keys]
          qstreak = int(os.environ.get("IN_QUOTA_STREAK") or "0")

          push_ready = bool(os.environ.get("CROSS_TOKEN", "").strip() or os.environ.get("DEPLOY_KEY", "").strip())
          should_run = (not locked) and len(eligible) > 0

          print(f"should_run={'true' if should_run else 'false'}")
          print(f"worker_id={wid}")
          print(f"key_slot={kslot}")
          print(f"max_keys={max_keys}")
          print(f"quota_streak={qstreak}")
          print(f"push_ready={'true' if push_ready else 'false'}")
          PY
          if ! git diff --quiet phases.json; then
            git config user.name "rbops-bot"
            git config user.email "rbops-bot@users.noreply.github.com"
            git add phases.json
            git commit -m "chore(unblock): re-queue phases resolved by authorss81/rbops [skip ci]" || true
            git push origin main || true
          fi
          cat /tmp/preflight_out.txt >> "$GITHUB_OUTPUT"

  execute:
    name: Execute Worker ${{ needs.prepare.outputs.worker_id }} (Key ${{ needs.prepare.outputs.key_slot }})
    needs: [prepare]
    if: needs.prepare.outputs.should_run == 'true'
    runs-on: ubuntu-latest
    timeout-minutes: 350
    outputs:
      quota_hit: ${{ steps.drain.outputs.quota_hit }}

    steps:
      - name: Checkout Ops Repository
        uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4

      - name: Record Job Start Time
        id: job_timer
        run: echo "start_epoch=$(date -u +%s)" >> "$GITHUB_OUTPUT"

      - name: Install System Utilities & OpenCode CLI (latest)
        run: |
          sudo apt-get update -qq && sudo apt-get install -y -qq jq ripgrep curl__INSTALL_OS_TOOLS__
          for _i in 1 2 3 4 5; do
            curl -fsSL --retry 4 --retry-delay 5 https://opencode.ai/install | bash && break
            sleep 5
          done
          "$HOME/.opencode/bin/opencode" --version
          echo "$HOME/.opencode/bin" >> "$GITHUB_PATH"
__INSTALL_LEAN4__

      - name: Configure Global OpenCode Permissions
        run: |
          mkdir -p "$HOME/.config/opencode"
          cat > "$HOME/.config/opencode/opencode.json" <<'JSON'
          {
            "$schema": "https://opencode.ai/config.json",
            "default_agent": "build",
            "permission": {
              "external_directory": { "**": "allow" },
              "bash": "allow",
              "edit": "allow",
              "webfetch": "allow"
            },
            "agent": {
              "reviewer": {
                "mode": "primary",
                "permission": {
                  "edit": "deny",
                  "write": "deny",
                  "bash": "deny",
                  "task": "deny",
                  "webfetch": "deny",
                  "websearch": "deny",
                  "external_directory": "deny",
                  "todowrite": "deny",
                  "skill": "deny",
                  "lsp": "deny",
                  "question": "deny",
                  "doom_loop": "deny"
                }
              }
            },
            "provider": {
              "opencode": {
                "options": {
                  "headerTimeout": 60000,
                  "chunkTimeout": 45000
                }
              }
            }
          }
          JSON

      - name: Install Prebuilt Redblue Compiler (`rb`)
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          sudo mkdir -p /usr/local/bin
          if gh release download --repo authorss81/redblue --pattern "rb" --dir /tmp --clobber 2>/dev/null; then
            sudo mv /tmp/rb /usr/local/bin/rb
            sudo chmod +x /usr/local/bin/rb
            rb version
          else
            echo "::warning::Prebuilt 'rb' release asset missing on authorss81/redblue; falling back to cargo build --release"
            git clone --depth 1 https://github.com/authorss81/redblue.git /tmp/redblue-src
            cargo build --release --manifest-path /tmp/redblue-src/Cargo.toml --bin rb
            sudo cp /tmp/redblue-src/target/release/rb /usr/local/bin/rb
            sudo chmod +x /usr/local/bin/rb
            rb version
          fi

      - name: Clone Target Repository Read-Only (__TARGET_REPO__)
        id: target_git
        run: |
          git clone --depth 50 "https://github.com/__TARGET_REPO__.git" target-repo
          git -C target-repo config user.name "rbops-bot"
          git -C target-repo config user.email "rbops-bot@users.noreply.github.com"
          echo "can_push=${{ needs.prepare.outputs.push_ready }}" >> "$GITHUB_OUTPUT"
__CLONE_RB_PKG__
__WORKER_ROUNDS__

      - name: Snapshot Unlanded Worker Patch (if any)
        if: always()
        shell: bash
        run: |
          WID="${{ needs.prepare.outputs.worker_id }}"
          if [ -d target-repo/.git ] && [ ! -s "work-worker-${WID}.patch" ]; then
            git -C target-repo add -N . 2>/dev/null || true
            git -C target-repo diff HEAD > "work-worker-${WID}.patch" 2>/dev/null || true
            [ -s "work-worker-${WID}.patch" ] || rm -f "work-worker-${WID}.patch"
          fi

      - name: Upload Worker Logs & Patch Artifacts
        if: always()
        uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4
        with:
          name: worker-${{ needs.prepare.outputs.worker_id }}-artifacts
          path: |
            logs/
            work-worker-*.patch
          retention-days: 14
          if-no-files-found: ignore

  retrigger:
    needs: [prepare, execute]
    if: always()
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - name: Instant Auto-Retrigger (Fresh VM + Rotated Key on Quota)
        env:
          GH_TOKEN: ${{ secrets.GH_PAT || secrets.RB_ECOSYSTEM_TOKEN || secrets.REDBLUE_TOKEN || secrets.GITHUB_TOKEN }}
        run: |
          [ ! -f phases/.stop ] || { echo "phases/.stop present; skipping retrigger."; exit 0; }
          PENDING=$(jq '[.phases[] | select(.status == "pending")] | length' phases.json 2>/dev/null || echo 0)
          IN_PROGRESS=$(jq '[.phases[] | select(.status == "in_progress")] | length' phases.json 2>/dev/null || echo 0)
          CLAIMABLE=$(python3 - <<'PY'
          import json
          data = json.load(open("phases.json", encoding="utf-8"))
          ph = data.get("phases", [])
          comp = {p["id"] for p in ph if p.get("status") == "completed"}
          def tgt(p):
              return p.get("package") or p.get("app") or p.get("component") or p.get("id")
          busy = {tgt(p) for p in ph if p.get("status") == "in_progress"}
          print(sum(1 for p in ph if p.get("status") == "pending"
                    and tgt(p) not in busy
                    and all(d in comp for d in (p.get("depends_on") or []))))
          PY
          )
          REMAINING=$((PENDING + IN_PROGRESS))
          LOW_WATERMARK=__MAX_WORKERS__
          [ "$LOW_WATERMARK" -lt 2 ] && LOW_WATERMARK=2
          WID="${{ needs.prepare.outputs.worker_id || '1' }}"
          KSLOT="${{ needs.prepare.outputs.key_slot || '1' }}"
          MKEYS="${{ needs.prepare.outputs.max_keys || '1' }}"
          [ "${MKEYS:-0}" -ge 1 ] 2>/dev/null || MKEYS=1
          QSTREAK="${{ needs.prepare.outputs.quota_streak || '0' }}"
          QHIT="${{ needs.execute.outputs.quota_hit || 'false' }}"
          if [ "$CLAIMABLE" -le "$LOW_WATERMARK" ] && [ "$WID" = "1" ]; then
            echo "Claimable queue at/below watermark ($CLAIMABLE <= $LOW_WATERMARK); triggering auditor.yml."
            gh workflow run auditor.yml -R "$GITHUB_REPOSITORY" || echo "::warning::Auditor dispatch failed."
          fi
          if [ "$REMAINING" -gt 0 ]; then
            if [ "${WID:-1}" -gt "__MAX_WORKERS__" ]; then
              echo "Worker $WID exceeds __MAX_WORKERS__; stopping self-retrigger."
              exit 0
            fi
            if [ "$QHIT" = "true" ]; then
              NEXT_KEY=$(( (KSLOT % MKEYS) + 1 ))
              NEXT_STREAK=$(( QSTREAK + 1 ))
              if [ "$NEXT_STREAK" -ge 3 ]; then
                echo "Quota exhausted $NEXT_STREAK consecutive times on worker $WID; sleeping 120s (max 2m) before fresh VM respawn."
                sleep 120
              else
                sleep 5
              fi
              gh workflow run worker.yml -f worker_id="$WID" -f key_slot="$NEXT_KEY" -f quota_streak="$NEXT_STREAK" -R "$GITHUB_REPOSITORY" || echo "::warning::Quota-rotation dispatch failed."
            else
              sleep 5
              gh workflow run worker.yml -f worker_id="$WID" -f key_slot="$KSLOT" -f quota_streak="0" -R "$GITHUB_REPOSITORY" || echo "::warning::Auto-retrigger dispatch failed."
              if [ "$WID" = "1" ] && [ "__MAX_WORKERS__" -gt 1 ] && { [ "${{ github.event_name }}" = "schedule" ] || [ "$QSTREAK" -gt 0 ]; }; then
                echo "Quota healthy on worker 1; waking workers 2..__MAX_WORKERS__."
                for W in $(seq 2 __MAX_WORKERS__); do
                  WK=$(( ((W - 1) % MKEYS) + 1 ))
                  gh workflow run worker.yml -f worker_id="$W" -f key_slot="$WK" -f quota_streak="0" -R "$GITHUB_REPOSITORY" || true
                done
              fi
            fi
          fi
"""
    safe_group = ops_repo.replace("/", "-")
    return (
        tmpl.replace("__WORKER_ROUNDS__", WORKER_DRAIN)
        .replace("__CRON__", cron_expr)
        .replace("__SAFE_GROUP__", safe_group)
        .replace("__TRACK__", track)
        .replace("__TARGET_REPO__", target_repo)
        .replace("__CLONE_RB_PKG__", clone_rb_pkg)
        .replace("__INSTALL_LEAN4__", install_lean4)
        .replace("__INSTALL_OS_TOOLS__", " qemu-system-x86 grub-pc-bin grub-common xorriso mtools" if track == "rbos" else "")
        .replace("__ORG_NAME__", org_name)
        .replace("__MAX_WORKERS__", str(max_workers))
    )


def worker_dispatcher_yml(ops_repo: str, track: str, cron_expr: str, max_workers: int = 12) -> str:
    effective_max = 1 if track in ("rbos",) else max_workers
    safe_group = ops_repo.replace("/", "-")
    return f"""name: Autonomous Worker Pool Dispatcher

on:
  workflow_dispatch:
    inputs:
      phase_id:
        description: "Optional specific phase id for worker 1"
        required: false
        default: ""
  repository_dispatch:
    types: [worker_tick]
  schedule:
    - cron: '{cron_expr}'

permissions:
  contents: write
  actions: write

concurrency:
  group: {safe_group}-dispatcher
  cancel-in-progress: false

jobs:
  dispatch:
    name: Dispatch Independent Worker Workflows (<= {effective_max})
    runs-on: ubuntu-latest
    timeout-minutes: 5
    env:
      GH_TOKEN: ${{{{ secrets.GH_PAT || secrets.RB_ECOSYSTEM_TOKEN || secrets.REDBLUE_TOKEN || secrets.GITHUB_TOKEN }}}}
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4

      - name: Clean Orphans (when 0 workers running) & Dispatch 1..{effective_max}
        run: |
          [ ! -f phases/.stop ] || {{ echo "phases/.stop present; skipping dispatch."; exit 0; }}
          ACTIVE=$(gh api "repos/$GITHUB_REPOSITORY/actions/workflows/worker.yml/runs?per_page=30" --jq '[.workflow_runs[] | select(.status == "in_progress" or .status == "queued")] | length' 2>/dev/null || echo 0)
          if [ "${{ACTIVE:-0}}" -eq 0 ]; then
            python3 - <<'PY'
          import json
          pfile = "phases.json"
          data = json.load(open(pfile, encoding="utf-8"))
          changed = False
          for p in data.get("phases", []):
              if p.get("status") == "in_progress":
                  p["status"] = "pending"
                  p.pop("claimed_by", None)
                  p.pop("claimed_at", None)
                  changed = True
          if changed:
              data["pending"] = sum(1 for p in data.get("phases", []) if p.get("status") == "pending")
              open(pfile, "w", encoding="utf-8").write(json.dumps(data, indent=2) + "\\n")
          PY
            if ! git diff --quiet phases.json; then
              git config user.name "rbops-bot"
              git config user.email "rbops-bot@users.noreply.github.com"
              git add phases.json
              git commit -m "chore(recover): release orphaned in_progress phases [skip ci]" || true
              git push origin main || true
            fi
          fi
          PENDING=$(jq '[.phases[] | select(.status == "pending")] | length' phases.json 2>/dev/null || echo 0)
          [ "${{PENDING:-0}}" -gt 0 ] || {{ echo "No pending phases."; exit 0; }}
          NEEDED={effective_max}
          [ "$PENDING" -lt "$NEEDED" ] && NEEDED="$PENDING"
          OK_CNT=0
          FAIL_CNT=0
          for wid in $(seq 1 "$NEEDED"); do
            if [ "$wid" = "1" ] && [ -n "${{{{ inputs.phase_id }}}}" ]; then
              if gh workflow run worker.yml -f worker_id="$wid" -f key_slot="$wid" -f phase_id="${{{{ inputs.phase_id }}}}" -R "$GITHUB_REPOSITORY"; then
                OK_CNT=$((OK_CNT + 1))
              else
                FAIL_CNT=$((FAIL_CNT + 1))
              fi
            else
              if gh workflow run worker.yml -f worker_id="$wid" -f key_slot="$wid" -R "$GITHUB_REPOSITORY"; then
                OK_CNT=$((OK_CNT + 1))
              else
                FAIL_CNT=$((FAIL_CNT + 1))
              fi
            fi
            sleep 1
          done
          if [ "$OK_CNT" -eq 0 ] && [ "$FAIL_CNT" -gt 0 ]; then
            echo "::error::All $FAIL_CNT worker dispatches failed (check GH_PAT Actions: write / workflow scope)." >&2
            exit 1
          fi
"""


def auditor_yml(ops_repo: str, target_repo: str, track: str, domain_key: str, max_workers: int = 18) -> str:
    low_watermark = max(2, max_workers)
    tmpl = """name: Autonomous Gap Auditor & Phase Synthesizer

on:
  schedule:
    - cron: '0 3 * * *'
  repository_dispatch:
    types: [audit_tick, core_resolved]
  workflow_dispatch:
    inputs:
      force:
        description: "Run gap synthesis even if pending > low_watermark"
        required: false
        type: boolean
        default: false

permissions:
  contents: write
  actions: write

concurrency:
  group: auditor-__OPS_REPO__
  cancel-in-progress: false

jobs:
  audit:
    name: Gap Audit & Phase Synthesis (__OPS_REPO__)
    runs-on: ubuntu-latest
    timeout-minutes: 25

    steps:
      - name: Checkout Ops Repository
        uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4

      - name: Checkout Target Repository (__TARGET_REPO__)
        uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
        with:
          repository: __TARGET_REPO__
          path: target-repo

      - name: Checkout Global Registry (authorss81/rb-pkg)
        if: __IS_PKG__
        uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
        with:
          repository: authorss81/rb-pkg
          path: rb-pkg
          token: ${{ secrets.GH_PAT || secrets.RB_ECOSYSTEM_TOKEN || secrets.REDBLUE_TOKEN || secrets.GITHUB_TOKEN }}

      - name: Unblock Resolved & Synthesize Missing Phases
        env:
          GH_TOKEN: ${{ secrets.GH_PAT || secrets.RB_ECOSYSTEM_TOKEN || secrets.REDBLUE_TOKEN || secrets.GITHUB_TOKEN }}
          RAW_KEY_1: ${{ secrets.OPENCODE_KEY_1 }}
          RAW_KEY_2: ${{ secrets.OPENCODE_KEY_2 }}
          RAW_KEY_3: ${{ secrets.OPENCODE_KEY_3 }}
          RAW_KEY_4: ${{ secrets.OPENCODE_KEY_4 }}
          FORCE_AUDIT: ${{ github.event.inputs.force || 'false' }}
        run: |
          unset OPENCODE_API_KEY AUDITOR_KEYS_CSV || true
          git config user.name "rbops-auditor"
          git config user.email "rbops-bot@users.noreply.github.com"
          ADDED_COUNT=0
          for attempt in 1 2 3 4 5; do
            git rebase --abort 2>/dev/null || true
            git fetch origin main || true
            git reset --hard origin/main || true
            ADDED_COUNT=$(python3 - <<'PY'
          import json, os, subprocess
          from pathlib import Path

          with open("phases.json", "r", encoding="utf-8") as fh:
              data = json.load(fh)

          if data.get("locked", False):
              print("Track locked; auditor standing by.", file=__import__("sys").stderr)
              print("0")
              raise SystemExit(0)

          phases = data.get("phases", [])
          added = []
          for p in phases:
              if p.get("status") == "needs_human":
                  # Do NOT retire it. Retiring turned every exhausted phase into a
                  # dead row (165 packages, 35 apps) while the real cause was a
                  # boilerplate goal plus zero-edit model turns, not a defect in the
                  # target. Re-arm it instead: attempts reset, and the goal starts
                  # with a concrete instruction so the next turn has something to do.
                  if p.get("duplicate_of") or p.get("upstream_issue_number"):
                      p["status"] = "blocked_permanent"
                      p["retired_reason"] = "duplicate or upstream-blocked; see duplicate_of/upstream_issue"
                      continue
                  target = p.get("package") or p.get("app") or p.get("component") or ""
                  if target:
                      area = "packages" if p.get("package") else ("apps" if p.get("app") else "src")
                      p["goal"] = (
                          f"Requeued after retirement. Work only inside {area}/{target}/: read src/ and tests/, "
                          f"then WRITE code. Add at least one new edge-case/failure test per public function that "
                          f"tests/ does not already cover, and fix src/ so all tests (old and new) pass. "
                          f"Original goal: " + str(p.get("goal") or p.get("title") or "")
                      )[:1800]
                  p["status"] = "pending"
                  p["attempts"] = 0
                  p["deferred_attempts"] = 0
                  p.pop("retired_reason", None)
                  p["requeued_at"] = __import__("datetime").datetime.now(
                      __import__("datetime").timezone.utc
                  ).strftime("%Y-%m-%dT%H:%M:%SZ")
              if p.get("status") != "deferred_upstream":
                  continue
              inum = p.get("upstream_issue_number")
              if not inum:
                  continue
              proc = subprocess.run(
                  ["gh", "api", f"repos/authorss81/rbops/issues/{inum}", "--jq", ".state"],
                  capture_output=True, text=True
              )
              if proc.returncode == 0 and proc.stdout.strip() == "closed":
                  reopened = int(p.get("reopened_count") or 0)
                  p["status"] = "blocked_permanent" if reopened >= 2 else "pending"
                  if p["status"] == "pending":
                      p["attempts"] = 0
                      p["reopened_count"] = reopened + 1

          # Same splice as the worker preflight: retired phases never complete, so
          # dependents inherit the retired phase's own dependencies instead of
          # waiting on it forever.
          retired_ids = {p["id"] for p in phases if p.get("status") == "blocked_permanent"}
          if retired_ids:
              deps_map = {p["id"]: list(p.get("depends_on") or []) for p in phases}

              def _live_deps(pid, seen=None):
                  seen = set() if seen is None else seen
                  if pid in seen:
                      return []
                  if pid not in retired_ids:
                      return [pid]
                  seen.add(pid)
                  out = []
                  for dep in deps_map.get(pid, []):
                      for live in _live_deps(dep, seen):
                          if live not in out:
                              out.append(live)
                  return out

              for p in phases:
                  if p.get("status") != "pending":
                      continue
                  deps = list(p.get("depends_on") or [])
                  if not any(d in retired_ids for d in deps):
                      continue
                  merged = []
                  for dep in deps:
                      for live in _live_deps(dep):
                          if live not in merged:
                              merged.append(live)
                  if merged != deps:
                      p["depends_on"] = merged

          pending = [p for p in phases if p.get("status") == "pending"]
          pending_new = [p for p in pending if not p.get("is_hardening")]
          force = os.environ.get("FORCE_AUDIT", "false").lower() == "true"

          # A pending phase that no worker can claim (unmet deps, target busy, or
          # a timeout that no longer fits) must not keep the auditor asleep. Count
          # claimable new-target phases, not raw pending rows.
          completed_ids = {p["id"] for p in phases if p.get("status") == "completed"}
          busy_targets = {
              p.get("package") or p.get("app") or p.get("component") or p.get("id")
              for p in phases if p.get("status") == "in_progress"
          }

          def _claimable(p):
              t = p.get("package") or p.get("app") or p.get("component") or p.get("id")
              return t not in busy_targets and all(d in completed_ids for d in (p.get("depends_on") or []))

          claimable_new = [p for p in pending_new if _claimable(p)]

          if len(claimable_new) > __LOW_WATERMARK__ and not force:
              print(f"Queue healthy with {len(claimable_new)} claimable new-target phases ({len(pending_new)} pending, {len(pending)} total) (> __LOW_WATERMARK__); no audit synthesis needed.", file=__import__("sys").stderr)
              print("0")
              raise SystemExit(0)

          track = "__TRACK__"
          domain = "__DOMAIN_KEY__"
          existing_targets = {
              p.get("package") or p.get("app") or p.get("component") or p.get("id")
              for p in phases
          }

          batch_size = max(30, __LOW_WATERMARK__ * 2) if track in ("pkg", "app") else max(6, __LOW_WATERMARK__ * 2)
          if track == "pkg":
              pkg_dir = Path("target-repo/packages")
              existing_dirs = {p.name for p in pkg_dir.iterdir() if p.is_dir()} if pkg_dir.exists() else set()
              tax_root = Path("rb-pkg/taxonomy") if domain == "all" else Path(f"rb-pkg/taxonomy/{domain}")
              idx = len(phases) + 1
              indexed_names = {p.stem for p in Path("rb-pkg/index").rglob("*.json")} if Path("rb-pkg/index").exists() else set()
              leased_names = {p.stem for p in Path("rb-pkg/leases").glob("*.json")} if Path("rb-pkg/leases").exists() else set()
              if tax_root.exists():
                  for tf in sorted(tax_root.rglob("*.json")):
                      tax = json.loads(tf.read_text(encoding="utf-8"))
                      dom_tag = tax.get("domain", domain)
                      for concept in tax.get("concepts", []):
                          cname = concept["canonical_name"]
                          cid = concept["id"]
                          if cname in existing_targets or cname in existing_dirs or cname in indexed_names or cname in leased_names:
                              continue
                          if Path(f"rb-pkg/capabilities/{cid}.json").exists():
                              continue
                          phases.append({
                              "id": f"pkg-{dom_tag}-{idx:03d}",
                              "package": cname,
                              "concept_id": cid,
                              "title": concept["title"],
                              "goal": f"Implement pure-Redblue package '{cname}' ({cid})",
                              "accept": [
                                  f"ops-core/verify.sh {cname} exits 0",
                                  "Required functions implemented: " + ", ".join(concept.get("required_functions", []))
                              ],
                              "status": "pending",
                              "timeout_min": 90
                          })
                          existing_targets.add(cname)
                          added.append(cname)
                          idx += 1
                          if len(added) >= batch_size:
                              break
                      if len(added) >= batch_size:
                          break
          elif track == "rbos":
              candidates = [
                  ("nvme-disk", 2, 4, "Tier 2 Driver: NVMe PCIe block queue driver & QEMU verification"),
                  ("usb-hid-mouse", 2, 4, "Tier 2 Driver: USB xHCI mouse & tablet HID event driver"),
                  ("acpi-power", 2, 4, "Tier 2 Driver: ACPI FADT parser & soft-poweroff S5 controller"),
                  ("virtio-snd", 2, 4, "Tier 2 Driver: VirtIO-Sound PCM audio stream queue driver"),
                  ("sim-ipc-pipes", 1, 5, "Tier 1 OS Simulator: POSIX pipes, ring buffers & signals test suite"),
              ]
              idx = len(phases) + 1
              for comp, tier, layer, title in candidates:
                  if comp in existing_targets:
                      continue
                  phases.append({
                      "id": f"rbos-{idx:03d}",
                      "tier": tier,
                      "layer": layer,
                      "component": comp,
                      "title": title,
                      "goal": title,
                      "accept": [f"ops-core/verify.sh {comp} exits 0"],
                      "depends_on": [phases[-1]["id"]] if phases else [],
                      "status": "pending",
                      "timeout_min": 120,
                  })
                  added.append(comp)
                  idx += 1
                  if len(added) >= 3:
                      break
          elif track == "app":
              candidates = [
                  ("rb-redis", "rb-redis Slice 2: Concurrent TCP listener & multi-client event loop"),
                  ("rb-express", "rb-express Slice 2: Streaming body parser, CORS & structured error middleware"),
                  ("rb-proxy", "rb-proxy Slice 2: Round-robin health checks & WebSocket upgrade tunnel"),
                  ("rb-auth", "rb-auth Slice 2: Argon2/HMAC key rotation & refresh token revocation store"),
                  ("btop-rb", "btop-rb: Multi-panel CPU/Memory sparkline resource monitor TUI"),
              ]
              idx = len(phases) + 1
              for app_name, title in candidates:
                  if title in {p.get("title") for p in phases}:
                      continue
                  phases.append({
                      "id": f"app-{idx:03d}",
                      "app": app_name,
                      "title": title,
                      "status": "pending",
                      "timeout_min": 120,
                  })
                  added.append(f"{app_name}:{idx:03d}")
                  idx += 1
                  if len(added) >= 3:
                      break
          elif track == "rean":
              candidates = [
                  ("binomial_theorem", "Translate & Soundness-Audit Theorem: Binomial Expansion Identity"),
                  ("cauchy_schwarz", "Translate & Soundness-Audit Theorem: Cauchy-Schwarz Inequality"),
                  ("chinese_remainder", "Translate & Soundness-Audit Theorem: Chinese Remainder Theorem"),
                  ("lagrange_theorem", "Translate & Soundness-Audit Theorem: Lagrange Subgroup Index Theorem"),
              ]
              idx = len(phases) + 1
              for comp, title in candidates:
                  if comp in existing_targets:
                      continue
                  phases.append({
                      "id": f"rean-{idx:03d}",
                      "component": comp,
                      "title": title,
                      "goal": f"Add theorems/{comp}.rb and modules/ entry passing verifier invariants",
                      "accept": [f"ops-core/verify.sh {comp} exits 0"],
                      "status": "pending",
                      "timeout_min": 90,
                  })
                  added.append(comp)
                  idx += 1
                  if len(added) >= 3:
                      break

          # O(1) round-robin Slice hardening cursor: guarantees min_slices >= 3 before moving to Slice 4..10
          if track in ("pkg", "app"):
              from collections import Counter
              tkey = "package" if track == "pkg" else "app"
              min_slices = 3
              max_slices = 10
              slice_counts = Counter(p.get(tkey) for p in phases if p.get(tkey))
              completed_base = [p for p in phases if p.get("status") == "completed" and not p.get("is_hardening") and p.get(tkey)]
              # Never queue hardening for a target that already has pending or
              # in-progress work: two phases of one package collide on push and one
              # worker's work is silently lost.
              busy_targets = {p.get(tkey) for p in phases if p.get(tkey) and p.get("status") in ("pending", "in_progress")}
              # Keep a 1:1 ratio between slice hardening and new package/app synthesis.
              harden_quota = max(2, batch_size // 2)
              harden_picks = []
              if completed_base:
                  cur = int(data.get("harden_cursor", 0)) % len(completed_base)
                  # Pass 1: advance targets < min_slices (prioritize 2->3 so packages reach 3+, then 1->2), then Pass 2: up to max_slices
                  for target_cap, min_existing in ((min_slices, 2), (min_slices, 1), (max_slices, 1)):
                      if len(harden_picks) >= harden_quota:
                          break
                      checked = 0
                      while checked < len(completed_base) and len(harden_picks) < harden_quota:
                          cand = completed_base[(cur + checked) % len(completed_base)]
                          cname = cand[tkey]
                          sc = slice_counts[cname]
                          if min_existing <= sc < target_cap and cname not in {h[0] for h in harden_picks} and cname not in busy_targets:
                              harden_picks.append((cname, cand.get("concept_id", f"{track}_{cname}"), sc + 1))
                          checked += 1
                  data["harden_cursor"] = (cur + max(1, len(harden_picks))) % len(completed_base)
              def _harden_goal(cname, next_slice):
                  # A boilerplate goal ("edge cases, error handling") produced
                  # read-only turns: the worker could not tell what was missing,
                  # changed nothing, and three such turns retired the phase. Name
                  # the files that exist so the gap is concrete and checkable.
                  base = Path("target-repo/packages" if track == "pkg" else "target-repo/apps") / cname
                  mods = sorted(f.name for f in (base / "src").glob("*.rbl")) if (base / "src").is_dir() else []
                  tests = sorted(f.name for f in (base / "tests").glob("*.rbl")) if (base / "tests").is_dir() else []
                  return (
                      f"Add slice {next_slice} coverage for '{cname}'. Existing modules: {mods[:14]}. "
                      f"Existing tests: {tests[:14]}. Read those files, then add at least one new "
                      f"edge-case/failure test per public module that is not already covered, plus the "
                      f"implementation fixes those tests demand. Never delete a working function or test."
                  )

              idx = len(phases) + 1
              for cname, cid, next_slice in harden_picks:
                  if track == "pkg":
                      dom_tag = cid.split("_")[0] if "_" in cid else "pkg"
                      phases.append({
                          "id": f"pkg-{dom_tag}-{idx:03d}",
                          "package": cname,
                          "concept_id": cid,
                          "is_hardening": True,
                          "priority": "continuous",
                          "slice": next_slice,
                          "title": f"{cname} Slice {next_slice} Hardening: Edge cases, malformed inputs, spec compliance & stress tests",
                          "goal": _harden_goal(cname, next_slice),
                          "accept": [f"ops-core/verify.sh {cname} exits 0"],
                          "status": "pending",
                          "timeout_min": 90,
                      })
                  else:
                      phases.append({
                          "id": f"app-{idx:03d}",
                          "app": cname,
                          "is_hardening": True,
                          "priority": "continuous",
                          "slice": next_slice,
                          "title": f"{cname} Slice {next_slice} Hardening: Persistence, concurrency, error recovery, CLI completeness & edge-case tests",
                          "goal": _harden_goal(cname, next_slice),
                          "accept": [f"ops-core/verify.sh {cname} exits 0"],
                          "status": "pending",
                          "timeout_min": 120,
                      })
                  added.append(f"{cname}:slice{next_slice}")
                  idx += 1

          # Dynamic LLM concept synthesis: keep new pkg/app synthesis alive alongside hardening (never freeze to 0)
          # Fill the rest of the batch with new packages/apps (20-39 target range),
          # not more rework of already-delivered targets.
          need_new = min(30, max(0, batch_size - len(added)))
          if need_new > 0 and track in ("pkg", "app", "rbos", "rean"):
              import re, shutil, time
              if not shutil.which("opencode"):
                  subprocess.run(
                      ["bash", "-c", "for _i in 1 2 3 4 5; do curl -fsSL --retry 4 --retry-delay 5 https://opencode.ai/install | bash && break; sleep 5; done"],
                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False
                  )
              oc_bin = shutil.which("opencode") or os.path.expanduser("~/.opencode/bin/opencode")
              if os.path.exists(oc_bin):
                  def _synth_prompt(want, avoid, rnd):
                      if track == "pkg":
                          doms = ["sys", "web", "net", "data", "math", "ai", "crypto", "media", "cli"]
                          dom_pick = doms[(len(phases) + rnd) % len(doms)] if domain == "all" else domain
                          excl = [x for x in sorted(existing_targets) if x.startswith(dom_pick + "_")][-25:] + avoid
                          return (
                              f"Be fast and output ONLY a valid JSON array (no markdown, no explanation) of {want} new pure-Redblue packages "
                              f"for domain '{dom_pick}'. Strictly prefer porting battle-proven MIT/Apache-2.0/BSD/ISC packages from Rust (crates.io), Python (PyPI), Go, Node (npm), or C. "
                              f"Exclude: {json.dumps(excl)}. "
                              "Each item must be an object with keys: package (lowercase snake_case starting with '{dom_pick}_'), domain ('{dom_pick}'), "
                              "title (short), port_from (e.g. 'crates.io/semver' or 'PyPI/chardet'), goal (detailed 2-3 sentence spec naming invariants, error handling, and boundary/security edge cases), "
                              "required_functions (array of 4-6 snake_case functions), accept (array of 3-4 concrete test/edge-case acceptance criteria)."
                          )
                      if track == "app":
                          excl = sorted(existing_targets)[-25:] + avoid
                          existing_titles = {str(p.get("title") or "").strip() for p in phases}
                          return (
                              f"Be fast and output ONLY a valid JSON array (no markdown, no explanation) of {want} new real-world Redblue CLI/TUI/server applications "
                              f"porting proven MIT/Apache/BSD tools. Exclude: {json.dumps(excl)} and titles: {json.dumps(sorted(existing_titles)[-25:])}. "
                              "Each item must be an object with keys: app (lowercase snake_case or kebab-case), port_from (upstream open-source tool), title (concise distinct specification), "
                              "goal (detailed 2-3 sentence architecture/edge-case spec), accept (array of 3-4 concrete acceptance criteria)."
                          )
                      if track == "rean":
                          excl = sorted(existing_targets)[-25:] + avoid
                          return (
                              f"Be fast and output ONLY a valid JSON array (no markdown, no explanation) of {want} next formal Lean 4 + Redblue "
                              f"mathematical theorems for Rean (e.g. Euler totient, AM-GM, Bezout identity, Wilson theorem, Fundamental Theorem of Arithmetic). "
                              f"Exclude: {json.dumps(excl)}. "
                              "Each item must be an object with keys: component (lowercase snake_case), title (concise theorem name), "
                              "goal (statement + proof strategy for lean/<component>.lean and modules/ translator), accept (array of 2-3 concrete criteria)."
                          )
                      excl = sorted(existing_targets)[-25:] + avoid
                      return (
                          f"Be fast and output ONLY a valid JSON array (no markdown, no explanation) of {want} next bottom-up OS kernel/driver/VFS/userland/QEMU "
                          f"phases for Redblue OS (rbos). Exclude: {json.dumps(excl)}. "
                          "Each item must be an object with keys: component (lowercase kebab-case), tier (1 or 2), layer (1..6), title (concise spec), "
                          "goal (detailed technical spec), accept (array of 2-3 concrete acceptance criteria)."
                      )

                  raw_out = ""
                  key_pool = [""]
                  models = ["opencode/deepseek-v4.1-flash-free", "opencode/big-pickle", "opencode/glm-5.3-flash-free", "opencode/beam-free"]
                  dec = json.JSONDecoder()
                  items = []
                  seen_items = set()
                  # Ask in small batches. One 30-item JSON array is frequently
                  # truncated by free models, and a single bad decode used to drop
                  # the whole batch. Four rounds of up to 10 keep synthesis robust
                  # inside the 25-minute auditor budget.
                  deadline = time.time() + int(os.environ.get("AUDITOR_BUDGET_SEC", "1200")) - 120
                  for _round in range(4):
                      want = min(10, need_new - len(items))
                      if want <= 0 or time.time() > deadline:
                          break
                      avoid = [str(it.get("package") or it.get("app") or it.get("component") or "") for it in items]
                      avoid = [a for a in avoid if a][-40:]
                      prompt = _synth_prompt(want, avoid, _round)
                      got = []
                      attempts = 0
                      for mdl in models:
                          for ki, k in enumerate(key_pool):
                              if attempts >= 8 or time.time() > deadline:
                                  break
                              attempts += 1
                              env_k = dict(os.environ)
                              env_k.pop("OPENCODE_API_KEY", None)
                              try:
                                  call_budget = max(60, min(int(os.environ.get("AUDITOR_LLM_TIMEOUT", "300")), int(deadline - time.time())))
                                  res = subprocess.run([oc_bin, "run", "--model", mdl, prompt], capture_output=True, text=True, timeout=call_budget, env=env_k)
                                  out_txt = res.stdout or ""
                                  parsed = []
                                  for pos in [i for i, ch in enumerate(out_txt) if ch == "["]:
                                      try:
                                          val, _ = dec.raw_decode(out_txt[pos:])
                                          if isinstance(val, list) and val and isinstance(val[0], dict):
                                              parsed = val
                                              break
                                      except Exception:
                                          continue
                                  if parsed:
                                      got = parsed
                                      raw_out = out_txt
                                      break
                                  print(f"[auditor] key#{ki+1} {mdl} rc={res.returncode} len={len(out_txt)}", file=__import__("sys").stderr)
                              except Exception as ex:
                                  print(f"[auditor] key#{ki+1} {mdl} err={ex}", file=__import__("sys").stderr)
                                  continue
                          if got or attempts >= 8 or time.time() > deadline:
                              break
                      if not got:
                          break
                      for it in got:
                          if not isinstance(it, dict):
                              continue
                          sig = json.dumps(it, sort_keys=True)
                          if sig in seen_items:
                              continue
                          seen_items.add(sig)
                          items.append(it)
                  if items:
                      idx = len(phases) + 1
                      pkg_dir = Path("target-repo/packages")
                      existing_dirs = {p.name for p in pkg_dir.iterdir() if p.is_dir()} if pkg_dir.exists() else set()
                      indexed_names = {p.stem for p in Path("rb-pkg/index").rglob("*.json")} if Path("rb-pkg/index").exists() else set()
                      leased_names = {p.stem for p in Path("rb-pkg/leases").glob("*.json")} if Path("rb-pkg/leases").exists() else set()
                      all_taken = existing_targets | existing_dirs | indexed_names | leased_names
                      def stem_of(n):
                          tok_map = {"sim": "similarity", "qs": "querystring", "tmpl": "template", "cfg": "config", "enc": "encode", "dec": "decode", "fmt": "format", "util": "utils"}
                          drop_sufs = {"parse", "parser", "validate", "validator", "match", "matcher", "checksum", "similarity", "sieve", "codec", "encode", "decode", "format", "formatter", "builder", "utils", "helper", "helpers"}
                          raw = n.lower().replace("-", "_").replace("query_string", "querystring")
                          toks = [tok_map.get(t, t) for t in raw.split("_") if t]
                          if len(toks) > 1:
                              core = [t[:-1] if len(t) > 3 and t.endswith("s") and not t.endswith("ss") else t for t in toks if t not in drop_sufs]
                              if not core:
                                  core = toks
                              return "".join(sorted(core))
                          return raw
                      taken_stems = {stem_of(x) for x in all_taken}
                      for it in items:
                          if not isinstance(it, dict):
                              continue
                          if track == "pkg":
                              cname = str(it.get("package", "")).strip().lower()
                              dom_tag = str(it.get("domain", "data")).strip().lower()
                              if not re.match(r"^[a-z][a-z0-9_]{2,40}$", cname):
                                  continue
                              if cname in all_taken or stem_of(cname) in taken_stems:
                                  continue
                              taken_stems.add(stem_of(cname))
                              all_taken.add(cname)
                              cid = f"{dom_tag}_{cname}"
                              if Path(f"rb-pkg/capabilities/{cid}.json").exists():
                                  continue
                              reqs = [str(f) for f in (it.get("required_functions") or []) if isinstance(f, str)][:6]
                              title = str(it.get("title") or cname).strip()
                              goal_txt = str(it.get("goal") or f"Implement pure-Redblue package '{cname}' ({cid}) with complete boundary/error handling.").strip()
                              acc_extra = [str(a) for a in (it.get("accept") or []) if isinstance(a, str)][:4]
                              phases.append({
                                  "id": f"pkg-{dom_tag}-{idx:03d}",
                                  "package": cname,
                                  "concept_id": cid,
                                  "title": title,
                                  "goal": goal_txt,
                                  "accept": [
                                      f"ops-core/verify.sh {cname} exits 0",
                                      "Required functions implemented: " + ", ".join(reqs)
                                  ] + acc_extra,
                                  "status": "pending",
                                  "timeout_min": 90
                              })
                              tax_file = Path(f"rb-pkg/taxonomy/{dom_tag}.json")
                              tax_file.parent.mkdir(parents=True, exist_ok=True)
                              if tax_file.exists():
                                  try:
                                      td = json.loads(tax_file.read_text(encoding="utf-8"))
                                  except Exception:
                                      td = {"domain": dom_tag, "concepts": []}
                              else:
                                  td = {"domain": dom_tag, "concepts": []}
                              td.setdefault("concepts", []).append({
                                  "id": cid, "canonical_name": cname, "title": title, "required_functions": reqs
                              })
                              tax_file.write_text(json.dumps(td, indent=2) + "\\n", encoding="utf-8")
                              existing_targets.add(cname)
                              added.append(cname)
                              idx += 1
                          elif track == "app":
                              app_name = str(it.get("app", "")).strip().lower()
                              title = str(it.get("title") or app_name).strip()
                              existing_titles = {str(p.get("title") or "").strip() for p in phases}
                              if not re.match(r"^[a-z][a-z0-9_-]{2,40}$", app_name) or title in existing_titles:
                                  continue
                              phases.append({
                                  "id": f"app-{idx:03d}",
                                  "app": app_name,
                                  "title": title,
                                  "goal": str(it.get("goal") or title).strip(),
                                  "accept": [f"ops-core/verify.sh {app_name} exits 0"] + [str(a) for a in (it.get("accept") or []) if isinstance(a, str)][:4],
                                  "status": "pending",
                                  "timeout_min": 120
                              })
                              existing_targets.add(app_name)
                              added.append(f"{app_name}:{idx:03d}")
                              idx += 1
                          elif track == "rbos":
                              comp = str(it.get("component", "")).strip().lower()
                              title = str(it.get("title") or comp).strip()
                              tier = int(it.get("tier") or 2)
                              layer = int(it.get("layer") or 5)
                              if not re.match(r"^[a-z][a-z0-9-]{2,40}$", comp) or comp in existing_targets:
                                  continue
                              phases.append({
                                  "id": f"rbos-{idx:03d}", "tier": tier, "layer": layer, "component": comp,
                                  "title": title, "goal": title, "accept": [f"ops-core/verify.sh {comp} exits 0"],
                                  "depends_on": [phases[-1]["id"]] if phases else [], "status": "pending", "timeout_min": 120
                              })
                              existing_targets.add(comp)
                              added.append(comp)
                              idx += 1
                          elif track == "rean":
                              comp = str(it.get("component", "")).strip().lower()
                              title = str(it.get("title") or comp).strip()
                              if not re.match(r"^[a-z][a-z0-9_]{2,40}$", comp) or comp in existing_targets:
                                  continue
                              phases.append({
                                  "id": f"rean-{idx:03d}", "component": comp, "title": title,
                                  "goal": str(it.get("goal") or f"Add lean/{comp}.lean, theorems/{comp}.rb and modules/ entry passing verifier invariants").strip(),
                                  "accept": [f"ops-core/verify.sh {comp} exits 0"] + [str(a) for a in (it.get("accept") or []) if isinstance(a, str)][:3],
                                  "status": "pending", "timeout_min": 90
                              })
                              existing_targets.add(comp)
                              added.append(comp)
                              idx += 1

          data["phases"] = phases
          data["pending"] = sum(1 for p in phases if p.get("status") == "pending")
          data["completed"] = sum(1 for p in phases if p.get("status") == "completed")

          with open("phases.json", "w", encoding="utf-8", newline="\\n") as fh:
              json.dump(data, fh, indent=2)
              fh.write("\\n")

          print(f"Auditor complete: synthesized {len(added)} new phase(s): {added}", file=__import__("sys").stderr)
          print(len(added))
          PY
          )
            jq empty phases.json
            git add phases.json
            if ! git diff --cached --quiet; then
              git commit -m "chore(auditor): synthesize domain phases [skip ci]" || true
              if git push origin main; then
                break
              fi
              sleep 2
            else
              break
            fi
          done
          if [ "${ADDED_COUNT:-0}" -gt 0 ]; then
            if [ "__IS_PKG__" = "true" ] && [ -d "rb-pkg/taxonomy" ]; then
              git -C rb-pkg config user.name "rbops-auditor"
              git -C rb-pkg config user.email "rbops-bot@users.noreply.github.com"
              git -C rb-pkg add taxonomy/ || true
              if ! git -C rb-pkg diff --cached --quiet; then
                git -C rb-pkg commit -m "chore(taxonomy): register $ADDED_COUNT synthesized concepts [skip ci]" || true
                git -C rb-pkg pull --rebase origin main || true
                git -C rb-pkg push origin main || true
              fi
            fi
            echo "Synthesized $ADDED_COUNT new phase(s); waking worker.yml."
            gh workflow run worker.yml -R "$GITHUB_REPOSITORY" || echo "::warning::Worker dispatch failed (check GH_PAT)."
          fi
"""
    return (
        tmpl.replace("__OPS_REPO__", ops_repo)
        .replace("__TARGET_REPO__", target_repo)
        .replace("__TRACK__", track)
        .replace("__DOMAIN_KEY__", domain_key)
        .replace("__IS_PKG__", "true" if track == "pkg" else "false")
        .replace("__LOW_WATERMARK__", str(low_watermark))
    )


def cleanup_yml() -> str:
    return """name: Artifact & Log Retention Cleanup
on:
  schedule:
    - cron: "15 3 * * *"
  workflow_dispatch:

permissions:
  actions: write
  contents: read

jobs:
  prune_artifacts:
    runs-on: ubuntu-latest
    timeout-minutes: 10
    steps:
      - name: Prune Workflow Artifacts Older Than 14 Days
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          CUTOFF=$(date -u -d '14 days ago' +%Y-%m-%dT%H:%M:%SZ)
          gh api "repos/$GITHUB_REPOSITORY/actions/artifacts?per_page=100" --jq ".artifacts[] | select(.created_at < \\"$CUTOFF\\") | .id" | while read -r aid; do
            [ -n "$aid" ] || continue
            gh api -X DELETE "repos/$GITHUB_REPOSITORY/actions/artifacts/$aid" >/dev/null 2>&1 || true
          done
"""


def nightly_sweep_yml(ops_repo: str, target_repo: str, track: str) -> str:
    if track == "pkg":
        scan_root = "target-repo/packages"
    elif track == "app":
        scan_root = "target-repo/apps"
    elif track == "gui":
        scan_root = "target-repo/components"
    else:
        scan_root = ""

    if scan_root:
        sweep_body = """
          TARGETS=$(find __SCAN_ROOT__ -mindepth 1 -maxdepth 1 -type d | sort || true)
          TOTAL=$(echo "$TARGETS" | grep -c . || true)
          echo "Found $TOTAL targets to verify under __SCAN_ROOT__."
          COMPLETED=0
          FAILED=()
          SKIP=true
          [ -n "$CURSOR" ] || SKIP=false

          for TDIR in $TARGETS; do
            NAME=$(basename "$TDIR")
            if [ "$SKIP" = true ]; then
              [ "$NAME" = "$CURSOR" ] && SKIP=false || continue
            fi

            CURRENT_TIME=$(date +%s)
            if [ $((CURRENT_TIME - START_TIME)) -ge "$MAX_DURATION" ]; then
              echo "=== 5h 30m Cutoff Reached: Checkpointing cursor at $NAME ==="
              cat <<EOF > "$STATUS_FILE"
          {
            "status": "in_progress",
            "cursor": "$NAME",
            "completed": $COMPLETED,
            "total": $TOTAL,
            "timestamp": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
          }
          EOF
              git config user.name "rbops-bot"
              git config user.email "rbops-bot@users.noreply.github.com"
              git add "$STATUS_FILE"
              git commit -m "chore(sweep): checkpoint cursor at $NAME [skip ci]" || true
              git push origin main || true
              gh workflow run nightly_sweep.yml -f resume_cursor="$NAME" || true
              exit 0
            fi

            if [ -n "$(find "$TDIR/tests" -maxdepth 1 \( -name '*.rbl' -o -name '*.redblue' -o -name '*.rb' \) 2>/dev/null)" ]; then
              echo "--- Verifying $NAME ---"
              RC=0
              timeout 1200 ops-core/verify.sh "$NAME" target-repo > /tmp/verify_$$.log 2>&1 || RC=$?
              if [ "$RC" -ne 0 ]; then
                cat /tmp/verify_$$.log
                FAILED+=("$NAME")
                ERRLOG=$(grep -E "FAILED|Error|Expected|Actual|panic|error:|\[FAIL\]" /tmp/verify_$$.log | tail -n 20 | head -c 2500 || true)
                if [ -z "$ERRLOG" ]; then
                  if [ "$RC" -eq 124 ]; then
                    ERRLOG="[TIMEOUT] ops-core/verify.sh $NAME exceeded 1200s (exit 124)"
                  else
                    ERRLOG="[FAIL] ops-core/verify.sh $NAME exited $RC with no matched error line"
                  fi
                fi
                gh workflow run triage_evaluator.yml -f failed_target="$NAME" -f error_log="$ERRLOG" || true
              else
                tail -n 3 /tmp/verify_$$.log
              fi
            else
              echo "--- Skipping unimplemented scaffold: $NAME ---"
            fi
            COMPLETED=$((COMPLETED + 1))
          done
""".replace("__SCAN_ROOT__", scan_root)
    else:
        sweep_body = """
          echo "Running repository-level verification for __TARGET_REPO__..."
          FAILED=()
          COMPLETED=0
          if [ "__TRACK__" = "rbos" ]; then
            for tf in target-repo/sim/tests/*.rbl target-repo/sim/tests/*.redblue target-repo/sim/tests/*.rb; do
              [ -f "$tf" ] || continue
              NAME=$(basename "$tf")
              NAME="${NAME%.rbl}"
              NAME="${NAME%.redblue}"
              NAME="${NAME%.rb}"
              echo "--- Verifying $NAME ---"
              (cd target-repo/sim && (rb test "tests/$(basename "$tf")" || rb run "tests/$(basename "$tf")")) || FAILED+=("$NAME")
              COMPLETED=$((COMPLETED + 1))
            done
          elif [ "__TRACK__" = "rean" ]; then
            ops-core/verify.sh "all" target-repo || FAILED+=("rean")
            COMPLETED=1
          fi
""".replace("__TARGET_REPO__", target_repo).replace("__TRACK__", track)

    tmpl = """name: Nightly Resumable Ecosystem Sweep

on:
  schedule:
    - cron: '0 0 * * *'
  workflow_dispatch:
    inputs:
      resume_cursor:
        description: "Target cursor to resume from (optional)"
        required: false
        default: ""

permissions:
  contents: write
  actions: write

jobs:
  sweep:
    name: 6-Hour Checkpointed Ecosystem Sweep (__OPS_REPO__)
    runs-on: ubuntu-latest
    timeout-minutes: 360

    steps:
      - name: Checkout Ops Repository
        uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4

      - name: Checkout Target Repository (__TARGET_REPO__)
        uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
        with:
          repository: __TARGET_REPO__
          path: target-repo

      - name: Install Prebuilt Redblue Compiler (`rb`)
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          sudo mkdir -p /usr/local/bin
          if gh release download --repo authorss81/redblue --pattern "rb" --dir /tmp --clobber 2>/dev/null; then
            sudo mv /tmp/rb /usr/local/bin/rb
            sudo chmod +x /usr/local/bin/rb
            rb version
          else
            git clone --depth 1 https://github.com/authorss81/redblue.git /tmp/redblue-src
            cargo build --release --manifest-path /tmp/redblue-src/Cargo.toml --bin rb
            sudo cp /tmp/redblue-src/target/release/rb /usr/local/bin/rb
            sudo chmod +x /usr/local/bin/rb
          fi
__INSTALL_LEAN4__

      - name: Run Resumable Sweep with Checkpoint
        env:
          CURSOR: ${{ github.event.inputs.resume_cursor }}
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          chmod +x ops-core/verify.sh
          START_TIME=$(date +%s)
          MAX_DURATION=19800
          mkdir -p state
          STATUS_FILE="state/sweep_status.json"
          echo "=== Starting Nightly Sweep for __TARGET_REPO__ at $(date) ==="
__SWEEP_BODY__
          cat <<EOF > "$STATUS_FILE"
          {
            "status": "completed",
            "cursor": "",
            "completed": $COMPLETED,
            "failed_count": ${#FAILED[@]},
            "timestamp": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
          }
          EOF
          git config user.name "rbops-bot"
          git config user.email "rbops-bot@users.noreply.github.com"
          git add "$STATUS_FILE"
          git commit -m "chore(sweep): complete nightly verification sweep [skip ci]" || true
          for _ptry in 1 2 3; do git pull --rebase -X ours origin main >/dev/null 2>&1 || true; git push origin main && break || sleep 2; done
          [ "${#FAILED[@]}" -eq 0 ] || { echo "Failures: ${FAILED[*]}"; exit 1; }
"""
    install_lean4 = ""
    if track == "rean":
        install_lean4 = """
      - name: Cache Lean 4 Toolchain (elan)
        uses: actions/cache@0057852bfaa89a56745cba8c7296529d2fc39830 # v4
        with:
          path: ~/.elan
          key: elan-lean4-stable-${{ runner.os }}

      - name: Install Real Lean 4 Toolchain (elan + lean4:stable)
        run: |
          if ! command -v lean >/dev/null 2>&1 && [ ! -x "$HOME/.elan/bin/lean" ]; then
            curl -fsSL https://raw.githubusercontent.com/leanprover/elan/master/elan-init.sh | sh -s -- -y --default-toolchain leanprover/lean4:stable
          fi
          echo "$HOME/.elan/bin" >> "$GITHUB_PATH"
"""
    return (
        tmpl.replace("__OPS_REPO__", ops_repo)
        .replace("__TARGET_REPO__", target_repo)
        .replace("__SWEEP_BODY__", sweep_body.strip("\n"))
        .replace("__INSTALL_LEAN4__", install_lean4)
        .replace("__INSTALL_OS_TOOLS__", " qemu-system-x86 grub-pc-bin grub-common xorriso mtools" if track == "rbos" else "")
    )


def smoke_test_yml(ops_repo: str, target_repo: str) -> str:
    tmpl = """name: Ecosystem Ops Smoke Test

on:
  workflow_dispatch:
  repository_dispatch:
    types: [smoke_tick]
  push:
    branches: [ main ]

jobs:
  smoke-test:
    name: Verify Secrets, JSON Integrity, Dispatch & Target Repo (__OPS_REPO__)
    runs-on: ubuntu-latest

    steps:
      - name: Checkout Ops Repository
        uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4

      - name: Verify phases.json Integrity (Zero BOM, Valid JSON)
        run: |
          python3 - <<'PY'
          import json
          from pathlib import Path
          raw = Path("phases.json").read_bytes()
          assert not raw.startswith(b"\\xef\\xbb\\xbf"), "UTF-8 BOM detected in phases.json!"
          data = json.loads(raw.decode("utf-8"))
          print("phases.json OK | locked:", data.get("locked"), "| phases:", len(data.get("phases", [])))
          PY

      - name: Verify Key Ring & Cross-Repo Auth Status (20-Slot Pool)
        env:
          K1: ${{ secrets.OPENCODE_KEY_1 }}
          K2: ${{ secrets.OPENCODE_KEY_2 }}
          K3: ${{ secrets.OPENCODE_KEY_3 }}
          K4: ${{ secrets.OPENCODE_KEY_4 }}
          K5: ${{ secrets.OPENCODE_KEY_5 }}
          K6: ${{ secrets.OPENCODE_KEY_6 }}
          K7: ${{ secrets.OPENCODE_KEY_7 }}
          K8: ${{ secrets.OPENCODE_KEY_8 }}
          K9: ${{ secrets.OPENCODE_KEY_9 }}
          K10: ${{ secrets.OPENCODE_KEY_10 }}
          K11: ${{ secrets.OPENCODE_KEY_11 }}
          K12: ${{ secrets.OPENCODE_KEY_12 }}
          K13: ${{ secrets.OPENCODE_KEY_13 }}
          K14: ${{ secrets.OPENCODE_KEY_14 }}
          K15: ${{ secrets.OPENCODE_KEY_15 }}
          K16: ${{ secrets.OPENCODE_KEY_16 }}
          K17: ${{ secrets.OPENCODE_KEY_17 }}
          K18: ${{ secrets.OPENCODE_KEY_18 }}
          K19: ${{ secrets.OPENCODE_KEY_19 }}
          K20: ${{ secrets.OPENCODE_KEY_20 }}
          CROSS_TOKEN: ${{ secrets.GH_PAT || secrets.RB_ECOSYSTEM_TOKEN || secrets.REDBLUE_TOKEN }}
          DEPLOY_KEY: ${{ secrets.TARGET_DEPLOY_KEY || secrets.REDBLUE_DEPLOY_KEY }}
        run: |
          PRESENT=0
          for i in $(seq 1 20); do
            VAR="K$i"
            if [ -n "${!VAR:-}" ]; then
              echo "  [OK] OPENCODE_KEY_$i present"
              PRESENT=$((PRESENT + 1))
            fi
          done
          echo "Active OpenCode keys: $PRESENT / 20 (Worker cap: 18 max / 2 CI reserved)"
          if [ -n "$CROSS_TOKEN" ] || [ -n "$DEPLOY_KEY" ]; then
            echo "  [OK] Cross-repo push credential present."
          else
            echo "  [INFO] No GH_PAT/TARGET_DEPLOY_KEY secret yet; workers will run read-only + upload patches until configured."
          fi

      - name: Verify OpenCode API Connectivity (if OPENCODE_KEY_1 present)
        env:
          KEY: ${{ secrets.OPENCODE_KEY_1 }}
        run: |
          if [ -z "$KEY" ]; then
            echo "[INFO] OPENCODE_KEY_1 not configured; skipping live API ping."
          else
            HTTP_CODE=$(curl -s -o /dev/null -w "%{http_code}" https://api.opencode.ai/v1/models -H "Authorization: Bearer $KEY" || true)
            echo "OpenCode API HTTP Status: $HTTP_CODE"
          fi

      - name: Verify Prebuilt Redblue Compiler Release & Target Checkout
        env:
          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          gh release download --repo authorss81/redblue --pattern "rb" --dir /tmp --clobber && chmod +x /tmp/rb && /tmp/rb version || echo "::warning::Release download skipped"
          git clone --depth 1 "https://github.com/__TARGET_REPO__.git" target-repo
          test -f target-repo/AGENTS.md
          test -f target-repo/README.md
          chmod +x ops-core/dispatch.sh ops-core/verify.sh
          ops-core/dispatch.sh select || true
          echo "=== Smoke Test PASSED for __OPS_REPO__ -> __TARGET_REPO__ ==="
"""
    return tmpl.replace("__OPS_REPO__", ops_repo).replace("__TARGET_REPO__", target_repo)


def smoke_parallel_yml(ops_repo: str) -> str:
    return """name: Parallel Multi-Worker Smoke Suite

on:
  workflow_dispatch:
  push:
    paths:
      - 'ops-core/**'
      - '.github/workflows/smoke_parallel.yml'

jobs:
  parallel_smoke:
    name: Parallel Worker Matrix Test (__OPS_REPO__)
    runs-on: ubuntu-latest
    strategy:
      max-parallel: 18
      matrix:
        worker_id: [1, 2, 3]
      fail-fast: false

    steps:
      - name: Checkout Ops Repository
        uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4

      - name: Verify Key Ring Partitioning & Dispatch Select
        env:
          K1: ${{ secrets.OPENCODE_KEY_1 }}
          K2: ${{ secrets.OPENCODE_KEY_2 }}
          K3: ${{ secrets.OPENCODE_KEY_3 }}
        run: |
          sudo apt-get update -qq && sudo apt-get install -y -qq jq
          chmod +x ops-core/dispatch.sh ops-core/verify.sh
          export WORKER_ID="worker-${{ matrix.worker_id }}"
          export WORKER_INDEX=$(( ${{ matrix.worker_id }} - 1 ))
          VAR="K${{ matrix.worker_id }}"
          if [ -n "${!VAR:-}" ]; then
            echo "[PASS] Dedicated OPENCODE_KEY_${{ matrix.worker_id }} present."
          else
            echo "[INFO] Slot OPENCODE_KEY_${{ matrix.worker_id }} standby."
          fi
          NEXT=$(ops-core/dispatch.sh select || true)
          echo "[PASS] Dispatch select returned: $NEXT"
""".replace("__OPS_REPO__", ops_repo)


def triage_evaluator_yml(target_repo: str, track: str) -> str:
    prefix = {"app": "app", "pkg": "pkg", "gui": "gui", "rbos": "rbos", "rean": "rean", "ide": "ide"}.get(track, track)
    tkey = {"app": "app", "pkg": "package", "gui": "component", "rbos": "component", "rean": "component", "ide": "component"}.get(
        track, "component"
    )
    body = """name: Automated Fault Attribution & Triage

on:
  workflow_dispatch:
    inputs:
      failed_target:
        description: "Name of the failing package/app/component"
        required: true
      error_log:
        description: "Failure output captured by the nightly sweep"
        required: false
        default: ""

concurrency:
  group: triage-${{ github.event.inputs.failed_target }}
  cancel-in-progress: false

jobs:
  triage:
    name: Evaluate Upstream vs Downstream Fault (__TARGET_REPO__)
    runs-on: ubuntu-latest
    permissions:
      contents: write
      actions: write
    steps:
      - name: Checkout Ops Repository
        uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
        with:
          fetch-depth: 0

      - name: Classify Fault
        env:
          TARGET: ${{ github.event.inputs.failed_target }}
          ERR: ${{ github.event.inputs.error_log }}
        run: |
          SAFETY_KEYWORDS=("bounds check failed" "immutable binding" "deprecated syntax" "type mismatch")
          MATCHED=""
          for KW in "${SAFETY_KEYWORDS[@]}"; do
            if echo "$ERR" | grep -qi "$KW"; then
              MATCHED="$KW"
              break
            fi
          done
          if [ -n "$MATCHED" ]; then
            echo "[PACKAGE_OBSOLESCENCE] Matched hardening signature: '$MATCHED' -> queue a targeted fix phase."
          else
            echo "[UNATTRIBUTED] '$TARGET' fails its own suite; queue a targeted fix phase carrying the failure text."
          fi

      - name: Queue Targeted Fix Phase
        env:
          GH_TOKEN: ${{ secrets.GH_PAT || secrets.RB_ECOSYSTEM_TOKEN || secrets.REDBLUE_TOKEN || secrets.GITHUB_TOKEN }}
          TARGET: ${{ github.event.inputs.failed_target }}
          ERR: ${{ github.event.inputs.error_log }}
          TRACK: __TRACK__
          TKEY: __TKEY__
          PREFIX: __PREFIX__
        run: |
          python3 - <<'PY'
          import json, os, re

          target = (os.environ.get("TARGET") or "").strip()
          if not target:
              raise SystemExit(0)
          tkey = os.environ.get("TKEY") or "component"
          prefix = os.environ.get("PREFIX") or "fix"

          data = json.load(open("phases.json", encoding="utf-8"))
          phases = data.get("phases", [])

          lines = [ln.strip() for ln in (os.environ.get("ERR") or "").replace("|", chr(10)).replace(chr(13), chr(10)).split(chr(10)) if ln.strip()]
          keep = [
              ln for ln in lines
              if re.search(r"FAILED|Error|Expected|Actual|panic|error:", ln)
          ][:18] or lines[:18]
          detail = chr(10).join(f"  - {ln[:300]}" for ln in keep) or "  - (no output captured; reproduce with ops-core/verify.sh)"

          live = [
              p for p in phases
              if (p.get(tkey) or p.get("id")) == target
              and p.get("status") in ("pending", "in_progress")
          ]
          if live:
              # A pending phase for this target already exists (usually a requeued
              # hardening slice). Do not add a duplicate; attach the sweep's exact
              # failing assertions to it so the worker fixes the real breakage.
              pending_live = [p for p in live if p.get("status") == "pending"]
              if pending_live:
                  p = pending_live[0]
                  note = "Known failing sweep assertions (fix these first):" + chr(10) + detail
                  if "Known failing sweep assertions" not in str(p.get("goal") or ""):
                      p["goal"] = (note + chr(10) + "Original goal: " + str(p.get("goal") or ""))[:3000]
                      with open("phases.json", "w", encoding="utf-8", newline=chr(10)) as fh:
                          json.dump(data, fh, indent=2)
                          fh.write(chr(10))
                      print(f"attached the sweep failure to existing phase {p['id']} for {target}")
                  raise SystemExit(0)
              print(f"{target} already has open work ({[p['id'] for p in live]}); not queueing a duplicate fix.")
              raise SystemExit(0)

          idx = len(phases) + 1
          phase_id = f"{prefix}-fix-{idx:03d}"
          while any(p.get("id") == phase_id for p in phases):
              idx += 1
              phase_id = f"{prefix}-fix-{idx:03d}"

          phase = {
              "id": phase_id,
              tkey: target,
              "is_fix": True,
              "priority": "fix",
              "title": f"Fix failing suite: {target}",
              "goal": (
                  "Make `ops-core/verify.sh " + target + "` exit 0. The nightly sweep failed with:"
                  + chr(10) + detail + chr(10)
                  + "Read the failing tests and the implementation, then fix the implementation (src/, modules/) "
                  + "so those exact assertions pass. Never delete, skip, or weaken a test to get green; keep every "
                  + "currently working API and behaviour."
              ),
              "accept": [
                  f"ops-core/verify.sh {target} exits 0",
                  "Every existing tests/ file for the target passes unchanged",
              ],
              "status": "pending",
              "timeout_min": 120,
          }
          phases.append(phase)

          data["phases"] = phases
          data["pending"] = sum(1 for p in phases if p.get("status") == "pending")
          data["completed"] = sum(1 for p in phases if p.get("status") == "completed")
          with open("phases.json", "w", encoding="utf-8", newline="\\n") as fh:
              json.dump(data, fh, indent=2)
              fh.write("\\n")
          print(f"queued {phase_id} for {target}")
          PY
          if ! git diff --quiet phases.json; then
            git config user.name "rbops-bot"
            git config user.email "rbops-bot@users.noreply.github.com"
            git add phases.json
            git commit -m "chore(triage): queue targeted fix phase for $TARGET [skip ci]" || true
            # Parallel triage runs for different targets race on main; rebase and
            # retry instead of dropping the phase on a non-fast-forward push.
            for round in 1 2 3 4 5; do
              git fetch origin main >/dev/null 2>&1 || true
              git pull --rebase origin main >/dev/null 2>&1 || true
              if git push origin main; then break; fi
              sleep 3
            done
            gh workflow run worker.yml -R "$GITHUB_REPOSITORY" || echo "::warning::Worker dispatch failed."
          fi
""".replace("__TARGET_REPO__", target_repo)
    return body.replace("__TRACK__", track).replace("__TKEY__", tkey).replace("__PREFIX__", prefix)


def build_pkg_agents_md(d: dict[str, Any]) -> str:
    org = d["org"]
    domain = d["domain"]
    title = d["title"]
    bms = ", ".join(d["benchmarks"])
    prefixes = ", ".join(f"`{p}`" for p in d["prefixes"])
    return f"""# AGENTS.md - {org}/packages ({title})

Directives for autonomous agents working inside `{org}/packages`.

## 1. Domain Scope & Namespace Boundaries
- **Organization**: `{org}` (`domain: {domain}`)
- **Orchestrator**: `{org}/ops`
- **Global Index**: `authorss81/rb-pkg` (`taxonomy/{domain}/`)
- **Recommended Prefixes**: {prefixes}
- **Industry Benchmarks**: {bms}

## 2. Pure Redblue & Open-Source Porting Standard
1. **Pure Redblue Syntax (`.rbl` canonical; `.rb` legacy)**: Never write C/Rust FFI shims or placeholder stubs.
2. **Permissive Porting**: Prioritize porting proven MIT / Apache-2.0 / BSD / ISC algorithms to idiomatic Redblue, recording upstream attribution cleanly in `rb.toml`.
3. **Standard Package Layout**:
   ```
   packages/<pkg_name>/
   ├── package.json
   ├── rb.toml
   ├── README.md
   ├── src/<pkg_name>.rbl
   └── tests/<pkg_name>_test.rbl
   ```

## 3. Single-Target Delta Testing & Blockers
- Every change must pass `rb test packages/<pkg_name>/tests/<pkg_name>_test.rbl` (or `_test.rb` for legacy packages).
- If a missing core language syntax or stdlib feature blocks completion, record `[BLOCKED_BY_CORE]` in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` and proceed to the next unblocked package.
"""


def build_pkg_readme_md(d: dict[str, Any]) -> str:
    org = d["org"]
    domain = d["domain"]
    title = d["title"]
    bms = ", ".join(d["benchmarks"])
    return f"""# {org}/packages

Official **{title}** packages for the **Redblue** programming language.

## Architecture & Governance
- **Ecosystem Track**: `{domain}` (`{org}`)
- **Ops Orchestrator**: [`{org}/ops`](https://github.com/{org}/ops)
- **Global Namespace Index**: [`authorss81/rb-pkg`](https://github.com/authorss81/rb-pkg)
- **Benchmark References**: {bms}
- **Delta CI Gate**: Every PR runs `rb test` strictly against modified `packages/<pkg>/tests/`.
"""


def build_ops_readme_md(ops_repo: str, target_repo: str, track_desc: str) -> str:
    return f"""# {ops_repo}

Autonomous orchestrator for [`{target_repo}`](https://github.com/{target_repo}) ({track_desc}).

## Workflows
- `.github/workflows/worker.yml`: Up to 18 parallel OpenCode workers (2 reserved CI slots), executing `ops-core/dispatch.sh`.
- `.github/workflows/auditor.yml`: Automated domain gap auditor replenishing `phases.json`.
- `.github/workflows/nightly_sweep.yml`: Resumable 6-hour single-target delta sweep with cursor checkpointing.
- `.github/workflows/smoke_test.yml` & `smoke_parallel.yml`: Preflight validation for secrets, `phases.json`, and `rb` release tooling.
- `.github/workflows/triage_evaluator.yml`: Automated compiler regression vs. downstream obsolescence attribution.
"""


def build_ops_agents_md(ops_repo: str, target_repo: str) -> str:
    return f"""# AGENTS.md - {ops_repo}

Orchestrator directives for `{ops_repo}` targeting `{target_repo}`.

1. **18-Worker Cap / 2 Reserved CI Slots**: Never configure `max-parallel` above 18 in `.github/workflows/`.
2. **Zero UTF-8 BOMs**: `phases.json` and all `.sh`/`.yml` files must remain BOM-free UTF-8 with LF line endings.
3. **Single-Target Delta Gates**: Verify only modified components with `ops-core/verify.sh`.
4. **Honest Status Reporting**: Never mark a phase `"completed"` unless `ops-core/verify.sh` returns exit code `0`.
"""


def seed_pkg_phases(d: dict[str, Any], target_dir: Path | None = None) -> dict[str, Any]:
    domain = d["domain"]
    org = d["org"]
    existing_dirs = set()
    if target_dir and (target_dir / "packages").exists():
        existing_dirs = {p.name for p in (target_dir / "packages").iterdir() if p.is_dir()}

    phases = []
    if domain == "math" and "vector2d" in existing_dirs:
        phases.append({
            "id": "pkg-math-000",
            "package": "vector2d",
            "concept_id": "math.linear_algebra.vector2d",
            "title": "2D Cartesian Vector Math",
            "goal": "Baseline vector2d package in rb-pkg-math/packages",
            "accept": ["ops-core/verify.sh vector2d exits 0"],
            "status": "completed",
            "timeout_min": 60,
        })

    for idx, c in enumerate(d["concepts"], start=1):
        phases.append({
            "id": f"pkg-{domain}-{idx:03d}",
            "package": c["canonical_name"],
            "concept_id": c["id"],
            "title": c["title"],
            "goal": f"Implement pure-Redblue package '{c['canonical_name']}' covering {', '.join(c['required_functions'])}",
            "accept": [
                f"ops-core/verify.sh {c['canonical_name']} exits 0",
                "Pure Redblue implementation + tests covering nominal and edge/error cases",
            ],
            "status": "pending",
            "timeout_min": 90,
        })

    return {
        "project": org,
        "target": f"{org}/packages",
        "domain": domain,
        "locked": False,
        "lock_reason": "Unlocked at Redblue core v0.4.1 (Phases 001-135 complete on main).",
        "pending": sum(1 for p in phases if p["status"] == "pending"),
        "completed": sum(1 for p in phases if p["status"] == "completed"),
        "phases": phases,
    }


def rbos_phases_data() -> dict[str, Any]:
    phases = [
        # --- Tier 1: Pure Redblue OS Simulator & Microkernel Workbench (Docs §§5.2, 11.2) ---
        {
            "id": "rbos-001",
            "tier": 1,
            "layer": 1,
            "component": "sim-cpu",
            "title": "Tier 1 OS Simulator: 64-bit CPU Emulator, ALU & MMIO UART Console",
            "goal": "Implement pure-Redblue CPU state machine (registers, decoder, ALU, branches, trap vector, MMIO serial UART) in sim/src/cpu.rb with deterministic unit tests in sim/tests/sim-cpu_test.rb.",
            "accept": ["ops-core/verify.sh sim-cpu exits 0", "All CPU instruction & trap invariants pass via rb test"],
            "depends_on": [],
            "status": "pending",
            "timeout_min": 90,
        },
        {
            "id": "rbos-002",
            "tier": 1,
            "layer": 2,
            "component": "sim-mem",
            "title": "Tier 1 OS Simulator: MMU Frame Bitmap, 4KB Paging & Per-Fiber Bump Arena",
            "goal": "Implement simulated physical frame allocator, page table translation, TLB invalidate, and O(1) bump arenas in sim/src/mem.rb with sim/tests/sim-mem_test.rb.",
            "accept": ["ops-core/verify.sh sim-mem exits 0", "Page fault, double-free, and arena reset edge cases pass"],
            "depends_on": ["rbos-001"],
            "status": "pending",
            "timeout_min": 90,
        },
        {
            "id": "rbos-003",
            "tier": 1,
            "layer": 3,
            "component": "sim-sched",
            "title": "Tier 1 OS Simulator: Task Control Blocks, Preemptive Fiber Scheduler & IPC",
            "goal": "Implement simulated TCB table, priority/round-robin preemptive timer ticks, work-stealing run queue, and bounded IPC queues in sim/src/sched.rb.",
            "accept": ["ops-core/verify.sh sim-sched exits 0", "Context yield, preemption, and IPC send/recv pass via rb test"],
            "depends_on": ["rbos-002"],
            "status": "pending",
            "timeout_min": 90,
        },
        {
            "id": "rbos-004",
            "tier": 1,
            "layer": 4,
            "component": "sim-drivers",
            "title": "Tier 1 OS Simulator: Simulated VirtIO Block, Console, Net & Clock Peripherals",
            "goal": "Implement simulated VirtIO descriptor rings and block/console/clock/network device abstractions in sim/src/drivers.rb.",
            "accept": ["ops-core/verify.sh sim-drivers exits 0", "Ring buffer wraparound and block sector read/write pass"],
            "depends_on": ["rbos-003"],
            "status": "pending",
            "timeout_min": 90,
        },
        {
            "id": "rbos-005",
            "tier": 1,
            "layer": 5,
            "component": "sim-vfs",
            "title": "Tier 1 OS Simulator: Virtual File System (VFS), RAMFS, TarFS & DevFS",
            "goal": "Implement hierarchical inode tree, mount table, fd table, RAMFS, DevFS (`/dev/uart`, `/dev/null`), and TarFS reader in sim/src/vfs.rb.",
            "accept": ["ops-core/verify.sh sim-vfs exits 0", "Path canonicalization, mount isolation, and fd bounds pass"],
            "depends_on": ["rbos-004"],
            "status": "pending",
            "timeout_min": 90,
        },
        {
            "id": "rbos-006",
            "tier": 1,
            "layer": 6,
            "component": "sim-shell",
            "title": "Tier 1 OS Simulator: Bootloader, init, Interactive Shell (sh) & Desktop Compositor Model",
            "goal": "Implement simulated boot sequence, PID 1 init, built-in shell commands (`ls`, `cat`, `echo`, `ps`, `mem`, `mkdir`, `kill`, `uname`), and TUI desktop framebuffer model in sim/src/shell.rb.",
            "accept": ["ops-core/verify.sh sim-shell exits 0", "Boot-to-shell command transcripts pass deterministically"],
            "depends_on": ["rbos-005"],
            "status": "pending",
            "timeout_min": 120,
        },
        # --- Tier 2: Bare-Metal 6-Layer Kernel & Headless QEMU Pipeline (AGENTS.md + §§11.2, 25.7, 28.2) ---
        {
            "id": "rbos-007",
            "tier": 2,
            "layer": 1,
            "component": "boot-idt",
            "title": "Tier 2 Layer 1: Bare-Metal Multiboot2 Stub, GDT, IDT & COM1 Serial Console (QEMU)",
            "goal": "Implement x86_64 Multiboot2 entry, GDT, IDT, and COM1 serial output with Makefile `iso` target verified via headless QEMU serial console.",
            "requires_core": ["phase-155..162 (Native/Perceus Gate or C/ASM Layer 1 Foundation)"],
            "accept": ["ops-core/verify.sh boot-idt exits 0", "qemu-system-x86_64 -cdrom rbos.iso -serial stdio prints RBOS_L1_BOOT_OK"],
            "depends_on": ["rbos-006"],
            "status": "pending",
            "timeout_min": 120,
        },
        {
            "id": "rbos-008",
            "tier": 2,
            "layer": 2,
            "component": "mem-paging",
            "title": "Tier 2 Layer 2: Physical Frame Allocator, 4KB Virtual Paging & Per-Fiber Bump Arenas",
            "goal": "Implement hardware memory map parser, physical page bitmap, 4-level x86_64 page tables, kernel heap, and per-fiber bump arenas in kernel/mem/.",
            "requires_core": ["phase-149", "phase-159"],
            "accept": ["ops-core/verify.sh mem-paging exits 0", "Headless QEMU serial asserts frame alloc + 4KB map/unmap + arena reuse"],
            "depends_on": ["rbos-007"],
            "status": "pending",
            "timeout_min": 120,
        },
        {
            "id": "rbos-009",
            "tier": 2,
            "layer": 3,
            "component": "sched-fibers",
            "title": "Tier 2 Layer 3: Preemptive Fiber Scheduler, TCB, PIT/APIC Timer & Chase-Lev Run Queue",
            "goal": "Implement Task Control Blocks, register context switching, timer IRQ preemption, and Chase-Lev work-stealing queues in kernel/sched/.",
            "accept": ["ops-core/verify.sh sched-fibers exits 0", "Headless QEMU serial proves preemptive multi-fiber interleaving"],
            "depends_on": ["rbos-008"],
            "status": "pending",
            "timeout_min": 120,
        },
        {
            "id": "rbos-010",
            "tier": 2,
            "layer": 4,
            "component": "virtio-blk-gpu",
            "title": "Tier 2 Layer 4a: VirtIO-Block Disk & VirtIO-GPU Framebuffer Drivers",
            "goal": "Implement PCI/MMIO VirtIO transport, VirtIO-Block sector I/O, and VirtIO-GPU framebuffer initialization in kernel/drivers/.",
            "accept": ["ops-core/verify.sh virtio-blk-gpu exits 0", "Headless QEMU verifies block R/W checksum & GPU scanout"],
            "depends_on": ["rbos-009"],
            "status": "pending",
            "timeout_min": 120,
        },
        {
            "id": "rbos-011",
            "tier": 2,
            "layer": 4,
            "component": "virtio-peripherals",
            "title": "Tier 2 Layer 4b: VirtIO-Net, VirtIO-Input (Keyboard/Mouse), ACPI & NVMe Peripherals",
            "goal": "Implement VirtIO-Net Ethernet frames, VirtIO-Input HID events, ACPI shutdown state, and NVMe/USB-HID support per Section 25.7.",
            "accept": ["ops-core/verify.sh virtio-peripherals exits 0", "Headless QEMU confirms VirtIO-Net MAC probe & ACPI poweroff"],
            "depends_on": ["rbos-010"],
            "status": "pending",
            "timeout_min": 120,
        },
        {
            "id": "rbos-012",
            "tier": 2,
            "layer": 5,
            "component": "vfs-storage",
            "title": "Tier 2 Layer 5: Kernel VFS, RAMFS, TarFS, DevFS & Read/Write SimpleFS",
            "goal": "Implement kernel VFS mount layer, DevFS device nodes, TarFS initrd loader, and persistent SimpleFS over VirtIO-Block in fs/.",
            "accept": ["ops-core/verify.sh vfs-storage exits 0", "Headless QEMU verifies file create, write, read, and TarFS listing"],
            "depends_on": ["rbos-011"],
            "status": "pending",
            "timeout_min": 120,
        },
        {
            "id": "rbos-013",
            "tier": 2,
            "layer": 6,
            "component": "userland-shell",
            "title": "Tier 2 Layer 6a: Sovereign Userland init, sh & Coreutils",
            "goal": "Implement userland runtime, PID 1 init, interactive `sh` shell, and coreutils over VFS & COM1 serial in userland/.",
            "accept": ["ops-core/verify.sh userland-shell exits 0", "Headless QEMU serial script executes init -> sh -> coreutils"],
            "depends_on": ["rbos-012"],
            "status": "pending",
            "timeout_min": 120,
        },
        {
            "id": "rbos-014",
            "tier": 2,
            "layer": 6,
            "component": "desktop-wm",
            "title": "Tier 2 Layer 6b: Framebuffer Desktop Window Compositor & Terminal Workspace",
            "goal": "Implement 2D window compositor, terminal pane rendering, and VirtIO-Input cursor routing over VirtIO-GPU framebuffer in desktop/.",
            "accept": ["ops-core/verify.sh desktop-wm exits 0", "make run launches desktop compositor cleanly in QEMU"],
            "depends_on": ["rbos-013"],
            "status": "pending",
            "timeout_min": 120,
        },
    ]
    return {
        "project": "rbos",
        "target": "authorss81/rbos",
        "locked": False,
        "lock_reason": "Unlocked at Redblue core v0.4.1 (Phases 001-135 complete). Tier 1 OS Simulator active immediately; Tier 2 bare-metal layers chained via depends_on.",
        "pending": len(phases),
        "completed": 0,
        "phases": phases,
    }


def apps_phases_personal() -> dict[str, Any]:
    phases = [
        {"id": "app-001", "app": "sysmon", "title": "System monitor TUI: CPU, memory, process list & keyboard nav", "status": "pending", "timeout_min": 90},
        {"id": "app-002", "app": "todo_cli", "title": "Ergonomic CLI task manager with JSON persistence, tagging & deadlines", "status": "pending", "timeout_min": 90},
        {"id": "app-003", "app": "csv_inspector", "title": "Tabular CSV viewer, columnar filtering, sorting & stats summary", "status": "pending", "timeout_min": 90},
        {"id": "app-004", "app": "pass_manager", "title": "Encrypted vault manager with HMAC/cipher checks & password generator", "status": "pending", "timeout_min": 90},
        {"id": "app-005", "app": "api_tester", "title": "HTTP request runner, response formatter & assertion suite", "status": "pending", "timeout_min": 90},
        {"id": "app-006", "app": "spreadsheet", "title": "Flagship Slice 1-3: Grid model, topological formula evaluator, TUI & CSV export", "status": "pending", "timeout_min": 120},
        {"id": "app-007", "app": "vector_canvas", "title": "ASCII/Box diagram editor & SVG flowchart exporter", "status": "pending", "timeout_min": 120},
        {"id": "app-008", "app": "markdown_ide", "title": "Live terminal markdown editor with AST outline & HTML preview", "status": "pending", "timeout_min": 120},
        {"id": "app-009", "app": "app-httpd", "title": "App-Phase 001: HTTP/1.1 micro web router, static asset server & JSON request handler", "status": "pending", "timeout_min": 120},
        {"id": "app-010", "app": "app-markdown", "title": "App-Phase 003: Pure-Redblue CommonMark parser & HTML emitter", "status": "pending", "timeout_min": 90},
        {"id": "app-011", "app": "app-kv", "title": "App-Phase 004: Embedded ACID key-value store with append-only WAL & crash recovery", "status": "pending", "timeout_min": 120},
        {"id": "app-012", "app": "app-ssg", "title": "App-Phase 005: Static site generator with frontmatter, templates & clean HTML", "status": "pending", "timeout_min": 90},
        {"id": "app-013", "app": "app-git", "title": "App-Phase 006: Content-addressable Git object store (blob/tree/commit/checkout)", "status": "pending", "timeout_min": 120},
        {"id": "app-014", "app": "app-lsp", "title": "App-Phase 007: Stdio JSON-RPC LSP daemon prototype for diagnostics & outline", "status": "pending", "timeout_min": 120},
    ]
    return {
        "project": "authorss81-rb-apps",
        "target": "authorss81/rb-apps",
        "locked": False,
        "lock_reason": "Unlocked at Redblue core v0.4.1+. Owns utility/CLI/TUI & App-Phase 001..007 exclusively (disjoint from rb-apps-org servers).",
        "pending": len(phases),
        "completed": 0,
        "phases": phases,
    }


def apps_phases_data() -> dict[str, Any]:
    # Disjoint from authorss81/rb-apps: owns Section 37.2 backend servers & lazygit-rb only.
    phases = [
        {"id": "app-015", "app": "rb-redis", "title": "rb-redis Slice 1: RESP2 parser, command dispatcher & TTL in-memory store", "status": "pending", "timeout_min": 120},
        {"id": "app-016", "app": "rb-express", "title": "rb-express Slice 1: Radix router, middleware pipeline & JSON response helpers", "status": "pending", "timeout_min": 120},
        {"id": "app-017", "app": "rb-proxy", "title": "rb-proxy Slice 1: HTTP/WebSocket reverse proxy config, upstream balancer & rate limiter", "status": "pending", "timeout_min": 120},
        {"id": "app-018", "app": "rb-auth", "title": "rb-auth Slice 1: Session & JWT token issuer/verifier microservice", "status": "pending", "timeout_min": 120},
        {"id": "app-019", "app": "lazygit-rb", "title": "lazygit-rb: Terminal Git workspace view, diff inspector & staging state machine", "status": "pending", "timeout_min": 120},
    ]
    return {
        "project": "rb-apps",
        "target": "rb-apps-org/apps",
        "locked": False,
        "lock_reason": "Unlocked at Redblue core v0.4.1+. Owns backend servers (app-015..019), disjoint from authorss81/rb-apps.",
        "pending": len(phases),
        "completed": 0,
        "phases": phases,
    }


def consolidated_pkg_phases(rb_pkg_dir: Path | None = None) -> dict[str, Any]:
    indexed = {p.stem for p in (rb_pkg_dir / "index").rglob("*.json")} if rb_pkg_dir and (rb_pkg_dir / "index").exists() else set()
    leased = {p.stem for p in (rb_pkg_dir / "leases").glob("*.json")} if rb_pkg_dir and (rb_pkg_dir / "leases").exists() else set()
    caps = {p.stem for p in (rb_pkg_dir / "capabilities").glob("*.json")} if rb_pkg_dir and (rb_pkg_dir / "capabilities").exists() else set()
    phases = []
    idx = 1
    for d in PKG_DOMAINS:
        dom = d["domain"]
        picked = 0
        for c in d["concepts"]:
            cname = c["canonical_name"]
            cid = c["id"]
            if cname in indexed or cname in leased or cid in caps:
                continue
            phases.append({
                "id": f"pkg-{dom}-{idx:03d}",
                "package": cname,
                "concept_id": cid,
                "title": c["title"],
                "goal": f"Implement pure-Redblue package '{cname}' covering {', '.join(c['required_functions'])}",
                "accept": [
                    f"ops-core/verify.sh {cname} exits 0",
                    "Pure Redblue implementation + tests covering nominal and edge/error cases",
                ],
                "status": "pending",
                "timeout_min": 90,
            })
            idx += 1
            picked += 1
            if picked >= 2:
                break
    return {
        "project": "authorss81-rb-packages",
        "target": "authorss81/rb-packages",
        "domain": "all",
        "locked": False,
        "lock_reason": "Consolidated multi-domain package runner on authorss81 synchronized via authorss81/rb-pkg CAS leases & index.",
        "pending": len(phases),
        "completed": 0,
        "phases": phases,
    }


def rean_phases_data() -> dict[str, Any]:
    phases = [
        {
            "id": "rean-001",
            "component": "sqrt2_irrational",
            "title": "Translate & Soundness-Audit Theorem: Irrationality of sqrt(2)",
            "goal": "Add theorems/sqrt2_irrational.rb + modules/Sqrt2Irrational.rb mirroring Lean 4 Mathlib proof structure and verify in tests/run.rb.",
            "accept": ["ops-core/verify.sh sqrt2_irrational exits 0"],
            "status": "pending",
            "timeout_min": 90,
        },
        {
            "id": "rean-002",
            "component": "pigeonhole",
            "title": "Translate & Soundness-Audit Theorem: Finite Pigeonhole Principle",
            "goal": "Add theorems/pigeonhole.rb + modules/Pigeonhole.rb with AST roundtrip verification.",
            "accept": ["ops-core/verify.sh pigeonhole exits 0"],
            "status": "pending",
            "timeout_min": 90,
        },
        {
            "id": "rean-003",
            "component": "fermat_little",
            "title": "Translate & Soundness-Audit Theorem: Fermat's Little Theorem",
            "goal": "Add theorems/fermat_little.rb + modules/FermatLittle.rb and expand verifier invariants.",
            "accept": ["ops-core/verify.sh fermat_little exits 0"],
            "status": "pending",
            "timeout_min": 90,
        },
        {
            "id": "rean-004",
            "component": "cantor_diagonal",
            "title": "Translate & Soundness-Audit Theorem: Cantor's Theorem (Cardinality)",
            "goal": "Add theorems/cantor_diagonal.rb + modules/CantorDiagonal.rb with natural-English goal steps.",
            "accept": ["ops-core/verify.sh cantor_diagonal exits 0"],
            "status": "pending",
            "timeout_min": 90,
        },
        {
            "id": "rean-005",
            "component": "lean_infotree",
            "title": "Lean 4 InfoTree JSON Goal-State Extractor & Plain-English Formatter",
            "goal": "Extend src/ast.rb and src/translator.rb to map Lean 4 InfoTree tactic goals to structured Redblue prose blocks.",
            "accept": ["ops-core/verify.sh lean_infotree exits 0"],
            "status": "pending",
            "timeout_min": 120,
        },
    ]
    return {
        "project": "rb-lean",
        "target": "rb-lean/rean",
        "category": "formal_math",
        "locked": False,
        "lock_reason": "Unlocked at Redblue core v0.4.1 (Phases 001-135 complete on main).",
        "pending": len(phases),
        "completed": 0,
        "phases": phases,
    }


def gui_phases_data() -> dict[str, Any]:
    specs = [
        ("gui-001", "gui_geometry", "2D Geometry, Rect, EdgeInsets, Transform & Hit-Box Math"),
        ("gui-002", "gui_color", "RGBA/HSLA Color Spaces, Hex Parsing, Alpha Blending & WCAG Contrast"),
        ("gui-003", "gui_flex_layout", "Flexbox Layout Engine (Row/Column, Wrap, Justify, Align, Grow/Shrink)"),
        ("gui-004", "gui_grid_layout", "2D Grid Layout Engine (fr Tracks, Spans, Gaps, Auto-Placement)"),
        ("gui-005", "gui_theme", "Design Tokens, Light/Dark/High-Contrast Themes & Style Inheritance"),
        ("gui-006", "gui_vnode", "Virtual Widget Tree, Keyed Diffing & Minimal Patch Generation"),
        ("gui-007", "gui_signals", "Reactive Signals, Computed Derivations, Effects, Batching & Cycle Guard"),
        ("gui-008", "gui_events", "Pointer/Keyboard Event Dispatcher, Hit-Testing, Capture & Bubble"),
        ("gui-009", "gui_focus", "Focus Manager, Tab Order, Focus Traps & Arrow-Key Navigation"),
        ("gui-010", "gui_text_layout", "UTF-8 Text Wrapping, Ellipsis, Line Metrics & Caret Offset Mapping"),
        ("gui-011", "gui_canvas2d", "2D Software Canvas Rasterizer (Lines, Rounded Rects, Circles, Clip, Blit)"),
        ("gui-012", "gui_vector_path", "SVG Path Subset Parser (M/L/Q/C/Z), Flattening & Scanline Fill"),
        ("gui-013", "gui_tui_backend", "ANSI Terminal Cell-Buffer Diff Renderer & Box-Drawing Compositor"),
        ("gui-014", "gui_rbos_fb", "rbos 32-bit ARGB/RGBA Framebuffer Target & Dirty-Rect Blitter"),
        ("gui-015", "gui_wasm_bridge", "Deterministic WASM Canvas Draw-Command Encoder & Event Decoder"),
        ("gui-016", "gui_widget_button", "Core Interactive Controls (Button, Toggle, Checkbox, Radio, Switch)"),
        ("gui-017", "gui_widget_input", "Single/Multi-Line Text Input Model (Caret, Selection, Undo/Redo, UTF-8)"),
        ("gui-018", "gui_scroll_list", "ScrollView & O(1) Virtualized List Viewport for 100k+ Items"),
        ("gui-019", "gui_data_table", "Sortable Data Table & Expandable TreeGrid with Sticky Headers"),
        ("gui-020", "gui_overlay", "Modal, Dialog, Toast Queue & Edge-Flipping Popover Positioning"),
        ("gui-021", "gui_navigation", "Command Palette (Fuzzy Filter), Nested Menus & Reorderable Tabs"),
        ("gui-022", "gui_docking", "Resizable Split Panes, Min-Size Constraints & Layout Serialization"),
        ("gui-023", "gui_animation", "Tweening, Cubic-Bezier, Spring Physics & Keyframe Timeline"),
        ("gui-024", "gui_a11y", "Accessibility Tree, ARIA Role/State Validation & Keyboard-Only Audit"),
    ]
    phases = [
        {
            "id": pid,
            "component": comp,
            "title": title,
            "goal": f"Implement pure-Redblue GUI component `{comp}` under `components/{comp}/` supporting TUI, rbos framebuffer, and WASM targets with full unit and edge-case tests.",
            "accept": [
                f"ops-core/verify.sh {comp} exits 0",
                f"components/{comp}/src/{comp}.rbl and components/{comp}/tests/{comp}_test.rbl pass rb test",
            ],
            "status": "pending",
            "timeout_min": 120,
        }
        for pid, comp, title in specs
    ]
    return {
        "project": "rbl-gui",
        "target": "rbl-gui/gui",
        "locked": False,
        "pending": len(phases),
        "completed": 0,
        "phases": phases,
    }


def ide_phases_data() -> dict[str, Any]:
    return {
        "project": "rb-ide",
        "target": "authorss81/rb-ide",
        "locked": True,
        "lock_reason": "Milestone 1.5 lock active. Initiated once rb-pkg manifest stabilizes and rb-apps ships first 3 dogfooding apps.",
        "pending": 5,
        "completed": 0,
        "phases": [
            {"id": "ide-001", "component": "rb-lsp", "title": "LSP 3.17 JSON-RPC daemon: initialize, shutdown, textDocument/didOpen, didChange", "status": "pending", "timeout_min": 120},
            {"id": "ide-002", "component": "rb-lsp-diag", "title": "Compiler error mapping to LSP PublishDiagnostics with range underline and remedy tips", "status": "pending", "timeout_min": 120},
            {"id": "ide-003", "component": "textmate", "title": "Redblue TextMate grammar: English keyword highlighting, string interpolation, comments", "status": "pending", "timeout_min": 90},
            {"id": "ide-004", "component": "vscode-client", "title": "VS Code extension client: server lifecycle management, auto-formatting on save", "status": "pending", "timeout_min": 120},
            {"id": "ide-005", "component": "tree-sitter-redblue", "title": "Tree-sitter Redblue grammar and parser bindings for syntax tree queries", "status": "pending", "timeout_min": 120},
        ],
    }


def prepare_repo_checkout(slug: str, local_dir: Path | None, temp_root: Path, dry_run: bool = False) -> Path:
    if not dry_run and local_dir is not None and local_dir.exists() and (local_dir / ".git").exists():
        run_cmd(["git", "-C", str(local_dir), "pull", "--rebase", "origin", "main"])
        return local_dir
    dest = temp_root / slug.replace("/", "__")
    if dest.exists():
        shutil.rmtree(dest)
    run_cmd(["git", "clone", "--depth", "1", "--single-branch", f"https://github.com/{slug}.git", str(dest)])
    return dest


def commit_and_push_if_changed(repo_dir: Path, message: str, dry_run: bool, sh_paths: list[Path] | None = None) -> bool:
    for p in sh_paths or []:
        if p.exists():
            run_cmd(["git", "-C", str(repo_dir), "update-index", "--add", "--chmod=+x", str(p.relative_to(repo_dir))], check=False)
    status = run_cmd(["git", "-C", str(repo_dir), "status", "--porcelain"]).stdout.strip()
    if not status:
        return False
    if dry_run:
        print(f"  [DRY-RUN] {repo_dir.name} changed:\n{status}")
        return True
    run_cmd(["git", "-C", str(repo_dir), "config", "user.name", "authorss81"])
    run_cmd(["git", "-C", str(repo_dir), "config", "user.email", "authorss81@gmail.com"])
    run_cmd(["git", "-C", str(repo_dir), "add", "-A"])
    for p in sh_paths or []:
        if p.exists():
            run_cmd(["git", "-C", str(repo_dir), "update-index", "--chmod=+x", str(p.relative_to(repo_dir))], check=False)
    cached_check = run_cmd(["git", "-C", str(repo_dir), "diff", "--cached", "--quiet"], check=False)
    if cached_check.returncode == 0:
        return False
    run_cmd(["git", "-C", str(repo_dir), "commit", "-m", message])
    for attempt in range(1, 4):
        res = run_cmd(["git", "-C", str(repo_dir), "push", "origin", "main"], check=False)
        if res.returncode == 0:
            return True
        if attempt < 3:
            import time
            time.sleep(2 * attempt)
    print(f"  [WARN] push failed after 3 attempts for {repo_dir.name}: {res.stderr.strip()}")
    return False


def populate_ops_common(
    repo: Path,
    ops_slug: str,
    target_slug: str,
    track: str,
    domain_key: str,
    cron_expr: str,
    org_name: str,
    desc: str,
    phases_obj: dict[str, Any],
    overwrite_phases: bool = False,
    max_workers: int = 18,
) -> list[Path]:
    write_lf(repo / ".coderabbit.yaml", CODERABBIT_YAML)
    write_lf(repo / ".gitignore", OPS_GITIGNORE)
    write_lf(repo / ".gitattributes", "* text=auto eol=lf\n*.rbc binary\n*.exe binary\n*.rb linguist-detectable=false\n")
    write_lf(repo / "README.md", build_ops_readme_md(ops_slug, target_slug, desc))
    write_lf(repo / "AGENTS.md", build_ops_agents_md(ops_slug, target_slug))

    if overwrite_phases or not (repo / "phases.json").exists():
        if (repo / "phases.json").exists():
            try:
                old_data = json.loads((repo / "phases.json").read_text(encoding="utf-8-sig"))
                old_by_id = {p.get("id"): p for p in old_data.get("phases", []) if isinstance(p, dict) and p.get("id")}
                for np in phases_obj.get("phases", []):
                    op = old_by_id.get(np.get("id"))
                    if op and op.get("status") in ("completed", "blocked", "deferred_upstream", "blocked_permanent"):
                        for k in ("status", "attempts", "reopened_count", "upstream_issue_number", "upstream_issue_url"):
                            if k in op:
                                np[k] = op[k]
                seed_ids = {p.get("id") for p in phases_obj.get("phases", []) if isinstance(p, dict)}
                for op in old_data.get("phases", []):
                    if isinstance(op, dict) and op.get("id") and op.get("id") not in seed_ids:
                        phases_obj.setdefault("phases", []).append(op)
                phases_obj["pending"] = sum(1 for p in phases_obj.get("phases", []) if p.get("status") == "pending")
                phases_obj["completed"] = sum(1 for p in phases_obj.get("phases", []) if p.get("status") == "completed")
            except Exception:
                pass
        write_json(repo / "phases.json", phases_obj)
    else:
        raw = (repo / "phases.json").read_bytes()
        if raw.startswith(b"\xef\xbb\xbf"):
            write_lf(repo / "phases.json", raw[3:].decode("utf-8"))

    (repo / "phases").mkdir(parents=True, exist_ok=True)
    if not any((repo / "phases").iterdir()):
        write_lf(repo / "phases/.gitkeep", "")

    write_lf(repo / "ops-core/agents/builder.md", BUILDER_AGENT_MD)
    write_lf(repo / "ops-core/agents/reviewer.md", REVIEWER_AGENT_MD)
    write_lf(repo / "ops-core/agents/verifier.md", VERIFIER_AGENT_MD)
    write_lf(repo / "ops-core/agents/auditor.md", AUDITOR_AGENT_MD)

    dsh = repo / "ops-core/dispatch.sh"
    vsh = repo / "ops-core/verify.sh"
    write_lf(dsh, dispatch_sh(track, "target-repo", org_name))
    write_lf(vsh, verify_sh(track, "target-repo"))
    for s in (dsh, vsh):
        s.chmod(s.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    wf_dir = repo / ".github/workflows"
    write_lf(wf_dir / "worker.yml", worker_yml(ops_slug, target_slug, track, org_name, cron_expr, max_workers=max_workers))
    write_lf(wf_dir / "worker_dispatcher.yml", worker_dispatcher_yml(ops_slug, track, cron_expr, max_workers=max_workers))
    write_lf(wf_dir / "auditor.yml", auditor_yml(ops_slug, target_slug, track, domain_key, max_workers=max_workers))
    write_lf(wf_dir / "nightly_sweep.yml", nightly_sweep_yml(ops_slug, target_slug, track))
    write_lf(wf_dir / "smoke_test.yml", smoke_test_yml(ops_slug, target_slug))
    write_lf(wf_dir / "smoke_parallel.yml", smoke_parallel_yml(ops_slug))
    write_lf(wf_dir / "triage_evaluator.yml", triage_evaluator_yml(target_slug, track))
    write_lf(wf_dir / "cleanup.yml", cleanup_yml())

    for wf in sorted(wf_dir.glob("*.yml")):
        _validate_workflow_yaml(wf)

    return [dsh, vsh]


def _validate_workflow_yaml(path: Path) -> None:
    """Fail loudly when a generated workflow is not valid YAML.

    A de-indented heredoc body inside a `run: |` block silently ends the block
    scalar, which makes GitHub reject the whole workflow file and every worker
    dispatch fail. Catching it at generation time is far cheaper than finding
    it from a red Actions tab.
    """
    text = path.read_text(encoding="utf-8")
    try:
        import yaml  # type: ignore
    except ModuleNotFoundError:
        yaml = None  # type: ignore
    if yaml is not None:
        try:
            yaml.safe_load(text)
        except Exception as exc:  # noqa: BLE001 - surface the parser message
            raise SystemExit(f"invalid YAML in {path}: {exc}") from exc
        return
    lines = text.splitlines()
    i = 0
    while i < len(lines):
        match = re.match(r"^(\s*)[\w.-]+:\s*[|>][-+]?\s*$", lines[i])
        if not match:
            i += 1
            continue
        base = len(match.group(1))
        i += 1
        while i < len(lines) and (not lines[i].strip() or (len(lines[i]) - len(lines[i].lstrip())) > base):
            i += 1
        if i < len(lines) and lines[i].strip():
            raise SystemExit(f"invalid block scalar in {path}:{i + 1}: {lines[i][:80]!r}")


def main() -> int:
    parser = argparse.ArgumentParser(description="Synchronize all Redblue ecosystem repositories.")
    parser.add_argument("--dry-run", action="store_true", help="Print changes without pushing.")
    parser.add_argument("--init-targets", action="store_true", help="Also clone/re-scaffold target repos (rb-apps, rb-packages).")
    parser.add_argument("--only", default="all", help="Comma-separated tracks to sync (all,pkg,apps,rbos,ide,gui,lean,fallbacks).")
    args = parser.parse_args()
    only_set = {s.strip().lower() for s in args.only.split(",") if s.strip()}
    def want(track: str) -> bool:
        return "all" in only_set or track in only_set

    temp_root = Path(tempfile.mkdtemp(prefix="rb_ecosync_"))
    print(f"Sync staging root: {temp_root}")
    updated: list[str] = []

    try:
        # 1. authorss81/rb-pkg
        rb_pkg = None
        if want("pkg") or want("fallbacks"):
            rb_pkg = prepare_repo_checkout("authorss81/rb-pkg", ROOT_WSL / "rb-pkg", temp_root, args.dry_run)
        if want("pkg") and rb_pkg is not None:
            write_lf(rb_pkg / ".coderabbit.yaml", CODERABBIT_YAML)
            write_lf(rb_pkg / "leases/.gitkeep", "")
            for d in PKG_DOMAINS:
                dom = d["domain"]
                cat = d["taxonomy_category"]
                tax_file = rb_pkg / f"taxonomy/{dom}/{cat}.json"
                if not tax_file.exists():
                    write_json(tax_file, {
                        "domain": dom,
                        "category": cat,
                        "benchmark_reference": " / ".join(d["benchmarks"]),
                        "concepts": d["concepts"],
                    })
            sh_list = list((rb_pkg / "scripts").glob("*.sh"))
            if commit_and_push_if_changed(rb_pkg, "chore(taxonomy): populate all 9 domain taxonomies and lease dir [skip ci]", args.dry_run, sh_list):
                updated.append("authorss81/rb-pkg")

        # 2. 9 Domain Package Pairs
        if want("pkg"):
            for i, d in enumerate(PKG_DOMAINS):
                org = d["org"]
                dom = d["domain"]
                pkg_slug = f"{org}/packages"
                ops_slug = f"{org}/ops"

                local_pkg = ROOT_WSL / "rb-pkg-math-packages" if dom == "math" else None
                local_ops = ROOT_WSL / "rb-pkg-math-ops" if dom == "math" else None

                pkg_repo = prepare_repo_checkout(pkg_slug, local_pkg, temp_root, args.dry_run)
                write_lf(pkg_repo / ".coderabbit.yaml", CODERABBIT_YAML)
                write_lf(pkg_repo / ".gitignore", PKG_TARGET_GITIGNORE)
                write_lf(pkg_repo / ".gitattributes", "* text=auto eol=lf\n*.rbc binary\n*.exe binary\n*.rb linguist-detectable=false\n")
                write_lf(pkg_repo / "README.md", build_pkg_readme_md(d))
                write_lf(pkg_repo / "AGENTS.md", build_pkg_agents_md(d))
                write_lf(pkg_repo / "opencode.json", OPENCODE_PROJECT_JSON)
                if not (pkg_repo / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md").exists():
                    write_lf(pkg_repo / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md", LEDGER_TEMPLATE)
                write_lf(pkg_repo / "packages/.gitkeep", "")
                if commit_and_push_if_changed(pkg_repo, f"chore(init): complete {org}/packages layout, AGENTS.md and ledger [skip ci]", args.dry_run):
                    updated.append(pkg_slug)

                ops_repo = prepare_repo_checkout(ops_slug, local_ops, temp_root, args.dry_run)
                cron_min = (i * 5) % 60
                shs = populate_ops_common(
                    ops_repo, ops_slug, pkg_slug, "pkg", dom, f"{cron_min} */4 * * *", org,
                    d["title"], seed_pkg_phases(d, pkg_repo), overwrite_phases=True,
                )
                if commit_and_push_if_changed(ops_repo, f"feat(ops): deploy full 18-worker ops-core, workflows & domain phases for {org} [skip ci]", args.dry_run, shs):
                    updated.append(ops_slug)

        # 3. rb-apps-org/apps & rb-apps-org/ops
        if want("apps"):
            apps_repo = prepare_repo_checkout("rb-apps-org/apps", None, temp_root)
            write_lf(apps_repo / ".coderabbit.yaml", CODERABBIT_YAML)
            write_lf(apps_repo / ".gitignore", PKG_TARGET_GITIGNORE)
            write_lf(apps_repo / ".gitattributes", "* text=auto eol=lf\n*.rbc binary\n*.exe binary\n*.rb linguist-detectable=false\n")
            write_lf(apps_repo / "README.md", """# Redblue Applications Incubator (`rb-apps-org/apps`)

Practical desktop, TUI, CLI, and production backend applications built natively in **Redblue**.

## Execution Models
1. **Terminal UI (TUI)**: Box-drawing, palettes, and keyboard navigation (`tui`).
2. **WebAssembly (WASM)**: Browser-ready execution via `rb wasm`.
3. **Single-File Executables**: Bundled standalone apps via `rb bundle`.

## Sectors & App Catalog
- **Utility & TUI**: `sysmon`, `todo_cli`, `csv_inspector`, `pass_manager`, `api_tester`, `spreadsheet`, `vector_canvas`, `markdown_ide`, `lazygit-rb`.
- **Core App-Phases (Roadmap Section 3)**: `app-httpd`, `app-markdown`, `app-kv`, `app-ssg`, `app-git`, `app-lsp`.
- **Production Servers (Roadmap Section 37.2)**: `rb-redis`, `rb-express`, `rb-proxy`, `rb-auth`.
""")
            write_lf(apps_repo / "AGENTS.md", """# AGENTS.md - rb-apps-org/apps

1. All applications live under `apps/<app_name>/{README.md, src/, tests/}` and must be written in idiomatic pure Redblue (`.rb`).
2. Every app must include deterministic tests in `apps/<app_name>/tests/` passing `rb test`.
3. Missing core language features must be logged as `[BLOCKED_BY_CORE]` in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` instead of hacks.
""")
            write_lf(apps_repo / "opencode.json", OPENCODE_PROJECT_JSON)
            if not (apps_repo / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md").exists():
                write_lf(apps_repo / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md", LEDGER_TEMPLATE)
            write_lf(apps_repo / "packages/.gitkeep", "")
            write_lf(apps_repo / "tests/.gitkeep", "")
            app_dirs = [
                "sysmon", "todo_cli", "csv_inspector", "pass_manager", "api_tester",
                "spreadsheet", "vector_canvas", "markdown_ide",
                "app-httpd", "app-markdown", "app-kv", "app-ssg", "app-git", "app-lsp",
                "rb-redis", "rb-express", "rb-proxy", "rb-auth", "lazygit-rb",
            ]
            for app_name in app_dirs:
                write_lf(apps_repo / f"apps/{app_name}/src/.gitkeep", "")
                write_lf(apps_repo / f"apps/{app_name}/tests/.gitkeep", "")
            if commit_and_push_if_changed(apps_repo, "chore(init): complete apps directory scaffolds, clean README & AGENTS.md [skip ci]", args.dry_run):
                updated.append("rb-apps-org/apps")

            apps_ops = prepare_repo_checkout("rb-apps-org/ops", None, temp_root)
            shs = populate_ops_common(
                apps_ops, "rb-apps-org/ops", "rb-apps-org/apps", "app", "apps", "20 */4 * * *",
                "rb-apps-org", "Practical Applications & Backends", apps_phases_data(), overwrite_phases=True,
            )
            if commit_and_push_if_changed(apps_ops, "feat(ops): sync full app phases (app-001..019) & parameterized workflows [skip ci]", args.dry_run, shs):
                updated.append("rb-apps-org/ops")

        # 4. authorss81/rbos & authorss81/rbos-ops + rbl-os/rbos & rbl-os/ops (12 workers, zero-deletion mirror)
        if want("rbos"):
            rbos = prepare_repo_checkout("authorss81/rbos", None, temp_root)
            write_lf(rbos / ".coderabbit.yaml", CODERABBIT_YAML)
            write_lf(rbos / ".gitignore", (
                "target/\n\n"
                "# Generated build outputs. The build/ tree is recreated by `make`; it must\n"
                "# never be tracked, or a stale object from one toolchain becomes part of the\n"
                "# tree that the next build trusts. See tools/build_hygiene_test.sh.\n"
                "/build/\n*.o\n*.d\n*.elf\n*.so\n*.img\n*.bin\n*.iso\n*.lock\n*.log\n*.rbc\n"
            ))
            write_lf(rbos / "README.md", """# Redblue Sovereign OS (`rbos`)

The sovereign operating system simulator, kernel, and desktop workspace for the **Redblue** programming language.

## Two-Tier Architecture (`FUTURE_ROADMAP_AND_DEFERRED.md` §§5.2, 11.2, 28.2)
- **Tier 1 (OS Simulator & Microkernel Workbench — Pure Redblue)**:
  CPU emulator, simulated MMU/paging/arenas, TCB preemptive scheduler, VirtIO ring devices, VFS/RAMFS/TarFS/DevFS, and interactive `sh` workspace under `sim/`.
- **Tier 2 (Bare-Metal 6-Layer Kernel & Headless QEMU Pipeline)**:
  1. `kernel/boot/`, `kernel/arch/x86_64/`: Multiboot2 stub, GDT, IDT & COM1 serial console.
  2. `kernel/mem/`: Physical frame allocator, 4KB virtual paging & per-fiber bump arenas.
  3. `kernel/sched/`: Preemptive fiber scheduler, TCB & timer interrupts.
  4. `kernel/drivers/`: VirtIO-Block, Net, Input, GPU, ACPI & NVMe drivers.
  5. `fs/`: VFS, RAMFS, TarFS, DevFS & SimpleFS.
  6. `userland/`, `desktop/`: Sovereign `init`, `sh` & framebuffer window manager.
""")
            write_lf(rbos / "AGENTS.md", """# AGENTS.md - authorss81/rbos

1. **Bottom-Up Layer Discipline**: Tier 1 runs pure Redblue under `sim/{src,tests}/` via `rb test`; Tier 2 implements layers 1..6 under `kernel/`, `fs/`, `userland/`, `desktop/` and validates in headless QEMU (`qemu-system-x86_64 -cdrom rbos.iso -serial stdio -display none -no-reboot`).
2. Never add placeholder mocks or bypass failed serial assertions.
3. If a Tier 2 capability requires unimplemented compiler primitives (Perceus/native codegen), log `[BLOCKED_BY_CORE]` in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`.
""")
            write_lf(rbos / "opencode.json", OPENCODE_PROJECT_JSON)
            write_lf(rbos / "rb.toml", """[package]
name = "rbos"
version = "0.1.0"
description = "Redblue Sovereign OS Simulator and 6-Layer Bare-Metal Kernel"
license = "MIT"
repository = "https://github.com/authorss81/rbos"
""")
            if not (rbos / "Makefile").exists():
                write_lf(rbos / "Makefile", """.PHONY: sim-test iso run-headless run clean

sim-test:
\tfor f in sim/tests/*.rb; do rb test "$$f" || exit 1; done

iso:
\t@echo "Tier 2 bare-metal ISO build not yet populated." && exit 1

run-headless: iso
\tqemu-system-x86_64 -cdrom rbos.iso -serial stdio -display none -no-reboot

run: iso
\tqemu-system-x86_64 -cdrom rbos.iso

clean:
\trm -f rbos.iso *.bin
""")
            if not (rbos / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md").exists():
                write_lf(rbos / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md", LEDGER_TEMPLATE)
            for sub in [
                "sim/src", "sim/tests",
                "kernel/boot", "kernel/arch/x86_64", "kernel/mem", "kernel/sched", "kernel/drivers",
                "fs", "userland", "desktop", "tests/headless_qemu",
            ]:
                write_lf(rbos / f"{sub}/.gitkeep", "")
            if commit_and_push_if_changed(rbos, "chore(init): scaffold Tier 1 sim & Tier 2 6-layer rbos tree, AGENTS.md & Makefile [skip ci]", args.dry_run):
                updated.append("authorss81/rbos")

        if want("rbos"):
            rbos_ops = prepare_repo_checkout("authorss81/rbos-ops", None, temp_root)
            rbos_legacy_ph = rbos_phases_data()
            if (rbos_ops / "phases.json").exists():
                try:
                    rbos_legacy_ph = json.loads((rbos_ops / "phases.json").read_text(encoding="utf-8"))
                except Exception:
                    pass
            rbos_legacy_ph["locked"] = True
            shs = populate_ops_common(
                rbos_ops, "authorss81/rbos-ops", "authorss81/rbos", "rbos", "rbos", "35 */6 * * *",
                "authorss81", "Redblue Sovereign OS (ARCHIVED - Migrated to rbl-os/ops)", rbos_legacy_ph, overwrite_phases=True, max_workers=12,
            )
            write_lf(rbos_ops / "phases/.stop", "Migrated to rbl-os/rbos and rbl-os/ops; authorss81/rbos-ops preserved as archive with workflows stopped.\n")
            for wf_file in (rbos_ops / ".github/workflows").glob("*.yml"):
                wf_file.unlink()
            if commit_and_push_if_changed(rbos_ops, "chore(rbos-ops): stop legacy workflows after non-destructive migration to rbl-os/ops [skip ci]", args.dry_run, shs):
                updated.append("authorss81/rbos-ops")

            rbl_os_ops = prepare_repo_checkout("rbl-os/ops", None, temp_root)
            shs = populate_ops_common(
                rbl_os_ops, "rbl-os/ops", "rbl-os/rbos", "rbos", "rbos", "35 */4 * * *",
                "rbl-os", "Redblue Sovereign OS (12-Worker Track)", rbos_phases_data(), overwrite_phases=False, max_workers=12,
            )
            if commit_and_push_if_changed(rbl_os_ops, "feat(rbl-os/ops): configure rbl-os/rbos target & 12-worker cap [skip ci]", args.dry_run, shs):
                updated.append("rbl-os/ops")

        # 5. rb-lean/rean & rb-lean/rean-ops
        if want("lean"):
            rean = prepare_repo_checkout("rb-lean/rean", ROOT_WSL / "rean", temp_root, args.dry_run)
            write_lf(rean / "opencode.json", OPENCODE_PROJECT_JSON)
            if not (rean / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md").exists():
                write_lf(rean / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md", LEDGER_TEMPLATE)
            if commit_and_push_if_changed(rean, "chore(init): add opencode config and out-of-scope ledger [skip ci]", args.dry_run):
                updated.append("rb-lean/rean")

            rean_ops = prepare_repo_checkout("rb-lean/rean-ops", ROOT_WSL / "rean-ops", temp_root, args.dry_run)
            rean_ph = rean_phases_data()
            rean_ph["locked"] = True
            shs = populate_ops_common(
                rean_ops, "rb-lean/rean-ops", "rb-lean/rean", "rean", "formal_math", "45 */4 * * *",
                "rb-lean", "Lean 4 <-> Redblue Mathematical Bridge (PAUSED)", rean_ph, overwrite_phases=True,
            )
            write_lf(rean_ops / "phases/.stop", "Permanently stopped: rean theorem-translation track paused to preserve API keys & runners.\n")
            for wf_file in (rean_ops / ".github/workflows").glob("*.yml"):
                wf_file.unlink()
            if commit_and_push_if_changed(rean_ops, "chore(rean-ops): permanently stop workflows and add phases/.stop marker [skip ci]", args.dry_run, shs):
                updated.append("rb-lean/rean-ops")

        # 6. authorss81/rb-ide & authorss81/rb-ide-ops (Wave 2: keep locked=true!) + rbl-ide/ide & rbl-ide/ops (12 workers, active)
        if want("ide"):
            rb_ide = prepare_repo_checkout("authorss81/rb-ide", None, temp_root)
            write_lf(rb_ide / ".coderabbit.yaml", CODERABBIT_YAML)
            write_lf(rb_ide / ".gitignore", PKG_TARGET_GITIGNORE)
            write_lf(rb_ide / ".gitattributes", "* text=auto eol=lf\n*.rbc binary\n*.exe binary\n*.rb linguist-detectable=false\n")
            write_lf(rb_ide / "AGENTS.md", """# AGENTS.md - authorss81/rb-ide

Wave 2 Tooling & IDE workspace (LSP 3.17, TextMate/Tree-sitter grammars, VS Code integration).
Unlocks at Milestone 1.5 once `rb-pkg` stabilizes and `rb-apps-org` ships flagship dogfooding apps.
""")
            write_lf(rb_ide / "opencode.json", OPENCODE_PROJECT_JSON)
            if not (rb_ide / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md").exists():
                write_lf(rb_ide / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md", LEDGER_TEMPLATE)
            for comp in ["rb-lsp", "rb-lsp-diag", "textmate", "vscode-client", "tree-sitter-redblue"]:
                write_lf(rb_ide / f"{comp}/.gitkeep", "")
            if commit_and_push_if_changed(rb_ide, "chore(init): add AGENTS.md, component dirs & ledger to rb-ide [skip ci]", args.dry_run):
                updated.append("authorss81/rb-ide")

            rb_ide_ops = prepare_repo_checkout("authorss81/rb-ide-ops", None, temp_root)
            shs = populate_ops_common(
                rb_ide_ops, "authorss81/rb-ide-ops", "authorss81/rb-ide", "ide", "ide", "50 4 * * *",
                "authorss81", "Tooling & IDE Integrations (Wave 2)", ide_phases_data(), overwrite_phases=True,
            )
            if commit_and_push_if_changed(rb_ide_ops, "chore(ide-ops): strip BOM and sync workflows (Wave 2 Milestone 1.5 lock preserved) [skip ci]", args.dry_run, shs):
                updated.append("authorss81/rb-ide-ops")

            rbl_ide = prepare_repo_checkout("rbl-ide/ide", None, temp_root)
            write_lf(rbl_ide / ".coderabbit.yaml", CODERABBIT_YAML)
            write_lf(rbl_ide / ".gitignore", PKG_TARGET_GITIGNORE)
            write_lf(rbl_ide / ".gitattributes", "* text=auto eol=lf\n*.rbc binary\n*.exe binary\n*.rb linguist-detectable=false\n")
            write_lf(rbl_ide / "AGENTS.md", """# AGENTS.md - rbl-ide/ide

Tooling & IDE Track (12-worker parallel orchestrator in `rbl-ide/ops`): LSP 3.17, diagnostics, TextMate/Tree-sitter grammars, VS Code integration.
Log any missing core compiler/runtime primitives to `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` with `[BLOCKED_BY_CORE]` so `rbops` implements them upstream.
""")
            write_lf(rbl_ide / "opencode.json", OPENCODE_PROJECT_JSON)
            if not (rbl_ide / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md").exists():
                write_lf(rbl_ide / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md", LEDGER_TEMPLATE)
            for comp in ["rb-lsp", "rb-lsp-diag", "textmate", "vscode-client", "tree-sitter-redblue"]:
                write_lf(rbl_ide / f"{comp}/.gitkeep", "")
            if commit_and_push_if_changed(rbl_ide, "chore(init): scaffold rbl-ide/ide AGENTS.md, component dirs & ledger [skip ci]", args.dry_run):
                updated.append("rbl-ide/ide")

            rbl_ide_ops = prepare_repo_checkout("rbl-ide/ops", None, temp_root)
            rbl_ide_ph = dict(ide_phases_data())
            rbl_ide_ph["locked"] = False
            shs = populate_ops_common(
                rbl_ide_ops, "rbl-ide/ops", "rbl-ide/ide", "ide", "ide", "15 */4 * * *",
                "rbl-ide", "Tooling & IDE Integrations (6-Worker Track)", rbl_ide_ph, overwrite_phases=False, max_workers=6,
            )
            if commit_and_push_if_changed(rbl_ide_ops, "feat(rbl-ide/ops): cap to 6 workers & fix auditor rebase conflict [skip ci]", args.dry_run, shs):
                updated.append("rbl-ide/ops")

        # 6b. rbl-gui/gui & rbl-gui/ops (12 parallel workers)
        if want("gui"):
            rb_gui = prepare_repo_checkout("rbl-gui/gui", None, temp_root)
            write_lf(rb_gui / ".coderabbit.yaml", CODERABBIT_YAML)
            write_lf(rb_gui / ".gitignore", PKG_TARGET_GITIGNORE)
            write_lf(rb_gui / ".gitattributes", "* text=auto eol=lf\n*.rbc binary\n*.exe binary\n*.rb linguist-detectable=false\n")
            write_lf(rb_gui / "README.md", """# Redblue GUI Components (`rbl-gui/gui`)

Pure-`.rbl` GUI layout engine, reactive state, widgets, 2D canvas, TUI, `rbos` framebuffer, and WASM components for the **Redblue** programming language.

## Structure
- `components/<name>/rb.toml` — Component manifest and target backends (`tui`, `rbos-fb`, `wasm`)
- `components/<name>/src/<name>.rbl` — Pure-Redblue implementation
- `components/<name>/tests/<name>_test.rbl` — Unit, layout, and edge-case test suites
- `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` — Missing native runtime/windowing primitives (`[BLOCKED_BY_CORE]`)
""")
            write_lf(rb_gui / "AGENTS.md", """# AGENTS.md - rbl-gui/gui

Pure-Redblue GUI Components Track (12-worker parallel orchestrator in `rbl-gui/ops`).
Build pure-`.rbl` layout, widget, canvas, TUI, `rbos` framebuffer, and WASM components under `components/<name>/`.
Log any missing native windowing/GPU/runtime primitives to `docs/ledger/<name>.md` with `[BLOCKED_BY_CORE]` so `rbops` implements them upstream.
""")
            write_lf(rb_gui / "opencode.json", OPENCODE_PROJECT_JSON)
            if not (rb_gui / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md").exists():
                write_lf(rb_gui / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md", LEDGER_TEMPLATE)
            write_lf(rb_gui / "components/.gitkeep", "")
            if commit_and_push_if_changed(rb_gui, "chore(init): scaffold rbl-gui/gui README, AGENTS.md, config & components dir [skip ci]", args.dry_run):
                updated.append("rbl-gui/gui")

            rb_gui_ops = prepare_repo_checkout("rbl-gui/ops", None, temp_root)
            shs = populate_ops_common(
                rb_gui_ops, "rbl-gui/ops", "rbl-gui/gui", "gui", "gui", "25 */4 * * *",
                "rbl-gui", "Redblue Pure-.rbl GUI Components (6-Worker Track)", gui_phases_data(), overwrite_phases=False, max_workers=6,
            )
            if commit_and_push_if_changed(rb_gui_ops, "feat(gui-ops): cap to 6 workers & fix auditor rebase conflict [skip ci]", args.dry_run, shs):
                updated.append("rbl-gui/ops")

        # 7. Consolidated Personal Account Repos (authorss81/rb-apps{,-ops} + authorss81/rb-packages{,-ops})
        if want("fallbacks") and args.init_targets:
            p_apps = prepare_repo_checkout("authorss81/rb-apps", None, temp_root)
            write_lf(p_apps / ".coderabbit.yaml", CODERABBIT_YAML)
            write_lf(p_apps / ".gitignore", PKG_TARGET_GITIGNORE)
            write_lf(p_apps / ".gitattributes", "* text=auto eol=lf\n*.rbc binary\n*.exe binary\n*.rb linguist-detectable=false\n")
            write_lf(p_apps / "README.md", """# Redblue Applications (`authorss81/rb-apps`)

Canonical practical CLI/TUI & core application incubator built natively in **Redblue** (disjoint from backend servers in `rb-apps-org`).

## Applications
- `sysmon`, `todo_cli`, `csv_inspector`, `pass_manager`, `api_tester`, `spreadsheet`, `vector_canvas`, `markdown_ide`
- `app-httpd`, `app-markdown`, `app-kv`, `app-ssg`, `app-git`, `app-lsp`
""")
            write_lf(p_apps / "AGENTS.md", """# AGENTS.md - authorss81/rb-apps

1. All applications live under `apps/<app_name>/{README.md, src/, tests/}` in idiomatic pure Redblue (`.rb`).
2. Every app must include deterministic tests in `apps/<app_name>/tests/` passing `rb test`.
3. Missing core language features must be logged as `[BLOCKED_BY_CORE]` in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`.
""")
            write_lf(p_apps / "opencode.json", OPENCODE_PROJECT_JSON)
            if not (p_apps / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md").exists():
                write_lf(p_apps / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md", LEDGER_TEMPLATE)
            write_lf(p_apps / "packages/.gitkeep", "")
            write_lf(p_apps / "tests/.gitkeep", "")
            for app_name in [
                "sysmon", "todo_cli", "csv_inspector", "pass_manager", "api_tester",
                "spreadsheet", "vector_canvas", "markdown_ide",
                "app-httpd", "app-markdown", "app-kv", "app-ssg", "app-git", "app-lsp",
            ]:
                write_lf(p_apps / f"apps/{app_name}/src/.gitkeep", "")
                write_lf(p_apps / f"apps/{app_name}/tests/.gitkeep", "")
            if commit_and_push_if_changed(p_apps, "chore(init): scaffold authorss81/rb-apps canonical app workspace [skip ci]", args.dry_run):
                updated.append("authorss81/rb-apps")

        if want("fallbacks"):
            p_apps_ops = prepare_repo_checkout("authorss81/rb-apps-ops", None, temp_root)
            shs = populate_ops_common(
                p_apps_ops, "authorss81/rb-apps-ops", "authorss81/rb-apps", "app", "apps", "15 */3 * * *",
                "authorss81", "Redblue Practical Apps (Personal Quota Safe <=2 Workers)", apps_phases_personal(),
                overwrite_phases=True, max_workers=2,
            )
            if commit_and_push_if_changed(p_apps_ops, "feat(ops): deploy authorss81/rb-apps-ops workflows & app-001..014 phases [skip ci]", args.dry_run, shs):
                updated.append("authorss81/rb-apps-ops")

            if args.init_targets:
                p_pkgs = prepare_repo_checkout("authorss81/rb-packages", None, temp_root)
                write_lf(p_pkgs / ".coderabbit.yaml", CODERABBIT_YAML)
                write_lf(p_pkgs / ".gitignore", PKG_TARGET_GITIGNORE)
                write_lf(p_pkgs / ".gitattributes", "* text=auto eol=lf\n*.rbc binary\n*.exe binary\n*.rb linguist-detectable=false\n")
                write_lf(p_pkgs / "README.md", """# Redblue Consolidated Packages (`authorss81/rb-packages`)

Pure-Redblue multi-domain packages synchronized via atomic CAS leases and capability registry in [`authorss81/rb-pkg`](https://github.com/authorss81/rb-pkg) (zero namespace collision with domain orgs).
""")
                write_lf(p_pkgs / "AGENTS.md", """# AGENTS.md - authorss81/rb-packages

1. Pure Redblue `.rb` packages under `packages/<pkg_name>/{package.json, rb.toml, README.md, src/, tests/}`.
2. Every package must pass `rb test packages/<pkg_name>/tests/`.
3. Registered in `authorss81/rb-pkg` (`leases/`, `index/`, `capabilities/`) so domain orgs never duplicate packages.
""")
                write_lf(p_pkgs / "opencode.json", OPENCODE_PROJECT_JSON)
                if not (p_pkgs / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md").exists():
                    write_lf(p_pkgs / "docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md", LEDGER_TEMPLATE)
                write_lf(p_pkgs / "packages/.gitkeep", "")
                if commit_and_push_if_changed(p_pkgs, "chore(init): scaffold authorss81/rb-packages multi-domain repo [skip ci]", args.dry_run):
                    updated.append("authorss81/rb-packages")

            p_pkgs_ops = prepare_repo_checkout("authorss81/rb-packages-ops", None, temp_root)
            shs = populate_ops_common(
                p_pkgs_ops, "authorss81/rb-packages-ops", "authorss81/rb-packages", "pkg", "all", "25 */3 * * *",
                "authorss81", "Redblue Consolidated Packages (<=12 Independent Worker Workflows, CAS Synced to rb-pkg)", consolidated_pkg_phases(rb_pkg),
                overwrite_phases=True, max_workers=12,
            )
            if commit_and_push_if_changed(p_pkgs_ops, "feat(ops): deploy authorss81/rb-packages-ops workflows & 18 multi-domain phases [skip ci]", args.dry_run, shs):
                updated.append("authorss81/rb-packages-ops")

        print(f"\\nDONE. Repositories updated ({len(updated)}): {updated}")
        return 0
    finally:
        shutil.rmtree(temp_root, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
