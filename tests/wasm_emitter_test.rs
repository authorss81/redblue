//! Direct Redblue-bytecode-to-WebAssembly emitter tests.
//!
//! These tests pin the binary shape of the emitted modules (magic, canonical
//! LEB128 section sizes, section ordering, imports/exports), determinism, the
//! compile-time refusal of unsupported dynamic features, and execution of the
//! scalar subset under Node's WebAssembly/WASI runtime. Node is a hard test
//! requirement: a runner without `node` fails these tests instead of reporting a
//! vacuous pass with zero execution coverage.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use redblue::bytecode::vm::BytecodeVm;
use redblue::bytecode::wasm_emit::{emit, WasmTarget};
use redblue::bytecode::{compile_source, Block, BlockKind, Chunk, Instruction, Opcode};
use redblue::{run_isolated_with_depth, MAX_CALL_DEPTH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn emit_wasm(source: &str, target: WasmTarget) -> Vec<u8> {
    let chunk = compile_source(source).expect("source must compile to bytecode");
    emit(&chunk, target).expect("module must emit")
}

fn uleb(value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    let mut value = value;
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
    out
}

fn read_uleb(bytes: &[u8], cursor: &mut usize) -> u64 {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        let byte = *bytes.get(*cursor).expect("LEB128 must not be truncated");
        *cursor += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        assert!(shift < 64, "LEB128 value is too long");
    }
    result
}

fn parse_sections(wasm: &[u8]) -> Vec<(u8, &[u8])> {
    assert!(wasm.len() >= 8, "module is shorter than its header");
    assert_eq!(&wasm[0..4], b"\0asm", "magic must be \\0asm");
    assert_eq!(&wasm[4..8], &[1, 0, 0, 0], "version must be 1.0.0.0");
    let mut cursor = 8usize;
    let mut sections = Vec::new();
    let mut previous = 0u8;
    while cursor < wasm.len() {
        let id = wasm[cursor];
        cursor += 1;
        let length_start = cursor;
        let length = read_uleb(wasm, &mut cursor) as usize;
        assert_eq!(
            &wasm[length_start..cursor],
            uleb(length as u64).as_slice(),
            "section {id} length must use canonical LEB128"
        );
        assert!(id != 0, "emitter must not emit custom sections");
        assert!(
            id > previous,
            "section {id} appears out of order after {previous}"
        );
        previous = id;
        let end = cursor
            .checked_add(length)
            .expect("section length overflows")
            .min(wasm.len());
        assert_eq!(
            end - cursor,
            length,
            "section {id} claims {length} bytes but only {} remain",
            wasm.len() - cursor
        );
        sections.push((id, &wasm[cursor..end]));
        cursor = end;
    }
    sections
}

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn require_node() {
    assert!(
        node_available(),
        "node is required to execute emitted WebAssembly modules"
    );
}

fn write_temp_wasm(wasm: &[u8]) -> PathBuf {
    let dir = PathBuf::from("target/tmp/wasm_emitter_test");
    fs::create_dir_all(&dir).expect("scratch dir must be writable");
    let serial = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("m{}-{serial}.wasm", std::process::id()));
    fs::write(&path, wasm).expect("wasm scratch file must be writable");
    path
}

fn run_unknown(wasm: &[u8]) -> (String, i32) {
    run_unknown_print_status(wasm, 0)
}

