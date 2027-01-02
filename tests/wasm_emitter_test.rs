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
use redblue::bytecode::{compile_source, Block, BlockKind, Chunk, Constant, Instruction, Opcode};
use redblue::{run_isolated_with_depth, MAX_CALL_DEPTH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn emit_wasm(source: &str, target: WasmTarget) -> Vec<u8> {
    let chunk = compile_source(source).expect("source must compile to bytecode");
    emit(&chunk, target).expect("module must emit")
}

fn bytecode_say_output(source: &str) -> String {
    let chunk = compile_source(source).expect("source must compile to bytecode");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk).expect("bytecode VM must run the program");
    let lines = vm.take_output();
    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    }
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

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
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

fn export_names(wasm: &[u8]) -> Vec<String> {
    let sections = parse_sections(wasm);
    let exports = sections
        .iter()
        .find(|(id, _)| *id == 7)
        .map(|(_, body)| *body)
        .expect("module must carry an export section");
    let mut cursor = 0usize;
    let count = read_uleb(exports, &mut cursor) as usize;
    let mut names = Vec::with_capacity(count);
    for _ in 0..count {
        let length = read_uleb(exports, &mut cursor) as usize;
        let end = cursor
            .checked_add(length)
            .expect("export name length overflows");
        let bytes = exports
            .get(cursor..end)
            .expect("export name must not be truncated");
        names.push(
            std::str::from_utf8(bytes)
                .expect("export name must be valid UTF-8")
                .to_string(),
        );
        cursor = end;
        let kind = *exports
            .get(cursor)
            .expect("export kind byte must be present");
        cursor += 1;
        assert!(kind <= 0x04, "export kind {kind:#x} is not valid");
        let _index = read_uleb(exports, &mut cursor);
    }
    assert_eq!(
        cursor,
        exports.len(),
        "export section must end exactly after its last entry"
    );
    names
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

fn run_unknown_capture(wasm: &[u8], print_status: i32) -> (String, String, i32) {
    let path = write_temp_wasm(wasm);
    let script = r#"
const fs = require('fs');
const bytes = fs.readFileSync(process.argv[1]);
if (!WebAssembly.validate(bytes)) { console.error('INVALID'); process.exit(125); }
class Exit extends Error { constructor(code) { super('exit'); this.code = code; } }
let output = '';
let errorOutput = '';
let code = 0;
let instance;
instance = new WebAssembly.Instance(new WebAssembly.Module(bytes), {
  env: {
    print(ptr, len) {
      if (__PRINT_STATUS__ === 0) {
        const mem = new Uint8Array(instance.exports.memory.buffer);
        output += new TextDecoder().decode(mem.slice(ptr, ptr + len));
      }
      return __PRINT_STATUS__;
    },
    error(ptr, len) {
      const mem = new Uint8Array(instance.exports.memory.buffer);
      errorOutput += new TextDecoder().decode(mem.slice(ptr, ptr + len));
      return 0;
    },
    exit(c) { throw new Exit(c); }
  }
});
try {
  instance.exports.main();
} catch (e) {
  if (e instanceof Exit) code = e.code;
  else { console.error('MODULE_TRAP:' + e); process.exit(126); }
}
process.stdout.write(output);
process.stderr.write(errorOutput);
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
        !stderr.contains("MODULE_TRAP"),
        "node reported a trap instead of a host failure: {stderr}"
    );
    assert!(
        output.status.code().is_some(),
        "node was terminated by a signal: {stderr}"
    );
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr.into_owned(),
        output.status.code().unwrap_or(0),
    )
}

fn run_unknown(wasm: &[u8]) -> (String, i32) {
    let (out, err, code) = run_unknown_capture(wasm, 0);
    assert!(err.is_empty(), "unexpected module stderr: {err}");
    (out, code)
}

fn run_wasip1_capture(wasm: &[u8]) -> (String, String, i32) {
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
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr.into_owned(),
        output.status.code().unwrap_or(0),
    )
}

