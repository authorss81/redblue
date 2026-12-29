//! `rb disasm <file.rb|file.rbc>`: annotated bytecode, resolved constants and
//! labeled jump targets, from either a source file or a compiled `.rbc`.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use redblue::bytecode::{
    disassemble_annotated, Block, BlockKind, Chunk, Constant, Instruction, Opcode, FORMAT_VERSION,
};

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = project_root().join("target/tmp/disasm-cli-test").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir should be creatable");
    dir
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .output()
        .expect("rb should be runnable")
}

#[test]
fn disasm_accepts_source_and_bytecode_and_labels_jumps() {
    let dir = scratch_dir("source-and-bytecode");
    let source = dir.join("loop.rb");
    let program =
        "set total to 0\nwhile total is less than 2\n    set total to total + 1\nend\nsay total\n";
    fs::write(&source, program).expect("scratch source should be writable");

    let from_source = run(&["disasm", source.to_str().unwrap()]);
    assert!(
        from_source.status.success(),
        "rb disasm refused a .rb source: {}",
        String::from_utf8_lossy(&from_source.stderr)
    );
    let source_text = String::from_utf8(from_source.stdout).expect("disassembly is text");

    assert!(
        source_text.contains(&format!("; redblue bytecode v{FORMAT_VERSION}")),
        "the listing names the format version:\n{source_text}"
    );
    assert!(
        source_text.contains("; constants:"),
        "the listing resolves the constant pool:\n{source_text}"
    );
    assert!(
        source_text.contains("JUMP"),
        "the loop compiles to a jump:\n{source_text}"
    );
    assert!(
        source_text.contains("L00"),
        "an in-range jump target gets a label:\n{source_text}"
    );
    assert!(
        source_text.contains("to L00"),
        "a jump's comment names the label it goes to:\n{source_text}"
    );

    let bytecode = dir.join("loop.rbc");
    let compiled = run(&[
        "compile",
        source.to_str().unwrap(),
        "-o",
        bytecode.to_str().unwrap(),
    ]);
    assert!(
        compiled.status.success(),
        "rb compile failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );

    let from_bytecode = run(&["disasm", bytecode.to_str().unwrap()]);
    assert!(
        from_bytecode.status.success(),
        "rb disasm refused a .rbc: {}",
        String::from_utf8_lossy(&from_bytecode.stderr)
    );
    assert_eq!(
        String::from_utf8(from_bytecode.stdout).expect("disassembly is text"),
        source_text,
        "the same program prints the same annotated listing from .rb and .rbc"
    );
}

#[test]
fn edge_disasm_empty_program_lists_a_header_and_no_instructions() {
    let dir = scratch_dir("empty");
    let source = dir.join("empty.rb");
    fs::write(&source, "").expect("scratch source should be writable");

    let out = run(&["disasm", source.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "rb disasm refused an empty program: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("disassembly is text");

    assert!(
        text.contains("; constants: 0"),
        "empty pool expected:\n{text}"
    );
    assert!(
        text.contains("main (main, arity 0)"),
        "the main block is still named:\n{text}"
    );
    assert!(
        !text.contains("PUSH_CONST") && !text.contains("L00"),
        "an empty program emits no instructions and no labels:\n{text}"
    );
}

#[test]
fn edge_disasm_nested_closures_show_nested_blocks() {
    let dir = scratch_dir("nested-closures");
    let source = dir.join("nested.rb");
    let program = "\
to make_adder(x)
    to add(y)
        give back x + y
    end
    give back add
end
set add_ten to make_adder(10)
say add_ten(5)
";
    fs::write(&source, program).expect("scratch source should be writable");

    let out = run(&["disasm", source.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "rb disasm refused nested closures: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("disassembly is text");

    assert!(
        text.contains("main.blocks[0]"),
        "the outer closure's block is listed:\n{text}"
    );
    assert!(
        text.contains("main.blocks[0].blocks[0]"),
        "the closure nested inside it is listed:\n{text}"
    );
    assert!(
        text.contains("function") && text.contains("arity 1"),
        "each block says what it is and how many arguments it takes:\n{text}"
    );
}

#[test]
fn edge_disasm_labels_the_recovery_of_a_might_fail() {
    let chunk = redblue::bytecode::compile_source("say might fail now()\n")
        .expect("program should compile");
    let text = disassemble_annotated(&chunk);

    let might_fail = text
        .lines()
        .find(|line| line.contains("MIGHT_FAIL"))
        .expect("the guarded call emits MIGHT_FAIL");
    let recovery = might_fail
        .split("to L")
        .nth(1)
        .expect("the MIGHT_FAIL comment names its recovery label");
    let digits: String = recovery
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    assert!(
        !digits.is_empty(),
        "the MIGHT_FAIL comment names a numeric label:\n{might_fail}"
    );
    let label = format!("L{digits}");
    assert!(
        text.lines().any(|line| line.starts_with(&label)),
        "the recovery label {label} is rendered:\n{text}"
    );
}

#[test]
fn edge_disasm_reports_a_might_fail_recovery_outside_its_block() {
    let mut chunk = redblue::bytecode::compile_source("say might fail now()\n")
        .expect("program should compile");
    for instruction in &mut chunk.main.code {
        if instruction.opcode == Opcode::MightFail {
            instruction.arg = 9999;
        }
    }

    let text = disassemble_annotated(&chunk);
    assert!(
        text.contains("target 9999 is outside this block's"),
        "an out-of-range recovery must be named rather than indexed:\n{text}"
    );
}

#[test]
fn edge_disasm_labels_a_jump_to_the_end_of_a_block() {
    let chunk = Chunk {
        constants: vec![Constant::Text("done".to_string())],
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
                    opcode: Opcode::Jump,
                    arg: 2,
                    aux: 0,
                    line: 1,
                    column: 1,
                },
            ],
            blocks: Vec::new(),
        },
    };

    let text = disassemble_annotated(&chunk);

    assert!(
        text.contains("[0] done"),
        "a one-constant pool resolves by name and index:\n{text}"
    );
    assert!(
        text.contains("to L0002 (end of block)"),
        "a jump to one past the last instruction names the end-of-block label:\n{text}"
    );
    assert!(
        text.contains("L0002:  ; end of block"),
        "the end-of-block label line is rendered:\n{text}"
    );
}

#[test]
fn edge_disasm_reports_an_out_of_range_constant_index() {
    let chunk = Chunk {
        constants: vec![Constant::Text("only".to_string())],
        main: Block {
            name: "main".to_string(),
            kind: BlockKind::Main,
            arity: 0,
            params: Vec::new(),
            code: vec![Instruction {
                opcode: Opcode::PushConst,
                arg: 999,
                aux: 0,
                line: 1,
                column: 1,
            }],
            blocks: Vec::new(),
        },
    };

    let text = disassemble_annotated(&chunk);
    assert!(
        text.contains("constant 999 is out of range"),
        "the listing must name the bad constant instead of indexing it:\n{text}"
    );
}

#[test]
fn edge_disasm_prints_a_nonzero_load_receiver_aux_and_column() {
    let chunk = Chunk {
        constants: vec![Constant::Text("Missing".to_string())],
        main: Block {
            name: "main".to_string(),
            kind: BlockKind::Main,
            arity: 0,
            params: Vec::new(),
            code: vec![Instruction {
                opcode: Opcode::Load,
                arg: 0,
                aux: redblue::bytecode::SET_PROPERTY_RECEIVER_LOAD,
                line: 2,
                column: 5,
            }],
            blocks: Vec::new(),
        },
    };

    let text = disassemble_annotated(&chunk);
    let line = text
        .lines()
        .find(|line| line.contains("LOAD"))
        .expect("the LOAD instruction is rendered");
    assert!(
        line.contains("LOAD") && line.contains("0, 1"),
        "a receiver LOAD must print its aux flag, got: {line}"
    );
    assert!(
        line.contains("line 2:5"),
        "the instruction comment must name line and column, got: {line}"
    );
}

#[test]
fn edge_disasm_rejects_foreign_and_truncated_bytecode() {
    let dir = scratch_dir("bad-bytecode");

    let foreign = dir.join("foreign.rbc");
    fs::write(&foreign, b"this is not bytecode").expect("scratch file should be writable");
    let out = run(&["disasm", foreign.to_str().unwrap()]);
    assert!(
        !out.status.success(),
        "rb disasm accepted a file with foreign magic"
    );
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(
        message.contains("not a Redblue bytecode file"),
        "the refusal should name the bad magic, got: {message}"
    );

    let source = dir.join("ok.rb");
    fs::write(&source, "say 1\n").expect("scratch source should be writable");
    let chunk = redblue::bytecode::compile_source("say 1\n").expect("program should compile");
    let mut bytes = chunk.encode();
    bytes.pop();
    let truncated = dir.join("truncated.rbc");
    fs::write(&truncated, &bytes).expect("scratch file should be writable");

    let out = run(&["disasm", truncated.to_str().unwrap()]);
    assert!(
        !out.status.success(),
        "rb disasm accepted a truncated bytecode file"
    );
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(
        message.contains("truncated bytecode file"),
        "the refusal should name the truncation, got: {message}"
    );
}

#[test]
fn edge_disasm_without_a_path_prints_usage_and_fails() {
    let out = run(&["disasm"]);
    assert!(
        !out.status.success(),
        "rb disasm with no path should fail instead of running a file named `disasm`"
    );
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(
        message.contains("disasm") && message.contains(".rb"),
        "the refusal should name the command and the file form, got: {message}"
    );
}

#[test]
fn edge_dis_without_a_path_prints_usage_and_fails() {
    let out = run(&["dis"]);
    assert!(
        !out.status.success(),
        "rb dis with no path should fail instead of running a file named `dis`"
    );
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(
        message.contains("rb dis") && message.contains(".rbc"),
        "the refusal should name the command and the file form, got: {message}"
    );
}

#[test]
fn edge_disasm_rejects_a_file_that_is_neither_source_nor_bytecode() {
    let dir = scratch_dir("wrong-extension");
    let file = dir.join("program.txt");
    fs::write(&file, "say 1\n").expect("scratch file should be writable");

    let out = run(&["disasm", file.to_str().unwrap()]);
    assert!(
        !out.status.success(),
        "rb disasm accepted a file with neither .rb nor .rbc extension"
    );
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(
        message.contains(".rb") && message.contains(".rbc"),
        "the refusal should name the extensions it accepts, got: {message}"
    );
}