fn run_unknown_print_status(wasm: &[u8], print_status: i32) -> (String, i32) {
    let path = write_temp_wasm(wasm);
    let script = r#"
const fs = require('fs');
const bytes = fs.readFileSync(process.argv[1]);
if (!WebAssembly.validate(bytes)) { console.error('INVALID'); process.exit(125); }
class Exit extends Error { constructor(code) { super('exit'); this.code = code; } }
let output = '';
let code = 0;
let instance;
instance = new WebAssembly.Instance(new WebAssembly.Module(bytes), {
  env: {
    print(ptr, len) {
      const mem = new Uint8Array(instance.exports.memory.buffer);
      output += new TextDecoder().decode(mem.slice(ptr, ptr + len));
      return __PRINT_STATUS__;
    },
    exit(c) { throw new Exit(c); }
  }
});
try {
  instance.exports.main();
} catch (e) {
  if (e instanceof Exit) code = e.code;
  else throw e;
}
process.stdout.write(output);
process.exitCode = code;
"#
    .replace("__PRINT_STATUS__", &print_status.to_string());
    let output = Command::new("node")
        .arg("--no-warnings")
        .arg("-e")
        .arg(script)
        .arg(&path)
        .output()
        .expect("node must run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("INVALID"),
        "node rejected the emitted module as invalid WebAssembly"
    );
    assert!(
        output.status.code().is_some(),
        "node was terminated by a signal: {stderr}"
    );
    assert!(stderr.is_empty(), "node reported an error: {stderr}");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        output.status.code().unwrap_or(0),
    )
}

fn run_wasip1(wasm: &[u8]) -> (String, i32) {
    let path = write_temp_wasm(wasm);
    let script = r#"
const fs = require('fs');
const { WASI } = require('node:wasi');
const bytes = fs.readFileSync(process.argv[1]);
if (!WebAssembly.validate(bytes)) { console.error('INVALID'); process.exit(125); }
const wasi = new WASI({ version: 'preview1', args: [], env: {}, returnOnExit: true });
const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes), {
  wasi_snapshot_preview1: wasi.wasiImport
});
process.exitCode = wasi.start(instance);
"#;
    let output = Command::new("node")
        .arg("--no-warnings")
        .arg("-e")
        .arg(script)
        .arg(&path)
        .output()
        .expect("node must run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("INVALID"),
        "node rejected the emitted WASI module as invalid WebAssembly"
    );
    assert!(
        output.status.code().is_some(),
        "node was terminated by a signal: {stderr}"
    );
    assert!(stderr.is_empty(), "node reported an error: {stderr}");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        output.status.code().unwrap_or(0),
    )
}

/// Runs a WASI preview-1 module against a small JS mock host so tests can
/// force short writes and a failing `fd_write` errno deterministically.
fn run_wasip1_mock(wasm: &[u8], partial: bool, fail_writes: bool) -> (String, i32) {
    let path = write_temp_wasm(wasm);
    let script = r#"
const fs = require('fs');
const bytes = fs.readFileSync(process.argv[1]);
if (!WebAssembly.validate(bytes)) { console.error('INVALID'); process.exit(125); }
class Exit extends Error { constructor(code) { super('exit'); this.code = code; } }
let output = '';
let code = 0;
const state = { memory: null };
const decoder = new TextDecoder();
const imports = {
  wasi_snapshot_preview1: {
    fd_write(fd, iovs, iovsLen, nwrittenPtr) {
      if (__FAIL_WRITES__) return 5;
      const view = new DataView(state.memory.buffer);
      let total = 0;
      for (let i = 0; i < iovsLen; i += 1) {
        const ptr = view.getUint32(iovs + i * 8, true);
        const len = view.getUint32(iovs + i * 8 + 4, true);
        const cap = __PARTIAL__ ? Math.min(len, 2) : len;
        if (cap > 0) {
          output += decoder.decode(new Uint8Array(state.memory.buffer, ptr, cap));
        }
        total += cap;
        if (cap < len) break;
      }
      view.setUint32(nwrittenPtr, total, true);
      return 0;
    },
    proc_exit(c) { throw new Exit(c); }
  }
};
const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes), imports);
state.memory = instance.exports.memory;
try {
  instance.exports._start();
} catch (e) {
  if (e instanceof Exit) code = e.code;
  else throw e;
}
process.stdout.write(output);
process.exitCode = code;
"#
    .replace("__PARTIAL__", if partial { "true" } else { "false" })
    .replace(
        "__FAIL_WRITES__",
        if fail_writes { "true" } else { "false" },
    );
    let output = Command::new("node")
        .arg("--no-warnings")
        .arg("-e")
        .arg(script)
        .arg(&path)
        .output()
        .expect("node must run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("INVALID"),
        "node rejected the emitted WASI module as invalid WebAssembly"
    );
    assert!(
        output.status.code().is_some(),
        "node was terminated by a signal: {stderr}"
    );
    assert!(stderr.is_empty(), "node reported an error: {stderr}");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        output.status.code().unwrap_or(0),
    )
}