fn run_wasip1(wasm: &[u8]) -> (String, i32) {
    let (out, err, code) = run_wasip1_capture(wasm);
    assert!(err.is_empty(), "unexpected module stderr: {err}");
    (out, code)
}

/// Runs a WASI preview-1 module against a small JS mock host so tests can
/// force short writes and a failing `fd_write` errno deterministically.
fn run_wasip1_mock(wasm: &[u8], partial: bool, fail_writes: bool) -> (String, String, i32) {
    let path = write_temp_wasm(wasm);
    let script = r#"
const fs = require('fs');
const bytes = fs.readFileSync(process.argv[1]);
if (!WebAssembly.validate(bytes)) { console.error('INVALID'); process.exit(125); }
class Exit extends Error { constructor(code) { super('exit'); this.code = code; } }
let output = '';
let errorOutput = '';
let code = 0;
const state = { memory: null };
const decoder = new TextDecoder();
const imports = {
  wasi_snapshot_preview1: {
    fd_write(fd, iovs, iovsLen, nwrittenPtr) {
      if (__FAIL_WRITES__ && fd === 1) return 5;
      const view = new DataView(state.memory.buffer);
      let total = 0;
      for (let i = 0; i < iovsLen; i += 1) {
        const ptr = view.getUint32(iovs + i * 8, true);
        const len = view.getUint32(iovs + i * 8 + 4, true);
        const cap = (__PARTIAL__ && (fd === 1 || fd === 2)) ? Math.min(len, 2) : len;
        if (cap > 0) {
          const text = decoder.decode(new Uint8Array(state.memory.buffer, ptr, cap));
          if (fd === 1) output += text;
          else if (fd === 2) errorOutput += text;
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
process.stderr.write(errorOutput);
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
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr.into_owned(),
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
                assert!(text.contains("error"), "env.error import missing");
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
        let (out, err, code) = run_unknown_capture(&wasm, 0);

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
            assert!(err.is_empty(), "successful run wrote stderr: {err}");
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
            assert!(
                err.contains("call depth exceeded"),
                "call-depth failure must report a diagnostic on stderr: {err:?}"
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
  env: { print() {}, error() {}, exit(code) { throw new Error('exit ' + code); } }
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
fn edge_wasm_emitter_user_functions_named_like_wasm_exports_build_and_run() {
    let source = "to main()\n    give back 1\nend\n\
                  to memory()\n    give back 2\nend\n\
                  to _start()\n    give back 3\nend\n\
                  say main() + memory() + _start()\n";
    let chunk = compile_source(source).expect("reserved-name functions must compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk)
        .expect("bytecode VM must run functions named main/memory/_start");
    assert_eq!(vm.take_output(), vec!["6".to_string()]);

    for target in [WasmTarget::UnknownUnknown, WasmTarget::Wasip1] {
        let wasm = emit(&chunk, target)
            .expect("valid Redblue functions named main/memory/_start must build for wasm");
        let mut names = export_names(&wasm);
        names.sort();
        assert_eq!(
            names,
            vec![
                "_start",
                "main",
                "memory",
                "rb__start",
                "rb_main",
                "rb_memory"
            ],
            "{target:?} must export the exact mangled name set"
        );
        require_node();
        let (out, code) = match target {
            WasmTarget::UnknownUnknown => run_unknown(&wasm),
            WasmTarget::Wasip1 => run_wasip1(&wasm),
        };
        assert_eq!(
            (out.as_str(), code),
            ("6\n", 0),
            "{target:?} reserved-name program output mismatch"
        );
    }

    let dir = PathBuf::from("target/tmp/wasm_emitter_test");
    fs::create_dir_all(&dir).expect("scratch dir must be writable");
    let serial = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let source_path = dir.join(format!("reserved-{}-{serial}.rbl", std::process::id()));
    fs::write(&source_path, source).expect("scratch source must be writable");
    let out_path = dir.join(format!("reserved-{}-{serial}.wasm", std::process::id()));
    let built = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("build")
        .arg("--target")
        .arg("wasm32-wasip1")
        .arg(&source_path)
        .arg("-o")
        .arg(&out_path)
        .output()
        .expect("rb must be runnable");
    assert!(
        built.status.success(),
        "rb build must accept functions named main/memory/_start: {}",
        String::from_utf8_lossy(&built.stderr)
    );
    let wasm = fs::read(&out_path).expect("wasm artifact must exist");
    parse_sections(&wasm);
}

#[test]
fn edge_wasm_emitter_mangled_export_names_avoid_plain_user_names() {
    let source = "to main()\n    give back 1\nend\n\
                  to rb_main()\n    give back 2\nend\n\
                  to memory()\n    give back 3\nend\n\
                  to rb_memory()\n    give back 4\nend\n\
                  say main() + rb_main() + memory() + rb_memory()\n";
    let chunk = compile_source(source).expect("source must compile to bytecode");
    for target in [WasmTarget::UnknownUnknown, WasmTarget::Wasip1] {
        let wasm = emit(&chunk, target)
            .expect("colliding mangled exports must pick fresh deterministic names");
        let mut names = export_names(&wasm);
        names.sort();
        assert_eq!(
            names,
            vec![
                "_start",
                "main",
                "memory",
                "rb_main",
                "rb_main_",
                "rb_memory",
                "rb_memory_"
            ],
            "{target:?} must export the exact deterministic mangled name set"
        );
        require_node();
        let (out, code) = match target {
            WasmTarget::UnknownUnknown => run_unknown(&wasm),
            WasmTarget::Wasip1 => run_wasip1(&wasm),
        };
        assert_eq!((out.as_str(), code), ("10\n", 0));
    }
}

#[test]
fn edge_wasm_emitter_reserved_name_functions_still_refuse_unsupported_features() {
    let source = "to main()\n    give back [1, 2]\nend\nsay main()\n";
    let chunk = compile_source(source).expect("source must compile to bytecode");
    let error = emit(&chunk, WasmTarget::UnknownUnknown)
        .expect_err("dynamic features inside a function named main must still be refused");
    assert!(
        error.message().contains("BUILD_LIST") && error.message().contains("list construction"),
        "diagnostic must name the opcode and feature: {error}"
    );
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
    let (out, err, code) = run_unknown_capture(&type_error_wasm, 0);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "a scalar type mismatch must fail through the host exit import"
    );
    assert!(
        err.contains("type mismatch"),
        "type mismatch must report a diagnostic on stderr: {err:?}"
    );
    let (out, err, code) = run_unknown_capture(&divide_by_zero_wasm, 0);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "division by zero must fail through the host exit import"
    );
    assert!(
        err.contains("division by zero"),
        "division by zero must report a diagnostic on stderr: {err:?}"
    );
    let (out, err, code) = run_unknown_capture(&recursion_limit_wasm, 0);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "unbounded recursion must stop cleanly at the call-depth guard"
    );
    assert!(
        err.contains("call depth exceeded"),
        "call-depth failure must report a diagnostic on stderr: {err:?}"
    );
    let (out, err, code) = run_unknown_capture(&iteration_limit_wasm, 0);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "a loop past the iteration guard must fail before printing"
    );
    assert!(
        err.contains("iteration guard exceeded"),
        "iteration guard failure must report a diagnostic on stderr: {err:?}"
    );
    let (out, err, code) = run_unknown_capture(&over_output_limit_wasm, 0);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "output past the shared byte budget must be refused before printing"
    );
    assert!(
        err.contains("output limit exceeded"),
        "output limit failure must report a diagnostic on stderr: {err:?}"
    );

    let wasi_exit = emit_wasm(exit, WasmTarget::Wasip1);
    let (out, code) = run_wasip1(&wasi_exit);
    assert_eq!(
        (out.as_str(), code),
        ("bye\n", 7),
        "wasip1 proc_exit must carry the exit code"
    );
    let wasi_div_zero = emit_wasm(divide_by_zero, WasmTarget::Wasip1);
    let (out, err, code) = run_wasip1_capture(&wasi_div_zero);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "wasip1 division by zero must fail through proc_exit"
    );
    assert!(
        err.contains("division by zero"),
        "wasip1 failures must write their diagnostic to stderr (fd 2): {err:?}"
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
    let (out, err, code) = run_unknown_capture(&wasm, 0);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "one turn past MAX_ITERATIONS must fail before printing"
    );
    assert!(
        err.contains("iteration guard exceeded"),
        "iteration guard must report a diagnostic on stderr: {err:?}"
    );
}

#[test]
fn edge_wasm_emitter_function_locals_are_per_frame() {
    require_node();
    // Parameters and `for each` loop binders are the language's per-frame
    // locals; every wasm function invocation gets its own wasm locals for
    // them, so a recursive call cannot clobber its caller's parameter or loop
    // variable, and a loop binder shadows a same-named parameter only for its
    // own turn (restoring the parameter afterwards).
    let source = "to depth_count(n)\n\
                      if n is greater than 0 then\n\
                          set unused to depth_count(n - 1)\n\
                      end\n\
                      give back n\n\
                  end\n\
                  to shadowed(start)\n\
                      set total to 0\n\
                      for each start from 1 to 3\n\
                          set total to total + start\n\
                      end\n\
                      give back total * 100 + start\n\
                  end\n\
                  to per_frame(limit)\n\
                      for each step from limit to limit\n\
                          if limit is greater than 0 then\n\
                              set unused to per_frame(limit - 1)\n\
                          end\n\
                          give back limit * 100 + step\n\
                      end\n\
                      give back 0\n\
                  end\n\
                  say depth_count(5)\n\
                  say shadowed(9)\n\
                  say per_frame(3)\n";
    let expected = bytecode_say_output(source);
    assert_eq!(expected, "5\n609\n303\n");
    let wasm = emit_wasm(source, WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, err, code) = run_unknown_capture(&wasm, 0);
    assert_eq!(
        (out.as_str(), code),
        (expected.as_str(), 0),
        "per-frame parameters and loop binders must match the bytecode VM"
    );
    assert!(err.is_empty(), "successful run wrote stderr: {err}");

    // A `set` in a function body that names neither a parameter nor a loop
    // binder writes the program-level binding in both VMs (see SPEC.md and
    // tests/closure_capture_test.rs), so recursion shares that global and both
    // engines see the innermost frame's value. Pin that parity as well rather
    // than accidentally diverging by giving the wasm module per-frame storage
    // the bytecode VM does not have.
    let program_global = "to depth_global(n)\n\
                              set start to n\n\
                              if n is greater than 0 then\n\
                                  set unused to depth_global(n - 1)\n\
                              end\n\
                              give back start\n\
                          end\n\
                          say depth_global(5)\n";
    let expected_global = bytecode_say_output(program_global);
    assert_eq!(expected_global, "0\n");
    let wasm = emit_wasm(program_global, WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, code) = run_unknown(&wasm);
    assert_eq!(
        (out.as_str(), code),
        (expected_global.as_str(), 0),
        "non-local function assignment must share the program global like the bytecode VM"
    );
}

#[test]
fn edge_wasm_emitter_while_loop_iteration_guard_matches_bytecode_vm() {
    require_node();
    let infinite = "set x to 0\nwhile 1 is 1\n    set x to x + 1\nend\n";
    let chunk = compile_source(infinite).expect("source must compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let error = vm
        .run(&chunk)
        .expect_err("the bytecode VM must stop an unbounded while at the iteration cap");
    let message = error.to_string();
    assert!(
        message.contains("1000000") && message.contains("'while'"),
        "bytecode VM must name the iteration cap in its while loop: {message}"
    );
    assert!(vm.take_output().is_empty());

    let wasm = emit_wasm(infinite, WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, err, code) = run_unknown_capture(&wasm, 0);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "an unbounded while must stop at the same iteration cap as the VM"
    );
    assert!(
        err.contains("iteration guard exceeded"),
        "while guard failure must report a diagnostic on stderr: {err:?}"
    );

    let at_cap = "set x to 0\nwhile x < 1000000\n    set x to x + 1\nend\nsay x\n";
    let wasm = emit_wasm(at_cap, WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, code) = run_unknown(&wasm);
    assert_eq!(
        (out.as_str(), code),
        ("1000000\n", 0),
        "a while loop of exactly MAX_ITERATIONS turns must be permitted"
    );

    let over_cap = "set x to 0\nwhile x < 1000001\n    set x to x + 1\nend\nsay x\n";
    let wasm = emit_wasm(over_cap, WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, err, code) = run_unknown_capture(&wasm, 0);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "one turn past MAX_ITERATIONS in a while must fail before printing"
    );
    assert!(
        err.contains("iteration guard exceeded"),
        "while guard failure must report a diagnostic on stderr: {err:?}"
    );

    // Leaving a while through `break` discards the VM loop entry; re-entering
    // the same statement must start its counter from zero again rather than
    // summing sibling entries past MAX_ITERATIONS.
    // Constant loop values keep every turn allocation-free, so this drives
    // 1.2M entries through the same inner `while` without touching the heap.
    let reentered = "repeat 400000 times\n\
                         repeat 3 times\n\
                             while yes\n\
                                 break\n\
                             end\n\
                         end\n\
                     end\n\
                     say \"ok\"\n";
    assert_eq!(bytecode_say_output(reentered), "ok\n");
    let wasm = emit_wasm(reentered, WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, err, code) = run_unknown_capture(&wasm, 0);
    assert_eq!(
        (out.as_str(), code, err.as_str()),
        ("ok\n", 0, ""),
        "each break-and-reenter of a while must reset its iteration counter"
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
    let (out, err, code) = run_unknown_capture(&wasm, 0);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "heap exhaustion above MAX_HEAP_BYTES must fail cleanly through env.exit"
    );
    assert!(
        err.contains("heap exhausted"),
        "heap exhaustion must report a diagnostic on stderr: {err:?}"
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
    let (out, err, code) = run_unknown_capture(&huge, 0);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "a magnitude at or above 2^63 must fail cleanly instead of printing a placeholder digit"
    );
    assert!(
        err.contains("number out of range"),
        "large-magnitude refusal must report a diagnostic on stderr: {err:?}"
    );
}

#[test]
fn edge_wasm_emitter_non_finite_text_parity() {
    require_node();
    for (value, expected) in [
        (f64::NAN, "not a number"),
        (f64::INFINITY, "infinity"),
        (f64::NEG_INFINITY, "negative infinity"),
    ] {
        assert_eq!(
            redblue::Value::Number(value).to_string(),
            expected,
            "reference Display for {value}"
        );
        let chunk = Chunk {
            constants: vec![Constant::Number(value)],
            main: Block {
                name: "main".to_string(),
                kind: BlockKind::Main,
                arity: 0,
                params: Vec::new(),
                code: vec![
                    Instruction {
                        opcode: Opcode::PushConst,
                        arg: 0,
                        aux: 0,
                        line: 1,
                        column: 1,
                    },
                    Instruction {
                        opcode: Opcode::Say,
                        arg: 0,
                        aux: 0,
                        line: 1,
                        column: 1,
                    },
                ],
                blocks: Vec::new(),
            },
        };
        let wasm = emit(&chunk, WasmTarget::UnknownUnknown).expect("raw non-finite constant emits");
        parse_sections(&wasm);
        let (out, err, code) = run_unknown_capture(&wasm, 0);
        assert_eq!(
            (out.as_str(), code),
            (format!("{expected}\n").as_str(), 0),
            "wasm text for {value} must match Value Display"
        );
        assert!(err.is_empty(), "successful run wrote stderr: {err}");
    }

    // A program computing an overflow is refused on both engines.
    let source = "say 1e308 * 10\n";
    let interpreter_error = redblue::run_source_value(source)
        .expect_err("the interpreter must refuse a non-finite computed number");
    let interpreter_message = interpreter_error.to_string();
    assert!(
        interpreter_message.contains("not a finite number"),
        "unexpected interpreter diagnostic: {interpreter_message}"
    );
    let wasm = emit_wasm(source, WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, err, code) = run_unknown_capture(&wasm, 0);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "the emitted module must refuse a non-finite computed number"
    );
    assert!(
        err.contains("not a finite number"),
        "wasm diagnostic must match the interpreter refusal: {err:?}"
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
        let (out, err, code) = run_unknown_capture(&wasm, 0);
        assert_eq!(
            (out.as_str(), code),
            ("", 1),
            "range failure/guard must exit non-zero: {source}"
        );
        assert!(
            !err.is_empty(),
            "range failure must report a diagnostic on stderr: {source}"
        );
    }
}

