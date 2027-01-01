pub mod banner;
pub mod bytecode_view;
pub mod commands;
pub mod completer;
pub mod debug_repl;
pub mod editor;
pub mod highlight;
pub mod history;
pub mod introspect;
pub mod measure;
pub mod render;
pub mod shell;
pub mod style;
pub mod transcript;
pub mod weight;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

pub use commands::ReplCommand;
pub use completer::ReplCompleter;
pub use editor::{Line, LineSource, SessionNames};
pub use history::ReplHistory;
pub use introspect::Definition;
pub use transcript::Transcript;

use crate::analyzer;
use crate::bytecode::vm::BytecodeVm;
use crate::debugger::{lock, DebugAction, DebugSession, SharedDebugSession, StepMode};
use crate::error::Error;
use crate::interpreter::{CallContext, Vm};
use crate::lexer::{Lexer, TokenKind};
use crate::parser::{open_block_depth, Expr, Parser, Program, Stmt};
use crate::repl::style::{strip_escapes, Paint, Style, Theme};
use crate::stdlib;
use crate::value::{CapturedScope, FunctionBody, Value, ValueKind};

/// How many lines a session keeps before the oldest is dropped. A terminal
/// scrollback holds far more, so a session that outgrows this has already lost
/// anything the user would go looking for.
const HISTORY_LIMIT: usize = 1000;

/// The shortest keyword `.search` will accept.
///
/// One character is not a search: it matches most of the registry and every
/// other history line, which is a dump with a heading rather than an answer.
const MIN_SEARCH_KEYWORD: usize = 2;

/// The most binding changes `.undo` can walk back.
///
/// A step holds a copy of the session's bindings, so an unbounded stack is a
/// copy of the session per keystroke. Fifty is far more than a user retries by
/// hand and small enough that the copies cannot grow without bound; past it the
/// oldest step is dropped and the session says so rather than quietly keeping a
/// shorter history than it promised.
const MAX_UNDO: usize = 50;

/// The most named checkpoints one session may hold, for the same reason.
const MAX_CHECKPOINTS: usize = 64;

/// The most session labels one process may record.
///
/// A label is a name a sitting keeps for its whole process, and `:session` can
/// be fed from a pipe as easily as typed, so an unbounded list is an unbounded
/// allocation. The cap matches [`MAX_ALIASES`]; past it the session says so and
/// keeps the labels it already has, and naming an existing sitting again still
/// works because that adds no new label.
const MAX_SESSION_LABELS: usize = 256;

/// Whether `c` is a Unicode bidirectional formatting control.
///
/// These are format characters (`Cf`), not control characters, so
/// [`char::is_control`] misses them. They have non-zero width but can visually
/// reorder the text around them, which is enough for a label to forge or hide a
/// row in the listing. A label is drawn as one line, so it has no reason to
/// carry any of them.
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'                  // ARABIC LETTER MARK
            | '\u{200E}' | '\u{200F}' // LEFT-TO-RIGHT MARK, RIGHT-TO-LEFT MARK
            | '\u{202A}'..='\u{202E}' // embedding and override controls
            | '\u{2066}'..='\u{2069}' // isolate controls
    )
}

/// The most lines a block may hold before the session stops waiting for its
/// `end`.
///
/// Nobody types five hundred lines into one block by accident, and a piped block
/// that is never closed — `printf 'repeat 3 times\n' | rb`, or a generator that
/// forgot its `end` — buffered without limit until the process ran out of memory.
/// Past this the session says the block is incomplete and starts over, which is
/// what the user would have to do by hand anyway.
const MAX_BLOCK_LINES: usize = 500;

/// The most bytes a block may hold, for the same reason and for the same inputs:
/// a block of a few very long lines gets nowhere near [`MAX_BLOCK_LINES`] and can
/// still be enormous.
const MAX_BLOCK_BYTES: usize = 64 * 1024;

/// How many lines of an unclosed block are echoed back when the session ends or
/// gives up. The rest are counted and reported, so the report itself cannot be
/// the thing that floods a terminal.
const BLOCK_REPORT_LINES: usize = 20;

/// How many names a `.edit` will try for its own directory under the temporary
/// one, before it reports that it could not have one.
///
/// One is the number that would be right if nobody else were sharing the
/// directory. This is the number that is right if somebody is: a name that is
/// taken is somebody else's or an earlier edit's, and the next one is not.
const SCRATCH_DIR_ATTEMPTS: usize = 64;

/// The prompt a program stopped by the debugger waits at.
///
/// Distinct from `>>> ` and `... 2 ` because it is asked by a running program
/// rather than typed at, and a session has to be able to tell the three apart.
const DEBUG_PROMPT: &str = "(rb-debug) ";

/// Which engine a REPL session runs source on.
///
/// Both engines are part of the language. A session chooses one and says which
/// one it is using in the banner and, once `.vm` has been used, in the prompt:
/// the same expression can behave differently on each, so an answer with no
/// engine attached is an answer to a question the user did not mean to ask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Engine {
    /// The tree-walking interpreter, and the default.
    #[default]
    Walker,
    /// The bytecode VM that `rb compile` and `rb vm` drive.
    Bytecode,
}

impl Engine {
    /// The name a user reads: the same words the banner uses.
    pub fn label(self) -> &'static str {
        match self {
            Self::Walker => banner::ENGINE,
            Self::Bytecode => "bytecode VM",
        }
    }

    /// The short name `.vm` accepts.
    pub fn command_name(self) -> &'static str {
        match self {
            Self::Walker => "walker",
            Self::Bytecode => "bytecode",
        }
    }

    /// The engine `.vm` names, or `None` when the word is not one of the two.
    fn from_command_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "walker" => Some(Self::Walker),
            "bytecode" => Some(Self::Bytecode),
            _ => None,
        }
    }
}

/// The prompt a session reads a fresh line at, until `:prompt` says otherwise.
///
/// A format string rather than a fixed string, because the prompt is the one
/// piece of a session that belongs to the user: they are the one typing at it.
/// What it may contain is [`PROMPT_PLACEHOLDERS`].
const DEFAULT_PROMPT: &str = ">>> ";

/// Every placeholder a `:prompt` format string may name.
///
/// Named and closed, so `:prompt {engine} ` renders rather than printing a
/// literal `{}` at the user, and a typo is refused by name instead of being
/// silently passed through.
const PROMPT_PLACEHOLDERS: [&str; 3] = ["{engine}", "{version}", "{history}"];

/// The most bytes a `:prompt` format may hold.
///
/// A format is kept for as long as the session lasts and rendered once for every
/// line the session reads, so an unbounded one is an unbounded allocation per
/// line — one piped line of a million `x`es would put a megabyte in front of
/// every prompt for the rest of the session. The blocks a session buffers are
/// capped for the same reason and by the same argument
/// ([`MAX_BLOCK_LINES`], [`MAX_BLOCK_BYTES`]); this is the prompt's share of it.
///
/// A kilobyte is far more prompt than anyone types. `>>> ` is four bytes.
const MAX_PROMPT_BYTES: usize = 1024;

/// The line that runs the line before it again.
///
/// Both Ipp and inscript have it, and it is the one input a user reaches for
/// after a long paste: re-running the last line is a keystroke, and re-typing it
/// is a scroll back through the editor's history looking for it.
const REPEAT: &str = "!!";

/// The most aliases one session may hold.
///
/// Aliases are session state and live as long as the session does, so an
/// unbounded table is an unbounded allocation a pipe of `.alias` lines could
/// drive. A few hundred is far more than a person can remember; the cap is the
/// point at which the session says so instead of growing silently.
const MAX_ALIASES: usize = 256;

/// The most macros one session may hold, for the same reason as [`MAX_ALIASES`].
const MAX_MACROS: usize = 256;

/// The most lines one macro may record.
///
/// A recording collects one line per prompt, so without a bound a session could
/// grow a macro until the process ran out of memory. The cap matches
/// [`MAX_BLOCK_LINES`]: past it the recording is stored and stopped, and the
/// line that reached the cap is still run normally.
const MAX_MACRO_LINES: usize = 500;

/// The line that separates a saved session's history from the aliases and macros
/// it carried.
///
/// `:save` wrote one history line per line and nothing else, so a session's own
/// shortcuts could not survive the file. The marker is written only when there is
/// state to write, which keeps an ordinary saved session byte-for-byte what it
/// was, and it is read back by [`Repl::restore_session`] before the history is
/// loaded so it never becomes a line the user appears to have typed.
const SESSION_STATE_MARKER: &str = "#!redblue-session-state";

/// What a saved session's state section held, and the records that could not be
/// read back.
///
/// A struct rather than a tuple because the warnings are as much a result as the
/// two tables: a restore that returned them only by side effect would hide the
/// choice of where to print them from the function that parses.
#[derive(Default)]
struct SessionState {
    engine: Option<Engine>,
    /// Whether the state section named an engine at all. A record the parser
    /// could not read is still a record, and the difference decides whether the
    /// restoring session keeps its own engine or returns to the Walker default.
    engine_recorded: bool,
    aliases: HashMap<String, String>,
    macros: HashMap<String, Vec<String>>,
    warnings: Vec<String>,
}

/// The answers a debugger prompt takes, and what each one asks the VM to do.
///
/// Read in [`debug_stop`]. Every word is also reachable with a sigil, because
/// the same words are the REPL's `:continue`, `:step` and `:next` and a user who
/// has learned one should not have to unlearn it in the other place.
fn debug_answer(input: &str) -> Option<DebugAction> {
    let word = input
        .trim()
        .trim_start_matches([':', '.'])
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match word.as_str() {
        "c" | "continue" | "r" | "run" | "q" | "quit" | "detach" => Some(DebugAction::Run),
        "s" | "step" | "into" => Some(DebugAction::Step(StepMode::Into)),
        "n" | "next" | "over" => Some(DebugAction::Step(StepMode::Over)),
        _ => None,
    }
}

/// Whether a `:prompt` format string is one a session will accept.
///
/// Refused rather than rendered, because a prompt is printed before every single
/// line: a format string with `{nope}` in it would put that text in front of the
/// user once per line, forever, and the mistake would be invisible in a
/// transcript of anything long. The size is refused for the same reason and by
/// the same argument — see [`MAX_PROMPT_BYTES`] — and the refusal quotes the size
/// rather than the format, so saying "this is too long" cannot itself be the
/// flood.
fn check_prompt_format(format: &str) -> Result<(), String> {
    if format.len() > MAX_PROMPT_BYTES {
        return Err(format!(
            "Error: a prompt format may be at most {MAX_PROMPT_BYTES} bytes, and \
             this one is {}.",
            format.len()
        ));
    }
    let mut rest = format;
    loop {
        let open = rest.find('{');
        let close = rest.find('}');
        // Nothing left to open: whatever is left is display text, and a `}` with
        // no `{` in front of it closes nothing. Refused for the reason the
        // unknown placeholder is: the placeholders are a closed set, so a brace
        // is either one of them or a mistake, and a mistake printed before every
        // line is a mistake forever.
        let Some(open) = open else {
            return if close.is_some() {
                Err(format!(
                    "Error: ':prompt {format}' closes a '}}' it never opens."
                ))
            } else {
                Ok(())
            };
        };
        if close.is_some_and(|close| close < open) {
            return Err(format!(
                "Error: ':prompt {format}' closes a '}}' it never opens."
            ));
        }
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            return Err(format!(
                "Error: ':prompt {format}' opens a '{{' it never closes."
            ));
        };
        let name = &after[..close];
        if !PROMPT_PLACEHOLDERS.contains(&format!("{{{name}}}").as_str()) {
            return Err(format!(
                "Error: ':prompt' does not know the placeholder {{{name}}}. \
                 It knows: {}.",
                PROMPT_PLACEHOLDERS.join(", ")
            ));
        }
        rest = &after[close + 1..];
    }
}

/// What a `.timing` argument asks for: `None` reports the current state,
/// `Some(true|false)` sets it, and an unknown word is refused by name.
fn timing_preference(argument: Option<&str>) -> Result<Option<bool>, String> {
    match argument.map(str::trim) {
        None | Some("") => Ok(None),
        Some(word) if word.eq_ignore_ascii_case("on") => Ok(Some(true)),
        Some(word) if word.eq_ignore_ascii_case("off") => Ok(Some(false)),
        Some(word) => Err(format!(
            "Error: :timing takes 'on' or 'off', not '{word}'. Usage: :timing [on|off]"
        )),
    }
}

/// Whether `input` at a debugger prompt asked to be shown the frame again.
fn debug_asks_for_frame(input: &str) -> bool {
    let word = input
        .trim()
        .trim_start_matches([':', '.'])
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(word.as_str(), "f" | "frame" | "where" | "bt" | "backtrace")
}

/// The interactive half of a stop: print where the program is, then read what to
/// do about it.
///
/// This is the one place a running Redblue program reads the terminal, and it is
/// here rather than anywhere in the interpreter so that the VM never learns that
/// a terminal exists. Two reads end the wait rather than spinning on it: end of
/// input, which is what a piped session runs into, and a terminal that has gone
/// away. A debugger that kept asking a closed pipe for answers would hang the
/// very sessions it is meant to be able to watch.
fn debug_stop(report: &[String]) -> DebugAction {
    for line in report {
        println!("{}", line);
    }
    loop {
        print!("{}", DEBUG_PROMPT);
        if io::stdout().flush().is_err() {
            return DebugAction::Run;
        }
        let mut input = String::new();
        match io::stdin().read_line(&mut input) {
            Ok(0) | Err(_) => {
                println!();
                return DebugAction::Run;
            }
            Ok(_) => {}
        }
        if debug_asks_for_frame(&input) {
            for line in report {
                println!("{}", line);
            }
            continue;
        }
        if let Some(action) = debug_answer(&input) {
            return action;
        }
        if input.trim().is_empty() {
            continue;
        }
        println!(
            "Expected c (continue), s (step into), n (step over) or f (frame). \
             A line with none of those is not a debugger answer."
        );
    }
}

/// Reads the line number a `:break` or `:delete` was given, or says why it is
/// not one.
///
/// Nothing is guessed. An argument that does not parse is reported rather than
/// read as line `0`, and `0` is refused rather than clamped up to `1`: a
/// breakpoint on a line the program never has is a debugger that appears to
/// ignore the user, which is worse than one that says the line is wrong.
fn line_number(argument: &str) -> Result<usize, String> {
    let trimmed = argument.trim();
    let line: usize = trimmed
        .parse()
        .map_err(|_| format!("'{trimmed}' is not a line number"))?;
    if line == 0 {
        return Err("lines are counted from 1, so there is no line 0".to_string());
    }
    Ok(line)
}

/// The keywords a name is *declared* by, rather than read through.
///
/// `set x to 1` binds `x`, `constant x`, `to x(..)`, `import M` and `module M`
/// each bind one name, and every one of them is followed by an identifier where a
/// *new* name is written — which is what makes a flat scan of the tokens able to
/// say where a name was declared without knowing what it was bound to. This is
/// what [`Repl::record_definitions`] looks for, so the line it points at is
/// the line the name was written on and not the line it was last used on — the
/// difference between `.which x` naming where `x` came from and naming some
/// earlier line that happened to mention it.
fn declares_a_name(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Set
            | TokenKind::Constant
            | TokenKind::To
            | TokenKind::Module
            | TokenKind::Import
    )
}

/// The program `code` is, without running or analyzing it.
///
/// Shared by the two callers that want the *shape* of what was typed rather than
/// what it did: a typed line runs it, and `.type` reads it to decide whether it
/// is a question at all.
fn parse_only(code: &str) -> Result<Program, crate::error::Error> {
    let tokens = Lexer::tokenize(code)?;
    Parser::new(tokens).parse()
}

/// The name the keyword at `tokens[index]` declares, if it is written as one.
///
/// `None` for anything else, and for `set x.y to …` — there the identifier after
/// the `set` is the *object* being written to, not a name that line declares,
/// and recording it would move `.which x` to a line that only assigned into it.
fn declared_after(tokens: &[crate::lexer::Token], index: usize) -> Option<String> {
    let name = match &tokens.get(index + 1)?.kind {
        TokenKind::Identifier(name) => name.clone(),
        _ => return None,
    };
    if matches!(
        tokens.get(index + 2).map(|token| &token.kind),
        Some(TokenKind::Dot)
    ) {
        return None;
    }
    Some(name)
}

/// Whether the `to` at `tokens[index]` introduces a value rather than declaring a
/// name.
///
/// `set x to 1` holds two words that look like a declaration: `set x`, and a
/// `to` that introduces the value. Only the first declares. The `to` that does
/// declare is the one opening a statement — `to double(n)` — and that one is
/// never two tokens behind a `set` or a `constant`.
fn introduces_a_value(tokens: &[crate::lexer::Token], index: usize) -> bool {
    index >= 2 && matches!(tokens[index - 2].kind, TokenKind::Set | TokenKind::Constant)
}

/// Every name an `import` statement binds, from the tokens after the keyword.
///
/// The whole rest of the line, because one `import` can bind several names and
/// the grammar says so: `import files, network as net` binds `files`, `network`
/// and `net`, and `import json as J` binds `J` as well as leaving `json` naming
/// it. Both kinds of name are bound in the VM, so both are recorded — a scan
/// that read only the identifier after the `import` recorded the first item and
/// called every other one unknown.
fn imported_names(rest: &[crate::lexer::Token]) -> Vec<(String, usize)> {
    let mut names = Vec::new();
    for token in rest {
        match &token.kind {
            // The statement ends at the line's end: whatever is written below it
            // belongs to another statement, and an `import` says nothing about
            // it.
            TokenKind::Newline | TokenKind::Eof => break,
            TokenKind::Identifier(name) => names.push((name.clone(), token.line)),
            _ => {}
        }
    }
    names
}

/// The snippets `:help` prints under "Quick Reference", each one a complete
/// program the session has run.
///
/// Kept as source rather than as a hand-written sentence so the help cannot
/// promise something the interpreter does not do: `if x > 5 then` was printed for
/// years and is not Redblue, and `say "Hello, {{name}}!"` promised an
/// interpolation `say` does not perform.
const QUICK_REFERENCE: &[(&str, &str)] = &[
    ("Variable", "set x to 10"),
    ("Print", r#"say "Hello""#),
    ("Condition", "if x is greater than 5 then say \"big\" end"),
    ("Loop", "for each i from 1 to 3\n    say i\nend"),
];

/// The code `:example` shows: a caption, the program, and the text that program
/// prints.
///
/// Every entry has run in this session before it is printed here — the test at
/// the bottom of this module analyzes each source and asserts it is accepted —
/// so an example cannot promise a feature the interpreter does not have. The old
/// examples promised string interpolation: `say "Hello, {{name}}!"` printed
/// `Hello, {{name}}!`.
const EXAMPLES: &[(&str, &str)] = &[
    ("// Variables", "set name to \"World\"\nsay name"),
    (
        "// Print",
        "set name to \"World\"\nsay \"Hello, \" + name + \"!\"",
    ),
    ("// Math", "set x to (10 + 5) * 2\nsay x"),
    (
        "// Conditionals",
        "set age to 30\nif age is greater than 18 then\n    say \"Adult\"\nelse\n    say \"Minor\"\nend",
    ),
    (
        "// Loops",
        "repeat 3 times\n    say \"Hello!\"\nend",
    ),
    (
        "// Functions",
        "to greet(who)\n    say \"Hello, \" + who + \"!\"\nend\ngreet(\"World\")",
    ),
];

/// One step of the guided tour `:tutorial` prints.
///
/// A step is a thing to try, the code to try it with, and the hint for the
/// reader who does not know what to type next. The hint is what `.hint` prints,
/// which is the difference between a tour and a wall of examples: a wall can
/// only be read, a step can be taken.
struct TutorialStep {
    title: &'static str,
    body: &'static str,
    /// A whole program, not a fragment: the test at the bottom of this module
    /// runs each of these through the session, so a step cannot show code the
    /// interpreter would refuse.
    snippet: &'static str,
    hint: &'static str,
}

/// The tour itself, in order, and `:tutorial` prints every step.
///
/// The last step names [`ReplCommand::Example`], because `:examples` is where
/// the longer catalogue lives and a tour that ends without saying so sends a
/// newcomer away from the thing they were about to want.
const TUTORIAL: &[TutorialStep] = &[
    TutorialStep {
        title: "A value, and a name for it",
        body: "Redblue reads as English. `set x to 5` gives 5 the name x.",
        snippet: "set name to \"World\"\nsay name",
        hint: "Type `set name to \"World\"`, then `say name` — the name answers \
               with the value it was given.",
    },
    TutorialStep {
        title: "Arithmetic",
        body: "Numbers do what numbers do. Parentheses group, as they always do.",
        snippet: "set x to (10 + 5) * 2\nsay x",
        hint: "Type `set x to (10 + 5) * 2` and then `say x`. It answers 30.",
    },
    TutorialStep {
        title: "A condition",
        body: "`if … then … else … end` chooses between two paths.",
        snippet: "set age to 30\nif age is greater than 18 then\n    say \"Adult\"\nelse\n    say \"Minor\"\nend",
        hint: "Change 30 to 12 and run it again — the other branch is taken.",
    },
    TutorialStep {
        title: "A loop",
        body: "Blocks end with `end`. Everything indented inside them runs once per turn.",
        snippet: "repeat 3 times\n    say \"Hello!\"\nend",
        hint: "Change 3 to 1. The block still needs its `end`, however short it is.",
    },
    TutorialStep {
        title: "A function",
        body: "`to name(args) … end` defines one. Its body is what the name does.",
        snippet: "to greet(who)\n    say \"Hello, \" + who + \"!\"\nend\ngreet(\"World\")",
        hint: "Call it again with a different name: `greet(\"friend\")`.",
    },
    TutorialStep {
        title: "Where to go next",
        body: "Type `json.` and press TAB: the REPL offers the members of a module. \
               Type `(` after a name to see its shape. For more, `:examples`.",
        snippet: "set record to json.parse(\"{\\\"a\\\": 1}\")\nsay record",
        hint: "`:examples` shows a longer catalogue, and `:help` lists every \
               command. Both are one word away.",
    },
];

/// The lines `:tutorial` prints: a heading and one numbered step each.
///
/// A function of a [`Style`] rather than a `println!` in the middle of the
/// command dispatch, so what a reader is shown is something a test can hold —
/// including with colour forced on, which is the half that is easy to get wrong:
/// the numbering has to survive being painted.
fn tutorial_lines(style: &Style) -> Vec<String> {
    let mut lines = vec![style.paint(
        Paint::Heading,
        "Redblue tutorial — type each snippet, or ask for a hint with :hint",
    )];
    lines.push(String::new());
    for (index, step) in TUTORIAL.iter().enumerate() {
        lines.push(format!("  {}. {}", index + 1, step.title));
        lines.push(format!("     {}", step.body));
        for snippet in step.snippet.lines() {
            lines.push(format!("     > {snippet}"));
        }
        lines.push(String::new());
    }
    lines.push("  Stuck on a step? Type :hint for the step you are on.".to_string());
    lines
}

/// What `.hint` prints: the step the session is on, or how to start one.
///
/// The second answer is the one that used to be missing entirely — a session that
/// was not in a tour said nothing at all, which reads as a command that does
/// nothing rather than a command with nothing to say.
fn hint_lines(step: Option<usize>, style: &Style) -> Vec<String> {
    // The index is the number the message needs and the borrow is the step it is
    // about, so both come out of the one lookup. Recovering the index from the
    // step afterwards would be a search that can fail — and whose failure has to
    // be answered with something, which is how a step that is not in the table
    // ends up announced as step one.
    match step.and_then(|index| TUTORIAL.get(index).map(|listed| (index, listed))) {
        Some((index, step)) => vec![style.paint(
            Paint::Heading,
            &format!(
                "Hint for step {} of {}: {}",
                index + 1,
                TUTORIAL.len(),
                step.hint
            ),
        )],
        None => vec![style.paint(
            Paint::Heading,
            "There is no tutorial step in progress — type :tutorial to start one, \
             and :examples for a catalogue of what Redblue can do.",
        )],
    }
}

/// Why a session's read loop stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEnd {
    /// `:quit`. The user asked for it.
    Quit,
    /// Ctrl-D on an empty line, or input that ran out.
    Eof,
    /// The line source could not read. Not a quit: the session did not stop
    /// because it was told to.
    InputError,
}

/// What a session says as it ends.
///
/// Every ending says the same thing, and has since the REPL existed — the
/// differences are why a session ended, which the user just saw happen. Kept as
/// a function of the ending so that is a thing a test can pin rather than a
/// `println!` nothing can observe.
fn farewell(end: SessionEnd) -> &'static str {
    match end {
        SessionEnd::Quit | SessionEnd::Eof | SessionEnd::InputError => "Goodbye!",
    }
}

/// Renders a failure the session is about to report, without the `Error: ` the
/// caller prefixes it with.
///
/// The whole language already knows how to draw a failure: [`Error::render`]
/// writes the label, the message, the `--> file:line:column` location, the
/// offending line of the source and a caret under the column that failed. A
/// session printed the first two through [`std::fmt::Display`] and stopped
/// there, so the same program showed more under `rb run` than at the prompt —
/// and the prompt is where a reader tries a line and looks to see what it did.
///
/// The buffer, not the history, is the source: a block the user typed over
/// several prompts is one program, and the line that failed is line *n* of the
/// block rather than a line of the session.
///
/// A function rather than a `println!` because what a session prints is
/// otherwise nothing a test can read.
fn render_error(style: &Style, code: &str, file: &str, error: &Error) -> String {
    paint_diagnostic(style, &error.render(code, Some(file)))
}

/// Paints the parts of a rendered failure that are about the failure — the
/// label and message, the location, and the caret — and leaves the source line
/// between them exactly as the user wrote it.
///
/// Colour wraps a diagnostic; it never rewrites one. So a line is painted whole
/// or not at all, and with colour off this is the identity on the rendered text:
/// what a session prints about a failure is byte for byte what `rb run` prints
/// for the same program.
fn paint_diagnostic(style: &Style, rendered: &str) -> String {
    rendered
        .split('\n')
        .enumerate()
        .map(|(index, line)| {
            if index == 0 || line.trim_start().starts_with("-->") || is_caret_line(line) {
                style.paint(Paint::Error, line)
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether `line` is a drawn failure's caret or underline rather than a line of
/// the program: the gutter of a source line carries its number, and the gutter
/// of a caret carries only the spaces that line up with it.
///
/// The marker past the gutter is required as well as the blank gutter. A gutter
/// is blank on the notice [`Error::render`] leaves when it cuts a range short
/// (`… 3 more line(s) not drawn`) — that is the renderer saying something about
/// the drawing, not part of the drawing, and painting it as a failure would
/// colour the reader's own report that the diagnostic was cut.
fn is_caret_line(line: &str) -> bool {
    match line.split_once(" | ") {
        Some((gutter, marked)) => {
            !gutter.is_empty() && gutter.chars().all(|c| c == ' ') && marked.contains(['^', '~'])
        }
        None => false,
    }
}

/// One line of `Error: ` plus a rendered failure, for a session printing a
/// failure a *command* ran rather than one the run path found.
///
/// The same prefix, the same renderer and the same colour contract as
/// [`Repl::execute_code_from`], so `.type` and `.time` do not answer a
/// misspelling with a worse picture of it than typing the line would.
fn failure_line(style: &Style, code: &str, error: &Error) -> String {
    format!(
        "Error: {}",
        render_error(style, code, introspect::SESSION_FILE, error)
    )
}

/// The file the last `:load` or `:run` named, and which way it was run.
///
/// The mode is part of what `.reload` has to remember: `:load` binds a file's
/// declarations into this session, while `:run` runs the file in a VM of its
/// own. Reloading a `:run` with `:load` would quietly change what the command
/// did the first time.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LastFile {
    Loaded(String),
    Ran(String),
}

/// One copy of everything a checkpoint restores.
///
/// The VM owns the names a program bound; `variables` owns the last result (`_`)
/// the session shows; `definitions` owns where each name was written. A snapshot
/// is all three at one moment, so restoring it cannot leave `.which` pointing at
/// a line the restored bindings never came from. The rest is the session around
/// those bindings — its shortcuts, its tour, its file and its transcript — which
/// an ordinary source line leaves alone but a checkpoint has to bring back too.
#[derive(Clone)]
struct SessionSnapshot {
    globals: HashMap<String, Value>,
    locals: Vec<CapturedScope>,
    context: CallContext,
    variables: HashMap<String, Value>,
    definitions: HashMap<String, Definition>,
    aliases: HashMap<String, String>,
    macros: HashMap<String, Vec<String>>,
    macro_recording: Option<(String, Vec<String>)>,
    tutorial_step: Option<usize>,
    tutorial_typed: Vec<String>,
    last_file: Option<LastFile>,
    cwd: PathBuf,
    format_on_entry: bool,
    timing: bool,
    transcript: Transcript,
}

/// One step on the undo or redo stack.
///
/// A source line only changes bindings, so undoing it puts back only the
/// bindings; a checkpoint restore can have changed every part of the session,
/// so undoing *it* has to put all of them back. `full` is which of the two the
/// step was, rather than comparing snapshots after the fact: an alias made
/// after the line would otherwise disappear when the line was undone.
#[derive(Clone)]
struct UndoStep {
    snapshot: SessionSnapshot,
    full: bool,
}

/// One named in-memory checkpoint: the state it saved and how long the history
/// was when it was taken.
#[derive(Clone)]
struct Checkpoint {
    name: String,
    snapshot: SessionSnapshot,
    history_len: usize,
}

pub struct Repl {
    vm: Vm,
    /// The engine this session runs source on. Tree-walking by default, because
    /// that is the documented language semantics.
    engine: Engine,
    /// The engine the most recent program actually ran on, for callers that need
    /// proof of a switch rather than the prompt text that advertises one.
    last_engine: Engine,
    /// Whether a `.vm` has made the prompt name the engine.
    ///
    /// The default prompt is untouched for sessions that never switch: `>>> ` is
    /// the documented prompt and every existing script reads it. A session that
    /// has asked the question gets the answer in the prompt from then on.
    engine_named_in_prompt: bool,
    variables: HashMap<String, Value>,
    history: ReplHistory,
    completer: ReplCompleter,
    running: bool,
    multiline_buffer: Vec<String>,
    in_multiline: bool,
    /// The debugging session: its breakpoints, its pending step, and the frame
    /// the last program stopped in. Shared with the hook the VM calls, so a
    /// `:frame` typed after the program has run reads the frame that stop left.
    debug: SharedDebugSession,
    /// The debug sub-REPL, while one is open — see [`debug_repl`].
    ///
    /// `Some` from the `.debug` that opened it until the `.back` (or the end of
    /// input) that closed it. While it is, every typed line belongs to the
    /// sub-REPL: it is dispatched by [`Repl::debug_line`] and reaches neither
    /// this session's history, nor its transcript, nor its bindings.
    debug_repl: Option<debug_repl::DebugRepl>,
    /// How output is coloured. Detected once at startup, and `forced` in
    /// tests so a colour assertion can run without a TTY.
    style: Style,
    /// The format the primary prompt is rendered from, and what `:prompt` sets.
    ///
    /// Uncoloured text: the reader paints it, because a prompt carrying escape
    /// sequences into a line editor is the editor's problem to measure, not
    /// something to hand it raw.
    prompt_format: String,
    /// The file `.reload` re-runs, or `None` until a `:load` or `:run` names one.
    last_file: Option<LastFile>,
    /// Where this session resolves relative file arguments.
    ///
    /// Session state rather than process state: `.cd` moves the session, not
    /// the interpreter, so a relative path in `:load`, `:save`, `:run`,
    /// `:restore` or `.export` means the same thing at every prompt after it.
    cwd: PathBuf,
    /// Whether each entered source line is formatted before it runs.
    ///
    /// A session preference rather than session state: `:reset` forgets the
    /// bindings, and a user who turned formatting on did not ask to have it
    /// turned off by a reset.
    format_on_entry: bool,
    /// Whether each evaluated line carries its execution duration.
    ///
    /// A session preference like [`Self::format_on_entry`]: `:reset` forgets the
    /// bindings, and a user who turned timing on did not ask to have it turned
    /// off by a reset.
    timing: bool,
    /// Where each name this session bound was written, for `.type` and `.which`.
    ///
    /// The VM knows *that* a name is bound and the session knows *where* it was
    /// typed, and neither knew the other's half: `:inspect x` printed the value
    /// and its kind and nothing about the line three prompts ago that made it.
    definitions: HashMap<String, Definition>,
    /// Every line this session ran and everything it said, which is what
    /// `.export` writes and what the terminal is not.
    ///
    /// The history is not this and cannot be: it holds every line *typed*,
    /// commands included, and holds no output at all. Sharing a session meant
    /// copy-pasting scrollback — prompts, colour and banner included — because
    /// this was the only record there was.
    transcript: Transcript,
    /// What the line just run said, before it is printed.
    ///
    /// Held between the VM printing it and the session recording it, because the
    /// VM prints `say` output itself ([`Vm::run`]) and the session needs the same
    /// lines as text. Cleared at the start of every line, so a line that failed to
    /// parse — and so never reached the VM — cannot inherit the last one's output.
    last_output: Vec<String>,
    /// Which step of [`TUTORIAL`] this session is on, or `None` when it is not
    /// in the tour at all.
    ///
    /// `Option` rather than an index that means "step one": `.hint` outside a
    /// tour has to say so, and an index cannot tell "on step one" from "not in
    /// the tour".
    tutorial_step: Option<usize>,
    /// What this session has run since it entered that step, so a step whose
    /// snippet is several programs can still be recognised as it is typed.
    ///
    /// `set name to "World"` and `say name` are each a whole program, and a
    /// session runs each as it is typed — so neither of them is step one of the
    /// tour, and the two of them together are.
    tutorial_typed: Vec<String>,
    /// The user's own command shortcuts: a name to the command text it stands
    /// for. Session state, not language state — the language has no word for
    /// either half, which is why they live here rather than in the VM.
    aliases: HashMap<String, String>,
    /// The named sequences this session has recorded, each a list of the lines
    /// between `.macro start <name>` and `.macro`.
    macros: HashMap<String, Vec<String>>,
    /// The macro being recorded, while one is: its name and the lines so far.
    ///
    /// `Option` rather than an empty list under a sentinel name because "not
    /// recording" is a state the stop command has to report, and a session whose
    /// recording was reset would otherwise stop a recording that is not there.
    macro_recording: Option<(String, Vec<String>)>,
    /// The named snapshots this session has taken, in creation order.
    ///
    /// A vector rather than a map because `.sessions` promises creation order,
    /// and a map's iteration order is not a result.
    checkpoints: Vec<Checkpoint>,
    /// The labels `:session <name>` has given the sessions in this process,
    /// in the order they were first used.
    ///
    /// A label names a sitting rather than a checkpoint, so it is kept apart
    /// from `checkpoints` and is not forgotten by `:reset`: the listing is what
    /// makes a week's worth of sessions able to be told apart.
    session_labels: Vec<String>,
    /// Which checkpoint was most recently saved or restored, for `.sessions`.
    current_checkpoint: Option<String>,
    /// The states `.undo` can walk back to, oldest first.
    undo_stack: VecDeque<UndoStep>,
    /// The states `.redo` can walk forward to, oldest first.
    redo_stack: VecDeque<UndoStep>,
    /// The per-line timings the last multiline block left behind, if one has
    /// run. A single line has one figure and `.time` already answers that
    /// question; `.profile` is about the block.
    last_profile: Option<weight::BlockProfile>,
}

/// `path` as a session rooted at `dir` means it: a leading `~` expanded, an
/// absolute path unchanged, a relative one under `dir`.
///
/// Shared with the debug sub-REPL so `.debug <file>` reads exactly where
/// `:load` would, including the home-directory shorthand.
fn resolve_path_against(dir: &Path, path: &str) -> PathBuf {
    let path = Repl::expand_tilde_with_home(path, Repl::home_directory().as_deref());
    if path.is_absolute() {
        path
    } else {
        dir.join(path)
    }
}

/// Adds the shape label of every record and object reachable from `value` to
/// `shapes`, keyed by the rendered row so two equal shapes are one row.
///
/// Lists are walked because a record inside a list is still a shape the session
/// holds. The label names the field order the value carries, which is the order
/// `say` prints, so two records with the same fields in a different order are
/// two shapes rather than one.
fn collect_shape_labels(value: &Value, vm: &Vm, shapes: &mut BTreeMap<String, String>) {
    // An explicit worklist rather than recursion: a session can build a list
    // deeper than the call stack, and `.types` has to describe it rather than
    // overflow looking at it.
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value.kind_ref() {
            Some(ValueKind::Record(fields)) => {
                let label = format!(
                    "record {{{}}}",
                    fields
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                shapes.entry(label.clone()).or_insert(label);
            }
            Some(ValueKind::Object(object))
                if crate::fiber::is_handle_marker_name(&object.name)
                    || crate::channel::is_channel_marker_value(value) =>
            {
                // A fiber or channel handle's marker object is internal
                // machinery: its opaque allocation tag is not a session shape
                // to list.
            }
            Some(ValueKind::Object(object)) => {
                let label = format!(
                    "object {} {{{}}}",
                    object.name,
                    object
                        .fields
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                let methods = vm
                    .object_type_members(&object.name)
                    .map(|(_, methods)| methods)
                    .unwrap_or_default();
                let rendered = if methods.is_empty() {
                    label.clone()
                } else {
                    format!("{} methods: {}", label, methods.join(", "))
                };
                shapes.entry(rendered.clone()).or_insert(rendered);
            }
            Some(ValueKind::List(items)) => pending.extend(items.iter()),
            _ => {}
        }
    }
}

impl Repl {
    pub fn new() -> Self {
        // A new session starts with no readers: any handle an earlier session
        // on this thread opened is not a reader this session can name.
        crate::stream::reset();
        crate::window::reset();
        Self {
            vm: Vm::new(),
            engine: Engine::Walker,
            last_engine: Engine::Walker,
            engine_named_in_prompt: false,
            variables: HashMap::new(),
            history: ReplHistory::new(HISTORY_LIMIT),
            completer: ReplCompleter::new(),
            running: true,
            multiline_buffer: Vec::new(),
            in_multiline: false,
            debug: DebugSession::shared(),
            debug_repl: None,
            style: Style::detect(),
            prompt_format: DEFAULT_PROMPT.to_string(),
            last_file: None,
            cwd: Self::process_directory(),
            format_on_entry: false,
            timing: false,
            definitions: HashMap::new(),
            transcript: Transcript::new(),
            last_output: Vec::new(),
            tutorial_step: None,
            tutorial_typed: Vec::new(),
            aliases: HashMap::new(),
            macros: HashMap::new(),
            macro_recording: None,
            checkpoints: Vec::new(),
            session_labels: Vec::new(),
            current_checkpoint: None,
            undo_stack: VecDeque::new(),
            redo_stack: VecDeque::new(),
            last_profile: None,
        }
    }

    /// Completes `word` against the session: the language's own keywords and
    /// builtins, the REPL's commands, and every name this session has bound.
    pub fn complete(&self, word: &str) -> Vec<String> {
        self.completer.complete_with(word, &self.completion_names())
    }

    /// What TAB offers for the path argument at `pos`, resolved against the
    /// session directory — the same place `:load` and its siblings read.
    pub fn path_completion(&self, line: &str, pos: usize) -> Option<(usize, Vec<String>)> {
        self.completer.complete_path(&self.cwd, line, pos)
    }

    /// Every name a completion could offer from the live session: the REPL's own
    /// variables, plus the VM's own bindings, which is where a `to` function and
    /// an `import`ed module's own `set` and `constant` declarations live.
    ///
    /// The `module_member` names a module's functions are published under are not
    /// here — see [`Vm::user_names`]. `MathUtils.circle_area` is what a program
    /// writes, and `MathUtils_circle_area` is only how the VM reaches it.
    fn session_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.variables.keys().cloned().collect();
        // `$_` is always a name a line may mention, even before any line has
        // succeeded: the analyzer then lets the line through and the VM reports
        // the missing value as a catchable runtime error rather than refusing
        // the program at the analyzer with "unknown variable".
        names.push("$_".to_string());
        names.extend(self.vm.user_names());
        // Inside the sub-REPL, completion and every other reader of this list
        // are the sub-REPL's: the names a line may be analysed against are
        // there plus what has already been bound on either side of `.back`.
        if let Some(debug) = &self.debug_repl {
            names.extend(debug.session_names());
        }
        names.sort();
        names.dedup();
        names
    }

    /// The names completion may offer: the session's bindings plus the commands
    /// this session itself defined.
    ///
    /// An alias is a command word, so it is carried with the canonical sigil and
    /// completed only where a command word is; a macro is replayed by name after
    /// `.macro run`, so its name is a bare word like a variable. The analyzer is
    /// given [`Repl::session_names`] instead, because neither is a language
    /// binding: a program saying `mymacro` must still be an unknown variable.
    fn completion_names(&self) -> Vec<String> {
        let mut names = self.session_names();
        names.extend(self.aliases.keys().map(|name| format!(":{name}")));
        names.extend(self.macros.keys().cloned());
        names.sort();
        names.dedup();
        names
    }

    /// Whether `code` is a program the user has not finished typing, and so wants
    /// the session to read another line before running anything.
    ///
    /// The question is asked of the tokens rather than of the last word of the
    /// line. Matching the last word got both directions wrong: `repeat 3 times`
    /// ends in `times` and `for each i from 1 to 10` ends in `10`, so real blocks
    /// were run half-written, while a stray `end` matched and captured every line
    /// after it.
    ///
    /// A line the lexer cannot read is treated as finished. It is a line the user
    /// is going to retype, and waiting for an `end` that will never balance it
    /// would hang the session on it.
    fn needs_continuation(code: &str) -> bool {
        match Lexer::tokenize(code) {
            Ok(tokens) => open_block_depth(&tokens) > 0,
            Err(_) => false,
        }
    }

    pub fn run(&mut self) {
        // The wordmark, then the greeting. Painted once, never redrawn.
        let mut out = std::io::stdout();
        if let Err(e) = banner::print_banner(&mut out, &self.style) {
            eprintln!("Warning: could not print banner: {}", e);
        }
        if let Err(e) = banner::print_greeting(&mut out, &self.style) {
            eprintln!("Warning: could not print greeting: {}", e);
        }

        let names: SessionNames = Rc::new(RefCell::new(Vec::new()));
        let dir: editor::SessionDir = Rc::new(RefCell::new(self.cwd.clone()));
        let mut source =
            editor::line_source_with_dir(Rc::clone(&names), Rc::clone(&dir), self.style);
        self.restore_history(&*source);
        let end = self.session_loop_with_dir(&mut *source, &names, &dir);
        if let Err(error) = source.flush_history() {
            eprintln!(
                "{}",
                self.style.paint(
                    Paint::Error,
                    &format!("Warning: could not save history: {}", error)
                )
            );
        }

        println!("{}", self.style.paint(Paint::Heading, farewell(end)));
    }

    /// Reads back what a previous session left behind, so `:history` answers
    /// about the lines this one can actually walk back to.
    ///
    /// The lines come from the line source rather than from re-reading its file:
    /// the editor's history file is *its* format, and reading it as one line per
    /// entry would put its version header in front of the user as if they had
    /// typed it.
    fn restore_history(&mut self, source: &dyn LineSource) {
        for line in source.history() {
            self.history.push(line);
        }
    }

    /// The read-evaluate-print loop, over whatever is reading the lines.
    ///
    /// Nothing here knows about terminals: the interrupt that abandons a line,
    /// the end of input that ends the session and the failed read that ends it
    /// early all arrive as a [`Line`], which is what lets a test drive all three
    /// without one.
    pub fn session_loop<S: LineSource + ?Sized>(
        &mut self,
        source: &mut S,
        names: &SessionNames,
    ) -> SessionEnd {
        let dir: editor::SessionDir = Rc::new(RefCell::new(self.cwd.clone()));
        self.session_loop_with_dir(source, names, &dir)
    }

    /// [`session_loop`](Self::session_loop) with the directory TAB completes
    /// against shared with the editor, so `.cd` moves what the next prompt
    /// offers along with what the next relative file argument means.
    pub fn session_loop_with_dir<S: LineSource + ?Sized>(
        &mut self,
        source: &mut S,
        names: &SessionNames,
        dir: &editor::SessionDir,
    ) -> SessionEnd {
        loop {
            if !self.running {
                return SessionEnd::Quit;
            }

            let prompt = self.prompt_for_next_line();

            // The editor completes against the names the session has bound and
            // the commands it has defined, and it cannot be lent them while they
            // are being borrowed to read a line, so it is given a snapshot
            // refreshed here. The directory is refreshed alongside them: a
            // `.cd` on the previous line moved where a relative path points.
            *names.borrow_mut() = self.completion_names();
            *dir.borrow_mut() = self.cwd.clone();

            // The prompt and the line being typed are painted by the source, not
            // by this loop, so a `:theme` that changed `self.style` on the
            // previous line has to be handed over before the next read. Updating
            // it here, every line, is what makes the switch immediate rather
            // than something the next session inherits.
            source.set_style(self.style);

            let line = match source.read_line(&prompt) {
                Ok(Line::Text(text)) => text,
                // Ctrl-C throws away the line being written, not the session.
                Ok(Line::Interrupted) => continue,
                Ok(Line::Eof) => {
                    // A block the sub-REPL was holding is the sub-REPL's to
                    // report: the parent's buffer never saw it.
                    if let Some(debug) = self.debug_repl.as_mut() {
                        for answer in debug.report_unclosed_block() {
                            println!("{}", answer);
                        }
                    }
                    self.report_unclosed_block();
                    return SessionEnd::Eof;
                }
                Err(_) => return SessionEnd::InputError,
            };

            // The newline a reader stopped at is not part of the line, and
            // everything below treats the line as if it were not there: what is
            // recorded, what is dispatched as a command, and what is run as
            // Redblue. Left on, it is invisible for source — `trim` eats it — and
            // fatal for a `:prompt` whose argument *is* display text, because the
            // format then ends in a newline and every prompt after it prints a
            // blank line of its own. Stripped here rather than trusted away, so
            // this holds for any source; only the trailing `\r\n` goes, because a
            // trailing space is part of a prompt and must survive.
            let line = line.trim_end_matches(['\r', '\n']);

            let input = line.trim();
            if input.is_empty() {
                continue;
            }

            // Inside the debug sub-REPL every line — command or code, buffered
            // or run whole — belongs to the sub-session and is dispatched by
            // it. It is taken before the history push below for exactly that
            // reason: what was typed at a `debug>` prompt was typed into the
            // sub-REPL, and a `:history` on the far side of `.back` listing it
            // would be claiming the parent session ran lines it never saw.
            if self.debug_repl.is_some() {
                for answer in self.debug_line(input) {
                    println!("{}", answer);
                }
                continue;
            }

            // Commands are dispatched from the line as it was typed rather than
            // from its trimmed form, because `:prompt rb> ` ends in a space and
            // that space is the command's argument. Every other command trims
            // what it is given, so nothing else can tell the difference.
            let typed = line.trim_start();

            // Recorded the way it is dispatched, because that is what `!!` hands
            // back: the history entry for `:prompt rb> ` is run again as a
            // command, and recorded trimmed it would come back as `:prompt rb>`
            // and silently drop the space out of the prompt. Only the commands
            // whose argument *is* display text are recorded with their trailing
            // whitespace; everything else is recorded trimmed, so a stray space
            // at the end of a line does not reach the history file either.
            let recorded = if ReplCommand::keeps_argument_whitespace(typed) {
                typed
            } else {
                input
            };
            self.history.push(recorded.to_string());

            // A line typed while a macro is being recorded is part of that macro,
            // with one exception: the `.macro` that stops the recording is the
            // control, not the content. The start command is not here because the
            // recording does not exist until that command is dispatched below.
            if self.macro_recording.is_some() && !Self::is_macro_stop(input) {
                let at_limit = self
                    .macro_recording
                    .as_ref()
                    .is_some_and(|(_, lines)| lines.len() >= MAX_MACRO_LINES);
                if at_limit {
                    let name = self
                        .macro_recording
                        .as_ref()
                        .map(|(name, _)| name.clone())
                        .unwrap_or_default();
                    println!(
                        "{}",
                        self.style.paint(
                            Paint::Error,
                            &format!(
                                "Error: macro '{name}' reached the maximum of \
                                 {MAX_MACRO_LINES} lines; recording stopped and \
                                 the macro stored."
                            )
                        )
                    );
                    let _ = self.stop_macro();
                } else if let Some((_, lines)) = self.macro_recording.as_mut() {
                    lines.push(recorded.to_string());
                }
            }

            // `!!` is a line like any other as far as the history is concerned —
            // it was typed, and `:history` should show it — but what runs is the
            // line before it, dispatched the same way, so `!!` over a command
            // repeats the command rather than trying to evaluate `:vars` as
            // Redblue.
            let expanded = if input == REPEAT {
                match self.repeat() {
                    Ok(previous) => previous,
                    Err(message) => {
                        println!("{}", self.style.paint(Paint::Error, &message));
                        continue;
                    }
                }
            } else {
                input.to_string()
            };

            let dispatched = if input == REPEAT { &expanded } else { typed };
            let alias_target = match self.expand_alias_line(dispatched) {
                Ok(target) => target,
                Err(message) => {
                    println!("{}", self.style.paint(Paint::Error, &message));
                    continue;
                }
            };
            let command_line = alias_target.as_deref().unwrap_or(dispatched);
            if self.handle_command(command_line) {
                continue;
            }

            self.execute_line(&expanded);
        }
    }

    /// The prompt the next line is read at, as plain text the reader paints.
    ///
    /// Two shapes, and the second is numbered: inside a block, `... 2` says this
    /// is line 2 of the block and `... 3` says line 3. A block the user pasted
    /// from a file, or a traceback quoting line
    /// 17 of one, is only readable if the session's own lines are numbered to
    /// match. The number is the line about to be typed, so it never skips one and
    /// never repeats one.
    ///
    /// Both shapes end in a space, because what is typed lands right after the
    /// prompt: the primary one does, and a continuation that ran into the digits
    /// without a gap put the first character a user types against them.
    fn prompt_for_next_line(&self) -> String {
        // The sub-REPL's prompt, while one is open: the block numbering is its
        // own, because the block is its own — `... 2` inside a sub-REPL says
        // line 2 of the block being typed there, not of any parent buffer.
        if let Some(debug) = &self.debug_repl {
            return debug.prompt();
        }
        if self.in_multiline {
            return format!("... {} ", self.multiline_buffer.len() + 1);
        }
        self.render_prompt_format()
    }

    /// What a bare `:prompt` prints: the prompt the next line would be read at.
    ///
    /// The answer comes from [`Self::prompt_for_next_line`], so it is the same
    /// prompt the reader is about to show — the numbered continuation prompt
    /// while a block is open, and the sub-REPL's prompt while one is. It is the
    /// rendered text rather than the format string, because that is what the
    /// user sees at every line. A format with `{version}` in it still answers
    /// with the version it is filling in, which is the question "what is my
    /// prompt?" rather than "what did I type to set it?".
    fn prompt_answer(&self) -> String {
        self.prompt_for_next_line()
    }

    /// The user's prompt format with its placeholders filled in.
    ///
    /// Filled by substitution rather than by a formatting library so the whole
    /// surface is the closed set [`PROMPT_PLACEHOLDERS`] — a prompt cannot depend
    /// on anything a format string can reach that this cannot.
    ///
    /// Three passes over a format [`check_prompt_format`] has already bounded to
    /// [`MAX_PROMPT_BYTES`], once per line read. The bound is why that is cheap:
    /// without it, a single `:prompt` line would make every prompt after it
    /// allocate whatever the user had typed, forever.
    fn render_prompt_format(&self) -> String {
        let rendered = self
            .prompt_format
            .replace("{engine}", self.engine.label())
            .replace("{version}", banner::VERSION)
            .replace("{history}", &self.history.len().to_string());
        if self.engine_named_in_prompt && !self.prompt_format.contains("{engine}") {
            format!("{} {}", self.engine.label(), rendered)
        } else {
            rendered
        }
    }

    /// Sets the prompt from a `:prompt` format string, or restores
    /// [`DEFAULT_PROMPT`] when given no argument — the shape `:prompt none`
    /// uses, while a bare `:prompt` asks [`Self::prompt_answer`] instead.
    ///
    /// The format is checked before it is stored, so a format string that would
    /// print `{nope}` at the user — or one big enough to be printed at them a
    /// thousand times — never becomes the prompt. The session keeps the one it
    /// had, and says which placeholder it did not know or how long the format was.
    fn set_prompt_format(&mut self, argument: Option<&str>) -> Result<(), String> {
        match argument {
            None => {
                self.prompt_format = DEFAULT_PROMPT.to_string();
                Ok(())
            }
            Some(format) => {
                check_prompt_format(format)?;
                self.prompt_format = format.to_string();
                Ok(())
            }
        }
    }

    /// The line `!!` repeats: the last line typed that was not itself `!!`.
    ///
    /// Skipping the repeats is what keeps `!!` usable more than once: a second
    /// `!!` has to reach the same line the first one did, not the `!!` that
    /// reached it.
    fn repeat_target(&self) -> Option<&str> {
        (0..self.history.len())
            .rev()
            .filter_map(|index| self.history.get(index).map(String::as_str))
            .find(|line| !line.trim().is_empty() && line.trim() != REPEAT)
    }

    /// The line `!!` should run, or the message saying there is none.
    ///
    /// An `Err` rather than a default: a session whose first line is `!!` has
    /// nothing to repeat, and reporting that is the only honest answer. An index
    /// into an empty history would panic, and repeating nothing would look like a
    /// command that ran and printed nothing.
    fn repeat(&self) -> Result<String, String> {
        self.repeat_target().map(str::to_string).ok_or_else(|| {
            format!(
                "Error: '{REPEAT}' has nothing to repeat: it is the first line of \
                 this session's history."
            )
        })
    }

    /// Whether `input` is the `.macro` (or `.macro stop`) that ends a recording.
    ///
    /// Asked before the line is put in the macro, so a macro cannot contain the
    /// command that stopped it being written.
    fn is_macro_stop(input: &str) -> bool {
        match ReplCommand::parse(input) {
            ReplCommand::Macro(None) => true,
            ReplCommand::Macro(Some(argument)) => argument.trim().eq_ignore_ascii_case("stop"),
            _ => false,
        }
    }

    /// A command text's first word without its sigil, and the rest after it.
    ///
    /// Used both to find the alias a value names and to keep the argument the
    /// value carried, so a shortcut can stand for `:load file.rb` and not only
    /// for a command with no argument.
    fn alias_words(value: &str) -> (&str, &str) {
        let value = value.trim_start();
        let (word, rest) = match value.split_once(char::is_whitespace) {
            Some((word, rest)) => (word, rest.trim_start()),
            None => (value, ""),
        };
        (word.strip_prefix(commands::SIGILS).unwrap_or(word), rest)
    }

    /// Whether defining `name` as `value` would close a loop of aliases.
    ///
    /// Checked at definition time rather than only at dispatch, because the
    /// second half of `a -> b`, `b -> a` is the moment the user can be told the
    /// two names have no command between them. Dispatch still guards the walk,
    /// since a file or an older session may carry a loop this session never saw
    /// being defined.
    fn alias_cycle(&self, name: &str, value: &str) -> bool {
        let mut current = Self::alias_words(value).0.to_string();
        let mut seen = HashSet::new();
        loop {
            if current == name {
                return true;
            }
            if !seen.insert(current.clone()) {
                return true;
            }
            match self.aliases.get(&current) {
                Some(next) => current = Self::alias_words(next).0.to_string(),
                None => return false,
            }
        }
    }

    /// Follows `name` through any aliases it names, returning the command text at
    /// the end of the chain.
    ///
    /// One level is not enough: `.alias b :vars` then `.alias a b` is a shortcut
    /// to a shortcut, and `a` has to reach `vars`. `seen` is the guard that makes
    /// a loop an error rather than a hang.
    fn resolve_alias(&self, name: &str, seen: &mut HashSet<String>) -> Result<String, String> {
        if !seen.insert(name.to_string()) {
            return Err(format!(
                "Error: the aliases form a cycle at '{name}'; no command is reached."
            ));
        }
        let value = self
            .aliases
            .get(name)
            .ok_or_else(|| format!("Error: '{name}' is not an alias this session holds."))?;
        let (word, rest) = Self::alias_words(value);
        if self.aliases.contains_key(word) {
            let resolved = self.resolve_alias(word, seen)?;
            Ok(if rest.is_empty() {
                resolved
            } else {
                format!("{resolved} {rest}")
            })
        } else {
            Ok(value.clone())
        }
    }

    /// Puts the canonical sigil in front of a command word that was written
    /// without one, so a bare alias target reaches the command table.
    fn with_command_sigil(text: &str) -> String {
        let text = text.trim_start();
        let (word, _) = match text.split_once(char::is_whitespace) {
            Some((word, rest)) => (word, rest),
            None => (text, ""),
        };
        if word.starts_with(commands::SIGILS) {
            return text.to_string();
        }
        if ReplCommand::bare_names().iter().any(|name| name == word) {
            format!(":{text}")
        } else {
            text.to_string()
        }
    }

    /// The command a line names through the user's aliases, or `None` when the
    /// line is not an alias.
    ///
    /// A line with a sigil may carry an argument after the alias (`:ll extra`);
    /// a line without one is an alias only when the whole line is the name, so a
    /// source line beginning with a name that happens to be an alias — `ll + 1`
    /// — is still source and not a command.
    fn expand_alias_line(&self, input: &str) -> Result<Option<String>, String> {
        let input = input.trim();
        if input.is_empty() {
            return Ok(None);
        }
        let (word, rest) = match input.split_once(char::is_whitespace) {
            Some((word, rest)) => (word, rest.trim_start()),
            None => (input, ""),
        };
        let has_sigil = word.starts_with(commands::SIGILS);
        let name = word.strip_prefix(commands::SIGILS).unwrap_or(word);
        if !self.aliases.contains_key(name) {
            return Ok(None);
        }
        if !has_sigil && !rest.is_empty() {
            return Ok(None);
        }
        let mut seen = HashSet::new();
        let resolved = self.resolve_alias(name, &mut seen)?;
        let expanded = if rest.is_empty() {
            resolved
        } else {
            format!("{resolved} {rest}")
        };
        Ok(Some(Self::with_command_sigil(&expanded)))
    }

    /// Defines a shortcut from `<name> <command>`, or says why it will not.
    ///
    /// A name that is already a built-in command is refused rather than allowed
    /// to shadow it: `:help` would then name a word that means something else,
    /// and every existing script of the user's hands would change meaning. A
    /// redefinition of the session's own alias is allowed, because that is how a
    /// shortcut is corrected.
    fn define_alias(&mut self, argument: &str) -> Result<(), String> {
        self.define_shortcut(".alias", "alias", "aliases", argument)
    }

    /// The shared body of `:alias` and `:bind`: one name, one command text, and
    /// one table.
    ///
    /// `command` and `noun` are the words the refusal uses, so a bad `:bind` is
    /// not answered with a sentence about `.alias`. Both commands write the same
    /// table because both are a name for a command; only `:bind` checks the
    /// target exists before the name is stored.
    fn define_shortcut(
        &mut self,
        command: &str,
        noun: &str,
        plural: &str,
        argument: &str,
    ) -> Result<(), String> {
        let argument = argument.trim();
        let (name, value) = match argument.split_once(char::is_whitespace) {
            Some((name, value)) => (name, value.trim()),
            None => {
                return Err(format!(
                    "Error: {command} needs a name and the command it stands for. \
                     Usage: {command} <name> <command>"
                ))
            }
        };
        let name = name.strip_prefix(commands::SIGILS).unwrap_or(name);
        if name.is_empty() || name.contains([':', '.']) {
            return Err(format!(
                "Error: '{name}' is not a usable {noun} name. \
                 Usage: {command} <name> <command>"
            ));
        }
        if value.is_empty() {
            return Err(format!(
                "Error: {command} needs the command the name stands for. \
                 Usage: {command} <name> <command>"
            ));
        }
        self.store_shortcut(command, noun, plural, name, value, value)
    }

    /// Stores a shortcut once its name and target are known.
    ///
    /// `cycle_value` is the target as the user wrote it, which is what the cycle
    /// check walks; `stored_value` is what the table keeps. For `:alias` they are
    /// the same text. For `:bind` the target has already been resolved to the
    /// command it reaches, so a later `:alias` of the same name cannot silently
    /// change what the key runs.
    fn store_shortcut(
        &mut self,
        command: &str,
        noun: &str,
        plural: &str,
        name: &str,
        cycle_value: &str,
        stored_value: &str,
    ) -> Result<(), String> {
        // The cycle is checked before the collision because a name can be both:
        // `b` is the built-in short form of `:break`, and `.alias a b` followed
        // by `.alias b a` is a loop first. Naming the loop is the answer that
        // tells the user what to change; naming the collision would suggest a
        // different name fixes it, which it does not.
        if self.alias_cycle(name, cycle_value) {
            return Err(format!(
                "Error: {command} {name} {cycle_value} would create a cycle of {plural}; \
                 no command is reached."
            ));
        }
        if ReplCommand::bare_names()
            .iter()
            .any(|builtin| builtin.eq_ignore_ascii_case(name))
        {
            return Err(format!(
                "Error: '{name}' is already a built-in command; {plural} may not \
                 shadow it. Pick another name."
            ));
        }
        if !self.aliases.contains_key(name) && self.aliases.len() >= MAX_ALIASES {
            return Err(format!(
                "Error: this session already holds the maximum of {MAX_ALIASES} \
                 {plural}; no new {noun} can be added."
            ));
        }
        self.aliases
            .insert(name.to_string(), stored_value.to_string());
        Ok(())
    }

    /// Defines a key from `<key> <command>`, refusing a target that is not a
    /// command and a key that would rebind itself.
    ///
    /// The target check happens here, before the key is stored, so a typo is
    /// reported on the line that made it rather than the next time the key is
    /// pressed. `:alias` stays permissive because it allows a forward reference
    /// to another shortcut; a key is a direct name for a command.
    fn define_binding(&mut self, argument: &str) -> Result<(), String> {
        // Only the leading whitespace is dropped here: a key followed by
        // whitespace and nothing else is a key missing its command, and the
        // refusal should say which half is missing rather than "a key and the
        // command it runs" for a key that was in fact given.
        let argument = argument.trim_start();
        if argument.is_empty() {
            return Err("Error: :bind needs a key and the command it runs. \
                 Usage: :bind <key> <command>"
                .to_string());
        }
        let (key, value) = match argument.split_once(char::is_whitespace) {
            Some((key, value)) => (key, value.trim()),
            None => {
                return Err("Error: :bind needs the command the key runs. \
                     Usage: :bind <key> <command>"
                    .to_string())
            }
        };
        let key = key.strip_prefix(commands::SIGILS).unwrap_or(key);
        // A key is typed as a bare word at the prompt, so it has to begin with
        // an alphanumeric and carry no sigil, shell escape, or whitespace. A
        // leading `!` in particular belongs to the host-shell escape and would
        // otherwise be unreachable as a key or hijack `!<command>`.
        let usable_key = key.starts_with(char::is_alphanumeric)
            && !key.contains([':', '.', '!'])
            && !key.contains(char::is_whitespace);
        if !usable_key {
            return Err(format!(
                "Error: '{key}' is not a usable key. Usage: :bind <key> <command>"
            ));
        }
        if value.is_empty() {
            return Err(
                "Error: :bind needs the command the key runs. Usage: :bind <key> <command>"
                    .to_string(),
            );
        }
        if Self::alias_words(value).0 == key {
            return Err(format!("Error: a key cannot be bound to itself: '{key}'."));
        }
        let resolved = self.validate_binding_target(key, value)?;
        self.store_shortcut(":bind", "binding", "bindings", key, value, &resolved)
    }

    /// Refuses a `:bind` target that does not name a command, and returns the
    /// command text the target actually reaches.
    ///
    /// The target may be another shortcut, so it is resolved first; then the
    /// command table is asked. `Unknown` and `NotACommand` are the two ways a
    /// target can fail to be a command. A command missing its argument is still
    /// a command — the key runs it and gets the same usage line any typing of it
    /// would. A target that is itself `:bind` or `:alias` naming this key is
    /// refused too: such a key would redefine itself when pressed instead of
    /// running a command.
    fn validate_binding_target(&self, key: &str, value: &str) -> Result<String, String> {
        let (word, rest) = Self::alias_words(value);
        let resolved = if self.aliases.contains_key(word) {
            let mut seen = HashSet::new();
            let resolved = self.resolve_alias(word, &mut seen)?;
            if rest.is_empty() {
                resolved
            } else {
                format!("{resolved} {rest}")
            }
        } else {
            value.to_string()
        };
        let command_line = Self::with_command_sigil(&resolved);
        match ReplCommand::parse(&command_line) {
            ReplCommand::Unknown(word) => Err(format!(
                "Error: :bind cannot bind '{key}' to unknown command '{word}'."
            )),
            ReplCommand::NotACommand => Err(format!(
                "Error: :bind cannot bind '{key}' to '{value}'; it is not a command."
            )),
            ReplCommand::Bind(Some(argument)) | ReplCommand::Alias(Some(argument)) => {
                if Self::alias_words(&argument).0 == key {
                    return Err(format!(
                        "Error: a key cannot be bound to a command that rebinds it: '{key}'."
                    ));
                }
                Ok(resolved)
            }
            _ => Ok(resolved),
        }
    }

    /// The `.alias` command: define one, or list the ones this session holds.
    fn alias_command(&mut self, argument: Option<&str>) {
        let Some(argument) = argument else {
            self.print_aliases();
            return;
        };
        if let Err(message) = self.define_alias(argument) {
            println!("{}", self.style.paint(Paint::Error, &message));
        }
    }

    /// The `:bind` command: bind a key, or list the bindings this session holds.
    fn bind_command(&mut self, argument: Option<&str>) {
        let Some(argument) = argument else {
            self.print_bindings();
            return;
        };
        if let Err(message) = self.define_binding(argument) {
            println!("{}", self.style.paint(Paint::Error, &message));
        }
    }

    /// The `.alias` listing: the session's shortcuts, in name order.
    fn print_aliases(&self) {
        self.print_shortcuts("Aliases:", "No aliases defined.");
    }

    /// The `:bind` listing: the same shortcut table `.alias` writes.
    fn print_bindings(&self) {
        self.print_shortcuts("Bindings:", "No bindings defined.");
    }

    /// The shared listing, in name order and naming the empty table.
    ///
    /// `:alias` and `:bind` write one table, so either command can have made any
    /// entry in it. Each command keeps its own heading and empty-table sentence,
    /// because a user who typed `.alias` or `:bind` is asking about that command
    /// and should see the wording that belongs to it.
    fn print_shortcuts(&self, heading: &str, empty: &str) {
        if self.aliases.is_empty() {
            println!("{empty}");
            return;
        }
        println!("{heading}");
        let mut shortcuts: Vec<(&String, &String)> = self.aliases.iter().collect();
        shortcuts.sort_by(|left, right| left.0.cmp(right.0));
        for (name, value) in shortcuts {
            println!("  :{} = {}", name, value);
        }
    }

    /// The `.macro` command: start, stop, list, or replay.
    ///
    /// A bare `.macro` is the stop command while a recording is in progress,
    /// which is the second half of `.macro start <name>`; with nothing being
    /// recorded there is no recording to stop and it is a usage error, not a
    /// silent success.
    fn macro_command(&mut self, argument: Option<&str>) {
        let Some(argument) = argument else {
            if let Err(message) = self.stop_macro() {
                println!("{}", self.style.paint(Paint::Error, &message));
            }
            return;
        };
        let argument = argument.trim();
        let (word, rest) = match argument.split_once(char::is_whitespace) {
            Some((word, rest)) => (word, rest.trim()),
            None => (argument, ""),
        };
        match word.to_ascii_lowercase().as_str() {
            "start" => {
                if let Err(message) = self.start_macro(rest) {
                    println!("{}", self.style.paint(Paint::Error, &message));
                }
            }
            "stop" => {
                if let Err(message) = self.stop_macro() {
                    println!("{}", self.style.paint(Paint::Error, &message));
                }
            }
            "list" | "ls" => self.print_macros(),
            "run" | "play" => {
                if rest.is_empty() {
                    println!(
                        "{}",
                        self.style.paint(
                            Paint::Error,
                            "Error: .macro run needs a macro name.                              Usage: .macro run <name>"
                        )
                    );
                } else {
                    self.run_macro(rest);
                }
            }
            _ => {
                println!(
                    "{}",
                    self.style.paint(
                        Paint::Error,
                        &format!(
                            "Error: unknown .macro subcommand '{word}'.                              Usage: .macro start <name> | .macro stop | .macro list | .macro run <name>"
                        )
                    )
                );
            }
        }
    }

    /// Starts recording `name`, or says why it will not.
    fn start_macro(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() || name.split_whitespace().count() != 1 {
            return Err(
                "Error: .macro start needs one name. Usage: .macro start <name>".to_string(),
            );
        }
        if let Some((recording, _)) = &self.macro_recording {
            return Err(format!(
                "Error: already recording macro '{recording}'; stop it with                  .macro before starting another."
            ));
        }
        if !self.macros.contains_key(name) && self.macros.len() >= MAX_MACROS {
            return Err(format!(
                "Error: this session already holds the maximum of {MAX_MACROS} macros; no new macro can be added."
            ));
        }
        self.macro_recording = Some((name.to_string(), Vec::new()));
        Ok(())
    }

    /// Stops the recording in progress, storing it under the name it was started
    /// with. A session that is not recording has nothing to stop.
    fn stop_macro(&mut self) -> Result<(), String> {
        let Some((name, lines)) = self.macro_recording.take() else {
            return Err(
                "Error: .macro is not recording. Usage: .macro start <name> |                  .macro stop | .macro list | .macro run <name>"
                    .to_string(),
            );
        };
        self.macros.insert(name, lines);
        Ok(())
    }

    /// The `.macro list` listing, in name order and naming the empty table.
    fn print_macros(&self) {
        if self.macros.is_empty() {
            println!("No macros defined.");
            return;
        }
        println!("Macros:");
        let mut macros: Vec<(&String, &Vec<String>)> = self.macros.iter().collect();
        macros.sort_by(|left, right| left.0.cmp(right.0));
        for (name, lines) in macros {
            println!("  {} ({} line(s))", name, lines.len());
        }
    }

    /// Replays a recorded macro line by line, the way the read loop would have
    /// run them.
    ///
    /// The recording in progress is set aside for the duration, so a macro run
    /// while another is being recorded does not become part of that recording.
    fn run_macro(&mut self, name: &str) {
        let Some(lines) = self.macros.get(name).cloned() else {
            println!(
                "{}",
                self.style.paint(
                    Paint::Error,
                    &format!("Error: no macro named '{name}'. Usage: .macro list")
                )
            );
            return;
        };
        let recording = self.macro_recording.take();
        for line in &lines {
            self.replay_macro_line(line);
        }
        self.macro_recording = recording;
    }

    /// One line of a macro, dispatched exactly as a typed line would be.
    fn replay_macro_line(&mut self, line: &str) {
        let input = line.trim();
        if input.is_empty() {
            return;
        }
        // The trimmed form answers "is there a line" and "is it an alias"; the
        // dispatched command keeps the trailing whitespace the recording kept,
        // for the one command whose argument is display text (`:prompt rb> `).
        let typed = line.trim_start();
        let alias_target = match self.expand_alias_line(typed) {
            Ok(target) => target,
            Err(message) => {
                println!("{}", self.style.paint(Paint::Error, &message));
                return;
            }
        };
        let command_line = alias_target.as_deref().unwrap_or(typed);
        if self.handle_command(command_line) {
            return;
        }
        self.execute_line(line);
    }

    /// Runs one command line, returning whether `input` was a command rather
    /// than Redblue source.
    ///
    /// The command table lives in [`ReplCommand::parse`]; this only dispatches
    /// what it produced. Two copies of the table meant an alias added to one was
    /// invisible to the other.
    fn handle_command(&mut self, input: &str) -> bool {
        match ReplCommand::parse(input) {
            ReplCommand::Quit => {
                self.running = false;
                true
            }
            ReplCommand::Help => {
                self.print_help();
                true
            }
            ReplCommand::Clear => {
                print!("\x1B[2J\x1B[H");
                let _ = io::stdout().flush();
                true
            }
            ReplCommand::History => {
                for i in 0..self.history.len() {
                    if let Some(entry) = self.history.get(i) {
                        println!("  {:4}  {}", i + 1, entry);
                    }
                }
                true
            }
            ReplCommand::Vars => {
                self.print_variables();
                true
            }
            ReplCommand::Functions => {
                self.print_functions();
                true
            }
            ReplCommand::Builtins => {
                self.print_builtins();
                true
            }
            ReplCommand::Modules => {
                self.print_modules();
                true
            }
            ReplCommand::Shell(command) => {
                self.run_shell(&command);
                true
            }
            ReplCommand::Pipe(command) => {
                match self.pipe_last(&command) {
                    Ok(outcome) => self.print_shell_outcome(&outcome),
                    Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
                }
                true
            }
            ReplCommand::ChangeDir(path) => {
                match self.change_directory(&path) {
                    Ok(()) => println!("{}", self.session_directory().display()),
                    Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
                }
                true
            }
            ReplCommand::PrintWorkingDirectory => {
                println!("{}", self.session_directory().display());
                true
            }
            ReplCommand::ListDirectory => {
                self.print_session_listing();
                true
            }
            ReplCommand::Load(path) => {
                self.load_file(&path);
                true
            }
            ReplCommand::Save(path) => {
                self.save_session(&path);
                true
            }
            ReplCommand::Restore(path) => {
                // The one word with two destinations: the dot spelling is the
                // in-memory checkpoint, the colon spelling is the saved file.
                // The help text states that split once, and dispatch is the
                // only place that has to know it.
                if input.trim_start().starts_with(commands::ALT_SIGIL) {
                    match self.restore_checkpoint(&path) {
                        Ok(()) => println!("Restored checkpoint '{}'.", path.trim()),
                        Err(message) => {
                            println!("{}", self.style.paint(Paint::Error, &message))
                        }
                    }
                } else {
                    self.restore_session(&path);
                }
                true
            }
            ReplCommand::Checkpoint(name) => {
                match self.create_checkpoint(&name) {
                    Ok(()) => println!("Checkpoint '{}' saved.", name.trim()),
                    Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
                }
                true
            }
            ReplCommand::Session(name) => {
                match self.label_session(&name) {
                    Ok(label) => println!("Session labelled '{}'.", label),
                    Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
                }
                true
            }
            ReplCommand::Sessions => {
                println!("{}", self.checkpoint_listing());
                true
            }
            ReplCommand::Last => {
                match self.last_result_line() {
                    Ok(line) => println!("{}", self.style.paint(Paint::Result, &line)),
                    Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
                }
                true
            }
            ReplCommand::Undo => {
                match self.undo_binding() {
                    Ok(()) => println!("Undid one change."),
                    Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
                }
                true
            }
            ReplCommand::Redo => {
                match self.redo_binding() {
                    Ok(()) => println!("Redid one change."),
                    Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
                }
                true
            }
            ReplCommand::Export(path) => {
                self.export_session(path.as_deref());
                true
            }
            ReplCommand::Reset => {
                self.reset_session();
                true
            }
            ReplCommand::Run(path) => {
                self.run_file(&path);
                true
            }
            ReplCommand::Reload => {
                self.reload_file();
                true
            }
            ReplCommand::Format(argument) => {
                self.format_command(argument.as_deref());
                true
            }
            ReplCommand::Debug(argument) => {
                for answer in self.enter_debug(&argument) {
                    println!("{}", answer);
                }
                true
            }
            ReplCommand::Watch(_)
            | ReplCommand::Stack
            | ReplCommand::Locals
            | ReplCommand::Back => {
                println!("{}", debug_repl::NO_DEBUG_SESSION);
                true
            }
            ReplCommand::Break(line) => {
                self.toggle_breakpoint(&line);
                true
            }
            ReplCommand::Breaks => {
                self.print_breakpoints();
                true
            }
            ReplCommand::Delete(line) => {
                self.delete_breakpoint(&line);
                true
            }
            ReplCommand::Step => {
                self.arm_step(StepMode::Into);
                true
            }
            ReplCommand::Next => {
                self.arm_step(StepMode::Over);
                true
            }
            ReplCommand::Continue => {
                self.resume();
                true
            }
            ReplCommand::Frame => {
                self.print_frame();
                true
            }
            ReplCommand::Inspect(name) => {
                self.inspect_value(&name);
                true
            }
            ReplCommand::Type(expression) => {
                self.print_type(&expression);
                true
            }
            ReplCommand::Env => {
                self.print_environment();
                true
            }
            ReplCommand::Types => {
                self.print_types();
                true
            }
            ReplCommand::Dir(expression) => {
                self.print_dir(&expression);
                true
            }
            ReplCommand::Typehints => {
                self.print_typehints();
                true
            }
            ReplCommand::Pretty(expression) => {
                self.print_pretty(&expression);
                true
            }
            ReplCommand::Json(expression) => {
                self.print_json(&expression);
                true
            }
            ReplCommand::Table(expression) => {
                self.print_table(&expression);
                true
            }
            ReplCommand::Doc(module) => {
                self.print_module_doc(&module);
                true
            }
            ReplCommand::Which(name) => {
                self.print_which(&name);
                true
            }
            ReplCommand::Sighelp(name) => {
                self.print_sighelp(&name);
                true
            }
            ReplCommand::Search(keyword) => {
                self.print_search(&keyword);
                true
            }
            ReplCommand::Time(expression) => {
                self.print_time(&expression);
                true
            }
            ReplCommand::Bench(expression) => {
                self.print_bench(&expression);
                true
            }
            ReplCommand::Timing(argument) => {
                self.timing_command(argument.as_deref());
                true
            }
            ReplCommand::Mem => {
                self.print_mem();
                true
            }
            ReplCommand::Profile => {
                self.print_profile();
                true
            }
            ReplCommand::Ast(expr) => {
                self.print_ast(&expr);
                true
            }
            ReplCommand::Tokens(expr) => {
                self.print_tokens(&expr);
                true
            }
            ReplCommand::Bytecode(expr) => {
                self.print_bytecode(&expr);
                true
            }
            ReplCommand::Asm(expr) => {
                self.print_asm(&expr);
                true
            }
            ReplCommand::Compare(program) => {
                self.print_compare(&program);
                true
            }
            ReplCommand::Vm(argument) => {
                self.engine_command(argument.as_deref());
                true
            }
            ReplCommand::Example => {
                self.show_examples();
                true
            }
            ReplCommand::Tutorial => {
                self.show_tutorial();
                true
            }
            ReplCommand::Hint => {
                self.show_hint();
                true
            }
            ReplCommand::Edit => {
                self.edit_buffer();
                true
            }
            ReplCommand::Themes => {
                self.print_themes();
                true
            }
            ReplCommand::Theme(name) => {
                match self.set_theme(&name) {
                    Ok(()) => println!(
                        "{}",
                        self.style
                            .paint(Paint::Heading, &format!("Theme set to {}.", name.trim()))
                    ),
                    Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
                }
                true
            }
            ReplCommand::Prompt(argument) => {
                // The whole argument, whitespace inside it included: a prompt is
                // read, not parsed, so `:prompt rb> ` must keep the space the
                // prompt ends with. Hence the command carries an `Option` and the
                // table is not the one that decides it is missing.
                match argument.as_deref() {
                    // A bare `:prompt` is the question "what is it?", not a
                    // command missing its argument. Setting it back to the
                    // default is the separate word `none`, so asking cannot
                    // silently change what the next prompt is.
                    //
                    // The restore sentinel is the exact word `none`, with no
                    // trailing display whitespace. That is also the one literal
                    // prompt this command cannot set: `:prompt none ` (with the
                    // trailing space a prompt normally carries) is display text
                    // and keeps the literal prompt `none `.
                    None => println!("{}", self.prompt_answer()),
                    Some("none") => {
                        if let Err(message) = self.set_prompt_format(None) {
                            println!("{}", self.style.paint(Paint::Error, &message));
                        }
                    }
                    Some(format) => {
                        if let Err(message) = self.set_prompt_format(Some(format)) {
                            println!("{}", self.style.paint(Paint::Error, &message));
                        }
                    }
                }
                true
            }
            ReplCommand::Alias(argument) => {
                self.alias_command(argument.as_deref());
                true
            }
            ReplCommand::Bind(argument) => {
                self.bind_command(argument.as_deref());
                true
            }
            ReplCommand::Macro(argument) => {
                self.macro_command(argument.as_deref());
                true
            }
            ReplCommand::NotACommand => false,
            ReplCommand::MissingArgument { command, usage } => {
                println!("Usage: :{} {}", command, usage);
                true
            }
            ReplCommand::Unknown(word) => {
                println!(
                    "Unknown command '{}'. Type :help for available commands.",
                    word
                );
                true
            }
        }
    }

    /// Buffers `input` and runs the buffer once it holds a whole program.
    ///
    /// A block the user opened and has not closed yet leaves the session in
    /// continuation mode; the buffer is run the moment it balances, and a line
    /// that leaves a block open is the only thing that opens continuation mode at
    /// all. That is what makes a block work whichever of its forms the user typed
    /// it in, and what stops a stray `end` from swallowing the rest of the
    /// session.
    fn execute_line(&mut self, input: &str) {
        let input = if self.format_on_entry {
            Self::format_entered_line(input)
        } else {
            input.to_string()
        };
        self.multiline_buffer.push(input);
        let buffered = self.multiline_buffer.join("\n");
        if Self::exceeds_block_limits(self.multiline_buffer.len(), buffered.len()) {
            self.report_buffered_block_too_large();
            return;
        }
        if Self::needs_continuation(&buffered) {
            self.in_multiline = true;
            return;
        }

        let code = std::mem::take(&mut self.multiline_buffer).join("\n");
        self.in_multiline = false;
        // A block is the unit `.profile` reports on, so a run that spans more
        // than one line is timed as it runs. A single line is left alone: it has
        // one figure and `.time` is the command for that.
        let profiling = code.contains('\n');
        if profiling {
            self.vm.start_line_profile();
        }
        // A failure was reported in full by the run itself, with the line that
        // failed and a caret under it; a line the user typed has nothing to add
        // to that and nowhere else to put it.
        let _ = self.execute_code(&code);
        if profiling {
            let timings = self.vm.take_line_profile().unwrap_or_default();
            self.last_profile = Some(weight::BlockProfile {
                lines: weight::source_lines(&code),
                timings,
            });
        }
    }

    /// `line` as the formatter writes it, or `line` unchanged when the formatter
    /// cannot read it.
    ///
    /// The fallback is what keeps the toggle from changing what the session
    /// accepts: a line the formatter rejects is still run exactly as it was
    /// typed, and so still fails with the same error it would with the toggle
    /// off. Formatting is a convenience, not a gate.
    fn format_entered_line(line: &str) -> String {
        match crate::formatter::format(line) {
            Ok(formatted) => formatted.trim_end_matches(['\r', '\n']).to_string(),
            Err(_) => line.to_string(),
        }
    }

    /// `.format`: formats the block the session is holding, and prints the
    /// canonical form without running any of it.
    ///
    /// An empty buffer is a no-op rather than an error: at a fresh prompt there
    /// is simply nothing to format, which is the same answer the command would
    /// give after a block was run.
    fn format_buffer(&mut self) -> Result<Option<String>, String> {
        if self.multiline_buffer.is_empty() {
            return Ok(None);
        }

        let code = self.multiline_buffer.join("\n");
        let formatted = crate::formatter::format(&code)?;
        let formatted = formatted.trim_end_matches(['\r', '\n']).to_string();
        self.multiline_buffer = formatted.lines().map(str::to_string).collect();
        Ok(Some(formatted))
    }

    /// Dispatches `.format`: no argument formats the held block, `on` and `off`
    /// set the format-on-enter preference.
    fn format_command(&mut self, argument: Option<&str>) {
        match argument {
            None => match self.format_buffer() {
                Ok(Some(formatted)) => println!("{formatted}"),
                Ok(None) => {}
                Err(error) => println!(
                    "{}",
                    self.style.paint(
                        Paint::Error,
                        &format!("Error: could not format the buffer: {error}")
                    )
                ),
            },
            Some(word) if word.eq_ignore_ascii_case("on") => {
                self.format_on_entry = true;
                println!("Format on entry: on.");
            }
            Some(word) if word.eq_ignore_ascii_case("off") => {
                self.format_on_entry = false;
                println!("Format on entry: off.");
            }
            Some(word) => println!(
                "{}",
                self.style.paint(
                    Paint::Error,
                    &format!(
                        "Error: :format takes 'on' or 'off', not '{word}'. \
                         Usage: :format [on|off]"
                    )
                )
            ),
        }
    }

    /// Dispatches `.timing`: no argument reports the preference, `on` and `off`
    /// set it, and an unknown argument is refused by name.
    fn timing_command(&mut self, argument: Option<&str>) {
        match timing_preference(argument) {
            Ok(Some(enabled)) => {
                self.timing = enabled;
                println!("Inline timing: {}.", if enabled { "on" } else { "off" });
            }
            Ok(None) => {
                println!("Inline timing: {}.", if self.timing { "on" } else { "off" });
            }
            Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
        }
    }

    /// `.reload`: runs the file the last `:load` or `:run` named, the same way
    /// that command ran it.
    ///
    /// A session that never named a file has nothing to reload, and saying so by
    /// naming `:load` is the answer: `.reload` is a shortcut through a command
    /// the user has not used yet, not a command with an empty path.
    fn reload_file(&mut self) {
        let Some(last) = self.last_file.clone() else {
            println!(
                "{}",
                self.style.paint(
                    Paint::Error,
                    "Error: .reload has nothing to reload: no file has been loaded \
                     with :load <filename> or :run <filename>."
                )
            );
            return;
        };

        match last {
            LastFile::Loaded(path) => self.load_file(&path),
            LastFile::Ran(path) => self.run_file(&path),
        }
    }

    /// Which engine this session runs source on.
    pub fn engine(&self) -> Engine {
        self.engine
    }

    /// The engine the most recent program actually ran on.
    ///
    /// A switch is session state, but a switch that silently failed to reach the
    /// run path would still look right in the prompt. This is the marker a test
    /// reads instead.
    pub fn last_engine(&self) -> Engine {
        self.last_engine
    }

    /// The name of the engine this session runs source on.
    pub fn engine_name(&self) -> &'static str {
        self.engine.label()
    }

    /// `.vm`: says which engine is in use, or switches to the one named.
    ///
    /// The choice is session state. The bindings cross with it — one direction
    /// by seeding the bytecode VM from the session, the other by adopting what
    /// that VM bound — so `.vm bytecode`, `set x to 9`, `.vm walker`, `say x`
    /// still answers 9 rather than starting again. History and the last result
    /// are engine-independent and are not touched by a switch.
    fn engine_command(&mut self, argument: Option<&str>) {
        match self.set_engine(argument) {
            Ok(()) => println!("Engine: {}", self.engine.label()),
            Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
        }
    }

    /// The state change behind `.vm`, split out so its refusals are testable.
    ///
    /// No argument is a question and changes nothing. A word that is not one of
    /// the two engines is refused with both valid words, because "Unknown
    /// command 'bytecod'" sends the user back to `:help` for a typo the command
    /// can name itself.
    fn set_engine(&mut self, argument: Option<&str>) -> Result<(), String> {
        let Some(word) = argument.map(str::trim).filter(|word| !word.is_empty()) else {
            return Ok(());
        };
        let Some(engine) = Engine::from_command_name(word) else {
            return Err(format!(
                "Error: .vm takes 'walker' or 'bytecode', not '{}'.",
                word
            ));
        };
        self.engine = engine;
        self.engine_named_in_prompt = true;
        Ok(())
    }

    /// Forgets everything the session has done: its bindings, its last result,
    /// and any block it is halfway through typing.
    ///
    /// The block is the half that is easy to leave out. `:reset` used to replace
    /// the VM and clear `variables` and nothing else, so `repeat 3 times` then
    /// `:reset` left the session in continuation mode with that line still
    /// buffered: the next line was appended to a block nobody was typing any
    /// more, so `say "hi"` waited for an `end` that was never coming and never
    /// ran. A session that has been reset is a session at a prompt, so the buffer
    /// goes with the bindings.
    ///
    /// The recorded definitions go with them, and that half was just as visible.
    /// They are a map from a name to the line that bound it, and a name a reset
    /// session no longer holds was still reported by `.which` as a session
    /// binding at `<session>:3` — a span pointing at a line of a session that had
    /// been thrown away, quoted at that. A reset forgets what it was; a `.which`
    /// that disagrees with it is worse than the stale binding it used to report,
    /// because it is a wrong answer rather than an absence.
    ///
    /// The history is left alone: it is the record of what was typed, and a reset
    /// is not a new session in the sense that the earlier lines were never typed.
    ///
    /// So is the tour, though, and that is the newer half of the same question. A
    /// step is taken by running its snippet and a snippet needs the bindings the
    /// step before it bound, so a session that has been reset mid-tour is a
    /// session holding a hint for a step of a program it no longer has: `set name
    /// to "World"`, `:reset`, and `:hint` answers as though `name` were about to
    /// be asked for. A reset forgets what it was, and where in the tour it was is
    /// part of what it was.
    fn reset_session(&mut self) {
        self.vm = Vm::new();
        // Readers the old session opened are OS handles in this thread's
        // table: a reset releases them, so a session that opened readers and
        // never closed them does not fill the 64-slot table for the next one.
        crate::stream::reset();
        crate::window::reset();
        self.engine = Engine::Walker;
        self.last_engine = Engine::Walker;
        self.engine_named_in_prompt = false;
        self.variables.clear();
        // A reset forgets the last value, and `$_` names it: leaving the alias
        // in the fresh VM would be a view of a value the session no longer has.
        self.sync_last_result_binding();
        self.definitions.clear();
        self.last_file = None;
        self.cwd = Self::process_directory();
        self.multiline_buffer.clear();
        self.in_multiline = false;
        self.tutorial_step = None;
        self.tutorial_typed.clear();
        // A reset forgets the checkpoints and the undo history too: a checkpoint
        // of bindings the session no longer has would restore a state the reset
        // was asked to remove.
        self.checkpoints.clear();
        self.current_checkpoint = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        // The transcript with them: an export of a session that had forgotten the
        // lines it ran would claim a session that no longer exists ran them.
        self.transcript.clear();
        println!("REPL state reset.");
    }

    /// Captures the state every binding command can change, and the session
    /// state a checkpoint promises to restore with it.
    fn snapshot_state(&self) -> SessionSnapshot {
        let (locals, globals) = self.vm.current_bindings();
        SessionSnapshot {
            globals: globals.clone(),
            locals: locals.to_vec(),
            context: self.vm.call_context().clone(),
            variables: self.variables.clone(),
            definitions: self.definitions.clone(),
            aliases: self.aliases.clone(),
            macros: self.macros.clone(),
            macro_recording: self.macro_recording.clone(),
            tutorial_step: self.tutorial_step,
            tutorial_typed: self.tutorial_typed.clone(),
            last_file: self.last_file.clone(),
            cwd: self.cwd.clone(),
            format_on_entry: self.format_on_entry,
            timing: self.timing,
            transcript: self.transcript.clone(),
        }
    }

    /// Whether two snapshots differ in anything a user can read as a binding.
    ///
    /// The context is left out on purpose: it changes only alongside a name in
    /// `globals` (an import publishes one), and comparing the syntax trees it
    /// holds would make every compare walk a module's whole program.
    fn bindings_changed(before: &SessionSnapshot, after: &SessionSnapshot) -> bool {
        before.globals != after.globals
            || before.locals != after.locals
            || before.variables != after.variables
            || before.definitions != after.definitions
    }

    /// Puts the bindings, last result and definitions of `snapshot` back.
    fn apply_bindings(&mut self, snapshot: &SessionSnapshot) {
        self.vm
            .observe_bindings(&snapshot.locals, &snapshot.globals);
        self.vm.observe_context(&snapshot.context);
        self.variables = snapshot.variables.clone();
        self.definitions = snapshot.definitions.clone();
        // Undo, redo and a checkpoint restore all come through here, and each of
        // them can move `_` back to an older value. `$_` is a view of `_`, so it
        // is re-pointed here rather than left showing the value the session just
        // stepped away from.
        self.sync_last_result_binding();
    }

    /// Puts a whole snapshot back: its bindings and the session state a
    /// checkpoint saved alongside them.
    fn apply_snapshot(&mut self, snapshot: &SessionSnapshot) {
        self.apply_bindings(snapshot);
        self.aliases = snapshot.aliases.clone();
        self.macros = snapshot.macros.clone();
        self.macro_recording = snapshot.macro_recording.clone();
        self.tutorial_step = snapshot.tutorial_step;
        self.tutorial_typed = snapshot.tutorial_typed.clone();
        self.last_file = snapshot.last_file.clone();
        self.cwd = snapshot.cwd.clone();
        self.format_on_entry = snapshot.format_on_entry;
        self.timing = snapshot.timing;
        self.transcript = snapshot.transcript.clone();
    }

    /// Marks the checkpoint whose bindings the session is showing, or clears
    /// the marker when the state is not one of them.
    ///
    /// Saving or restoring a checkpoint is not the only way the current bindings
    /// can move away from it: an undo, a redo and an ordinary line all can, and
    /// a listing that kept pointing at the checkpoint they left would be
    /// describing a state the session is no longer in.
    fn refresh_current_checkpoint(&mut self) {
        let current = self.snapshot_state();
        self.current_checkpoint = self
            .checkpoints
            .iter()
            .rev()
            .find(|checkpoint| !Self::bindings_changed(&checkpoint.snapshot, &current))
            .map(|checkpoint| checkpoint.name.clone());
    }

    /// Records `before` as the step `.undo` walks back to, dropping the oldest
    /// step once the stack is full and clearing a redo history the new change
    /// has invalidated.
    fn record_undo(&mut self, before: SessionSnapshot, full: bool) {
        if !self.redo_stack.is_empty() {
            self.redo_stack.clear();
            println!("Redo history cleared by a new change.");
        }
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.pop_front();
            println!(
                "Undo history is full ({} steps); the oldest step was dropped.",
                MAX_UNDO
            );
        }
        self.undo_stack.push_back(UndoStep {
            snapshot: before,
            full,
        });
    }

    /// `:session <name>`: labels this sitting.
    ///
    /// A label is only a name to read back from `:sessions`; it changes neither
    /// a binding nor any program. The first use of a label keeps its place in
    /// the listing, and using it again is not an error — naming the same sitting
    /// twice should not make it two sittings.
    fn label_session(&mut self, name: &str) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Error: :session needs a name. Usage: :session <name>".to_string());
        }
        if name.chars().any(|c| c.is_control() || is_bidi_control(c)) {
            return Err(
                "Error: :session names cannot contain control or bidirectional formatting \
                 characters such as a newline, a tab or a right-to-left override."
                    .to_string(),
            );
        }
        // A label that is made only of zero-width characters is not blank to
        // `trim`, but it draws as an empty row in the listing just the same. The
        // width check is the renderer's own, so "visible" means what a reader
        // sees rather than which Unicode category a character falls in.
        if crate::error::text_cells(name) == 0 {
            return Err(
                "Error: :session names must contain at least one visible character.".to_string(),
            );
        }
        if !self.session_labels.iter().any(|label| label == name) {
            if self.session_labels.len() >= MAX_SESSION_LABELS {
                return Err(format!(
                    "Error: this session already holds the maximum of {MAX_SESSION_LABELS} labels; no new label can be added."
                ));
            }
            self.session_labels.push(name.to_string());
        }
        Ok(name.to_string())
    }

    /// `.checkpoint <name>`: saves the current state under `name`.
    fn create_checkpoint(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Error: .checkpoint needs a name. Usage: .checkpoint <name>".to_string());
        }
        if self
            .checkpoints
            .iter()
            .any(|checkpoint| checkpoint.name == name)
        {
            return Err(format!(
                "Error: a checkpoint named '{}' already exists; the old one was kept.",
                name
            ));
        }
        if self.checkpoints.len() >= MAX_CHECKPOINTS {
            let dropped = self.checkpoints.remove(0);
            println!(
                concat!(
                    "Checkpoint history is full ({} checkpoints); the oldest checkpoint ",
                    "'{}' was dropped."
                ),
                MAX_CHECKPOINTS, dropped.name
            );
        }
        let snapshot = self.snapshot_state();
        let history_len = self.history.len();
        self.checkpoints.push(Checkpoint {
            name: name.to_string(),
            snapshot,
            history_len,
        });
        self.current_checkpoint = Some(name.to_string());
        Ok(())
    }

    /// `.restore <name>`: returns to a checkpoint this session made.
    ///
    /// The restore itself is a binding change, so it is undoable: the state it
    /// replaced is pushed onto the undo stack before the checkpoint is applied.
    fn restore_checkpoint(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        let Some(checkpoint) = self
            .checkpoints
            .iter()
            .find(|checkpoint| checkpoint.name == name)
            .cloned()
        else {
            return Err(format!(
                concat!(
                    "Error: no checkpoint named '{}'. Use .sessions to list this session's ",
                    "checkpoints; :restore <filename> reads a saved history file instead."
                ),
                name
            ));
        };

        let before = self.snapshot_state();
        self.record_undo(before, true);
        self.apply_snapshot(&checkpoint.snapshot);
        self.history.truncate(checkpoint.history_len);
        self.current_checkpoint = Some(checkpoint.name);
        Ok(())
    }

    /// `.sessions`: this process's session labels and this session's
    /// checkpoints, each in creation order with the current checkpoint marked.
    ///
    /// The two sections are separated by a blank line, so a label list ending
    /// directly above the checkpoint heading does not read as one run-on block.
    ///
    /// A session with neither still says so with the one line it always did, so
    /// a reader who never labels or saves sees no new heading.
    fn checkpoint_listing(&self) -> String {
        let mut sections = Vec::new();
        if !self.session_labels.is_empty() {
            let mut lines = vec!["Session labels:".to_string()];
            for label in &self.session_labels {
                lines.push(format!("  {}", label));
            }
            sections.push(lines.join("\n"));
        }
        if self.checkpoints.is_empty() {
            sections.push("No checkpoints in this session.".to_string());
        } else {
            let mut lines = vec!["Checkpoints:".to_string()];
            for checkpoint in &self.checkpoints {
                let marker = if self.current_checkpoint.as_deref() == Some(checkpoint.name.as_str())
                {
                    "*"
                } else {
                    " "
                };
                lines.push(format!("  {} {}", marker, checkpoint.name));
            }
            sections.push(lines.join("\n"));
        }
        sections.join("\n\n")
    }

    /// `.undo`: steps one binding change back.
    ///
    /// An empty stack is a named empty, not a panic and not a silent no-op: the
    /// user asked to go back and there is nowhere to go.
    fn undo_binding(&mut self) -> Result<(), String> {
        let Some(step) = self.undo_stack.pop_back() else {
            return Err("Nothing to undo.".to_string());
        };
        let current = self.snapshot_state();
        if self.redo_stack.len() >= MAX_UNDO {
            self.redo_stack.pop_front();
        }
        self.redo_stack.push_back(UndoStep {
            snapshot: current,
            full: step.full,
        });
        if step.full {
            self.apply_snapshot(&step.snapshot);
        } else {
            self.apply_bindings(&step.snapshot);
        }
        self.refresh_current_checkpoint();
        Ok(())
    }

    /// `.redo`: steps one undone binding change forward again.
    fn redo_binding(&mut self) -> Result<(), String> {
        let Some(step) = self.redo_stack.pop_back() else {
            return Err("Nothing to redo.".to_string());
        };
        let current = self.snapshot_state();
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(UndoStep {
            snapshot: current,
            full: step.full,
        });
        if step.full {
            self.apply_snapshot(&step.snapshot);
        } else {
            self.apply_bindings(&step.snapshot);
        }
        self.refresh_current_checkpoint();
        Ok(())
    }

    /// Whether a buffer of `bytes` over `lines` is too much for a block the user
    /// is still typing.
    ///
    /// Both limits, because either alone leaves a hole: a block of a thousand
    /// blank lines is small in bytes, and one line of a megabyte is one line.
    ///
    /// A count rather than the lines themselves, because `.edit` has a block too
    /// and holds it as the one string an editor wrote.
    fn exceeds_block_limits(lines: usize, bytes: usize) -> bool {
        lines > MAX_BLOCK_LINES || bytes > MAX_BLOCK_BYTES
    }

    /// Gives up on a block that has outgrown what a session will hold, saying so
    /// rather than buffering on.
    ///
    /// The buffer is only unbounded while `needs_continuation` stays true, which
    /// is forever for a piped block whose `end` was never written — or never
    /// typed, because the user walked away. Reporting is better than dying: the
    /// user finds out which block was dropped, and the session carries on reading
    /// the next line instead of holding the rest of the input in memory.
    fn report_buffered_block_too_large(&mut self) {
        let lines = self.multiline_buffer.len();
        let bytes: usize = self
            .multiline_buffer
            .iter()
            .map(|line| line.len() + 1)
            .sum();
        self.multiline_buffer.clear();
        self.in_multiline = false;
        println!(
            "Error: incomplete block: dropping a block of {} line(s) and {} byte(s) \
             that never balanced; a session holds at most {} lines or {} bytes.",
            lines, bytes, MAX_BLOCK_LINES, MAX_BLOCK_BYTES
        );
    }

    /// Reports a block the user opened and never closed, instead of dropping the
    /// lines of it on the floor at EOF.
    ///
    /// Discarding the buffer made an unfinished block and a finished one look the
    /// same from the outside: the session printed `Goodbye!` either way, so a
    /// block that never ran was indistinguishable from one that did.
    ///
    /// At most [`BLOCK_REPORT_LINES`] lines are echoed. The buffer is bounded now,
    /// so this cannot flood, but the count of what was left out is printed rather
    /// than the rest of it — a report is not the place to be the second problem.
    fn report_unclosed_block(&mut self) {
        if self.multiline_buffer.is_empty() {
            return;
        }

        let code = std::mem::take(&mut self.multiline_buffer).join("\n");
        self.in_multiline = false;
        let lines: Vec<&str> = code.lines().collect();
        println!(
            "Error: incomplete block: {} line(s) were never closed with 'end'.",
            lines.len()
        );
        for line in lines.iter().take(BLOCK_REPORT_LINES) {
            println!("  {}", line);
        }
        if lines.len() > BLOCK_REPORT_LINES {
            println!(
                "  ... and {} more line(s)",
                lines.len() - BLOCK_REPORT_LINES
            );
        }
    }

    /// Runs `code` as the session's own line, and what it answered.
    ///
    /// The `Err` carries the failure already reported in full — with its `-->`,
    /// its offending line and its caret — so a caller that needs to know whether
    /// the run worked has it without a second rendering of the same error.
    fn execute_code(&mut self, code: &str) -> Result<Value, String> {
        let offset = self.current_line_number().saturating_sub(1);
        self.execute_code_from(introspect::SESSION_FILE, offset, code)
    }

    /// The number `:history` prints beside the line being run, which is the line
    /// a name it binds was written on.
    ///
    /// The history rather than a count of lines executed: `:history` is what the
    /// user is looking at when they ask where something came from, so a span
    /// that did not match it would be a span they could not check.
    fn current_line_number(&self) -> usize {
        self.history.len()
    }

    /// Runs `code` as the program at `file`, whose first line is `line_offset`
    /// plus one, and hands back what it answered or what it failed with.
    ///
    /// The offset is what makes one definition format serve two callers: a line
    /// the user typed has no line of its own but has a place in the history, and
    /// a file's line *is* its line.
    fn execute_code_from(
        &mut self,
        file: &str,
        line_offset: usize,
        code: &str,
    ) -> Result<Value, String> {
        // A line that fails to parse never reaches the VM, so the output of the
        // line before it has to be out of the way before the next line starts.
        self.last_output.clear();
        // What the bindings looked like before this line, so a line that changes
        // one is a step `.undo` can walk back to. Taken even when the run fails:
        // a half-run line can have bound something before it failed.
        let before = self.snapshot_state();
        let started = Instant::now();
        let result = self.run_code(code);
        let elapsed = started.elapsed();
        // What the program said, whatever path it left by. Taken before the
        // `= value` line is added, so the transcript records the program's own
        // output and the session's echo of it separately, as it prints them.
        let mut output = std::mem::take(&mut self.last_output);

        let mut echo: Option<String> = None;
        let outcome = match result {
            Ok(value) => {
                self.record_definitions(file, line_offset, code);
                if !matches!((value).kind(), ValueKind::Nothing) {
                    echo = Some(format!("= {}", value));
                    self.variables.insert("_".to_string(), value.clone());
                }
                Ok(value)
            }
            Err(e) => {
                let rendered = if self.engine_named_in_prompt {
                    format!(
                        "Error [{}]: {}",
                        self.engine.label(),
                        render_error(&self.style, code, file, &e)
                    )
                } else {
                    format!("Error: {}", render_error(&self.style, code, file, &e))
                };
                println!("{rendered}");
                output.push(rendered.clone());
                Err(rendered)
            }
        };

        // Automatic inline timing, when the session asked for it. The figure is
        // appended to the result line itself and recorded with it, so `.export`
        // carries the numbers the terminal showed. A failed line is not
        // annotated: the error is the answer, and its own report is longer than
        // a duration. A line that produced no value has no result line to join,
        // so its figure stands alone rather than being dropped.
        if self.timing && outcome.is_ok() {
            let annotation = measure::timing_annotation(elapsed);
            let paint = if elapsed >= Duration::from_millis(500) {
                Paint::Builtin
            } else {
                Paint::Dim
            };
            match echo {
                Some(line) => {
                    println!(
                        "{} {}",
                        self.style.paint(Paint::Result, &line),
                        self.style.paint(paint, &annotation)
                    );
                    output.push(format!("{line} {annotation}"));
                }
                None => {
                    println!("{}", self.style.paint(paint, &annotation));
                    output.push(annotation);
                }
            }
        } else if let Some(line) = echo {
            println!("{}", self.style.paint(Paint::Result, &line));
            output.push(line);
        }
        // `$_` is a view of `_`, not a second binding that can drift from it:
        // putting it back from the last successful value after every line —
        // including a failed one — is what makes the two agree even if the line
        // itself assigned `$_`.
        self.sync_last_result_binding();
        // Recorded before the transcript so the undo step is the state the line
        // started from, not the state it left behind.
        if Self::bindings_changed(&before, &self.snapshot_state()) {
            self.record_undo(before, false);
            self.refresh_current_checkpoint();
        }
        // A step of the tour is taken by running it, so this is where the tour
        // moves — and only here, where the run is known to have worked.
        if outcome.is_ok() {
            self.advance_tutorial_step(code);
        }
        // Recorded as plain text: what the session painted for a reader is not
        // what a document should carry, so the escape sequences are taken off
        // here rather than at the far end of the export.
        self.transcript.record(
            code.to_string(),
            output.iter().map(|line| strip_escapes(line)).collect(),
        );
        outcome
    }

    /// Keeps the VM's `$_` equal to the session's last successful value.
    ///
    /// `_` remains the one binding the session owns; `$_` is how a program names
    /// the same value, so it is re-pointed after every line instead of being
    /// updated separately. A failed line leaves `_` alone, and therefore leaves
    /// `$_` holding the last successful value too.
    fn sync_last_result_binding(&mut self) {
        let value = self.variables.get("_").cloned();
        self.vm.set_global_binding("$_", value);
    }

    /// Seeds a bytecode session with the same `$_` the tree-walker holds.
    ///
    /// [`Vm::user_names`] keeps `$_` out of the session's own names, because it
    /// is the REPL's view of `_` rather than a name a line bound. That means it
    /// does not cross through [`Repl::session_bindings`], so a fresh bytecode VM
    /// is handed it here explicitly.
    fn seed_last_result_binding(&self, compiled: &mut BytecodeVm) {
        if let Some(value) = self.vm.user_value("$_") {
            compiled.seed_binding("$_", value.clone());
        }
    }

    /// The last value a line produced, or the condition that there is none.
    ///
    /// `:last` reads the same `_` that `$_` is built from, so the command and
    /// the name cannot answer two different values.
    fn last_result(&self) -> Result<&Value, String> {
        self.variables.get("_").ok_or_else(|| {
            "Error: no last result yet; run a line that produces a value first.".to_string()
        })
    }

    /// `:last` rendered the way the session echoes a result.
    fn last_result_line(&self) -> Result<String, String> {
        self.last_result().map(|value| format!("= {}", value))
    }

    /// Moves a session in a tour on to the step after the one it just ran.
    ///
    /// A step is taken by running its snippet and by nothing else, and a snippet
    /// arrives one run at a time rather than in one piece: `set name to "World"`
    /// is a whole program and so is `say name`, so a reader who types step one
    /// exactly as printed runs two programs and neither of them is the step. What
    /// has been run since the step began is therefore accumulated, and the step is
    /// taken when the accumulation *is* the snippet: a prefix of it means the
    /// reader is part-way through and is still on this step, and anything else
    /// means this was something of their own, so the next attempt at the snippet
    /// starts from the beginning.
    ///
    /// Only runs that worked get here — the caller asks after a successful one —
    /// so a step the reader typed with a typo in it is a step they have not taken,
    /// and its hint is the one they get.
    ///
    /// The last step leaves no step behind it, so a finished tour is over rather
    /// than parked on its final hint.
    fn advance_tutorial_step(&mut self, code: &str) {
        let Some(index) = self.tutorial_step else {
            return;
        };
        let Some(step) = TUTORIAL.get(index) else {
            self.tutorial_step = None;
            return;
        };

        let snippet = step.snippet.trim();
        self.tutorial_typed.push(code.trim().to_string());
        let typed = self.tutorial_typed.join("\n");

        if typed == snippet {
            self.tutorial_step = index.checked_add(1).filter(|next| *next < TUTORIAL.len());
            self.tutorial_typed.clear();
        } else if !snippet.starts_with(&typed) {
            self.tutorial_typed.clear();
        }
    }

    /// Notes where `code` bound each name, for `.type` and `.which`.
    ///
    /// Read out of the source rather than out of the VM's bindings afterwards,
    /// because the difference is the whole point: a `set` of a name that was
    /// already bound changes nothing a before-and-after comparison can see, so
    /// `:which x` reported the line the *first* `set` was on and pointed at a
    /// value that had not been there since. The declaring keyword is what is
    /// looked for — `set x to`, `constant x`, `to x(..)`, `import M`,
    /// `module M` — so the line recorded is the line the name was written on and
    /// not the line it was last read.
    ///
    /// Three things about that list are worth writing down, because each of them
    /// was a name the command said nothing about:
    ///
    /// - **An `import` declares more than one name.** `import files, network as
    ///   net` binds `files`, `network` *and* `net` — the grammar says so, and
    ///   [`crate::parser`] parses a list of items with an optional alias each.
    ///   Reading only the identifier after the `import` recorded the first item
    ///   and left the rest unknown.
    /// - **A `to` in `set x to …` is not a declaration.** It introduces the value.
    ///   `set x to y` overwrote `y`'s line with a line on which `y` was only
    ///   read, which is the exact failure reading the source was meant to avoid.
    /// - **A declared module binds no value of its own.** `module Foo … export
    ///   all end` publishes `Foo_greet`; the name `Foo` is a namespace rather
    ///   than a binding. So "did the run bind it?" is the wrong question for it
    ///   and [`Vm::declares_module`] is the right one — otherwise `.which Foo`
    ///   answered "unknown" for a declaration the session had just run.
    ///
    /// A name the code declares but the run did not bind is not recorded: a
    /// `set` inside a branch that did not run declared nothing, and pointing at
    /// it would be pointing at a line that made no binding.
    fn record_definitions(&mut self, file: &str, line_offset: usize, code: &str) {
        let tokens = match Lexer::tokenize(code) {
            Ok(tokens) => tokens,
            Err(_) => return,
        };
        let lines: Vec<&str> = code.lines().collect();

        // (name, the line it was written on, whether it is a module declaration)
        let mut declared: Vec<(String, usize, bool)> = Vec::new();
        for (index, token) in tokens.iter().enumerate() {
            if !declares_a_name(token.kind.clone()) {
                continue;
            }
            match token.kind {
                TokenKind::Import => declared.extend(
                    imported_names(&tokens[index + 1..])
                        .into_iter()
                        .map(|(name, line)| (name, line, false)),
                ),
                TokenKind::To => {
                    if introduces_a_value(&tokens, index) {
                        continue;
                    }
                    if let Some(name) = declared_after(&tokens, index) {
                        declared.push((name, token.line, false));
                    }
                }
                TokenKind::Module => {
                    if let Some(name) = declared_after(&tokens, index) {
                        declared.push((name, token.line, true));
                    }
                }
                _ => {
                    if let Some(name) = declared_after(&tokens, index) {
                        declared.push((name, token.line, false));
                    }
                }
            }
        }

        for (name, line, module) in declared {
            // A module declares itself; everything else has to have been bound
            // for the line to be a line that bound something.
            let bound = self.lookup(&name).is_some() || (module && self.vm.declares_module(&name));
            if !bound {
                continue;
            }
            let source = lines
                .get(line.saturating_sub(1))
                .copied()
                .unwrap_or_default()
                .trim()
                .to_string();
            self.definitions.insert(
                name,
                Definition {
                    file: file.to_string(),
                    line: line_offset + line,
                    source,
                },
            );
        }
    }

    /// Runs one line as a program of its own, analyzed against the names the
    /// session has already bound.
    ///
    /// The analyzer is seeded from the session rather than started empty, which
    /// is the whole difference between a REPL and a program runner: the VM is
    /// reused across lines, so a `set`, a `to` or an `import` from an earlier line
    /// is still bound here, and without the seed the next line could not read it.
    /// `set x to 1` then `say x` was `AnalyzerError: Unknown variable 'x'` — the
    /// value was right there in the VM and the analyzer had never heard of the
    /// name.
    fn run_code(&mut self, code: &str) -> Result<Value, crate::error::Error> {
        let program = parse_only(code)?;
        let bound = self.session_names();
        analyzer::analyze_with_bound_names(&program, &bound)?;
        self.run_program(&program, code)
    }

    /// Installs the debugger on the session's VM for the program about to run,
    /// or takes it away again.
    ///
    /// The hook is installed only when the session has something to stop for — a
    /// breakpoint, or a step armed at the prompt — so a session that never asked
    /// to debug pays a single `is_none` branch per statement and nothing else.
    fn arm_debugger(&mut self, source: &str) {
        if !lock(&self.debug).active() {
            self.vm.set_debug_hook(None);
            return;
        }
        lock(&self.debug).set_source(source);
        let session = std::sync::Arc::clone(&self.debug);
        self.vm.set_debug_hook(Some(Box::new(move |event| {
            let mut session = lock(&session);
            if !session.poll(&event) {
                return DebugAction::Run;
            }
            let report = session.stop_report();
            let action = debug_stop(&report);
            session.record_action(action);
            action
        })));
    }

    /// Runs `program` in this session's VM and prints what it printed.
    ///
    /// [`Vm::run`] prints the VM's whole output buffer at the end of a program and
    /// leaves the buffer alone, and that buffer belongs to the VM rather than to
    /// one line. Draining it first is what stops `say "A"` on the second line from
    /// coming back on every line after it, which made a session's output grow with
    /// the square of its length.
    ///
    /// Printing what is left on the error path is the other half: a program that
    /// fails half way through never reaches [`Vm::run`]'s print loop, so the `say`
    /// it had already run would otherwise be reported several lines later, by
    /// whichever program ran next.
    /// `source` is the text `program` was parsed from, which is what a stop shows
    /// the user so the line they are looking at is the line they wrote. It is
    /// the whole block the session buffered, so its line numbers are the block's
    /// own rather than the prompt's.
    fn run_program(
        &mut self,
        program: &Program,
        source: &str,
    ) -> Result<Value, crate::error::Error> {
        // The marker is written before the run, so a compile failure still says
        // which engine was asked to run the line that failed.
        self.last_engine = self.engine;
        if self.engine == Engine::Bytecode {
            self.vm.take_output();
            let (result, output) = self.run_bytecode(program);
            if result.is_ok() {
                for line in &output {
                    println!("{}", line);
                }
            }
            self.last_output = output;
            if result.is_err() {
                for line in &self.last_output {
                    println!("{}", line);
                }
            }
            return result;
        }

        self.arm_debugger(source);
        self.vm.take_output();
        let result = self.vm.run(program);
        // What the program said, kept for the transcript `.export` writes.
        // [`Vm::run`] has already printed these lines whether the program
        // succeeded or failed, and leaves them in the buffer, so this is the
        // same lines read once more rather than a second print. Drained either
        // way: an export that re-printed them would be the bug this is here to
        // prevent, one line later.
        self.last_output = self.vm.take_output();
        result
    }

    /// Runs `program` on the bytecode VM, with the session's bindings and
    /// language context seeded in and whatever it built copied back out.
    ///
    /// A fresh VM per run rather than one kept beside the tree-walker: a
    /// compiled chunk is tied to the program that produced it, and keeping a
    /// second VM's frames alive across REPL lines buys nothing a seed and an
    /// adopt do not. The bindings and the context are the shared state, so they
    /// cross both ways: an `import ... as` on one bytecode line still names its
    /// module on the next, and a switch back to the tree-walker reads what the
    /// bytecode side wrote.
    fn run_bytecode(
        &mut self,
        program: &Program,
    ) -> (Result<Value, crate::error::Error>, Vec<String>) {
        let chunk = match crate::bytecode::compile_program(program) {
            Ok(chunk) => chunk,
            Err(error) => return (Err(error), Vec::new()),
        };
        let mut compiled = BytecodeVm::new_session_in(self.vm.root());
        compiled.set_echo(false);
        compiled.observe_context(self.vm.call_context());
        for (name, value) in self.session_bindings() {
            compiled.seed_binding(&name, value);
        }
        for (name, value) in self.vm.published_member_bindings() {
            compiled.seed_binding(&name, value);
        }
        self.seed_last_result_binding(&mut compiled);
        let result = compiled.run(&chunk);
        let output = compiled.take_output();
        self.adopt_bytecode_bindings(&compiled);
        (result, output)
    }

    /// Copies the names and language context the bytecode VM built back into
    /// the session's VM.
    ///
    /// The context crosses with the bindings because the bindings alone do not
    /// say what an imported name means: `M` is a name for a module only while
    /// `module_aliases` says so, and `M.circle_area(..)` reaches a function only
    /// while the context records the module and the published member. The
    /// tree-walker's own globals and scopes are kept, so its functions survive
    /// the round trip; only names the bytecode VM bound are overwritten. Language
    /// builtins are not copied, because every VM builds its own and a copied one
    /// would be a second answer to the same name. A function the bytecode VM
    /// declared carries a compiled body and cannot be called by the tree-walker;
    /// that is a known cross-engine limit, not a binding this method invents a
    /// value for.
    fn adopt_bytecode_bindings(&mut self, compiled: &BytecodeVm) {
        self.vm.observe_context(&compiled.session_context());
        let bindings = compiled.transfer_bindings();
        if bindings.is_empty() {
            return;
        }
        let locals = self.vm.current_bindings().0.to_vec();
        let mut globals = self.vm.current_bindings().1.clone();
        for (name, value) in bindings {
            globals.insert(name, value);
        }
        self.vm.observe_bindings(&locals, &globals);
    }

    /// The `:themes` listing: every shipped theme, its name, what it is for,
    /// and a sample of every role drawn through the real [`Style`].
    ///
    /// The sample is not a literal SGR string in the help text. Each role is
    /// painted by a style carrying that theme, so a theme whose palette changes
    /// changes its sample with it, and colour-off sessions get plain samples
    /// rather than escape bytes they did not ask for.
    fn theme_lines(&self) -> Vec<String> {
        let name_width = Theme::ALL
            .iter()
            .map(|theme| theme.name().chars().count())
            .max()
            .unwrap_or(0);
        let mut lines = vec![self
            .style
            .paint(Paint::Heading, "Colour themes (switch with :theme <name>):")];
        for theme in Theme::ALL {
            let sample_style = Style::themed(self.style.enabled(), theme);
            let sample = Paint::ALL
                .iter()
                .map(|role| {
                    format!(
                        "{} {}",
                        sample_style.paint(*role, "████"),
                        sample_style.paint(*role, role.label())
                    )
                })
                .collect::<Vec<String>>()
                .join(" ");
            let marker = if self.style.theme() == theme {
                "*"
            } else {
                " "
            };
            lines.push(format!(
                " {marker} {:<name_width$} {:<48} {}",
                theme.name(),
                theme.description(),
                sample
            ));
        }
        lines
    }

    fn print_themes(&self) {
        for line in self.theme_lines() {
            println!("{line}");
        }
    }

    /// Switches this session's palette, returning a catchable error when the
    /// name is not one this build ships.
    ///
    /// The change is written in place on the session's [`Style`], so the very
    /// next line printed already uses the new theme. The error names every
    /// available theme rather than leaving the old palette in place silently.
    fn set_theme(&mut self, name: &str) -> Result<(), String> {
        let theme = Theme::resolve(name)?;
        self.style = self.style.with_theme(theme);
        Ok(())
    }

    /// Writes a card for this session.
    ///
    /// The leading newline is skipped only when the echoed Enter landed in the
    /// stream the card is written to — an interactive stdin *and* a terminal
    /// stdout. An interactive stdin beside a redirected stdout still needs the
    /// newline because the captured stream ends on the prompt line while the
    /// Enter was echoed to the terminal. The width follows standard output (the
    /// window being fit belongs to the terminal the card is drawn into).
    /// [`render::card`] takes both facts, so a piped stdin beside a terminal
    /// stdout still produces a card bounded by the window.
    fn print_card(&self, title: &str, lines: &[String]) {
        print!("{}", render::card(title, lines));
    }

    fn print_help(&self) {
        // Every line of this list comes from the one table the parser accepts
        // commands in, aliases included. It was written out separately, so `:q`,
        // `:h`, `:hist`, `:v`, `:f`, `:cls`, `:l`, `:s` and `:i` all worked and
        // none of them was documented. The card is the frame around that table:
        // the table stays the one authority on what a command is called, and the
        // frame only draws around what it produced. The title is deliberately
        // plain text: the card measures and truncates it by terminal cells, and
        // an ANSI sequence has no width, so painting it here would break the
        // frame at a narrow terminal.
        self.print_card("Redblue REPL Commands:", &ReplCommand::help_lines());
        // The second sigil is parsed by [`ReplCommand::parse`] and completed by
        // the completer, so a table that lists only `:` leaves half of what the
        // REPL answers to unexplained. One sentence says it once rather than
        // printing every command twice.
        let alt = commands::ALT_SIGIL;
        println!(
            "  Every command also answers to '{alt}' in place of ':' \
             — {alt}quit is :quit."
        );
        println!(
            "  !<command> runs it in the host shell (host only), \
             for example !ls or !git status."
        );
        println!();
        self.print_aliases();
        println!();
        self.print_macros();
        println!();
        println!("Quick Reference:");
        for (caption, source) in QUICK_REFERENCE {
            println!("  // {}", caption);
            for line in source.lines() {
                println!("  {}", line);
            }
        }
        println!();
    }

    /// Every name the session has bound, with the value it holds, in name order.
    ///
    /// The REPL's own `variables` map is nearly empty — it holds `_`, the last
    /// result — because a `set`, a `to` and an `import` all bind in the VM, which
    /// is why `:vars` used to be able to print one line for a session that had
    /// bound a dozen names. The VM's bindings are read as well.
    ///
    /// Sorted because both maps are `HashMap`s and their iteration order is not a
    /// result: printing it directly gave one session a different listing from the
    /// next for the same bindings. Built here rather than printed inline so the
    /// order is something a test can read back.
    fn session_bindings(&self) -> Vec<(String, Value)> {
        let mut bindings: HashMap<String, Value> = self.variables.clone();
        for name in self.vm.user_names() {
            if let Some(value) = self.vm.user_value(&name) {
                // The REPL's own entry for a name wins: `_` is the last result,
                // and the VM holds a `Nothing` for it rather than the value.
                bindings.entry(name).or_insert_with(|| value.clone());
            }
        }

        let mut bindings: Vec<(String, Value)> = bindings.into_iter().collect();
        bindings.sort_by(|left, right| left.0.cmp(&right.0));
        bindings
    }

    /// The `:vars` listing, or `None` when the session holds nothing at all.
    fn variable_lines(&self) -> Option<Vec<String>> {
        let bindings = self.session_bindings();
        if bindings.is_empty() {
            return None;
        }

        Some(
            bindings
                .iter()
                .map(|(name, value)| format!("  {} = {}", name, value))
                .collect(),
        )
    }

    fn print_variables(&self) {
        let lines = self
            .variable_lines()
            .unwrap_or_else(|| vec!["No variables defined.".to_string()]);
        self.print_card("Variables:", &lines);
    }

    /// The session bindings a user-facing listing shows: everything except the
    /// `Nothing` placeholder an `import` leaves behind for a module's own name.
    ///
    /// The import section already names that module, so repeating it as a
    /// session row would show an internal placeholder as if the user had bound
    /// it. A user binding with the same name holds a real value and stays.
    fn visible_session_bindings(&self) -> Vec<(String, Value)> {
        let imports = self.vm.imported_modules();
        let imported: HashSet<&str> = imports.iter().map(|(bound, _)| bound.as_str()).collect();
        self.session_bindings()
            .into_iter()
            .filter(|(name, value)| {
                !imported.contains(name.as_str()) || !matches!((value).kind(), ValueKind::Nothing)
            })
            .collect()
    }

    /// `.env` — the whole environment the session can reach, in three labelled
    /// sections: its own bindings, the modules it imported and what each one
    /// exposes, and the language's builtins.
    ///
    /// Read from the live session every time rather than from a table written
    /// here: a name a line bound, a module an `import` added and a member it
    /// published all have to appear without this command knowing about them in
    /// advance. An imported module's own name is held out of the session
    /// section because it is what the imports section is for — an `import` adds
    /// a section, not a second row under the session. A binding the user made
    /// with the same name is not that name: it holds the user's value, so it
    /// stays in the session section where the user bound it.
    fn environment_lines(&self) -> Vec<String> {
        let imports = self.vm.imported_modules();

        let mut lines = vec!["environment:".to_string(), "  session:".to_string()];
        let session = self.visible_session_bindings();
        if session.is_empty() {
            lines.push("    (none)".to_string());
        } else {
            for (name, value) in &session {
                lines.push(format!("    {} = {} ({})", name, value, value.type_name()));
            }
        }

        lines.push("  imports:".to_string());
        if imports.is_empty() {
            lines.push("    (none)".to_string());
        } else {
            for (bound, module) in &imports {
                if bound == module {
                    lines.push(format!("    {}", module));
                } else {
                    lines.push(format!("    {} -> {}", bound, module));
                }
                let members = self.vm.module_member_values(module);
                if members.is_empty() {
                    lines.push("      (no members)".to_string());
                }
                for (member, value) in &members {
                    lines.push(format!(
                        "      {}.{} ({})",
                        bound,
                        member,
                        value.type_name()
                    ));
                }
            }
        }

        lines.push("  builtins:".to_string());
        let mut builtins: Vec<String> = stdlib::builtins().into_keys().collect();
        builtins.sort();
        for name in builtins {
            lines.push(format!("    {} (builtin)", name));
        }
        lines
    }

    fn print_environment(&self) {
        for line in self.environment_lines() {
            println!("{}", line);
        }
    }

    /// `:builtins` — every name in scope without an import.
    fn print_builtins(&self) {
        for line in introspect::builtin_lines() {
            println!("{}", line);
        }
    }

    /// `:modules` — every module the language exposes.
    fn print_modules(&self) {
        for line in introspect::module_lines() {
            println!("{}", line);
        }
    }

    /// `.types` — every distinct record and object shape in the session, with
    /// the field names each one holds.
    ///
    /// Records are read out of the live bindings, nested ones included: a record
    /// inside a list is still a shape the session holds. Declared object types
    /// are read from the VM whether or not one has been instantiated, because a
    /// declaration is a shape in the session even before a value is made from it.
    fn types_lines(&self) -> Vec<String> {
        let mut shapes: BTreeMap<String, String> = BTreeMap::new();

        for (binding, value) in self.session_bindings() {
            // The declaration's own binding is the object row added below, but
            // only while it still holds the declared shape. Rebinding the name
            // to another record makes that record a shape in its own right, and
            // hiding it here was how a rebound object type disappeared from the
            // listing.
            let is_declaration_shape =
                self.vm
                    .object_type_members(&binding)
                    .is_some_and(|(declared, _)| match value.kind() {
                        ValueKind::Record(fields) => fields.keys().eq(declared.iter()),
                        _ => false,
                    });
            if is_declaration_shape {
                continue;
            }
            collect_shape_labels(&value, &self.vm, &mut shapes);
        }
        for (name, fields, methods) in self.vm.object_types() {
            let label = format!("object {} {{{}}}", name, fields.join(", "));
            let rendered = if methods.is_empty() {
                label.clone()
            } else {
                format!("{} methods: {}", label, methods.join(", "))
            };
            shapes.entry(rendered.clone()).or_insert(rendered);
        }

        let mut lines = vec!["types:".to_string()];
        if shapes.is_empty() {
            lines.push("  (none)".to_string());
        } else {
            lines.extend(shapes.into_values().map(|shape| format!("  {}", shape)));
        }
        lines
    }

    fn print_types(&self) {
        for line in self.types_lines() {
            println!("{}", line);
        }
    }

    /// `.typehints` — every session variable with the type it currently holds.
    ///
    /// A listing read at the moment it is asked for, so rebinding a name to a
    /// value of another type changes its row rather than leaving a type the name
    /// no longer has.
    fn typehint_lines(&self) -> Vec<String> {
        let bindings = self.visible_session_bindings();
        let mut lines = vec!["type hints:".to_string()];
        if bindings.is_empty() {
            lines.push("  (none)".to_string());
        } else {
            for (name, value) in &bindings {
                lines.push(format!("  {}: {}", name, value.type_name()));
            }
        }
        lines
    }

    fn print_typehints(&self) {
        for line in self.typehint_lines() {
            println!("{}", line);
        }
    }

    /// `.dir <expression>` — the fields and methods of one value.
    fn print_dir(&mut self, code: &str) {
        match self.dir_answer(code) {
            Ok(lines) => {
                for line in lines {
                    println!("{}", line);
                }
            }
            Err(message) => println!("{}", paint_diagnostic(&self.style, &message)),
        }
    }

    /// What `.dir` has to show about `code`, or why it will not show it.
    ///
    /// The same gates as `.type`: an expression, no effectful call, and a fork.
    /// A value that is not a record or an object has no fields section at all,
    /// because an empty one would claim it has fields and none are there; its
    /// kind and its methods are still shown.
    fn dir_answer(&mut self, code: &str) -> Result<Vec<String>, String> {
        let value = self.value_answer(code, ".dir", introspect::Wording::Shown)?;

        // An object declaration binds the object's fields as a record, so the
        // value's shape is what says it is an instance: the type table, not the
        // value's own kind, holds its methods. The expression is only a hint
        // that disambiguates two declarations with the same shape; a copy held
        // by a variable, a call or a field is still recognised by its shape.
        // A `Value::Object` is recognised by its own name, because the bytecode
        // side can produce one.
        let object_type = self.vm.object_type_of_value(&value, Some(code.trim()));

        let mut lines = vec![format!(
            "kind: {}",
            if object_type.is_some() {
                "object"
            } else {
                value.type_name()
            }
        )];
        if let Some(name) = &object_type {
            lines.push(format!("type: {}", name));
        }
        lines.push(format!("value: {}", value));

        let (fields, methods) = match value.kind_ref() {
            Some(ValueKind::Record(fields)) => (
                Some(fields.clone()),
                object_type
                    .as_deref()
                    .and_then(|name| self.vm.object_type_members(name))
                    .map(|(_, methods)| methods)
                    .unwrap_or_default(),
            ),
            Some(ValueKind::Object(object)) => {
                let methods = self
                    .vm
                    .object_type_members(&object.name)
                    .map(|(_, methods)| methods)
                    .unwrap_or_default();
                (Some(object.fields.clone()), methods)
            }
            _ => (None, Vec::new()),
        };

        if let Some(fields) = fields {
            lines.push("fields:".to_string());
            if fields.is_empty() {
                lines.push("  (none)".to_string());
            } else {
                for (name, field) in fields.iter() {
                    lines.push(format!("  {}: {} = {}", name, field.type_name(), field));
                }
            }
        }

        lines.push("methods:".to_string());
        if methods.is_empty() {
            lines.push("  (none)".to_string());
        } else {
            for method in methods {
                lines.push(format!("  {}", method));
            }
        }
        Ok(lines)
    }

    /// The `:funcs` listing: every function the session declared, in name order,
    /// or `None` when it has declared none.
    ///
    /// It used to print "User-defined functions are stored in the VM" and nothing
    /// else, which named no function and told the user nothing they could not read
    /// off the same line — and the test that ran `:funcs` asserted that sentence,
    /// so the missing listing could not fail anything.
    fn function_lines(&self) -> Option<Vec<String>> {
        let functions = self.vm.user_functions();
        if functions.is_empty() {
            return None;
        }

        Some(functions.iter().map(|name| format!("  {}", name)).collect())
    }

    fn print_functions(&self) {
        let Some(lines) = self.function_lines() else {
            println!("No functions defined.");
            return;
        };

        println!("Functions:");
        for line in lines {
            println!("{}", line);
        }
    }

    /// Reads the file at `path` and runs its source in this session's VM.
    ///
    /// `:load` runs, which is what `:help` promises: "Load and run a file". It
    /// used to read the file and print its size without running anything, so a
    /// session that loaded a file and carried on held none of the bindings the
    /// file declared.
    ///
    /// The source goes through [`Repl::execute_code`] rather than
    /// [`Repl::run_file`], so the bindings it makes are the session's own and
    /// stay available to the lines that follow — the difference from `:run`,
    /// which runs the file in a VM of its own and throws them away.
    fn load_file(&mut self, path: &str) {
        let resolved = self.resolve_path(path);
        let source = match std::fs::read_to_string(&resolved) {
            Ok(content) => content,
            Err(e) => {
                println!("Could not load file: {}: {}", path, e);
                return;
            }
        };

        self.last_file = Some(LastFile::Loaded(path.to_string()));
        println!("Loaded {} bytes from '{}'.", source.len(), path);
        // The path, not `<session>`: a name this file binds is reported by
        // `.which` as `path:line`, which is a place the user can open. A file
        // that failed to run has said so already, in the same rendered error a
        // typed line would have produced.
        let _ = self.execute_code_from(path, 0, &source);
    }

    /// The directory the process started in, which is where a fresh session is.
    fn process_directory() -> PathBuf {
        editor::process_directory()
    }

    /// The user's home directory, when the host has one.
    fn home_directory() -> Option<PathBuf> {
        #[cfg(windows)]
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
        #[cfg(not(windows))]
        let home = std::env::var_os("HOME");
        home.map(PathBuf::from).filter(|path| path.is_absolute())
    }

    /// `path` with a leading `~` or `~/` replaced by `home`.
    ///
    /// Only the current user's home is expanded: `~other/name` needs the system
    /// account database, which this session deliberately does not read. A
    /// missing home leaves the path as typed, so a failure names what the user
    /// actually wrote.
    fn expand_tilde_with_home(path: &str, home: Option<&Path>) -> PathBuf {
        let Some(rest) = path.strip_prefix('~') else {
            return PathBuf::from(path);
        };
        if !rest.is_empty() && !rest.starts_with(['/', '\\']) {
            return PathBuf::from(path);
        }
        match home {
            Some(home) if rest.is_empty() => home.to_path_buf(),
            Some(home) => home.join(rest.trim_start_matches(['/', '\\'])),
            None => PathBuf::from(path),
        }
    }

    /// `path` as this session means it: a leading `~` expanded, an absolute path
    /// unchanged, a relative one under the session's working directory.
    fn resolve_path(&self, path: &str) -> PathBuf {
        resolve_path_against(&self.cwd, path)
    }

    /// Removes `.` and `..` from `path` without resolving symlinks.
    ///
    /// `canonicalize` was doing two jobs: validating the directory and turning
    /// it into the real path. The second is not what `.cd` means — a session
    /// that entered `link` should still say `link` — so validation uses
    /// `metadata` (which follows the link) and the stored path stays lexical.
    fn normalize_path(path: PathBuf) -> PathBuf {
        let mut normalized = PathBuf::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    if !normalized.pop() && !normalized.has_root() {
                        normalized.push(component.as_os_str());
                    }
                }
                Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {
                    normalized.push(component.as_os_str());
                }
            }
        }
        normalized
    }

    /// The directory relative file arguments are resolved against.
    fn session_directory(&self) -> &Path {
        &self.cwd
    }

    /// Moves the session, not the process.
    ///
    /// A path that is not a directory leaves the session where it was: half a
    /// `.cd` would be a session that cannot say which directory its next
    /// relative `:load` means.
    fn change_directory(&mut self, path: &str) -> Result<(), String> {
        let candidate = self.resolve_path(path.trim());
        let metadata = candidate
            .metadata()
            .map_err(|error| format!("Error: could not change directory to '{path}': {error}"))?;
        if !metadata.is_dir() {
            return Err(format!("Error: '{path}' is not a directory."));
        }
        self.cwd = Self::normalize_path(candidate);
        Ok(())
    }

    /// The visible entries of the session directory, directories marked.
    fn directory_listing(&self) -> Result<Vec<String>, String> {
        shell::listing(&self.cwd)
    }

    fn print_session_listing(&self) {
        match self.directory_listing() {
            Ok(names) => {
                println!("{}:", self.cwd.display());
                for name in names {
                    println!("{name}");
                }
            }
            Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
        }
    }

    /// `!<command>`: run it in the host shell and show what it said.
    fn run_shell(&self, command: &str) {
        match shell::run(command) {
            Ok(outcome) => self.print_shell_outcome(&outcome),
            Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
        }
    }

    /// `:pipe <command>`: the last value this session produced, on the
    /// command's standard input.
    ///
    /// The value comes from `_`, the same binding the prompt shows after a
    /// line, so what `:pipe` sends is what the user just saw.
    fn pipe_last(&self, command: &str) -> Result<shell::ShellOutcome, String> {
        let value = self.variables.get("_").ok_or_else(|| {
            "Error: :pipe has no last result to send; run a line that produces a \
             value first."
                .to_string()
        })?;
        let owned: String;
        let input = match value.kind_ref() {
            Some(ValueKind::Text(text)) => text.as_str(),
            _ => {
                owned = value.to_string();
                owned.as_str()
            }
        };
        shell::pipe(command, input)
    }

    /// Shows a command's own output and the status the host gave it.
    ///
    /// A nonzero status is a fact about the command, not a failure of the REPL,
    /// so it is printed as an exit code and the session stays where it was.
    fn print_shell_outcome(&self, outcome: &shell::ShellOutcome) {
        if !outcome.stdout.is_empty() {
            print!("{}", outcome.stdout);
            if !outcome.stdout.ends_with('\n') {
                println!();
            }
        }
        if !outcome.stderr.is_empty() {
            eprint!("{}", outcome.stderr);
            if !outcome.stderr.ends_with('\n') {
                eprintln!();
            }
        }
        if outcome.truncated {
            let limit = shell::MAX_OUTPUT_BYTES / (1024 * 1024);
            eprintln!("[output stopped after {limit} MiB]");
        }
        match outcome.code {
            Some(code) => println!("exit code: {code}"),
            None => println!("exit: terminated by a signal"),
        }
        let _ = io::stdout().flush();
    }

    /// Writes the session's history to `path`, one entry per line, in the
    /// format [`ReplHistory::load_from_file`] reads back — and read back by
    /// [`Repl::restore_session`], which is what made the round trip one.
    fn save_session(&self, path: &str) {
        let mut document = String::new();
        for index in 0..self.history.len() {
            if let Some(entry) = self.history.get(index) {
                document.push_str(entry);
                document.push('\n');
            }
        }

        // Only a session carrying aliases, macros, or a non-default engine gets
        // a state section. A session without them writes exactly the history
        // file it always did, which is what keeps an existing saved session
        // readable and its line count unchanged.
        //
        // When a state section is written, the engine is recorded even if it is
        // the default. A state section exists to say what the session was, and a
        // Walker session with aliases is not a session with no engine: omitting
        // the line made a restore into a bytecode session read the default as
        // "keep the engine you have".
        if !self.aliases.is_empty() || !self.macros.is_empty() || self.engine != Engine::Walker {
            document.push_str(SESSION_STATE_MARKER);
            document.push('\n');
            document.push_str(&format!("engine {}\n", self.engine.command_name()));

            let mut aliases: Vec<(&String, &String)> = self.aliases.iter().collect();
            aliases.sort_by(|left, right| left.0.cmp(right.0));
            for (name, value) in aliases {
                document.push_str(&format!("alias {name} {value}\n"));
            }

            let mut macros: Vec<(&String, &Vec<String>)> = self.macros.iter().collect();
            macros.sort_by(|left, right| left.0.cmp(right.0));
            for (name, lines) in macros {
                document.push_str(&format!("macro {name} {}\n", lines.len()));
                for line in lines {
                    document.push_str(line);
                    document.push('\n');
                }
            }
        }

        let destination = self.resolve_path(path);
        match std::fs::write(&destination, document) {
            Ok(()) => println!(
                "Session saved to '{}' ({} line(s)).",
                path,
                self.history.len()
            ),
            Err(e) => println!("Could not save session: '{}': {}", destination.display(), e),
        }
    }

    /// Writes the session as Markdown — to `path`, or to stdout when given
    /// nothing — and says where it went.
    ///
    /// The other half of `:save`, and a different document. `:save` writes the
    /// lines the session *typed*, one per line, so a session can be restored; this
    /// writes what the session *ran* and what it said, so a reader who was not at
    /// the terminal can read it. Neither is the other: a transcript of inputs and
    /// no outputs is a log, and the scrollback it replaces carried the prompts and
    /// the colour codes as well.
    ///
    /// The destination is part of what the command means, so the message names it
    /// and a failure names the path that failed — "No such file or directory"
    /// alone does not say which of the paths in the command was at fault.
    fn export_session(&self, path: Option<&str>) {
        let document = self.transcript.markdown();
        match path {
            None => println!("{}", document.trim_end()),
            Some(path) => match std::fs::write(self.resolve_path(path), &document) {
                Ok(()) => println!(
                    "Exported {} exchange(s) to '{}'.",
                    self.transcript.len(),
                    path
                ),
                Err(e) => println!("Could not export session to '{}': {}", path, e),
            },
        }
    }

    /// Reads a history file written by [`Repl::save_session`] back into this
    /// session, and re-runs what it holds.
    ///
    /// `:save` had no other half: nothing in the REPL ever called
    /// [`ReplHistory::load_from_file`], so a saved session could not be loaded
    /// and the round trip was asserted only between two `ReplHistory`s in a unit
    /// test, never through the commands that write and read the file.
    ///
    /// The file replaces the history rather than being appended to it: `:save`
    /// writes the whole session, so restoring it into a session that has since
    /// typed more lines would give back two sessions at once.
    ///
    /// The lines are *run*, not only listed. A restore that only filled the
    /// history printed "Restored 2 line(s)" and left the session unable to read
    /// what those lines had bound: `set x to 1`, `:save`, a fresh session,
    /// `:restore`, `say x` was still `AnalyzerError: Unknown variable 'x'`. The
    /// lines were back and the state they had made was not, which is the half
    /// `:restore` was named for.
    fn restore_session(&mut self, path: &str) {
        let resolved = self.resolve_path(path);
        let document = match std::fs::read_to_string(&resolved) {
            Ok(document) => document,
            Err(e) => {
                println!("Could not restore session: '{}': {}", resolved.display(), e);
                return;
            }
        };

        // The state section, when there is one, is after the marker. The history
        // is what came before it, so the marker and the records after it are not
        // loaded as lines the user appears to have typed.
        let (history_text, state_text) = Self::split_session_state(&document);

        let mut restored = ReplHistory::new(HISTORY_LIMIT);
        for line in history_text.lines() {
            if !line.trim().is_empty() {
                restored.push(line.to_string());
            }
        }

        let lines: Vec<String> = (0..restored.len())
            .filter_map(|index| restored.get(index).cloned())
            .collect();
        let restored_lines = lines.len();
        self.history = restored;

        let restored = Self::parse_session_state(state_text);
        for warning in restored.warnings {
            println!("{}", warning);
        }
        self.aliases = restored.aliases;
        self.macros = restored.macros;
        // A saved session with no engine record was a Walker session: the
        // default engine is what it ran on, and restoring it into a session
        // that has since switched must put that default back rather than leave
        // the lines to replay on the engine the restoring session happened to
        // hold. A record that was present but unreadable keeps the current
        // engine, which is what its warning promises.
        let saved_engine = if restored.engine_recorded {
            restored.engine.unwrap_or(self.engine)
        } else {
            Engine::Walker
        };
        self.engine = saved_engine;
        // A Walker engine record is written for a session with aliases or
        // macros too, so the record alone does not mean the session ever used
        // `.vm`. Only a restored bytecode choice turns the prompt into one that
        // names its engine; a restored Walker session keeps the documented
        // `>>> ` prompt it had before it was saved.
        self.engine_named_in_prompt = saved_engine != Engine::Walker;

        let (replayed, skipped) = self.replay(&lines);
        // A restored file replaces the history and replays it; the last line
        // that made a value owns `_`, so the alias is pointed at it once more
        // here even when the file was empty and nothing replayed.
        self.sync_last_result_binding();
        println!("Restored {} line(s) from '{}'", restored_lines, path);
        if restored_lines > 0 {
            println!(
                "Re-ran {} of them; {} REPL command(s) were listed and not re-run.",
                replayed, skipped
            );
        }
    }

    /// Splits a saved document at the state marker, which is only a marker when
    /// it begins a line.
    ///
    /// A history line that happens to contain the marker text is still a history
    /// line; the section starts at the marker that stands on its own.
    fn split_session_state(document: &str) -> (&str, &str) {
        let marker = SESSION_STATE_MARKER;
        if let Some(rest) = document.strip_prefix(marker) {
            return ("", rest.strip_prefix('\n').unwrap_or(rest));
        }
        let at_line_start = format!("\n{marker}");
        if let Some(at) = document.find(&at_line_start) {
            let history = &document[..=at];
            let rest = &document[at + at_line_start.len()..];
            return (history, rest.strip_prefix('\n').unwrap_or(rest));
        }
        (document, "")
    }

    /// Reads the aliases and macros [`Repl::save_session`] wrote after the state
    /// marker.
    ///
    /// A macro record is its name, its line count, and then that many raw lines,
    /// so a recorded line may hold anything a line can hold. A malformed record
    /// is skipped rather than panicking on a file a user could have edited — and
    /// it is reported, because a session that silently loses a shortcut is worse
    /// than one that says the file was damaged.
    fn parse_session_state(state: &str) -> SessionState {
        let mut parsed = SessionState::default();
        let mut lines = state.lines();

        while let Some(line) = lines.next() {
            if let Some(rest) = line.strip_prefix("engine ") {
                parsed.engine_recorded = true;
                let name = rest.trim();
                match Engine::from_command_name(name) {
                    Some(engine) => parsed.engine = Some(engine),
                    None => parsed.warnings.push(format!(
                        "Warning: saved session names unknown engine '{name}'; using \
                         the engine this session already has."
                    )),
                }
            } else if let Some(rest) = line.strip_prefix("alias ") {
                let (name, value) = match rest.split_once(char::is_whitespace) {
                    Some((name, value)) => (name, value),
                    None => (rest, ""),
                };
                if name.is_empty() {
                    parsed.warnings.push(format!(
                        "Warning: malformed saved alias record '{line}'; skipped."
                    ));
                    continue;
                }
                let value = value.trim();
                if value.is_empty() {
                    parsed.warnings.push(format!(
                        "Warning: saved alias '{name}' has no command; skipped."
                    ));
                    continue;
                }
                if !parsed.aliases.contains_key(name) && parsed.aliases.len() >= MAX_ALIASES {
                    parsed.warnings.push(format!(
                        "Warning: saved alias '{name}' skipped; this session holds at most \
                         {MAX_ALIASES} aliases."
                    ));
                    continue;
                }
                parsed.aliases.insert(name.to_string(), value.to_string());
            } else if let Some(rest) = line.strip_prefix("macro ") {
                let Some((name, count)) = rest.split_once(char::is_whitespace) else {
                    parsed.warnings.push(format!(
                        "Warning: malformed saved macro record '{line}'; skipped."
                    ));
                    continue;
                };
                if name.is_empty() {
                    parsed.warnings.push(format!(
                        "Warning: malformed saved macro record '{line}'; skipped."
                    ));
                    continue;
                }
                let count_text = count.trim();
                let Ok(count) = count_text.parse::<usize>() else {
                    parsed.warnings.push(format!(
                        "Warning: saved macro '{name}' has a malformed line count \
                         '{count_text}'; skipped."
                    ));
                    continue;
                };
                let over_line_cap = count > MAX_MACRO_LINES;
                let mut body = Vec::with_capacity(count.min(MAX_MACRO_LINES));
                let mut found = 0;
                let mut truncated = false;
                for _ in 0..count {
                    let Some(recorded) = lines.next() else {
                        truncated = true;
                        break;
                    };
                    found += 1;
                    if !over_line_cap {
                        body.push(recorded.to_string());
                    }
                }
                if truncated {
                    parsed.warnings.push(format!(
                        "Warning: saved macro '{name}' is truncated (expected {count} line(s), \
                         found {found}); skipped."
                    ));
                } else if over_line_cap {
                    parsed.warnings.push(format!(
                        "Warning: saved macro '{name}' skipped; a macro may hold at most \
                         {MAX_MACRO_LINES} lines and this one records {count}."
                    ));
                } else if !parsed.macros.contains_key(name) && parsed.macros.len() >= MAX_MACROS {
                    parsed.warnings.push(format!(
                        "Warning: saved macro '{name}' skipped; this session holds at most \
                         {MAX_MACROS} macros."
                    ));
                } else {
                    parsed.macros.insert(name.to_string(), body);
                }
            }
        }

        parsed
    }

    /// Runs `lines` in this session in the order they were typed, as the read
    /// loop would have run them, and reports how many were Redblue source and how
    /// many were REPL commands.
    ///
    /// The lines are run one at a time rather than as one program, so a line that
    /// fails is reported and the lines after it are still restored — and so a
    /// block that was typed over several lines comes back whole, through
    /// [`Repl::execute_line`]'s buffering.
    ///
    /// A line that was a command is *not* run. `:save`, `:vars` and `:history`
    /// are about the session rather than about its bindings, and the other four
    /// do what they say at the user: a restore that cleared the screen, wrote a
    /// file or quit the session would be doing something nobody asked for. The
    /// bindings a command made are the ones the replayed source makes again.
    fn replay(&mut self, lines: &[String]) -> (usize, usize) {
        let mut replayed = 0;
        let mut skipped = 0;
        for line in lines {
            if matches!(ReplCommand::parse(line), ReplCommand::NotACommand) {
                self.execute_line(line);
                replayed += 1;
            } else {
                skipped += 1;
            }
        }
        (replayed, skipped)
    }

    fn run_file(&mut self, path: &str) {
        let resolved = self.resolve_path(path);
        self.last_file = Some(LastFile::Ran(path.to_string()));
        match crate::run_file(&resolved.to_string_lossy()) {
            Ok(_) => println!("File '{}' executed successfully.", path),
            Err(e) => println!("Error running file '{}': {}", path, e),
        }
    }

    /// Sets the breakpoint on `argument`, or clears one already set there.
    fn toggle_breakpoint(&self, argument: &str) {
        match line_number(argument) {
            Ok(line) => {
                let mut session = lock(&self.debug);
                if session.toggle_breakpoint(line) {
                    println!("Breakpoint set on line {}.", line);
                } else {
                    println!("Breakpoint removed from line {}.", line);
                }
            }
            Err(complaint) => println!("{}", complaint),
        }
    }

    /// Removes the breakpoint on `argument`, saying so when there was none.
    fn delete_breakpoint(&self, argument: &str) {
        match line_number(argument) {
            Ok(line) => {
                let mut session = lock(&self.debug);
                if session.clear_breakpoint(line) {
                    println!("Breakpoint removed from line {}.", line);
                } else {
                    println!("No breakpoint on line {}.", line);
                }
            }
            Err(complaint) => println!("{}", complaint),
        }
    }

    /// Lists where the breakpoints are, or that there are none.
    fn print_breakpoints(&self) {
        let session = lock(&self.debug);
        let lines = session.breakpoints();
        if lines.is_empty() {
            println!("No breakpoints set.");
            return;
        }
        println!("Breakpoints:");
        for line in lines {
            println!("  line {}", line);
        }
    }

    /// Arms a step for the next program the session runs.
    fn arm_step(&self, mode: StepMode) {
        lock(&self.debug).arm_step(mode);
        println!(
            "{}",
            match mode {
                StepMode::Into => "Stepping into the next call.",
                StepMode::Over => "Stepping over the next call.",
                StepMode::None => "Continuing.",
            }
        );
    }

    /// Says what a program typed here would do.
    ///
    /// `:continue` at the prompt cannot resume a program — nothing is running
    /// by then, because a stop is answered from inside the run — so this
    /// reports the state it would find rather than pretending to act.
    fn resume(&self) {
        let session = lock(&self.debug);
        if session.active() {
            println!("Running to the next breakpoint.");
        } else {
            println!("No breakpoints set and no step armed.");
        }
    }

    /// Prints the frame the program last stopped in, or says there was none.
    fn print_frame(&self) {
        let session = lock(&self.debug);
        let Some(frame) = session.last_stop() else {
            println!("Nothing has stopped yet.");
            return;
        };
        for line in frame.lines() {
            println!("{}", line);
        }
    }

    /// The `:inspect` listing for `name`, or `None` when nothing in the session is
    /// bound to it.
    ///
    /// The lookup asks the VM as well as the REPL's own map. `set`, `to` and
    /// `import` all bind in the VM, and the REPL's map held only `_`, so
    /// `:inspect <session-name>` answered "Variable not found" for every name the
    /// session had actually bound — including one it had bound a line earlier.
    ///
    /// The type is the Redblue one, from [`Value::type_name`]: the name `type_of`
    /// reports and a `Runtime` error quotes. It used to be
    /// `std::any::type_name_of_val`, which is the *Rust* type of every value the
    /// VM holds — so `:inspect counter` answered `Type: "redblue::value::Value"`
    /// for a number, a text, a list and a function alike, and told the user
    /// nothing about any of them.
    ///
    /// Built here rather than printed inline so the wording is something a test
    /// can read back.
    fn inspect_lines(&self, name: &str) -> Option<Vec<String>> {
        let value = self.lookup(name)?;
        Some(vec![
            format!("{}: {}", name, value),
            format!("Type: {}", value.type_name()),
        ])
    }

    /// Prints what [`Repl::inspect_lines`] has to say about `name`.
    fn inspect_value(&self, name: &str) {
        match self.inspect_lines(name) {
            Some(lines) => {
                for line in lines {
                    println!("{}", line);
                }
            }
            None => {
                println!("Variable '{}' not found.", name);
            }
        }
    }

    /// `:type <expression>` — the value, its kind, and where it was written.
    ///
    /// An *expression*, not a name: `.type [1, 2]` is a question about a value
    /// no session has ever bound, and `:inspect` could not ask it because it
    /// only ever looked a name up. The expression is evaluated through the
    /// session's own pipeline, so it is the same analyzer and the same bindings
    /// the next typed line would get — and a name nothing binds is that
    /// pipeline's ordinary error, printed rather than panicked.
    fn print_type(&mut self, code: &str) {
        match self.type_answer(code) {
            Ok(lines) => {
                for line in lines {
                    println!("{}", line);
                }
            }
            Err(message) => {
                // `paint_diagnostic`, not a whole-string paint: a failure that
                // arrives rendered carries the reader's own source line, and
                // that line is left as they typed it. A one-line refusal has no
                // gutter to be read from, so it is still painted whole.
                println!("{}", paint_diagnostic(&self.style, &message));
            }
        }
    }

    /// What `.type` has to say about `code`, or why it will not say it.
    ///
    /// `Err` rather than a line that reads like an answer: a name nothing binds
    /// is an unknown-variable error, and printing it inside a listing whose other
    /// lines are about values would make it look like a kind of value. The same
    /// channel carries the two refusals — a statement, and a call whose effects
    /// leave the value it answers — so a question that cannot be answered is
    /// reported as the question it could not answer.
    ///
    /// Three gates, in this order, and each of them is the reason the next one
    /// was needed:
    ///
    /// 1. **The program must be one expression.** [`introspect::expression_of`].
    /// 2. **No call may leave the value system.** [`Repl::effectful_call_in`].
    /// 3. **It runs on a fork.** [`Repl::evaluate_for_question`].
    ///
    /// The first two stop the world being changed; the third stops the *session*
    /// being changed, which is the half nothing else reaches: a `to` function's
    /// own `set` writes a global, and `uppercase` is a builtin rather than a
    /// statement.
    fn type_answer(&mut self, code: &str) -> Result<Vec<String>, String> {
        let value = self.value_answer(code, ":type", introspect::Wording::Described)?;
        let definition = self.definition_of_expression(code);
        Ok(introspect::type_lines(&value, definition.as_ref()))
    }

    /// `.pretty <expression>` — the value as an indented structure.
    ///
    /// The same gates as `.type`, and for the same reasons: a question is a
    /// question, and printing a value must not change the world it is printed
    /// from. Only the shape of the answer differs.
    fn print_pretty(&mut self, code: &str) {
        match self.pretty_answer(code) {
            Ok(text) => println!("{}", text),
            // `paint_diagnostic`, not a whole-string paint: a failure that
            // arrives rendered carries the reader's own source line, and
            // that line is left as they typed it. A one-line refusal has no
            // gutter to be read from, so it is still painted whole.
            Err(message) => println!("{}", paint_diagnostic(&self.style, &message)),
        }
    }

    /// What `.pretty` has to show about `code`, or why it will not show it.
    fn pretty_answer(&mut self, code: &str) -> Result<String, String> {
        let value = self.value_answer(code, ".pretty", introspect::Wording::Shown)?;
        render::pretty(&value)
    }

    /// `.json <expression>` — the value as JSON, on one line.
    ///
    /// The document the language's own `json.stringify` writes, so what the
    /// REPL shows and what a program produces are one document — for every
    /// value JSON can hold. The three it cannot hold — a function, a builtin
    /// and an object — are refused by name rather than written as the `null`
    /// that means "nothing".
    fn print_json(&mut self, code: &str) {
        match self.json_answer(code) {
            Ok(text) => println!("{}", text),
            // `paint_diagnostic`, not a whole-string paint: a failure that
            // arrives rendered carries the reader's own source line, and
            // that line is left as they typed it. A one-line refusal has no
            // gutter to be read from, so it is still painted whole.
            Err(message) => println!("{}", paint_diagnostic(&self.style, &message)),
        }
    }

    /// What `.json` has to show about `code`, or why it will not show it.
    fn json_answer(&mut self, code: &str) -> Result<String, String> {
        let value = self.value_answer(code, ".json", introspect::Wording::Shown)?;
        render::json(&value)
    }

    /// `.table <expression>` — a list of records as aligned columns.
    fn print_table(&mut self, code: &str) {
        match self.table_answer(code) {
            Ok(text) => print!("{}", text),
            // `paint_diagnostic`, not a whole-string paint: a failure that
            // arrives rendered carries the reader's own source line, and
            // that line is left as they typed it. A one-line refusal has no
            // gutter to be read from, so it is still painted whole.
            Err(message) => println!("{}", paint_diagnostic(&self.style, &message)),
        }
    }

    /// What `.table` has to show about `code`, or why it will not show it.
    fn table_answer(&mut self, code: &str) -> Result<String, String> {
        let value = self.value_answer(code, ".table", introspect::Wording::Shown)?;
        render::table(&value)
    }

    /// The value `code` names, or why there is none to name.
    ///
    /// The three gates every question about a value goes through, in the order
    /// each of them was needed:
    ///
    /// 1. **The program must be one expression.** [`introspect::expression_of_for`].
    /// 2. **No call may leave the value system.** [`Repl::effectful_call_in`].
    /// 3. **It runs on a fork.** [`Repl::evaluate_for_question`].
    ///
    /// `command` is the name the refusal quotes, so a user who typed `.pretty`
    /// is not told about `:type`, and `wording` is the wording that refusal
    /// uses: `:type` describes a value and says so, the printing commands show
    /// one and say so.
    fn value_answer(
        &mut self,
        code: &str,
        command: &str,
        wording: introspect::Wording,
    ) -> Result<Value, String> {
        let program = parse_only(code).map_err(|error| failure_line(&self.style, code, &error))?;
        let expression = introspect::expression_of_for(&program, command, wording)?;
        if let Some(call) = self.effectful_call_in(expression) {
            return Err(format!(
                "Error: {command} is a question about a value, and {} does something outside \
                 the value it answers — a question cannot undo it. `:sighelp {}` describes it.",
                call, call
            ));
        }
        self.evaluate_for_question(&program, code)
    }

    /// The first call reachable from `expression` whose effects leave the value
    /// it answers, named the way the registry holds it.
    ///
    /// Read off the expression rather than out of a run, because the point is to
    /// refuse *before* the run: `files.delete("notes.rb")` has to be a message,
    /// not an answer about what `files.delete` returns. Every spelling is
    /// resolved to the registry's own name first — [`Vm::module_behind`] for an
    /// `import files as F`, [`stdlib::resolve`] for a module member written flat
    /// — so `files.delete(…)`, `files_delete(…)` and `F.delete(…)` are one
    /// refusal and not three holes.
    ///
    /// **And it follows the calls.** Reading only the expression finds the calls
    /// written in it, which is not the same set as the calls *made*: `to evil()
    /// files.delete("notes.rb") end` writes a call that appears nowhere in
    /// `:type evil()`, and a gate that only reads what it can see is a gate with
    /// one line written around it. So every call reached is resolved to the
    /// function it names — a bare name, a module member, an object's method
    /// ([`Vm::function_body`], [`Vm::object_method`]) — and that function's body
    /// is queued in its turn, transitively. A declaration that calls itself, or
    /// two that call each other, terminates because a body is only ever read
    /// once.
    ///
    /// What this cannot see is a call made *through a value* rather than through
    /// a name: `xs.map(evil)` never writes `evil` at all. That is not a gap in
    /// this walk, it is the reason [`Repl::evaluate_for_question`] also refuses
    /// at the point of the call — and the two are asked the same question of the
    /// same name by [`stdlib::is_effectful`], so neither can drift from the
    /// other.
    fn effectful_call_in(&self, expression: &Expr) -> Option<String> {
        let mut queue: VecDeque<introspect::Call> = introspect::calls_in(expression).into();
        let mut read: HashSet<String> = HashSet::new();

        while let Some(call) = queue.pop_front() {
            let module = call
                .receiver
                .as_deref()
                .map(|name| self.vm.module_behind(name));
            let name = call.builtin_name(module);
            if stdlib::is_effectful(&name) {
                return Some(name);
            }
            if !read.insert(name.clone()) {
                continue;
            }
            if let Some(body) = self.callee_body(&call, module) {
                queue.extend(introspect::calls_in_body(body));
            }
        }
        None
    }

    /// The statements behind `call`, when it names a function this session
    /// declared.
    ///
    /// The three shapes [`Vm::call`] and [`Vm::call_method`] can reach a
    /// declaration through, asked in the order they reach it. An object's method
    /// is not a bound name at all — `counter.bump()` is `objects[counter].methods[bump]`
    /// — so it is looked up from the receiver the call was written on and the
    /// name the two would build is the fallback rather than the first question.
    fn callee_body(&self, call: &introspect::Call, module: Option<&str>) -> Option<&[Stmt]> {
        let declared = match (module, &call.receiver) {
            (Some(_), Some(receiver)) => {
                match self
                    .vm
                    .object_method(receiver, &call.member)
                    .and_then(Value::kind_ref)
                {
                    Some(ValueKind::Function(function)) => Some(&function.body),
                    _ => None,
                }
            }
            _ => None,
        }
        .or_else(|| self.vm.function_body(&call.builtin_name(module)))?;

        match declared {
            FunctionBody::Statements(body) => Some(body),
            // A body compiled to bytecode has no statements to read. The tree-
            // walking VM builds `Statements` and the bytecode VM never reaches
            // `.type`, so this is unreachable in practice — and the walk is a
            // *refinement*, not the gate: [`Repl::evaluate_for_question`] refuses
            // the effect at the call itself whether or not this could see it.
            FunctionBody::Block { .. } => None,
        }
    }

    /// Evaluates `program` against the session's bindings and changes none of
    /// them.
    ///
    /// A [`Vm::fork`], not the session's own VM: the analyzer is seeded from the
    /// session exactly as a typed line would be — so `nosuchname` is that
    /// pipeline's own error and `nums[0]` resolves — and the run happens on a
    /// copy. A call that assigns, a builtin that prints, and the `_` binding
    /// `.type` never makes are all consequences of using the session's VM here,
    /// and none of them survives the fork.
    ///
    /// [`Vm::run_quietly`] rather than [`Vm::run`]: `say` inside a called
    /// function buffers its line, and a question is not a request to hear it.
    /// `print` is the one way out that is not buffered at all, so
    /// [`Vm::ask_questions`] is what keeps it off the terminal.
    ///
    /// And the fork is told it is answering a question ([`Vm::ask_questions`]),
    /// which refuses an effectful builtin *at the call* — the half of the gate
    /// that does not depend on reading the source. The fork shares the process
    /// with the session: the same root, the same filesystem, the same
    /// `RANDOM_STATE`, the same terminal. So a call no static reading of the
    /// expression could have found still has to be stopped where it happens.
    /// Three reach one that way — a `to` function's body, an object's method,
    /// and a function value handed to `map` — and none of them writes the name
    /// it calls into the expression. They are refused after the early gate has
    /// had its say, so the message the user reads is the early one wherever the
    /// early one can see it, and an error naming the offending call where it
    /// cannot.
    /// `code` is the question as the user typed it, and is what a failure is
    /// drawn against: a fork answers about the program in the command, so the
    /// line to quote is the command and not the history.
    fn evaluate_for_question(&self, program: &Program, code: &str) -> Result<Value, String> {
        analyzer::analyze_with_bound_names(program, &self.session_names())
            .map_err(|error| failure_line(&self.style, code, &error))?;
        let mut scratch = self.vm.fork();
        scratch.ask_questions(true);
        scratch
            .run_quietly(program)
            .map_err(|error| failure_line(&self.style, code, &error))
    }

    /// Where `:type`'s expression was written, when it is a bare name this
    /// session bound.
    ///
    /// A name is the only expression with a span to report: `[1, 2]` was
    /// written in the command itself, which the user is looking at, and pointing
    /// at the session's history index would be pointing at the question.
    fn definition_of_expression(&self, code: &str) -> Option<Definition> {
        let name = code.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return None;
        }
        self.definitions.get(name).cloned()
    }

    /// `:doc <module>` — what a module exposes, read out of the registry.
    ///
    /// A name that is not a module is refused by name. An empty listing would
    /// read like a module with nothing in it, which sends the user looking for a
    /// bug in the REPL rather than a typo in the command.
    fn print_module_doc(&self, module: &str) {
        match self.module_doc_answer(module.trim()) {
            Ok(lines) => {
                for line in lines {
                    println!("{}", line);
                }
            }
            Err(message) => {
                println!("{}", self.style.paint(Paint::Error, &message));
            }
        }
    }

    /// What `.doc` has to say about `module`, or the refusal that names the
    /// modules that do exist.
    fn module_doc_answer(&self, module: &str) -> Result<Vec<String>, String> {
        introspect::doc_lines(module).ok_or_else(|| {
            format!(
                "Error: '{}' is not a module. The modules are: {}",
                module,
                crate::stdlib::MODULES.join(", ")
            )
        })
    }

    /// `:which <name>` — builtin, this session, a module member, or nothing.
    fn print_which(&self, name: &str) {
        for line in self.which_answer(name) {
            println!("{}", line);
        }
    }

    fn which_answer(&self, name: &str) -> Vec<String> {
        let name = name.trim();
        introspect::which_lines(name, &self.origin_of(name))
    }

    /// The [`introspect::Origin`] of `name`, asking the VM the two facts only it
    /// knows: whether a bare name is bound, and whether a `Module.member`
    /// spelling is one this session published.
    ///
    /// Only a *recorded* line makes a session binding a span: a name the session
    /// holds but has no line for is reported by `:inspect`, which reads the value
    /// and does not care where it came from, and `.which` says the name is not
    /// one it can place rather than inventing a line 0.
    fn origin_of(&self, name: &str) -> introspect::Origin {
        let definition = self.definitions.get(name);
        let session_member = match name.split_once('.') {
            Some((module, member)) if !module.is_empty() && !member.is_empty() => {
                self.vm.published_member(&format!("{module}_{member}"))
            }
            _ => false,
        };
        introspect::classify(name, definition, session_member)
    }

    /// `:sighelp <name>` — the shape of a call.
    ///
    /// Nothing is invented for a name that has no shape: the refusal says the
    /// name is not something this language can call, which is the answer, and a
    /// guessed signature would be worse than none.
    fn print_sighelp(&self, name: &str) {
        match self.sighelp_answer(name.trim()) {
            Ok(lines) => {
                for line in lines {
                    println!("{}", line);
                }
            }
            Err(message) => {
                println!("{}", self.style.paint(Paint::Error, &message));
            }
        }
    }

    /// What `.sighelp` has to say about `name`, or the refusal for a name with no
    /// shape.
    ///
    /// The two refusals are different sentences because they are different
    /// mistakes: a keyword is a word the language already uses, and being told
    /// "no shape for `say`" reads as "`say` does not exist" when it answers every
    /// time.
    fn sighelp_answer(&self, name: &str) -> Result<Vec<String>, String> {
        introspect::sighelp_lines(name, self.lookup(name)).ok_or_else(|| {
            if Lexer::keywords().contains(&name) {
                format!(
                    "Error: '{}' is a keyword, not something to call: it is written {}.",
                    name, name
                )
            } else {
                format!(
                    "Error: no shape for '{}': it is not a builtin, and this session has not \
                     defined a function of that name.",
                    name
                )
            }
        })
    }

    /// The value bound to `name` anywhere in this session, VM included.
    fn lookup(&self, name: &str) -> Option<&Value> {
        self.variables
            .get(name)
            .or_else(|| self.vm.user_value(name))
    }

    /// `.search <keyword>` — every place a keyword appears in what the session
    /// can see, with the source named on each hit.
    ///
    /// The four sources are the ones a lookup used to need four tools for: the
    /// registry's shapes (what `.sighelp` reads), the help text (what `:help`
    /// prints), this session's bindings (what `:vars` lists) and its history.
    /// Searching reads them and nothing else: no hit is executed, bound or moved
    /// to the front of anything.
    fn print_search(&self, keyword: &str) {
        match self.search_answer(keyword) {
            Ok(lines) => {
                for line in lines {
                    println!("{}", line);
                }
            }
            Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
        }
    }

    /// What `.search` has to say, or why it refuses the keyword.
    ///
    /// Every hit carries its source, and the whole answer is ordered by how
    /// closely the query names the thing: an exact name first, a name the query
    /// starts, then a match anywhere in the text. A keyword that matches nothing
    /// names each source as empty rather than printing a blank page, because "I
    /// looked here and found nothing" is the answer to "where is it?".
    fn search_answer(&self, keyword: &str) -> Result<Vec<String>, String> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err("Usage: .search <keyword>".to_string());
        }
        let query = keyword.to_lowercase();
        if query.chars().count() < MIN_SEARCH_KEYWORD {
            return Err(format!(
                "Error: .search needs at least {} characters; '{}' is too short.",
                MIN_SEARCH_KEYWORD, keyword
            ));
        }

        struct Hit {
            rank: u8,
            source: &'static str,
            text: String,
        }

        let mut hits = Vec::new();

        for (name, shape) in stdlib::BUILTIN_SIGNATURES {
            let lower_name = name.to_lowercase();
            let lower_shape = shape.to_lowercase();
            let rank = if lower_name == query {
                0
            } else if lower_name.starts_with(&query) {
                1
            } else if lower_shape.contains(&query) {
                2
            } else {
                continue;
            };
            hits.push(Hit {
                rank,
                source: "builtin",
                text: format!("{} — {}", name, shape.replace('\n', "; ")),
            });
        }

        for line in ReplCommand::help_lines() {
            let lower = line.to_lowercase();
            let rank = if lower.contains(&format!(":{} ", query))
                || lower.contains(&format!(":{},", query))
            {
                0
            } else if lower.contains(&format!(":{}", query)) {
                1
            } else if lower.contains(&query) {
                2
            } else {
                continue;
            };
            hits.push(Hit {
                rank,
                source: "help",
                text: line.trim().to_string(),
            });
        }

        for (name, value) in self.session_bindings() {
            let lower_name = name.to_lowercase();
            let rendered = format!("{} = {}", name, value);
            let rank = if lower_name == query {
                0
            } else if lower_name.starts_with(&query) {
                1
            } else if rendered.to_lowercase().contains(&query) {
                2
            } else {
                continue;
            };
            hits.push(Hit {
                rank,
                source: "binding",
                text: rendered,
            });
        }

        for index in 0..self.history.len() {
            let Some(entry) = self.history.get(index) else {
                continue;
            };
            // The line being run is already in the history by the time this
            // command sees it. It is the search itself, not something the search
            // found, and counting it would make every query match at least once —
            // including the one that is supposed to name each source as empty.
            if index + 1 == self.history.len()
                && matches!(
                    ReplCommand::parse(entry),
                    ReplCommand::Search(ref found) if found.trim().eq_ignore_ascii_case(keyword)
                )
            {
                continue;
            }
            let lower = entry.to_lowercase();
            let trimmed = lower.trim();
            let rank = if trimmed == query {
                0
            } else if trimmed.starts_with(&query) {
                1
            } else if lower.contains(&query) {
                2
            } else {
                continue;
            };
            hits.push(Hit {
                rank,
                source: "history",
                text: format!("{:4}  {}", index + 1, entry),
            });
        }

        if hits.is_empty() {
            let mut lines = vec![format!("No matches for '{}'.", keyword)];
            for source in ["builtin", "help", "binding", "history"] {
                lines.push(format!("  [{}] (no matches)", source));
            }
            return Ok(lines);
        }

        hits.sort_by_key(|hit| hit.rank);
        let mut lines = vec![format!("Search results for '{}':", keyword)];
        lines.extend(
            hits.into_iter()
                .map(|hit| format!("  [{}] {}", hit.source, hit.text)),
        );
        Ok(lines)
    }

    /// `.mem` — what the session is carrying, with every figure named.
    fn print_mem(&self) {
        for line in self.memory_answer() {
            println!("{}", line);
        }
    }

    /// What `.mem` has to say.
    ///
    /// Read-only by construction: the bindings are borrowed for their logical
    /// size and never cloned, and the history is read by index. A session with a
    /// five-megabyte text therefore answers without copying it, and asking twice
    /// cannot change what the second answer sees.
    fn memory_answer(&self) -> Vec<String> {
        let bindings = self.binding_sizes();
        let history_entries = self.history.len();
        let history_bytes = (0..history_entries)
            .filter_map(|index| self.history.get(index))
            .map(|entry| entry.len())
            .sum();
        weight::memory_lines(&bindings, history_entries, history_bytes)
    }

    /// Every binding's logical size, heaviest first.
    ///
    /// The session's own map holds `_`; the VM holds every name a `set`, `to` or
    /// `import` bound. The session's entry wins where both know a name, for the
    /// reason `:vars` prefers it: the VM holds a `Nothing` for `_`, not the last
    /// result.
    fn binding_sizes(&self) -> Vec<(String, usize)> {
        let mut sizes: Vec<(String, usize)> = self
            .variables
            .iter()
            .map(|(name, value)| (name.clone(), weight::value_bytes(value)))
            .collect();
        let known: HashSet<String> = sizes.iter().map(|(name, _)| name.clone()).collect();

        for name in self.vm.user_names() {
            if known.contains(&name) {
                continue;
            }
            if let Some(value) = self.vm.user_value(&name) {
                sizes.push((name, weight::value_bytes(value)));
            }
        }

        sizes.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
        sizes
    }

    /// `.profile` — the last multiline block, one figure per source line.
    fn print_profile(&self) {
        match self.profile_answer() {
            Ok(lines) => {
                for line in lines {
                    println!("{}", line);
                }
            }
            Err(message) => println!("{}", self.style.paint(Paint::Error, &message)),
        }
    }

    /// What `.profile` has to say, or why there is nothing to say.
    ///
    /// The absence is named against `:history`, which is where the user can see
    /// for themselves that no multiline block has run: "nothing to profile" with
    /// no way to check it is a refusal that looks like a bug.
    fn profile_answer(&self) -> Result<Vec<String>, String> {
        match &self.last_profile {
            Some(block) => Ok(weight::profile_lines(block)),
            None => Err(
                "No multiline block to profile: :history has no multi-line block that ran."
                    .to_string(),
            ),
        }
    }

    /// `:time <expression> [n times]` — wall time, and the mean of the runs.
    fn print_time(&mut self, code: &str) {
        let answer = self.time_answer(code);
        self.print_measurement(answer);
    }

    /// `:bench <expression> [n times]` — min, median, max and mean of the runs.
    fn print_bench(&mut self, code: &str) {
        let answer = self.bench_answer(code);
        self.print_measurement(answer);
    }

    fn print_measurement(&self, answer: Result<Vec<String>, String>) {
        match answer {
            Ok(lines) => {
                for line in lines {
                    println!("{}", line);
                }
            }
            Err(message) => {
                // The same painting contract as the run path: a rendered
                // failure keeps the reader's own source line plain, and a
                // one-line refusal — `.time` asked for no expression at all —
                // has no gutter, so it is painted whole.
                println!("{}", paint_diagnostic(&self.style, &message));
            }
        }
    }

    /// What `.time` has to say about `code`, or why it will not say it.
    fn time_answer(&mut self, code: &str) -> Result<Vec<String>, String> {
        let measurement = measure::split_runs(code, "time", measure::TIME_RUNS)?;
        let samples = self.time_runs(&measurement)?;
        Ok(measure::time_lines(
            "time",
            measurement.expression,
            &samples,
        ))
    }

    /// What `.bench` has to say about `code`, or why it will not say it.
    fn bench_answer(&mut self, code: &str) -> Result<Vec<String>, String> {
        let measurement = measure::split_runs(code, "bench", measure::BENCH_RUNS)?;
        let samples = self.time_runs(&measurement)?;
        Ok(measure::bench_lines(
            "bench",
            measurement.expression,
            &samples,
        ))
    }

    /// Runs the measured program once per requested run, in this session's own
    /// VM, and answers with how long each of them took.
    ///
    /// **The session's VM, not a fork.** A measurement taken at the prompt is a
    /// question about the session as it stands: `.time x + 1` has to read the
    /// `x` the session bound, and what the timed program binds is still there
    /// afterwards. [`Repl::evaluate_for_question`] forks for the opposite reason
    /// — a question must change nothing — which is the wrong trade here, since
    /// measuring `set hits to hits + 1` a hundred times and learning nothing
    /// about the session is not a measurement.
    ///
    /// **Analysis once, before any run.** A program that cannot run is refused
    /// before the clock starts, so the error is the language's own rather than a
    /// per-run failure inside a loop.
    ///
    /// **A failure stops the loop.** The error is reported once, by name, and
    /// the measurement ends: timing the same failure N times is N copies of one
    /// line, and the side effects before it happened once rather than N times.
    fn time_runs(
        &mut self,
        measurement: &measure::Measurement<'_>,
    ) -> Result<Vec<Duration>, String> {
        let program = parse_only(measurement.expression)
            .map_err(|error| failure_line(&self.style, measurement.expression, &error))?;
        analyzer::analyze_with_bound_names(&program, &self.session_names())
            .map_err(|error| failure_line(&self.style, measurement.expression, &error))?;

        let mut samples = Vec::with_capacity(measurement.runs);
        for _ in 0..measurement.runs {
            let started = Instant::now();
            let outcome = self.vm.run_quietly(&program);
            let elapsed = started.elapsed();
            // What a run said is dropped, and the buffer drained every run: a
            // measurement that printed its result once per run is a flood, and
            // `.bench say 1` is a thing a user will type.
            self.vm.take_output();
            samples.push(elapsed);
            outcome.map_err(|error| failure_line(&self.style, measurement.expression, &error))?;
        }
        Ok(samples)
    }

    fn print_ast(&self, code: &str) {
        match Lexer::tokenize(code) {
            Ok(tokens) => {
                let mut parser = Parser::new(tokens);
                match parser.parse() {
                    Ok(program) => {
                        println!("{:#?}", program);
                    }
                    Err(e) => {
                        println!("Parse error: {}", e);
                    }
                }
            }
            Err(e) => {
                println!("Lexer error: {}", e);
            }
        }
    }

    fn print_tokens(&self, code: &str) {
        match Lexer::tokenize(code) {
            Ok(tokens) => {
                for token in tokens {
                    println!("{:?}", token);
                }
            }
            Err(e) => {
                println!("Lexer error: {}", e);
            }
        }
    }

    /// `:bytecode <expression>` — what the expression compiles to, one line per
    /// instruction.
    ///
    /// Compiled through the same frontend `rb compile` uses and rendered by the
    /// same disassembler, and handed to neither the session's VM nor the disk:
    /// the chunk exists only as the text just printed, because a listing is
    /// something to read.
    fn print_bytecode(&self, code: &str) {
        self.print_code_answer("bytecode", code, bytecode_view::bytecode_lines(code));
    }

    /// `:asm <expression>` — the same chunk, annotated: the constants table
    /// above it and a comment naming the source line on every instruction.
    fn print_asm(&self, code: &str) {
        self.print_code_answer("asm", code, bytecode_view::asm_lines(code));
    }

    /// `.compare <expression>` — run the same program on both engines and say
    /// whether they answered alike.
    ///
    /// The session runs one engine, so this is the only way to ask the question
    /// at the prompt. Both sides are run on copies: the tree-walker on
    /// [`Vm::fork`], the bytecode VM on a fresh VM seeded with the session's
    /// readable bindings. Neither can bind a name, print a `say`, or leave a
    /// value in the session it was asked from.
    ///
    /// The comparison covers output as well as the final value, because `say`
    /// is part of what a program does. A failure is compared with its exact
    /// source position, so a position that moved on either engine is reported
    /// as a difference.
    fn print_compare(&self, code: &str) {
        match self.compare_answer(code) {
            Ok(lines) => {
                for line in lines {
                    println!("{}", line);
                }
            }
            Err(message) => println!("{}", paint_diagnostic(&self.style, &message)),
        }
    }

    /// What `.compare` has to say about `code`, or the refusal that stopped it
    /// before either engine ran.
    ///
    /// The frontend runs once, against the session's own names, and the bytecode
    /// is compiled from that same tree. A program that does not parse, fails the
    /// analyzer, or cannot be compiled is reported here once — comparing two
    /// absences would say AGREE about a program neither engine ran.
    fn compare_answer(&self, code: &str) -> Result<Vec<String>, String> {
        let code = code.trim();
        if code.is_empty() {
            return Err("Error: .compare needs an expression to run.".to_string());
        }
        let program = parse_only(code).map_err(|error| failure_line(&self.style, code, &error))?;
        analyzer::analyze_with_bound_names(&program, &self.session_names())
            .map_err(|error| failure_line(&self.style, code, &error))?;
        let chunk = crate::bytecode::compile_program(&program)
            .map_err(|error| failure_line(&self.style, code, &error))?;

        let mut walked = self.vm.fork();
        let walked_result = walked.run_quietly(&program);
        let walked_said = walked.take_output();

        let mut compiled = crate::bytecode::vm::BytecodeVm::new_session_in(self.vm.root());
        compiled.set_echo(false);
        for (name, value) in self.session_bindings() {
            compiled.seed_binding(&name, value);
        }
        self.seed_last_result_binding(&mut compiled);
        let compiled_result = compiled.run(&chunk);
        let compiled_said = compiled.take_output();

        let agree = Self::comparison_key(&walked_result, &walked_said)
            == Self::comparison_key(&compiled_result, &compiled_said);

        let mut lines = vec![format!(
            "  tree-walker: {}",
            Self::comparison_answer_text(&walked_result)
        )];
        if !walked_said.is_empty() {
            lines.push("  tree-walker said:".to_string());
            lines.extend(walked_said.iter().map(|line| format!("    {line}")));
        }
        lines.push(format!(
            "  bytecode:    {}",
            Self::comparison_answer_text(&compiled_result)
        ));
        if !compiled_said.is_empty() {
            lines.push("  bytecode said:".to_string());
            lines.extend(compiled_said.iter().map(|line| format!("    {line}")));
        }
        lines.push(if agree {
            "  AGREE".to_string()
        } else {
            "  DIFFER".to_string()
        });
        Ok(lines)
    }

    /// The answer one engine gave, as the line `.compare` prints beside it.
    ///
    /// Values use the language's own rendering so the two sides read the same
    /// way the prompt would show them. Failures name their kind, their message
    /// and — when the engine could place them — their line and column, because
    /// the position is half of what `.compare` is for.
    fn comparison_answer_text(result: &Result<Value, Error>) -> String {
        match result {
            Ok(value) => value.to_string(),
            Err(error) => match error.span() {
                Some(span) => format!("Error: {}: {} (at {span})", error.label(), error.message()),
                None => format!("Error: {}: {}", error.label(), error.message()),
            },
        }
    }

    /// The canonical form two engine answers are compared by.
    ///
    /// `Debug` rather than `Display` for a value: `5` and `"5"` print alike, and
    /// a comparison that called those two answers the same would be comparing
    /// how a value reads rather than what it is. Output is part of the key for
    /// the same reason — a program that said different things did different
    /// things even when it ended on the same value.
    fn comparison_key(result: &Result<Value, Error>, said: &[String]) -> String {
        let answer = match result {
            Ok(value) => format!("value:{value:?}"),
            Err(error) => match error.span() {
                Some(span) => format!("error:{}:{} at {span}", error.label(), error.message()),
                None => format!("error:{}:{}", error.label(), error.message()),
            },
        };
        format!("{said:?}\n{answer}")
    }

    /// Prints the header naming what was asked about, then the listing or the
    /// refusal.
    ///
    /// The header is the only thing here that is not the disassembler's own text,
    /// which is what lets the two be compared against `rb dis` byte for byte.
    fn print_code_answer(&self, command: &str, code: &str, answer: Result<Vec<String>, String>) {
        match answer {
            Ok(lines) => {
                println!("{command}: `{}`", code.trim());
                for line in lines {
                    println!("{}", line);
                }
            }
            Err(message) => {
                println!("{}", self.style.paint(Paint::Error, &message));
            }
        }
    }

    /// Prints [`TUTORIAL`], the guided tour a newcomer is walked through, and
    /// leaves the session on its first step so `.hint` has a step to answer for.
    ///
    /// From the first step again, wherever the reader had got to: a tour is a
    /// list of six things to try, and asking for it is asking for the list.
    fn show_tutorial(&mut self) {
        for line in tutorial_lines(&self.style) {
            println!("{line}");
        }
        self.tutorial_step = Some(0);
        self.tutorial_typed.clear();
    }

    /// Prints the hint for the step the session is on, or says how to start one.
    fn show_hint(&self) {
        for line in hint_lines(self.tutorial_step, &self.style) {
            println!("{line}");
        }
    }

    /// The editor the user named, from `$EDITOR`.
    ///
    /// `None` when it is unset or empty. An empty `EDITOR=` is the same as no
    /// editor at all, and spawning `""` would be a failure with a message about a
    /// program that does not exist rather than one about the variable the reader
    /// has to set.
    fn editor_program() -> Option<String> {
        std::env::var("EDITOR")
            .ok()
            .map(|editor| editor.trim().to_string())
            .filter(|editor| !editor.is_empty())
    }

    /// The program `.edit` came back with, or the message saying why there is
    /// none — and either way the session keeps whatever it was holding.
    ///
    /// `editor` is the program to run rather than the environment read here,
    /// because the environment is process-wide and a test cannot own it: the
    /// command passes [`Self::editor_program`], and a test passes a script it
    /// wrote, so the round trip is pinned without a real terminal editor and
    /// without one test's `$EDITOR` reaching another's.
    fn edit_in(&self, editor: Option<&str>, scratch_dir: &Path) -> Result<String, String> {
        let Some(editor) = editor else {
            return Err(
                ".edit has no editor to open: set EDITOR to the program you edit \
                 with, for example `export EDITOR=vi`"
                    .to_string(),
            );
        };
        let mut parts = editor.split_whitespace();
        let Some(program) = parts.next() else {
            return Err(format!("`{editor}` is not a program that can be run"));
        };
        let mut command = std::process::Command::new(program);
        command.args(parts);

        let scratch_dir = self.private_scratch_dir(scratch_dir)?;
        let scratch = scratch_dir.path().join("redblue-edit.rb");
        self.write_scratch_file(&scratch)?;

        // From here the scratch file holds the session's own block, and
        // `scratch_dir` goes out of scope on every way out of this function — a
        // return, a `?`, a panic. An edit that failed three times in a row must
        // not leave three copies of what the reader was writing in the temp
        // directory, and a removal written at the end of each path is one of
        // those paths getting it wrong.
        let status = command
            .arg(&scratch)
            .status()
            .map_err(|error| format!("could not run `{program}`: {error}"))?;
        if !status.success() {
            return Err(format!(
                "`{program}` exited with {status}; nothing was read back from it"
            ));
        }

        let edited = self.read_edited_block(&scratch, program)?;
        if edited.trim().is_empty() {
            return Err("the editor left the file empty, so there is nothing to run".to_string());
        }
        Ok(edited)
    }

    /// What `$EDITOR` saved, under the same limit a typed block is held to.
    ///
    /// `.edit` is a second way into the session and the block a session holds was
    /// never a rule about the keyboard: a runaway editor — a macro that filled a
    /// buffer, a `>` where a `s` was meant — wrote a file that no typed block
    /// could have produced, and it was read whole and parsed.
    ///
    /// The read is capped rather than the answer: `take` stops one byte past the
    /// limit, so a file of any size is a read of at most [`MAX_BLOCK_BYTES`] + 1
    /// bytes and the rest is never in memory. That byte over is what says "there
    /// was more than the limit", so a block exactly at it is still a block the
    /// session runs — the same boundary the typed path draws at `>`.
    fn read_edited_block(&self, path: &Path, program: &str) -> Result<String, String> {
        use std::io::Read;

        let unreadable = |error: std::io::Error| -> String {
            if error.kind() == std::io::ErrorKind::InvalidData {
                format!("what `{program}` saved to {} is not text", path.display())
            } else {
                format!(
                    "could not read back what `{program}` saved to {}: {error}",
                    path.display()
                )
            }
        };
        let mut block = String::new();
        std::fs::File::open(path)
            .map_err(unreadable)?
            .take(MAX_BLOCK_BYTES as u64 + 1)
            .read_to_string(&mut block)
            .map_err(unreadable)?;

        if Self::exceeds_block_limits(block.lines().count(), block.len()) {
            return Err(format!(
                "the block `{program}` saved is past what a session holds for one \
                 block — at most {MAX_BLOCK_LINES} lines or {MAX_BLOCK_BYTES} bytes — \
                 so nothing was read back from it"
            ));
        }
        Ok(block)
    }

    /// A directory under `parent` that only this user can reach, and the one the
    /// editor is opened over.
    ///
    /// `/tmp` is a world-writable directory that every local user shares, so a
    /// file written straight into it as `redblue-edit-<pid>.rb` is a name another
    /// user can predict — the process id is a small number — and pre-create as a
    /// symlink. `std::fs::write` follows such a link and truncates what it points
    /// at, so the buffer would have been written through it into a file the
    /// reader can write, and that path handed to `$EDITOR`.
    ///
    /// A name that is taken is a name this session does not write into, and a
    /// name that is free is not reused either — it is taken, not borrowed.
    /// `create_dir` is `mkdir`, not `mkdir -p`, so a directory planted under a
    /// serial with someone else's permissions is reported as taken and the search
    /// moves on; and because it was never entered, nothing of the session's was
    /// ever written inside it. The search runs [`SCRATCH_DIR_ATTEMPTS`] serials
    /// before it reports that it could not have a directory of its own, and what
    /// it reports then is the whole range it tried, not a generic failure.
    ///
    /// Nothing inside a directory it did make is reachable by anyone else, so
    /// nothing inside it can have been planted by anyone else either.
    fn private_scratch_dir(&self, parent: &Path) -> Result<ScratchDir, String> {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!("could not make a scratch directory in {parent:?}: {error}")
        })?;
        for serial in 0..SCRATCH_DIR_ATTEMPTS {
            let dir = parent.join(format!("redblue-edit-{}-{serial}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => {
                    // Owned from here, and before it is locked down: a
                    // `chmod` that failed is a failure this session made the
                    // directory for, so the directory goes with it.
                    let owned = ScratchDir::new(dir);
                    Self::lock_down_dir(owned.path())?;
                    return Ok(owned);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!(
                        "could not make {} for an edit: {error}",
                        dir.display()
                    ))
                }
            }
        }
        Err(format!(
            "could not make a directory of its own for an edit under {parent:?}: \
             every name from redblue-edit-{}-0 to redblue-edit-{}-{} was taken",
            std::process::id(),
            std::process::id(),
            SCRATCH_DIR_ATTEMPTS - 1
        ))
    }

    /// Takes away everyone else's access to `dir`, whatever the umask left of it.
    ///
    /// `create_dir` asks the kernel for `0o777 & ~umask`, so a directory made in a
    /// shared `/tmp` is normally `0755` — listable by every local user for as
    /// long as the editor is open. The file inside it is `0600` regardless, so
    /// what is private is the buffer; the directory is closed as well so that
    /// what a reader is working on is not announced by a name they did not choose.
    #[cfg(unix)]
    fn lock_down_dir(dir: &Path) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("could not make {} private: {error}", dir.display()))
    }

    #[cfg(not(unix))]
    fn lock_down_dir(_dir: &Path) -> Result<(), String> {
        // No mode to set here. What the file inside it was created with is still
        // this platform's own answer to who may read it.
        Ok(())
    }

    /// Writes the session's block to `path`, for an editor to open.
    ///
    /// `create_new` rather than `write`: the file is created by this call or not
    /// at all, so a symlink sitting at that path is a failure rather than
    /// something the buffer is written through. And `0o600` rather than whatever
    /// the umask leaves behind — the block is the reader's own, and for as long
    /// as the editor is open it does not need to be readable by anyone else.
    fn write_scratch_file(&self, path: &Path) -> Result<(), String> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(path)
            .map_err(|error| format!("could not write {}: {error}", path.display()))?;
        std::io::Write::write_all(&mut file, self.multiline_buffer.join("\n").as_bytes())
            .map_err(|error| format!("could not write {}: {error}", path.display()))
    }

    /// `.edit` over the block this session is holding, with the editor and the
    /// directory given rather than read from the process.
    ///
    /// This is the entry point the command uses and the one a test drives, so
    /// what is asserted afterwards — the buffer that survived a failed edit, the
    /// block that came back and ran — is asserted about the session's own state
    /// and not about a scratch file's leftovers.
    fn edit_with(&mut self, editor: Option<&str>, scratch_dir: &Path) -> Result<(), String> {
        let edited = self.edit_in(editor, scratch_dir)?;
        self.multiline_buffer.clear();
        self.in_multiline = false;
        match self.execute_code(&edited) {
            Ok(_) => Ok(()),
            Err(_) => {
                // The editor's block is the only copy of it there is, and the
                // buffer was cleared before the run on purpose — a block that ran
                // must not be left to be run again by the next line typed. A
                // block that did not run is the other case: clearing it first
                // threw away a typo at the end of a long program with no way back
                // into it, and `.edit` is the only route into the session for
                // anything longer than a line.
                self.multiline_buffer = edited.lines().map(str::to_string).collect();
                self.in_multiline = Self::needs_continuation(&edited);
                Err(
                    "nothing was run: the block the editor saved is back in the \
                     buffer — `.edit` to try again, or keep typing"
                        .to_string(),
                )
            }
        }
    }

    /// Opens `$EDITOR` over the block this session is holding, runs what comes
    /// back, and keeps everything when the editor could not be opened at all.
    fn edit_buffer(&mut self) {
        let editor = Self::editor_program();
        let scratch = std::env::temp_dir();
        if let Err(message) = self.edit_with(editor.as_deref(), &scratch) {
            println!(
                "{}",
                self.style.paint(Paint::Error, &format!("Error: {message}"))
            );
        }
    }

    /// Prints [`EXAMPLES`], which is the same list the tests at the bottom of
    /// this module run. Each one is code the session has run and the analyzer has
    /// accepted, so `:example` cannot advertise a feature that is not there — the
    /// old examples promised `say "Hello, {{name}}!"`, and `say` printed
    /// `Hello, {{name}}!`.
    fn show_examples(&self) {
        println!("Example Redblue Code:");
        println!();
        for (caption, source) in EXAMPLES {
            println!("  {}", caption);
            for line in source.lines() {
                println!("    {}", line);
            }
            println!();
        }
    }
}

/// A directory this session made for one `.edit`, and the thing that takes it
/// away again.
///
/// The removal is in `drop`, not at the end of the edit, because an edit has
/// more ways out than the one it succeeds by: the editor is not there, it exits
/// badly, its save cannot be read back, the block it saved is past what a
/// session holds. A removal written on each of those is a list to keep in step
/// with the paths above it, and a list is exactly what grows a new path and
/// forgets it. Owned rather than borrowed, so holding this is what makes the
/// directory exist: nobody can reach the file inside without going through it.
#[derive(Debug)]
struct ScratchDir(PathBuf);

impl ScratchDir {
    /// Makes `path` a directory this session owns.
    fn new(path: PathBuf) -> Self {
        ScratchDir(path)
    }

    /// The directory the editor is opened over.
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        // Whether this succeeds is not something to report over an edit that
        // already failed: the block the user was writing is in the session, and
        // this is the temporary directory, which the operating system reclaims
        // anyway.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Default for Repl {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{farewell, Repl, SessionEnd};
    use crate::repl::editor::{Line, LineSource};
    use crate::value::Value;

    /// Where the `.rb` file under test is written, inside the project checkout
    /// rather than in a user's temp directory.
    fn scratch_file(name: &str, source: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/repl-load");
        std::fs::create_dir_all(&dir).expect("scratch directory should be creatable");
        let path = dir.join(format!("{}-{}-{}.rb", name, std::process::id(), serial));
        std::fs::write(&path, source).expect("the file should be writable");
        path
    }

    /// Where a non-`.rb` file under test — a history file — is written.
    fn scratch_path(name: &str, extension: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/repl-session");
        std::fs::create_dir_all(&dir).expect("scratch directory should be creatable");
        let path = dir.join(format!(
            "{}-{}-{}.{}",
            name,
            std::process::id(),
            serial,
            extension
        ));
        std::fs::write(&path, "").expect("the file should be creatable");
        path
    }

    /// A path under `target/tmp/` that nothing has written to.
    ///
    /// For the file a call *would* have written if it were allowed to write
    /// it: the assertion is that the file is not there afterwards, so the path
    /// has to be one that is not there to begin with. The serial keeps two
    /// tests running in parallel from sharing a path.
    fn unwritten_path(name: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/repl-debug-watch");
        std::fs::create_dir_all(&dir).expect("scratch directory should be creatable");
        let path = dir.join(format!("{}-{}-{}.txt", name, std::process::id(), serial));
        let _ = std::fs::remove_file(&path);
        path
    }

    /// A directory under `target/tmp/` for a test that needs one, named after
    /// the test so two running in parallel cannot collide.
    fn scratch_dir(name: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/repl-debug-dirs");
        let dir = base.join(format!("{}-{}-{}", name, std::process::id(), serial));
        std::fs::create_dir_all(&dir).expect("scratch directory should be creatable");
        dir
    }

    /// Feeds `lines` to the session one at a time, as the read loop does: each line
    /// is recorded in the history before it is dispatched, because that is the
    /// order the loop keeps them in.
    fn feed(repl: &mut Repl, lines: &[&str]) {
        for line in lines {
            repl.history.push((*line).to_string());
            if repl.handle_command(line) {
                continue;
            }
            repl.execute_line(line);
        }
    }

    /// Feeds `count` copies of `line` to a session, as a piped input would.
    fn feed_repeatedly(repl: &mut Repl, line: &str, count: usize) {
        for _ in 0..count {
            repl.history.push(line.to_string());
            repl.execute_line(line);
        }
    }

    /// `.compare`, driven through the answer the command prints.
    ///
    /// The command is read-only by construction: the tree-walker runs on a
    /// fork and the bytecode VM on a fresh VM seeded from the session. Each
    /// test here pins one half of what makes that worth having — that the two
    /// values are both shown, that a real difference is called one, that a
    /// failing program does not become "agreement about nothing", and that no
    /// side effect reaches the session it was asked from.
    mod comparison {
        use super::{feed, Repl};

        #[test]
        fn compare_prints_both_values_and_agree() {
            let repl = Repl::new();

            let answer = repl
                .compare_answer("1 + 2")
                .expect("both engines can run arithmetic");
            let joined = answer.join("\n");

            assert!(
                answer.iter().any(|line| line.contains("tree-walker: 3")),
                "the tree-walker's value is printed: {joined}"
            );
            assert!(
                answer
                    .iter()
                    .any(|line| line.contains("bytecode:") && line.ends_with('3')),
                "the bytecode VM's value is printed beside it: {joined}"
            );
            assert!(
                answer.iter().any(|line| line.trim() == "AGREE"),
                "and the verdict word is its own line, so printing one side twice                  cannot pass this test: {joined}"
            );
        }

        #[test]
        fn edge_compare_reports_agreement_when_both_engines_place_a_failure_identically() {
            let _serial = crate::value::cycle_test_lock();
            {
                // Both engines carry the failing statement's exact source column,
                // so a failure inside a function is placed at the call's column by
                // both and `.compare` reports agreement on the whole answer,
                // position included.
                let repl = Repl::new();

                let answer = repl
                    .compare_answer("to f(n)\n    give back sqrt(\"x\")\nend\nsay f(1)")
                    .expect("the program compiles and both engines run it");
                let joined = answer.join("\n");

                assert!(
                    answer.iter().any(|line| line.trim() == "AGREE"),
                    "identical failures including position agree: {joined}"
                );
                assert_eq!(
                    joined
                        .matches("sqrt was called with arguments it cannot use")
                        .count(),
                    2,
                    "both failures are named, one per engine: {joined}"
                );
                assert!(
                    joined.matches("(at 2:5)").count() == 2 && !joined.contains("2:1"),
                    "both engines report the failing statement's exact column: {joined}"
                );
            }
            crate::value::collect_cycles();
        }

        #[test]
        fn edge_compare_key_reports_difference_when_one_engine_moves_a_failure() {
            // `.compare` keys failures by label, message and exact position, so
            // moving either engine's reported column makes the two differ.
            let failure = |column| {
                Err::<crate::value::Value, crate::error::Error>(crate::error::Error::Runtime(
                    "sqrt was called with arguments it cannot use".to_string(),
                    crate::error::Span::new(2, column),
                ))
            };
            let walked = failure(5);
            let compiled_same = failure(5);
            let compiled_moved = failure(1);

            assert_eq!(
                Repl::comparison_key(&walked, &[]),
                Repl::comparison_key(&compiled_same, &[]),
                "an identical failure position compares equal"
            );
            assert_ne!(
                Repl::comparison_key(&walked, &[]),
                Repl::comparison_key(&compiled_moved, &[]),
                "a moved failure column must be reported as a difference"
            );
        }

        #[test]
        fn edge_compare_with_no_argument_is_a_usage_error() {
            use crate::repl::commands::ReplCommand;

            assert_eq!(
                ReplCommand::parse(".compare"),
                ReplCommand::MissingArgument {
                    command: "compare",
                    usage: "<expression>"
                },
                "a bare .compare says what it needs instead of running an empty program"
            );

            let repl = Repl::new();
            let refusal = repl
                .compare_answer("   ")
                .expect_err("nothing to compare is not an agreement");
            assert!(
                refusal.contains(".compare needs an expression"),
                "the refusal names the command and what is missing: {refusal}"
            );
        }

        #[test]
        fn edge_compare_leaves_the_session_vm_and_its_bindings_untouched() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set counter to 7"]);
            let before = repl.session_bindings();

            let answer = repl
                .compare_answer("counter + 1")
                .expect("both engines can read the session's binding");
            assert!(
                answer.iter().any(|line| line.trim() == "AGREE"),
                "the seeded bytecode side reads the same value: {:?}",
                answer
            );

            assert_eq!(
                repl.session_bindings(),
                before,
                "the comparison did not bind, rebind or add a name in the session"
            );
            assert_eq!(
                repl.lookup("counter").map(ToString::to_string),
                Some("7".to_string()),
                "and the name it read still holds what it held"
            );
        }

        #[test]
        fn edge_compare_runs_a_side_effect_once_on_each_engine() {
            let repl = Repl::new();

            let answer = repl
                .compare_answer("say \"tick\"")
                .expect("both engines can say one line");
            let joined = answer.join("\n");

            assert!(
                answer.iter().any(|line| line == "  tree-walker said:"),
                "the tree-walker's output is attributed to it: {joined}"
            );
            assert!(
                answer.iter().any(|line| line == "  bytecode said:"),
                "and so is the bytecode VM's: {joined}"
            );
            assert_eq!(
                answer.iter().filter(|line| line.trim() == "tick").count(),
                2,
                "one output line per engine, so the effect was never doubled: {joined}"
            );
            assert_eq!(
                joined.matches("tick").count(),
                2,
                "and the program's text is not echoed back as if it had said it: {joined}"
            );
            assert!(
                repl.last_output.is_empty(),
                "the session's own last output is still empty: {:?}",
                repl.last_output
            );
        }

        #[test]
        fn edge_compare_reports_a_compile_failure_once() {
            let repl = Repl::new();

            let refusal = repl
                .compare_answer("1 +")
                .expect_err("a program that does not parse cannot be compared");
            assert!(
                refusal.contains("ParserError"),
                "the compile error is reported, not an absence on each side: {refusal}"
            );
            assert_eq!(
                refusal
                    .lines()
                    .filter(|line| line.starts_with("Error:"))
                    .count(),
                1,
                "and it is reported once: {refusal}"
            );
            assert!(
                !refusal.contains("AGREE") && !refusal.contains("DIFFER"),
                "nothing was compared, so there is no verdict: {refusal}"
            );
        }

        #[test]
        fn edge_compare_agrees_on_unicode_nesting_and_a_numeric_boundary() {
            let repl = Repl::new();

            for (program, needle) in [
                // Unicode, including a combining mark and an emoji, through a
                // nested list and record: the two engines render the same value.
                (r#"[["héllo 😀", { 鍵: ["e\u0301", 1] }]]"#, "😀"),
                // A numeric boundary neither engine can answer as a value: the
                // failure is compared too, and both place it on line 1.
                ("1 / 0", "Division by zero"),
            ] {
                let answer = repl
                    .compare_answer(program)
                    .unwrap_or_else(|error| panic!("{program:?} must be compared: {error}"));
                let joined = answer.join("\n");

                assert!(
                    answer.iter().any(|line| line.trim() == "AGREE"),
                    "{program:?} agreed on both engines: {joined}"
                );
                assert!(
                    joined.contains(needle),
                    "{program:?} names {needle:?} in its answer: {joined}"
                );
            }
        }

        #[test]
        fn edge_compare_runs_a_ten_kilobyte_program_on_both_engines() {
            let script = format!(
                "set payload to \"{}\"\ntext.length(payload)",
                "a".repeat(10 * 1024)
            );
            assert!(
                script.len() >= 10 * 1024,
                "the fixture is the size the edge asks for: {} bytes",
                script.len()
            );
            let repl = Repl::new();

            let answer = repl
                .compare_answer(&script)
                .expect("a ten-kilobyte program is still a program");
            let joined = answer.join("\n");

            assert!(
                answer.iter().any(|line| line.trim() == "AGREE"),
                "both engines finished and answered the same thing: {joined}"
            );
            assert!(
                answer
                    .iter()
                    .any(|line| line.contains("tree-walker: 10240")),
                "and the value is the one the program computes: {joined}"
            );
        }
    }

    /// A line source that answers with what the test tells it to, so the read
    /// loop can be driven through the parts a terminal owns — an interrupt, end
    /// of input, a failed read — without one.
    struct ScriptedSource {
        lines: std::collections::VecDeque<io::Result<Line>>,
        /// Every prompt the session asked at, in the order it asked.
        ///
        /// Recorded rather than discarded because the prompt is the whole subject
        /// of the continuation-numbering and `:prompt` tests: what a session
        /// prints at the user is only observable from the reader's side.
        prompts: Vec<String>,
        /// Every palette the session handed over, in the order it did.
        ///
        /// The prompt and the line are painted by the source, so a `:theme`
        /// switch is only immediate if the source actually receives the new
        /// style. Recording it is how a test can see that handover.
        styles: Vec<crate::repl::style::Style>,
    }

    impl ScriptedSource {
        fn new(lines: Vec<io::Result<Line>>) -> Self {
            Self {
                lines: lines.into_iter().collect(),
                prompts: Vec::new(),
                styles: Vec::new(),
            }
        }

        /// The prompts the session asked at, in order.
        fn prompts(&self) -> &[String] {
            &self.prompts
        }

        /// The styles the session handed over, in order.
        fn styles(&self) -> &[crate::repl::style::Style] {
            &self.styles
        }
    }

    impl LineSource for ScriptedSource {
        fn read_line(&mut self, prompt: &str) -> io::Result<Line> {
            self.prompts.push(prompt.to_string());
            self.lines.pop_front().unwrap_or(Ok(Line::Eof))
        }

        fn set_style(&mut self, style: crate::repl::style::Style) {
            self.styles.push(style);
        }
    }

    /// Runs the read loop over `source`, the way [`Repl::run`] runs it over a
    /// terminal.
    fn drive(repl: &mut Repl, source: &mut ScriptedSource) -> SessionEnd {
        let names = Rc::new(RefCell::new(repl.session_names()));
        repl.session_loop(source, &names)
    }

    /// An editor with no names and no history file of its own, over `path`.
    fn editor_at(path: Option<PathBuf>) -> crate::repl::editor::EditSource {
        crate::repl::editor::EditSource::new(Rc::new(RefCell::new(Vec::new())), path)
            .expect("an editor that never reads a line should be creatable")
    }

    #[test]
    fn a_session_restores_what_a_previous_one_typed_and_not_the_history_files_header() {
        let path = scratch_path("restored", "history");
        std::fs::remove_file(&path).expect("the empty scratch file should be removable");

        let mut previous = editor_at(Some(path.clone()));
        previous.record("set restored_probe to 1");
        previous
            .save(&path)
            .expect("the history file should be writable");

        let restored = editor_at(Some(path));
        let mut repl = Repl::new();
        repl.restore_history(&restored);

        assert_eq!(
            repl.history.search("set restored_probe to 1"),
            Some("set restored_probe to 1".to_string()),
            "the line the previous session typed is in this session's history"
        );
        assert_eq!(
            repl.history.search("#"),
            None,
            "and the history file's own version header is not a line anyone typed"
        );
    }

    #[test]
    fn interrupt_abandons_the_line_and_keeps_the_session_alive() {
        let mut repl = Repl::new();
        let mut source = ScriptedSource::new(vec![
            Ok(Line::Text("set half_written to ".to_string())),
            Ok(Line::Interrupted),
            Ok(Line::Text("set after_interrupt to 7".to_string())),
            Ok(Line::Eof),
        ]);

        let end = drive(&mut repl, &mut source);

        assert_eq!(
            end,
            SessionEnd::Eof,
            "Ctrl-C does not end the session; the run after it still reached end of input"
        );
        assert!(
            repl.complete("after_interrupt")
                .contains(&"after_interrupt".to_string()),
            "the line typed after the interrupt ran"
        );
        assert!(
            !repl
                .complete("half_written")
                .contains(&"half_written".to_string()),
            "the line the interrupt abandoned did not run"
        );
        assert_eq!(repl.history.search("half_written"), None);
    }

    #[test]
    fn edge_control_d_ends_the_session_with_the_farewell_it_always_printed() {
        let mut repl = Repl::new();
        let mut source =
            ScriptedSource::new(vec![Ok(Line::Text("2 + 3".to_string())), Ok(Line::Eof)]);

        assert_eq!(
            drive(&mut repl, &mut source),
            SessionEnd::Eof,
            "end of input ends the session cleanly"
        );
        assert_eq!(
            farewell(SessionEnd::Eof),
            "Goodbye!",
            "and it is the farewell the session has always printed"
        );
        assert_eq!(farewell(SessionEnd::Quit), "Goodbye!");
        assert_eq!(
            farewell(SessionEnd::InputError),
            "Goodbye!",
            "even a terminal that goes away is a session that ends, not a panic"
        );
    }

    /// The sub-REPL is a session *inside* the session, and what `.back` owes
    /// the user is the session that was left: every piece of parent-owned state
    /// byte-identical, and one parent line typed after `.back` running in the
    /// parent rather than in the sub-REPL.
    ///
    /// This drives the real read loop through a sub-REPL that binds a name,
    /// registers a watch, opens and closes a block, inspects frames and
    /// returns — then checks the history (which lines the parent believes were
    /// typed at its prompt — and it is every sub-REPL line that must *not* be
    /// there), the transcript, the definitions, the VM's bindings, and the
    /// line buffer the `repeat` block could have leaked into.
    #[test]
    fn a_debug_sub_repl_leaves_the_parent_session_untouched() {
        let mut repl = Repl::new();
        repl.execute_line("set parent_value to 42");
        let transcript_before = repl.transcript.markdown();

        let mut source = ScriptedSource::new(vec![
            Ok(Line::Text(".debug".to_string())),
            Ok(Line::Text("set scratch_value to 99".to_string())),
            Ok(Line::Text(".watch parent_value".to_string())),
            Ok(Line::Text(".stack".to_string())),
            Ok(Line::Text(".locals".to_string())),
            Ok(Line::Text("repeat 2 times".to_string())),
            Ok(Line::Text(
                "set scratch_value to scratch_value + 1".to_string(),
            )),
            Ok(Line::Text("end".to_string())),
            Ok(Line::Text("99 + 2".to_string())),
            Ok(Line::Text(".back".to_string())),
            Ok(Line::Text("set resumed to 1".to_string())),
            Ok(Line::Eof),
        ]);
        drive(&mut repl, &mut source);

        let history: Vec<String> = (0..repl.history.len())
            .filter_map(|index| repl.history.get(index).cloned())
            .collect();
        assert_eq!(
            history,
            [".debug".to_string(), "set resumed to 1".to_string()],
            "the parent's history is the lines typed at the parent prompt, and \
             none of the sub-REPL's"
        );

        let transcript = repl.transcript.markdown();
        assert!(
            transcript.starts_with(&transcript_before),
            "everything the parent's transcript held before the sub-REPL opened \
             is still there, first and unchanged"
        );
        assert!(
            !transcript.contains("scratch_value")
                && !transcript.contains(".watch")
                && !transcript.contains("repeat 2 times"),
            "nothing the sub-REPL ran or was asked belongs in the parent's \
             transcript"
        );
        assert!(
            transcript.contains("set resumed to 1"),
            "and the line typed after .back is recorded as the parent's own"
        );

        assert!(
            !repl.definitions.contains_key("scratch_value")
                && repl.definitions.contains_key("resumed"),
            "the parent records what the parent bound: resumed yes, the \
             sub-REPL's scratch_value never"
        );
        assert_eq!(
            repl.vm.user_value("parent_value").map(ToString::to_string),
            Some("42".to_string()),
            "the binding the parent session had is still there, unchanged"
        );
        assert_eq!(
            repl.vm.user_value("scratch_value"),
            None,
            "and the names the sub-REPL bound are not in the parent's VM"
        );
        assert_eq!(
            repl.vm.user_value("resumed").map(ToString::to_string),
            Some("1".to_string()),
            "the line typed after .back ran in the parent's VM"
        );

        assert!(
            repl.debug_repl.is_none(),
            ".back closed the sub-REPL: the resumed line reached the parent"
        );
        assert!(
            repl.multiline_buffer.is_empty() && !repl.in_multiline,
            "the block typed inside the sub-REPL never touched the parent's \
             line buffer"
        );
        assert!(
            !repl.variables.contains_key("_"),
            "the sub-REPL's last result — 99 + 2 answered 101 there — never \
             became the parent's _"
        );
        assert!(
            source.prompts().iter().any(|prompt| prompt == "debug> "),
            "the sub-REPL's lines were read at the sub-REPL's prompt, which is \
             what put them outside the parent to begin with"
        );
    }

    use super::debug_repl::{read_source, BANNER, NO_DEBUG_SESSION};

    /// A file run *inside* the sub-REPL is watched like anything else — which
    /// is the reason `.run` is a sub-REPL command and not only the session's.
    ///
    /// A file run at `.debug` time is run before there is a watch to see it, so
    /// the only way to watch a file is to run it after the watches are set. The
    /// file below adds one to `x` three times; the watch was set on the `x` the
    /// parent session already held, so the first stop takes its baseline and
    /// every later change is a report.
    #[test]
    fn debug_a_file_can_be_watched_while_it_runs() {
        let mut repl = Repl::new();
        repl.execute_line("set x to 0");
        let path = scratch_file(
            "watched",
            "set x to x + 1\nset x to x + 1\nset x to x + 1\n",
        );
        let run = format!(".run {}", path.display());

        let answers = repl.debug_session(&[".debug", ".watch x", &run, ".back"]);

        let reports: Vec<&str> = answers
            .iter()
            .map(String::as_str)
            .filter(|line| line.starts_with("watch x = "))
            .collect();
        assert_eq!(
            reports,
            ["watch x = 1", "watch x = 2", "watch x = 3"],
            "every change the file made was reported, and nothing else was; \
             it answered:\n{}",
            answers.join("\n")
        );
    }

    /// A file the sub-REPL is asked to run and cannot read is one reported
    /// failure — and the session that asked for it is still a session.
    ///
    /// The failure is asserted on the read itself and not only on the wording
    /// of the message: the message is a report, the read is the failure.
    #[test]
    fn edge_a_run_of_a_file_that_cannot_be_read_reports_the_failure_and_the_session_goes_on() {
        let mut repl = Repl::new();
        let missing = "definitely_missing_phase062.rb";

        let answers =
            repl.debug_session(&[".debug", ".run definitely_missing_phase062.rb", ".stack"]);

        assert!(
            read_source(missing).is_err(),
            "the file really is not there: everything above rests on the read \
             failing rather than on the wording of a message"
        );
        assert!(
            answers
                .iter()
                .any(|line| line.starts_with("Error: cannot read 'definitely_missing_phase062.rb'")),
            "the failed read is reported with the file it wanted; it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            answers.iter().any(|line| line == "No live frames."),
            "and the session is still a session: .stack answers inside it — \
             it answered:\n{}",
            answers.join("\n")
        );
    }

    /// A file whose source does not parse is a reported failure, and the
    /// session that ran it is still a session.
    ///
    /// The file is malformed on purpose — `set x to` with nothing after it —
    /// and the failure is asserted on the parse as well as on the message.
    #[test]
    fn edge_a_run_of_a_file_that_does_not_parse_reports_the_failure_and_the_session_goes_on() {
        let mut repl = Repl::new();
        let path = scratch_file("malformed", "set x to\n");
        let run = format!(".run {}", path.display());

        let answers = repl.debug_session(&[".debug", &run, ".stack"]);

        assert!(
            crate::repl::parse_only("set x to").is_err(),
            "the file really is malformed: everything above rests on the parse \
             failing rather than on the wording of a message"
        );
        assert!(
            answers.iter().any(|line| line.starts_with("Error:")),
            "the malformed file is reported as a failure; it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            answers.iter().any(|line| line == "No live frames."),
            "and the session that ran it is still a session: .stack answers \
             inside it — it answered:\n{}",
            answers.join("\n")
        );
    }

    /// A file is a file whatever it is called: the suffix is the fallback for a
    /// path that is not there, not the only way in.
    ///
    /// The file here is called `.txt`, and holds Redblue source. Before the
    /// suffix rule was the only rule, `.debug <this file>` was parsed as code
    /// and failed on the dot.
    #[test]
    fn debug_a_file_whose_name_is_not_rb_is_read_when_it_exists() {
        let mut repl = Repl::new();
        let path = scratch_path("debug-source", "txt");
        std::fs::write(&path, "set y to 41\ny + 1\n").expect("the scratch file should be writable");
        let argument = path.display().to_string();

        let answers = repl.debug_session(&[&format!(".debug {argument}"), ".back"]);

        assert!(
            answers.iter().any(|line| line == "= 42"),
            "the file was read and run, not parsed as an expression; it answered:\n{}",
            answers.join("\n")
        );
    }

    /// `.debug <relative file>` reads where the session reads, not where the
    /// process happens to be: the file below exists only in the directory the
    /// session moved to, so finding it at all proves the resolution.
    #[test]
    fn edge_debug_resolves_a_relative_file_against_the_session_directory() {
        let dir = scratch_dir("debug-relative");
        std::fs::write(
            dir.join("relative-probe.rb"),
            "set from_debug to 68\nfrom_debug\n",
        )
        .expect("the scratch file should be writable");

        let mut repl = Repl::new();
        repl.change_directory(&dir.display().to_string())
            .expect("the scratch directory exists");

        let answers = repl.debug_session(&[".debug relative-probe.rb", ".back"]);

        assert!(
            answers.iter().any(|line| line == "= 68"),
            "the relative file was read from the session directory and run; it \
             answered:\n{}",
            answers.join("\n")
        );
    }

    /// `.watch` with no expression is a question about the watches the session
    /// holds, and is answered with them — a session that holds none says so.
    ///
    /// Three shapes are pinned here: a session with no watch at all, a session
    /// with exactly one, and a session with the same expression watched twice.
    /// The last is two watches, not one — each compares against the value it
    /// last saw, and neither shares state with the other.
    #[test]
    fn debug_watch_with_no_argument_lists_the_watches_the_session_holds() {
        let mut repl = Repl::new();

        let answers = repl.debug_session(&[
            ".debug",
            ".watch",
            ".watch x",
            ".watch",
            ".watch x",
            ".watch \"héllo\"",
            ".watch",
        ]);

        assert!(
            answers.iter().any(|line| line == "No watches."),
            "a session that holds no watch says so rather than nothing; it \
             answered:\n{}",
            answers.join("\n")
        );
        assert!(
            answers
                .iter()
                .any(|line| line == "Watching 1 expression(s):"),
            "one watch is one watch; it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            answers
                .iter()
                .any(|line| line == "Watching 3 expression(s):"),
            "the same expression watched twice is two watches, and a third one \
             is a third; it answered:\n{}",
            answers.join("\n")
        );
        let final_listing = answers
            .iter()
            .rposition(|line| line == "Watching 3 expression(s):")
            .map(|index| &answers[index + 1..])
            .expect("the session listed the three watches it holds");
        let x_rows = final_listing
            .iter()
            .filter(|line| line.as_str() == "  x")
            .count();
        assert_eq!(
            x_rows,
            2,
            "the duplicate watch is listed twice, once per watch; it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            final_listing
                .iter()
                .any(|line| line.as_str() == "  \"héllo\""),
            "a watch on text is listed by the text it watches, whatever the \
             text is; it answered:\n{}",
            answers.join("\n")
        );
    }

    /// A constant declared inside a frame is that frame's own binding, and
    /// `.locals` shows it.
    ///
    /// A `constant` binds a global, exactly as a `set` that reaches one does —
    /// and exactly as that `set` does, it belongs to the frame that wrote it.
    /// Before the frame's writes were tracked for constants as well as for
    /// `set`, the name was written and then never listed.
    #[test]
    fn debug_locals_shows_a_constant_the_frame_declared() {
        let _serial = crate::value::cycle_test_lock();
        let mut repl = Repl::new();
        feed(
            &mut repl,
            &[
                "to inner()",
                "constant LIMIT to 5",
                "say \"inside\"",
                "end",
                "to outer()",
                "inner()",
                "end",
            ],
        );

        let answers = repl.debug_session(&[".debug outer()", ".locals", ".back"]);

        assert!(
            answers.iter().any(|line| line == "  LIMIT = 5"),
            "the constant the frame declared is one of the frame's bindings; \
             it answered:\n{}",
            answers.join("\n")
        );
    }

    /// The three-deep chain a `.stack` inside the sub-REPL must name, outermost
    /// frame first. The last statement the program steps in is `set deep to 7`,
    /// deep inside `inner`, which is the step the stack is read at.
    #[test]
    fn debug_stack_names_a_three_deep_call_chain() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut repl = Repl::new();
            feed(
                &mut repl,
                &[
                    "to inner()",
                    "set deep to 7",
                    "end",
                    "to middle()",
                    "inner()",
                    "end",
                    "to outer()",
                    "middle()",
                    "end",
                ],
            );

            let answers = repl.debug_session(&[".debug outer()", ".stack", ".back"]);

            let expected = ["Call stack (3 frames):", "  outer", "  middle", "  inner"];
            let named = answers.windows(expected.len()).any(|window| {
                window
                    .iter()
                    .map(String::as_str)
                    .eq(expected.iter().copied())
            });
            assert!(
                named,
                ".stack should name all three frames in call order; it answered:\n{}",
                answers.join("\n")
            );
        }
        crate::value::collect_cycles();
    }

    /// `.watch` reporting exactly the steps where its value changed, and no
    /// others — across a loop, typed block by block the way a sub-REPL holds it.
    ///
    /// Four statements run once the watch is set — the `repeat`, then the body
    /// it runs three times — and `x` changes on three of them. The `repeat`
    /// sees the value the watch took as its baseline and must say nothing;
    /// every other step must speak.
    #[test]
    fn debug_watch_reports_only_the_steps_where_the_value_changed() {
        let mut repl = Repl::new();

        let answers = repl.debug_session(&[
            ".debug",
            "set x to 0",
            ".watch x",
            "repeat 3 times",
            "set x to x + 1",
            "end",
            ".back",
        ]);

        let reports: Vec<&str> = answers
            .iter()
            .map(String::as_str)
            .filter(|line| line.starts_with("watch x = "))
            .collect();
        assert_eq!(
            reports,
            ["watch x = 1", "watch x = 2", "watch x = 3"],
            "a watch reports each changed step once and the unchanged ones never; \
             it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            answers.iter().any(|line| line == "Watching x."),
            "registering a watch says so; it answered:\n{}",
            answers.join("\n")
        );
    }

    /// `.locals` answering about the frame the program stepped in — its own
    /// bindings, sorted — and about nothing that belongs to the frames above
    /// it: the caller's local and a global the caller overwrote must both be
    /// absent while the callee runs, even though the callee could see the
    /// global through Redblue's own scoping.
    ///
    /// The step read at is the *last* one the program takes, deep inside
    /// `inner`: `set stopped to inner_var` fires before it runs, so `stopped`
    /// itself is not yet bound — locals are what the frame held *at* the stop,
    /// which is the whole point of reading them there.
    #[test]
    fn debug_locals_shows_the_stepped_frame_and_not_the_callers() {
        let _serial = crate::value::cycle_test_lock();
        let mut repl = Repl::new();
        feed(
            &mut repl,
            &[
                "set shared to 1",
                "to inner(param)",
                "set inner_var to param + 1",
                "set stopped to inner_var",
                "end",
                "to outer()",
                "set outer_var to 9",
                "set shared to 2",
                "inner(10)",
                "end",
            ],
        );

        let answers = repl.debug_session(&[".debug outer()", ".locals", ".back"]);

        assert!(
            answers.iter().any(|line| line == "  param = 10"),
            "the frame's parameter should be listed; it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            answers.iter().any(|line| line == "  inner_var = 11"),
            "the frame's own local should be listed; it answered:\n{}",
            answers.join("\n")
        );
        let leaked: Vec<&str> = answers
            .iter()
            .map(String::as_str)
            .filter(|line| line.starts_with("  outer_var") || line.starts_with("  shared"))
            .collect();
        assert!(
            leaked.is_empty(),
            ".locals should not show the caller's local or its global writes; \
             it also answered:\n{}",
            answers.join("\n")
        );
    }

    /// `.debug` with no argument at all: the session opens, runs nothing, and
    /// says what it is — the empty program is not an error and not a prompt
    /// that goes unanswered, and `.back` from it returns like any other.
    #[test]
    fn edge_a_bare_debug_opens_a_session_and_runs_nothing() {
        let mut repl = Repl::new();

        let answers = repl.debug_session(&[".debug", ".back", ".stack"]);

        assert_eq!(
            answers.first().map(String::as_str),
            Some(BANNER),
            "a bare .debug opens with the banner; it answered:\n{}",
            answers.join("\n")
        );
        assert_eq!(
            answers.get(1),
            Some(&NO_DEBUG_SESSION.to_string()),
            "and .back from it returned: the next line answered outside any \
             sub-REPL; it answered:\n{}",
            answers.join("\n")
        );
    }

    /// An expression that does not parse cannot be watched — registration is
    /// where that is found, before any run would be asked to observe it — and
    /// finding it must not cost the session. The sub-REPL stays open, `.stack`
    /// still answers for a session that has stepped nowhere, and `.back`
    /// returns.
    #[test]
    fn edge_a_watch_that_cannot_parse_fails_and_the_session_goes_on() {
        let mut repl = Repl::new();

        let answers = repl.debug_session(&[".debug", ".watch 1 +", ".stack", ".back"]);

        assert!(
            answers
                .iter()
                .any(|line| line.starts_with("Error: ") && line.contains("1 +")),
            "an unparseable watch is a reported failure, not a watch; it \
             answered:\n{}",
            answers.join("\n")
        );
        assert!(
            crate::repl::parse_only("1 +").is_err(),
            "the whole behaviour rests on this: `1 +` is not an expression, so \
             there is nothing a run could ever evaluate to watch it"
        );
        assert!(
            answers.iter().any(|line| line == "No live frames."),
            "and the session that refused the watch is still a session: .stack \
             answers about it — it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            !answers.contains(&NO_DEBUG_SESSION.to_string()),
            "the refused watch never closed the sub-REPL; it answered:\n{}",
            answers.join("\n")
        );
    }

    /// A watch on a name nobody bound is one report per step it fails on and
    /// then another at the end of the run — never an error *in* the run. The
    /// program still finishes, the reports still print, and the session takes
    /// the next command it is given.
    #[test]
    fn edge_a_watch_on_an_unbound_name_reports_per_step_and_the_run_still_finishes() {
        let mut repl = Repl::new();

        let answers = repl.debug_session(&[
            ".debug",
            "set y to 0",
            ".watch nosuchname",
            "repeat 2 times",
            "set y to y + 1",
            "end",
            ".debug 1 + 1",
        ]);

        let failures: Vec<&str> = answers
            .iter()
            .map(String::as_str)
            .filter(|line| line.starts_with("watch nosuchname:"))
            .collect();
        // The loop's run reports four: the `repeat`, its body twice, and the
        // end-of-run pass. The `1 + 1` typed afterwards reports two: its one
        // statement, and its own end-of-run pass — the watch is still
        // registered, and a surviving session is a session still watching.
        assert_eq!(
            failures.len(),
            6,
            "a failing watch reports once per step — it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            failures
                .iter()
                .all(|line| line.contains("Unknown variable 'nosuchname'")),
            "and each report names what it could not find; it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            answers.iter().any(|line| line == "= 2"),
            "the program ran to its result despite the watch — it answered:\n{}",
            answers.join("\n")
        );
    }

    /// A watch on something that would change the world is *refused*, not
    /// performed — and the refusal is the whole answer, because a watch is an
    /// expression that was only being watched.
    ///
    /// The scratch VM that evaluates a watch is told it is answering a
    /// question ([`crate::interpreter::Vm::ask_questions`]), so a builtin that
    /// leaves the process — `files.write` — is refused at the call, before the
    /// write it would have made. A program that wrote a file because someone
    /// typed `.watch files.write(…)` would be a debugger doing the thing it
    /// was asked to look at.
    ///
    /// The module is imported under an alias on purpose. `import files as F`
    /// binds `F` to the module `files`, and a call through the alias has to
    /// resolve to the same builtin `files.write` reaches — which it can only do
    /// if the watch is evaluated against the language context the program built
    /// and not only against its bindings. A watch that cannot see the import
    /// answers "Module 'F' has no function 'write'", which is a complaint
    /// about the wrong thing: the write it would have made is the thing.
    ///
    /// Asserted on the file and not only on the wording of the message: "it
    /// said no" and "the file is still not there" are different claims, and
    /// only the second one is the point.
    #[test]
    fn edge_a_watch_that_would_change_the_world_is_refused_and_writes_nothing() {
        let mut repl = Repl::new();
        let path = unwritten_path("watched");
        let quoted = path.to_string_lossy().replace('\\', "/");

        let answers = repl.debug_session(&[
            ".debug",
            "import files as F",
            &format!(".watch F.write(\"{quoted}\", \"clobbered\")"),
            "1 + 1",
            ".back",
        ]);

        let refusals: Vec<&str> = answers
            .iter()
            .map(String::as_str)
            .filter(|line| line.starts_with("watch F.write("))
            .collect();
        assert!(
            !refusals.is_empty(),
            "the watch reported the refusal rather than making the write; it \
             answered:\n{}",
            answers.join("\n")
        );
        assert!(
            refusals.iter().all(|line| line.contains("files_write")),
            "and the refusal names the builtin that would have done it: {:?}",
            refusals
        );
        assert!(
            !path.exists(),
            "the watched expression wrote nothing: {} is not there",
            path.display()
        );
        assert!(
            answers.iter().any(|line| line == "= 2"),
            "and the program it was watching still ran; it answered:\n{}",
            answers.join("\n")
        );
    }

    /// A watch can call what the program *declared* — a module's own member.
    ///
    /// The bindings a watch is evaluated against are not the whole of what a
    /// program has: a module the program declared is a namespace with a member
    /// in it, and a watch that cannot see the declaration answers "Module
    /// 'Greeter' has no function 'greet'" for a member the program published.
    ///
    /// The report is the positive claim: the watch called the member and the
    /// value it produced is the one the program would have produced. The
    /// program changes the name the member is called with, so the value the
    /// watch holds changes with it — which is what a watch reports.
    #[test]
    fn debug_a_watch_can_call_a_module_the_program_declared() {
        let _serial = crate::value::cycle_test_lock();
        let mut repl = Repl::new();

        let answers = repl.debug_session(&[
            ".debug",
            "module Greeter",
            "    to greet(who)",
            "        give back \"hello \" + who",
            "    end",
            "    export all",
            "end",
            "set who to \"world\"",
            ".watch Greeter.greet(who)",
            "set who to \"there\"",
            ".back",
        ]);

        let reports: Vec<&str> = answers
            .iter()
            .map(String::as_str)
            .filter(|line| line.starts_with("watch Greeter.greet("))
            .collect();
        assert!(
            reports.contains(&"watch Greeter.greet(who) = hello there"),
            "the watch called the module's member and reported what it \
             answered; it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            !reports.iter().any(|line| line.contains("has no function")),
            "and it did not answer that the module has no such member: {:?}",
            reports
        );
    }

    /// A watch can call an *object's* method, for the same reason it can call a
    /// module's member: the declaration is part of what the program has, and
    /// not part of what it has bound.
    ///
    /// The receiver of an object's method is the type's own name — `Counter`,
    /// not a variable holding one — so the watch is written the way the
    /// language writes it.
    #[test]
    fn edge_a_watch_can_call_an_object_method_the_program_declared() {
        let _serial = crate::value::cycle_test_lock();
        let mut repl = Repl::new();

        let answers = repl.debug_session(&[
            ".debug",
            "object Counter",
            "    has count default 0",
            "    to bump()",
            "        set this.count to this.count + 1",
            "        give back this.count",
            "    end",
            "end",
            "set Counter.count to 5",
            ".watch Counter.bump()",
            "set Counter.count to 9",
            ".back",
        ]);

        let reports: Vec<&str> = answers
            .iter()
            .map(String::as_str)
            .filter(|line| line.starts_with("watch Counter.bump()"))
            .collect();
        assert!(
            reports.contains(&"watch Counter.bump() = 10"),
            "the watch called the object's method and reported what it \
             answered; it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            !reports.iter().any(|line| line.contains("has no function")),
            "and it did not answer that there is no such method: {:?}",
            reports
        );
    }

    /// A session holds a bounded number of watches, and the one past the bound
    /// is refused rather than added.
    ///
    /// Every watch is evaluated at every statement boundary, so the number of
    /// them is a multiplier on the work the program does. A cap is what keeps
    /// that arithmetic the user's to make deliberately.
    #[test]
    fn edge_a_session_refuses_a_watch_past_its_limit() {
        let mut repl = Repl::new();
        let mut lines: Vec<String> = vec![".debug".to_string()];
        for index in 0..100 {
            lines.push(format!(".watch watched{index}"));
        }
        lines.push(".watch one_too_many".to_string());
        lines.push(".watch".to_string());
        lines.push(".back".to_string());
        let asked: Vec<&str> = lines.iter().map(String::as_str).collect();

        let answers = repl.debug_session(&asked);

        assert!(
            answers
                .iter()
                .any(|line| line.contains("holds 100 watches")),
            "the watch past the limit was refused by name; it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            !answers
                .iter()
                .any(|line| line.contains("Watching one_too_many.")),
            "and it was not registered either; it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            answers
                .iter()
                .any(|line| line.starts_with("Watching 100 expression(s):")),
            "and the session holds exactly the watches it may hold; it \
             answered:\n{}",
            answers.join("\n")
        );
    }

    /// A path that is *not there* is code, and is run as code.
    ///
    /// The decision is made from the one read: a path that could not be read
    /// because it does not exist is not a file the user meant, and a file the
    /// user meant is reported as one that cannot be read. The two answers
    /// cannot both be right about the same path, and the read is what settles
    /// it.
    #[test]
    fn edge_a_debug_of_a_path_that_is_not_there_is_run_as_code() {
        let mut repl = Repl::new();
        let missing = "definitely_missing_phase062.txt";

        let answers = repl.debug_session(&[&format!(".debug {missing}"), ".back"]);

        assert!(
            !answers
                .iter()
                .any(|line| line.starts_with("Error: cannot read")),
            "a path that is not there is not reported as a file that cannot be \
             read; it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            answers
                .iter()
                .any(|line| line.contains("Unknown variable 'definitely_missing_phase062'")),
            "it was run as code, and the code failed the way code fails; it \
             answered:\n{}",
            answers.join("\n")
        );
    }

    /// A watch that *panics* is one failed watch, not a program that dies.
    ///
    /// The panic is caught where the watch is evaluated, so that one watch
    /// cannot take the program it watches down with it — and it is reported as
    /// the failure it is, rather than swallowed.
    #[test]
    fn edge_a_watch_that_panics_is_reported_rather_than_propagated() {
        let outcome = super::debug_repl::catching_panics(|| panic!("the watcher fell over"));

        let message = outcome.expect_err("a panic is a failure, not a value");
        assert!(
            message.contains("the watcher fell over"),
            "the panic is reported with what it said; it said: {}",
            message
        );
    }

    /// A path that is there but holds no source to read is reported as what it
    /// is, and the sub-REPL opens anyway.
    ///
    /// The `.debug` argument is read once and decided from what was read: a
    /// directory is there, and there is no source in it. Saying "cannot read"
    /// names the thing the user named; running the path as code would answer
    /// with a name nobody bound, which is a complaint about the wrong thing.
    #[test]
    fn edge_a_debug_of_a_directory_says_it_cannot_be_read_and_still_opens() {
        let mut repl = Repl::new();
        let dir = scratch_dir("a-directory");

        let answers =
            repl.debug_session(&[&format!(".debug {}", dir.display()), ".stack", ".back"]);

        assert!(
            answers
                .iter()
                .any(|line| line.starts_with("Error: cannot read '")),
            "the directory is reported as something that cannot be read; it \
             answered:\n{}",
            answers.join("\n")
        );
        assert!(
            answers.iter().any(|line| line == "No live frames."),
            "and the sub-REPL opened anyway: .stack answered inside it — it \
             answered:\n{}",
            answers.join("\n")
        );
    }

    /// `.debug nope.rb` at the parent prompt: the read fails with the file it
    /// wanted, and the session opens regardless — the error is about that run,
    /// not about having somewhere to run it.
    #[test]
    fn edge_a_debug_of_a_file_that_cannot_be_read_says_so_and_still_opens() {
        let mut repl = Repl::new();

        let answers =
            repl.debug_session(&[".debug definitely_missing_phase062.rb", ".stack", ".back"]);

        assert!(
            answers.iter().any(|line| line
                .starts_with("Error: cannot read 'definitely_missing_phase062.rb'")),
            "the failed read is reported with the file it wanted; it answered:\n{}",
            answers.join("\n")
        );
        assert!(
            answers.iter().any(|line| line == "No live frames."),
            "the sub-REPL opened anyway and .stack answered inside it — \
             it answered:\n{}",
            answers.join("\n")
        );
    }

    /// Every sub-REPL command typed with no sub-REPL open answers the same one
    /// way: how to open one. The commands are not session commands that happen
    /// to need a debug session — they have no meaning outside one, and the
    /// sentence is what tells the user where they belong.
    #[test]
    fn edge_sub_repl_commands_outside_a_session_say_how_to_open_one() {
        let mut repl = Repl::new();

        let answers = repl.debug_session(&[".stack", ".locals", ".watch x", ".back"]);

        assert_eq!(
            answers,
            vec![
                NO_DEBUG_SESSION.to_string(),
                NO_DEBUG_SESSION.to_string(),
                NO_DEBUG_SESSION.to_string(),
                NO_DEBUG_SESSION.to_string(),
            ],
            "all four answered with how to open a session; they answered:\n{}",
            answers.join("\n")
        );
    }

    #[test]
    fn edge_a_read_that_fails_ends_the_session_and_is_reported_as_a_failure() {
        let mut repl = Repl::new();
        let mut source = ScriptedSource::new(vec![Err(io::Error::other("no terminal"))]);

        let end = drive(&mut repl, &mut source);

        assert_eq!(
            end,
            SessionEnd::InputError,
            "a failed read ends the session rather than being read as an empty line"
        );
        assert!(
            repl.running,
            "but it is not a quit: the session was not asked to stop"
        );
        assert_eq!(repl.history.len(), 0, "and nothing was recorded as typed");
    }

    #[test]
    fn edge_an_unclosed_block_is_still_reported_at_end_of_input() {
        let mut repl = Repl::new();
        let mut source = ScriptedSource::new(vec![
            Ok(Line::Text("if 1 = 1 then".to_string())),
            Ok(Line::Text("say \"inside\"".to_string())),
            Ok(Line::Eof),
        ]);

        assert_eq!(
            drive(&mut repl, &mut source),
            SessionEnd::Eof,
            "end of input still ends the session"
        );
        assert!(
            !repl.in_multiline,
            "and the block it was holding open is given up rather than left dangling"
        );
        assert!(
            repl.multiline_buffer.is_empty(),
            "the abandoned block is not held onto after the session ends"
        );
    }

    #[test]
    fn the_read_loop_trims_and_skips_a_blank_line_exactly_as_the_pipe_did() {
        let mut repl = Repl::new();
        let mut source = ScriptedSource::new(vec![
            Ok(Line::Text("   ".to_string())),
            Ok(Line::Text("  set padded to 5  ".to_string())),
            Ok(Line::Eof),
        ]);

        assert_eq!(drive(&mut repl, &mut source), SessionEnd::Eof);
        assert!(
            repl.complete("padded").contains(&"padded".to_string()),
            "the line runs with its surrounding whitespace trimmed"
        );
        assert_eq!(
            repl.history.get(0).map(String::as_str),
            Some("set padded to 5"),
            "and the history holds what was run, not what was typed around it"
        );
    }

    #[test]
    fn handle_command_consumes_a_command_and_leaves_source_alone() {
        let mut repl = Repl::new();

        assert!(
            !repl.handle_command("2 + 3"),
            "Redblue source is not a command and must fall through to the VM"
        );
        assert!(repl.handle_command(":help"));
        assert!(
            repl.handle_command(":bogus"),
            "an unrecognised command is consumed and reported, not run as source"
        );
    }

    #[test]
    fn handle_command_of_quit_stops_the_session() {
        let mut repl = Repl::new();

        assert!(repl.handle_command(":quit"));
        assert!(!repl.running, "quit ends the read-eval-print loop");
        assert!(
            repl.handle_command(":help"),
            "a later command is still handled rather than panicking on a dead session"
        );
    }

    #[test]
    fn handle_command_reports_a_command_missing_its_argument() {
        let mut repl = Repl::new();

        assert!(
            repl.handle_command(":load"),
            "a command with nothing to load is reported, not run with an empty path"
        );
        assert!(repl.running, "and it does not end the session");
    }

    #[test]
    fn a_session_records_every_line_it_reads() {
        let mut repl = Repl::new();

        // The read loop records each line before dispatching it, so the history
        // holds both commands and source, in the order they were typed.
        for line in ["set x to 1", ":vars", "2 + 3"] {
            repl.history.push(line.to_string());
        }

        assert_eq!(repl.history.len(), 3);
        assert_eq!(repl.history.get(2).map(String::as_str), Some("2 + 3"));
        assert_eq!(repl.history.search(":"), Some(":vars".to_string()));
    }

    #[test]
    fn edge_a_line_repeated_in_a_row_is_one_entry_of_history() {
        let mut repl = Repl::new();

        repl.history.push(":vars".to_string());
        repl.history.push(":vars".to_string());

        assert_eq!(repl.history.len(), 1);
    }

    /// An empty line is not a line the user ran, so it is not history.
    #[test]
    fn edge_empty_input_is_not_recorded_and_runs_nothing() {
        let mut repl = Repl::new();

        assert!(!repl.handle_command("   "));
        assert!(!repl.handle_command(""));

        assert_eq!(repl.history.len(), 0, "a blank line leaves no trace");
        assert!(repl.running);
    }

    #[test]
    fn complete_offers_the_names_the_session_has_bound() {
        let mut repl = Repl::new();
        repl.execute_code("set total to 3")
            .expect("a `set` of a number is a line that runs");

        let matches = repl.complete("to");
        assert!(
            matches.contains(&"total".to_string()),
            "a variable the session bound is completable: {:?}",
            matches
        );
        assert!(
            matches.contains(&"to".to_string()),
            "the keyword of the same name is offered too: {:?}",
            matches
        );
    }

    /// TAB knows the commands this session defined as well as the ones it was
    /// born with: an alias is a command word, and a macro is a name `.macro run`
    /// takes.
    #[test]
    fn edge_module_completion_offers_session_aliases_and_macro_names() {
        let mut repl = Repl::new();
        assert!(repl.handle_command(".alias ll :vars"));
        assert!(repl.handle_command(".macro start trio"));
        assert!(repl.handle_command(".macro"));

        assert!(
            repl.complete(":l").contains(&":ll".to_string()),
            "an alias completes under the sigil the user typed: {:?}",
            repl.complete(":l")
        );
        assert!(
            repl.complete(".l").contains(&".ll".to_string()),
            "and under the other sigil too: {:?}",
            repl.complete(".l")
        );
        assert!(
            repl.complete("tri").contains(&"trio".to_string()),
            "a macro name is a word `.macro run` can take: {:?}",
            repl.complete("tri")
        );
    }

    /// A session may hold many aliases, but not without limit: the table is
    /// session state, so a pipe of `.alias` lines would otherwise grow it until
    /// the process ran out of memory. The cap refuses a new name while still
    /// allowing an existing one to be redefined.
    #[test]
    fn edge_alias_table_stops_at_its_capacity() {
        let mut repl = Repl::new();
        for index in 0..super::MAX_ALIASES {
            let definition = format!("alias{index} :vars");
            assert!(
                repl.define_alias(&definition).is_ok(),
                "alias {index} should be within the cap: {definition}"
            );
        }
        assert_eq!(repl.aliases.len(), super::MAX_ALIASES);

        let refused = repl
            .define_alias("one-too-many :vars")
            .expect_err("a new alias past the cap is refused");
        assert!(
            refused.contains(&format!("maximum of {} aliases", super::MAX_ALIASES)),
            "the refusal names the cap with the plural of the command's noun: {refused}"
        );
        assert_eq!(
            repl.aliases.len(),
            super::MAX_ALIASES,
            "the refused alias did not grow the table"
        );
        assert!(
            repl.define_alias("alias0 :help").is_ok(),
            "redefining an alias already in the table does not need a new slot"
        );
    }

    /// An alias cycle is named with the alias wording, not the singular noun
    /// with an `s` glued on.
    #[test]
    fn edge_alias_cycle_refusal_uses_the_alias_wording() {
        let mut repl = Repl::new();
        repl.define_alias("a b")
            .expect("a forward reference is allowed");
        let refused = repl
            .define_alias("b a")
            .expect_err("the second half of a cycle is refused");

        assert!(
            refused.contains("cycle of aliases"),
            "the refusal names an alias cycle in the plural: {refused}"
        );
    }

    #[test]
    fn bind_maps_a_key_to_an_existing_command() {
        let mut repl = Repl::new();
        assert!(repl.handle_command(":bind show :vars"));
        assert_eq!(
            repl.aliases.get("show").map(String::as_str),
            Some(":vars"),
            "the key runs the command it was bound to"
        );
        assert_eq!(
            repl.expand_alias_line("show")
                .expect("the key is not a cycle"),
            Some(":vars".to_string()),
            "and typing the key reaches that command"
        );
    }

    /// A target that is not a command is refused while the user is looking at
    /// the line that made it, and the bad key is not left in the table.
    #[test]
    fn edge_bind_refuses_an_unknown_command_at_bind_time() {
        let mut repl = Repl::new();
        let refusal = repl
            .define_binding("go :notacommand")
            .expect_err("a target that is not a command cannot be bound");

        assert!(
            refusal.contains("notacommand"),
            "the refusal names the command that was not found: {refusal}"
        );
        assert!(
            !repl.aliases.contains_key("go"),
            "and the refused key is not stored"
        );
    }

    /// A key naming itself is a loop, so it is refused rather than left to spin
    /// the first time it is pressed.
    #[test]
    fn edge_bind_refuses_a_key_bound_to_itself() {
        let mut repl = Repl::new();
        let refusal = repl
            .define_binding("loop loop")
            .expect_err("a key cannot run itself");

        assert!(
            refusal.contains("itself"),
            "the refusal says the key would run itself: {refusal}"
        );
        assert!(
            !repl.aliases.contains_key("loop"),
            "and the self-binding is not stored"
        );
    }

    /// A key whose target is a `:bind` or `:alias` that names the same key would
    /// rebind itself when pressed, so it is refused even though the target is a
    /// real command.
    #[test]
    fn edge_bind_refuses_a_key_bound_to_a_command_that_rebinds_it() {
        for target in ["x :bind x :vars", "x :alias x :vars"] {
            let mut repl = Repl::new();
            let refusal = repl
                .define_binding(target)
                .expect_err("a key cannot be bound to a command that rebinds it");

            assert!(
                refusal.contains("rebinds it"),
                "the refusal says the target would rebind the key: {refusal}"
            );
            assert!(
                !repl.aliases.contains_key("x"),
                "and the indirect self-binding is not stored"
            );
        }
    }

    /// Rebinding a key replaces its target; the table holds one entry, not two.
    #[test]
    fn bind_replaces_a_rebound_key_rather_than_stacking() {
        let mut repl = Repl::new();
        repl.define_binding("go :vars").expect(":vars is a command");
        repl.define_binding("go :functions")
            .expect(":functions is a command");

        assert_eq!(
            repl.aliases.get("go").map(String::as_str),
            Some(":functions"),
            "the latest binding is the one the key reaches"
        );
        assert_eq!(
            repl.aliases.len(),
            1,
            "the old binding was replaced, not kept"
        );
    }

    /// A key may name another shortcut, which is resolved before the command
    /// table is asked, so a target is still a command by the time it is stored.
    #[test]
    fn bind_accepts_a_target_that_is_another_shortcut() {
        let mut repl = Repl::new();
        repl.define_alias("show :vars")
            .expect("an alias is a shortcut");
        repl.define_binding("peek show")
            .expect("a shortcut that reaches a command is a valid target");

        assert_eq!(
            repl.expand_alias_line("peek")
                .expect("the two shortcuts do not form a cycle"),
            Some(":vars".to_string()),
            "the key follows the shortcut to the command at the end"
        );
    }

    /// A key may name a command that carries its own argument; the whole
    /// remainder is what the key runs, not only the command word.
    #[test]
    fn edge_bind_reaches_a_command_with_an_argument() {
        let mut repl = Repl::new();
        repl.define_binding("show :inspect total")
            .expect("a command with an argument is still a command");

        assert_eq!(
            repl.aliases.get("show").map(String::as_str),
            Some(":inspect total"),
            "the key keeps the argument the command was given"
        );
        assert_eq!(
            repl.expand_alias_line("show")
                .expect("the key is not a cycle"),
            Some(":inspect total".to_string()),
            "typing the key reaches the command with its argument"
        );
    }

    /// A target that is not a command at all is the other way a bind target can
    /// fail, distinct from an unknown command word. Both are refused at bind
    /// time and neither is stored.
    #[test]
    fn edge_bind_refuses_a_target_that_is_not_a_command() {
        let mut repl = Repl::new();
        let result = repl.define_binding("go not-a-command");

        assert!(
            result.is_err(),
            "a target that is not a command is refused: {result:?}"
        );
        let refusal = result.unwrap_err();
        assert!(
            refusal.contains("not a command"),
            "the refusal says the target is not a command: {refusal}"
        );
        assert!(!repl.aliases.contains_key("go"), "and nothing was bound");
    }

    /// A key is a shortcut like any other, so a later key may name it and reach
    /// the command at the end of the chain.
    #[test]
    fn edge_bind_follows_another_key() {
        let mut repl = Repl::new();
        repl.define_binding("first :vars")
            .expect(":vars is a command");
        repl.define_binding("second first")
            .expect("a key is a shortcut a later key may name");

        assert_eq!(
            repl.expand_alias_line("second")
                .expect("the two keys do not form a cycle"),
            Some(":vars".to_string()),
            "the second key follows the first to the command at the end"
        );
    }

    /// A key keeps the command its target reached, not the alias name, so
    /// redefining that alias later cannot silently change what the key runs.
    #[test]
    fn edge_bind_keeps_the_command_it_resolved_when_the_target_alias_changes() {
        let mut repl = Repl::new();
        repl.define_alias("helper :vars")
            .expect("an alias is a shortcut");
        repl.define_binding("go helper")
            .expect("a shortcut that reaches a command is a valid target");
        repl.define_alias("helper :notacommand")
            .expect("an alias may be redefined");

        assert_eq!(
            repl.aliases.get("go").map(String::as_str),
            Some(":vars"),
            "the key stored the command, not the alias name it went through"
        );
        assert_eq!(
            repl.expand_alias_line("go")
                .expect("the key still resolves to its own command"),
            Some(":vars".to_string()),
            "and the later alias definition did not change what the key runs"
        );
    }

    /// A key that cannot be a word is refused for that reason, before any target
    /// is looked at. The leading `!` is the host-shell escape, so it is not a
    /// key a user could ever type as a shortcut.
    #[test]
    fn edge_bind_refuses_a_key_that_is_not_usable() {
        for definition in ["bad:key :vars", "!ls :vars"] {
            let mut repl = Repl::new();
            let refusal = repl
                .define_binding(definition)
                .expect_err("a key may not carry a sigil or a shell escape");

            assert!(
                refusal.contains("not a usable key"),
                "the refusal says the key itself is wrong: {refusal}"
            );
            assert!(repl.aliases.is_empty(), "and nothing was bound");
        }
    }

    /// A key with no command is missing the command, not the key, whether or not
    /// the user left trailing whitespace after it.
    #[test]
    fn edge_bind_with_a_key_but_no_command_names_the_missing_command() {
        for definition in ["lonely", "lonely "] {
            let mut repl = Repl::new();
            let refusal = repl
                .define_binding(definition)
                .expect_err("a key without a command is not a binding");

            assert!(
                refusal.contains("needs the command the key runs"),
                "the refusal names the command that is missing: {refusal}"
            );
            assert!(repl.aliases.is_empty(), "and nothing was bound");
        }
    }

    /// A key may not shadow a built-in command, for the same reason an alias may
    /// not: `:help` would then name a word that means something else.
    #[test]
    fn edge_bind_refuses_a_key_that_shadows_a_builtin_command() {
        let mut repl = Repl::new();
        let refusal = repl
            .define_binding("vars :help")
            .expect_err("a key may not take a built-in command's word");

        assert!(
            refusal.contains("built-in command"),
            "the refusal says the word is already a command: {refusal}"
        );
        assert!(
            !repl.aliases.contains_key("vars"),
            "and the shadowing key is not stored"
        );
    }

    /// A bare `:bind` with neither key nor command is a usage error naming the
    /// shape it wants, not a binding to an empty command.
    #[test]
    fn edge_bind_with_no_argument_is_a_named_usage_error() {
        let mut repl = Repl::new();
        let refusal = repl
            .define_binding("")
            .expect_err("a key and a command are both required");

        assert!(
            refusal.contains("needs a key and the command it runs"),
            "the refusal names both missing halves: {refusal}"
        );
        assert!(
            refusal.contains("Usage: :bind <key> <command>"),
            "the refusal names the shape the command takes: {refusal}"
        );
        assert!(repl.aliases.is_empty(), "and nothing was bound");
    }

    /// `:bind` writes the same table as `:alias`, so it meets the same cap — but
    /// the refusal says "bindings", because that is the command the user typed.
    #[test]
    fn edge_bind_table_stops_at_its_capacity() {
        let mut repl = Repl::new();
        for index in 0..super::MAX_ALIASES {
            let definition = format!("alias{index} :vars");
            repl.define_alias(&definition)
                .expect("the alias should be within the cap");
        }

        let refusal = repl
            .define_binding("one-too-many :vars")
            .expect_err("a new binding past the cap is refused");
        assert!(
            refusal.contains("maximum") && refusal.contains("bindings"),
            "the refusal names the cap and the command that met it: {refusal}"
        );
        assert_eq!(
            repl.aliases.len(),
            super::MAX_ALIASES,
            "the refused binding did not grow the table"
        );
    }

    /// A binding whose target leads back to its own key closes a loop, even when
    /// the target alias still reaches a command in the other direction.
    #[test]
    fn edge_bind_refuses_an_indirect_cycle() {
        let mut repl = Repl::new();
        repl.define_alias("alpha :vars")
            .expect("an alias is a shortcut");
        repl.define_alias("beta alpha")
            .expect("an alias may name another shortcut");

        let refusal = repl
            .define_binding("alpha beta")
            .expect_err("a binding that closes a loop is refused");
        assert!(
            refusal.contains("cycle of bindings"),
            "the refusal names the loop and the command that made it: {refusal}"
        );
        assert_eq!(
            repl.aliases.get("alpha").map(String::as_str),
            Some(":vars"),
            "and the refused binding did not replace the alias it named"
        );
    }

    /// A recording is a list of lines the session keeps, so it too needs a cap.
    /// Reaching it stores what was recorded and stops, rather than silently
    /// dropping the line that overflowed or growing without bound.
    #[test]
    fn edge_macro_recording_stops_at_its_line_capacity() {
        let mut repl = Repl::new();
        let mut input = vec![Ok(Line::Text(".macro start long".to_string()))];
        for index in 0..super::MAX_MACRO_LINES {
            input.push(Ok(Line::Text(format!("set kept to {index}"))));
        }
        input.push(Ok(Line::Text("set kept to 999".to_string())));
        input.push(Ok(Line::Text(".macro".to_string())));
        input.push(Ok(Line::Text(":quit".to_string())));
        let mut source = ScriptedSource::new(input);

        drive(&mut repl, &mut source);

        assert!(
            repl.macro_recording.is_none(),
            "the cap stops the recording instead of letting it grow"
        );
        assert_eq!(
            repl.macros.get("long").map(Vec::len),
            Some(super::MAX_MACRO_LINES),
            "the completed macro keeps the lines up to the cap"
        );
    }

    /// The macro table has its own cap, and re-recording a macro already in the
    /// table replaces it rather than needing another slot.
    #[test]
    fn edge_macro_table_stops_at_its_capacity() {
        let mut repl = Repl::new();
        for index in 0..super::MAX_MACROS {
            let name = format!("macro{index}");
            assert!(repl.start_macro(&name).is_ok());
            assert!(repl.stop_macro().is_ok());
        }
        assert_eq!(repl.macros.len(), super::MAX_MACROS);

        let refused = repl
            .start_macro("one-too-many")
            .expect_err("a new macro past the cap is refused");
        assert!(
            refused.contains("maximum"),
            "the refusal names the cap: {refused}"
        );
        assert!(
            repl.start_macro("macro0").is_ok(),
            "re-recording an existing macro does not need a new slot"
        );
    }

    #[test]
    fn complete_offers_nothing_for_a_prefix_the_session_has_no_name_for() {
        let repl = Repl::new();

        assert!(
            repl.complete("zqx").is_empty(),
            "a prefix nothing starts with completes to nothing"
        );
    }

    #[test]
    fn edge_completion_after_reset_forgets_the_sessions_names() {
        let mut repl = Repl::new();
        repl.execute_code("set counter to 3")
            .expect("a `set` of a number is a line that runs");
        assert!(repl.complete("count").contains(&"counter".to_string()));

        repl.handle_command(":reset");

        assert!(
            !repl.complete("count").contains(&"counter".to_string()),
            "reset drops the bindings, so they cannot still be completed"
        );
    }

    /// A reset releases the streaming readers the old session had opened.
    ///
    /// A reader is a live OS handle in the session thread's table; without the
    /// reset, a session that opened readers and never closed them keeps every
    /// slot, and a later line that needs one is refused with "already holds 64
    /// open file readers" that it has no handle left to close.
    #[test]
    fn edge_reset_releases_the_file_readers_the_session_held() {
        let _serial = crate::value::cycle_test_lock();
        let dir = scratch_dir("reset-readers");
        let path = dir.join("data.txt");
        std::fs::write(&path, "one\ntwo\n").expect("fixture written");
        let path_text = path
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");

        let mut repl = Repl::new();
        // One reader the session opens and leaves open, with no handle it can
        // close afterwards: the reset is the only thing that releases it.
        repl.execute_code(&format!("set handle to files.open_lines(\"{path_text}\")"))
            .expect("opening a reader is a line that runs");

        assert!(repl.handle_command(":reset"));

        // Sixty-four more fit only if the reset dropped the old session's
        // reader: one live reader plus 64 would refuse the sixty-fourth open.
        let value = repl
            .execute_code(&format!(
                "set path to \"{path_text}\"\n\
                 set held to []\n\
                 repeat 64 times\n\
                     append(\"held\", files.open_lines(path))\n\
                 end\n\
                 length(held)"
            ))
            .expect("the session's 64 reader slots are free after a reset");
        assert_eq!(value.to_string(), "64");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A reset session is a session at a prompt. It used to replace the VM and
    /// clear the last result and leave the block buffer alone, so a `repeat` the
    /// user had opened but not closed was still half-typed after the reset: the
    /// next line was appended to it, and nothing ran until some `end` arrived that
    /// the user had no reason to type.
    #[test]
    fn edge_reset_drops_a_block_the_session_had_not_finished_typing() {
        let mut repl = Repl::new();

        feed(&mut repl, &["repeat 3 times"]);
        assert!(repl.in_multiline, "the block is open before the reset");

        assert!(repl.handle_command(":reset"));

        assert!(
            repl.multiline_buffer.is_empty(),
            "the buffer is gone: {:?}",
            repl.multiline_buffer
        );
        assert!(
            !repl.in_multiline,
            "and the session is back at a prompt rather than waiting for an end"
        );

        repl.execute_line(r#"say "hi""#);

        assert_eq!(
            repl.lookup("_"),
            None,
            "the line ran on its own, so the block it would have joined did not"
        );
    }

    /// `:help` says `:load <file>` "Load and run a file", so `:load` runs it and
    /// what the file declared becomes the session's own. It used to read the file
    /// and print its size, leaving the session holding nothing the file declared.
    #[test]
    fn load_runs_the_file_so_its_declarations_become_the_sessions_own() {
        let _serial = crate::value::cycle_test_lock();
        {
            let path = scratch_file("load-runs", "to shout(word)\n    say word\nend\n");
            let mut repl = Repl::new();

            assert!(repl.handle_command(&format!(":load {}", path.display())));
            assert!(
                repl.complete("shout").contains(&"shout".to_string()),
                "a function the loaded file declared is the session's to offer: {:?}",
                repl.complete("shout")
            );

            let _ = std::fs::remove_file(&path);
        }
        crate::value::collect_cycles();
    }

    /// `:load` and `:run` differ in where the file's bindings land: `:load` binds
    /// them into this session, `:run` runs the file in a VM of its own. Before the
    /// fix neither did — `:load` read the file and ran nothing.
    #[test]
    fn load_keeps_a_value_the_file_bound_where_run_does_not() {
        let path = scratch_file("load-keeps", "set loaded_value to 7\n");

        let mut run_only = Repl::new();
        run_only.handle_command(&format!(":run {}", path.display()));
        assert!(
            !run_only
                .complete("loaded_v")
                .contains(&"loaded_value".to_string()),
            "a file run with :run binds into its own VM, not this session"
        );

        let mut loaded = Repl::new();
        loaded.handle_command(&format!(":load {}", path.display()));
        assert!(
            loaded
                .complete("loaded_v")
                .contains(&"loaded_value".to_string()),
            "a file loaded with :load binds into the session: {:?}",
            loaded.complete("loaded_v")
        );

        let _ = std::fs::remove_file(&path);
    }

    /// `.format` prints the block the session is holding in canonical form and
    /// keeps it in the buffer: formatting is not running it.
    ///
    /// The buffer is set directly because a complete block typed at a prompt is
    /// run the moment its `end` arrives; the command has to work on a block the
    /// session is holding for whatever reason.
    #[test]
    fn format_prints_the_canonical_block_without_running_it() {
        let mut repl = Repl::new();
        repl.multiline_buffer = vec!["set   x    to   1".to_string()];

        assert!(repl.handle_command(".format"));

        assert_eq!(
            repl.multiline_buffer,
            vec!["set x to 1".to_string()],
            "the buffer is the canonical form, not the text that was typed"
        );
        assert_eq!(
            repl.lookup("x"),
            None,
            "formatting printed the block; it did not run it"
        );
    }

    /// At a fresh prompt there is no block to format. A no-op is the answer;
    /// reporting an empty buffer as a failure would make `.format` at the wrong
    /// moment look like a broken command.
    #[test]
    fn edge_format_with_an_empty_buffer_is_a_no_op() {
        let mut repl = Repl::new();

        assert!(repl.handle_command(".format"));

        assert!(
            repl.multiline_buffer.is_empty(),
            "there was no block, so there is still no block: {:?}",
            repl.multiline_buffer
        );
        assert_eq!(repl.lookup("_"), None, "and nothing ran");
    }

    /// Format-on-enter is a session preference, so a reset leaves it alone. Both
    /// sides are asserted: an on session keeps formatting, and an off session
    /// keeps the line exactly as typed.
    #[test]
    fn edge_format_on_entry_survives_reset_on_both_sides() {
        let mut repl = Repl::new();

        assert!(repl.handle_command(".format on"));
        repl.execute_line("set   x    to   1");
        assert_eq!(
            repl.definitions
                .get("x")
                .map(|definition| &definition.source),
            Some(&"set x to 1".to_string()),
            "with the toggle on, the entered line ran in canonical form"
        );

        assert!(repl.handle_command(":reset"));
        assert!(repl.format_on_entry, "a reset is not a preference change");
        repl.execute_line("set   y    to   2");
        assert_eq!(
            repl.definitions
                .get("y")
                .map(|definition| &definition.source),
            Some(&"set y to 2".to_string()),
            "the preference still applies to lines typed after the reset"
        );

        assert!(repl.handle_command(".format off"));
        assert!(repl.handle_command(":reset"));
        assert!(
            !repl.format_on_entry,
            "and an off preference survives it too"
        );
        repl.execute_line("set   z    to   3");
        assert_eq!(
            repl.definitions
                .get("z")
                .map(|definition| &definition.source),
            Some(&"set   z    to   3".to_string()),
            "with the toggle off, the line ran exactly as it was typed"
        );
    }

    /// Inline timing is a session preference too, so `:reset` leaves it alone.
    /// Both sides are asserted: a session that turned it on keeps annotating,
    /// and one that turned it off stays silent after the reset.
    #[test]
    fn edge_timing_survives_reset_on_both_sides() {
        let mut repl = Repl::new();

        assert!(repl.handle_command(".timing on"));
        feed(&mut repl, &["1 + 1"]);
        let exchange = repl
            .transcript
            .exchanges()
            .last()
            .expect("the line was run");
        assert!(
            exchange
                .output
                .last()
                .is_some_and(|line| line.starts_with("= 2 [")),
            "with timing on, the result carries its figure: {:?}",
            exchange.output
        );

        assert!(repl.handle_command(":reset"));
        assert!(repl.timing, "a reset is not a preference change");
        feed(&mut repl, &["2 + 2"]);
        let exchange = repl
            .transcript
            .exchanges()
            .last()
            .expect("the line after the reset was run");
        assert!(
            exchange
                .output
                .last()
                .is_some_and(|line| line.starts_with("= 4 [")),
            "the preference still applies to lines run after the reset: {:?}",
            exchange.output
        );

        assert!(repl.handle_command(".timing off"));
        assert!(repl.handle_command(":reset"));
        assert!(!repl.timing, "and an off preference survives it too");
        feed(&mut repl, &["3 + 3"]);
        let exchange = repl
            .transcript
            .exchanges()
            .last()
            .expect("the line after the second reset was run");
        assert!(
            exchange.output.iter().all(|line| !line.starts_with('[')),
            "with timing off, no annotation is recorded after a reset: {:?}",
            exchange.output
        );
    }

    /// `:vars` is a listing, and a listing whose order changes from one session
    /// to the next for the same bindings cannot be read or compared. `variables`
    /// is a `HashMap`, so the names are sorted rather than printed in whatever
    /// order the map hands them over.
    #[test]
    fn edge_vars_lists_every_name_in_a_fixed_order() {
        let mut repl = Repl::new();

        assert_eq!(repl.variable_lines(), None, "a session with nothing bound");

        for name in ["zebra", "apple", "mango", "_"] {
            repl.variables.insert(name.to_string(), Value::Number(1.0));
        }

        assert_eq!(
            repl.variable_lines(),
            Some(vec![
                "  _ = 1".to_string(),
                "  apple = 1".to_string(),
                "  mango = 1".to_string(),
                "  zebra = 1".to_string(),
            ]),
            "the listing is in name order however the map was filled"
        );
    }

    /// A block opens continuation mode and closes it when it balances. These are
    /// the three openers the old last-word heuristic missed — `repeat 3 times`
    /// ends in `times`, `to greet(name)` in `)` and `for each i from 1 to 10` in
    /// `10` — so each of them used to run half-written and report a parse error.
    #[test]
    fn edge_every_block_form_asks_for_its_continuation_line() {
        let _serial = crate::value::cycle_test_lock();
        {
            for opener in [
                "if 1 is greater than 0 then",
                "repeat 3 times",
                "to greet(name)",
                "lru_cache(10) to cached(n)",
                "lru_cache to cached(n)",
                "for each i from 1 to 10",
                "try",
                "while 1 is less than 10",
                "unless 1 is nothing then",
            ] {
                let mut repl = Repl::new();
                repl.execute_line(opener);

                assert!(
                    repl.in_multiline,
                    "{:?} opens a block, so the session keeps reading",
                    opener
                );

                repl.execute_line("end");

                assert!(!repl.in_multiline, "{:?} is closed by its 'end'", opener);
                assert!(
                    repl.multiline_buffer.is_empty(),
                    "{:?} leaves nothing buffered once it has run",
                    opener
                );
            }
        }
        crate::value::collect_cycles();
    }

    /// A `to` binds into a local scope rather than into the globals, so scanning
    /// the globals alone never offered a function the session had just defined —
    /// the name a user is most likely to be reaching for next.
    #[test]
    fn complete_offers_a_function_the_session_defined() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut repl = Repl::new();

            feed(&mut repl, &["to shout(word)", "    say word", "end"]);

            let matches = repl.complete("shout");
            assert!(
                matches.contains(&"shout".to_string()),
                "a `to` the session defined is completable: {:?}",
                matches
            );
        }
        crate::value::collect_cycles();
    }

    /// An `import` publishes a module's functions in the VM under the
    /// `MathUtils_circle_area` name a call through the module resolves to. That name
    /// is how the VM reaches the function, not one the program wrote, so it must not
    /// reach completion, `:vars` or `:funcs` — the module's own name is what a
    /// session offers instead. The call itself has to keep working, so this asserts
    /// both halves.
    #[test]
    fn edge_an_imported_modules_internal_names_are_not_session_names() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut repl = Repl::new();

            feed(&mut repl, &["import MathUtils"]);
            assert!(
                repl.run_code("MathUtils.circle_area(2)").is_ok(),
                "the name the module is reached by still calls through"
            );

            let names = repl.session_names();
            for name in &names {
                assert!(
                    !name.contains("MathUtils_"),
                    "{:?} is the VM's own name for a module member, not the session's: {:?}",
                    name,
                    names
                );
            }
            assert!(
                names.contains(&"MathUtils".to_string()) && names.contains(&"TAU".to_string()),
                "what the module binds under its own names is still the session's: {:?}",
                names
            );
            assert!(
                !repl
                    .complete("MathUtils_")
                    .contains(&"MathUtils_circle_area".to_string()),
                "and the internal name is not completable: {:?}",
                repl.complete("MathUtils_")
            );
            assert_eq!(
                repl.function_lines(),
                None,
                "a module's functions are reached as MathUtils.circle_area, so :funcs has \
         nothing of the session's own to list"
            );
        }
        crate::value::collect_cycles();
    }

    /// A block the whole user typed in one line needs no continuation line, and a
    /// REPL that asked for one anyway would sit waiting for an `end` the user
    /// never typed.
    #[test]
    fn edge_a_block_typed_on_one_line_does_not_wait_for_an_end() {
        let mut repl = Repl::new();

        repl.execute_line("if 1 is greater than 0 then say \"yes\" end");

        assert!(
            !repl.in_multiline,
            "the block was already closed by the time the line ended"
        );
        assert!(repl.multiline_buffer.is_empty());
    }

    /// A stray `end` opens nothing. Matching the last word of a line made it open
    /// a block, and every line after it was buffered into that block and never run
    /// or reported.
    #[test]
    fn edge_a_stray_end_does_not_capture_the_lines_after_it() {
        let mut repl = Repl::new();

        repl.execute_line("end");
        assert!(
            !repl.in_multiline,
            "an 'end' that closes nothing opens nothing"
        );

        repl.execute_line("2 + 3");

        assert_eq!(
            repl.variables.get("_"),
            Some(&Value::Number(5.0)),
            "the line after a stray 'end' ran instead of being buffered"
        );
    }

    /// A block keyword inside a string is text. Matching the line's last word got
    /// this wrong too, in both directions.
    #[test]
    fn edge_a_block_keyword_inside_a_string_is_not_a_block() {
        let mut repl = Repl::new();

        repl.execute_line(r#"say "end""#);

        assert!(
            !repl.in_multiline,
            "a quoted 'end' neither closes nor opens a block"
        );
        assert!(repl.multiline_buffer.is_empty());
    }

    /// A line the lexer refuses is a line the user is going to retype. Waiting for
    /// an `end` that will never balance it would hang the session on it forever.
    #[test]
    fn edge_a_line_that_cannot_be_lexed_does_not_wait_for_an_end() {
        let mut repl = Repl::new();

        repl.execute_line("say \"unclosed");

        assert!(
            !repl.in_multiline,
            "an unlexable line is reported, not buffered forever"
        );
        assert!(repl.multiline_buffer.is_empty());
    }

    /// The two `to`s that are not function declarations are mid-statement. A
    /// detector that counted every `to` would hold the session open for an `end`
    /// the user has no reason to type, and a loop would then need a second one.
    #[test]
    fn edge_a_range_bound_or_an_alias_is_not_a_function_declaration() {
        let mut looped = Repl::new();
        looped.execute_line("for each i from 1 to 10");
        assert!(
            looped.in_multiline,
            "the loop itself is a block, whatever its range bound says"
        );
        looped.execute_line("end");
        assert!(
            !looped.in_multiline,
            "one 'end' closes the loop, so the range bound's 'to' is not a second block"
        );

        for line in ["import files to F", "set x to 10", r#"say "to""#] {
            let mut repl = Repl::new();
            repl.execute_line(line);

            assert!(
                !repl.in_multiline,
                "{:?} is a whole statement, not an unclosed body",
                line
            );
        }
    }

    /// EOF with a block still open ends the session, and says why. Dropping the
    /// buffer made an unfinished block indistinguishable from a finished one: the
    /// session printed `Goodbye!` either way.
    #[test]
    fn edge_eof_with_an_unclosed_block_reports_it_and_lets_the_buffer_go() {
        let mut repl = Repl::new();

        feed(
            &mut repl,
            &["if 1 is greater than 0 then", "    say \"yes\""],
        );
        assert!(repl.in_multiline);

        repl.report_unclosed_block();

        assert!(
            repl.multiline_buffer.is_empty(),
            "the unclosed lines are reported, not silently dropped"
        );
        assert!(
            !repl.in_multiline,
            "and the session is not left waiting for an end that will not come"
        );
    }

    /// Nothing buffered is nothing to report, so EOF after a complete program is
    /// a clean goodbye rather than a complaint about an empty block.
    #[test]
    fn edge_eof_with_nothing_buffered_is_not_an_incomplete_block() {
        let mut repl = Repl::new();

        repl.execute_line("2 + 3");
        repl.report_unclosed_block();

        assert!(!repl.in_multiline);
        assert!(repl.multiline_buffer.is_empty());
    }

    /// A REPL has to carry state from one line to the next, and it could not: the
    /// VM was reused so the *value* survived, but each line was analyzed against
    /// an empty scope, so `set x to 1` then `say x` was
    /// `AnalyzerError: Unknown variable 'x'`. Every other test here avoided a
    /// cross-line read, which is why the suite was green.
    #[test]
    fn a_name_bound_on_one_line_is_readable_by_the_next() {
        let mut repl = Repl::new();

        feed(
            &mut repl,
            &[
                "set x to 41",
                "set y to x + 1",
                "if y is greater than 40 then",
                "    say \"CARRYING\"",
                "end",
            ],
        );

        assert!(
            repl.complete("x").contains(&"x".to_string()),
            "the name is the session's: {:?}",
            repl.complete("x")
        );
        assert!(
            !repl.in_multiline,
            "the block that reads a bound name ran instead of being reported"
        );
    }

    /// The same across a `to`, which is the case a name list is most likely to
    /// miss: a function binds through `declare` + `set_var`, and a line that only
    /// calls it names nothing.
    #[test]
    fn a_function_defined_on_one_line_is_callable_from_the_next() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut repl = Repl::new();

            feed(
                &mut repl,
                &[
                    "to shout(word)",
                    "    say word",
                    "end",
                    r#"shout("CALLED")"#,
                ],
            );

            assert!(
                repl.complete("shout").contains(&"shout".to_string()),
                "the function is the session's: {:?}",
                repl.complete("shout")
            );
            assert_eq!(
                repl.lookup("shout").map(|value| value.to_string()),
                Some("<function shout>".to_string()),
                "and it is callable from the line that follows the declaration"
            );
        }
        crate::value::collect_cycles();
    }

    /// `:funcs` is a listing. It used to print "User-defined functions are stored
    /// in the VM" and name none, so a test that ran it could not tell a working
    /// listing from a missing one.
    #[test]
    fn funcs_lists_the_functions_the_session_declared() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut repl = Repl::new();
            assert_eq!(repl.function_lines(), None, "a session with no functions");

            feed(
                &mut repl,
                &[
                    "to shout(word)",
                    "    say word",
                    "end",
                    "to whisper(word)",
                    "    say word",
                    "end",
                ],
            );

            assert_eq!(
                repl.function_lines(),
                Some(vec!["  shout".to_string(), "  whisper".to_string()]),
                "both functions, in name order"
            );
        }
        crate::value::collect_cycles();
    }

    /// A variable a `set` bound is a name of the session, so it is in `:vars` and
    /// in completion. `:vars` read only the REPL's own map, which held `_` and
    /// nothing else, so a session that had bound a dozen names listed one.
    #[test]
    fn edge_vars_lists_the_names_the_session_has_bound() {
        let mut repl = Repl::new();

        feed(&mut repl, &["set zebra to 1", "set apple to 2"]);

        let lines = repl.variable_lines().expect("the session bound two names");
        assert!(
            lines.contains(&"  zebra = 1".to_string())
                && lines.contains(&"  apple = 2".to_string()),
            "a `set` the session made is one of its variables: {:?}",
            lines
        );
    }

    /// `:inspect` looks in the VM, not only in the REPL's own map. `set`, `to` and
    /// `import` all bind there, so it reported "Variable not found" for every name
    /// a session had actually bound — including one bound a line earlier.
    #[test]
    fn edge_inspect_finds_a_name_the_session_bound() {
        let mut repl = Repl::new();

        assert_eq!(repl.lookup("nothing_here"), None);

        feed(&mut repl, &["set counter to 7"]);

        assert_eq!(
            repl.lookup("counter").map(|value| value.to_string()),
            Some("7".to_string()),
            "the value a `set` bound is the session's to inspect"
        );
        assert!(
            repl.handle_command(":inspect counter"),
            "and the command that reads it runs"
        );
        assert_eq!(
            repl.lookup("nothing_here"),
            None,
            "a name nothing bound is still absent"
        );
    }

    /// `:inspect` reports the Redblue type of what it found, which is the name
    /// `type_of` reports and a `Runtime` error quotes. It used to report
    /// `std::any::type_name_of_val`, the *Rust* type of the value — so a number,
    /// a text, a list and a function were all `redblue::value::Value` and the
    /// line said the same thing about every value in the session.
    #[test]
    fn edge_inspect_reports_the_redblue_type_of_the_value() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut repl = Repl::new();

            feed(
                &mut repl,
                &[
                    "set counter to 7",
                    "set words to [\"a\", \"b\"]",
                    "set who to \"ann\"",
                    "set answer to yes",
                    "to greet(who)",
                    "    return who",
                    "end",
                ],
            );

            for (name, expected) in [
                ("counter", "number"),
                ("words", "list"),
                ("who", "text"),
                ("answer", "yes/no"),
                ("greet", "function"),
            ] {
                let value = repl
                    .lookup(name)
                    .unwrap_or_else(|| panic!("the session bound {name:?}"));
                let lines = repl
                    .inspect_lines(name)
                    .unwrap_or_else(|| panic!("{name:?} is the session's to inspect"));
                assert_eq!(
                    lines,
                    vec![format!("{name}: {value}"), format!("Type: {expected}")],
                    "{name:?} holds {value} and :inspect reports it as a {expected}"
                );
            }

            assert_eq!(
                repl.inspect_lines("nosuchthing"),
                None,
                "a name nothing bound has no lines to print"
            );
        }
        crate::value::collect_cycles();
    }

    /// `:save` and `:restore` are the same file, and a restore has to bring back
    /// the *state*, not only the text of the session. It used to put the lines
    /// back in the history and nothing else, so `set x to 1`, `:save`, a fresh
    /// session and `:restore` left `say x` an `AnalyzerError: Unknown variable
    /// 'x'` — the lines were back and what they had bound was not.
    #[test]
    fn save_and_restore_round_trip_the_session_through_the_repl() {
        let path = scratch_path("session", "txt");
        let mut saved = Repl::new();
        feed(&mut saved, &["set x to 1", "say \"saved\""]);
        assert!(saved.handle_command(&format!(":save {}", path.display())));
        assert_eq!(saved.history.len(), 2, "both lines were recorded");

        let mut restored = Repl::new();
        assert!(restored.handle_command(&format!(":restore {}", path.display())));

        assert_eq!(
            restored.history.len(),
            2,
            "the restored session holds the lines that were saved"
        );
        assert_eq!(
            restored.history.get(0).map(String::as_str),
            Some("set x to 1")
        );
        assert_eq!(
            restored.history.search("say"),
            Some("say \"saved\"".to_string()),
            "and they are the lines the user can reach again"
        );
        assert_eq!(
            restored.lookup("x").map(|value| value.to_string()),
            Some("1".to_string()),
            "and the name they bound is the session's to read on the next line"
        );
        assert!(
            restored.run_code("say x").is_ok(),
            "so a restored session can say what it restored"
        );

        let _ = std::fs::remove_file(&path);
    }

    /// A restore runs the lines it read back, and a block the session had typed
    /// over several lines comes back whole — through the same buffering the read
    /// loop uses, not as one line of source.
    #[test]
    fn edge_a_restored_block_runs_as_the_block_it_was() {
        let _serial = crate::value::cycle_test_lock();
        {
            let path = scratch_path("block-session", "txt");
            let mut saved = Repl::new();
            feed(
                &mut saved,
                &["to shout(word)", "    say word", "end", "shout(\"SAVED\")"],
            );
            assert!(saved.handle_command(&format!(":save {}", path.display())));

            let mut restored = Repl::new();
            assert!(restored.handle_command(&format!(":restore {}", path.display())));

            assert!(
                restored.run_code("shout(\"RESTORED\")").is_ok(),
                "the function the saved lines declared is the restored session's to call"
            );
            assert!(
                !restored.in_multiline,
                "and the replayed block closed itself: {:?}",
                restored.multiline_buffer
            );

            let _ = std::fs::remove_file(&path);
        }
        crate::value::collect_cycles();
    }

    /// A line of the saved file that was a command is listed again and not run
    /// again. `:restore` used to end the session it was restoring into, because
    /// the saved file held the `:quit` that wrote it — a command that quits is
    /// not something a restore replays.
    #[test]
    fn edge_a_restored_command_is_listed_and_not_run_again() {
        let path = scratch_path("command-session", "txt");
        let mut saved = Repl::new();
        feed(&mut saved, &["set x to 1", ":vars"]);
        assert!(saved.handle_command(&format!(":save {}", path.display())));

        let mut restored = Repl::new();
        assert!(restored.handle_command(&format!(":restore {}", path.display())));

        assert!(
            restored.running,
            "the session is still there after the restore"
        );
        assert_eq!(
            restored.history.len(),
            2,
            "both lines are back, the command among them"
        );
        assert_eq!(
            restored.lookup("x").map(|value| value.to_string()),
            Some("1".to_string()),
            "and the source among them ran, which is the binding it made"
        );

        let _ = std::fs::remove_file(&path);
    }

    /// A restore of a file that is not there is a failure the user is told about,
    /// and the history it was going to replace is left alone.
    #[test]
    fn edge_restore_of_a_missing_file_leaves_the_history_alone() {
        let path = scratch_path("never-saved", "txt");
        let _ = std::fs::remove_file(&path);
        assert!(
            !path.exists(),
            "the path under test must not exist for this to mean anything"
        );

        let mut repl = Repl::new();
        feed(&mut repl, &["set x to 1"]);

        assert!(repl.handle_command(&format!(":restore {}", path.display())));

        assert_eq!(
            repl.history.len(),
            1,
            "a restore that failed did not throw the session's own history away"
        );
    }

    /// A block the user opened and never closed buffered without limit, so a piped
    /// block whose `end` never arrived grew until the process ran out of memory —
    /// and `report_unclosed_block` then printed all of it. Past the limit the
    /// session drops the block, says so, and goes back to reading lines.
    #[test]
    fn edge_a_block_that_outgrows_the_buffer_is_dropped_not_kept() {
        let mut repl = Repl::new();
        repl.execute_line("repeat 3 times");

        feed_repeatedly(&mut repl, r#"    say "x""#, super::MAX_BLOCK_LINES + 10);

        assert!(
            repl.multiline_buffer.is_empty(),
            "the block is dropped rather than buffered without limit"
        );
        assert!(
            !repl.in_multiline,
            "and the session goes back to reading whole lines"
        );

        repl.execute_line("2 + 3");
        assert_eq!(
            repl.lookup("_").map(|value| value.to_string()),
            Some("5".to_string()),
            "the session carries on after giving up on the block"
        );
    }

    /// A block can be huge in a handful of lines, so the byte limit is not implied
    /// by the line limit.
    #[test]
    fn edge_a_block_of_few_very_long_lines_is_dropped_too() {
        let mut repl = Repl::new();
        repl.execute_line("repeat 3 times");

        let long = format!("say \"{}\"", "a".repeat(super::MAX_BLOCK_BYTES / 4));
        feed_repeatedly(&mut repl, &long, 8);

        assert!(
            repl.multiline_buffer.is_empty(),
            "{} bytes of block is more than a session holds",
            super::MAX_BLOCK_BYTES
        );
        assert!(!repl.in_multiline);
    }

    /// The report of an unclosed block echoes the lines back so the user can see
    /// what was lost — but not all of them, or the report is the second problem.
    /// The count of what was left out is printed instead.
    #[test]
    fn edge_the_report_of_an_unclosed_block_echoes_only_some_of_it() {
        let mut repl = Repl::new();
        repl.execute_line("repeat 3 times");

        let body = super::BLOCK_REPORT_LINES + 5;
        let lines: Vec<String> = (0..body)
            .map(|index| format!("    say \"{}\"", index))
            .collect();
        feed(
            &mut repl,
            &lines.iter().map(String::as_str).collect::<Vec<_>>(),
        );

        repl.report_unclosed_block();

        assert!(
            repl.multiline_buffer.is_empty(),
            "and the buffer is released either way"
        );
        assert!(
            repl.history.len() <= body + 1,
            "the session kept the lines it read"
        );
    }

    /// Everything `:help` shows under "Quick Reference" is a program this session
    /// can run. It was a hand-written list, and `if x > 5 then` on it is not
    /// Redblue — a user who typed what the help showed got a parse error.
    #[test]
    fn edge_every_quick_reference_snippet_is_a_program_the_session_runs() {
        let mut repl = Repl::new();

        for (caption, source) in super::QUICK_REFERENCE {
            let outcome = repl.run_code(source);
            assert!(
                outcome.is_ok(),
                "the {:?} example {:?} is Redblue: {:?}",
                caption,
                source,
                outcome.err()
            );
        }
    }

    /// `:example` is the same list, and it used to promise an interpolation `say`
    /// does not perform: `say "Hello, {{name}}!"` printed `Hello, {{name}}!`. Each
    /// entry is run here, so an example cannot be shown unless the session can run
    /// it.
    #[test]
    fn edge_every_example_is_a_program_the_session_runs() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut repl = Repl::new();

            for (caption, source) in super::EXAMPLES {
                let outcome = repl.run_code(source);
                assert!(
                    outcome.is_ok(),
                    "the {:?} example is Redblue: {:?}",
                    caption,
                    outcome.err()
                );
                assert!(
                    !source.contains("{{") && !source.contains("}}"),
                    "the {:?} example does not promise an interpolation `say` does not do",
                    caption
                );
            }
        }
        crate::value::collect_cycles();
    }

    /// The four questions about code, answered by a live session rather than by
    /// the pure helpers they are written on.
    ///
    /// They are driven through [`Repl::feed`] — history, dispatch and all — so a
    /// command that parses but is never dispatched fails here. Before this phase
    /// the table had seventeen commands and not one that inspected anything:
    /// answering "what kind of thing is `[1, 2]`" or "where does `uppercase`
    /// come from" meant leaving the REPL.
    mod introspection {
        use super::{feed, Repl};
        use crate::repl::commands::ReplCommand;
        use crate::stdlib;

        /// A session with three bindings, fed through the read loop's order.
        fn session_with_bindings() -> Repl {
            let mut repl = Repl::new();
            feed(
                &mut repl,
                &[
                    "set counter to 3",
                    "set nums to [1, 2]",
                    "to double(n)\n    return n * 2\nend",
                ],
            );
            repl
        }

        /// A directory for a test's files, named after the test so two running in
        /// parallel cannot collide. Under `target/tmp/`, never `/tmp`.
        fn temp_dir(name: &str) -> std::path::PathBuf {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target/tmp")
                .join(name);
            std::fs::create_dir_all(&dir)
                .unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
            dir
        }

        /// `.type` answers with the value, its kind, and where it was written —
        /// the third of which nothing in the REPL said before.
        #[test]
        fn type_reports_the_value_its_kind_and_the_line_it_was_written_on() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = session_with_bindings();

                let lines = repl
                    .type_answer("nums")
                    .expect("a bound name is a question :type can answer");
                let joined = lines.join("\n");

                assert!(
                    joined.contains("value: [1, 2]"),
                    "the value as the language prints it: {:?}",
                    lines
                );
                assert!(
                    joined.contains("kind:  list (2 item(s))"),
                    "the kind and how much of it: {:?}",
                    lines
                );
                assert!(
                    joined.contains("from:  <session>:2"),
                    "and the line it was written on, which is the line :history shows: {:?}",
                    lines
                );
                assert!(
                    joined.contains("set nums to [1, 2]"),
                    "quoted back, so the span can be checked against the history: {:?}",
                    lines
                );
            }
            crate::value::collect_cycles();
        }

        /// A question is a question. `.type` used to run whatever it was given
        /// through the session's own pipeline, so `:type set sneaky to 1` bound a
        /// name the session's history holds no line for — `.which` would then
        /// call it unknown while the next typed line reached it — and `:type say
        /// "hi"` printed a line nobody asked for. Both are refused by name, and
        /// the session is left exactly as the question found it.
        #[test]
        fn edge_type_refuses_a_program_and_the_session_never_knows_it_happened() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = session_with_bindings();
                let last_result = repl.lookup("_").cloned();

                for (program, keyword) in [
                    ("set sneaky to 1", "set"),
                    ("say \"typed, not said\"", "say"),
                    ("print \"typed, not printed\"", "print"),
                    ("import files", "import"),
                    ("to helper()\n    return 1\nend", "to"),
                    ("set a to 1\nset b to 2", "statement"),
                ] {
                    let refusal = repl
                        .type_answer(program)
                        .expect_err("a program is not a question about one value");
                    assert!(
                        refusal.contains(keyword),
                        "{:?} is refused naming {:?}, got: {}",
                        program,
                        keyword,
                        refusal
                    );
                    assert!(
                        refusal.starts_with("Error:"),
                        "and the refusal is an error, not a value of some kind: {}",
                        refusal
                    );
                }

                assert!(
                    repl.lookup("sneaky").is_none() && repl.lookup("helper").is_none(),
                    "no name was bound by a command that refused to run"
                );
                assert_eq!(
                    repl.which_answer("sneaky").join("\n"),
                    "sneaky: unknown",
                    "and nothing is left behind for :which to be wrong about"
                );
                assert_eq!(
                    repl.lookup("_").cloned(),
                    last_result,
                    "and the last result is still the last line's, not a question's"
                );
                assert!(
                    repl.type_answer("counter").is_ok(),
                    "the session is still a session: it answers the next question"
                );
            }
            crate::value::collect_cycles();
        }

        /// The one thing a clone of the bindings cannot undo is an effect that
        /// leaves the process, so a call that reaches the filesystem, the
        /// network, the clock, the terminal, standard input or the random stream
        /// is refused before it runs. Asserted on the file, because "it said no"
        /// and "the file is still there" are different claims and only one of
        /// them is the point.
        ///
        /// A *read* is in that list now, and it was not. `files.read` changes
        /// nothing on disk, so it was treated as answerable — which is how a
        /// question could block forever on a FIFO and how `files.read("/home/…")`
        /// printed the user's home directory into a transcript they had agreed to
        /// nothing about. It blocks, and it reaches out of the process to do it.
        #[test]
        fn edge_type_refuses_a_call_that_changes_the_world_and_the_file_survives() {
            let dir = temp_dir("repl_type_effects");
            let path = dir.join("notes.rb");
            let copy = dir.join("copy.rb");
            std::fs::write(&path, "original").expect("the test needs a file to protect");
            let _ = std::fs::remove_file(&copy);
            let quoted = path.to_string_lossy().replace('\\', "/");
            let quoted_copy = copy.to_string_lossy().replace('\\', "/");

            let mut repl = Repl::new();
            for call in [
                format!("files.write(\"{quoted}\", \"clobbered\")"),
                format!("files.delete(\"{quoted}\")"),
                format!("files.copy(\"{quoted}\", \"{quoted_copy}\")"),
                format!("files_append(\"{quoted}\", \"more\")"),
                format!("files.read(\"{quoted}\")"),
                format!("files.lines(\"{quoted}\")"),
                format!("files.exists(\"{quoted}\")"),
                "time.sleep(0)".to_string(),
                "time_sleep(0)".to_string(),
                "time.now()".to_string(),
                "time_now()".to_string(),
                "input()".to_string(),
                "console.log(\"typed\")".to_string(),
                "random.seed(1)".to_string(),
                "random()".to_string(),
                "random.number()".to_string(),
                "random.choice([1, 2])".to_string(),
                "random.shuffle([1, 2])".to_string(),
            ] {
                let refusal = repl
                    .type_answer(&call)
                    .expect_err("a call that leaves the process is not a question");
                assert!(
                    refusal.starts_with("Error:") && refusal.contains("sighelp"),
                    "{} is refused with somewhere to go instead: {}",
                    call,
                    refusal
                );
            }

            assert_eq!(
                std::fs::read_to_string(&path).expect("the file is still there"),
                "original",
                "not one of those calls wrote to it"
            );
            assert!(
                !copy.exists(),
                "and the copy was never made either: a refusal is not a plan"
            );

            // And the value system itself is still answerable — the refusal list
            // is a list of the calls that leave it, not a refusal to answer.
            let lines = repl
                .type_answer("uppercase(\"redblue\")")
                .expect("a call that only answers a value is still a question");
            assert!(
                lines[0].contains("value: REDBLUE"),
                "what does not leave the process still answers: {:?}",
                lines
            );
        }

        /// An alias is another name for a module, so a call through one reaches
        /// the same function and has to be refused the same way — and a call
        /// through an alias to a function that *is* answerable still answers, so
        /// the rule is about what the function does and not about how it is
        /// written.
        #[test]
        fn edge_type_refuses_a_call_written_through_an_import_alias() {
            let mut repl = Repl::new();
            feed(&mut repl, &["import files as F", "import json to J"]);

            for (call, named) in [
                ("F.delete(\"notes.rb\")", Some("files_delete")),
                // The reads are refused through an alias exactly as they are
                // under the module's own name: `F` *is* `files`.
                ("F.read(\"notes.rb\")", Some("files_read")),
                ("F.exists(\"notes.rb\")", Some("files_exists")),
                ("J.parse(\"{}\")", None),
                ("J.stringify([1])", None),
            ] {
                match named {
                    // The refusal names the registry's function, not the spelling
                    // the user typed: an alias is a name for a module, not a
                    // second module.
                    Some(expected) => {
                        let refusal = repl
                            .type_answer(call)
                            .expect_err("a call behind an alias is the same call");
                        assert!(
                            refusal.contains(expected),
                            "{} is refused as {}, got: {}",
                            call,
                            expected,
                            refusal
                        );
                    }
                    None => {
                        assert!(
                            repl.type_answer(call).is_ok(),
                            "{} changes nothing outside the value it answers",
                            call
                        );
                    }
                }
            }
        }

        /// A call to a `to` function is a real question with a real answer, and
        /// the function's own `set` writes a global. So the run happens on a fork
        /// of the session's bindings: `counter` is still 3 afterwards, because
        /// describing what `bump()` answers is not the same as running it.
        #[test]
        fn type_calls_a_session_function_without_running_it_against_the_session() {
            let _serial = crate::value::cycle_test_lock();
            let mut repl = session_with_bindings();
            feed(
                &mut repl,
                &["to bump()\n    set counter to counter + 1\n    say \"bumped\"\n    return counter\nend"],
            );
            let before = repl.lookup("counter").cloned().expect("counter is bound");
            let recorded_before = repl.which_answer("counter").join("\n");

            let lines = repl
                .type_answer("bump()")
                .expect("a function the session declared is a call it can describe");
            assert!(
                lines[0].contains("value: 4"),
                "what it answers is the value after the increment: {:?}",
                lines
            );

            assert_eq!(
                repl.lookup("counter"),
                Some(&before),
                "and the session's own counter is untouched: the call ran on a fork"
            );
            assert_eq!(
                repl.which_answer("counter").join("\n"),
                recorded_before,
                "and nothing else moved either — asking a question changes no answer \
                 the next question would give"
            );
        }

        /// A question about a value cannot answer one about a *call the session made
        /// before it*, and reading only the expression the user typed is how that
        /// is got wrong.
        ///
        /// `to evil()` calls `files.delete`, and `:type evil()` writes no call at
        /// all: the only thing in it is the name `evil`. So the early gate read
        /// the expression, found nothing effectful, and ran the question — on a
        /// fork, which copies the bindings and shares the process — and the file
        /// was deleted. The fork was never going to help with this and never was
        /// asked to; the hole was in *what was refused*, not in what was isolated.
        ///
        /// Every shape a declaration can hide behind is checked, because each one
        /// is a separate way to spell the same mistake: through another function
        /// (so the walk has to be transitive, not one level), through a module's
        /// own member, through an object's method, and through a function *value*
        /// handed to `map` — which writes no name at all, and is therefore only
        /// stoppable at the call.
        ///
        /// The file is the witness for every one of them. A refusal that said
        /// "no" while the file went anyway would pass an assertion on the
        /// message alone, so nothing here checks the message until afterwards.
        #[test]
        fn edge_type_refuses_a_question_whose_call_hides_behind_a_declared_function() {
            let _serial = crate::value::cycle_test_lock();
            {
                let dir = temp_dir("repl_type_callee");
                let path = dir.join("victim.rb");
                std::fs::write(&path, "original").expect("the test needs a file to protect");
                let quoted = path.to_string_lossy().replace('\\', "/");

                let mut repl = Repl::new();
                feed(
                &mut repl,
                &[
                    // Directly.
                    &format!("to evil()\n    files.delete(\"{quoted}\")\nend"),
                    // One call removed: the walk has to follow the body.
                    "to middle()\n    evil()\nend",
                    // Two removed, and mutual: the walk has to terminate.
                    "to left()\n    right()\nend",
                    &format!("to right()\n    left()\n    files.delete(\"{quoted}\")\nend"),
                    // Through a module the session declared itself.
                    &format!(
                        "module Vault\n    export empty\n    to empty()\n        \
                         files.delete(\"{quoted}\")\n    end\nend"
                    ),
                    // Through an object's method, where the callee is not a name
                    // any binding holds.
                    &format!(
                        "object Safe\n    to empty()\n        files.delete(\"{quoted}\")\n    end\nend"
                    ),
                ],
            );

                for question in [
                    "evil()",
                    "middle()",
                    "left()",
                    "Vault.empty()",
                    "Safe.empty()",
                ] {
                    let refusal = repl.type_answer(question).expect_err(
                        "a question whose call reaches the filesystem is not a question",
                    );
                    // The *early* refusal, not merely a refusal: these are all calls
                    // the walk can reach by name, and each is answered before the run
                    // with somewhere to go instead. A refusal raised at the call
                    // would say the same thing about the file and say nothing about
                    // when it was decided.
                    assert!(
                        refusal.contains("`:sighelp files_delete` describes it"),
                        "{question} is refused by name, before anything runs: {refusal}"
                    );
                    assert_eq!(
                        std::fs::read_to_string(&path).expect("the file is still there"),
                        "original",
                        "{question} deleted the file it was a question about"
                    );
                }

                // And the one that only a refusal *at the call* can stop, because the
                // expression names nothing that is called: `map` is handed a function
                // value, and the call to it is made by the builtin rather than
                // written in the source.
                feed(&mut repl, &["to keep(n)\n    return n\nend"]);
                let refusal = repl
                    .type_answer("map([1, 2], evil)")
                    .expect_err("a function value handed to map is called just the same");
                assert!(
                refusal.contains("files_delete") && !refusal.contains(":sighelp"),
                "this one is caught where it happens rather than where it is written: {refusal}"
            );
                assert_eq!(
                    std::fs::read_to_string(&path).expect("the file is still there"),
                    "original",
                    "the file is still there after the last of them"
                );

                // The walk is a refinement, not the whole rule: a function that only
                // answers a value is still describable, through the same door.
                let lines = repl
                    .type_answer("map([1, 2], keep)")
                    .expect("mapping a function that only answers is a question with an answer");
                assert!(
                    lines[0].contains("value: [1, 2]"),
                    "and it answers: {:?}",
                    lines
                );
            }
            crate::value::collect_cycles();
        }

        /// The refusal belongs to the *question*, and to nothing else.
        ///
        /// It is a flag on one VM rather than a change to the language, so the
        /// sharpest way to pin it is to show that the very call `.type` refuses
        /// still works on the line after: `files.write` is what the file module is
        /// for, and a gate that had leaked into ordinary evaluation would have
        /// broken the language to protect it. A file written by the session and a
        /// question about it refused is the only pair of claims that can both be
        /// true.
        #[test]
        fn edge_the_refusal_is_the_questions_and_not_the_language() {
            let dir = temp_dir("repl_type_only_questions");
            let path = dir.join("notes.rb");
            std::fs::write(&path, "before").expect("the test needs a file");
            let quoted = path.to_string_lossy().replace('\\', "/");

            let mut repl = Repl::new();

            // A session line runs on the session's own VM and is not guarded.
            let write = format!("files.write(\"{quoted}\", \"after\")");
            feed(&mut repl, &[&write]);
            assert_eq!(
                std::fs::read_to_string(&path).expect("the file is still there"),
                "after",
                "a program still writes files: the guard is a question's, not the language's"
            );

            // And the same call, asked as a question, is refused.
            let refusal = repl
                .type_answer(&format!("files.write(\"{quoted}\", \"clobbered\")"))
                .expect_err("asking the question is not running the line");
            assert!(
                refusal.contains("files_write"),
                "and it is refused as what it would have done: {refusal}"
            );
            assert_eq!(
                std::fs::read_to_string(&path).expect("the file is still there"),
                "after",
                "the refused question wrote nothing over it"
            );
        }

        /// A deep tree is a diagnostic, not a crash.
        ///
        /// `.type` walks the expression it is given before it evaluates it, and
        /// that walk used to recurse — on the REPL's own thread, which is the
        /// thread the user is typing on and is not the sized one
        /// [`crate::interpreter::run_isolated`] spawns for a program. The parser
        /// bounds nesting, so a tree deep enough to overflow is refused before
        /// the walk sees it; that is the *second* line of defence and this is what
        /// pins it, because the first one is the walk itself and it no longer
        /// exists.
        #[test]
        fn edge_a_deeply_nested_question_is_refused_rather_than_overflowing() {
            let mut repl = Repl::new();

            for question in [
                format!("{}1{}", "a+(".repeat(4000), ")".repeat(4000)),
                format!("{}b", "a.".repeat(4000)),
                format!("{}1{}", "[".repeat(4000), "]".repeat(4000)),
            ] {
                let refusal = repl
                    .type_answer(&question)
                    .expect_err("a tree deeper than the parser allows has no answer");
                assert!(
                    refusal.starts_with("Error:"),
                    "and it is reported: {}",
                    &refusal[..refusal.len().min(120)]
                );
            }

            // Premise: the session is still answering, so nothing above overflowed
            // anything and took the process with it.
            assert!(
                repl.type_answer("uppercase(\"ok\")")
                    .expect("the session survived the deep questions")
                    .join("")
                    .contains("OK"),
                "and a question afterwards is answered normally"
            );
        }

        /// `:reset` forgets the bindings. It used to keep the lines they were
        /// bound on, so `.which x` reported `<session>:3` — quoting a line of a
        /// session that had been thrown away — for a name nothing held any more.
        #[test]
        fn edge_a_reset_forgets_the_lines_of_the_bindings_it_forgets() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = session_with_bindings();
                assert!(
                    repl.which_answer("counter")
                        .contains(&"counter: session binding".to_string()),
                    "premise: the binding is reported before the reset"
                );

                repl.reset_session();

                let answer = repl.which_answer("counter").join("\n");
                assert_eq!(answer, "counter: unknown", "a reset session holds nothing");
                assert!(
                    !answer.contains("<session>"),
                    "and there is no line left to point at: {}",
                    answer
                );
                assert!(
                    repl.type_answer("counter").is_err(),
                    "and the value is gone with the binding"
                );
            }
            crate::value::collect_cycles();
        }

        /// One `import` binds three names here — two modules and an alias — and
        /// all three are recorded. Reading only the identifier after the keyword
        /// recorded `files` and called `network` and `net` unknown, for names the
        /// session held and a program would have called.
        #[test]
        fn edge_which_names_every_name_one_import_binds() {
            let mut repl = Repl::new();
            feed(&mut repl, &["import files, network as net"]);

            for name in ["files", "network", "net"] {
                let answer = repl.which_answer(name).join("\n");
                assert!(
                    answer.contains("session binding"),
                    "{} is bound by the import that reached it: {}",
                    name,
                    answer
                );
                assert!(
                    answer.contains("<session>:1"),
                    "on the line it was written on: {}",
                    answer
                );
                assert!(
                    answer.contains("import files, network as net"),
                    "which is quoted so the span can be checked: {}",
                    answer
                );
            }

            // The older alias spelling binds the same two kinds of name.
            feed(&mut repl, &["import csv as C"]);
            for name in ["csv", "C"] {
                assert!(
                    repl.which_answer(name)
                        .contains(&format!("{name}: session binding")),
                    "{} is bound by `import csv as C` too",
                    name
                );
            }
        }

        /// A `module Foo … end` declares a namespace rather than binding a
        /// value, which is why "was the name bound?" is the wrong question for it.
        /// `.which Foo` said *unknown* for a declaration the session had just
        /// run, and the documented contract said it should be recorded.
        #[test]
        fn edge_which_names_a_module_the_session_declared_itself() {
            let _serial = crate::value::cycle_test_lock();
            let mut repl = Repl::new();
            feed(
                &mut repl,
                &["module Greeter\n    to greet(n)\n        return \"hi, \" + n\n    end\n    export all\nend"],
            );

            let answer = repl.which_answer("Greeter").join("\n");
            assert!(
                answer.contains("session binding"),
                "the declaration is a binding of a namespace: {}",
                answer
            );
            assert!(
                answer.contains("<session>:1") && answer.contains("module Greeter"),
                "reported where it was written, and quoted: {}",
                answer
            );

            let member = repl.which_answer("Greeter.greet").join("\n");
            assert!(
                member.contains("session module member") && member.contains("of module Greeter"),
                "and what it published is the session's own: {}",
                member
            );
        }

        /// `set x to y` reads `y` and writes `x`. The `to` in it looks exactly
        /// like the `to` that opens a declaration, and treating it as one moved
        /// `y` to a line on which it was never written — the precise failure
        /// reading the source rather than a before/after diff was meant to avoid.
        #[test]
        fn edge_a_value_read_by_a_set_stays_on_the_line_that_bound_it() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set y to 1", "set x to y"]);

            let read = repl.which_answer("y").join("\n");
            assert!(
                read.contains("<session>:1") && read.contains("set y to 1"),
                "y was bound on the first line and only read on the second: {}",
                read
            );
            let written = repl.which_answer("x").join("\n");
            assert!(
                written.contains("<session>:2"),
                "and x is on the line that wrote it: {}",
                written
            );
        }

        /// An expression nobody bound is still a question `.type` answers, and
        /// the span it reports is the command itself rather than a history line
        /// that has nothing to do with the value.
        #[test]
        fn type_answers_about_an_expression_the_session_never_bound() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = session_with_bindings();

                let lines = repl
                    .type_answer("[1, 2]")
                    .expect("a literal is an expression, not a name to look up");
                let joined = lines.join("\n");

                assert!(joined.contains("value: [1, 2]"), "{:?}", lines);
                assert!(
                    joined.contains("evaluated at the prompt"),
                    "a literal was written in the command, so no other span is true: {:?}",
                    lines
                );
            }
            crate::value::collect_cycles();
        }

        /// A `.type` over something the session cannot evaluate is *that* error,
        /// not a panic and not a value of some kind: a number added to text, an
        /// unterminated string, and a division by zero each come back through the
        /// same channel a typed line would print them through — and the session is
        /// still a session afterwards.
        #[test]
        fn edge_type_reports_the_sessions_own_errors_and_survives_them() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = session_with_bindings();

                for (expression, needle) in [
                    ("1 + \"a\"", "Cannot add non-numbers"),
                    ("\"abc", "Unterminated string"),
                    ("1 / 0", "Division by zero"),
                    // One past the end, on a value nobody has indexed before: `.type`
                    // evaluates the expression, so an out-of-bounds index reaches the
                    // session's own bounds check and has to come back as its message.
                    ("[1][9]", "Index 9 is out of bounds"),
                ] {
                    let error = repl.type_answer(expression).unwrap_err();
                    assert!(
                        error.contains(needle),
                        "{:?} fails with {:?}, got {:?}",
                        expression,
                        needle,
                        error
                    );
                }

                // The other end of the same rule, and it is the one that is easy to
                // assume: a negative index is *not* out of bounds. SPEC.md §"List
                // Operations" makes it count from the end, so `-1` is the last item.
                // `.type` reports that value rather than refusing it, and pinning it
                // here is what stops a later "fix" turning it into an error.
                let last = repl
                    .type_answer("[1, 2, 3][-1]")
                    .expect("-1 names an element");
                assert!(
                    last[0].contains("value: 3"),
                    "index -1 counts from the end: {:?}",
                    last
                );
                let first = repl
                    .type_answer("[1, 2, 3][0]")
                    .expect("index 0 is the first");
                assert!(
                    first[0].contains("value: 1"),
                    "and index 0 is the first: {:?}",
                    first
                );

                assert!(
                    repl.type_answer("counter").is_ok(),
                    "a question the session can answer still is answered afterwards"
                );
                assert!(
                    repl.which_answer("counter")
                        .contains(&"counter: session binding".to_string()),
                    "and the session is not a fresh one: the binding is still here"
                );
            }
            crate::value::collect_cycles();
        }

        /// A name nothing binds is an error from the session's own analyzer, not
        /// a panic and not a value of some kind called "unknown".
        #[test]
        fn edge_type_of_an_unknown_name_is_a_clean_error() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = session_with_bindings();

                let error = repl
                    .type_answer("nosuchname")
                    .expect_err("a name nothing binds cannot be typed");

                assert!(
                    error.contains("nosuchname"),
                    "the error names what could not be found: {}",
                    error
                );
                assert!(
                    error.starts_with("Error:"),
                    "and is reported as the error it is: {}",
                    error
                );
            }
            crate::value::collect_cycles();
        }

        /// `.type` with nothing after it is the parser's missing-argument report,
        /// not a command that evaluated the empty string and printed a value.
        #[test]
        fn edge_type_with_no_argument_is_refused_before_anything_runs() {
            let mut repl = Repl::new();

            assert_eq!(
                ReplCommand::parse(":type"),
                ReplCommand::MissingArgument {
                    command: "type",
                    usage: "<expression>"
                },
                "an expression is what :type is asked about"
            );
            assert!(
                repl.handle_command(":type"),
                "and it is a command, not a program to evaluate"
            );
            assert!(
                repl.variables.is_empty(),
                "nothing was bound by a command that had nothing to evaluate"
            );
        }

        /// `.which` names a builtin, names this session's own binding over it, and
        /// says "unknown" for a name nothing binds — three answers from one
        /// command, which is what makes the lookup order visible.
        #[test]
        fn which_distinguishes_a_builtin_a_session_binding_and_an_unknown_name() {
            let mut repl = Repl::new();

            let builtin = repl.which_answer("uppercase").join("\n");
            assert!(
                builtin.contains("builtin"),
                "a registered builtin is named as one: {}",
                builtin
            );

            feed(&mut repl, &["set uppercase to 5"]);
            let shadowed = repl.which_answer("uppercase").join("\n");
            assert!(
                shadowed.contains("session binding"),
                "and the session binding that shadows it is reported as what the next \
                 line reaches: {}",
                shadowed
            );
            assert!(
                shadowed.contains("<session>:1"),
                "with the line it was written on: {}",
                shadowed
            );

            let unknown = repl.which_answer("nosuchname").join("\n");
            assert!(
                unknown.contains("unknown"),
                "a name nothing binds is unknown, not a builtin: {}",
                unknown
            );
        }

        /// A dotted name is one of two things, and the difference matters: a
        /// stdlib member is in the registry whether or not this session has ever
        /// heard of it, while a module member exists only because the session
        /// imported something. Asking "is it bound?" cannot tell them apart —
        /// every builtin is bound in the VM's globals — so `files.read` came back
        /// as a member of a module the session never imported.
        #[test]
        fn which_tells_a_stdlib_member_from_a_modules_own_member() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = Repl::new();
                feed(&mut repl, &["import MathUtils"]);

                let stdlib_member = repl.which_answer("files.read").join("\n");
                assert!(
                    stdlib_member.contains("module member")
                        && !stdlib_member.contains("session module member"),
                    "a stdlib member is in the registry, not in this session: {}",
                    stdlib_member
                );
                assert!(
                    stdlib_member.contains("callable as files.read"),
                    "and it is named the way a program writes it: {}",
                    stdlib_member
                );

                let own = repl.which_answer("MathUtils.circle_area").join("\n");
                assert!(
                    own.contains("session module member"),
                    "a member of a module this session imported is the session's own: {}",
                    own
                );
                assert!(
                    own.contains("of module MathUtils"),
                    "and names the module it belongs to: {}",
                    own
                );

                // The module name itself is a binding, and the line that made it is
                // the `import`.
                let module = repl.which_answer("MathUtils").join("\n");
                assert!(
                    module.contains("session binding") && module.contains("import MathUtils"),
                    "the module is bound by the import that reached it: {}",
                    module
                );
            }
            crate::value::collect_cycles();
        }

        /// A re-`set` of a name already bound reports the line the *new* value was
        /// written on. A before-and-after comparison of bindings could not see
        /// this, which is why `.which` reads the declaration rather than the
        /// change.
        #[test]
        fn edge_which_reports_the_latest_set_of_a_name() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 1", "set y to 2", "set x to 99"]);

            let answer = repl.which_answer("x").join("\n");

            assert!(
                answer.contains("<session>:3"),
                "the third line is where x was last written: {}",
                answer
            );
            assert!(
                answer.contains("set x to 99"),
                "and the line is quoted so it can be checked: {}",
                answer
            );
        }

        /// `.doc` answers from the registry, so the expectation is derived from it
        /// rather than written out: a member added to the language is listed
        /// without this test being edited.
        #[test]
        fn doc_lists_the_members_the_registry_registers() {
            let repl = Repl::new();

            for module in stdlib::MODULES {
                let answer = repl
                    .module_doc_answer(module)
                    .unwrap_or_else(|error| panic!("{} is a module: {}", module, error));
                for (listed, members) in stdlib::MODULE_MEMBERS.iter().filter(|(m, _)| m == module)
                {
                    for member in *members {
                        let spelling = format!("{}.{}", listed, member);
                        assert!(
                            answer.iter().any(|line| line.contains(&spelling)),
                            "{:?} lists {}",
                            module,
                            spelling
                        );
                    }
                }
            }
        }

        /// A name that is not a module is refused by name, and the refusal names
        /// the modules that do exist — an empty listing reads like a module with
        /// nothing in it.
        #[test]
        fn edge_doc_of_an_unknown_module_is_refused_by_name() {
            let repl = Repl::new();

            let error = repl
                .module_doc_answer("nosuchmodule")
                .expect_err("a name that is not a module gets no listing");

            assert!(
                error.contains("nosuchmodule"),
                "the refusal names the module asked for: {}",
                error
            );
            assert!(
                error.contains("json"),
                "and the ones that do exist, so the user can see the shape of the answer: {}",
                error
            );

            // The empty name is the boundary of the same refusal: it is not the
            // module that happens to have no members.
            assert!(repl.module_doc_answer("").is_err());
            assert!(
                repl.module_doc_answer("JSON").is_err(),
                "a module name is spelled exactly as it is registered"
            );
        }

        /// The two places that answer "is that a module, and what is in it" must
        /// answer it about the same names.
        ///
        /// `.doc <name>` (phase-056) lists a module's members and the completer
        /// (phase-061) offers them on `<name>.`, and both read the language's own
        /// table — which is what stops them drifting. That is worth pinning rather
        /// than asserting twice: a name the completer offers members for while
        /// `.doc` refuses it would leave a reader able to type something no
        /// listing will explain, and a module `.doc` documents that TAB never
        /// reaches would leave the finding half-fixed.
        #[test]
        fn edge_doc_and_completion_agree_about_which_names_are_modules() {
            let repl = Repl::new();
            let completer = crate::repl::completer::ReplCompleter::new();

            for module in stdlib::MODULES {
                let documented = repl
                    .module_doc_answer(module)
                    .unwrap_or_else(|error| panic!(".{module} is a module: {error}"));
                let offered = completer.complete(&format!("{module}."));
                assert!(
                    !offered.is_empty(),
                    "`{module}.` offers nothing, so the module {} .doc lists {} \
                     cannot be reached from the keyboard",
                    documented.first().map(String::as_str).unwrap_or(""),
                    offered.len()
                );
                for member in &offered {
                    let spelled = member
                        .strip_prefix(&format!("{module}."))
                        .unwrap_or_else(|| panic!("{member} is offered as a member of {module}"));
                    assert!(
                        documented.iter().any(|line| line.contains(spelled)),
                        "{member} is offered on TAB but {module}'s .doc listing does \
                         not mention it: {documented:?}"
                    );
                }
            }

            // And the refusal direction: a name that is not a module is refused by
            // `.doc` and offers no members, rather than one of them answering for
            // a name the other does not know.
            for not_a_module in ["nosuchmodule", "JSON", "json_parse"] {
                assert!(
                    repl.module_doc_answer(not_a_module).is_err(),
                    "`.doc {not_a_module}` should have been refused"
                );
                assert!(
                    completer.complete(&format!("{not_a_module}.")).is_empty(),
                    "`{not_a_module}.` offered members for a name that is not a module"
                );
            }

            // The empty name is the same refusal on the other side: `.doc` has no
            // module called nothing, and a bare `.` is not a member listing at all
            // — it is the reader asking which receivers exist.
            assert!(repl.module_doc_answer("").is_err());
            assert!(
                !completer.complete(".").is_empty(),
                "a bare dot offers the receivers, which is a different question"
            );
            assert!(
                completer
                    .complete(".")
                    .iter()
                    .all(|name| !name.contains('.')),
                "and every one of them is a bare name: {:?}",
                completer.complete(".")
            );
        }

        /// `.sighelp` reads the shape table, and every builtin on it answers.
        #[test]
        fn sighelp_answers_for_every_registered_builtin() {
            let repl = Repl::new();

            for name in stdlib::BUILTIN_NAMES {
                let answer = repl
                    .sighelp_answer(name)
                    .unwrap_or_else(|error| panic!("{} has a shape: {}", name, error));
                assert!(
                    answer[0].contains(name),
                    "{} answers under its own name: {:?}",
                    name,
                    answer
                );
            }
        }

        /// The boundary of a shape is the empty name, and a session function's
        /// shape is read from the declaration rather than guessed.
        #[test]
        fn edge_sighelp_of_an_empty_name_and_of_a_session_function() {
            let _serial = crate::value::cycle_test_lock();
            {
                let repl = session_with_bindings();

                assert!(
                    repl.sighelp_answer("").is_err(),
                    "an empty name is not a builtin with no parameters"
                );

                let answer = repl
                    .sighelp_answer("double")
                    .expect("a function the session declared is a call it can make")
                    .join("\n");
                assert!(
                    answer.contains("parameters: n"),
                    "the declared parameters are the shape: {}",
                    answer
                );
                assert!(
                    answer.contains("arity:       1"),
                    "and how many of them there are: {}",
                    answer
                );
            }
            crate::value::collect_cycles();
        }

        /// Every new command is in `:help`. The help text is built from the table,
        /// so this cannot drift unless the table does — but it is asserted by name
        /// because a command that works and is not documented is the defect the
        /// finding describes for the whole table.
        #[test]
        fn edge_help_names_every_command_that_inspects_code() {
            let help = ReplCommand::help_lines().join("\n");

            for command in ["type", "doc", "which", "sighelp"] {
                assert!(
                    help.contains(&format!(":{}", command)),
                    ":help names :{}: {}",
                    command,
                    help
                );
            }
        }

        /// And the completer offers them, which is the other half of "the command
        /// exists": a command nobody can complete is a command nobody types.
        #[test]
        fn edge_the_completer_offers_the_introspection_commands() {
            let repl = Repl::new();

            // Through a sigil, because that is how a command word is reached:
            // a bare `ty` offers the language's names, not `:type`. The sigil is
            // put back on what it offers, so that is what the answer is checked
            // against.
            for command in ["type", "doc", "which", "sighelp"] {
                let completions = repl.complete(&format!(":{}", command));
                let expected = format!(":{}", command);
                assert!(
                    completions.contains(&expected),
                    "{} is completed: {:?}",
                    expected,
                    completions
                );
            }
        }
    }

    /// `.search` — one keyword, four sources, each hit labelled.
    ///
    /// The sources are the four the finding names: the registry's shapes,
    /// `:help`, the session's bindings and its history. These drive the answer
    /// the command prints, so a source that goes dark fails here rather than
    /// looking like a clean search with fewer results.
    mod search {
        use super::{feed, Repl};
        use crate::repl::commands::ReplCommand;

        #[test]
        fn search_finds_each_source_and_labels_it() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set splitter to 1", "say \"split\""]);

            let answer = repl
                .search_answer("split")
                .expect("a keyword two characters long is a search");
            let joined = answer.join("\n");

            assert!(
                joined.contains("[builtin] split — split(text, separator)"),
                "the builtin and the shape .sighelp reads are one hit: {joined}"
            );
            assert!(
                joined.contains("[binding] splitter = 1"),
                "the session binding is found: {joined}"
            );
            assert!(
                joined.contains("[history]") && joined.contains("say \"split\""),
                "the history line is found: {joined}"
            );
        }

        #[test]
        fn search_finds_the_help_text_too() {
            let repl = Repl::new();

            let answer = repl
                .search_answer("sighelp")
                .expect("a command name is a searchable word");
            let joined = answer.join("\n");

            assert!(
                joined.contains("[help]") && joined.contains(":sighelp"),
                "the help line that documents .sighelp is a hit: {joined}"
            );
        }

        /// Exact-name hits come before hits that only contain the keyword, in
        /// one fixed query that has both: `split` is a builtin and `splitter` is
        /// a binding.
        #[test]
        fn search_ranks_an_exact_name_above_a_substring() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set splitter to 1"]);

            let answer = repl
                .search_answer("split")
                .expect("both kinds of hit are present");
            let joined = answer.join("\n");
            let exact = joined
                .find("[builtin] split —")
                .expect("the exact builtin name is a hit");
            let substring = joined
                .find("[binding] splitter = 1")
                .expect("the longer binding name is a hit");

            assert!(
                exact < substring,
                "the exact name is listed first:\n{joined}"
            );
        }

        #[test]
        fn search_history_hits_show_the_number_that_recalls_them() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set alpha to 1", "say \"alpha\""]);

            let answer = repl
                .search_answer("alpha")
                .expect("the word is in two history lines");
            let joined = answer.join("\n");

            assert!(
                joined.contains("1  set alpha to 1"),
                "the first history line carries its 1-based number: {joined}"
            );
            assert!(
                joined.contains("2  say \"alpha\""),
                "the second history line carries its own number: {joined}"
            );
        }

        /// A keyword that matches nothing names every source as empty. A blank
        /// page would leave the reader unable to tell "no match" from "the
        /// command broke".
        #[test]
        fn edge_search_with_no_matches_names_each_empty_source() {
            let mut repl = Repl::new();
            // The line being run is in the history before the command sees it.
            // It is the search, not a result, and must not make `zzzz` match.
            repl.history.push(".search zzzz".to_string());

            let answer = repl
                .search_answer("zzzz")
                .expect("no matches is an answer, not a failure");
            let joined = answer.join("\n");

            assert_eq!(answer[0], "No matches for 'zzzz'.");
            for source in ["builtin", "help", "binding", "history"] {
                assert!(
                    joined.contains(&format!("[{}] (no matches)", source)),
                    "{} is named as empty: {joined}",
                    source
                );
            }
        }

        /// One character is refused with the minimum stated, so a single letter
        /// never dumps the registry and the history.
        #[test]
        fn edge_search_refuses_a_one_character_keyword_and_bare_search() {
            let repl = Repl::new();

            let refusal = repl
                .search_answer("x")
                .expect_err("a one-character keyword is too short to search");
            assert!(
                refusal.contains("at least 2") && refusal.contains("'x' is too short"),
                "the refusal states the minimum and the word: {refusal}"
            );

            assert_eq!(
                ReplCommand::parse(".search"),
                ReplCommand::MissingArgument {
                    command: "search",
                    usage: "<keyword>"
                },
                "a bare .search says what it needs instead of dumping every source"
            );
            assert!(
                repl.search_answer("   ").is_err(),
                "whitespace is no keyword either"
            );
        }

        /// Regex-significant characters are text, not a pattern: `.*` finds the
        /// line that literally contains it and not every line, and `[1` is a
        /// search rather than an invalid pattern.
        #[test]
        fn edge_search_treats_regex_characters_literally() {
            let mut repl = Repl::new();
            feed(
                &mut repl,
                &[
                    "set star to \"a.*b\"",
                    "set plain to \"aZZb\"",
                    "set bracket to \"[1, 2]\"",
                ],
            );

            let star = repl
                .search_answer(".*")
                .expect("a dot and a star are two characters")
                .join("\n");
            assert!(
                star.contains("set star to \"a.*b\""),
                "the literal .* is found: {star}"
            );
            assert!(
                !star.contains("set plain to \"aZZb\""),
                "and it is not a pattern that matches everything: {star}"
            );

            let bracket = repl
                .search_answer("[1")
                .expect("an unmatched bracket is still a keyword")
                .join("\n");
            assert!(
                bracket.contains("set bracket to \"[1, 2]\""),
                "a bracket is matched literally rather than parsed: {bracket}"
            );
        }

        /// Searching reads; it does not run, bind, reorder or overwrite.
        #[test]
        fn edge_search_leaves_the_session_exactly_as_it_was() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set counter to 7", "say \"counter\""]);

            let bindings = repl.session_bindings();
            let history: Vec<String> = (0..repl.history.len())
                .filter_map(|index| repl.history.get(index).cloned())
                .collect();
            let output = repl.last_output.clone();

            let _ = repl
                .search_answer("counter")
                .expect("the word is in the session");

            assert_eq!(
                repl.session_bindings(),
                bindings,
                "searching bound nothing and rebound nothing"
            );
            assert_eq!(
                (0..repl.history.len())
                    .filter_map(|index| repl.history.get(index).cloned())
                    .collect::<Vec<String>>(),
                history,
                "searching did not reorder or rewrite the history"
            );
            assert_eq!(
                repl.last_output, output,
                "searching ran nothing, so the last output is untouched"
            );
        }

        #[test]
        fn edge_search_is_case_insensitive_and_carries_unicode() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set greeting to \"héllo 😀\""]);

            let answer = repl
                .search_answer("HÉLLO")
                .expect("case does not change whether a name matches")
                .join("\n");

            assert!(
                answer.contains("[binding] greeting = héllo 😀"),
                "the unicode binding is found and printed unchanged: {answer}"
            );
        }
    }

    /// The three ways a value can be printed.
    ///
    /// Before this phase every value the REPL printed went through one shape:
    /// the single-line `Display` at `src/repl/mod.rs:402`. A two-hundred-element
    /// list, a nested record and a list of records all came out as one
    /// unreadable line, and there was no way to ask for JSON or for columns.
    ///
    /// These drive the session the way a user does: through the command
    /// dispatcher, so a command that parses and is never dispatched fails here.
    mod printing {
        use super::{feed, Repl};
        use crate::repl::commands::ReplCommand;
        use crate::value::Value;

        /// `text` as a Redblue text literal, so the language's own `json.parse`
        /// can read it back.
        ///
        /// The five escapes a Redblue text literal carries, and nothing else —
        /// a document the language cannot spell is a document the REPL must not
        /// print.
        fn as_text_literal(text: &str) -> String {
            let mut out = String::from("\"");
            for c in text.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    other => out.push(other),
                }
            }
            out.push('"');
            out
        }

        /// The three commands answer about a value the session never bound: the
        /// argument is an expression, not a name.
        #[test]
        fn the_three_printing_commands_answer_about_an_expression() {
            let mut repl = Repl::new();

            let shown = repl
                .pretty_answer("{ a: 1, b: [2, 3] }")
                .expect("a record is showable");
            assert_eq!(
                shown, "{\n  \"a\": 1,\n  \"b\": [\n    2,\n    3\n  ]\n}",
                "one level of indentation per level of nesting"
            );

            let written = repl
                .json_answer("{ a: 1, b: [2, 3] }")
                .expect("a record is writable");
            assert_eq!(
                written, "{\"a\": 1, \"b\": [2, 3]}",
                "the document the language's own json.stringify writes"
            );

            let tabled = repl
                .table_answer("[{ name: \"ada\", age: 36 }, { name: \"bob\" }]")
                .expect("a list of records is a table");
            assert_eq!(
                tabled, "name  age\nada   36\nbob\n",
                "a header row naming the keys, and one row per record"
            );
        }

        /// What `.pretty` shows reads back as the value it came from.
        ///
        /// The round trip is through the language's own `json.parse`, not
        /// through a second implementation of the same idea: a document the
        /// language cannot read is not a document the REPL should print, and
        /// only the language's reader can say so.
        #[test]
        fn pretty_output_reads_back_as_the_value_it_came_from() {
            let mut repl = Repl::new();
            feed(
                &mut repl,
                &[
                    "set original to { name: \"ada\", tags: [\"x\", \"y\"], meta: { ok: yes, n: 1 } }",
                ],
            );

            let shown = repl
                .pretty_answer("original")
                .expect("a bound record is showable");
            let literal = as_text_literal(&shown);
            let line = format!("set read_back to json.parse({})", literal);
            feed(&mut repl, &[line.as_str()]);

            assert_eq!(
                repl.lookup("read_back").cloned(),
                repl.lookup("original").cloned(),
                "the document the REPL printed reads back as the value it came from:\n{}",
                shown
            );
        }

        /// A printing command is a question about a value, and a program is not
        /// a question: it is refused by name, and the session is left exactly as
        /// the question found it.
        #[test]
        fn edge_a_printing_command_refuses_a_program_and_the_session_never_knows_it_happened() {
            let mut repl = Repl::new();

            for (command, refusal) in [
                (
                    ".pretty",
                    repl.pretty_answer("set sneaky to 1")
                        .expect_err("a program is not a value"),
                ),
                (
                    ".json",
                    repl.json_answer("say \"printed, not said\"")
                        .expect_err("a program is not a value"),
                ),
                (
                    ".table",
                    repl.table_answer("import files")
                        .expect_err("a program is not a value"),
                ),
            ] {
                assert!(
                    refusal.starts_with("Error:"),
                    "{} is reported as the error it is: {}",
                    command,
                    refusal
                );
                assert!(
                    refusal.contains(command),
                    "{} names the command that refused it: {}",
                    command,
                    refusal
                );
            }

            assert!(
                repl.lookup("sneaky").is_none(),
                "no name was bound by a command that refused to run"
            );
        }

        /// Printing a value does not change the session. The question runs on a
        /// fork, so a function that assigns writes nothing the session can see
        /// — the half of the rule the static gates cannot reach.
        #[test]
        fn edge_a_printing_command_does_not_change_the_session() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = Repl::new();
                feed(
                    &mut repl,
                    &[
                        "set counter to 1",
                        "to bump()\n    set counter to counter + 1\n    return counter\nend",
                    ],
                );

                let shown = repl.pretty_answer("bump()").expect("a call is showable");

                assert_eq!(shown, "2", "the value the call answered");
                assert_eq!(
                    repl.lookup("counter").cloned(),
                    Some(Value::Number(1.0)),
                    "and the session's own counter is the one it had before the question"
                );
            }
            crate::value::collect_cycles();
        }

        /// Every new command is in `:help`, and offered by the completer: a
        /// command that works and is neither documented nor completable is a
        /// command nobody types.
        #[test]
        fn edge_help_names_the_three_printing_commands() {
            let help = ReplCommand::help_lines().join("\n");

            for command in ["pretty", "json", "table"] {
                assert!(
                    help.contains(&format!(":{}", command)),
                    ":help names :{}: {}",
                    command,
                    help
                );
            }

            let repl = Repl::new();
            for command in ["pretty", "json", "table"] {
                let completions = repl.complete(&format!(":{}", command));
                assert!(
                    completions.contains(&format!(":{}", command)),
                    ":{} is completed: {:?}",
                    command,
                    completions
                );
            }
        }

        /// The three commands are dispatched as commands.
        ///
        /// A command that parses and is never dispatched is a command nobody
        /// can use, and the parse test above cannot see it: the dispatcher is
        /// a second place the three names are written down. So the line is
        /// handed to the dispatcher itself here, and the one thing that tells
        /// a command from source is checked — a line run as source binds `_`,
        /// and a line run as a command binds nothing.
        #[test]
        fn the_three_printing_commands_are_dispatched_and_not_run_as_source() {
            for command in [".pretty 1 + 1", ".json 1 + 1", ".table [{ a: 1 }]"] {
                let mut repl = Repl::new();

                assert!(
                    repl.handle_command(command),
                    "{} is a command, and the dispatcher consumes it",
                    command
                );
                assert!(
                    repl.lookup("_").is_none(),
                    "{} is not run as source: a source line would have bound _",
                    command
                );
            }
        }

        /// An expression that does not parse is refused as the failure it is.
        ///
        /// The three commands ask about a value, and a line that is not an
        /// expression holds no value to ask about: the refusal says so rather
        /// than printing nothing at all.
        #[test]
        fn edge_a_printing_command_of_a_line_that_does_not_parse_is_refused() {
            let mut repl = Repl::new();

            for (command, refusal) in [
                (
                    ".pretty",
                    repl.pretty_answer("1 +")
                        .expect_err("a line that does not parse is refused"),
                ),
                (
                    ".json",
                    repl.json_answer("[1, 2")
                        .expect_err("a line that does not parse is refused"),
                ),
                (
                    ".table",
                    repl.table_answer("{ a: }")
                        .expect_err("a line that does not parse is refused"),
                ),
            ] {
                assert!(
                    refusal.starts_with("Error:"),
                    "{} refuses a line that does not parse, and says so: {}",
                    command,
                    refusal
                );
            }
        }

        /// A table of exactly one record is a table: a header row naming the
        /// keys, and one row under it.
        #[test]
        fn edge_a_table_of_one_record_names_its_keys_once() {
            let mut repl = Repl::new();

            let shown = repl
                .table_answer("[{ name: \"ada\", age: 36 }]")
                .expect("one record is a table");
            let lines: Vec<&str> = shown.trim_end_matches('\n').split('\n').collect();

            assert_eq!(
                lines,
                vec!["name  age", "ada   36"],
                "a header row and one row, and the key is named once"
            );
        }
    }

    /// Engine switching from the session: which VM runs the next line, and
    /// what crosses the boundary with it.
    mod engines {
        use super::{feed, scratch_path, Repl};
        use crate::repl::Engine;

        /// What the most recent exchange said, which is where a run's output is
        /// observable after the session has recorded it.
        fn said(repl: &Repl) -> Vec<String> {
            repl.transcript
                .exchanges()
                .last()
                .map(|exchange| exchange.output.clone())
                .unwrap_or_default()
        }

        #[test]
        fn vm_switches_engine_and_the_next_program_runs_there() {
            let mut repl = Repl::new();
            assert_eq!(
                repl.engine(),
                Engine::Walker,
                "the default stays the tree-walker"
            );
            assert!(repl.handle_command(".vm bytecode"));

            feed(&mut repl, &["set x to 9"]);
            repl.execute_line("say x + 1");
            assert_eq!(
                said(&repl),
                vec!["10".to_string()],
                "the bytecode VM read the binding the tree-walker made"
            );
            assert_eq!(
                repl.last_engine(),
                Engine::Bytecode,
                "the engine marker proves the run reached the bytecode VM"
            );

            repl.execute_line("say 1 + 2");
            assert_eq!(
                said(&repl),
                vec!["3".to_string()],
                "arithmetic is answered by the switched engine"
            );
        }

        #[test]
        fn bindings_survive_both_directions_of_a_switch() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 9", ".vm bytecode"]);

            repl.execute_line("say x");
            assert_eq!(said(&repl), vec!["9".to_string()]);

            repl.execute_line("set x to 11");
            assert!(repl.handle_command(".vm walker"));
            repl.execute_line("say x");
            assert_eq!(
                said(&repl),
                vec!["11".to_string()],
                "the value the bytecode VM wrote is what the tree-walker reads"
            );

            assert!(repl.handle_command(".vm bytecode"));
            repl.execute_line("say x");
            assert_eq!(
                said(&repl),
                vec!["11".to_string()],
                "and it is still there on the way back"
            );
        }

        /// A bare `.vm` is a question, not an incomplete command: it answers
        /// which engine is in use and leaves both the engine and the prompt
        /// where they were.
        #[test]
        fn edge_a_bare_vm_asks_without_switching() {
            let mut repl = Repl::new();

            assert!(repl.handle_command(".vm"));
            assert_eq!(
                repl.engine(),
                Engine::Walker,
                "asking does not leave the default engine"
            );
            assert_eq!(
                repl.prompt_for_next_line(),
                ">>> ",
                "and asking does not make the prompt name it"
            );

            assert!(repl.handle_command(".vm bytecode"));
            assert!(repl.handle_command(".vm"));
            assert_eq!(
                repl.engine(),
                Engine::Bytecode,
                "the query form reports the current engine without changing it"
            );
        }

        /// An alias is session context, not a binding the next line can infer:
        /// the fresh bytecode VM has to be handed the module import that made
        /// it, or `M.circle_area(..)` is a module the second line cannot name.
        #[test]
        fn edge_an_import_alias_survives_a_second_bytecode_line() {
            let _serial = crate::value::cycle_test_lock();
            let mut repl = Repl::new();
            feed(&mut repl, &[".vm bytecode", "import MathUtils as M"]);

            repl.execute_line("say M.circle_area(2) > 12");

            assert_eq!(
                said(&repl),
                vec!["yes".to_string()],
                "the alias and the module it names crossed to the second line"
            );
        }

        /// The language context crosses back with the bindings. A module the
        /// bytecode side imported is still imported after a switch, including
        /// the program it was read from, which is what its members are listed
        /// from.
        #[test]
        fn edge_a_bytecode_import_joins_the_walker_context_on_a_switch() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = Repl::new();
                feed(
                    &mut repl,
                    &[".vm bytecode", "import MathUtils as M", ".vm walker"],
                );

                let imports = repl.vm.imported_modules();
                assert!(
                    imports.contains(&("M".to_string(), "MathUtils".to_string())),
                    "the alias still names its module after the switch: {imports:?}"
                );
                let members = repl.vm.module_member_values("MathUtils");
                assert!(
                members.iter().any(|(name, _)| name == "circle_area"),
                "and the module's members are read from the program it was loaded from:                  {members:?}"
            );
                assert!(
                    !repl
                        .session_bindings()
                        .iter()
                        .any(|(name, _)| name.contains("MathUtils_")),
                    "the qualified spelling is context, not a session binding"
                );
            }
            crate::value::collect_cycles();
        }

        /// Objects are context too. A declaration made on the bytecode side is
        /// still a declared type after switching back, rather than a record
        /// with no methods.
        #[test]
        fn edge_a_bytecode_object_joins_the_walker_context_on_a_switch() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = Repl::new();
                feed(
                    &mut repl,
                    &[
                        ".vm bytecode",
                        "object Counter",
                        "    has count default 0",
                        "    to bump()",
                        "        set this.count to this.count + 1",
                        "    end",
                        "end",
                        ".vm walker",
                    ],
                );

                let (fields, methods) = repl
                    .vm
                    .object_type_members("Counter")
                    .expect("the object declaration crossed the switch");

                assert_eq!(fields, vec!["count".to_string()]);
                assert_eq!(methods, vec!["bump".to_string()]);
            }
            crate::value::collect_cycles();
        }

        /// A Walker session with aliases writes an engine record because a state
        /// section names the engine it saved. That record is not evidence the
        /// session ever used `.vm`, so restoring it must not turn the default
        /// prompt into one that names an engine.
        #[test]
        fn edge_restoring_a_walker_session_with_aliases_keeps_the_default_prompt() {
            let path = scratch_path("walker-alias-prompt", "session");
            let mut saved = Repl::new();
            feed(&mut saved, &[".alias showvars :vars", "set x to 7"]);
            assert!(saved.handle_command(&format!(":save {}", path.display())));

            let mut restored = Repl::new();
            assert!(restored.handle_command(".vm bytecode"));
            assert!(restored.handle_command(&format!(":restore {}", path.display())));

            assert_eq!(restored.engine(), Engine::Walker);
            assert_eq!(
                restored.prompt_for_next_line(),
                ">>> ",
                "a restored Walker session keeps the documented default prompt"
            );

            let _ = std::fs::remove_file(&path);
        }

        #[test]
        fn edge_vm_refuses_a_third_engine_name_and_names_the_two() {
            let mut repl = Repl::new();
            assert!(repl.handle_command(".vm bytecode"));

            let refusal = repl
                .set_engine(Some("interpreter"))
                .expect_err("a third engine name is not an engine");

            assert!(
                refusal.contains("walker") && refusal.contains("bytecode"),
                "the refusal lists both valid engines: {refusal}"
            );
            assert!(
                refusal.contains("interpreter"),
                "and names the word it refused: {refusal}"
            );
            assert_eq!(
                repl.engine(),
                Engine::Bytecode,
                "a refused switch leaves the session on the engine it had"
            );
        }

        #[test]
        fn edge_engine_specific_failure_names_the_engine_and_exact_column() {
            let _serial = crate::value::cycle_test_lock();
            {
                // The two engines run the same failing program and each names
                // itself beside the same failure at the same exact source column.
                // The program is run once on each engine so the test cannot pass on
                // one engine twice.
                let program = "to f(n)\n    give back sqrt(\"x\")\nend\nsay f(1)";
                let mut repl = Repl::new();

                assert!(repl.handle_command(".vm bytecode"));
                repl.execute_line(program);
                assert_eq!(repl.last_engine(), Engine::Bytecode);
                let bytecode = repl
                    .transcript
                    .exchanges()
                    .last()
                    .expect("the failed run was recorded")
                    .output
                    .join("\n");
                assert!(
                    bytecode.contains("Error [bytecode VM]:"),
                    "the bytecode engine is named beside its failure: {bytecode}"
                );
                assert!(
                    bytecode.contains("2:5"),
                    "and the failure names the failing statement's column: {bytecode}"
                );

                assert!(repl.handle_command(".vm walker"));
                repl.execute_line(program);
                assert_eq!(repl.last_engine(), Engine::Walker);
                let walker = repl
                    .transcript
                    .exchanges()
                    .last()
                    .expect("the second failed run was recorded")
                    .output
                    .join("\n");
                assert!(
                    walker.contains("Error [tree-walking interpreter]:"),
                    "the tree-walker is named beside its failure: {walker}"
                );
                assert!(
                    walker.contains("2:5"),
                    "and it places the failure at the same exact column: {walker}"
                );
                assert_ne!(
                    bytecode, walker,
                    "each engine names itself in its diagnostic"
                );
            }
            crate::value::collect_cycles();
        }

        #[test]
        fn edge_vm_switch_inside_a_multiline_block_applies_at_execution() {
            let mut repl = Repl::new();
            feed(
                &mut repl,
                &["repeat 2 times", ".vm bytecode", "    say \"mid\"", "end"],
            );

            assert_eq!(
                said(&repl),
                vec!["mid".to_string(), "mid".to_string()],
                "the block was preserved across the command and ran whole"
            );
            assert_eq!(
                repl.last_engine(),
                Engine::Bytecode,
                "the engine chosen mid-block is the one that executed it"
            );
        }

        #[test]
        fn edge_vm_choice_survives_save_and_restore() {
            let path = scratch_path("engine", "session");
            let mut saved = Repl::new();
            feed(&mut saved, &[".vm bytecode", "set x to 9"]);
            assert!(saved.handle_command(&format!(":save {}", path.display())));

            let mut restored = Repl::new();
            assert!(restored.handle_command(&format!(":restore {}", path.display())));
            assert_eq!(
                restored.engine(),
                Engine::Bytecode,
                "the engine choice is session state and comes back with the session"
            );
            restored.execute_line("say x");
            assert_eq!(said(&restored), vec!["9".to_string()]);
            assert_eq!(restored.last_engine(), Engine::Bytecode);
        }

        #[test]
        fn edge_a_saved_walker_session_returns_a_bytecode_session_to_the_walker() {
            let path = scratch_path("walker-session", "session");
            let mut saved = Repl::new();
            feed(&mut saved, &["set x to 7"]);
            assert!(saved.handle_command(&format!(":save {}", path.display())));

            let mut restored = Repl::new();
            assert!(restored.handle_command(".vm bytecode"));
            assert_eq!(restored.engine(), Engine::Bytecode);
            assert!(restored.handle_command(&format!(":restore {}", path.display())));

            assert_eq!(
                restored.engine(),
                Engine::Walker,
                "a session saved on the default engine comes back to it, even when \
                 the file has no engine record"
            );
            restored.execute_line("say x");
            assert_eq!(said(&restored), vec!["7".to_string()]);
            assert_eq!(
                restored.last_engine(),
                Engine::Walker,
                "the replayed line actually ran on the restored engine"
            );

            let _ = std::fs::remove_file(&path);
        }

        #[test]
        fn edge_a_walker_state_section_names_the_engine_it_saved() {
            let path = scratch_path("walker-alias-session", "session");
            let mut saved = Repl::new();
            feed(&mut saved, &[".alias showvars :vars", "set x to 7"]);
            assert!(saved.handle_command(&format!(":save {}", path.display())));

            let document =
                std::fs::read_to_string(&path).expect("the saved session should be readable");
            assert!(
                document.lines().any(|line| line == "engine walker"),
                "a state section names the default engine too:\n{document}"
            );

            let mut restored = Repl::new();
            assert!(restored.handle_command(".vm bytecode"));
            assert!(restored.handle_command(&format!(":restore {}", path.display())));

            assert_eq!(
                restored.engine(),
                Engine::Walker,
                "the aliases and the engine come back together"
            );
            assert_eq!(
                restored.aliases.get("showvars").map(String::as_str),
                Some(":vars"),
                "and the alias that made the section necessary is restored"
            );

            let _ = std::fs::remove_file(&path);
        }

        #[test]
        fn edge_vm_rapid_double_switch_is_idempotent() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 9", "x + 1"]);
            let bindings = repl.session_bindings();
            let last_result = repl.lookup("_").cloned();
            let history = repl.history.len();
            let transcript = repl.transcript.clone();

            assert!(repl.handle_command(".vm bytecode"));
            assert_eq!(repl.engine(), Engine::Bytecode);
            assert!(repl.handle_command(".vm bytecode"));

            assert_eq!(
                repl.engine(),
                Engine::Bytecode,
                "the second switch is the same switch"
            );
            assert_eq!(
                repl.session_bindings(),
                bindings,
                "no binding was re-seeded"
            );
            assert_eq!(
                repl.lookup("_").cloned(),
                last_result,
                "the last result is untouched"
            );
            assert_eq!(repl.history.len(), history, "history is engine-independent");
            assert_eq!(repl.transcript, transcript, "the transcript is untouched");
        }
    }

    /// The session surface: the greeting, the prompt, and `!!`.
    ///
    /// These drive [`Repl::session_loop`] over a [`ScriptedSource`] that records the
    /// prompt it is asked at, which is the only place a prompt is observable — the
    /// reader is what a user sees.
    mod surface {
        use super::super::{DEFAULT_PROMPT, MAX_PROMPT_BYTES, REPEAT};
        use super::{Repl, ScriptedSource, SessionEnd};
        use crate::repl::banner;
        use crate::repl::editor::Line;
        use crate::repl::style::Style;
        use crate::value::Value;
        use std::cell::RefCell;
        use std::rc::Rc;

        /// Runs `lines` through the session and returns every prompt it asked at,
        /// including the one it asked at before the session ended.
        ///
        /// The lines go in as a pipe delivers them — with the newline the reader
        /// stopped at still attached — because that is the shape every
        /// integration test drives the real binary with, and it is the only shape
        /// that can tell a session which strips a line terminator from one that
        /// has never been asked to. A scripted source that fed bare lines passed
        /// while a piped `:prompt` grew a newline into every prompt after it.
        fn prompts_for(repl: &mut Repl, lines: &[&str]) -> Vec<String> {
            let mut source = ScriptedSource::new(
                lines
                    .iter()
                    .map(|line| Ok(Line::Text(format!("{line}\n"))))
                    .collect(),
            );
            let names = Rc::new(RefCell::new(repl.session_names()));
            repl.session_loop(&mut source, &names);
            source.prompts().to_vec()
        }

        /// The greeting a session prints under the wordmark, with colour forced off.
        fn plain_greeting() -> String {
            banner::print_greeting(&mut Vec::new(), &Style::forced(false))
                .ok()
                .map(|_| ())
                .unwrap_or_default();
            banner::greeting_text(&Style::forced(false))
        }

        #[test]
        fn the_greeting_names_the_crate_version_the_engine_and_what_the_keys_do() {
            let greeting = plain_greeting();

            assert!(
                greeting.contains(&format!("Redblue v{}", env!("CARGO_PKG_VERSION"))),
                "the greeting names the version the crate is, got:\n{greeting}"
            );
            assert!(
                !greeting.contains("v0.1.0"),
                "and the stale version it used to say is gone, got:\n{greeting}"
            );
            // The CLI's `--version`, `version` and `help` all print this same
            // heading. Checking it here means the one guard that used to cover
            // only the greeting now covers every surface that names the crate
            // version, not just the REPL.
            assert_eq!(
                crate::version_heading(),
                format!("Redblue v{}", env!("CARGO_PKG_VERSION")),
                "every CLI version surface reads the crate version"
            );
            assert!(
                greeting.contains(banner::ENGINE),
                "the greeting names the engine in use, got:\n{greeting}"
            );
            assert!(
                greeting.contains("TAB") && greeting.contains("Up arrow"),
                "a first-time user is told what the keys do without reading the docs, \
             got:\n{greeting}"
            );
        }

        /// The greeting with colour off has to be the text and nothing else: an
        /// escape sequence in a banner is visible to every user as garbage, and a
        /// blank line where a sentence should be is the same kind of failure.
        #[test]
        fn edge_the_greeting_with_colour_off_is_plain_aligned_and_complete() {
            let plain = plain_greeting();
            let coloured = banner::greeting_text(&Style::forced(true));

            assert!(
                !plain.contains('\u{1b}'),
                "no escape sequence survives with colour off, got:\n{plain:?}"
            );
            // Three lines and a blank one: the greeting is a block, and the blank
            // line is what separates it from the first prompt rather than a fourth
            // sentence of it.
            let lines: Vec<&str> = plain.lines().collect();
            assert_eq!(
                lines.len(),
                4,
                "the greeting is three lines and the blank that follows them, got {lines:?}"
            );
            assert_eq!(
                lines[3], "",
                "and the fourth line is the blank separator, got {lines:?}"
            );
            for line in &lines[..3] {
                assert!(!line.trim().is_empty(), "no blank line in {lines:?}");
                assert!(
                    !line.starts_with(' '),
                    "no line is indented, so the block reads as a block: {lines:?}"
                );
            }
            // Every escape the coloured form adds is a whole paint: it opens and it
            // resets. A half-open one leaves the rest of the terminal coloured.
            assert_eq!(
                coloured.matches("\u{1b}[0m").count(),
                coloured.matches('\u{1b}').count() / 2,
                "every escape in the coloured greeting is closed, got:\n{coloured:?}"
            );
            assert!(
                plain.len() < coloured.len(),
                "colour is the difference between the two renderings, and only that"
            );
        }

        /// A block is read one line at a time, and each continuation says which line
        /// of the block it is.
        ///
        /// The number is the line about to be typed, so a three-line block asks for
        /// lines 2 and 3 and never for a 4th — and the prompt after the closing `end`
        /// is the primary one again, which is what says the block closed.
        #[test]
        fn a_block_is_read_at_a_prompt_numbered_by_the_line_of_the_block() {
            let mut repl = Repl::new();
            let prompts = prompts_for(
                &mut repl,
                &["repeat 1 times", "    say \"body\"", "end", ":quit"],
            );

            assert_eq!(
                prompts,
                vec![">>> ", "... 2 ", "... 3 ", ">>> "],
                "each line of the block is asked for by its own number"
            );
        }

        /// A block's continuation prompt is the roadmap's three-dot form, and
        /// nesting does not restart the count: the number is the line of the
        /// block that is about to be typed, however many blocks are open.
        #[test]
        fn edge_nested_blocks_are_numbered_from_the_continuation_prompt() {
            let mut repl = Repl::new();
            let prompts = prompts_for(
                &mut repl,
                &[
                    "repeat 1 times",
                    "    if 1 is greater than 0 then",
                    "        say \"NESTED\"",
                    "    end",
                    "end",
                    ":quit",
                ],
            );

            assert_eq!(
                prompts,
                vec![">>> ", "... 2 ", "... 3 ", "... 4 ", "... 5 ", ">>> ",],
                "the continuation prompt numbers every line of the nested block, and \
                 the closing line returns to the primary prompt"
            );
        }

        /// An empty line typed inside a block is not a line of that block: it is
        /// skipped, so it neither takes a number of its own nor makes the block
        /// skip one. The prompt after it still asks for line 2.
        #[test]
        fn edge_an_empty_continuation_line_does_not_consume_a_number() {
            let mut repl = Repl::new();
            let prompts = prompts_for(&mut repl, &["repeat 1 times", "", "end", ":quit"]);

            assert_eq!(
                prompts,
                vec![">>> ", "... 2 ", "... 2 ", ">>> "],
                "the blank line is skipped, so line 2 of the block is still the \
                 line about to be typed"
            );
        }

        /// A text literal the lexer cannot close is not an open block: asking for
        /// an `end` would hang the session on a line the user has to retype. It
        /// is a parse failure, reported at the primary prompt, and the next line
        /// is read there too.
        #[test]
        fn edge_an_unclosed_string_is_a_parse_error_not_a_continuation() {
            let mut repl = Repl::new();
            let prompts = prompts_for(
                &mut repl,
                &["say \"unterminated", "say \"closed\"", ":quit"],
            );

            assert!(
                super::super::parse_only("say \"unterminated").is_err(),
                "an unterminated text literal is a parse failure"
            );
            assert_eq!(
                prompts,
                vec![">>> ", ">>> ", ">>> "],
                "the failed line does not open continuation mode, so the next line is \
                 read at the primary prompt"
            );
        }

        /// The prompt is the user's, not merely coloured: `:prompt` replaces the
        /// text the next line is read at, and every placeholder it documents is
        /// filled in.
        #[test]
        fn a_prompt_format_becomes_the_prompt_the_next_line_is_read_at() {
            let mut repl = Repl::new();
            repl.history.push("set x to 1".to_string());

            assert!(
                repl.handle_command(":prompt rb{version}/{history}/{engine} "),
                ":prompt is a command"
            );
            assert_eq!(
                prompts_for(&mut repl, &[""])[0],
                format!("rb{}/{}/{} ", env!("CARGO_PKG_VERSION"), 1, banner::ENGINE),
                "the format is what the next prompt is, with its placeholders filled"
            );

            let custom = repl.prompt_answer();
            assert!(
                repl.handle_command(":prompt"),
                ":prompt with no argument is the command too, not a missing argument"
            );
            assert_eq!(
                repl.prompt_answer(),
                custom,
                "and with no argument it asks rather than changing the prompt"
            );

            assert!(
                repl.handle_command(":prompt none"),
                "`:prompt none` is the command that puts the default back"
            );
            assert_eq!(
                prompts_for(&mut repl, &[""])[0],
                ">>> ",
                "and it does put the default back"
            );
        }

        /// `:prompt none` restores the default in both places it lives: the
        /// stored format and the prompt the next line is read at. A regression
        /// that only reset one of them would leave the session disagreeing with
        /// what a bare `:prompt` answers.
        #[test]
        fn edge_prompt_none_restores_the_default_format_and_the_rendered_prompt() {
            let mut repl = Repl::new();
            repl.set_prompt_format(Some("rb{version} "))
                .expect("a custom prompt is settable");

            assert!(
                repl.handle_command(":prompt none"),
                "`:prompt none` is the command that restores the default"
            );
            assert_eq!(
                repl.prompt_format, DEFAULT_PROMPT,
                "the stored format is the default again"
            );
            assert_eq!(
                repl.prompt_answer(),
                DEFAULT_PROMPT,
                "and a bare :prompt would answer with the default"
            );
            assert_eq!(
                prompts_for(&mut repl, &[""])[0],
                DEFAULT_PROMPT,
                "and the next line is read at the default prompt"
            );
        }

        /// A bare `:prompt` answers with the prompt the next line is actually
        /// read at, not merely the configured primary prompt: the numbered
        /// continuation while a block is open, and the sub-REPL's prompt while
        /// one is.
        #[test]
        fn edge_a_bare_prompt_answers_at_the_prompt_the_next_line_is_read_at() {
            let mut repl = Repl::new();
            repl.in_multiline = true;
            repl.multiline_buffer = vec!["repeat 2 times".to_string()];

            assert_eq!(
                repl.prompt_answer(),
                "... 2 ",
                "a block's next line is read at the numbered continuation prompt"
            );
            assert_eq!(
                repl.prompt_answer(),
                repl.prompt_for_next_line(),
                "and the answer is the prompt the reader will show"
            );

            let mut debugged = Repl::new();
            debugged.enter_debug("");

            assert_eq!(
                debugged.prompt_answer(),
                "debug> ",
                "a sub-REPL's next line is read at the sub-REPL's prompt"
            );
            assert_eq!(
                debugged.prompt_answer(),
                debugged.prompt_for_next_line(),
                "and the answer follows the sub-REPL rather than the parent"
            );
        }

        /// Only the exact word `none` restores the default. The trailing space
        /// a prompt normally carries makes `none ` literal display text, so a
        /// prompt cannot be made unsettable by the sentinel.
        #[test]
        fn edge_a_prompt_of_none_with_a_trailing_space_is_kept_verbatim() {
            let mut repl = Repl::new();

            assert!(repl.handle_command(":prompt none "));
            assert_eq!(
                repl.prompt_format, "none ",
                "`none ` is a prompt, not the restore sentinel"
            );
            assert_eq!(
                prompts_for(&mut repl, &[""])[0],
                "none ",
                "and the next line is read at the literal prompt"
            );
        }

        /// A switch names the engine in the next prompt, so the answer to
        /// "which engine am I talking to?" does not need `:help`.
        #[test]
        fn a_vm_switch_is_named_by_the_next_prompt() {
            let mut repl = Repl::new();
            let prompts = prompts_for(&mut repl, &[".vm bytecode", ".vm walker", ":quit"]);

            assert!(
                prompts[1].contains("bytecode VM"),
                "the prompt after the switch names the bytecode engine: {:?}",
                prompts[1]
            );
            assert!(
                prompts[1].starts_with("bytecode VM "),
                "and names it before the prompt text rather than hiding it: {:?}",
                prompts[1]
            );
            assert!(
                prompts[2].contains("tree-walking interpreter"),
                "the prompt after switching back names the tree-walker: {:?}",
                prompts[2]
            );
        }

        /// A format string naming a placeholder that does not exist is refused by
        /// name, and the prompt the session had is kept: a prompt is printed before
        /// every line, so one full of `{nope}` would be read a thousand times a day.
        #[test]
        fn edge_an_unknown_placeholder_is_refused_by_name_and_the_prompt_is_kept() {
            let mut repl = Repl::new();

            let refused = repl.set_prompt_format(Some("rb{nope} "));
            assert!(
                refused.is_err(),
                "a placeholder the prompt does not know is refused, got {refused:?}"
            );
            let message = refused.unwrap_err();
            assert!(
                message.contains("{nope}"),
                "the refusal names the placeholder that was refused, got: {message}"
            );
            assert_eq!(
                prompts_for(&mut repl, &[""])[0],
                ">>> ",
                "and the prompt the session had is still the prompt"
            );

            let unclosed = repl.set_prompt_format(Some("rb{version"));
            assert!(
                unclosed.is_err(),
                "a brace that is never closed is refused too, got {unclosed:?}"
            );
            assert!(
                unclosed.unwrap_err().contains('{'),
                "and the report shows the brace it could not read past"
            );

            // The other end of the same rule: a `}` that closes nothing. The
            // placeholders are a closed set, so a brace is either one of them or
            // a mistake — and `:prompt foo}` used to be accepted and rendered
            // literally, contradicting the claim the refusal above is made for.
            let stray = repl.set_prompt_format(Some("rb>} "));
            assert!(
                stray.is_err(),
                "a brace that closes nothing is refused the same way, got {stray:?}"
            );
            assert!(
                stray.unwrap_err().contains('}'),
                "and the report shows the brace it could not match"
            );
            assert!(
                repl.set_prompt_format(Some("rb{version} ok}")).is_err(),
                "including one behind a placeholder that did open, rather than only \
                 at the start of a format"
            );
            assert!(
                repl.set_prompt_format(Some("rb} {version} ")).is_err(),
                "and one *before* a placeholder, which is the same mistake in the \
                 other order"
            );

            assert!(
                repl.set_prompt_format(None).is_ok(),
                "and `:prompt` with no argument still restores the default"
            );
        }

        /// A format string is held for the rest of the session and rendered before
        /// every line the session reads, so there has to be a size at which it is
        /// refused — the same reason the block buffer has one.
        ///
        /// Both sides of the boundary are asserted, because a limit that refuses
        /// too little is not a limit and one that refuses too much is a bug: the
        /// default prompt is four bytes and `>>> ` is the smallest thing a session
        /// ever prints, so nothing anyone would type is near a kilobyte.
        #[test]
        fn edge_an_oversize_prompt_format_is_refused_and_the_prompt_is_kept() {
            let mut repl = Repl::new();
            let at_limit = "x".repeat(MAX_PROMPT_BYTES);
            let set = repl.set_prompt_format(Some(&at_limit));
            assert!(
                set.is_ok(),
                "a format of exactly {} bytes is allowed, got {:?}",
                MAX_PROMPT_BYTES,
                set.err()
            );

            let over = "x".repeat(MAX_PROMPT_BYTES + 1);
            let refused = repl.set_prompt_format(Some(&over));
            assert!(
                refused.is_err(),
                "one byte more is not, and a prompt is rendered once per line for \
                 the rest of the session"
            );
            let message = refused.unwrap_err();
            assert!(
                message.contains(&MAX_PROMPT_BYTES.to_string()),
                "the refusal names the limit, got: {message}"
            );
            assert!(
                message.len() < 200,
                "and quotes the size rather than the format, so refusing an \
                 oversize prompt is not itself a flood, got: {message}"
            );

            assert_eq!(
                prompts_for(&mut repl, &[""])[0],
                at_limit,
                "the prompt the session had is still the prompt"
            );
        }

        /// `!!` hands the history entry back to the parser as a command, so the
        /// entry has to be the line that was typed — including the whitespace at
        /// the end of it, for the one command whose argument is display text.
        ///
        /// A prompt ends in a space; that space is the gap between the prompt and
        /// what gets typed. Recorded trimmed, `:prompt rb> ` came back from `!!` as
        /// `:prompt rb>` and the prompt silently lost its gap, which is exactly
        /// the kind of change a repeat must not make. Every other line is still
        /// recorded trimmed, so a stray space at the end of a program does not
        /// reach the history file.
        #[test]
        fn edge_a_repeated_prompt_keeps_the_space_that_is_part_of_it() {
            let mut repl = Repl::new();
            let prompts = prompts_for(&mut repl, &[":prompt rb> ", "!!", ":quit"]);

            assert_eq!(
                prompts,
                vec![">>> ", "rb> ", "rb> "],
                "the repeat put the prompt back as it was typed, space and all"
            );
            assert_eq!(
                repl.history.get(0).map(String::as_str),
                Some(":prompt rb> "),
                "and the entry it repeated is the line as typed, not the same \
                 line trimmed — which is what a second `!!` would hand back"
            );

            let mut repl = Repl::new();
            prompts_for(&mut repl, &["set x to 1   ", ":quit"]);
            assert_eq!(
                repl.history.get(0).map(String::as_str),
                Some("set x to 1"),
                "a line that is not a display-text command is still recorded \
                 trimmed, so the history file does not collect stray spaces"
            );
        }

        /// A line ends where the reader stopped; the newline it stopped at is not
        /// part of it.
        ///
        /// A pipe delivers `:prompt rb> \n`, and the space at the end of that is
        /// part of the prompt while the newline after it is not. Kept on, the
        /// stored format ends in a newline and every prompt printed from it
        /// breaks the line before the user has typed anything — and the history
        /// entry, which is the same string, is two lines in a file that is one
        /// entry per line. Piped here through `prompts_for`, which feeds the
        /// shape a pipe actually delivers.
        #[test]
        fn edge_a_piped_prompt_command_leaves_no_newline_in_the_prompt_or_the_history() {
            let mut repl = Repl::new();
            let prompts = prompts_for(&mut repl, &[":prompt rb> ", "say \"piped\"", ":quit"]);

            assert_eq!(
                prompts,
                vec![">>> ", "rb> ", "rb> "],
                "the prompt is `rb> ` and nothing else, so what is typed lands \
                 after the space the user gave it"
            );
            for prompt in &prompts {
                assert!(
                    !prompt.contains(['\n', '\r']),
                    "no prompt carries the newline the line arrived with, got {prompt:?}"
                );
            }
            assert_eq!(
                repl.history.get(0).map(String::as_str),
                Some(":prompt rb> "),
                "and the entry is one line, so writing the history out is one line \
                 per entry rather than a blank line for every prompt that was set"
            );
            assert!(
                repl.history
                    .get(0)
                    .is_some_and(|entry| !entry.ends_with(['\n', '\r'])),
                "…and it is a line without a terminator of its own"
            );
        }

        /// `!!` is the last line typed, run again — including a line that failed,
        /// because a line that failed is very often the one being worked on.
        #[test]
        fn edge_repeat_reruns_a_line_that_failed_rather_than_skipping_it() {
            let mut repl = Repl::new();

            let refusal = repl.repeat();
            assert!(
                refusal.is_err(),
                "a session with nothing typed has nothing to repeat, got {refusal:?}"
            );
            assert!(
                refusal.unwrap_err().contains(REPEAT),
                "and the refusal names the line that asked for it"
            );

            // A session that stops right after the repeat: its history is the failed
            // line and the `!!`, so what `!!` reached is readable afterwards.
            let mut stopped = Repl::new();
            let mut source = ScriptedSource::new(vec![
                Ok(Line::Text("1 / 0".to_string())),
                Ok(Line::Text("!!".to_string())),
            ]);
            let names = Rc::new(RefCell::new(stopped.session_names()));
            stopped.session_loop(&mut source, &names);
            assert_eq!(
                stopped.repeat_target(),
                Some("1 / 0"),
                "the failed line is what `!!` reaches, not the `!!` itself and not \
             nothing"
            );
            assert_eq!(
                stopped.history.search("1 / 0"),
                Some("1 / 0".to_string()),
                "and the repeat did not push a second copy of the line it repeated"
            );

            // And the session carries on afterwards: a repeat that swallowed the
            // rest of the session would leave the lines after it unrun.
            let mut source = ScriptedSource::new(vec![
                Ok(Line::Text("1 / 0".to_string())),
                Ok(Line::Text("!!".to_string())),
                Ok(Line::Text("set after_repeat to 40 + 1".to_string())),
                Ok(Line::Text(":quit".to_string())),
            ]);
            let names = Rc::new(RefCell::new(repl.session_names()));
            let end = repl.session_loop(&mut source, &names);

            assert_eq!(end, SessionEnd::Quit, "the session survived the repeat");
            assert!(
                repl.complete("after_repeat")
                    .contains(&"after_repeat".to_string()),
                "the line typed after the repeat is the one that ran next, so the \
             repeat did not swallow the session"
            );
        }

        /// `!!` twice reaches the same line both times: the repeats in between are
        /// not what it finds, or the second one would repeat the first.
        #[test]
        fn edge_a_second_repeat_reaches_the_same_line_as_the_first() {
            let mut repl = Repl::new();
            repl.history.push("set x to 1".to_string());
            repl.history.push("!!".to_string());
            repl.history.push("!!".to_string());

            assert_eq!(
                repl.repeat_target(),
                Some("set x to 1"),
                "two `!!` in the history are not a line to repeat"
            );
        }

        /// `:reset` clears the bindings and leaves the history — a session that has
        /// been reset is a session at a prompt, and the record of what was typed is
        /// not part of what a reset forgets.
        #[test]
        fn edge_repeat_still_works_after_a_reset() {
            let mut repl = Repl::new();
            repl.history.push("set x to 1".to_string());
            repl.reset_session();

            assert_eq!(
                repl.repeat_target(),
                Some("set x to 1"),
                "the history outlives a reset, so `!!` still has something to repeat"
            );
        }

        /// An empty prompt is still a prompt: it reads the next line, and that
        /// line is still a program the session evaluates.
        #[test]
        fn edge_an_empty_prompt_still_reads_and_evaluates_a_program() {
            let mut repl = Repl::new();
            repl.set_prompt_format(Some(""))
                .expect("an empty prompt is a prompt, not a format error");

            let prompts = prompts_for(&mut repl, &["set answer to 41 + 1", "say answer", ":quit"]);

            assert_eq!(prompts[0], "", "the prompt is empty rather than defaulted");
            assert_eq!(
                repl.lookup("answer").cloned(),
                Some(Value::Number(42.0)),
                "the line after the empty prompt was read and evaluated"
            );
        }

        /// A prompt is display text, not source: CJK, RTL, emoji and a combining
        /// mark are printed byte-for-byte, and the line after them is still a
        /// program the session evaluates.
        #[test]
        fn edge_a_unicode_prompt_is_kept_whole_and_still_reads_a_program() {
            let mut repl = Repl::new();
            let unicode = "你好 🙂 مرحبا e\u{0301} ";
            assert!(
                repl.handle_command(&format!(":prompt {unicode}")),
                "the unicode prompt is set through :prompt, not a private setter"
            );

            let prompts = prompts_for(&mut repl, &["set unicode_answer to 6 * 7", ":quit"]);

            assert_eq!(
                prompts[0], unicode,
                "the prompt is printed exactly as set, including combining marks"
            );
            assert_eq!(
                repl.lookup("unicode_answer").cloned(),
                Some(Value::Number(42.0)),
                "the line after the unicode prompt was read and evaluated"
            );
        }

        /// The prompt limit is a byte limit: a unicode prompt whose characters
        /// fit but whose UTF-8 bytes do not is refused, and the old prompt stays.
        #[test]
        fn edge_an_oversize_unicode_prompt_is_refused_by_bytes_not_characters() {
            let mut repl = Repl::new();
            assert!(
                repl.handle_command(":prompt rb> "),
                "the starting prompt is set through :prompt"
            );

            let over = "é".repeat(MAX_PROMPT_BYTES / 2 + 1);
            assert!(
                over.chars().count() < MAX_PROMPT_BYTES,
                "the test prompt fits by character count and only exceeds by bytes"
            );
            assert!(
                repl.handle_command(&format!(":prompt {over}")),
                "an oversize :prompt is still handled rather than panicking"
            );
            assert_eq!(
                repl.prompt_format, "rb> ",
                "a prompt over the byte limit is refused even when its characters fit"
            );
            let refused = super::super::check_prompt_format(&over);
            assert!(
                refused.is_err(),
                "the bytes, not the characters, are what the limit refuses"
            );
            assert!(
                refused.unwrap_err().contains(&MAX_PROMPT_BYTES.to_string()),
                "and the refusal names the byte limit"
            );
            assert_eq!(
                prompts_for(&mut repl, &[""])[0],
                "rb> ",
                "the prompt the session had is still the prompt"
            );
        }

        /// A prompt is display text: one that spells a command is printed, not
        /// parsed, so the line after it still runs as a program.
        #[test]
        fn edge_a_prompt_that_looks_like_a_command_is_not_executed() {
            let mut repl = Repl::new();
            assert!(
                repl.handle_command(":prompt :quit "),
                "a command-looking prompt is set through :prompt"
            );

            let prompts = prompts_for(&mut repl, &["set still_here to 9", ":quit"]);

            assert_eq!(
                prompts[0], ":quit ",
                "the command-looking prompt is printed as typed"
            );
            assert_eq!(
                repl.lookup("still_here").cloned(),
                Some(Value::Number(9.0)),
                "and it did not end the session before the next line was evaluated"
            );
        }

        /// A prompt made only of spaces is accepted and kept: the spaces are
        /// display text, not a request for the default.
        #[test]
        fn edge_a_prompt_of_only_spaces_is_still_a_prompt() {
            let mut repl = Repl::new();
            repl.set_prompt_format(Some("    "))
                .expect("whitespace is display text, not an empty argument");

            let prompts = prompts_for(&mut repl, &["set spaced to 2", "spaced + 1", ":quit"]);

            assert_eq!(prompts[0], "    ", "the prompt is the spaces that were set");
            assert_eq!(
                repl.lookup("spaced").cloned(),
                Some(Value::Number(2.0)),
                "and the program after it still parsed and ran"
            );
        }

        /// `:prompt ""` is the command spelling of an empty prompt. Without the
        /// quotes the argument is only separator whitespace, so the command reads
        /// it as the question "what is my prompt?" rather than an empty prompt.
        #[test]
        fn edge_a_quoted_empty_prompt_is_set_through_the_command_and_still_evaluates() {
            let mut repl = Repl::new();
            assert!(
                repl.handle_command(":prompt \"\""),
                "the quoted empty prompt is a command, not a usage error"
            );
            assert_eq!(
                repl.prompt_format, "",
                "the quotes delimit an empty prompt rather than becoming its text"
            );

            let prompts = prompts_for(&mut repl, &["set quoted_answer to 40 + 2", ":quit"]);

            assert_eq!(prompts[0], "", "the prompt is empty rather than defaulted");
            assert_eq!(
                repl.lookup("quoted_answer").cloned(),
                Some(Value::Number(42.0)),
                "and the line after an empty prompt is still evaluated as a program"
            );
        }

        /// `:prompt "    "` is a prompt made only of spaces, which the command
        /// cannot spell unquoted: the separator would eat every space and leave
        /// no argument at all.
        #[test]
        fn edge_a_quoted_whitespace_prompt_is_set_through_the_command() {
            let mut repl = Repl::new();
            assert!(
                repl.handle_command(":prompt \"    \""),
                "the quoted whitespace prompt is a command, not the default"
            );
            assert_eq!(
                repl.prompt_format, "    ",
                "the quotes delimit the spaces rather than being part of them"
            );

            let prompts = prompts_for(&mut repl, &["set spaced_again to 2", ":quit"]);

            assert_eq!(prompts[0], "    ", "the prompt is exactly the spaces set");
            assert_eq!(
                repl.lookup("spaced_again").cloned(),
                Some(Value::Number(2.0)),
                "and the program after it still parsed and ran"
            );
        }

        /// Quoting is the escape for the two prompts the argument cannot spell,
        /// not a new quoting rule for prompts in general: quoted display text
        /// that is not whitespace keeps its quote characters.
        #[test]
        fn edge_a_quoted_prompt_with_text_keeps_its_quotes() {
            let mut repl = Repl::new();
            assert!(repl.handle_command(":prompt \"rb> \""));
            assert_eq!(
                repl.prompt_format, "\"rb> \"",
                "the quotes around display text are part of the prompt"
            );
            assert_eq!(
                prompts_for(&mut repl, &[""])[0],
                "\"rb> \"",
                "and the next line is read at that literal prompt"
            );
        }

        /// A quoted whitespace prompt still goes through the same byte limit: the
        /// escape sets a prompt, it does not bypass the check that a prompt is
        /// small enough to print before every line.
        #[test]
        fn edge_a_quoted_oversize_prompt_is_refused_and_the_old_prompt_kept() {
            let mut repl = Repl::new();
            let over = " ".repeat(MAX_PROMPT_BYTES + 1);
            let refused = super::super::check_prompt_format(&over);
            assert!(
                refused.is_err(),
                "a quoted prompt over the byte limit is refused, got {refused:?}"
            );
            assert!(
                refused.unwrap_err().contains(&MAX_PROMPT_BYTES.to_string()),
                "and the refusal names the byte limit"
            );

            assert!(repl.handle_command(&format!(":prompt \"{over}\"")));
            assert_eq!(
                repl.prompt_format, DEFAULT_PROMPT,
                "the prompt the session had is still the prompt"
            );
            assert_eq!(
                prompts_for(&mut repl, &[""])[0],
                DEFAULT_PROMPT,
                "and the next line is still read at the old prompt"
            );
        }

        /// A prompt wider than the terminal is held whole rather than truncated:
        /// it is display text, and cutting it would silently change what the user
        /// set. The session still evaluates the line after it.
        #[test]
        fn edge_a_prompt_wider_than_the_terminal_is_kept_whole() {
            let mut repl = Repl::new();
            let long = "x".repeat(300);
            repl.set_prompt_format(Some(&long))
                .expect("300 bytes is well inside the prompt limit");

            let prompts = prompts_for(&mut repl, &["set wide to 5", "wide + 1", ":quit"]);

            assert_eq!(prompts[0].len(), 300, "the whole prompt is printed");
            assert_eq!(prompts[0], long, "and none of it was truncated");
            assert_eq!(
                repl.lookup("wide").cloned(),
                Some(Value::Number(5.0)),
                "the line after a wide prompt is still read as a program"
            );
        }

        /// REPL-significant text in the prompt is display text only: it does not
        /// become a continuation marker or take over the numbered block prompt.
        #[test]
        fn edge_repl_significant_text_in_a_prompt_does_not_break_continuation() {
            let mut repl = Repl::new();
            repl.set_prompt_format(Some(">>> >>> "))
                .expect("a prompt is display text, even when it repeats the default");

            let prompts = prompts_for(
                &mut repl,
                &["repeat 1 times", "    say \"body\"", "end", ":quit"],
            );

            assert_eq!(prompts[0], ">>> >>> ", "the user's prompt is used as typed");
            assert_eq!(
                prompts[1], "... 2 ",
                "and line 2 of the block still has the numbered continuation prompt"
            );
            assert_eq!(
                prompts[2], "... 3 ",
                "and line 3 is numbered from the block, not from the prompt text"
            );
            assert_eq!(
                prompts[3], ">>> >>> ",
                "the closing `end` returns to the user's prompt"
            );
        }

        /// A prompt format the language cannot render is refused, and the prompt
        /// the session had is kept rather than replaced by the bad one.
        #[test]
        fn edge_a_prompt_with_an_unknown_placeholder_is_refused() {
            let mut repl = Repl::new();
            let before = repl.prompt_answer();

            let refused = repl.set_prompt_format(Some("rb{nope} "));
            assert!(
                refused.is_err(),
                "an unknown placeholder is refused rather than printed forever"
            );
            assert!(
                refused.unwrap_err().contains("{nope}"),
                "and the refusal names the placeholder"
            );
            assert_eq!(
                repl.prompt_answer(),
                before,
                "the prompt the session had is still the prompt"
            );
        }
    }

    /// `.time` and `.bench` — the session measuring itself.
    ///
    /// Before this there was no way to ask inside the REPL. The numbers are wall
    /// time and are nondeterministic by nature, so every assertion here is about
    /// the *shape* of the report: which figures it carries, that they are finite
    /// and positive, that the mean is the total over the runs, and that the
    /// samples are ordered. No test asserts how long anything took.
    mod measure {
        use super::{feed, Repl};
        use crate::repl::commands::ReplCommand;
        use crate::repl::timing_preference;
        use crate::value::Value;

        /// The number and unit a labelled line carries, read back out of the text.
        ///
        /// Parsed rather than matched, because a report a test can only check for
        /// the presence of a word in is a report whose numbers could be anything.
        fn reading(lines: &[String], label: &str) -> (f64, String) {
            let line = lines
                .iter()
                .find(|line| line.trim_start().starts_with(label))
                .unwrap_or_else(|| panic!("{} should be reported: {:?}", label, lines));
            let rest = line.trim_start()[label.len()..].trim();
            let (number, unit) = rest
                .split_once(char::is_whitespace)
                .unwrap_or_else(|| panic!("{:?} should carry a number and a unit", rest));
            (
                number
                    .parse()
                    .unwrap_or_else(|_| panic!("{:?} should be a number", number)),
                unit.trim().to_string(),
            )
        }

        fn assert_finite_positive(value: f64, what: &str) {
            assert!(value.is_finite(), "{} must be finite: {}", what, value);
            assert!(value > 0.0, "{} must be positive: {}", what, value);
        }

        /// `.time 1 + 1` answers with a wall-time total and a per-run mean, in one
        /// unit, over the ten runs it makes when it is not told otherwise.
        #[test]
        fn time_reports_a_wall_time_total_and_a_mean_over_ten_runs() {
            let mut repl = Repl::new();

            let lines = repl
                .time_answer("1 + 1")
                .expect("1 + 1 is something :time can run");
            let joined = lines.join("\n");

            assert!(
                joined.contains("wall time"),
                "the numbers are wall time and say so: {:?}",
                lines
            );
            assert!(
                joined.contains("10 run"),
                "and how many runs the figure covers: {:?}",
                lines
            );

            let (total, total_unit) = reading(&lines, "total:");
            let (mean, mean_unit) = reading(&lines, "mean:");
            assert_eq!(
                total_unit, mean_unit,
                "one unit for the whole report, so the two figures can be compared: {:?}",
                lines
            );
            assert!(
                matches!(total_unit.as_str(), "ns" | "µs" | "ms" | "s"),
                "a labelled unit: {:?}",
                lines
            );
            assert_finite_positive(total, "the total");
            assert_finite_positive(mean, "the mean");
            assert!(
                total >= mean,
                "ten runs take no less than one of them: {} against {}",
                total,
                mean
            );
            // The mean is the total over the runs, to within the three decimals
            // both are printed to.
            assert!(
                (total - mean * 10.0).abs() <= 0.02,
                "the mean is the total over the runs: total {} against mean {} x 10",
                total,
                mean
            );
        }

        /// `.bench` answers with the distribution over its hundred runs, and the
        /// distribution is ordered.
        #[test]
        fn bench_reports_min_median_max_and_mean_over_a_hundred_runs() {
            let mut repl = Repl::new();

            let lines = repl
                .bench_answer("say 1")
                .expect("`say 1` is something :bench can run");
            let joined = lines.join("\n");
            assert!(
                joined.contains("wall time"),
                "the numbers are wall time and say so: {:?}",
                lines
            );
            assert!(
                joined.contains("100 run"),
                "a hundred runs is what :bench measures: {:?}",
                lines
            );

            let (min, min_unit) = reading(&lines, "min:");
            let (median, median_unit) = reading(&lines, "median:");
            let (max, max_unit) = reading(&lines, "max:");
            let (mean, mean_unit) = reading(&lines, "mean:");

            assert_eq!(min_unit, median_unit, "one unit for the whole report");
            assert_eq!(min_unit, max_unit, "one unit for the whole report");
            assert_eq!(min_unit, mean_unit, "one unit for the whole report");

            for (value, what) in [
                (min, "min"),
                (median, "median"),
                (max, "max"),
                (mean, "mean"),
            ] {
                assert_finite_positive(value, what);
            }
            assert!(
                min <= median && median <= max,
                "the samples are ordered: min {} median {} max {}",
                min,
                median,
                max
            );
            assert!(
                mean >= min && mean <= max,
                "a mean is one of the samples' middle: mean {} against {}..{}",
                mean,
                min,
                max
            );
        }

        /// The timed code runs *in the session*: it reads the bindings the session
        /// already holds, and what it binds is still there afterwards. A throwaway
        /// interpreter could answer `.time x + 1` for a session that never held
        /// `x`, and would throw the counts away.
        #[test]
        fn timed_code_runs_in_the_session_it_was_typed_in() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 3"]);

            let lines = repl
                .time_answer("x + 1 4 times")
                .expect("x is bound, so the timed expression resolves");
            assert!(
                lines.join("\n").contains("4 run"),
                "the run count the user gave is the run count made: {:?}",
                lines
            );

            feed(&mut repl, &["set hits to 0"]);
            repl.time_answer("set hits to hits + 1 5 times")
                .expect("a statement is something :time can run");

            assert_eq!(
                repl.lookup("hits").cloned(),
                Some(Value::Number(5.0)),
                "five runs of an incrementing statement leave five, so the runs \
                 happened in this session's own VM"
            );
        }

        /// A failing expression is reported once, and the loop stops: the run
        /// counter proves the failure was not repeated.
        #[test]
        fn edge_a_failing_expression_reports_its_error_once_and_runs_once() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = Repl::new();
                feed(
                    &mut repl,
                    &[
                        "set hits to 0",
                        "to bump()\n    set hits to hits + 1\n    give back 1 / 0\nend",
                    ],
                );

                let error = repl
                    .time_answer("bump() 10 times")
                    .expect_err("dividing by zero is not something :time can time");

                assert!(
                    error.contains("Error"),
                    "the underlying error, not a silent success: {}",
                    error
                );
                assert_eq!(
                    repl.lookup("hits").cloned(),
                    Some(Value::Number(1.0)),
                    "the failing run happened once and the loop stopped, rather than \
                 timing the same failure ten times"
                );

                // And the command reaches the session rather than being handed to the
                // parser as source: `.time bump()` is not Redblue, so a `.time` the
                // table never heard of would have run nothing at all and left the
                // counter where it was.
                let mut dispatched = Repl::new();
                feed(
                    &mut dispatched,
                    &[
                        "set hits to 0",
                        "to bump()\n    set hits to hits + 1\n    give back 1 / 0\nend",
                    ],
                );
                assert!(
                    dispatched.handle_command(".time bump() 10 times"),
                    "`.time` is dispatched as a command"
                );
                assert_eq!(
                    dispatched.lookup("hits").cloned(),
                    Some(Value::Number(1.0)),
                    "the dispatched command ran the failing expression once, as well"
                );
            }
            crate::value::collect_cycles();
        }

        /// Both commands insist on an expression, and the report says which one
        /// was missing rather than timing nothing. Both sigils reach them.
        #[test]
        fn edge_time_with_no_argument_is_refused_before_anything_runs() {
            for (input, command, usage) in [
                (":time", "time", "<expression> [n times]"),
                (".time", "time", "<expression> [n times]"),
                (":bench", "bench", "<expression> [n times]"),
                (".bench  ", "bench", "<expression> [n times]"),
            ] {
                assert_eq!(
                    ReplCommand::parse(input),
                    ReplCommand::MissingArgument { command, usage },
                    "{:?} is a command that was given no expression",
                    input
                );
            }

            // And given one, each carries it whole — the run count included.
            assert_eq!(
                ReplCommand::argument_text(&ReplCommand::parse(".time x + 1 4 times")),
                Some("x + 1 4 times"),
                "the whole argument is the measurement, run count and all"
            );
            assert_eq!(
                ReplCommand::argument_text(&ReplCommand::parse(".bench say 1")),
                Some("say 1"),
                "a statement is a thing to measure, not just an expression"
            );
        }

        /// A run count that is not a number is refused by name, and a count of
        /// zero or fewer is refused rather than divided by.
        #[test]
        fn edge_a_run_count_that_is_not_a_positive_number_is_refused_by_name() {
            let mut repl = Repl::new();

            let not_a_number = repl
                .bench_answer("1 + 1 many times")
                .expect_err("'many' is not a count");
            assert!(
                not_a_number.contains("bench") && not_a_number.contains("many"),
                "the refusal names the command and the count it could not read: {}",
                not_a_number
            );

            for count in ["0", "-4"] {
                let refused = repl
                    .time_answer(&format!("1 + 1 {} times", count))
                    .expect_err("no runs is no measurement");
                assert!(
                    refused.contains(count.trim_start_matches('-')) && refused.contains("time"),
                    "{} runs is refused by name rather than divided by: {}",
                    count,
                    refused
                );
            }

            let beyond = repl
                .bench_answer("1 + 1 100000000 times")
                .expect_err("a count past the cap is a hang, not a measurement");
            assert!(
                beyond.contains("bench"),
                "the cap is reported against the command that was asked for: {}",
                beyond
            );
        }

        /// An expression that cannot be run at all is the pipeline's own error,
        /// reported rather than panicked on — and a unicode expression is measured
        /// like any other.
        #[test]
        fn edge_a_broken_expression_is_the_language_error_and_unicode_measures_fine() {
            let mut repl = Repl::new();

            let broken = repl
                .time_answer("1 +")
                .expect_err("an unfinished expression does not run");
            assert!(
                broken.contains("Error"),
                "the parser's own error: {}",
                broken
            );
            assert!(
                repl.time_answer("\"héllo \" + \"🙂\"").is_ok(),
                "a unicode expression is timed like any other"
            );
        }

        /// `.timing on` puts a duration beside every evaluated line, and
        /// `.timing off` stops it. The figure itself is wall time, so only its
        /// shape and placement are asserted.
        #[test]
        fn timing_annotates_results_only_while_it_is_on() {
            let mut repl = Repl::new();
            feed(&mut repl, &[".timing on", "1 + 1"]);

            let exchange = repl
                .transcript
                .exchanges()
                .last()
                .expect("the expression was run");
            let timing = exchange
                .output
                .last()
                .expect("a result and its timing were recorded");
            assert!(
                timing.starts_with("= 2 [")
                    && (timing.ends_with("ns]")
                        || timing.ends_with("µs]")
                        || timing.ends_with("ms]")
                        || timing.ends_with("s]")),
                "the timing is appended inline to the result line in ns, µs, ms, or s: {:?}",
                exchange.output
            );
            assert!(
                !exchange
                    .output
                    .iter()
                    .any(|line| line.starts_with('[') && line != timing),
                "the timing is not a second, separate line: {:?}",
                exchange.output
            );

            feed(&mut repl, &[".timing off", "2 + 2"]);
            let exchange = repl
                .transcript
                .exchanges()
                .last()
                .expect("the second expression was run");
            assert!(
                exchange.output.iter().all(|line| !line.starts_with('[')),
                "with timing off no annotation is recorded: {:?}",
                exchange.output
            );
        }

        /// A line that produced no value has no `= value` line for its figure to
        /// join, so the figure stands on its own. Both halves are asserted: the
        /// timing is recorded, and no `= Nothing` echo is invented to carry it.
        #[test]
        fn timing_stands_alone_for_a_line_that_produces_no_value() {
            let mut repl = Repl::new();
            feed(&mut repl, &[".timing on", "say \"hi\""]);

            let exchange = repl
                .transcript
                .exchanges()
                .last()
                .expect("the line was run");
            let annotations: Vec<&String> = exchange
                .output
                .iter()
                .filter(|line| line.starts_with('['))
                .collect();
            assert_eq!(
                annotations.len(),
                1,
                "the no-value line carries exactly one timing line: {:?}",
                exchange.output
            );
            let timing = annotations[0];
            assert!(
                timing.ends_with("ns]")
                    || timing.ends_with("µs]")
                    || timing.ends_with("ms]")
                    || timing.ends_with("s]"),
                "the standalone timing is a complete figure: {:?}",
                exchange.output
            );
            assert!(
                exchange.output.iter().any(|line| line == "hi"),
                "the program's own output is still recorded: {:?}",
                exchange.output
            );
            assert!(
                exchange.output.iter().all(|line| !line.starts_with("= ")),
                "a line that produced nothing has no `= value` echo: {:?}",
                exchange.output
            );
        }

        /// `.timing` takes `on` or `off` and refuses anything else by name.
        #[test]
        fn edge_timing_rejects_an_unknown_argument() {
            let refused = timing_preference(Some("sometimes"))
                .expect_err("'sometimes' is not a timing state");
            assert!(
                refused.contains("sometimes") && refused.contains("on") && refused.contains("off"),
                "the refusal names the word and both states: {}",
                refused
            );
            assert_eq!(
                timing_preference(None),
                Ok(None),
                "a bare `.timing` asks for the current state rather than a change"
            );
            assert_eq!(
                timing_preference(Some("")),
                Ok(None),
                "an empty argument is still the bare question, not a state"
            );
            assert_eq!(
                timing_preference(Some("   ")),
                Ok(None),
                "whitespace is trimmed to the same bare question"
            );
            assert_eq!(timing_preference(Some("ON")), Ok(Some(true)));
            assert_eq!(timing_preference(Some("off")), Ok(Some(false)));
        }
    }

    /// `.mem` and `.profile` — the session weighing itself.
    ///
    /// Both are observations: the memory report borrows the bindings rather
    /// than cloning them, and the profile reads timings the block run already
    /// recorded. Nothing here executes code to answer a question about weight.
    mod weight {
        use super::{feed, Repl};
        use crate::value::Value;

        /// The figure after `label`, as a number in the report's own unit.
        fn figure(line: &str) -> f64 {
            line.split_once(':')
                .map(|(_, rest)| rest.trim())
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|number| number.parse().ok())
                .unwrap_or_else(|| panic!("{:?} should carry a figure", line))
        }

        /// A 10 KiB text is the largest binding, named with a human size whose
        /// raw byte count is within 10% of what was put in.
        #[test]
        fn mem_reports_the_largest_binding_and_its_size() {
            let mut repl = Repl::new();
            let payload = "x".repeat(10 * 1024);
            feed(
                &mut repl,
                &[
                    "set small to \"hi\"",
                    &format!("set payload to \"{payload}\""),
                ],
            );

            let lines = repl.memory_answer();
            let joined = lines.join("\n");
            let payload_line = lines
                .iter()
                .find(|line| line.contains("payload"))
                .unwrap_or_else(|| panic!("the binding is named: {}", joined));

            assert!(
                payload_line.contains("10.0 KiB (10240 B)"),
                "the size is human-readable with raw bytes: {}",
                payload_line
            );
            let payload_index = lines
                .iter()
                .position(|line| line.contains("payload"))
                .unwrap();
            let small_index = lines
                .iter()
                .position(|line| line.contains("small"))
                .unwrap();
            assert!(
                payload_index < small_index,
                "the largest binding is listed first: {:?}",
                lines
            );
            assert!(
                joined.contains("bindings:")
                    && joined.contains("history:")
                    && joined.contains("heap:"),
                "every weight is labelled: {}",
                joined
            );
        }

        /// A fresh session answers with zeros, not blanks.
        #[test]
        fn edge_mem_on_a_fresh_session_names_every_zero() {
            let lines = Repl::new().memory_answer();
            let joined = lines.join("\n");

            assert!(joined.contains("bindings: 0"), "{}", joined);
            assert!(joined.contains("history: 0 entries"), "{}", joined);
            assert!(joined.contains("0 B (0 B)"), "{}", joined);
            assert!(joined.contains("largest bindings: (none)"), "{}", joined);
        }

        /// Asking twice observes twice: the binding count and `_` are the same
        /// before the first report and after the second.
        #[test]
        fn edge_mem_twice_leaves_bindings_and_last_result_alone() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 1", "40 + 2"]);

            let bindings_before = repl.binding_sizes().len();
            let last_result = repl.lookup("_").cloned();
            assert_eq!(
                last_result,
                Some(Value::Number(42.0)),
                "the fixture has a last result to preserve"
            );

            feed(&mut repl, &[".mem", ".mem"]);

            assert_eq!(
                repl.binding_sizes().len(),
                bindings_before,
                "measuring added no binding"
            );
            assert_eq!(
                repl.lookup("_").cloned(),
                last_result,
                "and did not replace the last result"
            );
        }

        /// A five-megabyte binding is reported by its logical size; the report
        /// never copies the text to measure it.
        #[test]
        fn edge_mem_reports_a_five_megabyte_text_without_copying_it() {
            let mut repl = Repl::new();
            let bytes = 5 * 1024 * 1024;
            repl.variables
                .insert("huge".to_string(), Value::Text("y".repeat(bytes)));

            let lines = repl.memory_answer();
            let joined = lines.join("\n");

            assert!(joined.contains("huge"), "{}", joined);
            assert!(
                joined.contains("5.0 MiB (5242880 B)"),
                "the largest binding's logical size is reported: {}",
                joined
            );
            assert_eq!(
                repl.variables.get("huge").map(|value| match value.kind() {
                    crate::value::ValueKind::Text(text) => text.len(),
                    _ => 0,
                }),
                Some(bytes),
                "the binding is still exactly as long as it was"
            );
        }

        /// No block has run, so `.profile` names the absence and where to see
        /// it for oneself rather than printing an empty report.
        #[test]
        fn edge_profile_with_no_previous_block_names_the_history() {
            let message = Repl::new()
                .profile_answer()
                .expect_err("a fresh session has no block to profile");

            assert!(
                message.contains(":history"),
                "the absence is named against :history: {}",
                message
            );
        }

        /// A three-line block attributes one figure per line, slowest first,
        /// and the parts sum to the reported total.
        #[test]
        fn profile_times_each_line_slowest_first_and_sums_to_the_total() {
            let mut repl = Repl::new();
            feed(
                &mut repl,
                &[
                    "set x to 0",
                    "for each i from 1 to 20000",
                    "    set x to x + i",
                    "end",
                ],
            );

            let lines = repl
                .profile_answer()
                .expect("the block just ran, so it has a profile");
            assert!(
                lines[0].contains("3 line(s)"),
                "the report is about the three-line block: {:?}",
                lines
            );

            let total = figure(
                lines
                    .iter()
                    .find(|line| line.trim_start().starts_with("total:"))
                    .expect("a total is reported"),
            );
            let rows: Vec<&String> = lines
                .iter()
                .filter(|line| line.trim_start().starts_with("line "))
                .collect();
            assert_eq!(rows.len(), 3, "one row per source line: {:?}", lines);

            let sum: f64 = rows.iter().map(|line| figure(line)).sum();
            assert!(
                (sum - total).abs() <= total.abs() * 0.2 + 0.01,
                "the lines sum to the block total: {} vs {} in {:?}",
                sum,
                total,
                lines
            );
            let figures: Vec<f64> = rows.iter().map(|line| figure(line)).collect();
            assert!(
                figures.windows(2).all(|pair| pair[0] >= pair[1]),
                "the rows are slowest first: {:?}",
                rows
            );
        }

        /// A newline inside a text literal is still a line the lexer numbers,
        /// so the statement after it keeps its own source line in the report.
        #[test]
        fn profile_quotes_the_line_the_lexer_numbered() {
            let mut repl = Repl::new();
            feed(&mut repl, &["say \"first\nsecond\"\nset x to 1"]);

            let block = repl
                .last_profile
                .as_ref()
                .expect("the block just ran, so it has a profile");
            assert_eq!(
                block.lines,
                vec![
                    "say \"first".to_string(),
                    "second\"".to_string(),
                    "set x to 1".to_string(),
                ],
                "the source map follows the lexer through the literal"
            );

            let lines = repl
                .profile_answer()
                .expect("the block just ran, so it has a profile");
            assert!(
                lines.iter().any(|line| line.contains("set x to 1")),
                "the later statement is quoted on its own line: {:?}",
                lines
            );
        }

        /// `.profile` answers about the block that just ran, not about every
        /// block the session has run. A four-line block followed by a
        /// three-line one reports the second alone: its lines, its timings and
        /// nothing left over from the first.
        #[test]
        fn profile_reports_only_the_last_block_not_the_earlier_one() {
            let mut repl = Repl::new();
            feed(
                &mut repl,
                &[
                    "set left to 0",
                    "for each i from 1 to 3",
                    "    set left to left + i",
                    "end",
                ],
            );
            feed(
                &mut repl,
                &[
                    "set right to 7",
                    "if right is greater than 0 then",
                    "    set right to right - 1",
                    "end",
                ],
            );

            let block = repl
                .last_profile
                .as_ref()
                .expect("the second block just ran");
            assert_eq!(
                block.lines,
                vec![
                    "if right is greater than 0 then".to_string(),
                    "    set right to right - 1".to_string(),
                    "end".to_string(),
                ],
                "the profile keeps the last block's source, not the first's"
            );
            assert!(
                block
                    .timings
                    .iter()
                    .all(|(line, _)| (1..=block.lines.len()).contains(line)),
                "every timing belongs to a line of the last block: {:?}",
                block.timings
            );

            let lines = repl
                .profile_answer()
                .expect("the second block just ran, so it has a profile");
            let joined = lines.join("\n");
            assert!(
                lines[0].contains("3 line(s)"),
                "the report is about the last block: {:?}",
                lines
            );
            assert!(
                joined.contains("if right is greater than 0 then"),
                "the last block's source is quoted: {}",
                joined
            );
            assert!(
                !joined.contains("left"),
                "nothing from the earlier block survives: {}",
                joined
            );
        }
    }

    /// A failure a session reports points at the line the user typed.
    ///
    /// Every failure already carries a position and [`Error::render`] already
    /// draws it — label, location, the offending source line and a caret under
    /// the column. A session used to print only the first two of those through
    /// [`std::fmt::Display`], so the same program showed more at `rb run` than
    /// at the prompt, and the one place a reader can try a line and see what it
    /// does was the one place that refused to show them which part of it was
    /// wrong.
    ///
    /// The properties pinned here are the ones a REPL reader depends on: the
    /// line and caret are there, they are the language's own rendering rather
    /// than a second format, they are positioned by the buffer and not by the
    /// history, and a failure with no position renders as the message alone
    /// rather than reaching for a line that is not there.
    mod error_rendering {
        use super::Repl;
        use crate::error::{Error, Span};
        use crate::repl::introspect::SESSION_FILE;
        use crate::repl::style::{Paint, Style};
        use crate::repl::{is_caret_line, render_error};

        /// Strips every escape sequence, so a test asserts on the text and
        /// cannot fail because the palette changed.
        fn plain(rendered: &str) -> String {
            let mut out = String::new();
            let mut chars = rendered.chars();
            while let Some(c) = chars.next() {
                if c == '\u{1b}' {
                    for skip in chars.by_ref() {
                        if skip == 'm' {
                            break;
                        }
                    }
                } else {
                    out.push(c);
                }
            }
            out
        }

        /// The `line:column` a rendered failure is drawn at, with the file
        /// dropped.
        ///
        /// The file is the one half that must differ: a session's failure is in
        /// `<session>` and the same program run from disk is in its own path.
        /// The last two fields are what both have to agree on.
        fn position(rendered: &str) -> String {
            let line = rendered
                .lines()
                .find(|line| line.trim_start().starts_with("-->"))
                .unwrap_or_else(|| panic!("no location in:\n{}", rendered));
            let location = line.trim().trim_start_matches("-->").trim();
            let fields: Vec<&str> = location.split(':').collect();
            assert!(fields.len() >= 2, "no line:column in {}", line);
            fields[fields.len() - 2..].join(":")
        }

        /// The `N | text` line drawn for buffer line `n`.
        fn source_line(rendered: &str, n: usize) -> &str {
            rendered
                .lines()
                .find(|line| line.starts_with(&format!("{} | ", n)))
                .unwrap_or_else(|| {
                    panic!("line {} of the buffer is not drawn in:\n{}", n, rendered)
                })
        }

        /// The caret or underline line: the drawn line the painter calls a caret
        /// line. It asks [`is_caret_line`] rather than repeating it, so a test
        /// cannot pass on a reading of the drawing that production does not have.
        fn caret(rendered: &str) -> &str {
            rendered
                .lines()
                .find(|line| is_caret_line(line))
                .unwrap_or_else(|| panic!("no caret in:\n{}", rendered))
        }

        /// Runs `code` in a session and hands back the failure it was given,
        /// rather than the text it printed.
        fn failure_of(code: &str) -> Error {
            let mut repl = Repl::new();
            repl.run_code(code)
                .expect_err("the program under test is meant to fail")
        }

        /// What a session prints about `code`, with colour off and the escapes
        /// stripped, so what is asserted on is the text a reader sees.
        fn session_render(code: &str) -> String {
            plain(&render_error(
                &Style::forced(false),
                code,
                SESSION_FILE,
                &failure_of(code),
            ))
        }

        /// The property the finding is about: a failure is drawn with the line it
        /// happened on, and the caret is put where the failure says.
        ///
        /// `say nosuchvar` fails at column 5, under the name: the analyzer
        /// records where a name was written, so a diagnostic points at the thing
        /// that is wrong rather than at the statement that read it. `set x to 1 +`
        /// is the other shape — a parser failure that is not about a name — and
        /// it is here because a caret pinned to the first column would pass the
        /// first and fail the second.
        #[test]
        fn a_failure_a_line_produces_is_drawn_with_that_line_under_it() {
            let code = "say nosuchvar";
            let rendered = session_render(code);

            assert!(
                rendered.contains("--> <session>:1:5"),
                "the failure names the file, the line and the column it failed at:\n{}",
                rendered
            );
            assert_eq!(
                source_line(&rendered, 1),
                "1 | say nosuchvar",
                "the line the user typed is quoted back at them:\n{}",
                rendered
            );
            assert_eq!(
                caret(&rendered),
                "  |     ^^^^^^^^^",
                "the underline sits under the name, not under the `say` that \
                 read it:\n{}",
                rendered
            );
            assert!(
                rendered.starts_with("AnalyzerError: Unknown variable 'nosuchvar'"),
                "the message is unchanged — colour may wrap it, never rewrite it:\n{}",
                rendered
            );

            let unfinished = session_render("set x to 1 +");
            assert_eq!(
                position(&unfinished),
                "1:13",
                "a column past the first character is reported as itself:\n{}",
                unfinished
            );
            assert_eq!(
                caret(&unfinished),
                "  |             ^",
                "and the caret is drawn under that column, not under the start \
                 of the line:\n{}",
                unfinished
            );

            // A failure of another kind, drawn the same way: the label is the
            // failure's own, and the line is quoted whichever kind it was.
            let mismatch = session_render("say 1 + \"a\"");
            assert!(
                mismatch.starts_with("RuntimeError: Cannot add non-numbers"),
                "a runtime failure is labelled as one:\n{}",
                mismatch
            );
            assert_eq!(
                source_line(&mismatch, 1),
                "1 | say 1 + \"a\"",
                "and its line is quoted like any other:\n{}",
                mismatch
            );
        }

        /// A span covering more than one line is drawn the way the language
        /// draws it: every line it covers, then the `~~~` under where it opens.
        #[test]
        fn a_failure_covering_several_lines_is_drawn_across_them() {
            let code = "say \"unterminated\nstill going\n";
            let rendered = session_render(code);

            assert_eq!(
                source_line(&rendered, 1),
                "1 | say \"unterminated",
                "the line the string opened on is drawn whole:\n{}",
                rendered
            );
            assert_eq!(
                source_line(&rendered, 2),
                "2 | still going",
                "and so is the line it ran on to:\n{}",
                rendered
            );
            assert_eq!(
                caret(&rendered),
                "  |     ^~~~~~~~~~~~~~",
                "the underline covers the string, from the column it opened at:\n{}",
                rendered
            );
        }

        /// A session's failure is the rendering the file runner prints, byte for
        /// byte once colour is off, and it says the same place.
        ///
        /// Both halves are run for real — the session through the engine a REPL
        /// runs, the file through the same path `rb run` takes — so they cannot
        /// agree by agreeing with themselves.
        #[test]
        fn a_session_failure_says_the_same_place_run_does() {
            let code = "set total to 1\nsay total + nosuchvar\n";
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target/tmp/repl-error-render");
            std::fs::create_dir_all(&dir).expect("scratch directory should be creatable");
            let path = dir.join("diagnostic.rb");
            std::fs::write(&path, code).expect("the file should be writable");
            let path = path.to_str().expect("a path built here is valid UTF-8");

            let from_file = crate::run_file_with_diagnostic(path)
                .expect_err("the program under test is meant to fail");
            let walked = plain(&from_file);

            let failure = failure_of(code);
            let in_session = plain(&render_error(
                &Style::forced(false),
                code,
                SESSION_FILE,
                &failure,
            ));

            assert_eq!(
                position(&in_session),
                position(&walked),
                "a line and the same program in a file must fail at the same \
                 line and column\nsession:\n{}\nfile:\n{}",
                in_session,
                walked
            );
            assert_eq!(
                walked,
                render_error(&Style::forced(false), code, path, &failure),
                "the two must differ in the file they name and in nothing else:\n\
                 session:\n{}\nfile:\n{}",
                in_session,
                walked
            );
            assert_eq!(
                in_session.replace(SESSION_FILE, path).lines().count(),
                walked.lines().count(),
                "both draw the label, the location, the source line and the caret:\n\
                 session:\n{}\nfile:\n{}",
                in_session,
                walked
            );
            assert_eq!(
                caret(&walked),
                "  |             ^^^^^^^^^",
                "the source line and its underline are drawn, and the underline \
                 covers the name the failure names:\n{}",
                walked
            );
        }

        /// The other engine reports the same failure in the same place.
        ///
        /// A session runs one engine, so that the two agree is not something a
        /// REPL test can watch happen; it is pinned here by running the bytecode
        /// VM over the same text and diffing what the two render.
        #[test]
        fn the_bytecode_engine_reports_the_same_failure_in_the_same_place() {
            let code = "set xs to [1, 2]\nsay xs[9]\n";

            let walked = failure_of(code);
            let chunk = crate::compile_source(code).expect("the program compiles to bytecode");
            let compiled = crate::bytecode::vm::BytecodeVm::new()
                .run(&chunk)
                .expect_err("index 9 is out of bounds in both engines");

            let from_walker = plain(&render_error(
                &Style::forced(false),
                code,
                SESSION_FILE,
                &walked,
            ));
            let from_bytecode = plain(&render_error(
                &Style::forced(false),
                code,
                SESSION_FILE,
                &compiled,
            ));

            assert_eq!(
                from_walker, from_bytecode,
                "the same failure, drawn the same way by both engines — the same \
                 message, the same line, the same column, the same caret\n\
                 tree-walker:\n{}\nbytecode:\n{}",
                from_walker, from_bytecode
            );
            assert!(
                from_bytecode.contains("Index 9 is out of bounds"),
                "and it is the failure that was expected, not some other:\n{}",
                from_bytecode
            );
        }

        /// A block fails on the line inside it that failed, not on the first
        /// line of the buffer and not on the prompt's own numbering.
        #[test]
        fn edge_a_failure_inside_a_block_points_into_the_block() {
            let code = "repeat 2 times\n    say total\nend";
            let rendered = session_render(code);

            assert_eq!(
                source_line(&rendered, 2),
                "2 |     say total",
                "the offending line is drawn from the block, numbered as the \
                 buffer numbers it:\n{}",
                rendered
            );
            assert!(
                !rendered.contains("\n1 | repeat"),
                "line 1 of the block is not where the failure was:\n{}",
                rendered
            );
            assert_eq!(
                position(&rendered),
                "2:9",
                "the position is line 2 of the block, not line 2 of the session:\n{}",
                rendered
            );
            assert_eq!(
                caret(&rendered),
                "  |         ^^^^^",
                "the underline covers `total` on the line it was written on:\n{}",
                rendered
            );
        }

        /// A failure with no position — an `Io` failure never has a span — draws
        /// the message and nothing else, and does not reach past the end of the
        /// buffer for a line to quote.
        #[test]
        fn edge_a_failure_with_no_position_renders_the_message_alone() {
            let rendered = plain(&render_error(
                &Style::forced(false),
                "",
                SESSION_FILE,
                &Error::Io("No such file or directory".to_string()),
            ));

            assert_eq!(
                rendered, "IoError: No such file or directory",
                "a failure with no position is its message and its label:\n{}",
                rendered
            );
            assert!(
                !rendered.contains("-->") && !rendered.contains('|'),
                "nothing is invented for a failure that has no place:\n{}",
                rendered
            );
        }

        /// A position past the end of the buffer draws the location and stops,
        /// rather than indexing a line that is not there.
        #[test]
        fn edge_a_position_beyond_the_buffer_renders_the_location_and_stops() {
            let code = "set x to 1\n";
            let rendered = plain(&render_error(
                &Style::forced(false),
                code,
                SESSION_FILE,
                &Error::Runtime("something went wrong".to_string(), Span::new(99, 3)),
            ));

            assert_eq!(
                position(&rendered),
                "99:3",
                "the location is still the failure's own:\n{}",
                rendered
            );
            assert_eq!(
                rendered.lines().count(),
                2,
                "no source line is drawn for a line the buffer does not have:\n{}",
                rendered
            );
        }

        /// An empty line is a line: a failure whose span is on one is drawn as a
        /// source line with nothing in it rather than as nothing at all.
        #[test]
        fn edge_a_failure_on_an_empty_line_is_drawn_as_an_empty_line() {
            let code = "\nset x to 1\nsay nope\n";
            let rendered = plain(&render_error(
                &Style::forced(false),
                code,
                SESSION_FILE,
                &Error::Runtime("out of fuel".to_string(), Span::new(1, 1)),
            ));

            assert_eq!(
                source_line(&rendered, 1),
                "1 | ",
                "the empty line the failure is on is drawn as it is:\n{}",
                rendered
            );
            assert_eq!(
                caret(&rendered),
                "  | ^",
                "and the caret still lands on its column:\n{}",
                rendered
            );
        }

        /// A long line is drawn whole and the caret still lines up with the
        /// column it names, whatever follows it.
        #[test]
        fn edge_a_wide_line_is_drawn_whole_and_the_caret_stays_under_its_column() {
            let head = "set x to nosuchvar //";
            let code = format!("{}{}", head, " ".repeat(500 - head.len()));
            assert_eq!(code.chars().count(), 500, "the line is 500 characters wide");

            let rendered = session_render(&code);

            assert_eq!(
                source_line(&rendered, 1),
                format!("1 | {}", code),
                "a wide line is drawn whole, not cut down to the terminal:\n{}",
                rendered
            );
            assert_eq!(
                caret(&rendered),
                "  |          ^^^^^^^^^",
                "the underline is under the name on the wide line, not under its \
                 first character:\n{}",
                rendered
            );
        }

        /// Unicode before and after the failure: the line is drawn with every
        /// character it was written with, and the caret does not drift.
        #[test]
        fn edge_a_line_with_wide_characters_is_drawn_intact() {
            let code = "say nosuchvar // 🎉 ünïcode 日本語";
            let rendered = session_render(code);

            assert!(
                rendered.contains(code),
                "the source line keeps every character it was written with:\n{}",
                rendered
            );
            assert_eq!(
                caret(&rendered),
                "  |     ^^^^^^^^^",
                "and the underline is where the failure says it is:\n{}",
                rendered
            );
        }

        /// Colour wraps a diagnostic and does not become one: the label, the
        /// location and the caret are painted, the user's own source line is
        /// left plain, and with colour off the rendering is the language's own,
        /// byte for byte.
        #[test]
        fn colour_paints_the_diagnostic_and_leaves_the_source_line_plain() {
            let code = "say nosuchvar";
            let error = failure_of(code);
            let off = Style::forced(false);
            let on = Style::forced(true);

            let uncoloured = render_error(&off, code, SESSION_FILE, &error);
            let painted = render_error(&on, code, SESSION_FILE, &error);

            assert_eq!(
                uncoloured,
                error.render(code, Some(SESSION_FILE)),
                "with colour off a session's failure is byte for byte what the \
                 language renders — no reformatting of its own:\n{}",
                uncoloured
            );
            assert_eq!(
                plain(&painted),
                uncoloured,
                "colour is the only difference between the two renderings"
            );
            assert!(
                painted.contains(
                    &on.paint(Paint::Error, "AnalyzerError: Unknown variable 'nosuchvar'",)
                ),
                "the label and message are painted:\n{:?}",
                painted
            );
            assert!(
                painted.contains(&on.paint(Paint::Error, &format!("  --> {}:1:5", SESSION_FILE))),
                "the location is painted:\n{:?}",
                painted
            );
            assert!(
                painted.contains("\n1 | say nosuchvar\n"),
                "the source line is the reader's own text and is left plain:\n{:?}",
                painted
            );
            assert!(
                painted.contains(&on.paint(Paint::Error, "  |     ^^^^^^^^^")),
                "the underline is painted:\n{:?}",
                painted
            );
        }

        /// Colour marks the failure and nothing else — in particular not the
        /// note the renderer leaves when it cuts a long range short, which has
        /// the blank gutter of a caret and is not one.
        #[test]
        fn colour_leaves_the_renderers_own_truncation_notice_unpainted() {
            // Longer than the renderer draws, so the notice is really there:
            // an unterminated string runs to end of input.
            let mut code = String::from("say \"unterminated");
            for n in 1..14 {
                code.push_str(&format!("\nline {n} of a string that never closes"));
            }
            let error = failure_of(&code);
            let on = Style::forced(true);
            let painted = render_error(&on, &code, SESSION_FILE, &error);
            let notice = plain(&render_error(
                &Style::forced(false),
                &code,
                SESSION_FILE,
                &error,
            ))
            .lines()
            .find(|line| line.contains("more line(s) not drawn"))
            .expect("a range longer than the drawing limit says what it left out")
            .to_string();

            assert!(
                !is_caret_line(&notice),
                "the notice is the renderer's own report, not a line of the \
                 drawing: {}",
                notice
            );
            assert!(
                painted.contains(&format!("\n{notice}\n")),
                "and it is left as the reader's plain text rather than painted as \
                 a failure:\n{:?}",
                painted
            );
            assert!(
                !painted.contains(&on.paint(Paint::Error, &notice)),
                "painting the notice would colour the reader's own report that \
                 the diagnostic was cut:\n{:?}",
                painted
            );
            assert!(
                painted.contains(&on.paint(Paint::Error, "   |     ^~~~~~~~~~~~~~")),
                "the underline of the range it does draw is still painted:\n{:?}",
                painted
            );
        }
    }

    /// The guided tour, `.hint`, and `.edit`: the three commands a newcomer needs
    /// and the REPL did not have.
    mod onboarding {
        use std::fs;
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::{feed, Repl};
        use crate::repl::style::{Paint, Style};
        use crate::repl::{hint_lines, tutorial_lines, SCRATCH_DIR_ATTEMPTS, TUTORIAL};
        // The editor script these tests drive is a shell script, so they are
        // Unix-only - one of them Linux-only, because it reads the mode back
        // with `stat -c` rather than BSD's `stat -f`.
        //
        // Their imports follow the code. Imported unconditionally they are an
        // UNUSED IMPORT on Windows, where none of that code is compiled - and
        // `cargo clippy --all-targets -- -D warnings` says so, on a Windows
        // machine, correctly, and the temptation is to delete them. They are
        // then missing on Linux, where the code IS compiled, and the build
        // fails with "cannot find value MAX_BLOCK_BYTES" in a file nobody
        // touched.
        //
        // The lint cannot see the other platform. The import can.
        #[cfg(unix)]
        use crate::repl::{MAX_BLOCK_BYTES, MAX_BLOCK_LINES};
        #[cfg(unix)]
        use crate::value::Value;

        /// A scratch directory under the checkout, unique per test so two running
        /// in parallel cannot collide.
        fn scratch_dir(name: &str) -> PathBuf {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/tmp/repl-onboarding")
                .join(format!("{name}-{}-{serial}", std::process::id()));
            if dir.exists() {
                fs::remove_dir_all(&dir).expect("a leftover scratch directory should be removable");
            }
            fs::create_dir_all(&dir).expect("scratch directory should be creatable");
            dir
        }

        /// An editor that is a shell script writing `body` over the file it is
        /// given — the pin for `.edit`, with no real terminal editor and no TTY
        /// anywhere in the test.
        #[cfg(unix)]
        fn script_editor(dir: &Path, body: &str) -> String {
            use std::os::unix::fs::PermissionsExt;

            let tmp = dir.join("fake-editor.sh.tmp");
            let path = dir.join("fake-editor.sh");
            fs::write(&tmp, format!("#!/bin/sh\n{body}\n")).expect("the editor script is writable");
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))
                .expect("the editor script is made executable");
            fs::rename(&tmp, &path).expect("the editor script is atomically moved into place");
            // Run the script through `sh` rather than exec'ing it by path: a
            // concurrent `fork` in another test thread can inherit a writer
            // descriptor while the script is being written, and exec'ing a file
            // open for writing fails with ETXTBSY. `sh path` opens the script
            // for reading, which is always allowed.
            format!("/bin/sh {}", path.display())
        }

        /// What an edit left in `dir`, other than the editor script itself.
        ///
        /// The editor script is the test's own and outlives every edit it drives, so it
        /// is not a thing an edit left behind.
        fn left_behind(dir: &Path) -> Vec<String> {
            fs::read_dir(dir)
                .unwrap_or_else(|error| {
                    panic!("{} should still be readable: {error}", dir.display())
                })
                .map(|entry| {
                    entry
                        .expect("a scratch entry should be readable")
                        .file_name()
                })
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| name != "fake-editor.sh")
                .collect()
        }

        /// That an edit left nothing of the reader's block in `dir`, whatever
        /// shape the edit left by.
        ///
        /// The whole directory rather than one file name, because the file lives
        /// in a directory of the session's own and the directory is the thing
        /// that has to go: a name that is left behind is a name the next edit,
        /// or the next session, finds.
        fn assert_no_scratch_left(dir: &Path) {
            let left = left_behind(dir);
            assert!(
                left.is_empty(),
                "no copy of the block is left in {}: {left:?}",
                dir.display()
            );
        }

        /// A scratch directory is named for the process that made it, not only
        /// for the test and the serial within this binary.
        ///
        /// `cargo test` is not the only run in a checkout: the gate's fast
        /// suites and a second `cargo test` share `target/tmp`, and their
        /// counters both start at zero, so the same test in two processes asked
        /// for the same path. One of them removes that path before it starts —
        /// that is what keeps a leftover out of the test — and it removed the
        /// directory the other was editing in, which failed the edit half-way
        /// through with no edit at fault. The process id is what makes two runs
        /// of the same test two directories.
        #[test]
        fn edge_a_scratch_directory_is_named_for_the_process_that_made_it() {
            let dir = scratch_dir("edit-process-isolation");
            let name = dir
                .file_name()
                .expect("a scratch directory has a name")
                .to_string_lossy()
                .into_owned();
            let pid = std::process::id().to_string();
            assert!(
                name.split('-').any(|part| part == pid),
                "the scratch directory {name} does not name the process ({pid}) \
                 that made it, so a concurrent run of this suite would use the \
                 same path and remove it"
            );
            assert!(dir.is_dir(), "and it is a directory that exists");
        }

        /// The tour is a numbered set of steps, and its last step is the way to
        /// the catalogue. This is the finding: `:example` existed, so a newcomer
        /// got a wall of code and no way in.
        #[test]
        fn a_tutorial_is_a_numbered_tour_that_ends_at_examples() {
            let lines = tutorial_lines(&Style::forced(false));

            for (index, step) in TUTORIAL.iter().enumerate() {
                assert!(
                    lines
                        .iter()
                        .any(|line| line.trim_start().starts_with(&format!(
                            "{}. {}",
                            index + 1,
                            step.title
                        ))),
                    "step {} is numbered and named: {:?}",
                    index + 1,
                    lines
                );
                assert!(
                    step.body
                        .lines()
                        .all(|body| lines.iter().any(|line| line.contains(body))),
                    "every step says what it is for, {:?}",
                    step.title
                );
            }

            let numbered = format!("{}. ", TUTORIAL.len());
            let final_step = lines
                .iter()
                .position(|line| line.trim_start().starts_with(&numbered))
                .unwrap_or_else(|| panic!("the tour numbers every step it has: {lines:?}"));
            let last = lines[final_step..].join("\n");
            assert!(
                last.contains(":examples"),
                "the last step is where a newcomer is sent to the catalogue, and \
                 it says {last:?}"
            );
            assert!(
                last.contains(":hint"),
                "and the tour says how to ask for help mid-step: {last:?}"
            );
            assert!(
                TUTORIAL.len() > 1,
                "a tour of one step is a wall of code again"
            );
        }

        /// Every snippet the tour shows is a program this session can run, which
        /// is the same promise [`super::EXAMPLES`] makes and is what makes a tour
        /// followable rather than aspirational.
        #[test]
        fn every_tutorial_snippet_is_a_program_the_session_runs() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = Repl::new();

                for (index, step) in TUTORIAL.iter().enumerate() {
                    let outcome = repl.run_code(step.snippet);
                    assert!(
                        outcome.is_ok(),
                        "step {} ({}) shows {:?}, which the session refused: {:?}",
                        index + 1,
                        step.title,
                        step.snippet,
                        outcome.err()
                    );
                }
            }
            crate::value::collect_cycles();
        }

        /// Colour is drawn over the numbering, never instead of it: with colour
        /// forced off the steps are still numbered and there is not one escape in
        /// the output, and with it forced on the numbering is still readable in
        /// the painted lines.
        #[test]
        fn edge_tutorial_with_colour_off_numbers_its_steps_and_emits_no_escapes() {
            let off = Style::forced(false);
            let lines = tutorial_lines(&off);

            assert!(
                lines.iter().all(|line| !line.contains('\u{1b}')),
                "with colour off the tour is plain text: {lines:?}"
            );
            assert_eq!(
                lines
                    .iter()
                    .filter(|line| line.trim_start().starts_with("1. "))
                    .count(),
                1,
                "step one is numbered once and once only: {lines:?}"
            );
            assert_eq!(
                lines
                    .iter()
                    .filter(|line| line.trim_start().starts_with("2. "))
                    .count(),
                1,
                "and so is step two: {lines:?}"
            );

            let on = Style::forced(true);
            let painted = tutorial_lines(&on);
            assert_ne!(
                painted, lines,
                "with colour on the heading is painted, so the two differ at all"
            );
            for (plain, painted) in lines.iter().zip(&painted) {
                let visible = crate::repl::style::strip_escapes(painted);
                assert_eq!(
                    &visible, plain,
                    "stripping the escapes from a painted step gives the plain one: \
                     {plain:?} vs {painted:?}"
                );
            }
        }

        /// `.hint` outside the tour used to be nothing at all, which reads as a
        /// command that does nothing rather than one with nothing to say.
        #[test]
        fn a_hint_outside_the_tour_names_the_tour() {
            let lines = hint_lines(None, &Style::forced(false));

            assert_eq!(lines.len(), 1, "one answer, not none: {lines:?}");
            assert!(
                lines[0].contains(":tutorial"),
                "it names the way to start one: {:?}",
                lines[0]
            );
            assert!(
                lines[0].contains(":examples"),
                "and the catalogue it leads to: {:?}",
                lines[0]
            );
        }

        /// `.hint` in the tour answers about the step the session is on, `:tutorial` is
        /// what puts it there, and running that step's snippet is what moves it on.
        ///
        /// The second half is the half that was missing: the step was set once and
        /// nothing ever read it again, so `:hint` answered "step 1 of 6" for a
        /// reader who had already done step 1 — and the other five steps' hints
        /// could not be reached at all.
        ///
        /// Fed a line at a time, as a reader types it: `set name to "World"` is
        /// a whole program and so is `say name`, so neither run on its own is the
        /// step and only the two of them together are.
        #[test]
        fn a_hint_in_the_tour_names_the_step_it_is_for() {
            let mut repl = Repl::new();
            assert_eq!(repl.tutorial_step, None, "a fresh session is not in a tour");

            feed(&mut repl, &[":tutorial"]);

            assert_eq!(repl.tutorial_step, Some(0), ":tutorial starts at step one");
            let hint = hint_lines(repl.tutorial_step, &Style::forced(false));
            assert!(
                hint[0].contains("1") && hint[0].contains(TUTORIAL[0].hint),
                "the hint is the step's own: {:?}",
                hint[0]
            );
            assert!(
                !hint[0].contains('\u{1b}'),
                "and with colour off it is plain text: {:?}",
                hint[0]
            );

            feed(&mut repl, &["set name to \"World\""]);
            assert_eq!(
                repl.tutorial_step,
                Some(0),
                "half a step is still on the step it belongs to"
            );

            feed(&mut repl, &["say name"]);
            assert_eq!(
                repl.tutorial_step,
                Some(1),
                "and doing step one leaves the reader on step two"
            );
            let hint = hint_lines(repl.tutorial_step, &Style::forced(false));
            assert!(
                hint[0].contains("2") && hint[0].contains(TUTORIAL[1].hint),
                "so the hint now answers about step two: {:?}",
                hint[0]
            );
        }

        /// Every step of the tour can be walked, in order, by typing it — the
        /// whole point of a step being its own snippet.
        ///
        /// Line by line, so the accumulation that recognises a snippet of several
        /// programs is exercised on a step that is one (`repeat 3 times`, its
        /// body, its `end`) as well as on one that is several.
        #[test]
        fn edge_every_step_of_the_tour_can_be_walked_by_typing_it() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = Repl::new();
                feed(&mut repl, &[":tutorial"]);

                for (index, step) in TUTORIAL.iter().enumerate() {
                    assert_eq!(
                        repl.tutorial_step,
                        Some(index),
                        "the reader is on step {} before typing it: {:?}",
                        index + 1,
                        step.title
                    );
                    let lines: Vec<&str> = step.snippet.lines().collect();
                    feed(&mut repl, &lines);
                }

                assert_eq!(
                    repl.tutorial_step, None,
                    "and a tour walked to its end is over"
                );
            }
            crate::value::collect_cycles();
        }

        /// The tour ends where it says it ends: the last step's hint is the last
        /// thing a reader is on, and once it has been taken there is no step left
        /// to be on — which is what `:hint` then says.
        #[test]
        fn edge_the_last_step_taken_is_the_end_of_the_tour() {
            let mut repl = Repl::new();
            feed(&mut repl, &[":tutorial"]);
            repl.tutorial_step = Some(TUTORIAL.len() - 1);

            let lines: Vec<&str> = TUTORIAL[TUTORIAL.len() - 1].snippet.lines().collect();
            feed(&mut repl, &lines);

            assert_eq!(
                repl.tutorial_step, None,
                "a finished tour is over, not parked on its last hint"
            );
            let hint = hint_lines(repl.tutorial_step, &Style::forced(false));
            assert!(
                hint[0].contains(":examples"),
                "and the answer a reader then gets points at the catalogue the \
                 last step names: {:?}",
                hint[0]
            );
        }

        /// Only running the step moves the tour. Code that is not the step's own
        /// snippet is a reader trying something of their own, and a step they
        /// have not taken yet is a step they still need the hint for.
        #[test]
        fn edge_only_the_step_its_own_snippet_moves_the_tour_on() {
            let mut repl = Repl::new();
            feed(&mut repl, &[":tutorial"]);

            feed(&mut repl, &["set something_else to 1"]);
            assert_eq!(
                repl.tutorial_step,
                Some(0),
                "and leaves the reader on the step they were on"
            );

            feed(&mut repl, &["set name to \"World\""]);
            assert_eq!(
                repl.tutorial_step,
                Some(0),
                "and so does a snippet begun and then given up on"
            );
            feed(&mut repl, &["say \"something else\""]);
            assert_eq!(
                repl.tutorial_step,
                Some(0),
                "even after the reader strays: the tour does not skip a step"
            );

            feed(&mut repl, &["set name to \"World\"", "say nosuchvariable"]);
            assert_eq!(
                repl.tutorial_step,
                Some(0),
                "and a step that failed to run is a step that has not been taken"
            );
        }

        /// A reset is a session that has forgotten what it was, and where in the tour
        /// it had got to is part of that.
        ///
        /// A step is taken by running its snippet and a snippet needs the
        /// bindings the steps before it bound, so a session reset half-way
        /// through the tour with the tour still on the old step is a session
        /// answering `:hint` about a program it no longer holds. Half a step is
        /// the interesting half: the accumulation that recognises a step of two
        /// programs outlived the bindings it was accumulated from.
        #[test]
        fn edge_a_reset_forgets_the_tour_it_was_walked_through() {
            let mut repl = Repl::new();
            feed(&mut repl, &[":tutorial"]);
            feed(&mut repl, &["set name to \"World\""]);

            assert_eq!(repl.tutorial_step, Some(0), "mid-step, before the reset");
            assert!(
                !repl.tutorial_typed.is_empty(),
                "with half of the step's snippet accumulated: {:?}",
                repl.tutorial_typed
            );

            feed(&mut repl, &[":reset"]);

            assert_eq!(
                repl.tutorial_step, None,
                "a reset session is not part-way through a tour"
            );
            assert!(
                repl.tutorial_typed.is_empty(),
                "and the half of the snippet it had is gone with it: {:?}",
                repl.tutorial_typed
            );
            let hint = hint_lines(repl.tutorial_step, &Style::forced(false));
            assert!(
                hint[0].contains(":tutorial"),
                "so the hint asks for a tour rather than answering about a step \
                 whose bindings are gone: {:?}",
                hint[0]
            );

            // Which is what makes the next tour start clean rather than
            // half-way through the one before it.
            feed(&mut repl, &[":tutorial"]);
            assert_eq!(
                repl.tutorial_step,
                Some(0),
                "and a new tour starts at step one"
            );
            assert!(
                repl.tutorial_typed.is_empty(),
                "with nothing of the last one still half-typed: {:?}",
                repl.tutorial_typed
            );
        }

        /// The round trip: the block the session is holding goes out to the
        /// editor, and what the editor wrote comes back as a program that ran.
        ///
        /// Driven through [`Repl::edit_with`], the entry point the command uses,
        /// so what is asserted is the session's own state afterwards and not what
        /// a scratch file happens to hold.
        #[cfg(unix)]
        #[test]
        fn edit_runs_what_the_editor_left_behind() {
            let dir = scratch_dir("edit-round-trip");
            let editor = script_editor(&dir, "printf 'set edited to 42\n' > \"$1\"");
            let mut repl = Repl::new();
            feed(&mut repl, &["repeat 2 times"]);

            assert!(repl.in_multiline, "the block is open before the edit");

            repl.edit_with(Some(&editor), &dir)
                .expect("an editor that saves the file is an editor that worked");

            assert!(
                repl.vm.user_names().contains(&"edited".to_string()),
                "what the editor wrote is a program the session ran: {:?}",
                repl.vm.user_names()
            );
            assert!(
                repl.multiline_buffer.is_empty() && !repl.in_multiline,
                "and a block that ran is not left to be run again by the next line"
            );
            assert_no_scratch_left(&dir);
        }

        /// What the reader was writing is theirs: while the editor is open, the
        /// file it was handed is readable by its owner and nobody else, and it
        /// sits in a directory of its own rather than in a world-writable one
        /// where a name this session would pick could be planted beforehand.
        ///
        /// Linux, not `cfg(unix)`: the editor reports the modes with
        /// `stat -c '%a'`, which is GNU. BSD and macOS spell that `-f '%Lp'`, so
        /// on those hosts the script would write two empty strings and the block
        /// would not be the program this asserts on. The property is pinned where
        /// the command that reads it back exists.
        #[cfg(target_os = "linux")]
        #[test]
        fn edge_the_scratch_file_is_readable_by_its_owner_and_nobody_else() {
            let dir = scratch_dir("edit-private-scratch");
            // The editor reports back what it was given: the modes of the file it
            // opened and of the directory it is in, as a program that runs.
            let editor = script_editor(
                &dir,
                "printf 'set file_mode to %s\\nset dir_mode to %s\\n' \
                 \"$(stat -c '%a' \"$1\")\" \"$(stat -c '%a' \"$(dirname \"$1\")\")\" > \"$1\"",
            );
            let mut repl = Repl::new();
            feed(&mut repl, &["repeat 2 times"]);

            repl.edit_with(Some(&editor), &dir)
                .expect("an editor that only reports the modes still edits");

            assert_eq!(
                repl.lookup("file_mode"),
                Some(&Value::Number(600.0)),
                "the file holding the block is not readable by anyone else"
            );
            assert_eq!(
                repl.lookup("dir_mode"),
                Some(&Value::Number(700.0)),
                "and it is not in a directory another user can list"
            );
            assert_no_scratch_left(&dir);
        }

        /// The scratch file is created, and never opened at a name somebody else
        /// could have got there first: a name that is taken is a name the session
        /// does not write into.
        ///
        /// The name the session would pick is `redblue-edit-<pid>-<serial>`, so
        /// that is the name planted here — planting the pid alone would test a
        /// path nothing ever opens.
        #[cfg(unix)]
        #[test]
        fn edge_a_scratch_path_already_taken_is_refused_rather_than_followed() {
            let dir = scratch_dir("edit-symlink-scratch");
            let planted = dir.join(format!("redblue-edit-{}-0", std::process::id()));
            fs::create_dir(&planted).expect("the planted directory should be creatable");
            fs::write(planted.join("decoy.rb"), "set planted to 1\n")
                .expect("the planted directory should be writable");

            let mut repl = Repl::new();
            feed(&mut repl, &["repeat 2 times"]);
            let editor = script_editor(&dir, "printf 'set edited to 1\\n' > \"$1\"");

            // The name is taken, so the session takes the next serial rather than
            // writing into a directory it did not make.
            repl.edit_with(Some(&editor), &dir)
                .expect("the next serial is a directory of its own, so the edit works");
            assert!(
                !repl.lookup("planted").is_some(),
                "and nothing of the session's ran out of the planted directory"
            );
            assert!(
                repl.vm.user_names().contains(&"edited".to_string()),
                "while the editor's own block ran: {:?}",
                repl.vm.user_names()
            );
            assert_eq!(
                left_behind(&dir),
                vec![format!("redblue-edit-{}-0", std::process::id())],
                "and the serial the session made is gone while the planted one is \
                 not its to remove"
            );
            assert_eq!(
                fs::read_dir(&planted)
                    .expect("the planted directory should still be readable")
                    .count(),
                1,
                "with nothing of the session's written inside it"
            );
        }

        /// A name is not reused, it is skipped — and when every name this session
        /// would try is taken, it says which range it tried rather than reporting
        /// a generic failure.
        ///
        /// `/tmp` is shared, so "the name is free" is not a thing a session can
        /// assume; the honest answer is to search, and to report the search when
        /// it runs out. Sixty-four serials of `redblue-edit-<pid>-<serial>`.
        #[test]
        fn edge_every_scratch_name_taken_is_reported_as_the_range_it_tried() {
            let dir = scratch_dir("edit-no-free-serial");
            for serial in 0..SCRATCH_DIR_ATTEMPTS {
                fs::create_dir(dir.join(format!("redblue-edit-{}-{serial}", std::process::id())))
                    .expect("a planted directory should be creatable");
            }
            let repl = Repl::new();

            let error = repl
                .private_scratch_dir(&dir)
                .expect_err("no free name is not a directory of its own");

            let last = SCRATCH_DIR_ATTEMPTS - 1;
            assert!(
                error.contains(&format!("redblue-edit-{}-0", std::process::id()))
                    && error.contains(&format!("redblue-edit-{}-{last}", std::process::id())),
                "and the message names both ends of the search: {error}"
            );
            assert_eq!(
                left_behind(&dir).len(),
                SCRATCH_DIR_ATTEMPTS,
                "and the directories it found taken are the ones the test planted: \
                 none of them was written into"
            );
        }

        /// No editor named is a clean error that says which variable to set, and
        /// the block the session was holding survives it.
        #[test]
        fn edge_edit_without_an_editor_names_the_variable_and_keeps_the_buffer() {
            let dir = scratch_dir("edit-no-editor");
            let mut repl = Repl::new();
            feed(&mut repl, &["repeat 2 times", "    say \"hi\""]);

            let error = repl
                .edit_with(None, &dir)
                .expect_err("no editor named is not an edit");

            assert!(
                error.contains("EDITOR"),
                "the message names the variable the reader has to set: {error}"
            );
            assert!(
                repl.in_multiline,
                "and the session is still holding the block it was holding"
            );
            assert_eq!(
                repl.multiline_buffer,
                vec!["repeat 2 times".to_string(), "    say \"hi\"".to_string()],
                "the buffer is preserved exactly, not truncated or cleared"
            );
        }

        /// An editor that cannot be run, one that fails, and one that empties the
        /// file are three different failures and none of them runs anything.
        ///
        /// Driven through [`Repl::edit_with`] rather than through the file round
        /// trip beneath it: the buffer is this session's own state, so a claim
        /// about it means nothing over a `&self` that cannot have touched it.
        #[test]
        fn edge_an_editor_that_cannot_be_used_is_reported_rather_than_run() {
            let dir = scratch_dir("edit-bad-editor");

            let mut repl = Repl::new();
            feed(&mut repl, &["repeat 2 times"]);

            let error = repl
                .edit_with(Some("redblue-no-such-editor"), &dir)
                .expect_err("a program that is not there cannot edit anything");
            assert!(
                error.contains("no-such-editor"),
                "and it says which program failed: {error}"
            );
            assert_eq!(
                repl.multiline_buffer,
                vec!["repeat 2 times".to_string()],
                "nothing was run and nothing was lost"
            );

            #[cfg(unix)]
            {
                let failing = script_editor(&dir, "exit 3");
                let error = repl
                    .edit_with(Some(&failing), &dir)
                    .expect_err("an editor that exits badly has not saved anything");
                assert!(
                    error.contains("exited"),
                    "a failing editor is reported as having failed: {error}"
                );

                let emptying = script_editor(&dir, ": > \"$1\"");
                let error = repl
                    .edit_with(Some(&emptying), &dir)
                    .expect_err("an empty file is not a program");
                assert!(
                    error.contains("nothing to run"),
                    "and an emptied file says so rather than running nothing: {error}"
                );
                assert_eq!(
                    repl.multiline_buffer,
                    vec!["repeat 2 times".to_string()],
                    "every one of them left the block the session was holding"
                );
            }
        }

        /// A block the editor wrote that does not run is the only copy of itself
        /// there is, and clearing the buffer before the run threw it away with no
        /// way back into it.
        ///
        /// `.edit` is the only route into the session for anything longer than a
        /// line, so a typo at the end of a program the reader had just written was
        /// a program lost. It comes back into the buffer here, and the buffer is
        /// the state a test can hold.
        #[cfg(unix)]
        #[test]
        fn edge_an_edit_that_does_not_run_gives_the_block_back() {
            let dir = scratch_dir("edit-broken-program");
            let editor = script_editor(&dir, "printf 'set kept to 1\\nrepeat 2 times\\n' > \"$1\"");
            let mut repl = Repl::new();
            feed(&mut repl, &["repeat 2 times"]);

            let error = repl
                .edit_with(Some(&editor), &dir)
                .expect_err("a block that never balances is not a program");

            assert!(
                error.contains("buffer"),
                "and the message says where the block went: {error}"
            );
            assert_eq!(
                repl.multiline_buffer,
                vec!["set kept to 1".to_string(), "repeat 2 times".to_string()],
                "the block the editor saved is back in the buffer, in full"
            );
            assert!(
                repl.in_multiline,
                "and it is still an open block, so `end` finishes it rather than \
                 than being appended to something else"
            );

            // Which is the point of putting it back: the block is editable again.
            feed(&mut repl, &["end"]);
            assert!(
                repl.vm.user_names().contains(&"kept".to_string()),
                "and finishing it by hand is a program the session runs: {:?}",
                repl.vm.user_names()
            );
        }

        /// The scratch file is the session's own buffer, written out so an editor
        /// has something to open — and the edit paths that failed left it there.
        ///
        /// The success path removed it and nothing else did, so an editor that
        /// could not be run, or that exited badly, or whose save could not be
        /// read back, each left a copy of what the reader was writing in the
        /// temp directory. Three failed edits is three copies.
        #[cfg(unix)]
        #[test]
        fn edge_a_failed_edit_leaves_no_copy_of_the_buffer_behind() {
            let dir = scratch_dir("edit-no-scratch-left");
            let mut repl = Repl::new();
            feed(&mut repl, &["repeat 2 times"]);

            let missing = dir.join("no-such-editor").to_string_lossy().into_owned();
            assert!(
                repl.edit_with(Some(&missing), &dir).is_err(),
                "an editor that is not there cannot edit anything"
            );
            assert_no_scratch_left(&dir);

            let failing = script_editor(&dir, "exit 3");
            assert!(
                repl.edit_with(Some(&failing), &dir).is_err(),
                "an editor that exits badly has saved nothing"
            );
            assert_no_scratch_left(&dir);
        }

        /// The directory the editor was opened over is taken with it however the
        /// edit ended — including on the paths that end before the editor runs.
        ///
        /// The removal was once written at the end of the successful path and at
        /// the end of the failing one, and the two paths between them — a lock
        /// that failed, a buffer that could not be written — returned before
        /// either, so they left the directory in the temp directory holding the
        /// block. The removal is now in `Drop`, which every path out of the edit
        /// goes through whatever its shape.
        ///
        /// A real `chmod` or write failure cannot be forced without a second user
        /// or a full disk, so the guard is driven where it can be: an owned
        /// directory, given up on part-way through the work, is gone. The second
        /// half is a genuine I/O failure, reached end to end.
        #[test]
        fn edge_a_scratch_directory_is_taken_with_it_however_the_edit_ended() {
            let dir = scratch_dir("edit-scratch-dir-guard");
            let repl = Repl::new();

            let owned = repl
                .private_scratch_dir(&dir)
                .expect("a free serial makes a directory of its own");
            let block = owned.path().join("redblue-edit.rb");
            repl.write_scratch_file(&block)
                .expect("the block should be writable inside a directory of its own");
            drop(owned);
            assert!(
                !block.exists(),
                "giving the directory up part-way through is how `?` leaves it"
            );
            assert_no_scratch_left(&dir);

            #[cfg(unix)]
            {
                // A real failure inside the edit: the editor saves a directory
                // where the file was, so the read back cannot answer.
                let mut repl = Repl::new();
                feed(&mut repl, &["repeat 2 times"]);
                let replacing = script_editor(&dir, "rm -f \"$1\" && mkdir \"$1\"");
                let error = repl
                    .edit_with(Some(&replacing), &dir)
                    .expect_err("a directory where the save was is not a program");
                assert!(
                    error.contains("could not read back"),
                    "and it is the read back that is reported: {error}"
                );
                assert_no_scratch_left(&dir);
                assert_eq!(
                    repl.multiline_buffer,
                    vec!["repeat 2 times".to_string()],
                    "with the block the session was holding still in the buffer"
                );
            }
        }

        /// A block past what a session holds is a block the session refuses to
        /// read, at the line limit and at the byte limit, and a block exactly at
        /// either one is still a block it runs.
        ///
        /// `.edit` is the other way into the session and the limit was not on
        /// the keyboard: whatever an editor wrote was read whole and parsed, so
        /// a runaway `>` could hand the session a block that no typed line could
        /// have made. Both sides of both limits, because a limit drawn one byte
        /// or one line too early is a limit that refuses a block it should run.
        #[cfg(unix)]
        #[test]
        fn edge_a_block_the_editor_saved_past_the_session_limit_is_refused() {
            let dir = scratch_dir("edit-too-large");
            let lines = |count: usize| -> String {
                format!(
                    "i=0; while [ $i -lt {count} ]; do echo \"set v to $i\"; \
                     i=$((i+1)); done > \"$1\""
                )
            };
            // `set big to "` and the closing quote and the newline, so a payload
            // of this many bytes is a file of exactly the limit.
            let overhead = "set big to \"".len() + 2;
            let payload = |bytes: usize| -> String {
                format!(
                    "printf 'set big to \"%s\"\\n' \
                     \"$(head -c {bytes} /dev/zero | tr '\\000' 'x')\" > \"$1\""
                )
            };

            let mut repl = Repl::new();

            let at_line_limit = script_editor(&dir, &lines(MAX_BLOCK_LINES));
            feed(&mut repl, &["repeat 2 times"]);
            repl.edit_with(Some(&at_line_limit), &dir)
                .expect("a block exactly at the line limit is one the session holds");
            assert_eq!(
                repl.lookup("v"),
                Some(&Value::Number((MAX_BLOCK_LINES - 1) as f64)),
                "and it ran: the last of its lines was the one that set it"
            );

            let over_line_limit = script_editor(&dir, &lines(MAX_BLOCK_LINES + 1));
            feed(&mut repl, &["repeat 2 times"]);
            let error = repl
                .edit_with(Some(&over_line_limit), &dir)
                .expect_err("one line past the limit is past it");
            assert!(
                error.contains("nothing was read back from it"),
                "and it says the block was not read rather than that it did not run: \
                 {error}"
            );
            assert_eq!(
                repl.multiline_buffer,
                vec!["repeat 2 times".to_string()],
                "with the block the session was holding untouched"
            );

            let at_byte_limit = script_editor(&dir, &payload(MAX_BLOCK_BYTES - overhead));
            feed(&mut repl, &["repeat 2 times"]);
            repl.edit_with(Some(&at_byte_limit), &dir)
                .expect("a block exactly at the byte limit is one the session holds");
            assert!(
                repl.lookup("big").is_some(),
                "and it ran: the string it set is bound"
            );

            let over_byte_limit = script_editor(&dir, &payload(MAX_BLOCK_BYTES - overhead + 1));
            feed(&mut repl, &["repeat 2 times"]);
            let error = repl
                .edit_with(Some(&over_byte_limit), &dir)
                .expect_err("one byte past the limit is past it");
            assert!(
                error.contains("nothing was read back from it"),
                "and it is refused before it is read: {error}"
            );
            assert_eq!(
                repl.multiline_buffer,
                vec!["repeat 2 times".to_string()],
                "with the block the session was holding untouched"
            );
            assert_no_scratch_left(&dir);
        }

        /// A save that is not text is not a program, and saying so is not the same as
        /// saying it failed to read.
        ///
        /// The read is bounded by the session's block limit, but the bytes inside
        /// that bound are still decoded as UTF-8, so an editor that wrote a
        /// binary file — a stray `dd`, an editor handed the wrong path — is
        /// reported as what it is rather than as an I/O failure the reader cannot
        /// act on.
        #[cfg(unix)]
        #[test]
        fn edge_a_save_that_is_not_text_is_refused_rather_than_parsed() {
            let dir = scratch_dir("edit-not-text");
            let binary = script_editor(&dir, "printf 'set x to \"\\377\"' > \"$1\"");
            let mut repl = Repl::new();
            feed(&mut repl, &["repeat 2 times"]);

            let error = repl
                .edit_with(Some(&binary), &dir)
                .expect_err("a byte that is not text is not a program");

            assert!(
                error.contains("is not text"),
                "and the message says what was saved rather than blaming the read: \
                 {error}"
            );
            assert_eq!(
                repl.multiline_buffer,
                vec!["repeat 2 times".to_string()],
                "with the block the session was holding untouched"
            );
            assert_no_scratch_left(&dir);
        }

        /// An `$EDITOR` that names nothing at all is a different mistake from one
        /// that names a program that is not there, and it is refused by name
        /// rather than spawned.
        ///
        /// `editor_program` cannot hand this over — it filters the empty and the
        /// blank away before `.edit` sees them — so `edit_in` is driven directly
        /// with what `$EDITOR` can actually hold. Nothing is written either way:
        /// the name is refused before there is a directory to write it into.
        #[test]
        fn edge_an_editor_that_names_nothing_is_refused_rather_than_spawned() {
            let dir = scratch_dir("edit-blank-editor");
            let repl = Repl::new();

            for blank in ["", "   ", "\t "] {
                let error = repl
                    .edit_in(Some(blank), &dir)
                    .expect_err("a name with no program in it is not an editor");
                assert!(
                    error.contains("is not a program that can be run"),
                    "and the message says the name is not a program: {error}"
                );
            }
            assert_no_scratch_left(&dir);
        }

        /// The commands are commands: they parse, they are completable, and
        /// `:help` names them.
        ///
        /// `.edit` is checked by parsing rather than by dispatching, on purpose:
        /// dispatching it would read the *process's* `EDITOR` and open whatever
        /// that is, which is a terminal editor in a machine that has one.
        #[test]
        fn edge_the_onboarding_commands_are_reachable_every_way() {
            use crate::repl::commands::ReplCommand;

            let mut repl = Repl::new();
            for command in [":tutorial", ".tutorial", ":tour", ":hint", ".hint"] {
                assert!(
                    repl.complete(command).contains(&command.to_string()),
                    "{command} is a command, so TAB offers it: {:?}",
                    repl.complete(command)
                );
                feed(&mut repl, &[command]);
            }

            assert_eq!(
                ReplCommand::parse(".edit"),
                ReplCommand::Edit,
                "and `.edit` parses as the command that opens an editor"
            );
            assert_eq!(
                ReplCommand::parse(":edit"),
                ReplCommand::Edit,
                "in either sigil, like every other command"
            );

            let help = ReplCommand::help_lines();
            assert!(
                help.iter().any(|line| line.contains(":tutorial"))
                    && help.iter().any(|line| line.contains(":hint"))
                    && help.iter().any(|line| line.contains(":edit")),
                "and :help names all three: {help:?}"
            );
        }

        /// A hint is painted whole, so the reader can tell it from the source and
        /// the text itself survives the painting.
        ///
        /// Both of `.hint`'s answers, because they used to disagree: the "no tour"
        /// one was painted and the one a reader actually gets mid-tour was not,
        /// so the single answer `:hint` gives in a tour was the only one of the
        /// two that looked like everything else the session prints.
        #[test]
        fn edge_a_painted_hint_keeps_the_hint_readable() {
            let on = Style::forced(true);
            let off = Style::forced(false);

            for step in [None, Some(0)] {
                let painted = hint_lines(step, &on);

                assert!(
                    painted[0].starts_with("\u{1b}"),
                    "with colour on the hint is painted, so it begins with an \
                     escape: {:?}",
                    painted[0].escape_debug()
                );
                assert_eq!(
                    painted[0],
                    on.paint(Paint::Heading, hint_lines(step, &off)[0].as_str()),
                    "the painted hint is the plain hint painted, and nothing else \
                     (step {step:?})"
                );
                assert_eq!(
                    crate::repl::style::strip_escapes(&painted[0]),
                    hint_lines(step, &off)[0],
                    "and what it says survives the painting (step {step:?}): {:?}",
                    painted[0].escape_debug()
                );
            }
        }
    }

    /// `.checkpoint`, `.restore`, `.sessions`, `.undo` and `.redo`: the session's
    /// own memory.
    ///
    /// The family is driven through [`feed`] where it is a source line, and
    /// through its own methods where the assertion is about the answer or the
    /// bindings rather than about stdout. `.restore` is the one word with two
    /// destinations, so the parse and the split are covered in `commands` and at
    /// the dispatch boundary in `tests/repl_test.rs`.
    mod session_memory {
        use super::{feed, scratch_dir, Repl};
        use crate::repl::{LastFile, MAX_CHECKPOINTS, MAX_UNDO};
        use crate::value::Value;

        fn number(value: f64) -> Value {
            Value::Number(value)
        }

        /// A checkpoint is the whole state: the name, the last result and the
        /// history position all come back exactly, not just the binding map.
        #[test]
        fn checkpoint_restore_brings_back_bindings_last_result_and_history_position() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 1", "40 + 2"]);
            repl.create_checkpoint("a")
                .expect("a fresh name is a checkpoint");
            let position = repl.history.len();

            feed(&mut repl, &["set x to 9", "1 + 1"]);
            assert_eq!(repl.lookup("x"), Some(&number(9.0)));

            repl.restore_checkpoint("a")
                .expect("the checkpoint this session made is restorable");

            assert_eq!(
                repl.lookup("x"),
                Some(&number(1.0)),
                "the binding is the value it had at the checkpoint"
            );
            assert_eq!(
                repl.lookup("_"),
                Some(&number(42.0)),
                "and so is the last result, which is session state too"
            );
            assert_eq!(
                repl.history.len(),
                position,
                "the history is back at the position the checkpoint captured"
            );
        }

        /// A checkpoint is the whole session, not only the bindings: the
        /// shortcuts, the tour, the file `.reload` would use, the format
        /// preference and the transcript all come back with it.
        #[test]
        fn edge_restore_brings_back_the_whole_session_state() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 1"]);
            repl.transcript.clear();
            repl.aliases
                .insert("hi".to_string(), "say \"hi\"".to_string());
            repl.macros
                .insert("m".to_string(), vec!["set y to 1".to_string()]);
            repl.macro_recording = Some(("pending".to_string(), vec!["set z to 1".to_string()]));
            repl.tutorial_step = Some(2);
            repl.tutorial_typed = vec!["set x to 1".to_string()];
            repl.last_file = Some(LastFile::Loaded("first.rb".to_string()));
            repl.format_on_entry = true;
            repl.transcript
                .record("first".to_string(), vec!["= 1".to_string()]);
            repl.create_checkpoint("whole")
                .expect("a fresh name is a checkpoint");

            feed(&mut repl, &["set x to 9"]);
            repl.aliases.clear();
            repl.macros.clear();
            repl.macro_recording = None;
            repl.tutorial_step = None;
            repl.tutorial_typed.clear();
            repl.last_file = Some(LastFile::Ran("second.rb".to_string()));
            repl.format_on_entry = false;
            repl.transcript.record("second".to_string(), Vec::new());

            repl.restore_checkpoint("whole")
                .expect("the checkpoint is restorable");

            assert_eq!(
                repl.aliases.get("hi").map(String::as_str),
                Some("say \"hi\""),
                "the aliases are the ones the checkpoint held"
            );
            assert_eq!(
                repl.macros.get("m"),
                Some(&vec!["set y to 1".to_string()]),
                "and so are the macros"
            );
            assert_eq!(
                repl.macro_recording,
                Some(("pending".to_string(), vec!["set z to 1".to_string()])),
                "a recording in progress is session state too"
            );
            assert_eq!(repl.tutorial_step, Some(2), "the tour is back where it was");
            assert_eq!(
                repl.tutorial_typed,
                vec!["set x to 1".to_string()],
                "with the lines typed at that step"
            );
            assert_eq!(
                repl.last_file,
                Some(LastFile::Loaded("first.rb".to_string())),
                "so `.reload` names the file the checkpoint was taken with"
            );
            assert!(repl.format_on_entry, "and the format preference came back");
            let inputs: Vec<&str> = repl
                .transcript
                .exchanges()
                .iter()
                .map(|exchange| exchange.input.as_str())
                .collect();
            assert_eq!(
                inputs,
                vec!["first"],
                "the transcript stops at the checkpoint, not after it"
            );
        }

        /// A checkpoint carries the session directory, not only its bindings:
        /// restoring it moves the relative paths of following commands back to
        /// where the checkpoint was taken.
        #[test]
        fn edge_restore_brings_back_the_session_directory() {
            let dir = scratch_dir("checkpoint-cwd")
                .canonicalize()
                .expect("the scratch directory should exist");
            let mut repl = Repl::new();
            let origin = repl
                .session_directory()
                .to_path_buf()
                .canonicalize()
                .expect("the process directory should exist");

            repl.change_directory(&dir.display().to_string())
                .expect("the scratch directory exists");
            repl.create_checkpoint("there")
                .expect("a fresh name is a checkpoint");

            feed(&mut repl, &[&format!(".cd {}", origin.display())]);
            assert_eq!(
                repl.session_directory(),
                origin.as_path(),
                "premise: the session left the checkpoint's directory"
            );

            repl.restore_checkpoint("there")
                .expect("the checkpoint is restorable");

            assert_eq!(
                repl.session_directory(),
                dir.as_path(),
                "the checkpoint's directory came back with its bindings"
            );
        }

        /// A reset forgets where the session was as well as what it held, so a
        /// relative path after it means what it would in a fresh process.
        #[test]
        fn edge_reset_returns_the_session_directory_to_the_process_directory() {
            let dir = scratch_dir("reset-cwd");
            let mut repl = Repl::new();
            let process = std::env::current_dir().expect("the process has a working directory");

            repl.change_directory(&dir.display().to_string())
                .expect("the scratch directory exists");
            assert_ne!(
                repl.session_directory(),
                process.as_path(),
                "premise: the session had moved away from the process directory"
            );

            feed(&mut repl, &[":reset"]);

            assert_eq!(
                repl.session_directory(),
                process.as_path(),
                "a reset session resolves relative paths from the process directory again"
            );
        }

        /// An empty undo stack is a named empty, and one `set` is one step in
        /// both directions — `.redo` brings back exactly what `.undo` removed.
        #[test]
        fn edge_undo_after_one_set_removes_exactly_it_and_redo_brings_it_back() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 7"]);

            repl.undo_binding().expect("one change is one step back");
            assert_eq!(repl.lookup("x"), None, "the binding the set made is gone");
            assert!(
                repl.undo_binding().is_err(),
                "an empty undo stack is a named empty, never a panic"
            );
            assert!(
                repl.redo_binding().is_ok(),
                "the failed second undo did not eat the redo step"
            );
            assert_eq!(
                repl.lookup("x"),
                Some(&number(7.0)),
                "redo puts back exactly the binding undo removed"
            );
        }

        /// A duplicate name is refused and the old checkpoint is kept: a silent
        /// overwrite would lose the state the user was counting on.
        #[test]
        fn edge_duplicate_checkpoint_name_is_refused_and_the_old_one_is_kept() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 1"]);
            repl.create_checkpoint("a").expect("the first save works");
            feed(&mut repl, &["set x to 9"]);

            let refusal = repl
                .create_checkpoint("a")
                .expect_err("a name may name only one checkpoint");
            assert!(
                refusal.contains("already exists") && refusal.contains("old one was kept"),
                "the refusal says why and what happened to the old one: {refusal}"
            );

            repl.restore_checkpoint("a")
                .expect("the old checkpoint is still there");
            assert_eq!(
                repl.lookup("x"),
                Some(&number(1.0)),
                "and it holds the state it was saved with, not the newer one"
            );
        }

        /// A name this session never saved is an error, and it leaves the session
        /// exactly as it was.
        #[test]
        fn edge_restore_of_an_unknown_checkpoint_is_an_error_and_changes_nothing() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 1"]);

            let refusal = repl
                .restore_checkpoint("missing")
                .expect_err("there is no checkpoint by that name");
            assert!(
                refusal.contains("no checkpoint named 'missing'"),
                "the refusal names the checkpoint it could not find: {refusal}"
            );
            assert_eq!(
                repl.lookup("x"),
                Some(&number(1.0)),
                "a refused restore does not touch the bindings"
            );
        }

        /// The undo stack is bounded: the oldest step is dropped and the session
        /// says so, rather than growing a copy of the bindings per keystroke.
        #[test]
        fn edge_undo_history_is_bounded_and_drops_the_oldest_step() {
            let mut repl = Repl::new();
            for index in 0..=MAX_UNDO {
                feed(&mut repl, &[&format!("set v{} to {}", index, index)]);
            }

            assert_eq!(
                repl.undo_stack.len(),
                MAX_UNDO,
                "the stack never grows past its bound"
            );
            for _ in 0..MAX_UNDO {
                repl.undo_binding()
                    .expect("every step the bounded stack holds is walkable");
            }
            assert_eq!(
                repl.lookup("v0"),
                Some(&number(0.0)),
                "the oldest step was dropped, so the first set cannot be undone"
            );
            assert_eq!(
                repl.lookup("v1"),
                None,
                "the surviving history starts one step after the oldest"
            );
        }

        /// `.sessions` is a listing in creation order, and it marks the current
        /// checkpoint rather than printing a blank table when there is none.
        #[test]
        fn edge_sessions_lists_creation_order_and_marks_the_current_checkpoint() {
            let mut repl = Repl::new();
            assert_eq!(
                repl.checkpoint_listing(),
                "No checkpoints in this session.",
                "an empty session says so rather than printing a blank table"
            );

            repl.create_checkpoint("a").expect("the first save works");
            repl.create_checkpoint("b")
                .expect("a second name is a second save");
            let listing = repl.checkpoint_listing();
            let first = listing.find(" a").expect("a is listed");
            let second = listing.find(" b").expect("b is listed");
            assert!(
                first < second,
                "the listing is in creation order: {listing}"
            );
            assert!(
                listing.contains("* b"),
                "the most recently saved checkpoint is current: {listing}"
            );

            repl.restore_checkpoint("a")
                .expect("a saved checkpoint is restorable");
            assert!(
                repl.checkpoint_listing().contains("* a"),
                "restoring a checkpoint makes it current: {}",
                repl.checkpoint_listing()
            );
        }

        /// The checkpoint list is bounded like the undo stack: the oldest is
        /// dropped and the session says so, rather than refusing the new one.
        #[test]
        fn edge_checkpoint_history_is_bounded_and_drops_the_oldest_checkpoint() {
            let mut repl = Repl::new();
            for index in 0..=MAX_CHECKPOINTS {
                repl.create_checkpoint(&format!("c{index}"))
                    .expect("a checkpoint within the bound is saved");
            }

            assert_eq!(
                repl.checkpoints.len(),
                MAX_CHECKPOINTS,
                "the list never grows past its bound"
            );
            let listing = repl.checkpoint_listing();
            assert!(
                !listing.lines().any(|line| line.trim() == "c0"),
                "the oldest checkpoint was dropped: {listing}"
            );
            assert!(
                listing.lines().any(|line| line.trim() == "c1"),
                "the one after it is still there: {listing}"
            );
            let current = format!("* c{MAX_CHECKPOINTS}");
            assert!(
                listing.lines().any(|line| line.trim() == current),
                "and the new checkpoint is current: {listing}"
            );
        }

        /// Undoing a restore moves the bindings away from the checkpoint that
        /// restore marked, so `.sessions` has to mark whichever checkpoint the
        /// undo actually put back — not the one the restore left.
        #[test]
        fn edge_undo_after_restore_marks_the_checkpoint_whose_bindings_are_current() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 1"]);
            repl.create_checkpoint("a").expect("the first save works");
            feed(&mut repl, &["set x to 2"]);
            repl.create_checkpoint("b")
                .expect("a second name is a second save");

            repl.restore_checkpoint("a")
                .expect("a saved checkpoint is restorable");
            assert!(repl.checkpoint_listing().contains("* a"));

            repl.undo_binding()
                .expect("the restore is one undoable step");
            assert_eq!(
                repl.lookup("x"),
                Some(&number(2.0)),
                "undo puts back the state the restore replaced"
            );
            let listing = repl.checkpoint_listing();
            assert!(
                listing.contains("* b"),
                "the marker follows the bindings back to b: {listing}"
            );
            assert!(
                !listing.contains("* a"),
                "and no longer claims a is current: {listing}"
            );
        }

        /// A change after an undo clears the redo history, and the next `.redo`
        /// says there is nothing to redo instead of replaying a state that no
        /// longer follows from the session.
        #[test]
        fn edge_redo_after_a_new_change_is_cleared() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 1"]);
            repl.undo_binding().expect("the set can be undone");

            feed(&mut repl, &["set y to 2"]);
            let refusal = repl
                .redo_binding()
                .expect_err("a new change invalidates the redo history");
            assert!(
                refusal.contains("Nothing to redo"),
                "the failure is a named empty: {refusal}"
            );
            assert_eq!(
                repl.lookup("y"),
                Some(&number(2.0)),
                "the new change is still there"
            );
            assert_eq!(
                repl.lookup("x"),
                None,
                "and the undone binding was not silently replayed"
            );
        }

        /// The help text states the file/memory split once, in the line for the
        /// one word that has two destinations.
        #[test]
        fn edge_help_states_the_file_and_memory_restore_split() {
            let help = crate::repl::commands::ReplCommand::help_lines().join("\n");

            assert!(help.contains(":restore"), "the file half is named: {help}");
            assert!(
                help.contains(".restore <name>"),
                "the memory half is named with the dot sigil: {help}"
            );
            assert!(
                help.contains("saved session file") && help.contains("in-memory checkpoint"),
                "and the line says which is which: {help}"
            );
        }

        /// `~` means the home directory when it is the first component, and
        /// nothing else is expanded.
        #[test]
        fn edge_a_leading_tilde_expands_to_the_home_directory() {
            let home = std::path::Path::new("/home/example");

            assert_eq!(
                Repl::expand_tilde_with_home("~", Some(home)),
                home.to_path_buf(),
                "a bare ~ is the home directory itself"
            );
            assert_eq!(
                Repl::expand_tilde_with_home("~/notes.rb", Some(home)),
                home.join("notes.rb"),
                "and ~/name is a name under it"
            );
            assert_eq!(
                Repl::expand_tilde_with_home("nested/~/notes.rb", Some(home)),
                std::path::PathBuf::from("nested/~/notes.rb"),
                "a tilde in the middle is an ordinary character, not a home"
            );
            assert_eq!(
                Repl::expand_tilde_with_home("~other/notes.rb", Some(home)),
                std::path::PathBuf::from("~other/notes.rb"),
                "another user's home is not guessed at"
            );
            assert_eq!(
                Repl::expand_tilde_with_home("~/notes.rb", None),
                std::path::PathBuf::from("~/notes.rb"),
                "and with no home to expand to, the path is left as typed"
            );
        }
    }

    /// The shell and the session's own working directory.
    ///
    /// Host-only features are exercised only where there is a host shell to run
    /// them against; the refusal path is still compiled everywhere because the
    /// command dispatch must answer it rather than fail obscurely.
    #[cfg(unix)]
    mod shell {
        use super::{feed, scratch_dir, Repl};
        use crate::value::Value;

        #[test]
        fn shell_runs_a_host_command_and_reports_output_and_exit_code() {
            let outcome =
                crate::repl::shell::run("echo hi").expect("the host has a shell to run it");
            assert_eq!(outcome.stdout, "hi\n", "the command's own output is shown");
            assert_eq!(outcome.code, Some(0), "and a successful command exits zero");
        }

        #[test]
        fn edge_shell_reports_a_failing_exit_code_instead_of_a_repl_failure() {
            let outcome = crate::repl::shell::run("exit 7").expect("the shell ran and answered");
            assert_eq!(
                outcome.code,
                Some(7),
                "a failing command's exit code is the one the shell gave it"
            );
            assert!(
                outcome.stderr.is_empty(),
                "and the command's silence is not turned into an error message: {:?}",
                outcome.stderr
            );
        }

        #[test]
        fn edge_shell_with_an_empty_command_is_a_usage_error_and_spawns_nothing() {
            let refusal =
                crate::repl::shell::run("   ").expect_err("an empty command is not a command");
            assert!(
                refusal.contains("Usage: !"),
                "the refusal says how to give a command: {refusal}"
            );
        }

        #[test]
        fn pipe_sends_the_last_value_to_the_commands_stdin() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set payload to \"hello\"", "payload"]);

            let outcome = repl
                .pipe_last("cat")
                .expect("cat is a host command that reads stdin");

            assert_eq!(
                outcome.stdout, "hello",
                "the last value crossed into the command's stdin, not the other way"
            );
            assert_eq!(outcome.code, Some(0), "and the command finished normally");
        }

        #[test]
        fn edge_pipe_with_no_last_result_names_what_is_missing() {
            let repl = Repl::new();
            let refusal = repl
                .pipe_last("cat")
                .expect_err("nothing has produced a value yet");
            assert!(
                refusal.contains("last result"),
                "the refusal names the missing last result: {refusal}"
            );
        }

        /// A command that reads its stdin and writes nothing back is a success,
        /// not an empty failure: both streams are empty and the status is zero.
        #[test]
        fn edge_pipe_command_with_no_output_is_empty_and_succeeds() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set quiet to \"ignored\"", "quiet"]);

            let outcome = repl
                .pipe_last("cat >/dev/null")
                .expect("the command ran and answered");

            assert!(outcome.stdout.is_empty(), "nothing was written to stdout");
            assert!(outcome.stderr.is_empty(), "and nothing to stderr");
            assert_eq!(outcome.code, Some(0), "and it exited successfully");
        }

        /// A command that does not exist is the shell's own failure: a non-zero
        /// status and a message, rather than a silent empty result. The exact
        /// status and wording belong to the host shell, so only the shape is
        /// asserted.
        #[test]
        fn edge_pipe_to_a_missing_command_reports_the_shells_failure() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set probe to \"x\"", "probe"]);

            let outcome = repl
                .pipe_last("redblue-no-such-command-phase-120")
                .expect("the shell ran and answered");

            let code = outcome
                .code
                .expect("a command the shell cannot find has an exit status");
            assert_ne!(code, 0, "a missing command is a non-zero status");
            assert!(
                !outcome.stderr.is_empty(),
                "and the shell's message is carried back: {:?}",
                outcome.stderr
            );
        }

        #[test]
        fn edge_pipe_to_a_failing_command_surfaces_its_exit_and_keeps_the_session() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set kept to 5", "kept"]);

            let outcome = repl
                .pipe_last("cat >/dev/null; exit 9")
                .expect("the command ran and answered with its status");

            assert_eq!(outcome.code, Some(9), "the command's failure is reported");
            assert_eq!(
                repl.lookup("kept").map(ToString::to_string),
                Some("5".to_string()),
                "and the session still holds the bindings it had"
            );
        }

        #[test]
        fn edge_pipe_streams_a_megabyte_payload() {
            let mut repl = Repl::new();
            let payload = "x".repeat(1024 * 1024);
            repl.variables
                .insert("_".to_string(), Value::Text(payload.clone()));

            let outcome = repl
                .pipe_last("cat")
                .expect("cat can carry a megabyte through a pipe");

            assert_eq!(
                outcome.stdout.len(),
                payload.len(),
                "the whole payload came back, not a truncated first buffer"
            );
            assert_eq!(outcome.stdout, payload, "and it came back unchanged");
        }

        #[test]
        fn edge_change_directory_to_a_missing_path_names_it_and_leaves_the_directory_alone() {
            let mut repl = Repl::new();
            let before = repl.session_directory().to_path_buf();
            let missing = "definitely-no-such-directory-phase-068";

            let refusal = repl
                .change_directory(missing)
                .expect_err("a missing directory cannot be entered");

            assert!(
                refusal.contains(missing),
                "the refusal names the path that was missing: {refusal}"
            );
            assert_eq!(
                repl.session_directory(),
                before,
                "and the session is still where it was"
            );
        }

        /// A relative `.cd` is relative to the session directory, the same place
        /// every other relative path resolves, not to the process directory.
        #[test]
        fn edge_change_directory_accepts_a_relative_path_from_the_session_directory() {
            let root = scratch_dir("cd-relative")
                .canonicalize()
                .expect("the scratch directory should exist");
            let nested = root.join("nested");
            std::fs::create_dir_all(&nested).expect("the nested directory should be creatable");
            let nested = nested
                .canonicalize()
                .expect("the nested directory should exist");

            let mut repl = Repl::new();
            repl.change_directory(&root.display().to_string())
                .expect("the scratch directory exists");

            feed(&mut repl, &[".cd nested"]);
            assert_eq!(
                repl.session_directory(),
                nested.as_path(),
                "a bare relative .cd resolved under the session directory"
            );

            feed(&mut repl, &[".cd .."]);
            assert_eq!(
                repl.session_directory(),
                root.as_path(),
                "and a parent relative .cd walks back from the session directory"
            );
        }

        #[test]
        fn edge_change_directory_makes_load_resolve_there_and_pwd_is_distinct() {
            let dir = scratch_dir("cd-load");
            std::fs::write(dir.join("loaded-by-bare-name.rb"), "set from_cd to 68\n")
                .expect("the scratch file should be writable");

            let mut repl = Repl::new();
            let process = std::env::current_dir().expect("the process has a working directory");
            repl.change_directory(&dir.display().to_string())
                .expect("the scratch directory exists");

            assert_ne!(
                repl.session_directory(),
                process.as_path(),
                "the session directory is its own, not the process directory"
            );

            feed(&mut repl, &[":load loaded-by-bare-name.rb"]);
            assert_eq!(
                repl.lookup("from_cd").map(ToString::to_string),
                Some("68".to_string()),
                "a bare file name after .cd resolved in the session directory"
            );
            assert!(
                repl.directory_listing()
                    .expect("the session directory can be listed")
                    .contains(&"loaded-by-bare-name.rb".to_string()),
                ".ls lists that same directory, so what it shows and what :load                  resolves are one place"
            );
        }

        #[test]
        fn edge_shell_carries_unicode_through_unchanged() {
            let outcome = crate::repl::shell::run("printf 'héllo 😀'")
                .expect("the host has a shell to run it");
            assert_eq!(
                outcome.stdout, "héllo 😀",
                "the command's bytes are shown as the command wrote them"
            );
            assert_eq!(outcome.code, Some(0));
        }

        /// `.cd` keeps the path the user typed: entering a symlink must not
        /// silently rewrite the session directory to the link's target.
        #[test]
        fn edge_change_directory_keeps_the_symlink_path_the_user_entered() {
            let root = scratch_dir("cd-symlink")
                .canonicalize()
                .expect("the scratch directory should exist");
            let target = root.join("target");
            std::fs::create_dir_all(&target).expect("the link target should be creatable");
            let link = root.join("link");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&target, &link)
                .expect("the scratch symlink should be creatable");

            let mut repl = Repl::new();
            feed(&mut repl, &[&format!(".cd {}", link.display())]);

            assert_eq!(
                repl.session_directory(),
                link.as_path(),
                "the session stayed at the path the user typed"
            );
            assert_ne!(
                repl.session_directory(),
                target.as_path(),
                "rather than being rewritten to the link's target"
            );
        }

        #[test]
        fn edge_listing_marks_directories_with_the_completion_separator() {
            let dir = scratch_dir("ls");
            let _ = std::fs::remove_dir_all(dir.join("folder"));
            std::fs::create_dir(dir.join("folder"))
                .expect("the scratch folder should be creatable");
            std::fs::write(dir.join("file.txt"), "x").expect("the scratch file should be writable");

            let names =
                crate::repl::shell::listing(&dir).expect("the scratch directory can be listed");

            assert!(
                names.contains(&"folder/".to_string()),
                "a directory carries the same trailing separator completion offers: {names:?}"
            );
            assert!(
                names.contains(&"file.txt".to_string()),
                "and a file carries none: {names:?}"
            );
        }

        /// `.cd` moves TAB as well as `:load`: a path argument is completed
        /// against the place the session would read it from, not the process
        /// directory the editor started in.
        #[test]
        fn edge_path_completion_follows_the_session_directory_after_cd() {
            let dir = scratch_dir("cd-completion");
            std::fs::write(dir.join("only-here.rb"), "set here to 68\n")
                .expect("the scratch file should be writable");

            let mut repl = Repl::new();
            feed(&mut repl, &[&format!(".cd {}", dir.display())]);

            let (_, offered) = repl
                .path_completion(":load only-", ":load only-".len())
                .expect("the argument of :load is a path completion");

            assert!(
                offered.contains(&"only-here.rb".to_string()),
                "TAB offers the file where the session would load it: {offered:?}"
            );
            assert!(
                !offered.iter().any(|name| name == ":save" || name == "say"),
                "and it offers no language vocabulary in a filename argument: {offered:?}"
            );
        }

        /// A directory that does not exist offers nothing, rather than falling
        /// back to the process directory or failing with a panic.
        #[test]
        fn edge_path_completion_in_a_missing_directory_offers_nothing() {
            let dir = scratch_dir("cd-completion-missing");
            let mut repl = Repl::new();
            repl.change_directory(&dir.display().to_string())
                .expect("the scratch directory exists before it is removed");
            std::fs::remove_dir_all(&dir).expect("the scratch directory is removable");

            assert!(
                repl.path_completion(":load x", ":load x".len())
                    .expect("the argument of :load is a path completion")
                    .1
                    .is_empty(),
                "a session pointing at a missing directory completes nothing"
            );
        }

        /// `.cd` to a regular file is refused by name and leaves the session
        /// where it was, rather than storing a path no file argument can read.
        #[test]
        fn edge_change_directory_refuses_a_regular_file_and_names_it() {
            let dir = scratch_dir("cd-file");
            let file = dir.join("not-a-directory.txt");
            std::fs::write(&file, "x").expect("the scratch file should be writable");

            let mut repl = Repl::new();
            let before = repl.session_directory().to_path_buf();
            let result = repl.change_directory(&file.display().to_string());

            assert!(result.is_err(), "a regular file is not a directory");
            assert!(
                result
                    .expect_err("the refusal is an error, not a silent move")
                    .contains("not-a-directory.txt"),
                "the refusal names the file it could not enter"
            );
            assert_eq!(
                repl.session_directory(),
                before,
                "and the session directory is unchanged"
            );
        }
    }

    /// `.env`, `.types`, `.dir` and `.typehints` describe the live session.
    ///
    /// Every assertion builds state first and then reads the listing back, so a
    /// command that returned a hardcoded picture of some other session cannot
    /// pass: the shape of the answer is fixed, its contents are not.
    mod environment_map {
        use super::{feed, Repl};
        use crate::repl::commands::ReplCommand;
        use crate::value::Value;

        /// The rows of one labelled section of `.env`, without their indent.
        ///
        /// A section header is indented two spaces and its rows four, so the
        /// split is structural rather than a search for a word that could also
        /// occur inside a value.
        fn section(lines: &[String], name: &str) -> Vec<String> {
            let mut rows = Vec::new();
            let mut inside = false;
            for line in lines {
                let header = line.starts_with("  ") && !line.starts_with("    ");
                if header {
                    inside = line.trim() == format!("{}:", name);
                    continue;
                }
                if inside {
                    rows.push(line.trim().to_string());
                }
            }
            rows
        }

        /// Drops a value built as a chain of one-element lists without
        /// recursing, so the test's own cleanup cannot overflow the stack the
        /// behaviour under test is about.
        fn drop_nested(mut value: Value) {
            while let crate::value::ValueKind::List(mut items) = value.into_kind() {
                let Some(next) = items.pop_last() else {
                    break;
                };
                value = next;
            }
        }

        #[test]
        fn the_environment_commands_parse() {
            assert_eq!(ReplCommand::parse(".env"), ReplCommand::Env);
            assert_eq!(ReplCommand::parse(":environment"), ReplCommand::Env);
            assert_eq!(ReplCommand::parse(".types"), ReplCommand::Types);
            assert_eq!(ReplCommand::parse(".typehints"), ReplCommand::Typehints);
            assert_eq!(
                ReplCommand::parse(".dir r"),
                ReplCommand::Dir("r".to_string())
            );
            assert_eq!(
                ReplCommand::parse(".dir"),
                ReplCommand::MissingArgument {
                    command: "dir",
                    usage: "<expression>"
                },
                "a bare .dir says what it needs rather than asking about nothing"
            );
        }

        #[test]
        fn environment_has_session_import_and_builtin_sections() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = Repl::new();
                feed(&mut repl, &["set greeting to \"hi\"", "import MathUtils"]);

                let lines = repl.environment_lines();

                let session = section(&lines, "session");
                assert!(
                    session.iter().any(|row| row == "greeting = hi (text)"),
                    "the session's own binding is in the session section: {session:?}"
                );

                let imports = section(&lines, "imports");
                assert!(
                    imports.iter().any(|row| row == "MathUtils"),
                    "the imported module names itself: {imports:?}"
                );
                assert!(
                    imports
                        .iter()
                        .any(|row| row.starts_with("MathUtils.circle_area (function)")),
                    "and its published members are under it: {imports:?}"
                );
                assert!(
                    imports.iter().any(|row| row == "MathUtils.PI (number)"),
                    "a published constant is a member too: {imports:?}"
                );
                assert!(
                    imports.iter().any(|row| row == "MathUtils.TAU (number)"),
                    "and so is every other constant it publishes: {imports:?}"
                );

                let builtins = section(&lines, "builtins");
                assert!(
                    builtins.iter().any(|row| row == "abs (builtin)"),
                    "the builtins section is read from the registry: {builtins:?}"
                );
            }
            crate::value::collect_cycles();
        }

        /// Two modules whose names share a prefix are two modules. The members
        /// under `alpha` are the ones `alpha` declares, not every qualified
        /// name that happens to start with `alpha_`.
        #[test]
        fn edge_an_import_lists_only_its_own_members_across_prefix_overlap() {
            let _serial = crate::value::cycle_test_lock();
            let mut repl = Repl::new();
            feed(
                &mut repl,
                &[
                    "module alpha",
                    "    to one()",
                    "        give back 1",
                    "    end",
                    "    export all",
                    "end",
                    "module alpha_beta",
                    "    to two()",
                    "        give back 2",
                    "    end",
                    "    export all",
                    "end",
                ],
            );

            let imports = section(&repl.environment_lines(), "imports");
            assert!(
                imports.iter().any(|row| row == "alpha.one (function)"),
                "alpha lists what it published: {imports:?}"
            );
            assert!(
                imports.iter().any(|row| row == "alpha_beta.two (function)"),
                "and alpha_beta lists what it published: {imports:?}"
            );
            assert!(
                !imports.iter().any(|row| row == "alpha.beta_two (function)"),
                "a module boundary is not a string prefix: {imports:?}"
            );
        }

        /// An import that finds the name already bound does not take it over,
        /// so the user's value is what the session section has to show.
        #[test]
        fn edge_a_session_binding_that_shadows_an_import_stays_visible() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set files to \"mine\"", "import files"]);

            let lines = repl.environment_lines();
            let session = section(&lines, "session");
            assert!(
                session.iter().any(|row| row == "files = mine (text)"),
                "the user's binding is not hidden by the import: {session:?}"
            );
            let imports = section(&lines, "imports");
            assert!(
                imports.iter().any(|row| row == "files"),
                "while the import still names the module: {imports:?}"
            );
        }

        #[test]
        fn edge_environment_on_a_fresh_session_names_empty_sections() {
            let repl = Repl::new();
            let lines = repl.environment_lines();

            assert_eq!(
                section(&lines, "session"),
                vec!["(none)".to_string()],
                "a fresh session names the empty session section: {lines:?}"
            );
            assert_eq!(
                section(&lines, "imports"),
                vec!["(none)".to_string()],
                "and names the empty imports section too: {lines:?}"
            );
            assert!(
                !section(&lines, "builtins").is_empty(),
                "while the builtins section is present and populated: {lines:?}"
            );
        }

        #[test]
        fn edge_importing_does_not_duplicate_session_rows() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 1"]);
            let before = section(&repl.environment_lines(), "session");

            feed(&mut repl, &["import files"]);
            let after = section(&repl.environment_lines(), "session");

            assert_eq!(
                before, after,
                "importing a module adds an imports section, not a second session row"
            );
            assert_eq!(
                after.iter().filter(|row| row.starts_with("x = ")).count(),
                1,
                "the session variable is still there exactly once: {after:?}"
            );
            assert!(
                !section(&repl.environment_lines(), "imports").is_empty(),
                "and the import is what changed"
            );
        }

        #[test]
        fn types_names_the_record_shape_and_dir_lists_its_fields() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set r to {a: 1, b: \"x\"}"]);

            let types = repl.types_lines();
            assert!(
                types.iter().any(|line| line.trim() == "record {a, b}"),
                "the record's shape names its fields in order: {types:?}"
            );

            let dir = repl.dir_answer("r").expect("r is a value to describe");
            assert!(
                dir.iter().any(|line| line == "kind: record"),
                "the kind is shown: {dir:?}"
            );
            assert!(
                dir.iter().any(|line| line == "  a: number = 1"),
                "the first field is shown with its kind and value: {dir:?}"
            );
            assert!(
                dir.iter().any(|line| line == "  b: text = x"),
                "and so is the second: {dir:?}"
            );
            assert!(
                dir.iter().any(|line| line == "methods:"),
                "a record still has a methods section, empty: {dir:?}"
            );
        }

        #[test]
        fn edge_dir_on_a_non_record_omits_the_fields_section() {
            let mut repl = Repl::new();
            let dir = repl
                .dir_answer("1 + 1")
                .expect("an expression evaluates to a value");

            assert!(
                dir.iter().any(|line| line == "kind: number"),
                "the kind is still shown: {dir:?}"
            );
            assert!(
                !dir.iter().any(|line| line == "fields:"),
                "there are no fields, so there is no fields section: {dir:?}"
            );
            assert!(
                dir.iter().any(|line| line == "methods:"),
                "and the methods section is still named: {dir:?}"
            );
        }

        #[test]
        fn edge_dir_refuses_a_statement_rather_than_describing_it() {
            let mut repl = Repl::new();
            let refusal = repl
                .dir_answer("say \"hi\"")
                .expect_err("a statement is not a value to describe");

            assert!(
                refusal.contains(".dir") && refusal.contains("say"),
                "the refusal names the command and the keyword it was handed: {refusal}"
            );
        }

        #[test]
        fn typehints_track_a_rebinding_to_another_type() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set n to 1"]);
            let before = repl.typehint_lines();
            assert!(
                before.iter().any(|line| line == "  n: number"),
                "the binding's type is listed: {before:?}"
            );

            feed(&mut repl, &["set n to \"one\""]);
            let after = repl.typehint_lines();
            assert!(
                after.iter().any(|line| line == "  n: text"),
                "rebinding updates the row: {after:?}"
            );
            assert!(
                !after.iter().any(|line| line == "  n: number"),
                "the old type is not left behind: {after:?}"
            );
        }

        #[test]
        fn edge_types_with_no_records_bound_is_named_empty() {
            let repl = Repl::new();
            assert_eq!(
                repl.types_lines(),
                vec!["types:".to_string(), "  (none)".to_string()],
                "a session with no shapes names the empty listing"
            );
        }

        /// `.types` walks a list with its own worklist, so a session can nest
        /// one deeper than the call stack and still read the listing back.
        #[test]
        fn edge_types_walks_a_list_deeper_than_the_call_stack() {
            let mut repl = Repl::new();
            let mut value = Value::Number(1.0);
            for _ in 0..100_000 {
                value = Value::list(vec![value]);
            }
            repl.variables.insert("deep".to_string(), value);

            let types = repl.types_lines();
            assert_eq!(
                types,
                vec!["types:".to_string(), "  (none)".to_string()],
                "a deep list of numbers holds no shapes, and reading it does not overflow: {types:?}"
            );

            drop_nested(
                repl.variables
                    .remove("deep")
                    .expect("the deep value is still bound"),
            );
        }

        #[test]
        fn edge_types_renders_a_hundred_field_record_completely() {
            let mut repl = Repl::new();
            let fields: Vec<String> = (0..100).map(|i| format!("f{}: {}", i, i)).collect();
            let program = format!("set big to {{{}}}", fields.join(", "));
            feed(&mut repl, &[&program]);

            let types = repl.types_lines();
            let shape = types
                .iter()
                .find(|line| line.starts_with("  record {"))
                .expect("the record shape is listed");
            assert!(
                !shape.contains("...") && !shape.contains("more"),
                "nothing is truncated without notice: {shape}"
            );
            for i in 0..100 {
                assert!(
                    shape.contains(&format!("f{}", i)),
                    "field f{} is in the shape: {shape}",
                    i
                );
            }
        }

        #[test]
        fn edge_dir_on_an_object_shows_its_type_fields_and_methods() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = Repl::new();
                feed(
                    &mut repl,
                    &[
                        "object Counter",
                        "    has count default 0",
                        "    to bump()",
                        "        set this.count to this.count + 1",
                        "    end",
                        "end",
                        "set c to Counter",
                    ],
                );

                let dir = repl
                    .dir_answer("Counter")
                    .expect("Counter is an object value");
                assert!(
                    dir.iter().any(|line| line == "kind: object"),
                    "the value's kind is object: {dir:?}"
                );
                assert!(
                    dir.iter().any(|line| line == "type: Counter"),
                    "its declared type is named: {dir:?}"
                );
                assert!(
                    dir.iter().any(|line| line == "  count: number = 0"),
                    "its field is shown with kind and value: {dir:?}"
                );
                assert!(
                    dir.iter().any(|line| line == "  bump"),
                    "and its method is listed: {dir:?}"
                );
                assert_eq!(
                    repl.lookup("Counter").map(Value::type_name),
                    Some("record"),
                    "describing the object did not change it"
                );
            }
            crate::value::collect_cycles();
        }

        #[test]
        fn edge_dir_recognises_an_object_instance_bound_to_another_name() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = Repl::new();
                feed(
                    &mut repl,
                    &[
                        "object Counter",
                        "    has count default 0",
                        "    to bump()",
                        "        set this.count to this.count + 1",
                        "    end",
                        "end",
                        "set c to Counter",
                    ],
                );

                let dir = repl
                    .dir_answer("c")
                    .expect("a copy of an object is still a value to describe");
                assert!(
                    dir.iter().any(|line| line == "kind: object"),
                    "the instance is recognised by its shape, not its binding name: {dir:?}"
                );
                assert!(
                    dir.iter().any(|line| line == "type: Counter"),
                    "the declared type is recovered from the shape: {dir:?}"
                );
                assert!(
                    dir.iter().any(|line| line == "  count: number = 0"),
                    "its field is still shown: {dir:?}"
                );
                assert!(
                    dir.iter().any(|line| line == "  bump"),
                    "and its methods are not lost with the binding name: {dir:?}"
                );
            }
            crate::value::collect_cycles();
        }

        #[test]
        fn edge_dir_recognises_an_object_returned_by_an_expression() {
            let _serial = crate::value::cycle_test_lock();
            let mut repl = Repl::new();
            feed(
                &mut repl,
                &[
                    "object Counter",
                    "    has count default 0",
                    "    to bump()",
                    "        set this.count to this.count + 1",
                    "    end",
                    "end",
                    "to make_counter()",
                    "    give back Counter",
                    "end",
                ],
            );

            let dir = repl
                .dir_answer("make_counter()")
                .expect("a call result is a value to describe");
            assert!(
                dir.iter().any(|line| line == "kind: object"),
                "a shape is recognised wherever the value came from: {dir:?}"
            );
            assert!(
                dir.iter().any(|line| line == "type: Counter"),
                "the type comes from the value, not the expression text: {dir:?}"
            );
            assert!(
                dir.iter().any(|line| line == "  bump"),
                "and its methods are listed: {dir:?}"
            );
        }

        #[test]
        fn edge_types_shows_a_rebound_object_name_by_its_actual_shape() {
            let _serial = crate::value::cycle_test_lock();
            let mut repl = Repl::new();
            feed(
                &mut repl,
                &[
                    "object Counter",
                    "    has count default 0",
                    "end",
                    "set Counter to {other: 1}",
                ],
            );

            let types = repl.types_lines();
            assert!(
                types.iter().any(|line| line.trim() == "record {other}"),
                "the rebound value's actual shape is listed: {types:?}"
            );
            assert!(
                types
                    .iter()
                    .any(|line| line.trim() == "object Counter {count}"),
                "the declared type is still a shape in the session: {types:?}"
            );
        }

        #[test]
        fn edge_typehints_omits_imported_module_placeholders() {
            let mut repl = Repl::new();
            feed(&mut repl, &["set x to 1", "import files"]);

            let hints = repl.typehint_lines();
            assert!(
                hints.iter().any(|line| line == "  x: number"),
                "a real session binding is listed: {hints:?}"
            );
            assert!(
                !hints.iter().any(|line| line == "  files: nothing"),
                "an import's Nothing placeholder is not a user binding: {hints:?}"
            );
        }

        #[test]
        fn edge_fiber_handle_inspection_does_not_leak_the_marker_name() {
            let _serial = crate::value::cycle_test_lock();
            {
                let lines = &[
                    "set f to fiber.spawn(to () give back 1 end)",
                    "set marker to f.__fiber_handle",
                ];
                let mut first = Repl::new();
                let mut second = Repl::new();
                feed(&mut first, lines);
                feed(&mut second, lines);

                let first_dir = first
                    .dir_answer("marker")
                    .expect("the marker is a value to describe");
                let second_dir = second
                    .dir_answer("marker")
                    .expect("the marker is a value to describe");
                assert_eq!(
                    first_dir, second_dir,
                    "two sessions must describe a fiber marker identically"
                );
                assert!(
                    first_dir.iter().any(|line| line == "kind: object"),
                    "the marker is still an object: {first_dir:?}"
                );
                assert!(
                    first_dir
                        .iter()
                        .all(|line| line != "type: __fiber_handle_marker"),
                    "the internal marker tag is not a user-facing type: {first_dir:?}"
                );
                assert!(
                    first_dir
                        .iter()
                        .all(|line| !line.contains("__fiber_handle_marker")),
                    "the marker name must not appear in .dir: {first_dir:?}"
                );

                let first_types = first.types_lines();
                let second_types = second.types_lines();
                assert_eq!(
                    first_types, second_types,
                    "two sessions must list the same shapes for a fiber handle"
                );
                assert!(
                    first_types
                        .iter()
                        .all(|line| !line.contains("__fiber_handle_marker")),
                    "the marker name must not appear in .types: {first_types:?}"
                );

                let first_mem = first.memory_answer();
                let second_mem = second.memory_answer();
                assert_eq!(
                    first_mem, second_mem,
                    "a handle's byte weight must not depend on the internal allocation tag"
                );
                assert!(
                    first_mem
                        .iter()
                        .all(|line| !line.contains("__fiber_handle_marker")),
                    "the marker name must not appear in .mem: {first_mem:?}"
                );
            }
            crate::value::collect_cycles();
        }
    }

    /// `:themes` and `:theme`: colour is now data the user can choose.
    mod themes {
        use super::{drive, feed, Repl, ScriptedSource};
        use crate::repl::editor::Line;
        use crate::repl::style::{Paint, Style, Theme};

        /// The listing names every shipped theme and draws its sample through
        /// the real painter, not from a literal list of SGR codes. A sample that
        /// only echoed the palette would keep looking right after the palette
        /// moved, which is exactly the drift this pins shut.
        #[test]
        fn themes_listing_names_every_theme_and_paints_each_sample() {
            let mut repl = Repl::new();
            repl.style = Style::forced(true);

            let lines = repl.theme_lines();
            let joined = lines.join("\n");
            for theme in Theme::ALL {
                assert!(
                    joined.contains(theme.name()),
                    "{:?} is shipped so :themes must list it: {joined}",
                    theme.name()
                );
                let sample = Style::themed(true, theme).paint(Paint::Prompt, "prompt");
                let line = lines
                    .iter()
                    .find(|line| line.contains(theme.name()))
                    .expect("the theme has a line");
                assert!(
                    line.contains(&sample),
                    "{:?}'s sample is painted by its own Style, got {line:?}",
                    theme.name()
                );
            }
            assert!(
                joined.contains(":theme <name>"),
                "the listing says how to switch: {joined}"
            );
        }

        /// A switch is written in place, so the very next paint uses the new
        /// palette. The no-colour theme is compared as bytes against a disabled
        /// style, which is the guarantee the whole colour module rests on.
        #[test]
        fn edge_theme_switch_is_immediate_and_no_colour_is_byte_identical() {
            let mut repl = Repl::new();
            repl.style = Style::forced(true);
            let dark_prompt = repl.style.paint(Paint::Prompt, "x");

            repl.set_theme("  LiGhT  ")
                .expect("light is a shipped theme");
            assert_eq!(repl.style.theme().name(), "light");
            assert_ne!(
                repl.style.paint(Paint::Prompt, "x"),
                dark_prompt,
                "the very next paint uses the light prompt colour"
            );

            repl.set_theme("none").expect("none is a shipped theme");
            let off = Style::forced(false);
            for role in Paint::ALL {
                assert_eq!(
                    repl.style.paint(role, "say \"hi\"").as_bytes(),
                    off.paint(role, "say \"hi\"").as_bytes(),
                    "{role:?} under no-colour must be byte-identical to colour off"
                );
            }
        }

        /// The switch is handed to the source that paints the prompt and the
        /// line being typed, on the next read. A `Style` updated only on the
        /// `Repl` would leave a real terminal painting the old palette until the
        /// session restarted.
        #[test]
        fn edge_a_theme_switch_reaches_the_live_line_source() {
            let mut repl = Repl::new();
            repl.style = Style::forced(true);
            let mut source = ScriptedSource::new(vec![
                Ok(Line::Text(":theme light".to_string())),
                Ok(Line::Eof),
            ]);

            drive(&mut repl, &mut source);

            assert_eq!(repl.style.theme().name(), "light");
            let handed = source
                .styles()
                .last()
                .expect("the read loop hands the source a style before every read");
            assert_eq!(
                handed.theme().name(),
                "light",
                "the source is given the palette the session switched to"
            );
            assert_eq!(
                *handed, repl.style,
                "and it is the whole style, not only the theme name"
            );
        }

        /// The theme card is the palette viewer: every named preset appears
        /// with a live sample of its own colours, including block swatches, so
        /// a user can see what a theme looks like before switching to it.
        #[test]
        fn edge_themes_card_lists_all_six_new_presets_with_swatches() {
            let new_presets = [
                "monokai",
                "dracula",
                "nord",
                "solarized-dark",
                "gruvbox",
                "sunset",
            ];
            let mut repl = Repl::new();
            repl.style = Style::forced(true);
            let lines = repl.theme_lines();
            let joined = lines.join("\n");
            for name in new_presets {
                let theme = Theme::resolve(name).expect("the preset is a shipped theme");
                let line = lines
                    .iter()
                    .find(|line| line.contains(name))
                    .unwrap_or_else(|| panic!("the theme card must list {name:?}: {joined}"));
                let swatches = line.matches('█').count();
                assert_eq!(
                    swatches,
                    Paint::ALL.len() * 4,
                    "{name:?} must draw a four-block swatch for each of its {} roles: {line:?}",
                    Paint::ALL.len()
                );
                for role in Paint::ALL {
                    let block = Style::themed(true, theme).paint(role, "████");
                    let label = Style::themed(true, theme).paint(role, role.label());
                    assert!(
                        line.contains(&format!("{block} {label}")),
                        "{name:?} must paint its {role:?} swatch and label with that role's own colour: {line:?}"
                    );
                    assert!(
                        line.contains(role.label()),
                        "{name:?} must label its {role:?} swatch: {line:?}"
                    );
                }
            }
        }

        /// When colour is off (as `NO_COLOR=1` produces), the swatch card must
        /// still list and label every preset but emit no escape sequences at
        /// all. A palette viewer that leaked colour into a plain pipeline would
        /// corrupt transcripts.
        #[test]
        fn edge_themes_swatch_card_emits_no_escapes_when_colour_is_off() {
            let mut repl = Repl::new();
            repl.style = Style::forced(false);
            let lines = repl.theme_lines();
            let joined = lines.join("\n");
            assert!(
                !joined.contains('\u{1b}'),
                "a colour-off theme card must be plain text"
            );
            assert!(joined.contains('█'), "the swatches are still labelled");
            for name in [
                "monokai",
                "dracula",
                "nord",
                "solarized-dark",
                "gruvbox",
                "sunset",
            ] {
                assert!(joined.contains(name), "the plain card still lists {name:?}");
                let theme = Theme::resolve(name).expect("the preset is a shipped theme");
                let line = lines
                    .iter()
                    .find(|line| line.contains(name))
                    .unwrap_or_else(|| panic!("the plain card must list {name:?}: {joined}"));
                for role in Paint::ALL {
                    let block = Style::themed(false, theme).paint(role, "████");
                    let label = Style::themed(false, theme).paint(role, role.label());
                    assert!(
                        line.contains(&format!("{block} {label}")),
                        "{name:?} must draw the plain {role:?} swatch and label: {line:?}"
                    );
                }
            }
        }

        /// Switching to a new preset repaints keyword, string and error roles
        /// immediately, and each theme keeps its own distinct palette.
        #[test]
        fn edge_switching_theme_updates_keyword_string_and_error_styles() {
            let mut repl = Repl::new();
            repl.style = Style::forced(true);

            let dark_keyword = repl.style.paint(Paint::Keyword, "if");
            let dark_string = repl.style.paint(Paint::Str, "\"hi\"");
            let dark_error = repl.style.paint(Paint::Error, "error");

            for name in [
                "monokai",
                "dracula",
                "nord",
                "solarized-dark",
                "gruvbox",
                "sunset",
            ] {
                repl.set_theme(name).expect("a shipped preset must switch");
                let theme = Theme::resolve(name).expect("the preset resolves");
                assert_eq!(
                    repl.style.paint(Paint::Keyword, "if"),
                    Style::themed(true, theme).paint(Paint::Keyword, "if"),
                    "{name} must repaint keywords with its own colour"
                );
                assert_eq!(
                    repl.style.paint(Paint::Str, "\"hi\""),
                    Style::themed(true, theme).paint(Paint::Str, "\"hi\""),
                    "{name} must repaint strings with its own colour"
                );
                assert_eq!(
                    repl.style.paint(Paint::Error, "error"),
                    Style::themed(true, theme).paint(Paint::Error, "error"),
                    "{name} must repaint errors with its own colour"
                );
            }

            repl.set_theme("monokai").expect("monokai switches");
            assert_ne!(
                repl.style.paint(Paint::Keyword, "if"),
                dark_keyword,
                "monokai's keyword colour differs from the default"
            );
            assert_ne!(
                repl.style.paint(Paint::Str, "\"hi\""),
                dark_string,
                "monokai's string colour differs from the default"
            );
            assert_ne!(
                repl.style.paint(Paint::Error, "error"),
                dark_error,
                "monokai's error colour differs from the default"
            );
        }

        /// A near-miss names the closest shipped theme so a typo is actionable,
        /// while the failure still lists every available name and leaves the
        /// current palette untouched.
        #[test]
        fn edge_unknown_theme_suggests_the_closest_preset_and_keeps_the_old_one() {
            let mut repl = Repl::new();
            repl.style = Style::forced(true);

            let error = repl
                .set_theme("monkai")
                .expect_err("a typo is still an error");
            assert!(
                error.contains("Did you mean 'monokai'?"),
                "a near-miss suggests monokai, got {error:?}"
            );

            let error = repl
                .set_theme("solarized")
                .expect_err("the unqualified name is still unknown");
            assert!(
                error.contains("Did you mean 'solarized-dark'?"),
                "solarized suggests solarized-dark, got {error:?}"
            );

            assert_eq!(
                repl.style.paint(Paint::Error, "e"),
                Style::forced(true).paint(Paint::Error, "e"),
                "a failed switch keeps the previous palette"
            );
        }

        /// An unknown name is reported with the names that would work, and the
        /// session is still usable: the failed switch changes neither the theme
        /// nor the ability of the next program to run and print.
        #[test]
        fn edge_unknown_theme_reports_names_and_leaves_session_usable() {
            let mut repl = Repl::new();
            repl.style = Style::forced(true);

            let error = repl
                .set_theme("solarized")
                .expect_err("solarized is not shipped");
            for theme in Theme::ALL {
                assert!(
                    error.contains(theme.name()),
                    "the error names every theme, got {error:?}"
                );
            }
            assert_eq!(
                repl.style.theme().name(),
                "dark",
                "a failed switch keeps the theme it had"
            );

            feed(
                &mut repl,
                &[
                    "set after_theme_failure to 1 + 1",
                    "say after_theme_failure",
                ],
            );
            assert!(
                repl.session_bindings()
                    .iter()
                    .any(|(name, value)| name == "after_theme_failure" && value.to_string() == "2"),
                "a following program still runs after a bad theme name"
            );
        }
    }

    mod last_value_and_session_labels {
        use super::{feed, scratch_file, Repl};
        use crate::repl::Engine;

        /// Asserts that `code` is refused because `$_` may be read but never
        /// bound, and that the refusal is the analyzer's own message at `line`.
        fn assert_refused_at(code: &str, line: usize) {
            let mut repl = Repl::new();
            let error = repl
                .execute_code(code)
                .expect_err("$_ may be read but never bound");
            let message = "AnalyzerError: '$_' is the session's last value and cannot be \
                           assigned or declared; it is a view of '_'.";
            assert!(
                error.contains(message),
                "the analyzer refuses the binding target with its own message: {error}"
            );
            assert!(
                error.contains(&format!("--> <session>:{line}:")),
                "the refusal points at line {line} of the session: {error}"
            );
        }

        #[test]
        fn last_value_is_usable_as_a_name() {
            let mut repl = Repl::new();

            let first = repl
                .execute_code("2 + 3")
                .expect("the value-producing line runs");
            assert_eq!(first.to_string(), "5", "premise: the line produced 5");

            let last = repl
                .execute_code("$_")
                .expect("$_ names the previous line's value");
            assert_eq!(
                last.to_string(),
                "5",
                "$_ is the 5 the line before produced"
            );
        }

        #[test]
        fn last_value_is_usable_as_a_name_on_the_bytecode_engine() {
            let mut repl = Repl::new();
            feed(&mut repl, &[".vm bytecode"]);
            assert_eq!(
                repl.engine(),
                Engine::Bytecode,
                "premise: the session is running on the bytecode engine"
            );

            let first = repl
                .execute_code("2 + 3")
                .expect("the value-producing line runs on the bytecode engine");
            assert_eq!(first.to_string(), "5", "premise: the line produced 5");

            let last = repl
                .execute_code("$_")
                .expect("$_ names the previous line's value on a fresh bytecode VM");
            assert_eq!(
                last.to_string(),
                "5",
                "$_ crosses from the session into the VM the bytecode engine builds"
            );
        }

        #[test]
        fn last_value_after_an_error_is_the_last_successful_value() {
            let mut repl = Repl::new();
            assert_eq!(
                repl.execute_code("6 * 7")
                    .expect("the value-producing line runs")
                    .to_string(),
                "42",
                "premise: the last success is 42"
            );

            assert!(
                repl.execute_code("say no_such_name").is_err(),
                "premise: the line fails"
            );

            assert_eq!(
                repl.execute_code("$_")
                    .expect("$_ survives the failed line")
                    .to_string(),
                "42",
                "$_ is the last SUCCESSFUL value, not the error"
            );
        }

        #[test]
        fn last_command_reports_the_same_value_as_the_name() {
            let mut repl = Repl::new();
            repl.execute_code("10 + 5")
                .expect("the value-producing line runs");

            let from_name = repl.execute_code("$_").expect("$_ is bound").to_string();
            assert_eq!(
                repl.last_result_line()
                    .expect("there is a last result to print"),
                format!("= {}", from_name),
                ":last prints exactly the value $_ resolves to"
            );
            assert!(
                repl.handle_command(":last"),
                ":last is dispatched rather than run as source"
            );
        }

        #[test]
        fn edge_first_line_last_value_is_a_named_error() {
            let mut repl = Repl::new();

            let error = repl
                .execute_code("$_")
                .expect_err("a first line has no previous value");
            assert!(
                error.contains("$_"),
                "the error names the name that had nothing: {error}"
            );
        }

        #[test]
        fn edge_first_line_last_value_is_a_named_error_on_the_bytecode_engine() {
            let mut repl = Repl::new();
            feed(&mut repl, &[".vm bytecode"]);
            assert_eq!(
                repl.engine(),
                Engine::Bytecode,
                "premise: the session is running on the bytecode engine"
            );

            let error = repl
                .execute_code("$_")
                .expect_err("a fresh bytecode session has no previous value");
            assert!(
                error.contains("$_"),
                "the bytecode path names the missing value: {error}"
            );
            assert!(
                !error.contains("panicked"),
                "the missing value is a named error, not a panic: {error}"
            );
            assert!(
                !error.contains("Nothing"),
                "the missing value is an error, not an echoed Nothing: {error}"
            );
        }

        #[test]
        fn edge_first_line_last_value_error_names_the_missing_condition() {
            let mut repl = Repl::new();

            let error = repl
                .execute_code("$_")
                .expect_err("a first line has no previous value");
            assert!(
                error.contains("$_"),
                "the error names the alias that had nothing: {error}"
            );
            assert!(
                error.contains("no last result yet"),
                "the error names the condition rather than only the name: {error}"
            );
            assert!(
                !error.contains("Unknown variable"),
                "a missing last result is its own condition, not an unknown name: {error}"
            );
        }

        #[test]
        fn edge_last_value_error_is_the_same_condition_on_the_bytecode_engine() {
            let mut repl = Repl::new();
            feed(&mut repl, &[".vm bytecode"]);
            assert_eq!(
                repl.engine(),
                Engine::Bytecode,
                "premise: the session is running on the bytecode engine"
            );

            let error = repl
                .execute_code("$_")
                .expect_err("a fresh bytecode session has no previous value");
            assert!(
                error.contains("no last result yet"),
                "the bytecode path names the same condition as the walker: {error}"
            );
            assert!(
                !error.contains("Unknown variable"),
                "the bytecode path does not report the alias as merely unknown: {error}"
            );
        }

        #[test]
        fn last_value_stays_missing_after_only_a_failed_line() {
            let mut repl = Repl::new();
            assert!(
                repl.execute_code("say no_such_name").is_err(),
                "premise: the line failed and produced no value"
            );

            let error = repl
                .execute_code("$_")
                .expect_err("a failure is not a last successful value");
            assert!(
                error.contains("no last result yet"),
                "the failed line did not become the last value: {error}"
            );
        }

        #[test]
        fn edge_last_value_after_only_a_nothing_line_is_a_named_error() {
            let mut repl = Repl::new();
            repl.execute_code("set x to 1")
                .expect("a `set` is a successful line");
            assert!(
                repl.lookup("_").is_none(),
                "a line that produced nothing did not produce a last value"
            );

            let error = repl
                .execute_code("$_")
                .expect_err("there is still no last value");
            assert!(
                error.contains("$_"),
                "the error names the missing value: {error}"
            );
        }

        #[test]
        fn edge_last_before_any_success_raises_a_named_error() {
            let repl = Repl::new();

            let error = repl
                .last_result_line()
                .expect_err("a fresh session has nothing to print");
            assert!(
                error.contains("no last result"),
                "the error names the condition rather than printing nothing: {error}"
            );
        }

        #[test]
        fn edge_labels_are_listed_once_in_first_use_order() {
            let mut repl = Repl::new();
            assert!(repl.handle_command(":session alpha"));
            assert!(repl.handle_command(":session beta"));
            assert!(
                repl.handle_command(":session alpha"),
                "naming the same sitting twice is not an error"
            );

            let listing = repl.checkpoint_listing();
            let alpha = listing.find("  alpha\n").expect("alpha is listed");
            let beta = listing.find("  beta\n").expect("beta is listed");
            assert!(alpha < beta, "first use order is kept: {listing}");
            assert_eq!(
                listing.matches("  alpha\n").count(),
                1,
                "a repeated label is one label: {listing}"
            );
            assert!(
                listing.contains("No checkpoints in this session."),
                "the checkpoint half still says it is empty: {listing}"
            );
            assert!(repl.handle_command(":sessions"));
        }

        #[test]
        fn edge_labels_and_checkpoints_are_two_separated_sections() {
            let mut repl = Repl::new();
            assert!(repl.handle_command(":session alpha"));
            assert!(repl.handle_command(".checkpoint first"));

            let listing = repl.checkpoint_listing();
            assert_eq!(
                listing,
                "Session labels:\n  alpha\n\nCheckpoints:\n  * first",
                "the label and checkpoint sections each keep their heading, with a blank line between them"
            );
        }

        #[test]
        fn edge_a_label_keeps_spaces_and_command_characters() {
            let mut repl = Repl::new();

            assert!(
                repl.handle_command(":session monday morning: bug #42"),
                "a label is the whole remainder, not one command word"
            );

            let listing = repl.checkpoint_listing();
            assert!(
                listing.contains("  monday morning: bug #42\n"),
                "the label is kept whole: {listing}"
            );
        }

        #[test]
        fn edge_a_session_label_cannot_be_empty() {
            let mut repl = Repl::new();

            assert!(
                repl.handle_command(":session   "),
                "a session command with no name is still dispatched as a command"
            );
            assert!(
                repl.checkpoint_listing()
                    .starts_with("No checkpoints in this session."),
                "the refused label left the listing untouched"
            );
        }

        #[test]
        fn labelling_a_session_does_not_change_a_program() {
            let mut repl = Repl::new();
            let before = repl
                .execute_code("(2 + 3) * 4")
                .expect("the program runs before the label")
                .to_string();
            assert_eq!(before, "20", "premise: the program produced 20");

            assert!(repl.handle_command(":session labelled"));

            let after = repl
                .execute_code("(2 + 3) * 4")
                .expect("the identical program runs after the label")
                .to_string();
            assert_eq!(
                after, before,
                "a label is metadata, not a change to what a program computes"
            );
        }

        #[test]
        fn last_value_alias_is_not_listed_as_a_second_session_binding() {
            let mut repl = Repl::new();
            repl.execute_code("2 + 3")
                .expect("the value-producing line runs");

            let lines = repl
                .variable_lines()
                .expect("the session holds the last result");
            assert!(
                lines.iter().any(|line| line == "  _ = 5"),
                "the last result is still listed under `_`: {lines:?}"
            );
            assert!(
                !lines.iter().any(|line| line.starts_with("  $_ = ")),
                "$_ is a view of `_`, not a second row in :vars: {lines:?}"
            );
        }

        #[test]
        fn edge_a_session_label_survives_a_reset_that_forgets_bindings_and_checkpoints() {
            let mut repl = Repl::new();
            repl.execute_code("set before_reset to 1")
                .expect("the binding line runs");
            assert!(repl.handle_command(":session keeps_its_name"));
            assert!(repl.handle_command(".checkpoint before_reset"));

            assert!(repl.handle_command(":reset"));

            assert!(
                repl.lookup("before_reset").is_none(),
                "the reset forgot the binding"
            );
            let listing = repl.checkpoint_listing();
            assert!(
                listing.contains("No checkpoints in this session."),
                "the reset forgot the checkpoint: {listing}"
            );
            assert!(
                listing.contains("  keeps_its_name\n"),
                "the label names the sitting and survives the reset: {listing}"
            );
        }

        #[test]
        fn the_existing_underscore_binding_is_unchanged() {
            let mut repl = Repl::new();
            repl.execute_code("2 + 3")
                .expect("the value-producing line runs");

            assert_eq!(
                repl.lookup("_").map(ToString::to_string),
                Some("5".to_string()),
                "_ still holds the last value exactly as before"
            );
            assert!(
                repl.execute_code("_").is_err(),
                "_ is still a binding the session shows, not a program name"
            );
        }

        /// A line can reassign a name the session already bound, but `_` is the
        /// session's own binding and `$_` is derived from it. Allowing the write
        /// would let the VM's `_` answer 99 while `$_` and `:last` still answer
        /// the last result, so the write is refused and all three stay equal.
        #[test]
        fn the_underscore_binding_cannot_be_reassigned_out_from_under_the_alias() {
            let mut repl = Repl::new();
            repl.execute_code("2 + 3")
                .expect("the value-producing line runs");

            let error = repl
                .execute_code("set _ to 99")
                .expect_err("a line may not rebind the session's `_`");
            assert!(
                error.contains("'_' is the session's last value"),
                "the refusal names the binding it protects: {error}"
            );

            assert_eq!(
                repl.lookup("_").map(ToString::to_string),
                Some("5".to_string()),
                "the refused write left `_` holding the last result"
            );
            assert_eq!(
                repl.execute_code("$_").expect("$_ still reads").to_string(),
                "5",
                "the alias did not drift from `_`"
            );
            assert_eq!(
                repl.last_result_line()
                    .expect("there is still a last result"),
                "= 5",
                ":last agrees with both names"
            );
        }

        #[test]
        fn last_value_composes_in_a_following_expression() {
            let mut repl = Repl::new();
            repl.execute_code("2 + 3")
                .expect("the value-producing line runs");

            let doubled = repl
                .execute_code("$_ * 2")
                .expect("$_ is a value, not only a line of its own");
            assert_eq!(
                doubled.to_string(),
                "10",
                "$_ carries 5 into the next expression"
            );
        }

        #[test]
        fn declaring_last_value_is_refused_so_it_stays_a_view_of_underscore() {
            let mut repl = Repl::new();
            repl.execute_code("2 + 3")
                .expect("the value-producing line runs");

            let message = "AnalyzerError: '$_' is the session's last value and cannot be \
                           assigned or declared; it is a view of '_'.";

            let function_error = repl
                .execute_code("to $_()\n    give back 1\nend")
                .expect_err("$_ is not a name a function may declare");
            assert!(
                function_error.contains(message),
                "the refusal names the alias it protects: {function_error}"
            );
            assert!(
                function_error.contains("--> <session>:1:"),
                "the refusal points at the declaration's line: {function_error}"
            );

            let assignment_error = repl
                .execute_code("set $_ to 99")
                .expect_err("$_ is not a name a line may assign");
            assert!(
                assignment_error.contains(message),
                "the refusal names the alias it protects: {assignment_error}"
            );
            assert!(
                assignment_error.contains("--> <session>:1:"),
                "the refusal points at the assignment's line: {assignment_error}"
            );

            assert_eq!(
                repl.execute_code("$_").expect("$_ still reads").to_string(),
                "5",
                "a refused declaration did not shadow the last value"
            );
            assert_eq!(
                repl.lookup("_").map(ToString::to_string),
                Some("5".to_string()),
                "and `_` still holds the same value"
            );
        }

        #[test]
        fn constant_last_value_is_refused() {
            assert_refused_at("constant $_ to 1", 1);
        }

        #[test]
        fn for_each_last_value_is_refused() {
            assert_refused_at("for each $_ in [1]\n    say 1\nend", 1);
        }

        #[test]
        fn for_range_last_value_is_refused() {
            assert_refused_at("for each $_ from 1 to 2\n    say 1\nend", 1);
        }

        #[test]
        fn multiple_assignment_last_value_is_refused() {
            assert_refused_at("set $_, other to 1, 2", 1);
        }

        #[test]
        fn object_last_value_is_refused() {
            assert_refused_at("object $_\nend", 1);
        }

        #[test]
        fn catch_last_value_is_refused() {
            assert_refused_at("try\n    say 1\ncatch error $_\n    say 1\nend", 1);
        }

        #[test]
        fn import_name_last_value_is_refused() {
            assert_refused_at("import $_", 1);
        }

        #[test]
        fn import_alias_last_value_is_refused() {
            assert_refused_at("import json as $_", 1);
        }

        #[test]
        fn module_last_value_is_refused() {
            assert_refused_at("module $_\nend", 1);
        }

        #[test]
        fn function_parameter_last_value_is_refused() {
            assert_refused_at("to f($_)\n    give back 1\nend", 1);
        }

        #[test]
        fn function_literal_parameter_last_value_is_refused() {
            assert_refused_at("set f to to ($_)\n    give back 1\nend", 1);
        }

        #[test]
        fn method_name_last_value_is_refused_inside_an_object() {
            assert_refused_at(
                "object O\n    to $_()\n        give back 1\n    end\nend",
                2,
            );
        }

        #[test]
        fn method_parameter_last_value_is_refused_inside_an_object() {
            assert_refused_at(
                "object O\n    to m($_)\n        give back 1\n    end\nend",
                2,
            );
        }

        #[test]
        fn field_name_last_value_is_refused_inside_an_object() {
            assert_refused_at("object O\n    has $_\nend", 2);
        }

        #[test]
        fn state_restores_keep_the_last_value_alias_equal_to_underscore() {
            let mut repl = Repl::new();
            repl.execute_code("2 + 3")
                .expect("the first value-producing line runs");
            repl.create_checkpoint("five")
                .expect("a checkpoint of the five is made");
            repl.execute_code("10 + 20")
                .expect("the second value-producing line runs");
            assert_eq!(
                repl.execute_code("$_").expect("$_ reads").to_string(),
                "30",
                "premise: the alias names the newer value"
            );

            repl.undo_binding().expect("the second value is undoable");
            assert_eq!(
                repl.execute_code("$_")
                    .expect("$_ reads after undo")
                    .to_string(),
                "5",
                "undo steps the alias back with `_`"
            );

            repl.redo_binding().expect("the undone value is redoable");
            assert_eq!(
                repl.execute_code("$_")
                    .expect("$_ reads after redo")
                    .to_string(),
                "30",
                "redo steps the alias forward with `_`"
            );

            repl.restore_checkpoint("five")
                .expect("the five checkpoint is restorable");
            assert_eq!(
                repl.execute_code("$_")
                    .expect("$_ reads after a checkpoint restore")
                    .to_string(),
                "5",
                "a checkpoint restore re-points the alias at the restored `_`"
            );

            repl.reset_session();
            assert!(
                repl.execute_code("$_").is_err(),
                "a reset forgets the last value, and the alias with it"
            );

            let path = scratch_file("last-value-load", "40 + 2\n");
            assert!(
                repl.handle_command(&format!(":load {}", path.display())),
                "load is a command"
            );
            assert_eq!(
                repl.execute_code("$_")
                    .expect("$_ reads after loading a file")
                    .to_string(),
                "42",
                "a loaded file's last value owns the alias too"
            );
            let _ = std::fs::remove_file(&path);
        }

        #[test]
        fn edge_a_unicode_session_label_is_kept_whole() {
            let mut repl = Repl::new();
            let label = "münchen 🐛 مراجعة";

            assert!(
                repl.handle_command(&format!(":session {label}")),
                "a unicode label is still a command"
            );

            let listing = repl.checkpoint_listing();
            assert!(
                listing.contains(&format!("  {label}\n")),
                "the label is stored as written, not transcoded: {listing}"
            );
        }

        #[test]
        fn edge_session_labels_stop_at_their_capacity() {
            let mut repl = Repl::new();
            for index in 0..crate::repl::MAX_SESSION_LABELS {
                repl.label_session(&format!("sitting {index}"))
                    .expect("a label inside the cap is accepted");
            }

            let refused = repl.label_session("one too many");
            assert!(
                refused.is_err(),
                "a new label past the cap is refused rather than growing the list"
            );
            let listing = repl.checkpoint_listing();
            assert!(
                !listing.contains("  one too many\n"),
                "the refused label was not recorded: {listing}"
            );
            assert!(
                listing.contains("  sitting 0\n"),
                "the labels already recorded are kept: {listing}"
            );
            assert!(
                repl.label_session("sitting 0").is_ok(),
                "naming an existing sitting again adds nothing, so it still works at the cap"
            );
        }

        #[test]
        fn edge_session_label_capacity_is_a_named_error() {
            let mut repl = Repl::new();
            for index in 0..crate::repl::MAX_SESSION_LABELS {
                repl.label_session(&format!("sitting {index}"))
                    .expect("a label inside the cap is accepted");
            }

            let error = repl
                .label_session("overflow")
                .expect_err("a label past the cap is an error");
            assert!(
                error.contains("maximum") && error.contains("labels"),
                "the error names the condition it hit: {error}"
            );
        }

        #[test]
        fn edge_a_session_label_with_a_newline_is_refused() {
            let mut repl = Repl::new();

            let refused = repl.label_session("monday\nSession labels:\n  forged");
            assert!(
                refused.is_err(),
                "a label that spans lines would forge rows in the listing, so it is refused"
            );
            let error = refused.expect_err("the label was refused");
            assert!(
                error.contains("control"),
                "the error names the condition it hit: {error}"
            );

            let listing = repl.checkpoint_listing();
            assert!(
                !listing.contains("forged"),
                "the refused label never reached the listing: {listing}"
            );
        }

        #[test]
        fn edge_a_session_label_with_a_bidi_control_is_refused() {
            let mut repl = Repl::new();

            for label in [
                "safe\u{202E}gnp.exe",
                "alpha\u{2066}beta\u{2069}",
                "left\u{200E}right",
            ] {
                let refused = repl.label_session(label);
                assert!(
                    refused.is_err(),
                    "a label with a bidirectional control can reorder the listing, so it is refused"
                );
                let error = refused.expect_err("the bidi label was refused");
                assert!(
                    error.contains("control"),
                    "the error names the condition it hit: {error}"
                );
            }

            let listing = repl.checkpoint_listing();
            assert!(
                listing.starts_with("No checkpoints in this session."),
                "no refused label reached the listing: {listing}"
            );
        }

        #[test]
        fn edge_a_whitespace_only_session_label_is_refused() {
            let mut repl = Repl::new();

            let refused = repl.label_session(" \t \n ");
            assert!(
                refused.is_err(),
                "a label made only of whitespace names nothing"
            );
            let error = refused.expect_err("the whitespace-only label was refused");
            assert!(
                error.contains("needs a name"),
                "the error says the name is missing: {error}"
            );
        }

        /// Zero-width characters are not control characters and `trim` does not
        /// remove them, so a label made only of them would pass both checks and
        /// draw as a blank row. The visible-width check refuses it.
        #[test]
        fn edge_a_zero_width_only_session_label_is_refused() {
            let mut repl = Repl::new();

            let refused = repl.label_session("\u{200B}\u{200C}\u{2060}");
            assert!(refused.is_err(), "a label that draws nothing names nothing");
            let error = refused.expect_err("the invisible label was refused");
            assert!(
                error.contains("visible"),
                "the error says what the label is missing: {error}"
            );

            let listing = repl.checkpoint_listing();
            assert!(
                listing.starts_with("No checkpoints in this session."),
                "the refused label never reached the listing: {listing}"
            );
        }

        #[test]
        fn edge_a_session_label_is_trimmed_at_both_ends() {
            let mut repl = Repl::new();

            assert!(
                repl.label_session("   padded label   ").is_ok(),
                "a label with surrounding padding is accepted"
            );

            let listing = repl.checkpoint_listing();
            assert!(
                listing.contains("  padded label\n"),
                "the label is stored without its padding: {listing}"
            );
            assert!(
                !listing.contains("   padded label"),
                "the padding is not carried into the listing: {listing}"
            );
        }

        #[test]
        fn edge_last_command_after_a_failed_line_names_the_last_successful_value() {
            let mut repl = Repl::new();
            assert_eq!(
                repl.execute_code("6 * 7")
                    .expect("the value-producing line runs")
                    .to_string(),
                "42",
                "premise: the last success is 42"
            );
            assert!(
                repl.execute_code("say no_such_name").is_err(),
                "premise: the line fails"
            );

            assert_eq!(
                repl.last_result_line()
                    .expect("there is still a last result to print"),
                "= 42",
                ":last names the last SUCCESSFUL value, not the failure"
            );
            assert_eq!(
                repl.execute_code("$_")
                    .expect("$_ is still bound")
                    .to_string(),
                "42",
                "and $_ agrees with :last after the failure"
            );
        }

        #[test]
        fn edge_last_value_is_readable_inside_a_function_body() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = Repl::new();
                repl.execute_code("2 + 3")
                    .expect("the value-producing line runs");
                repl.execute_code("to recall()\n    give back $_\nend")
                    .expect("the function definition runs");

                assert_eq!(
                    repl.execute_code("recall()")
                        .expect("the function body reads the session's last value")
                        .to_string(),
                    "5",
                    "$_ is the same value inside a nested function scope"
                );
            }
            crate::value::collect_cycles();
        }

        #[test]
        fn edge_last_value_carries_unicode_text_whole() {
            let mut repl = Repl::new();
            let text = "héllo 🐛 世界";

            let produced = repl
                .execute_code(&format!("\"{text}\""))
                .expect("a text literal is a successful line");
            assert_eq!(
                produced.to_string(),
                text,
                "premise: the line made the text"
            );

            assert_eq!(
                repl.execute_code("$_")
                    .expect("$_ names the text the line before produced")
                    .to_string(),
                text,
                "the alias carries unicode text as written, not transcoded"
            );
        }

        #[test]
        fn edge_last_value_type_mismatch_is_a_clean_runtime_error() {
            let mut repl = Repl::new();
            repl.execute_code("\"hello\"")
                .expect("a text literal is a successful line");

            let error = repl
                .execute_code("$_ + 1")
                .expect_err("adding a number to the last value's text is a type mismatch");
            assert!(
                error.contains("Cannot add"),
                "the mismatch is the runtime's own named error: {error}"
            );
            assert!(
                !error.contains("panicked"),
                "a type mismatch is an error, not a panic: {error}"
            );
        }

        #[test]
        fn edge_last_value_is_the_latest_success_across_function_calls() {
            let _serial = crate::value::cycle_test_lock();
            {
                let mut repl = Repl::new();
                repl.execute_code("to recall()\n    give back $_\nend")
                    .expect("the function definition runs");
                repl.execute_code("2 + 3")
                    .expect("the first value-producing line runs");
                assert_eq!(
                    repl.execute_code("recall()")
                        .expect("the function reads the first last value")
                        .to_string(),
                    "5",
                    "premise: the function sees the five"
                );

                repl.execute_code("10 + 20")
                    .expect("the second value-producing line runs");
                assert_eq!(
                    repl.execute_code("recall()")
                        .expect("the function reads the newer last value")
                        .to_string(),
                    "30",
                    "$_ is resolved at call time, not frozen when the function was defined"
                );
            }
            crate::value::collect_cycles();
        }
    }
}