#[test]
fn edge_wasm_emitter_header_sections_imports_and_determinism() {
    for target in [WasmTarget::UnknownUnknown, WasmTarget::Wasip1] {
        let wasm = emit_wasm("say \"Hello\"\n", target);
        let sections = parse_sections(&wasm);
        let ids: Vec<u8> = sections.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, vec![1, 2, 3, 5, 6, 7, 10, 11], "{target:?} sections");
        assert!(
            sections.iter().all(|(_, body)| !body.is_empty()),
            "every section must have a payload"
        );

        let again = emit_wasm("say \"Hello\"\n", target);
        assert_eq!(wasm, again, "repeated builds must be byte-identical");
        assert_eq!(
            wasm,
            emit(&compile_source("say \"Hello\"\n").unwrap(), target).unwrap(),
            "a fresh compilation of the same source must emit identical bytes"
        );

        let text = String::from_utf8_lossy(&wasm);
        assert!(text.contains("memory"), "memory export missing");
        assert!(text.contains("main"), "main export missing");
        assert!(text.contains("_start"), "_start export missing");
        match target {
            WasmTarget::UnknownUnknown => {
                assert!(text.contains("env"), "env import module missing");
                assert!(text.contains("print"), "env.print import missing");
                assert!(text.contains("exit"), "env.exit import missing");
            }
            WasmTarget::Wasip1 => {
                assert!(
                    text.contains("wasi_snapshot_preview1"),
                    "WASI import module missing"
                );
                assert!(text.contains("fd_write"), "fd_write import missing");
                assert!(text.contains("proc_exit"), "proc_exit import missing");
            }
        }
        assert_eq!(
            WasmTarget::from_triple(target.triple()),
            Some(target),
            "triple must round-trip"
        );
    }
}

#[test]
fn edge_wasm_emitter_rejects_unsupported_features_with_named_diagnostics() {
    let list = compile_source("set xs to [1, 2]\nsay xs\n").expect("source compiles");
    let error = emit(&list, WasmTarget::UnknownUnknown)
        .expect_err("list construction is outside the scalar WebAssembly subset");
    assert!(
        error.message().contains("BUILD_LIST") && error.message().contains("list construction"),
        "diagnostic must name the opcode and feature: {error}"
    );

    let builtin = compile_source("say uppercase(\"hello\")\n").expect("source compiles");
    let error = emit(&builtin, WasmTarget::Wasip1)
        .expect_err("standard-library builtins need the dynamic runtime");
    assert!(
        error.message().contains("CALL") && error.message().contains("uppercase"),
        "diagnostic must name the CALL and callee: {error}"
    );

    let malformed = Chunk {
        constants: Vec::new(),
        main: Block {
            name: "not_main".to_string(),
            kind: BlockKind::Function,
            arity: 0,
            params: Vec::new(),
            code: Vec::new(),
            blocks: Vec::new(),
        },
    };
    let error = emit(&malformed, WasmTarget::UnknownUnknown)
        .expect_err("a chunk whose top block is not main must be refused");
    assert!(
        error.message().contains("main"),
        "diagnostic must explain the top-block requirement: {error}"
    );

    for (opcode, name, feature) in [
        (Opcode::Index, "INDEX", "lists and indexing"),
        (Opcode::BuildRecord, "BUILD_RECORD", "record construction"),
    ] {
        let chunk = Chunk {
            constants: Vec::new(),
            main: Block {
                name: "main".to_string(),
                kind: BlockKind::Main,
                arity: 0,
                params: Vec::new(),
                code: vec![Instruction {
                    opcode,
                    arg: 0,
                    aux: 0,
                    line: 1,
                    column: 1,
                }],
                blocks: Vec::new(),
            },
        };
        let error = emit(&chunk, WasmTarget::UnknownUnknown)
            .expect_err("dynamic container opcodes must be refused");
        assert!(
            error.message().contains(name) && error.message().contains(feature),
            "diagnostic must name {name} and '{feature}': {error}"
        );
    }
}