#[test]
fn edge_wasm_emitter_exit_code_refusals_match_interpreter() {
    require_node();
    let cases = [
        (
            "sys.exit(2.5)",
            "whole-number status",
            "sys.exit requires a whole number",
        ),
        (
            r#"sys.exit("x")"#,
            "whole-number status",
            "sys.exit requires a number",
        ),
        (
            "sys.exit(-2147483649)",
            "whole-number status",
            "sys.exit code out of range",
        ),
        (
            "sys.exit(4294967296)",
            "whole-number status",
            "sys.exit code out of range",
        ),
        (
            "sys.exit(1e300)",
            "whole-number status",
            "sys.exit code out of range",
        ),
    ];
    for (source, interpreter_fragment, wasm_fragment) in cases {
        let interpreter = redblue::run_source_value(source)
            .expect_err("the interpreter must refuse an invalid sys.exit status");
        let interpreter_message = interpreter.to_string();
        assert!(
            interpreter_message.contains(interpreter_fragment),
            "{source}: interpreter diagnostic must mention {interpreter_fragment:?}, got {interpreter_message}"
        );
        let wasm = emit_wasm(&format!("{source}\n"), WasmTarget::UnknownUnknown);
        parse_sections(&wasm);
        let (out, err, code) = run_unknown_capture(&wasm, 0);
        assert_eq!(
            (out.as_str(), code),
            ("", 1),
            "{source}: emitted module must refuse the status through env.exit"
        );
        assert!(
            err.contains(wasm_fragment),
            "{source}: wasm diagnostic must mention {wasm_fragment:?}, got {err:?}"
        );
    }

    // A non-finite status cannot be written in Redblue source, so mutate the
    // compiled number constant to exercise the finite branch of the helper.
    for non_finite in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut chunk = compile_source("sys.exit(0)\n").expect("source must compile");
        let mut mutated = false;
        for constant in &mut chunk.constants {
            if let Constant::Number(number) = constant {
                *number = non_finite;
                mutated = true;
            }
        }
        assert!(mutated, "sys.exit argument must be a number constant");
        let wasm = emit(&chunk, WasmTarget::UnknownUnknown).expect("module must emit");
        parse_sections(&wasm);
        let (out, err, code) = run_unknown_capture(&wasm, 0);
        assert_eq!(
            (out.as_str(), code),
            ("", 1),
            "{non_finite}: non-finite status must be refused through env.exit"
        );
        assert!(
            err.contains("sys.exit requires a finite number"),
            "{non_finite}: wasm diagnostic must name the finite-number requirement, got {err:?}"
        );
    }
}

