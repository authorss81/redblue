//! `rb debug <file>`: the interactive debugger as a command of its own.
//!
//! The REPL already owns a debugger — [`crate::debugger`] holds the session and
//! [`crate::repl`] answers `:break` / `:step` / `:next` / `:continue`. This
//! module is the same session driven from the command line, so a program can be
//! debugged without starting a REPL and loading it first. Nothing about the
//! language changes: the VM asks the same statement-boundary hook, and the hook
//! only observes.

use std::fs;
use std::io::{self, Write};
use std::sync::Arc;

use crate::analyzer;
use crate::debugger::{lock, DebugAction, DebugEvent, DebugHook, DebugSession, StepMode};
use crate::error::Error;
use crate::interpreter::{resolve_max_call_depth, run_isolated_with_depth_in_hook, Vm};
use crate::lexer::Lexer;
use crate::parser;
use crate::value::THIS_TYPE_NAME;

/// The prompt a stopped `rb debug` waits at.
const PROMPT: &str = "(rb-debug) ";

/// What `h` prints at a stop.
const HELP: &str = "Debug commands:
  c, continue   run to the next breakpoint or the end
  n, next       run the next statement, stepping over a call
  s, step       run the next statement, stepping into a call
  f, frame      show the stopped line and its bindings again
  bt, stack     show the call stack at the stop
  l, locals     show the bindings of the stopped frame
  p, print <e>  evaluate an expression against the stopped frame
  b, break <n>  set or clear a breakpoint on line n
  d, delete <n> clear the breakpoint on line n
  h, help       show this list
  q, quit       stop debugging and run to the end";

/// The step budget one expression evaluation gets, so a runaway `p` cannot spend
/// the program's whole budget on the question being asked about it.
const EVAL_MAX_STEPS: usize = 100_000;

/// Runs the program at `path` under the debugger, with `breakpoints` set before
/// it starts.
///
/// A breakpoint outside the file is refused rather than accepted and silently
/// never reached: a debugger that appears to ignore the user is worse than one
/// that says the line is wrong.
pub fn run(path: &str, breakpoints: &[usize]) -> Result<(), String> {
    let source = fs::read_to_string(path).map_err(|e| Error::Io(e.to_string()).to_string())?;
    let root = crate::root_of(path);
    let tokens = Lexer::tokenize(&source).map_err(|e| e.render(&source, Some(path)))?;
    let program = parser::parse(tokens).map_err(|e| e.render(&source, Some(path)))?;
    analyzer::analyze_in(&program, root).map_err(|e| e.render(&source, Some(path)))?;

    let source_lines: Vec<String> = source.lines().map(str::to_string).collect();
    let session = DebugSession::shared();
    {
        let mut session = lock(&session);
        session.set_source(&source);
        for &line in breakpoints {
            if line == 0 {
                return Err("lines are counted from 1, so there is no line 0".to_string());
            }
            if line > source_lines.len() {
                return Err(format!(
                    "line {line} is past the end of {path} ({} line(s))",
                    source_lines.len()
                ));
            }
            session.set_breakpoint(line);
        }
    }

    let mut scratch = Vm::new_in(root);
    scratch.ask_questions(true);
    scratch.set_max_steps(EVAL_MAX_STEPS);

    let hook_session = Arc::clone(&session);
    let hook_lines = source_lines.clone();
    let hook: DebugHook = Box::new(move |event| {
        let mut session = lock(&hook_session);
        if !session.poll(&event) {
            return DebugAction::Run;
        }
        for line in session.stop_report() {
            println!("{}", line);
        }
        let action = cli_stop(&mut session, &event, &mut scratch, &hook_lines);
        session.record_action(action);
        action
    });

    // Run on the same sized thread `rb run` uses: the VM recurses natively, so
    // a program near the call-depth limit would otherwise overflow this
    // thread's stack and abort instead of raising the catchable limit error.
    let (_vm, result) =
        run_isolated_with_depth_in_hook(&program, resolve_max_call_depth(), root, Some(hook));
    result
        .map(|_| ())
        .map_err(|e| e.render(&source, Some(path)))
}