#[test]
fn edge_wasm_emitter_rejects_first_class_function_values_with_named_diagnostics() {
    let literal_source = "set f to to (x)\n    give back x + 1\nend\nf(2)\n";
    assert_eq!(
        redblue::run_source_value(literal_source)
            .expect("a function literal forms a callable value on the interpreter"),
        redblue::Value::Number(3.0),
        "the interpreter must keep supporting first-class function values"
    );
    let literal = compile_source(literal_source).expect("function literal compiles to bytecode");
    let error = emit(&literal, WasmTarget::UnknownUnknown)
        .expect_err("a function literal must not silently become nothing on wasm");
    assert!(
        error.message().contains("DEF_FUNCTION")
            && error.message().contains("first-class function"),
        "diagnostic must name DEF_FUNCTION and first-class function values: {error}"
    );

    let read_named = "to f()\n    give back 1\nend\nsay f\n";
    let named = compile_source(read_named).expect("named function declaration compiles");
    let error = emit(&named, WasmTarget::UnknownUnknown)
        .expect_err("reading a declared function as a value must be refused");
    assert!(
        error.message().contains("LOAD")
            && error.message().contains("f")
            && error.message().contains("first-class function"),
        "diagnostic must name LOAD, the function, and first-class function values: {error}"
    );
}

#[test]
fn edge_wasm_emitter_call_depth_boundary_matches_other_engines() {
    require_node();
    let program = |depth: usize| {
        format!(
            "set reached to 0\n\
             to countdown(n)\n\
                 if n is 0 then\n\
                     set reached to 0\n\
                 else\n\
                     set reached to countdown(n - 1)\n\
                 end\n\
                 give back reached\n\
             end\n\
             countdown({depth})\n"
        )
    };
    for (depth, legal) in [(MAX_CALL_DEPTH - 1, true), (MAX_CALL_DEPTH, false)] {
        let source = program(depth);
        let tokens = redblue::lexer::Lexer::tokenize(&source).expect("source must lex");
        let ast = redblue::parser::parse(tokens).expect("source must parse");
        let (_vm, tree_result) = run_isolated_with_depth(&ast, MAX_CALL_DEPTH);

        let chunk = compile_source(&source).expect("source must compile to bytecode");
        let mut vm = BytecodeVm::with_max_call_depth(MAX_CALL_DEPTH);
        vm.set_echo(false);
        let bytecode_result = vm.run(&chunk);

        let wasm = emit(&chunk, WasmTarget::UnknownUnknown).expect("module must emit");
        parse_sections(&wasm);
        let (out, code) = run_unknown(&wasm);

        if legal {
            assert_eq!(
                tree_result.expect("the interpreter must admit MAX_CALL_DEPTH frames"),
                redblue::Value::Number(0.0),
                "tree-walking result at {depth}"
            );
            assert_eq!(
                bytecode_result.expect("the bytecode VM must admit MAX_CALL_DEPTH frames"),
                redblue::Value::Number(0.0),
                "bytecode result at {depth}"
            );
            assert_eq!(
                (out.as_str(), code),
                ("", 0),
                "wasm must admit exactly MAX_CALL_DEPTH active function frames"
            );
        } else {
            assert!(
                matches!(
                    tree_result.expect_err("one frame past the limit must fail"),
                    redblue::Error::Limit(..)
                ),
                "tree-walking engine must reject MAX_CALL_DEPTH + 1 frames"
            );
            assert!(
                matches!(
                    bytecode_result.expect_err("one frame past the limit must fail"),
                    redblue::Error::Limit(..)
                ),
                "bytecode VM must reject MAX_CALL_DEPTH + 1 frames"
            );
            assert_eq!(
                (out.as_str(), code),
                ("", 1),
                "wasm must reject MAX_CALL_DEPTH + 1 active function frames"
            );
        }
    }
}