#[test]
fn edge_wasm_emitter_repeat_fractional_and_huge_counts_match_interpreter() {
    require_node();
    let fractional = "set n to 0\nrepeat 2.5 times\n    set n to n + 1\nend\n";
    assert_eq!(
        redblue::run_source_value(&format!("{fractional}n\n"))
            .expect("the interpreter truncates a fractional repeat count toward zero"),
        redblue::Value::Number(2.0)
    );
    let wasm = emit_wasm(&format!("{fractional}say n\n"), WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, code) = run_unknown(&wasm);
    assert_eq!(
        (out.as_str(), code),
        ("2\n", 0),
        "attempting `repeat 2.5 times` must run two turns on both engines"
    );

    let negative_fractional = "set n to 0\nrepeat -2.5 times\n    set n to n + 1\nend\n";
    assert_eq!(
        redblue::run_source_value(&format!("{negative_fractional}n\n"))
            .expect("a negative fractional repeat count runs zero turns"),
        redblue::Value::Number(0.0)
    );
    let wasm = emit_wasm(
        &format!("{negative_fractional}say n\n"),
        WasmTarget::UnknownUnknown,
    );
    parse_sections(&wasm);
    let (out, code) = run_unknown(&wasm);
    assert_eq!(
        (out.as_str(), code),
        ("0\n", 0),
        "attempting `repeat -2.5 times` must run zero turns on both engines"
    );

    // A count above i64::MAX clamps to i64::MAX rather than trapping in the
    // i64 conversion, so a break on the first turn observes exactly one turn.
    let huge_break = "set n to 0\nrepeat 1e19 times\n    set n to n + 1\n    break\nend\n";
    assert_eq!(
        redblue::run_source_value(&format!("{huge_break}n\n"))
            .expect("the interpreter clamps a repeat count above i64::MAX"),
        redblue::Value::Number(1.0)
    );
    let wasm = emit_wasm(&format!("{huge_break}say n\n"), WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, code) = run_unknown(&wasm);
    assert_eq!(
        (out.as_str(), code),
        ("1\n", 0),
        "a clamped count above i64::MAX must not trap before the body runs"
    );

    // Without a break, the clamped count reaches the shared iteration guard
    // and exits cleanly instead of trapping in the f64-to-i64 conversion.
    let huge_unbounded = "set n to 0\nrepeat 1e19 times\n    set n to n + 1\nend\nsay n\n";
    let interpreter = redblue::run_source_value(huge_unbounded)
        .expect_err("the interpreter must stop an unbounded huge repeat at the iteration guard");
    assert!(
        interpreter.to_string().contains("iteration limit")
            || interpreter.to_string().contains("iteration"),
        "unexpected interpreter diagnostic: {interpreter}"
    );
    let wasm = emit_wasm(huge_unbounded, WasmTarget::UnknownUnknown);
    parse_sections(&wasm);
    let (out, err, code) = run_unknown_capture(&wasm, 0);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "a repeat count above i64::MAX must stop at the iteration guard"
    );
    assert!(
        err.contains("iteration guard exceeded"),
        "huge repeat count must report the iteration guard: {err:?}"
    );
}

