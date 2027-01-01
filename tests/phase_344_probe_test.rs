use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use redblue::{run_isolated_in, Error, LeakVerification};

static SERIAL: Mutex<()> = Mutex::new(());
fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|p| p.into_inner())
}

fn run_source(source: &str, engine: &str) -> Result<String, Error> {
    let tokens = redblue::lexer::Lexer::tokenize(source)?;
    let ast = redblue::parser::parse(tokens)?;
    let root = Path::new(".");
    match engine {
        "walker" => {
            let (mut vm, result) = run_isolated_in(&ast, root);
            let output = vm.take_output().join("\n");
            drop(vm);
            result?;
            Ok(output)
        }
        "bytecode" => {
            let chunk = redblue::bytecode::compile_program(&ast)?;
            let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(root);
            vm.set_echo(false);
            let outcome = vm.run(&chunk);
            let output = vm.take_output().join("\n");
            drop(vm);
            outcome?;
            Ok(output)
        }
        _ => unreachable!(),
    }
}

#[test]
fn probe_rc_counts() {
    let _guard = serial();
    let cases = [
        (
            "index_while",
            r#"
set items to [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
set i to 0
set total to 0
while i < 2000
    set total to total + items[i - (i / 10) * 10]
    set i to i + 1
end
say total
"#,
        ),
        (
            "index_plain",
            r#"
set items to [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
set i to 0
set total to 0
while i < 2000
    set total to total + items[i % 10]
    set i to i + 1
end
say total
"#,
        ),
        (
            "record_field_loop",
            r#"
set point to {x: 3, y: 4}
set i to 0
set total to 0
while i < 2000
    set total to total + point.x + point.y
    set i to i + 1
end
say total
"#,
        ),
        (
            "for_each_sum",
            r#"
set items to [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
set total to 0
for each value in items
    set total to total + value
end
say total
"#,
        ),
        (
            "function_list_arg",
            r#"
to first_of(xs)
    give back xs[0]
end
set items to [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
set i to 0
set total to 0
while i < 2000
    set total to total + first_of(items)
    set i to i + 1
end
say total
"#,
        ),
        (
            "index_sum_over_list_text",
            r#"
set items to ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]
set i to 0
set total to 0
while i < 2000
    set total to total + length(items[i % 10])
    set i to i + 1
end
say total
"#,
        ),
    ];
    for (name, source) in cases {
        for engine in ["walker", "bytecode"] {
            let verification = LeakVerification::start().expect("window");
            let before = redblue::leak_verification_rc_operations();
            let result = run_source(source, engine);
            let after = redblue::leak_verification_rc_operations();
            let report = verification.finish();
            println!(
                "{name}/{engine}: result={:?} rc={} leak_clean={}",
                result.map(|s| s),
                after - before,
                report.is_ok()
            );
        }
    }
}