#[test]
fn edge_wasm_emitter_exports_redblue_functions_with_boxed_results() {
    let source = "to answer()\n    give back 7\nend\nsay answer()\n";
    let wasm = emit_wasm(source, WasmTarget::UnknownUnknown);
    let again = emit_wasm(source, WasmTarget::UnknownUnknown);
    assert_eq!(
        wasm, again,
        "function-bearing modules must be deterministic"
    );
    let sections = parse_sections(&wasm);
    let exports = sections
        .iter()
        .find(|(id, _)| *id == 7)
        .map(|(_, body)| *body)
        .expect("module must carry an export section");
    assert!(
        String::from_utf8_lossy(exports).contains("answer"),
        "Redblue function must be exported by name"
    );

    require_node();
    let path = write_temp_wasm(&wasm);
    let script = r#"
const fs = require('fs');
const bytes = fs.readFileSync(process.argv[1]);
if (!WebAssembly.validate(bytes)) { console.error('INVALID'); process.exit(125); }
const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes), {
  env: { print() {}, exit(code) { throw new Error('exit ' + code); } }
});
const ptr = instance.exports.answer();
const view = new DataView(instance.exports.memory.buffer);
if (view.getUint32(ptr, true) !== 1) process.exit(2);
process.stdout.write(String(view.getFloat64(ptr + 8, true)));
"#;
    let output = Command::new("node")
        .arg("--no-warnings")
        .arg("-e")
        .arg(script)
        .arg(&path)
        .output()
        .expect("node must run");
    assert!(
        output.status.success(),
        "exported function call failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "7");
}

#[test]
fn edge_wasm_emitter_empty_program_and_unicode_strings_execute() {
    let empty = emit_wasm("", WasmTarget::UnknownUnknown);
    parse_sections(&empty);
    let unicode = emit_wasm("say \"héllo 😀 你好\"\n", WasmTarget::Wasip1);
    parse_sections(&unicode);

    require_node();
    let (out, code) = run_unknown(&empty);
    assert_eq!(
        (out.as_str(), code),
        ("", 0),
        "empty program must print nothing"
    );
    let (out, code) = run_wasip1(&unicode);
    assert_eq!(
        (out.as_str(), code),
        ("héllo 😀 你好\n", 0),
        "UTF-8 text must survive the data segment and fd_write"
    );
}