#[test]
fn edge_wasm_emitter_non_finite_repeat_count_is_refused_without_trap() {
    require_node();
    // A non-finite repeat count cannot be written in Redblue source, so mutate
    // the compiled count constant to exercise the finiteness guard directly.
    for non_finite in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut chunk = compile_source("repeat 0 times\n    say \"never\"\nend\n")
            .expect("source must compile");
        let mut mutated = false;
        for constant in &mut chunk.constants {
            if let Constant::Number(number) = constant {
                *number = non_finite;
                mutated = true;
            }
        }
        assert!(mutated, "repeat count must be a number constant");
        let wasm = emit(&chunk, WasmTarget::UnknownUnknown).expect("module must emit");
        parse_sections(&wasm);
        let (out, err, code) = run_unknown_capture(&wasm, 0);
        assert_eq!(
            (out.as_str(), code),
            ("", 1),
            "{non_finite}: non-finite repeat count must fail cleanly instead of trapping"
        );
        assert!(
            !err.contains("MODULE_TRAP"),
            "{non_finite}: non-finite repeat count trapped the module: {err:?}"
        );
        assert!(
            err.contains("number is not a finite number"),
            "{non_finite}: wasm diagnostic must match the interpreter refusal: {err:?}"
        );
    }
}

#[test]
fn edge_wasm_emitter_wasi_write_loop_and_error_checks() {
    require_node();
    let wasi = emit_wasm("say \"abcdefghij\"\n", WasmTarget::Wasip1);
    parse_sections(&wasi);
    let (out, err, code) = run_wasip1_mock(&wasi, true, false);
    assert_eq!(
        (out.as_str(), code),
        ("abcdefghij\n", 0),
        "short fd_write results must be retried until every byte is written"
    );
    assert!(err.is_empty(), "successful run wrote stderr: {err}");
    let (out, err, code) = run_wasip1_mock(&wasi, false, true);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "a non-zero fd_write errno must fail through proc_exit"
    );
    assert!(
        err.contains("output write failed"),
        "WASI write failure must report a diagnostic on stderr: {err:?}"
    );

    let unknown = emit_wasm("say \"x\"\n", WasmTarget::UnknownUnknown);
    let (out, err, code) = run_unknown_capture(&unknown, 7);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "a non-zero env.print status must fail through env.exit"
    );
    assert!(
        err.contains("output write failed"),
        "env.print failure must report a diagnostic on stderr: {err:?}"
    );
}