/// The interactive half of a stop: read commands until one of them resumes the
/// program.
fn cli_stop(
    session: &mut DebugSession,
    event: &DebugEvent<'_>,
    scratch: &mut Vm,
    source_lines: &[String],
) -> DebugAction {
    loop {
        print!("{}", PROMPT);
        if io::stdout().flush().is_err() {
            return DebugAction::Run;
        }
        let Some(input) = read_line() else {
            println!();
            println!("Input closed; continuing.");
            return DebugAction::Run;
        };
        let trimmed = input.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (word, rest) = split_command(trimmed);
        match word.to_ascii_lowercase().as_str() {
            "c" | "continue" | "r" | "run" | "q" | "quit" => return DebugAction::Run,
            "s" | "step" | "into" => return DebugAction::Step(StepMode::Into),
            "n" | "next" | "over" => return DebugAction::Step(StepMode::Over),
            "f" | "frame" | "where" => {
                for line in session.stop_report() {
                    println!("{}", line);
                }
            }
            "bt" | "backtrace" | "stack" => print_stack(event),
            "l" | "locals" => print_locals(event),
            "p" | "print" | "eval" => {
                if rest.is_empty() {
                    println!("Usage: p <expression>");
                } else {
                    print_expression(event, scratch, rest);
                }
            }
            "b" | "break" => match parse_line(rest) {
                Ok(line) if line > source_lines.len() => println!(
                    "Error: line {line} is past the end of the program ({} line(s)).",
                    source_lines.len()
                ),
                Ok(line) => {
                    if session.toggle_breakpoint(line) {
                        println!("Breakpoint set on line {}.", line);
                    } else {
                        println!("Breakpoint removed from line {}.", line);
                    }
                }
                Err(message) => println!("Error: {}", message),
            },
            "d" | "delete" | "clear" => match parse_line(rest) {
                Ok(line) => {
                    if session.clear_breakpoint(line) {
                        println!("Breakpoint removed from line {}.", line);
                    } else {
                        println!("No breakpoint on line {}.", line);
                    }
                }
                Err(message) => println!("Error: {}", message),
            },
            "h" | "help" | "?" => println!("{}", HELP),
            other => println!("Unknown debug command '{}'. Type h for help.", other),
        }
    }
}

/// One line from the terminal, or `None` at end of input.
fn read_line() -> Option<String> {
    let mut input = String::new();
    match io::stdin().read_line(&mut input) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(input),
    }
}

/// A command word and the rest of the line, with a leading `:` or `.` accepted
/// so the REPL spellings work here too.
fn split_command(input: &str) -> (&str, &str) {
    let trimmed = input.trim_start_matches([':', '.']);
    let split = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    (&trimmed[..split], trimmed[split..].trim())
}

/// A breakpoint line number, or why the text is not one.
fn parse_line(argument: &str) -> Result<usize, String> {
    let trimmed = argument.trim();
    if trimmed.is_empty() {
        return Err("a breakpoint needs a line number".to_string());
    }
    let line: usize = trimmed
        .parse()
        .map_err(|_| format!("'{trimmed}' is not a line number"))?;
    if line == 0 {
        return Err("lines are counted from 1, so there is no line 0".to_string());
    }
    Ok(line)
}

fn print_stack(event: &DebugEvent<'_>) {
    if event.call_stack.is_empty() {
        println!("No live frames (top level).");
        return;
    }
    let count = event.call_stack.len();
    println!(
        "Call stack ({} frame{}):",
        count,
        if count == 1 { "" } else { "s" }
    );
    for name in event.call_stack {
        println!("  {}", name);
    }
}

fn print_locals(event: &DebugEvent<'_>) {
    let locals = event.frame_locals();
    if locals.is_empty() {
        println!("Locals: (no bindings)");
        return;
    }
    println!("Locals:");
    for (name, value) in locals {
        println!("  {} = {}", name, value);
    }
}

/// Evaluates `source` against the bindings and language context of the stop.
///
/// The expression is analyzed against the names visible at the stop before it
/// runs, so a typo is a diagnostic rather than a runtime surprise, and the
/// scratch VM is re-pointed at this step's bindings every time so nothing an
/// earlier `p` did can leak into this one.
fn print_expression(event: &DebugEvent<'_>, scratch: &mut Vm, source: &str) {
    let tokens = match Lexer::tokenize(source) {
        Ok(tokens) => tokens,
        Err(error) => {
            println!("Error: {}", error);
            return;
        }
    };
    let program = match parser::parse(tokens) {
        Ok(program) => program,
        Err(error) => {
            println!("Error: {}", error);
            return;
        }
    };
    if let Err(error) = analyzer::analyze_with_bound_names(&program, &visible_names(event)) {
        println!("Error: {}", error);
        return;
    }
    scratch.observe_context(event.context);
    scratch.observe_bindings(event.scopes, event.globals);
    match scratch.run_quietly(&program) {
        Ok(value) => println!("= {}", value),
        Err(error) => println!("Error: {}", error),
    }
}

/// The names an expression at this stop may mention: everything the program
/// wrote in the live scopes and globals, plus the module names and aliases its
/// context holds. Builtins and the mangled module-member names are left out, as
/// they are not names any line of Redblue writes.
fn visible_names(event: &DebugEvent<'_>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let keep = |name: &str| {
        name != THIS_TYPE_NAME
            && !event.builtins.contains(name)
            && !event.module_members.contains(name)
    };
    for scope in event.scopes {
        for name in scope.keys() {
            if keep(name) {
                names.push(name.clone());
            }
        }
    }
    for name in event.globals.keys() {
        if keep(name) {
            names.push(name.clone());
        }
    }
    names.extend(event.context.module_aliases.keys().cloned());
    names.extend(event.context.declared_modules.keys().cloned());
    names.sort();
    names.dedup();
    names
}