#[test]
fn edge_wasm_emitter_arithmetic_recursion_loops_and_exit_code_execute() {
    let programs: [(&str, &str); 13] = [
        ("say 1 + 2 * 3\n", "7\n"),
        ("say 10 - 4\nsay 8 / 2\nsay 7 mod 3\nsay -5\n", "6\n4\n1\n-5\n"),
        ("say 3 < 5\nsay 5 == 5\nsay no or yes\n", "yes\nyes\nyes\n"),
        ("say \"a\" + \"b\"\n", "ab\n"),
        ("print \"a\"\nprint \"b\"\n", "ab"),
        ("say not yes\nsay nothing\nsay 1.5\nsay -0.25\n", "no\nnothing\n1.5\n-0.25\n"),
        (
            "set name to \"World\"\nsay \"Hello, {name}!\"\n",
            "Hello, World!\n",
        ),
        (
            "set x to 0\nwhile x < 3\n    say x\n    set x to x + 1\nend\n",
            "0\n1\n2\n",
        ),
        (
            "set n to 0\nrepeat\n    set n to n + 1\nuntil n == 3\nsay n\n",
            "3\n",
        ),
        (
            "set total to 0\nfor each i from 1 to 5\n    set total to total + i\nend\nsay total\n",
            "15\n",
        ),
        (
            "set total to 0\nfor each i from 5 to 1 by -1\n    set total to total + i\nend\nsay total\n",
            "15\n",
        ),
        (
            "set n to 0\nwhile n < 5\n    set n to n + 1\n    if n == 2 then\n        skip\n    end\n    if n == 4 then\n        break\n    end\n    say n\nend\n",
            "1\n3\n",
        ),
        (
            "set total to 0\nfor each i from 1 to 2\n    for each j from 1 to 3\n        if j == 2 then\n            skip\n        end\n        if j == 3 then\n            break\n        end\n        set total to total + i * j\n    end\nend\nsay total\n",
            "3\n",
        ),
    ];

    let fib = "to fib(n)\n    if n <= 1 then\n        give back n\n    end\n    give back fib(n - 1) + fib(n - 2)\nend\nsay fib(10)\n";
    let repeat = "set total to 0\nrepeat 4 times\n    set total to total + 2\nend\nsay total\n";
    let exit = "say \"bye\"\nsys.exit(7)\n";
    let type_error = "say 1 + \"x\"\n";
    let divide_by_zero = "say 1 / 0\n";
    let recursion_limit = "to down(n)\n    give back down(n + 1)\nend\nsay down(0)\n";
    let iteration_limit = "set x to 0\nrepeat 1000001 times\n    set x to x + 1\nend\nsay x\n";
    let over_output_limit = format!(
        "say \"{}\"\n",
        "x".repeat(redblue::wasm::MAX_OUTPUT_BYTES + 1)
    );

    let mut modules = Vec::new();
    for (source, expected) in programs {
        let wasm = emit_wasm(source, WasmTarget::UnknownUnknown);
        parse_sections(&wasm);
        modules.push((source, expected, wasm));
    }
    let fib_wasm = emit_wasm(fib, WasmTarget::UnknownUnknown);
    let repeat_wasm = emit_wasm(repeat, WasmTarget::UnknownUnknown);
    let exit_wasm = emit_wasm(exit, WasmTarget::UnknownUnknown);
    let type_error_wasm = emit_wasm(type_error, WasmTarget::UnknownUnknown);
    let divide_by_zero_wasm = emit_wasm(divide_by_zero, WasmTarget::UnknownUnknown);
    let recursion_limit_wasm = emit_wasm(recursion_limit, WasmTarget::UnknownUnknown);
    let iteration_limit_wasm = emit_wasm(iteration_limit, WasmTarget::UnknownUnknown);
    let over_output_limit_wasm = emit_wasm(&over_output_limit, WasmTarget::UnknownUnknown);
    for wasm in [
        &fib_wasm,
        &repeat_wasm,
        &exit_wasm,
        &type_error_wasm,
        &divide_by_zero_wasm,
        &recursion_limit_wasm,
        &iteration_limit_wasm,
        &over_output_limit_wasm,
    ] {
        parse_sections(wasm);
    }

    require_node();
    for (source, expected, wasm) in modules {
        let (out, code) = run_unknown(&wasm);
        assert_eq!((out.as_str(), code), (expected, 0), "source: {source}");
    }
    let (out, code) = run_unknown(&fib_wasm);
    assert_eq!((out.as_str(), code), ("55\n", 0), "recursive fib(10)");
    let (out, code) = run_unknown(&repeat_wasm);
    assert_eq!((out.as_str(), code), ("8\n", 0), "repeat loop");
    let (out, code) = run_unknown(&exit_wasm);
    assert_eq!(
        (out.as_str(), code),
        ("bye\n", 7),
        "say output must flush before sys.exit code"
    );
    let (out, code) = run_unknown(&type_error_wasm);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "a scalar type mismatch must fail through the host exit import"
    );
    let (out, code) = run_unknown(&divide_by_zero_wasm);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "division by zero must fail through the host exit import"
    );
    let (out, code) = run_unknown(&recursion_limit_wasm);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "unbounded recursion must stop cleanly at the call-depth guard"
    );
    let (out, code) = run_unknown(&iteration_limit_wasm);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "a loop past the iteration guard must fail before printing"
    );
    let (out, code) = run_unknown(&over_output_limit_wasm);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "output past the shared byte budget must be refused before printing"
    );

    let wasi_exit = emit_wasm(exit, WasmTarget::Wasip1);
    let (out, code) = run_wasip1(&wasi_exit);
    assert_eq!(
        (out.as_str(), code),
        ("bye\n", 7),
        "wasip1 proc_exit must carry the exit code"
    );
}