#[test]
fn edge_wasm_emitter_wasi_diagnostic_partial_writes_are_retried() {
    require_node();
    let wasi = emit_wasm("say 1 / 0\n", WasmTarget::Wasip1);
    parse_sections(&wasi);
    let (out, err, code) = run_wasip1_mock(&wasi, true, false);
    assert_eq!(
        (out.as_str(), code),
        ("", 1),
        "a failing WASI module must still exit through proc_exit"
    );
    assert!(
        err.contains("division by zero"),
        "partial fd 2 writes must be retried so the diagnostic is not truncated: {err:?}"
    );
}

#[test]
fn edge_wasm_emitter_wasi_print_path_uses_constant_heap() {
    require_node();
    // More than 2^21 PrintText calls across sequential loops. Before the
    // print path used the static header scratch, every call allocated a fresh
    // 16-byte iovec from the monotonic bump heap (2.2M * 16 B > 32 MiB
    // MAX_HEAP_BYTES), so this program died with `heap exhausted` despite
    // printing well under MAX_OUTPUT_BYTES.
    let source = "repeat 1000000 times\n    print \"\"\nend\n\
                  repeat 1000000 times\n    print \"\"\nend\n\
                  repeat 200000 times\n    print \"x\"\nend\nsay \"done\"\n";
    let wasm = emit_wasm(source, WasmTarget::Wasip1);
    parse_sections(&wasm);
    let (out, err, code) = run_wasip1_capture(&wasm);
    assert_eq!(
        code, 0,
        "printing must not grow the heap with print-call count: {err}"
    );
    assert!(err.is_empty(), "successful run wrote stderr: {err}");
    assert_eq!(
        out.len(),
        200_005,
        "unexpected output size from print loops"
    );
    assert!(
        out[..200_000].bytes().all(|byte| byte == b'x'),
        "print loops must emit every character"
    );
    assert!(
        out.ends_with("done\n"),
        "program output after the print loops is missing"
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
        assert!(
            stdout.contains(&format!("Artifact bytes: {}", wasm.len())),
            "reported artifact size must match the written wasm: {stdout}"
        );
        assert!(
            stdout.contains(&format!("Digest: fnv1a64:{:016x}", fnv1a64(&wasm))),
            "reported digest must cover the written wasm artifact: {stdout}"
        );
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