#[test]
fn edge_wasm_emitter_iteration_guard_allows_exactly_the_cap() {
    require_node();
    let at_cap = "set x to 0\nrepeat 1000000 times\n    set x to x + 1\nend\nsay x\n";
    let wasm = emit_wasm(at_cap, WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, code) = run_unknown(&wasm);
    assert_eq!(
        (out.as_str(), code),
        ("1000000\n", 0),
        "exactly MAX_ITERATIONS turns must be permitted"
    );
    let over_cap = "set x to 0\nrepeat 1000001 times\n    set x to x + 1\nend\nsay x\n";
    let wasm = emit_wasm(over_cap, WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, code) = run_unknown(&wasm);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "one turn past MAX_ITERATIONS must fail before printing"
    );
}

#[test]
fn edge_wasm_emitter_heap_exhaustion_fails_cleanly() {
    require_node();
    // Doubling a text buffer reaches the heap ceiling quickly without
    // exhausting the iteration budget. The bump allocator must route the
    // refusal through the host exit import (exit code 1, no trap).
    let source = "set s to \"x\"\nrepeat 30 times\n    set s to s + s\nend\nsay s\n";
    let wasm = emit_wasm(source, WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, code) = run_unknown(&wasm);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "heap exhaustion above MAX_HEAP_BYTES must fail cleanly through env.exit"
    );
}

#[test]
fn edge_wasm_emitter_number_formatting_boundaries_and_large_magnitude_refusal() {
    require_node();
    let cases = [
        ("say 0.1\n", "0.1\n"),
        ("say 0.29\n", "0.29\n"),
        ("say -0.0\n", "0\n"),
        ("say 9007199254740993\n", "9007199254740992\n"),
        ("say 1 / 3\n", "0.3333333333333333\n"),
        ("say 1 / 7\n", "0.14285714285714285\n"),
        ("say 1 / 9\n", "0.1111111111111111\n"),
        ("say 2 / 3\n", "0.6666666666666666\n"),
        ("say 1 / 17\n", "0.058823529411764705\n"),
        ("say 1 / 19\n", "0.05263157894736842\n"),
        ("say 123.456\n", "123.456\n"),
        ("say 3.141592653589793\n", "3.141592653589793\n"),
        ("say 1 / 10000000\n", "0.0000001\n"),
        ("say -1 / 7\n", "-0.14285714285714285\n"),
        ("say 4503599627370495.5\n", "4503599627370495.5\n"),
        ("say 1000000000000000.5\n", "1000000000000000.5\n"),
        ("say 1000000000000000000\n", "1000000000000000000\n"),
        ("say 1 / 23\n", "0.043478260869565216\n"),
        ("say 22 / 7\n", "3.142857142857143\n"),
        ("say 0.1 + 0.2\n", "0.30000000000000004\n"),
        ("say 0.9999999999999999\n", "0.9999999999999999\n"),
        ("say 1 / 1099511627776\n", "0.0000000000009094947017729282\n"),
        ("say 1e-100\n", "0.0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001\n"),
        ("say 5e-324\n", "0.000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000005\n"),
    ];
    for (source, expected) in cases {
        let wasm = emit_wasm(source, WasmTarget::UnknownUnknown);
        parse_sections(&wasm);
        let (out, code) = run_unknown(&wasm);
        assert_eq!((out.as_str(), code), (expected, 0), "source: {source}");
    }

    let huge = emit_wasm("say 100000000000000000000\n", WasmTarget::UnknownUnknown);
    parse_sections(&huge);
    let (out, code) = run_unknown(&huge);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "a magnitude at or above 2^63 must fail cleanly instead of printing a placeholder digit"
    );
}

#[test]
fn edge_wasm_emitter_repeat_and_range_failures_match_scalar_semantics() {
    require_node();
    let non_number_repeat = emit_wasm(
        "repeat \"five\" times\n    say \"never\"\nend\n",
        WasmTarget::UnknownUnknown,
    );
    parse_sections(&non_number_repeat);
    let (out, code) = run_unknown(&non_number_repeat);
    assert_eq!(
        (out.as_str(), code),
        ("", 0),
        "a non-number repeat count runs zero turns on both engines"
    );

    for source in [
        "set n to 0\nfor each i from 1 to 5 by 0\n    set n to n + 1\nend\nsay n\n",
        "for each i from \"a\" to 5\n    say i\nend\n",
        "for each i from 1 to 5 by \"x\"\n    say i\nend\n",
    ] {
        let wasm = emit_wasm(source, WasmTarget::UnknownUnknown);
        parse_sections(&wasm);
        let (out, code) = run_unknown(&wasm);
        assert_eq!(
            (out.as_str(), code),
            ("", 1),
            "range failure/guard must exit non-zero: {source}"
        );
    }
}

#[test]
fn edge_wasm_emitter_wasi_write_loop_and_error_checks() {
    require_node();
    let wasi = emit_wasm("say \"abcdefghij\"\n", WasmTarget::Wasip1);
    parse_sections(&wasi);
    let (out, code) = run_wasip1_mock(&wasi, true, false);
    assert_eq!(
        (out.as_str(), code),
        ("abcdefghij\n", 0),
        "short fd_write results must be retried until every byte is written"
    );
    let (out, code) = run_wasip1_mock(&wasi, false, true);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "a non-zero fd_write errno must fail through proc_exit"
    );

    let unknown = emit_wasm("say \"x\"\n", WasmTarget::UnknownUnknown);
    let (_, code) = run_unknown_print_status(&unknown, 7);
    assert_eq!(
        code, 1,
        "a non-zero env.print status must fail through env.exit"
    );
}

#[test]
fn edge_rb_build_wasm_targets_emit_modules_and_keep_aliases_refused() {
    let dir = PathBuf::from("target/tmp/wasm_emitter_test/build");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch build dir must be writable");
    let source = dir.join("hello.rbl");
    fs::write(&source, "say \"from build\"\n").expect("source must be writable");

    for target in ["wasm32-unknown-unknown", "wasm32-wasip1"] {
        let out = dir.join(format!("{target}.wasm"));
        let built = Command::new(env!("CARGO_BIN_EXE_rb"))
            .arg("build")
            .arg("--target")
            .arg(target)
            .arg(&source)
            .arg("-o")
            .arg(&out)
            .output()
            .expect("rb must be runnable");
        assert!(
            built.status.success(),
            "rb build --target {target} failed: {}",
            String::from_utf8_lossy(&built.stderr)
        );
        let stdout = String::from_utf8_lossy(&built.stdout);
        assert!(stdout.contains(&format!("Target: {target}")), "{stdout}");
        assert!(stdout.contains("Format: webassembly-module"), "{stdout}");
        let wasm = fs::read(&out).expect("wasm artifact must exist");
        parse_sections(&wasm);
        let expected = emit(
            &compile_source("say \"from build\"\n").unwrap(),
            WasmTarget::from_triple(target).unwrap(),
        )
        .unwrap();
        assert_eq!(wasm, expected, "CLI artifact must match the emitter bytes");
    }

    for alias in ["wasm32", "wasm32-wasi", "wasm32-wasip2"] {
        let out = dir.join(format!("{alias}.wasm"));
        let built = Command::new(env!("CARGO_BIN_EXE_rb"))
            .arg("build")
            .arg("--target")
            .arg(alias)
            .arg(&source)
            .arg("-o")
            .arg(&out)
            .output()
            .expect("rb must be runnable");
        assert!(
            !built.status.success(),
            "alias {alias} must still be refused in favour of a canonical wasm target"
        );
        let stderr = String::from_utf8_lossy(&built.stderr);
        assert!(stderr.contains("WebAssembly"), "{alias}: {stderr}");
        assert!(
            !out.exists(),
            "refused alias {alias} must not write an artifact"
        );
    }
}
