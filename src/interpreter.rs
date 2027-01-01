//! The tree-walking interpreter: what `rb run` executes.
//!
//! It is the specification of Redblue's behaviour. The bytecode VM in
//! [`crate::bytecode::vm`] has to answer the same way, so the operations both
//! need — arithmetic, indexing, the builtin library — live in
//! [`crate::runtime`] and are read from here rather than written twice.

use crate::debugger::{DebugEvent, DebugHook};
use crate::error::{Error, LimitKind, Result, Span};
use crate::failure::{value_of as failure_value, FailureKind};
use crate::lexer::Lexer;
use crate::parser as redblue_parser;
use crate::parser::{BinaryOp, Expr, Program, Statement, Stmt, UnaryOp};
use crate::profiler::{ProfileReport, Profiler};
use crate::runtime;
use crate::stdlib;
use crate::testing::coverage::Coverage;
use crate::value::{
    expect_for_each_list, expect_range_number, expect_repeat_count, finite_number, range_has_next,
    reset_caches, Captured, CapturedScope, Fields, FunctionBody, FunctionValue, Value, ValueKind,
    WeakCapturedScope, THIS_TYPE_NAME,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

// The HTTP timeouts belong to the builtin library, which is `runtime`'s; they
// are part of this module's public surface because they were declared here
// before the move.
pub use crate::runtime::{NETWORK_CONNECT_TIMEOUT_SECS, NETWORK_TIMEOUT_SECS};

// The call-depth limit and the stack one call frame is allowed are declared in
// `build.rs`, which writes them into `$OUT_DIR/stack_budget.rs` for the
// `include!` below.
//
// They live there and not here because they are the same number twice: the
// interpreter counts calls against `MAX_CALL_DEPTH`, and the linker sizes the
// WebAssembly shadow stack at `MAX_CALL_DEPTH * STACK_BYTES_PER_CALL` so that
// counter is physically reachable there. Two copies could drift, and drift
// between them would make the playground trap on a program the native binary
// reports a catchable `Limit` for.
include!(concat!(env!("OUT_DIR"), "/stack_budget.rs"));

/// The environment variable that overrides [`MAX_CALL_DEPTH`].
pub const MAX_CALL_DEPTH_ENV: &str = "REDBLUE_MAX_CALL_DEPTH";

/// The default number of iterations any single loop may run. A `while` whose
/// condition never becomes false, or a `repeat` with a huge count, stops with a
/// `RuntimeError` naming this limit instead of running until the host kills the
/// process.
pub const MAX_ITERATIONS: usize = 1_000_000;

/// The environment variable that overrides [`MAX_ITERATIONS`].
pub const MAX_ITERATIONS_ENV: &str = "REDBLUE_MAX_ITERATIONS";

/// The default number of statements the VM may execute for one program.
///
/// [`MAX_ITERATIONS`] bounds one loop; this bounds the program, because
/// unboundedness can also be written as many short loops rather than one long
/// one. It is what a test harness lowers to bound a run deterministically.
///
/// It was 10 000 000, and that is below what the project needs its own compiler
/// to be allowed to do. Ladder stage S3 — `bootstrap/compiler.rbl` compiled by
/// itself, run as bytecode — takes **16 062 500** steps on this repository's
/// `bootstrap/compiler.rbl` (measured by bisecting `REDBLUE_MAX_STEPS` until the
/// run stopped being refused), and `rb vm stage1.rbc bootstrap/compiler.rbl
/// stage2.rbc` is the command the ladder is named for. At 10 000 000 it died
/// with `Step budget of 10000000 reached before the program finished` after
/// doing most of the work, which is the worst of both: the guard spent its time
/// and the program produced nothing.
///
/// 32 000 000 is about twice what the self-compilation needs, so the compiler can
/// grow before the budget is the reason it stops, and it is still a bound: a
/// program that runs away is stopped in seconds of release-build time rather
/// than never, and `REDBLUE_MAX_STEPS` still lowers it for anyone who wants a
/// tighter one. Nothing else about the guard moved — [`MAX_ITERATIONS`] still
/// caps a single loop at a million iterations, which is what catches the ordinary
/// runaway loop before this budget does.
///
/// `edge_the_self_hosted_compiler_compiles_itself_byte_identically` is what pins
/// this: it runs the self-compilation with no environment override at all, so
/// the default either admits the compiler or the fixed point is not a fixed
/// point.
pub const MAX_STEPS: usize = 32_000_000;

/// The environment variable that overrides [`MAX_STEPS`].
pub const MAX_STEPS_ENV: &str = "REDBLUE_MAX_STEPS";

/// The policy for reading a limit: a limit of zero would make every loop
/// illegal, which is never what an operator means, so `None` and `Some(0)` both
/// fall back to the default. Split from the `std::env::var` call so a test can
/// exercise the policy without mutating the process environment, which is
/// shared with every test running in parallel.
fn resolve_limit_from(raw: Option<usize>, default: usize) -> usize {
    match raw {
        Some(limit) if limit > 0 => limit,
        _ => default,
    }
}

/// `resolve_limit_from` applied to [`MAX_ITERATIONS_ENV`]. `None` means the
/// variable was unset or not a number.
pub fn resolve_max_iterations_from(raw: Option<usize>) -> usize {
    resolve_limit_from(raw, MAX_ITERATIONS)
}

/// `resolve_limit_from` applied to [`MAX_STEPS_ENV`]. `None` means the
/// variable was unset or not a number.
pub fn resolve_max_steps_from(raw: Option<usize>) -> usize {
    resolve_limit_from(raw, MAX_STEPS)
}

/// The configured per-loop iteration cap.
pub fn resolve_max_iterations() -> usize {
    resolve_max_iterations_from(
        std::env::var(MAX_ITERATIONS_ENV)
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok()),
    )
}

/// The configured step budget for one program.
pub fn resolve_max_steps() -> usize {
    resolve_max_steps_from(
        std::env::var(MAX_STEPS_ENV)
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok()),
    )
}

/// The name a function literal carries.
///
/// A literal has no name to carry, so diagnostics about one — a call-depth
/// limit reached inside it, a body that could not be run — need a word that
/// says the function has none rather than printing an empty quote.
pub(crate) const ANONYMOUS_FUNCTION: &str = "anonymous function";

/// Reads the call-depth limit from [`MAX_CALL_DEPTH_ENV`], falling back to
/// [`MAX_CALL_DEPTH`] for an absent, non-numeric or zero value — a limit of zero
/// would make every function call illegal, which is never what an operator
/// means.
pub fn resolve_max_call_depth() -> usize {
    match std::env::var(MAX_CALL_DEPTH_ENV) {
        Ok(raw) => match raw.trim().parse::<usize>() {
            Ok(limit) if limit > 0 => limit,
            _ => MAX_CALL_DEPTH,
        },
        Err(_) => MAX_CALL_DEPTH,
    }
}

/// Which dependency mode the isolated VM's pins use.
#[derive(Debug, Clone)]
enum RunPinMode {
    Production(Vec<String>),
    Test(Vec<String>),
}

impl RunPinMode {
    fn apply(&self, vm: &mut Vm, root: &std::path::Path) {
        match self {
            RunPinMode::Production(features) if features.is_empty() => {}
            RunPinMode::Production(features) => {
                vm.pins = crate::manifest::Pins::for_running_with_features(root, features);
            }
            RunPinMode::Test(features) => {
                vm.pins = crate::manifest::Pins::for_test_with_features(root, features);
            }
        }
    }
}

/// Explicit interpreter limits that override the ambient environment.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ExplicitLimits {
    /// Maximum recursive call depth.
    pub max_call_depth: usize,
    /// Maximum iterations of any one loop.
    pub max_iterations: usize,
    /// Maximum statements executed for one program.
    pub max_steps: usize,
}

/// Options for one isolated VM run.
struct RunOptions {
    coverage: bool,
    profile: crate::stdlib::StdlibProfile,
    profiled: bool,
    pin_mode: RunPinMode,
    limits: Option<ExplicitLimits>,
}

/// Runs `program` on a thread whose stack is sized for the configured call
/// depth, and returns the VM it ran in together with the program's result.
///
/// The VM is returned rather than dropped so a caller such as the test harness
/// can still read [`Vm::take_expectation_failure`], which is set on the VM that
/// ran the assertions.
pub fn run_isolated(program: &Program) -> (Vm, Result<Value>) {
    run_isolated_in(program, std::path::Path::new("."))
}

/// [`run_isolated`] with the directory the program was found beside, which is
/// where its `redblue.manifest` is and what its module paths are read against.
///
/// `run_isolated` is this against the working directory, which is what a program
/// run as itself wants. A root of its own is what makes `rb run subdir/prog.rb`
/// resolve the manifest *that program* declares rather than the one belonging to
/// whatever directory the host was in.
pub fn run_isolated_in(program: &Program, root: &std::path::Path) -> (Vm, Result<Value>) {
    run_isolated_with_depth_in(program, resolve_max_call_depth(), root)
}

/// [`run_isolated_in`] binding `profile`'s standard library.
pub fn run_isolated_in_with_profile(
    program: &Program,
    root: &std::path::Path,
    profile: crate::stdlib::StdlibProfile,
) -> (Vm, Result<Value>) {
    run_isolated_with_depth_in_hook_coverage(
        program,
        resolve_max_call_depth(),
        root,
        None,
        RunOptions {
            coverage: false,
            profile,
            profiled: false,
            pin_mode: RunPinMode::Production(Vec::new()),
            limits: None,
        },
    )
}

/// [`run_isolated_in_with_profile`] with deterministic function profiling
/// enabled on the VM before the program runs.
pub fn run_isolated_in_with_profile_profiled(
    program: &Program,
    root: &std::path::Path,
    profile: crate::stdlib::StdlibProfile,
) -> (Vm, Result<Value>) {
    run_isolated_with_depth_in_hook_coverage(
        program,
        resolve_max_call_depth(),
        root,
        None,
        RunOptions {
            coverage: false,
            profile,
            profiled: true,
            pin_mode: RunPinMode::Production(Vec::new()),
            limits: None,
        },
    )
}

/// [`run_isolated_with_depth`] against `root` — see [`run_isolated_in`].
pub fn run_isolated_with_depth(program: &Program, depth: usize) -> (Vm, Result<Value>) {
    run_isolated_with_depth_in(program, depth, std::path::Path::new("."))
}

/// Runs `program` with explicit call-depth, iteration and step limits,
/// ignoring any `REDBLUE_MAX_*` environment overrides.
///
/// A zero call depth selects [`MAX_CALL_DEPTH`], so the sized interpreter
/// thread and the VM's depth counter always agree on the effective limit.
///
/// The limits travel into the VM that runs on the sized interpreter thread, so
/// a caller that needs an environment-independent harness never has to mutate
/// process-global environment variables.
pub fn run_isolated_with_limits(
    program: &Program,
    max_call_depth: usize,
    max_iterations: usize,
    max_steps: usize,
) -> (Vm, Result<Value>) {
    let max_call_depth = if max_call_depth == 0 {
        MAX_CALL_DEPTH
    } else {
        max_call_depth
    };
    let limits = ExplicitLimits {
        max_call_depth,
        max_iterations,
        max_steps,
    };
    run_isolated_with_depth_in_hook_coverage(
        program,
        limits.max_call_depth,
        std::path::Path::new("."),
        None,
        RunOptions {
            coverage: false,
            profile: crate::stdlib::StdlibProfile::Full,
            profiled: false,
            pin_mode: RunPinMode::Production(Vec::new()),
            limits: Some(limits),
        },
    )
}

/// [`run_isolated_with_depth`] against `root` — see [`run_isolated_in`].
///
/// Split out for the same reason [`run_isolated_with_depth`] is: a test has to
/// be able to ask for a stack this process cannot reserve — the case
/// `run_without_a_sized_thread` decides — and the only way to reach it without
/// mutating the process environment is to hand the number in. It reads a depth,
/// not bytes: the size asked for is `depth * STACK_BYTES_PER_CALL`, so a depth
/// past what any thread can carry asks for the impossible and the refusal is the
/// answer under test.
pub fn run_isolated_with_depth_in(
    program: &Program,
    depth: usize,
    root: &std::path::Path,
) -> (Vm, Result<Value>) {
    run_isolated_with_depth_in_hook(program, depth, root, None)
}

/// [`run_isolated_with_depth_in`] with a debugger hook installed on the VM
/// before it runs.
///
/// The hook has to be installed on the thread that actually executes the
/// program, because that thread's stack is the one sized for the call-depth
/// limit. A caller that built a [`Vm`], set a hook and ran it on its own thread
/// would bypass that sizing — and a program recursing near the limit could then
/// overflow the caller's stack rather than stop with the catchable `Limit` the
/// depth counter raises.
pub fn run_isolated_with_depth_in_hook(
    program: &Program,
    depth: usize,
    root: &std::path::Path,
    hook: Option<DebugHook>,
) -> (Vm, Result<Value>) {
    run_isolated_with_depth_in_hook_coverage(
        program,
        depth,
        root,
        hook,
        RunOptions {
            coverage: false,
            profile: crate::stdlib::StdlibProfile::Full,
            profiled: false,
            pin_mode: RunPinMode::Production(Vec::new()),
            limits: None,
        },
    )
}

/// [`run_isolated`] with statement and branch coverage collection turned on.
pub fn run_isolated_with_coverage(program: &Program) -> (Vm, Result<Value>) {
    run_isolated_with_depth_in_hook_coverage(
        program,
        resolve_max_call_depth(),
        std::path::Path::new("."),
        None,
        RunOptions {
            coverage: true,
            profile: crate::stdlib::StdlibProfile::Full,
            profiled: false,
            pin_mode: RunPinMode::Production(Vec::new()),
            limits: None,
        },
    )
}

/// Runs an isolated program against `root` with `features` selected for its
/// production dependency resolution.
pub fn run_isolated_in_with_features(
    program: &Program,
    root: &std::path::Path,
    features: &[String],
) -> (Vm, Result<Value>) {
    run_isolated_with_depth_in_hook_coverage(
        program,
        resolve_max_call_depth(),
        root,
        None,
        RunOptions {
            coverage: false,
            profile: crate::stdlib::StdlibProfile::Full,
            profiled: false,
            pin_mode: RunPinMode::Production(features.to_vec()),
            limits: None,
        },
    )
}

/// Runs an isolated test program against `root`, resolving `dev-dependency`
/// entries and the selected `features`, with coverage optionally enabled.
pub fn run_isolated_in_for_test_with_features(
    program: &Program,
    root: &std::path::Path,
    features: &[String],
    coverage: bool,
) -> (Vm, Result<Value>) {
    run_isolated_with_depth_in_hook_coverage(
        program,
        resolve_max_call_depth(),
        root,
        None,
        RunOptions {
            coverage,
            profile: crate::stdlib::StdlibProfile::Full,
            profiled: false,
            pin_mode: RunPinMode::Test(features.to_vec()),
            limits: None,
        },
    )
}

fn run_isolated_with_depth_in_hook_coverage(
    program: &Program,
    depth: usize,
    root: &std::path::Path,
    hook: Option<DebugHook>,
    options: RunOptions,
) -> (Vm, Result<Value>) {
    let RunOptions {
        coverage,
        profile,
        profiled,
        pin_mode,
        limits,
    } = options;
    let limit = depth.max(1);
    let root = root.to_path_buf();

    #[cfg(target_arch = "wasm32")]
    {
        return run_without_a_sized_thread(
            program,
            limit,
            root,
            hook,
            RunOptions {
                coverage,
                profile,
                profiled,
                pin_mode,
                limits,
            },
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let threaded = program.clone();
        let capture_member = crate::wasm::capture_member();
        let builder = std::thread::Builder::new()
            .name("redblue-vm".to_string())
            .stack_size(limit.saturating_mul(STACK_BYTES_PER_CALL));

        let joined = match builder.spawn({
            let root = root.clone();
            let pin_mode = pin_mode.clone();
            move || {
                // The configuration is thread-local, so the reset has to happen
                // on the thread that runs the program. The caller's reset only
                // reaches the inline wasm path; this is the one this run
                // actually uses.
                crate::logging::reset();
                crate::wasm::join_capture(capture_member);
                let mut vm = Vm::new_program_in_with_profile(&root, profile);
                if let Some(limits) = limits {
                    vm.apply_explicit_limits(limits);
                }
                pin_mode.apply(&mut vm, &root);
                vm.set_debug_hook(hook);
                if coverage {
                    vm.start_coverage();
                }
                if profiled {
                    vm.start_profiler();
                }
                let result = vm.run(&threaded);
                (vm, result)
            }
        }) {
            Ok(handle) => handle.join(),
            Err(_) => {
                return run_without_a_sized_thread(
                    program,
                    limit,
                    root,
                    None,
                    RunOptions {
                        coverage,
                        profile,
                        profiled,
                        pin_mode,
                        limits,
                    },
                )
            }
        };

        match joined {
            Ok(result) => result,
            Err(_) => (
                Vm::new(),
                Err(Error::Runtime(
                    "The interpreter thread stopped unexpectedly".to_string(),
                    Span::unknown(),
                )),
            ),
        }
    }
}

/// What to do when the thread [`run_isolated`] needs cannot be started.
///
/// The thread buys exactly one thing: stack room for the configured call depth.
/// `MAX_CALL_DEPTH` frames of `STACK_BYTES_PER_CALL` is what the depth counter
/// assumes is physically reachable, and a stack that is not that big turns the
/// catchable `Limit` the counter raises back into a native stack overflow — an
/// abort, not a failure a host can catch and not a page that can show anything.
///
/// So there is no fallback here that runs the program on a stack smaller than
/// the counter's assumption. There is one place where running inline is not
/// running unprotected: `wasm32-unknown-unknown` has no threads, `spawn` always
/// fails there, and `build.rs` links the module's single shadow stack from the
/// very same `limit * STACK_BYTES_PER_CALL` product. On that target the inline
/// run is on a stack sized for the whole limit, which is why the two builds can
/// be trusted to stop at the same depth — and it is scoped to that target
/// rather than to "the spawn failed", because on any other target a failed
/// spawn means the stack could not be had and the run has to be refused.
fn run_without_a_sized_thread(
    program: &Program,
    limit: usize,
    root: std::path::PathBuf,
    hook: Option<DebugHook>,
    options: RunOptions,
) -> (Vm, Result<Value>) {
    let RunOptions {
        coverage,
        profile,
        profiled,
        pin_mode,
        limits,
    } = options;
    #[cfg(target_arch = "wasm32")]
    {
        let _ = limit;
        // The inline run is the program's thread, so it resets the configuration
        // here just as the spawned path does. The program-boundary VM
        // constructor below empties the streaming reader table: the spawned path
        // gets a fresh thread and a fresh table with it, while this one reuses
        // the caller's.
        crate::logging::reset();
        let mut vm = Vm::new_program_in_with_profile(&root, profile);
        if let Some(limits) = limits {
            vm.apply_explicit_limits(limits);
        }
        pin_mode.apply(&mut vm, &root);
        vm.set_debug_hook(hook);
        if coverage {
            vm.start_coverage();
        }
        if profiled {
            vm.start_profiler();
        }
        let result = vm.run(program);
        (vm, result)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (
            program, root, hook, coverage, profile, profiled, pin_mode, limits,
        );
        (
            Vm::new(),
            Err(Error::Limit(
                LimitKind::Stack,
                format!(
                    "Cannot start the interpreter thread: a stack for {limit} calls could not be \
                     reserved, and running on a smaller one would stop the process rather than \
                     the program"
                ),
                Span::unknown(),
            )),
        )
    }
}

/// The language context a program has built: the module files it has loaded,
/// the aliases it named them by, the modules it declared, the members they
/// published, and the objects it declared.
///
/// A dotted call resolves against this and against nothing else.
/// `MathUtils.circle_area(5)` is a member of a module the program declared,
/// `J.parse(..)` is a member of a module imported under an alias, and
/// `counter.bump()` is a method of an object the program declared. An
/// expression evaluated *for* a program — the debug sub-REPL's `.watch` — has
/// to be given this as well as the program's bindings, or every one of those
/// three is a "no such function" it cannot answer.
///
/// It is one value rather than five because it is one thing: what a program
/// has *declared*, as opposed to what it has bound. The bindings are copied
/// afresh at every step; this changes only when the program declares
/// something, and a copy of it is cheap — the module programs are shared
/// rather than cloned.
#[derive(Clone, Default)]
pub struct CallContext {
    /// The module programs already run, by the name the `import` that loaded
    /// them goes by. An entry is what makes a second import of the same module a
    /// no-op rather than a second binding of the same names.
    ///
    /// The programs are shared rather than copied: nothing reads one back, and
    /// a copy of the table would be a copy of every module's syntax tree.
    pub(crate) modules: HashMap<String, Arc<Program>>,
    /// Every module name an `import` has bound, to the module it names.
    ///
    /// An alias — `import json as J` — binds `J`, and `J.parse(...)` has to
    /// reach the same function `json.parse(...)` does. That is what this table
    /// is for: a call through a name it holds is a call through the module it
    /// points at, so the alias is a name for the module rather than a second
    /// copy of it.
    pub(crate) module_aliases: HashMap<String, String>,
    /// Names a program assignment explicitly bound to `nothing` at global
    /// scope. An import installs a module name as `nothing` as a placeholder,
    /// but an explicit `set Module to nothing` shadows that placeholder, so a
    /// module property read on the name behaves as a read on `nothing` instead
    /// of resolving the module namespace.
    pub(crate) explicit_nothing_bindings: HashSet<String>,
    /// Every `module` declaration that has run, by module name.
    ///
    /// An entry is what a second declaration of the same name is refused
    /// against, and what an `import` of the name finds in place of a file.
    pub(crate) declared_modules: HashMap<String, DeclaredModule>,
    /// The `module_member` names this VM has published for a module's own
    /// members, which is where a call `MathUtils.circle_area(5)` resolves to.
    ///
    /// They are recorded rather than inferred from the name, because
    /// `Module_member` is a naming convention and a program may bind a name with
    /// an underscore in it: guessing would drop a name the program wrote.
    /// [`Vm::user_names`] uses this to leave them out — they are the interior of
    /// `MathUtils.circle_area`, so offering `MathUtils_circle_area` to
    /// completion, `:vars`, `:funcs` and the analyzer's seed shows the program a
    /// name it cannot write.
    pub(crate) qualified_members: HashSet<String>,
    /// Every `object` declaration, by type name. The table is the inheritance
    /// model: an entry already holds its own fields and methods merged with
    /// everything it inherits, nearest declaration first, so a lookup is a
    /// single map read and cannot walk a cyclic parent chain.
    pub(crate) objects: HashMap<String, ObjectType>,
}

/// One write an `import` made, with what the table held before it.
///
/// A failed import has to leave the importing program exactly as it found it,
/// and the tables it writes can be large. Recording the one key each write
/// touched is how that is done without cloning every table around every
/// import: [`Vm::import_undo_log`] is replayed backwards to put the old values
/// back.
enum ImportUndo {
    Global {
        name: String,
        previous: Option<Value>,
    },
    ExplicitNothing {
        name: String,
        was_explicit: bool,
    },
    Constant {
        name: String,
        was_bound: bool,
    },
    Module {
        name: String,
        previous: Option<Arc<Program>>,
    },
    ModuleAlias {
        name: String,
        previous: Option<String>,
    },
    DeclaredModule {
        name: String,
        previous: Option<DeclaredModule>,
    },
    QualifiedMember {
        name: String,
        was_published: bool,
    },
    Object {
        name: String,
        previous: Option<ObjectType>,
    },
}

/// The most cleared scopes kept for reuse. Scopes beyond this cap are released
/// normally, so a once-deep recursion or a long REPL session cannot pin every
/// scope allocation it ever nested through.
const MAX_RECYCLED_SCOPES: usize = 8;

pub struct Vm {
    /// The standard library this VM binds and resolves calls into.
    ///
    /// `Full` unless the caller selected `Core`, so every existing construction
    /// path keeps every module. A call into an optional module is refused by
    /// [`crate::stdlib::builtin_for`] with the module and profile named.
    profile: crate::stdlib::StdlibProfile,
    globals: HashMap<String, Value>,
    /// The names bound by a `constant` declaration. The value lives in
    /// [`Vm::globals`] so a read resolves through one name resolution path; what
    /// this table adds is the refusal to rebind the name.
    constants: HashSet<String>,
    /// The live local scopes, outermost first. A call's parameters are the
    /// innermost scope, and a function value that closed over scopes pushes
    /// them above its caller's frames — see [`Vm::call_user_function`].
    locals: Vec<CapturedScope>,
    /// Cleared loop-turn and frame scopes kept for reuse, so a non-capturing
    /// loop or repeated call does not allocate a fresh scope map per turn.
    recycled_locals: Vec<CapturedScope>,
    /// Expanded module runtime views, keyed by the raw module scope address and
    /// holding weak handles to both the raw scope and the expanded view.
    ///
    /// The raw scope holds raw module functions so it cannot form a reference
    /// cycle; expanding it attaches the scope to each sibling function, so the
    /// expanded view holds the raw scope strongly. Keeping the cached view
    /// weakly means the cache itself cannot pin the raw scope after the last
    /// program-reachable function using it is gone, and dead entries are pruned
    /// on the next miss. The raw weak handle proves a cache hit still belongs
    /// to the live scope at that address, so a freed scope whose address was
    /// reused cannot serve a stale expansion; the map is cleared at each run
    /// boundary.
    module_runtime_scopes: HashMap<usize, (std::sync::Weak<CapturedScope>, WeakCapturedScope)>,
    /// The lines `say` has produced, printed when the program finishes — see
    /// [`Vm::run`]. Bounded by [`Vm::output_bytes`] and [`Vm::output_full`];
    /// see [`Vm::charge_output`].
    output: Vec<String>,
    /// How many bytes [`Vm::output`] holds, the newline [`Vm::run`] will append
    /// to each line included.
    ///
    /// The lines are *buffered*, so charging at [`crate::wasm::emit`] bounds
    /// the capture and not this: a program whose `say` never reached the
    /// boundary — because it failed before the end, or because it never
    /// finished — would still have grown a `Vec<String>` without limit while it
    /// did. This is the counter that stops that, and it is why a `repeat` of
    /// [`MAX_ITERATIONS`] long lines fails instead of exhausting memory before
    /// any output is ever written.
    output_bytes: usize,
    /// Whether [`Vm::charge_output`] has already stopped a `say` in this run.
    ///
    /// Once the bound has stopped one line it stops every later one. The
    /// alternative — letting a shorter line through into whatever room the last
    /// long line happened to leave — would make what a program can still say
    /// depend on how its earlier lines divided the limit, which is not a
    /// property anyone can rely on or write a test against.
    output_full: bool,
    /// Ordered output admission for the parallel collection chunk this VM is
    /// executing, when it is a collection worker.
    output_gate: Option<crate::parallel::OutputGateHandle>,
    /// Shared speculative step budget of the collection hierarchy this VM
    /// belongs to, so nested collection loops reuse one aggregate work cap.
    collection_work: Option<Arc<crate::parallel::CollectionWorkBudget>>,
    /// The aggregate speculative work cap this VM's own statements charge when
    /// it is a speculative collection chunk worker.
    speculative_work: Option<Arc<crate::parallel::CollectionWorkBudget>>,
    /// Whether this VM executes a worker of a `parallel` collection pipeline.
    /// A collection worker cannot use channels even through an outer helper.
    parallel_collection_worker: bool,
    /// Whether [`Vm::run`] prints the buffered `say` lines. On by default, as it
    /// is for the bytecode VM; a worker VM turns it off so its lines are only
    /// replayed by the joiner that merges them.
    echo: bool,
    /// How many `break` statements have been evaluated, including one that was
    /// then refused for being outside every loop. See
    /// [`Vm::loop_control_counts`].
    break_statements: usize,
    /// How many `skip` statements have been evaluated, on the same terms as
    /// [`Vm::break_statements`].
    skip_statements: usize,
    /// What the program has *declared*: the modules it has imported, the
    /// aliases it named them by, the modules it declared, the members they
    /// published and the objects it declared — see [`CallContext`].
    ///
    /// One value rather than five fields, because a caller that evaluates an
    /// expression for this program needs all five of them together: a watch
    /// that cannot see the module a program imported cannot call it.
    context: CallContext,
    /// The directory this program's imports are resolved against: where its
    /// `redblue.manifest` is, and what every path an `import` returns is read
    /// against.
    ///
    /// Data rather than process state. A program at `subdir/prog.rb` resolves
    /// against `subdir/redblue.manifest` and opens `subdir/modules/Foo.rb`,
    /// whichever directory the host happens to be in — so `rb run subdir/prog.rb`
    /// and `analyze_in(&program, "subdir")` and `BytecodeVm::new_in("subdir")`
    /// are all answering about one program, rather than the first two consulting
    /// the program's own manifest and the last consulting `./`.
    root: std::path::PathBuf,
    /// The pins of that manifest, resolved once for this run and answered to
    /// every `import` the program has.
    ///
    /// Not a global cache: it is held by the thing running *this* program, so a
    /// second program in the same process — a REPL line, a harness running files
    /// one after another — is answered from its own manifest.
    pins: crate::manifest::Pins,
    /// The modules whose bodies are running, innermost last. A module that
    /// reaches itself through an `import` is a circular import, and this is
    /// what says so instead of walking the cycle.
    importing: Vec<String>,
    /// The writes an import in progress has made, oldest first.
    ///
    /// Empty unless an import is running. Nested imports append to the same
    /// log; [`Vm::import_marks`] says where each one began, so a failed inner
    /// import rolls back only its own writes while an outer one can still roll
    /// back everything when it fails later.
    import_undo_log: Vec<ImportUndo>,
    /// The length of [`Vm::import_undo_log`] when each running import began,
    /// outermost first.
    import_marks: Vec<usize>,
    /// How many `module` bodies are running. Above zero a `set` writes into the
    /// module's own scope instead of becoming a global, which is what makes a
    /// module declaration a boundary rather than a sequence of top-level
    /// statements.
    module_depth: usize,
    /// The index in [`Vm::locals`] of the innermost running `module ... end`
    /// body's own scope, while `module_depth` is above zero. A loop opened
    /// inside that body has an iteration scope above this index; a loop opened
    /// outside the module sits below it and must not capture the module's
    /// writes. A function called from that body pushes its own frame scope
    /// above this index, and a fresh `set` in the call belongs to that frame,
    /// so `set_var` chooses the innermost of this and `frame_scope_base`.
    module_scope_base: usize,
    /// The names every VM is born holding: the builtins
    /// [`stdlib::builtins`] provides, by name.
    ///
    /// A copy of the keys rather than a call to [`stdlib::builtins`] per
    /// question, because the debugger asks "which globals did the program
    /// write" at *every statement it is shown* and a frame listing two hundred
    /// builtins answers nothing.
    builtin_names: HashSet<String>,
    /// Whether this VM is answering a *question* about a value rather than
    /// running a program, which changes two things about how it evaluates.
    ///
    /// Off on every VM a program runs on, and on for exactly one: the fork the
    /// REPL evaluates `.type` on ([`Vm::ask_questions`]).
    ///
    /// It changes two things, and both are about the difference between *what a
    /// value is* and *what reaching it costs the process*:
    ///
    /// - A call to one of [`stdlib::EFFECTFUL_BUILTINS`] is refused, in
    ///   [`Vm::call`], before the effect it would have. This half exists because
    ///   the other half of that gate — reading the calls out of the expression
    ///   and refusing the effectful ones by name — can only see what is written
    ///   in the expression. A `to` function's body is not written there, an
    ///   object's method is not written there, and a function *value* handed to
    ///   `map` is not written there at all, so all three reach a builtin through
    ///   a name no reading of the expression could have found. This is the
    ///   backstop under all three: every builtin this interpreter calls goes
    ///   through [`Vm::call`] — [`Vm::call_method`] resolves `files.delete(…)`
    ///   to `files_delete` and then calls that — so the refusal happens while
    ///   the effect still has not happened.
    /// - A `print` writes nothing ([`Vm::run_quietly`] already keeps `say` off
    ///   the terminal by not flushing the output buffer). `print` writes at the
    ///   point it is reached, so the only way to keep it out of a question is
    ///   to refuse to write.
    ///
    /// The call half is a flag rather than a list of forbidden names so the rule
    /// is [`stdlib::is_effectful`] itself and the table stays in one place — and
    /// so a refusal cannot drift from the early one, because both ask the same
    /// question of the same name.
    asking_a_question: bool,
    expectation_failure: Option<crate::testing::assertions::TestAssertionError>,
    /// How many test assertions have failed on this run. The count of failures
    /// rather than whether one is recorded: `might fail` has to tell a failure of
    /// its own expression from a test result that expression recorded, and once a
    /// first result exists "is one recorded?" answers yes for every later failure
    /// too — including ones that are not test results at all. See
    /// [`Expr::MightFail`].
    assertions_failed: usize,
    current_span: Span,
    /// How many statements are executing right now, the one in
    /// [`Vm::execute_statement`] itself counting as one.
    ///
    /// Distinct from [`Vm::call_depth`], which counts *calls*: a `say` nested in
    /// a one-line `if` is one call deep but two statements deep, and the
    /// debugger needs the second to tell a breakpoint on that line from a stop
    /// it has already made inside the statement it is looking at.
    statement_depth: usize,
    /// The debugger watching this VM, if one is attached — see
    /// [`Vm::set_debug_hook`].
    ///
    /// `None` for every program that is not being debugged, which is what makes
    /// [`Vm::debug_before`] a single predictable branch on the hot path and
    /// nothing else.
    debug_hook: Option<DebugHook>,
    call_depth: usize,
    /// The user functions currently executing, outermost first — the frame list
    /// [`Vm::debug_before`] hands a hook as [`DebugEvent::call_stack`].
    ///
    /// Pushed with the frame itself in [`Vm::call_user_function`] and popped
    /// with it on every path out, so a frame is on this stack exactly while its
    /// body is running.
    call_stack: Vec<String>,
    /// Where in [`Vm::locals`] the innermost frame's own scopes begin — see
    /// [`DebugEvent::scope_base`]. Zero at the top level.
    frame_scope_base: usize,
    /// The globals each live frame has written, innermost frame last — see
    /// [`DebugEvent::frame_writes`]. One entry per live frame, pushed and popped
    /// with [`Vm::call_stack`].
    frame_writes: Vec<HashSet<String>>,
    max_call_depth: usize,
    /// Statements executed so far, against [`Vm::max_steps`]. Monotonic for the
    /// life of the VM and never restored by `try`, so a caught error cannot buy
    /// a program more budget.
    steps: usize,
    /// A countdown to the next mid-run cycle-collection check. A long-running
    /// loop that builds and drops a cycle each turn must not pin every dropped
    /// cycle until the run returns; see
    /// [`crate::value::CYCLE_COLLECTION_INTERVAL`].
    cycle_countdown: usize,
    max_steps: usize,
    /// The per-loop iteration cap, applied afresh to every loop so nesting does
    /// not multiply it.
    max_iterations: usize,
    /// Loops the statement being executed is lexically inside. Zero means a
    /// `break` or a `skip` has no loop to act on, which is a
    /// [`Error::Runtime`] rather than a silent no-op. Raised for the body of a
    /// loop and released on every path out of it, so an error caught by a `try`
    /// inside the body does not leave it raised.
    loop_depth: usize,
    /// The index in [`Vm::locals`] of the innermost `for each` / `for ... from`
    /// turn scope, while that turn's body runs.
    ///
    /// A name first bound with `set` inside such a body lands in this scope, so
    /// a closure declared in the turn captures that turn's value and the name
    /// is gone after the loop. Assignments to names already bound outside the
    /// loop still target those bindings. Cleared across a function call, which
    /// is not lexically inside the caller's loop.
    iteration_scope: Option<usize>,
    /// The signal the body of the running loop raised, cleared by the loop that
    /// consumes it. A flag rather than a returned error, because a `break` is
    /// not a failure: it has to unwind past `if` statements and `try` bodies
    /// that have no idea a loop is around them.
    loop_control: Option<LoopControl>,
    /// The value a `give back` or `return` in a function body is unwinding with,
    /// held until the call it belongs to consumes it.
    ///
    /// A flag with a value rather than a returned error for the same reason
    /// [`Vm::loop_control`] is a flag: a return is not a failure, and it has to
    /// pass out through `if`, loop and `try` bodies that are not the call it
    /// belongs to. The call saves and restores the caller's value around its
    /// body, so a return inside a `finally` can replace the one it was unwinding.
    return_value: Option<Value>,
    /// Per-source-line self time, while `.profile` is measuring a block.
    ///
    /// `None` for every ordinary run, so the only cost a program pays for this
    /// instrument is the branch in [`Vm::execute_statement`].
    line_timer: Option<LineTimer>,
    /// Which lines and branch arms this run executed, while `rb test
    /// --coverage` is measuring.
    ///
    /// `None` for every ordinary run, so the only cost a program pays for the
    /// coverage instrument is the branch in [`Vm::execute_statement`].
    coverage: Option<Coverage>,
    /// Deterministic function call and statement-work profiling, while
    /// `rb profile` is measuring.
    ///
    /// `None` for every ordinary run, so the profiler costs nothing when it is
    /// not selected.
    profiler: Option<Profiler>,
    /// The shared fiber namespace this VM belongs to.
    ///
    /// A root VM owns the program; a VM built for a fiber inherits a weak
    /// reference to the same one, so nested spawns share its live-fiber budget,
    /// handle table and task table. The worker holds no strong reference, so a
    /// task in the shared table cannot keep its own program alive.
    fiber_program: crate::fiber::FiberProgramRef<FiberTask>,
    /// Fibers spawned in this speculative collection chunk, rolled back if the
    /// chunk is discarded instead of merged. `None` outside a speculative
    /// chunk; a fiber worker inherits its spawner's journal so nested spawns
    /// are rolled back with the chunk that created them.
    fiber_spawn_log: Option<Arc<crate::fiber::FiberSpawnLog<FiberTask>>>,
    /// The shared channel namespace this VM belongs to.
    ///
    /// A root VM owns the table of channel handles; a fork shares the same
    /// `Arc`, so a handle created in a parallel child or fiber resolves in the
    /// parent and sibling tasks talk over the same channel.
    channel_program: std::sync::Arc<crate::channel::ChannelProgram>,
    /// The shared step counter when this VM is a parallel child or runs inside
    /// one. `None` on a root VM, which charges its own `steps` directly.
    shared_steps: Option<crate::parallel::SharedStepBudget>,
    /// The cancellation flag of the parallel scope this VM belongs to, if any.
    cancel_token: Option<Arc<crate::channel::CancelToken>>,
    /// Whether this execution context owns one of the channel subsystem's
    /// runnable slots. Root and parallel-child VMs hold one, and a scratch or
    /// fiber fork inherits the executing thread's slot: the resumer and its
    /// fiber take turns on one logical slot, never both running at once.
    holds_runnable_slot: bool,
    /// The yielding side of the fiber currently executing on this VM, if any.
    active_yield: Option<FiberYieldContext>,
    /// How many catch, finally or imported-module bodies are running on this
    /// VM's stack. `fiber.yield` is refused while this is nonzero so both
    /// engines agree: the bytecode VM suspends from its top-level driver and
    /// cannot safely leave a nested Rust driver mid-body.
    nested_fiber_driver_depth: usize,
}

/// The parent side of one spawned fiber: its command channel and its event
/// channel. The worker thread and its channels are dropped as soon as the fiber
/// finishes; only the lightweight id tombstone remains.
struct FiberTask {
    sender: std::sync::mpsc::Sender<FiberCommand>,
    receiver: std::sync::mpsc::Receiver<FiberEvent>,
}

/// The worker side of one yield: where to announce the yielded value and where
/// the next resume command arrives.
struct FiberYieldContext {
    sender: std::sync::mpsc::Sender<FiberEvent>,
    receiver: std::sync::mpsc::Receiver<FiberCommand>,
}

/// The shared program state a fiber worker synchronises with its joiner at
/// every resume and yield.
#[derive(Clone)]
struct FiberSnapshot {
    globals: HashMap<String, Value>,
    constants: HashSet<String>,
    context: CallContext,
    output: Vec<String>,
    /// Total statements spent by the joiner and its fibers when this handoff
    /// was made. Carrying it both ways keeps every fiber inside the same
    /// `max_steps` budget as the program that spawned it.
    steps: usize,
    /// The shared step budget of the joiner at this handoff. A collection
    /// worker runs with a private deterministic step counter (`None`), so a
    /// fiber it resumes must stop charging an outer shared budget until the
    /// ordered merge accounts for its steps.
    shared_steps: Option<crate::parallel::SharedStepBudget>,
}

/// Ordered merge accounting for a parallel collection call.
struct CollectionMergeState {
    span: Span,
    max_steps: usize,
    limit: usize,
    start_steps: usize,
    accepted_steps: usize,
    remaining_steps: usize,
    first_cancelled_error: Option<Error>,
    /// Set once a cancelled item is admitted: the ordered merge stops
    /// delivering further chunks and admits no later output, result or steps.
    stop_merge: bool,
}

impl CollectionMergeState {
    /// Records the first cancellation-induced item error and stops the ordered
    /// merge after this callback returns, matching the sequential path's
    /// `break` so both paths expose the same admitted prefix.
    fn record_cancellation(&mut self, error: Error) -> crate::parallel::OrderedMergeControl {
        if self.first_cancelled_error.is_none() {
            self.first_cancelled_error = Some(error);
        }
        self.stop_merge = true;
        crate::parallel::OrderedMergeControl::Stop
    }
}

/// Shared context for deterministic replay of an incomplete chunk.
struct CollectionReplayContext {
    max_steps: usize,
    child_depth: usize,
    gate: Arc<crate::parallel::ChunkOutputGate>,
    work_budget: Arc<crate::parallel::CollectionWorkBudget>,
    scope_cancel: Arc<crate::channel::CancelToken>,
}

/// One speculative map/for-each chunk and the journal of fibers it spawned.
struct CollectionChunkOutcome {
    chunk: crate::parallel::ChunkOutcome,
    journal: Option<Arc<crate::fiber::FiberSpawnLog<FiberTask>>>,
}

/// One reduce chunk's ordered outcomes, folded partial and fiber journal.
struct ReduceChunkOutcome {
    chunk: crate::parallel::ChunkOutcome,
    partial: Option<Value>,
    journal: Option<Arc<crate::fiber::FiberSpawnLog<FiberTask>>>,
}

/// A command sent from the joiner to a suspended fiber.
enum FiberCommand {
    Resume {
        value: Value,
        snapshot: FiberSnapshot,
    },
}

/// An event sent from a fiber back to its joiner at a yield or completion.
enum FiberEvent {
    Yielded {
        value: Value,
        snapshot: FiberSnapshot,
    },
    Finished {
        result: Result<Value>,
        snapshot: FiberSnapshot,
        /// Whether the fiber stopped because its enclosing parallel scope was
        /// cancelled. Thread-local cancellation markers cannot cross the fiber
        /// thread boundary, so the worker carries the classification across.
        cancelled: bool,
    },
}

/// One statement's clock reading, while it is executing.
///
/// A frame holds its own start and how much of its elapsed time belongs to
/// statements nested inside it. Subtracting the child time leaves the statement's
/// own cost, so a parent and a child on different source lines are not counted
/// twice in the report.
struct ActiveLine {
    line: usize,
    started: Instant,
    child_nanos: u128,
}

/// The per-line totals one profiled block is building.
#[derive(Default)]
struct LineTimer {
    /// Self time by source line, first-completion order. A `Vec` rather than a
    /// map so two runs of the same block report the same order.
    totals: Vec<(usize, u128)>,
    stack: Vec<ActiveLine>,
}

/// What a `break` or a `skip` asks the innermost enclosing loop to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopControl {
    /// Leave the loop, discarding the iterations that would have followed.
    Break,
    /// Go on to the next iteration, discarding the rest of this one's body.
    Skip,
}

/// One `module` declaration, after its body has run.
///
/// The published names are the members the module's own namespace answers to,
/// which is what an `export` decides. They are held here rather than in
/// [`CallContext::modules`] because a declared module is one the program itself
/// declared, not one read out of a file.
///
/// Shared with the bytecode VM, which records a declared module the same way —
/// see [`crate::bytecode::vm::BytecodeVm::finish_module`].
#[derive(Debug, Default, Clone)]
pub(crate) struct DeclaredModule {
    /// The published members of a declared module: each name, the
    /// `module_member` name it is reached by, and its value.
    pub(crate) members: Vec<(String, String, Value)>,
}

/// The name a member of module `module` is reached by: `MathUtils.circle_area`
/// is `MathUtils_circle_area`, which is the same `module_function` name the
/// builtin namespaces use, so both kinds are called by the one lookup.
///
/// Shared with the bytecode VM, which resolves a call the same way — see
/// [`crate::bytecode::vm::BytecodeVm::call_method`].
pub(crate) fn qualified_member(module: &str, member: &str) -> String {
    format!("{module}_{member}")
}

/// The prefix a temporary module-namespace receiver carries through the
/// bytecode stack between a `LOAD` and the `LOAD_PROPERTY` that reads a member.
///
/// A program cannot spell a builtin name, so the sentinel cannot collide with
/// one it creates, and it is consumed by the immediately following property
/// read.
pub(crate) const MODULE_NAMESPACE_PREFIX: &str = "\u{0}redblue.module:";

/// Builds the temporary receiver value naming `module` for a property read.
pub(crate) fn module_namespace_value(module: &str) -> Value {
    Value::Builtin(format!("{MODULE_NAMESPACE_PREFIX}{module}"))
}

/// One `object` declaration, after its parent has been merged into it.
///
/// Crate-visible rather than private because it is one of the tables
/// [`CallContext`] holds, and that struct is public: a public struct cannot
/// hold a value of a type nobody outside the crate can name.
#[derive(Debug, Clone)]
pub(crate) struct ObjectType {
    /// The object this one extends, kept so that a child can be resolved
    /// against its own parent after a later declaration changes nothing.
    pub(crate) parent: Option<String>,
    /// Declared fields, defaults included, in declaration order. A field the
    /// child declares keeps the child's position and the child's default, and
    /// a parent field that reaches the same name is not copied in.
    pub(crate) fields: Fields,
    /// Methods the type answers to, nearest declaration first.
    pub(crate) methods: Fields,
}

/// The paths `import <name>` looks for under `root`, in order: `pinned` — the
/// version the manifest there pins the module to — then the `modules/`
/// directory, the package's own `src/` directory, the same `modules/` directory
/// written with a leading `./`, and the name as a path of its own.
///
/// The pin comes first because it is the only one of them that says which
/// version the program asked for; the rest are what an import did before there
/// was a manifest, and a program with no manifest still resolves through them.
///
/// `src/` is where a package's own module lives — its `rb.toml` names it as
/// `main` — and a package's tests are written to import it by name. `rb test`
/// on a package runs with that package as the root, so without this candidate a
/// package that kept its module only in `src/` answered every one of its tests
/// with `Cannot find module '<name>'` while the file sat right there. The
/// `modules/` copies stay ahead of it, so a package that publishes a module
/// directory resolves exactly as it did.
///
/// `pinned` is a parameter rather than a lookup because a program is answered
/// from one manifest, and whoever runs it resolves that manifest once and holds
/// the answer: the analyzer in [`crate::analyzer::analyze_in`], the tree-walking
/// VM in [`crate::manifest::Pins`] it carries, the bytecode VM in the one it
/// carries. Each of them is asked once per program rather than once per import,
/// which is both the honest reading of "one manifest per program" and the only
/// way the three agree about a program run from anywhere but its own directory.
fn module_search_paths(pinned: Option<String>, name: &str) -> Vec<String> {
    crate::runtime::module_search_candidates(pinned.as_deref(), name)
}

/// The file the module `name` resolves to under `root`, reading `pinned` first,
/// or `None` when no path is there.
///
/// The path it returns is **rooted** — already joined to `root` — because that
/// is the text a filesystem is asked about: on `wasm32-unknown-unknown` the
/// filesystem is a map from path text to bytes, and on a disk a path relative to
/// the working directory is not a path relative to the program. Returning a
/// rooted path is what makes "find the file by one rule and open it by another"
/// impossible rather than merely unlikely.
///
/// A directory is not a module. `modules/Fixture/` is where the versions of
/// `Fixture` are published — see [`crate::manifest`] — so it is a path the
/// search skips rather than one it fails to read: without a manifest naming a
/// version, `import Fixture` has no module to import, and saying so beats
/// `Is a directory` on a directory that was never meant to be opened.
fn module_file_in(root: &Path, pinned: Option<&str>, name: &str) -> Option<String> {
    module_search_paths(pinned.map(str::to_string), name)
        .into_iter()
        .map(|path| crate::vfs::rooted(root, &path))
        .find(|path| crate::vfs::is_file(path))
}

/// The source of the module `name` resolves to under `root`, reading `pinned`
/// first, or `None` when no path is there. A path that is there but cannot be
/// read is an error, not a miss: the two say different things about the import.
///
/// Through [`crate::vfs`], for the reason [`crate::runtime::module_program`]
/// gives — a module is a file in the same filesystem a `files.write` writes to,
/// and a `std::fs` read here would compile, pass every native test and fail on
/// `wasm32-unknown-unknown`.
pub(crate) fn module_source(
    root: &Path,
    pinned: Option<&str>,
    name: &str,
    span: crate::Span,
) -> Result<Option<String>> {
    let Some(path) = module_file_in(root, pinned, name) else {
        return Ok(None);
    };
    crate::capability::check_read(&path, span)?;
    let source = crate::vfs::read_to_string(&path)
        .map_err(|e| Error::Io(format!("Cannot load module '{path}': {e}")))?;
    Ok(Some(source))
}

/// The capability refusal an `import` of `name` under `root` would hit.
///
/// The analyzer resolves an import's names by reading the module file, and a
/// module it cannot read binds nothing — which would turn a sandbox denial into
/// `Unknown variable` for every name the module exports. Asking here first
/// lets the analyzer report the `PermissionError` itself, named at the `import`
/// that asked for the file.
pub(crate) fn module_read_refusal(
    root: &Path,
    pinned: Option<&str>,
    name: &str,
    span: crate::Span,
) -> Option<crate::Error> {
    let path = module_file_in(root, pinned, name)?;
    crate::capability::check_read(&path, span).err()
}

/// The names an `import` of `name` under `root` binds into the importing
/// program: the module's own `set` and `constant` declarations, which is
/// everything the loader runs.
///
/// Read by the analyzer, which cannot see into a separate file, so that a read of
/// one of these names is a read of a name the program binds. A module that cannot
/// be found, read or parsed binds nothing here — the loader still reports that at
/// runtime, and the analyzer must not report it first. Which version of the module
/// those names come from is the manifest's answer, passed in as `pinned` because
/// the analyzer resolved it once for the whole program: a program importing the
/// same module at two versions is told which of the two it is reading.
pub(crate) fn module_bound_names(
    root: &Path,
    pinned: Option<&str>,
    name: &str,
    span: crate::Span,
) -> Vec<String> {
    let Ok(Some(source)) = module_source(root, pinned, name, span) else {
        return Vec::new();
    };
    let Ok(tokens) = Lexer::tokenize(&source) else {
        return Vec::new();
    };
    let Ok(ast) = redblue_parser::Parser::new(tokens).parse() else {
        return Vec::new();
    };

    if crate::runtime::module_declaration_error(&ast, name).is_some() {
        // The runtime refuses the mismatched multi-module file at the import,
        // so the analyzer must not turn its declarations into a compile-time
        // unknown-variable error. Binding every published name from the file's
        // declarations keeps the refusal a catchable runtime error.
        let mut names = Vec::new();
        for stmt in &ast.statements {
            if let Statement::Module { body, .. } = &stmt.statement {
                names.extend(redblue_parser::module_file_published_names(body));
            }
        }
        names.sort();
        names.dedup();
        return names;
    }
    let body = crate::runtime::module_body_for(&ast, name);
    let published = redblue_parser::module_file_published_names(body);
    redblue_parser::module_variable_names(body)
        .into_iter()
        .filter(|name| published.iter().any(|member| member == name))
        .collect()
}

/// The `to` declarations an `import` of `name` under `root` marks `private`,
/// read out of the module file the analyzer found.
///
/// The analyzer cannot see into the module file the VM will load, so this is
/// how it knows which member a dotted call names is out of reach. A module that
/// cannot be found, read or parsed marks nothing — the loader reports that at
/// runtime, at the `import` that asked.
pub(crate) fn module_private_names_in(
    root: &Path,
    pinned: Option<&str>,
    name: &str,
    span: crate::Span,
) -> Vec<String> {
    let Ok(Some(source)) = module_source(root, pinned, name, span) else {
        return Vec::new();
    };
    let Ok(tokens) = Lexer::tokenize(&source) else {
        return Vec::new();
    };
    let Ok(ast) = redblue_parser::Parser::new(tokens).parse() else {
        return Vec::new();
    };
    redblue_parser::module_private_names(crate::runtime::module_body_for(&ast, name))
}

/// Binds a module's declarations into a [`Vm`] while [`runtime::module_bindings_named`]
/// reads them.
///
/// It exists so a module's declarations bind through the same refusal as a
/// `set` or `constant` written in the importing program. The VM snapshots the
/// target globals and constants around the whole module, so a declaration
/// that fails later does not leave the earlier ones bound.
struct VmModuleLoader<'a> {
    vm: &'a mut Vm,
    published: &'a [String],
    private_constants: HashSet<String>,
}

impl VmModuleLoader<'_> {
    /// Refuses an unpublished module binding that collides with a constant the
    /// module already bound in its own scope, with the same wording the
    /// published path gives through `refuse_duplicate_constant` and
    /// `refuse_constant_rebind`.
    fn refuse_private_constant(&self, name: &str, is_constant: bool) -> Result<()> {
        if !self.private_constants.contains(name) {
            return Ok(());
        }
        if is_constant {
            Err(Error::Runtime(
                format!("Constant '{name}' is already declared"),
                self.vm.span(),
            ))
        } else {
            Err(Error::Runtime(
                format!("Cannot assign to constant '{name}'"),
                self.vm.span(),
            ))
        }
    }
}

impl runtime::ModuleLoader for VmModuleLoader<'_> {
    fn evaluate(&mut self, expression: &Expr) -> Result<Value> {
        self.vm.evaluate(expression)
    }

    fn check_bind(&self, name: &str, is_constant: bool) -> Result<()> {
        if !self.published.iter().any(|member| member == name) {
            return self.refuse_private_constant(name, is_constant);
        }
        if is_constant {
            self.vm.refuse_duplicate_constant(name)
        } else {
            self.vm.refuse_constant_rebind(name)
        }
    }

    fn bind(&mut self, name: &str, value: Value, is_constant: bool) -> Result<()> {
        let published = self.published.iter().any(|member| member == name);
        if is_constant {
            if published {
                self.vm.bind_constant(name, value)
            } else {
                self.refuse_private_constant(name, true)?;
                self.private_constants.insert(name.to_string());
                self.vm.bind_module_local(name, value);
                Ok(())
            }
        } else if published {
            self.vm.bind_module_value(name, value)
        } else {
            self.refuse_private_constant(name, false)?;
            self.vm.bind_module_local(name, value);
            Ok(())
        }
    }

    fn bind_checked(&mut self, name: &str, value: Value) {
        if self.published.iter().any(|member| member == name) {
            self.vm.bind_module_name_checked(name, value);
        } else {
            self.vm.bind_module_local(name, value);
        }
    }

    fn declare_function(&mut self, statement: &Stmt) -> Result<()> {
        self.vm.execute_statement(statement).map(|_| ())
    }
}

impl Vm {
    /// A program VM rooted at the working directory.
    ///
    /// It starts with an empty streaming reader table, so a host that builds one
    /// `Vm` per program on one thread does not inherit the readers the previous
    /// program left open. It is **not** the constructor for a session: a REPL
    /// line or an editor buffer keeps reader handles across lines, is built with
    /// `new_session_in`, and the REPL owns the reset (`Repl::reset_session`).
    ///
    /// Its imports still resolve from `.`, but the `redblue.manifest` there may
    /// belong to an unrelated project, so its language range is not inherited by
    /// the line. A program found in a directory uses [`Vm::new_program_in`].
    pub fn new() -> Self {
        crate::stream::reset();
        crate::window::reset();
        Self::new_session_in(std::path::Path::new("."))
    }

    /// A session VM that resolves its imports against `root` without inheriting
    /// that directory's program language range.
    pub(crate) fn new_session_in(root: &std::path::Path) -> Self {
        let mut vm = Self::new_in(root);
        vm.pins = crate::manifest::Pins::for_session(root);
        vm
    }

    /// A program VM that resolves its imports against `root`.
    ///
    /// This is the constructor for a host running a program found in a
    /// directory: it empties the streaming reader table at the program boundary,
    /// exactly as [`Vm::new`] does for a program in the working directory.
    /// [`Vm::new_in`] is the same VM without that reset, for a session or a
    /// scratch VM that must keep the handles the running program already holds.
    pub fn new_program_in(root: &std::path::Path) -> Self {
        crate::stream::reset();
        crate::window::reset();
        Self::new_in(root)
    }

    /// A program VM that resolves its imports against `root` and binds `profile`.
    pub fn new_program_in_with_profile(
        root: &std::path::Path,
        profile: stdlib::StdlibProfile,
    ) -> Self {
        crate::stream::reset();
        crate::window::reset();
        Self::new_in_with_profile(root, profile)
    }

    /// A VM that resolves its imports against `root` without touching the
    /// streaming reader table.
    ///
    /// A host that is starting a program uses [`Vm::new_program_in`] instead.
    /// This constructor is for a session, a [`Vm::fork`], or the debugger's
    /// scratch VM: each shares the running program's thread, so resetting here
    /// would close the readers that program still holds.
    ///
    /// The manifest in `root` is the one that decides which version of a module
    /// an `import` binds, and it is the manifest
    /// [`crate::analyzer::analyze_in`] reads when it was asked about the same
    /// program. A VM that resolved against `.` instead would load a different
    /// file than the analyzer checked, for every program not run from its own
    /// directory.
    pub fn new_in(root: &std::path::Path) -> Self {
        Self::new_in_with_profile(root, stdlib::StdlibProfile::Full)
    }

    /// A VM that resolves its imports against `root` and binds `profile`.
    pub fn new_in_with_profile(root: &std::path::Path, profile: stdlib::StdlibProfile) -> Self {
        let globals = stdlib::builtins_for(profile);
        Self {
            profile,
            globals,
            constants: HashSet::new(),
            locals: vec![CapturedScope::new()],
            recycled_locals: Vec::new(),
            module_runtime_scopes: HashMap::new(),
            output: Vec::new(),
            output_bytes: 0,
            output_full: false,
            output_gate: None,
            collection_work: None,
            speculative_work: None,
            parallel_collection_worker: false,
            echo: true,
            break_statements: 0,
            skip_statements: 0,
            context: CallContext::default(),
            root: root.to_path_buf(),
            pins: crate::manifest::Pins::for_running(root),
            importing: Vec::new(),
            import_undo_log: Vec::new(),
            import_marks: Vec::new(),
            module_depth: 0,
            module_scope_base: 0,
            builtin_names: stdlib::builtins_for(profile).keys().cloned().collect(),
            asking_a_question: false,
            expectation_failure: None,
            assertions_failed: 0,
            current_span: Span::unknown(),
            statement_depth: 0,
            debug_hook: None,
            call_depth: 0,
            call_stack: Vec::new(),
            frame_scope_base: 0,
            frame_writes: Vec::new(),
            max_call_depth: resolve_max_call_depth(),
            steps: 0,
            cycle_countdown: crate::value::CYCLE_COLLECTION_INTERVAL,
            max_steps: resolve_max_steps(),
            max_iterations: resolve_max_iterations(),
            loop_depth: 0,
            iteration_scope: None,
            loop_control: None,
            return_value: None,
            line_timer: None,
            coverage: None,
            profiler: None,
            fiber_program: crate::fiber::FiberProgramRef::new_owner(),
            fiber_spawn_log: None,
            channel_program: crate::channel::ChannelProgram::new_owner(),
            shared_steps: None,
            cancel_token: None,
            holds_runnable_slot: true,
            active_yield: None,
            nested_fiber_driver_depth: 0,
        }
    }

    /// A VM holding a copy of this one's bindings and none of its history.
    ///
    /// What it copies is everything a program can *read*: the globals, the
    /// `constant` names, the live local scopes, the modules already run, the
    /// aliases they were imported under, the modules the program declared, the
    /// members those published, and the objects it declared. So an expression
    /// written against this session resolves exactly as it would against the
    /// session itself — `nums[0]` and `MathUtils.circle_area(5)` both answer.
    ///
    /// What it does not copy is everything that *happened*: the output buffer,
    /// the step and call budgets already spent, the recorded test failures, the
    /// current span, and the debugger's hook. It is a VM on which to try
    /// something out, not the VM the session is made of — which is what a REPL
    /// command that asks a question needs. `.type` runs on a fork precisely so
    /// that asking what `f()` answers cannot bind `x`, cannot print, and cannot
    /// half-run a program against the session's own bindings.
    ///
    /// The copy is shallow where the values are shared: a [`Value::Function`]
    /// body is an `Arc`, so the fork calls the same declaration the session does
    /// rather than a copy of it. What the fork keeps is the *bindings* those
    /// declarations read and write, which is the part `.type` must not change.
    ///
    /// The question flag is **not** copied, and starts off: a fork is a VM
    /// somebody may run a question on, and whether this one is for that is the
    /// caller's decision ([`Vm::ask_questions`]), not something inherited from
    /// the VM it was made from.
    pub fn fork(&self) -> Vm {
        let mut forked = Vm::new_in_with_profile(&self.root, self.profile);
        forked.pins = self.pins.rebased(&self.root);
        forked.globals = self.globals.clone();
        forked.constants = self.constants.clone();
        forked.locals = self.locals.clone();
        forked.module_runtime_scopes = self.module_runtime_scopes.clone();
        forked.context = self.context.clone();
        forked.echo = self.echo;
        forked.channel_program = std::sync::Arc::clone(&self.channel_program);
        forked.fiber_spawn_log = None;
        forked.shared_steps = None;
        forked.cancel_token = None;
        forked.output_gate = None;
        forked.collection_work = None;
        forked.speculative_work = None;
        forked.parallel_collection_worker = false;
        // A fork runs on the calling thread, which still owns the program's
        // runnable slot. Parallel children override this to `true` for the
        // fresh slot reserved for them; fiber workers inherit the logical slot
        // held by the resumer while they run.
        forked.holds_runnable_slot = self.holds_runnable_slot;
        forked
    }

    /// The directory this VM resolves a program's `import` against.
    ///
    /// A VM that answers a question *for* a program - the debug sub-REPL's
    /// scratch VM, evaluating a watch expression - has to resolve an import
    /// where that program resolves it, or `MathUtils.circle_area(5)` is "no such
    /// module" because the watcher looked in the wrong directory.
    pub(crate) fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Re-points this VM at the bindings the observed step was running with, so
    /// an expression evaluated now reads the program's variables as they are
    /// *at that step* rather than as they were at some earlier one.
    ///
    /// The debug sub-REPL's `.watch` uses this on a scratch VM the hook owns:
    /// each observed step overwrites the bindings wholesale, so nothing
    /// accumulates between steps and nothing the watched expression itself does
    /// — a `set` it contains, an output it triggers — survives to the next one.
    /// The output buffer is drained with the bindings for the same reason, and
    /// the statement nesting restarts at zero because this VM is between
    /// statements, not inside one.
    ///
    /// The counters of a run restart with the bindings, because one evaluation
    /// is one run: the steps already spent, the calls still open, the loop
    /// still running and the failures already recorded are all of the
    /// *previous* evaluation. A counter that carried over would make the second
    /// watch of a step start where the first left off — and, with the step
    /// budget, would eventually refuse every watch with a step-limit failure
    /// that has nothing to do with the watch being watched.
    ///
    /// Everything else about the VM is left alone: the scratch's hook (there is
    /// none — a watcher is not itself watched), its question flag, and its
    /// budgets.
    pub fn observe_bindings(&mut self, scopes: &[CapturedScope], globals: &HashMap<String, Value>) {
        // The stack is replaced wholesale, so whatever it held is released here
        // exactly as a frame return would release it.
        self.truncate_locals(0);
        self.locals = scopes.to_vec();
        self.globals = globals.clone();
        self.statement_depth = 0;
        self.steps = 0;
        self.call_depth = 0;
        self.call_stack.clear();
        self.frame_writes.clear();
        // The locals stack was replaced wholesale, so the base the frame's own
        // scopes begin at is a number into a stack that no longer exists. Left
        // stale it would index the wrong scopes, and `DebugEvent::scope_base`
        // would hand the watcher the caller's bindings as the frame's own.
        self.frame_scope_base = 0;
        self.module_scope_base = 0;
        self.loop_depth = 0;
        self.iteration_scope = None;
        self.loop_control = None;
        self.assertions_failed = 0;
        self.expectation_failure = None;
        let _ = self.take_output();
    }

    /// Re-points this VM at the language context the observed step was running
    /// with: the modules the program has, the aliases it named them by, the
    /// members they published and the objects it declared.
    ///
    /// The bindings alone are not enough to evaluate an expression *for* a
    /// program. `MathUtils.circle_area(5)` is a member of a module the program
    /// declared, `J.parse(..)` is a member of a module it imported under an
    /// alias, and `counter.bump()` is a method of an object it declared — and
    /// without this copy every one of the three is a "no such function" the
    /// expression cannot answer. See [`CallContext`].
    pub fn observe_context(&mut self, context: &CallContext) {
        self.context = context.clone();
    }

    /// The language context this VM has built: the modules it has imported, the
    /// aliases it named them by, the modules it declared, the members they
    /// published and the objects it declared.
    ///
    /// Borrowed rather than copied, so a caller can hand it to a VM of its own
    /// without paying for the copy twice.
    pub fn call_context(&self) -> &CallContext {
        &self.context
    }

    /// The bindings this VM currently holds: the scope stack and the globals,
    /// borrowed.
    ///
    /// The debug sub-REPL's watches need them after a run finishes — the value
    /// a program's last statement produced is first visible *there*, at the end,
    /// rather than at any statement stop — and this hands them over without a
    /// clone. The caller may not write through them.
    pub fn current_bindings(&self) -> (&[CapturedScope], &HashMap<String, Value>) {
        (&self.locals, &self.globals)
    }

    /// Declares that this VM is answering a question about a value rather than
    /// running a program, and is either.
    ///
    /// Off everywhere by default. A caller answering a question — the REPL's
    /// `.type`, on a [`Vm::fork`] — says so for the VM it evaluates that question
    /// on and nothing else does, because for a program these builtins and this
    /// output are the point. See `Vm::asking_a_question` for what changes.
    pub fn ask_questions(&mut self, asking: bool) {
        self.asking_a_question = asking;
    }

    /// The body of the function `name` names, when `name` holds one.
    ///
    /// Every way a call can reach a Redblue function this VM declared, in the
    /// order `Vm::call` and `Vm::call_method` reach it, so a caller asking
    /// "what does calling this do?" reads the same declaration the run would:
    ///
    /// - a bare name — `evil()` is `call("evil", …)`, which ends at
    ///   `Vm::get_var` — read out of the globals and the live scopes, because a
    ///   function declared inside a function closes over them;
    /// - a module member — `MathUtils.circle_area(5)` is `call("MathUtils_circle_area", …)`
    ///   after `Vm::call_method` resolved the module and its alias;
    /// - an object's method — `counter.bump()` is not a name at all, it is
    ///   `objects[counter].methods[bump]`, and the receiver is a name the caller
    ///   has in hand.
    ///
    /// `None` for anything else, and for a name that holds something that is not
    /// a function: a builtin has no body to read, and a caller that reached a
    /// builtin reads [`stdlib::EFFECTFUL_BUILTINS`] instead.
    pub fn function_body(&self, name: &str) -> Option<&FunctionBody> {
        match self.get_var_ref(name).and_then(Value::kind_ref) {
            Some(ValueKind::Function(function)) => Some(&function.body),
            _ => None,
        }
    }

    /// The method `method` of the `object` declaration named `object`.
    ///
    /// The third of [`Vm::function_body`]'s three shapes, and separate because
    /// the receiver of an object's method is *not* a name a value is bound to —
    /// it is the type's own name — so a caller reading a dotted call off an AST
    /// has both halves and needs them put back together.
    pub fn object_method(&self, object: &str, method: &str) -> Option<&Value> {
        self.context
            .objects
            .get(object)
            .and_then(|declaration| declaration.methods.get(method))
    }

    /// The module an `import … as <name>` bound `<name>` to, or `name` itself.
    ///
    /// `import files as F` binds `F`, and `F.delete(…)` reaches
    /// `files.delete(…)`. A caller that has to recognise what a dotted call
    /// touches — what `.type` refuses, what `.which` names — has to resolve the
    /// alias first or it is looking at a name the language never registered.
    /// Every module declares itself in this table under its own name
    /// (`Vm::declare_module`), so the unaliased case is a hit rather than a
    /// miss.
    pub fn module_behind<'a>(&'a self, name: &'a str) -> &'a str {
        self.context
            .module_aliases
            .get(name)
            .map(String::as_str)
            .unwrap_or(name)
    }

    /// Builds a VM with an explicit call-depth limit, ignoring the environment.
    pub fn with_max_call_depth(max_call_depth: usize) -> Self {
        let mut vm = Self::new();
        if max_call_depth > 0 {
            vm.max_call_depth = max_call_depth;
        }
        vm
    }

    /// Builds a VM with an explicit per-loop iteration cap, ignoring the
    /// environment. A cap of zero is ignored: it would make every loop illegal,
    /// which is never what a caller means.
    pub fn with_max_iterations(max_iterations: usize) -> Self {
        let mut vm = Self::new();
        vm.max_iterations = resolve_max_iterations_from(Some(max_iterations));
        vm
    }

    /// Builds a VM with an explicit step budget, ignoring the environment. A
    /// budget of zero is ignored, for the same reason as
    /// [`Vm::with_max_iterations`].
    pub fn with_max_steps(max_steps: usize) -> Self {
        let mut vm = Self::new();
        vm.max_steps = resolve_max_steps_from(Some(max_steps));
        vm
    }

    /// Sets the step budget this VM enforces, ignoring the environment.
    ///
    /// A budget of zero is ignored, for the same reason as
    /// [`Vm::with_max_steps`]. This is the setter for a VM that already
    /// exists — the debug sub-REPL's watch scratch, which is built once and
    /// then answers every watch.
    pub fn set_max_steps(&mut self, max_steps: usize) {
        if max_steps > 0 {
            self.max_steps = max_steps;
        }
    }

    /// Builds a VM with both limits set at once, ignoring the environment.
    ///
    /// Neither [`Vm::with_max_iterations`] nor [`Vm::with_max_steps`] can be
    /// followed by the other — each builds a VM from the defaults — and a caller
    /// that wants to know *which* of the two stops a program has to set both. A
    /// zero is ignored, as it is for either of them.
    pub fn with_limits(max_iterations: usize, max_steps: usize) -> Self {
        let mut vm = Self::new();
        vm.max_iterations = resolve_max_iterations_from(Some(max_iterations));
        vm.max_steps = resolve_max_steps_from(Some(max_steps));
        vm
    }

    /// Builds a VM with explicit call-depth, iteration and step limits,
    /// ignoring the environment.
    ///
    /// A zero call depth selects [`MAX_CALL_DEPTH`]; the other two follow
    /// [`Vm::with_limits`].
    pub fn with_limits_and_depth(
        max_call_depth: usize,
        max_iterations: usize,
        max_steps: usize,
    ) -> Self {
        let mut vm = Self::with_limits(max_iterations, max_steps);
        vm.max_call_depth = if max_call_depth == 0 {
            MAX_CALL_DEPTH
        } else {
            max_call_depth
        };
        vm
    }

    /// Applies explicit limits without consulting the process environment.
    fn apply_explicit_limits(&mut self, limits: ExplicitLimits) {
        self.max_call_depth = if limits.max_call_depth == 0 {
            MAX_CALL_DEPTH
        } else {
            limits.max_call_depth
        };
        self.max_iterations = resolve_max_iterations_from(Some(limits.max_iterations));
        self.max_steps = resolve_max_steps_from(Some(limits.max_steps));
    }

    /// Charges one statement to the step budget, failing once the program has
    /// run [`Vm::max_steps`] statements. Called for every statement, including
    /// those inside a function body, so the budget bounds the program rather
    /// than one statement list.
    ///
    /// One turn of a loop is charged as well — see [`Vm::charge_iteration`] — so
    /// the unit is a statement on both engines and the two reach the budget at
    /// the same turn of the same loop.
    fn charge_step(&mut self) -> Result<()> {
        if let Some(shared) = self.shared_steps.as_ref() {
            let charged = crate::parallel::charge_shared_step(shared, self.max_steps);
            return match charged {
                Some(total) => {
                    self.steps = self.steps.max(total);
                    Ok(())
                }
                None => {
                    if let Some(token) = self.cancel_token.as_ref() {
                        token.cancel();
                    }
                    self.channel_program.wake_cancelled_waiters();
                    Err(Error::Limit(
                        LimitKind::StepBudget,
                        crate::parallel::step_budget_message(self.max_steps),
                        self.span(),
                    ))
                }
            };
        }
        if self.steps >= self.max_steps {
            return Err(Error::Limit(
                LimitKind::StepBudget,
                crate::parallel::step_budget_message(self.max_steps),
                self.span(),
            ));
        }
        if let Some(work) = self.speculative_work.as_ref() {
            if !work.charge() {
                return Err(Error::Limit(
                    LimitKind::StepBudget,
                    crate::parallel::step_budget_message(self.max_steps),
                    self.span(),
                ));
            }
        }
        self.steps += 1;
        Ok(())
    }

    /// Charges one iteration to `loop_iterations`, failing once the loop that
    /// owns the counter has run [`Vm::max_iterations`] times. The counter is a
    /// local of the loop statement, so the cap is per loop and nesting does not
    /// multiply it.
    ///
    /// The turn is charged to the step budget as well, and after the iteration
    /// cap, so a loop inside its own cap is never stopped by the budget instead:
    /// the cap is what says how many turns a loop takes, so naming it is what
    /// both engines then say about the same program.
    fn charge_iteration(&mut self, loop_iterations: &mut usize, kind: &str) -> Result<()> {
        if *loop_iterations >= self.max_iterations {
            return Err(Error::Limit(
                LimitKind::IterationLimit,
                format!(
                    "Maximum of {} iterations reached in a '{}' loop",
                    self.max_iterations, kind
                ),
                self.span(),
            ));
        }
        *loop_iterations += 1;
        self.charge_step()
    }

    /// Runs one iteration of a loop: binds `variable` to `value` in a fresh
    /// scope, runs `body`, and reports the [`LoopControl`] the body raised.
    ///
    /// The scope and [`Vm::loop_depth`] are released on every path out,
    /// including the failing one, so an error that a `try` inside the body
    /// catches does not leave the depth raised and make a later `break` — one
    /// written outside every loop — look legal.
    ///
    /// Stops at the first `break` or `skip` in the body rather than running the
    /// statements after it, and hands the signal to the caller, which is the
    /// only place that knows whether it leaves the loop or goes round again.
    /// A `break` therefore leaves the innermost loop and only that one: the
    /// enclosing loop never sees the signal, because this call already took it.
    fn run_iteration(
        &mut self,
        variable: Option<&str>,
        value: Option<Value>,
        body: &[Stmt],
    ) -> Result<Option<LoopControl>> {
        self.loop_depth += 1;
        let outcome = self.run_iteration_body(variable, value, body);
        self.loop_depth -= 1;
        if outcome.is_err() {
            // A turn that failed is unwinding out of the loop on its own, so a
            // signal it raised before failing — a `break` inside a `try` body
            // whose `finally` then failed — has no loop left to act on. Left
            // pending it would be handed to the next loop in the program, which
            // would end one turn early for a `break` it never contained.
            self.loop_control = None;
        }
        outcome
    }

    /// The body half of [`Vm::run_iteration`], run with the scope and the loop
    /// depth already raised.
    fn run_iteration_body(
        &mut self,
        variable: Option<&str>,
        value: Option<Value>,
        body: &[Stmt],
    ) -> Result<Option<LoopControl>> {
        let scope_base = self.locals.len();
        self.push_scope();
        // A for-each or range turn owns this scope for the body's first-bound
        // names too, so a closure declared in the turn captures them. Other
        // loops leave an enclosing loop's turn scope active.
        let previous_iteration_scope = match variable {
            Some(_) => self.iteration_scope.replace(scope_base),
            None => self.iteration_scope,
        };
        let bound = match variable {
            Some(variable) => {
                self.declare(variable);
                self.set_var(variable, value.unwrap_or(Value::Nothing()))
            }
            None => Ok(()),
        };
        let outcome = bound.and_then(|()| self.run_block(body));
        // Truncated rather than popped, so the stack is balanced even when the
        // turn failed part way through: a scope left behind keeps the loop's
        // variable alive for the rest of the program, and it is a different
        // variable for every one of those turns.
        self.truncate_locals(scope_base);
        self.iteration_scope = previous_iteration_scope;
        let signal = outcome?;
        // The signal was this turn's loop to act on and it has been handed over,
        // so nothing outside this turn may find it still pending.
        self.loop_control = None;
        Ok(signal)
    }

    /// Runs `statements` and reports the [`LoopControl`] one of them raised,
    /// leaving the signal in place for the loop that owns it.
    ///
    /// Every block in the language runs its statements through here or through
    /// [`Vm::execute_statements`], because a `break` or a `skip` has to stop the
    /// block it was written in as well as the loop: `if c then break say "x" end`
    /// must not run the `say`, and the statements after a `break` inside a
    /// `try` body must not run either. A block that kept going would leave the
    /// signal raised while the program ran on past the loop, and the next loop
    /// to reach a `break` of its own would find it already set.
    fn run_block(&mut self, statements: &[Stmt]) -> Result<Option<LoopControl>> {
        self.execute_statements(statements)?;
        Ok(self.loop_control)
    }

    /// The signal a `break` or a `skip` raises in the innermost enclosing loop,
    /// or a [`Error::Runtime`] when there is no loop to raise it in.
    ///
    /// The refusal is the point: a `break` in no loop is a mistake in the
    /// program, and a mistake that runs to completion reporting success is
    /// worse than one that stops with a message naming the statement.
    fn raise_loop_control(&mut self, keyword: &str, signal: LoopControl) -> Result<()> {
        if self.loop_depth == 0 {
            return Err(Error::Runtime(
                format!("'{keyword}' is only valid inside a loop"),
                self.span(),
            ));
        }
        self.loop_control = Some(signal);
        Ok(())
    }

    /// Takes the structured failure from the most recent failed `expect`, so a
    /// caller such as the test harness can report expected and actual values
    /// instead of only a rendered message.
    pub fn take_expectation_failure(
        &mut self,
    ) -> Option<crate::testing::assertions::TestAssertionError> {
        self.expectation_failure.take()
    }

    /// Takes the lines `say` produced, for a caller that wants them rather than
    /// the printing.
    ///
    /// The printing happens in [`Vm::run`], so this is only useful afterwards.
    /// It exists so that a caller comparing this VM with the bytecode VM can see
    /// what each printed without capturing a process's stdout.
    pub fn take_output(&mut self) -> Vec<String> {
        self.output_bytes = 0;
        self.output_full = false;
        std::mem::take(&mut self.output)
    }

    /// Charges `bytes` to the buffered `say` output, failing once one program's
    /// lines would need more than [`crate::wasm::MAX_OUTPUT_BYTES`].
    ///
    /// The same bound [`crate::wasm::emit`] enforces, charged here rather than
    /// there, and on the same `Error::Limit` channel — so the limit is the
    /// interpreter's own, a Redblue program can `catch` it, and the two engines
    /// stop at the same number because they read the same constant.
    ///
    /// One byte per line is the newline [`Vm::run`] appends on the way out, so
    /// what is charged is what the boundary will eventually be handed. The
    /// charge sticks: see [`Vm::output_full`].
    fn charge_output(&mut self, line: &str) -> Result<()> {
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        let needed = line.len().saturating_add(1);
        if let Some(handle) = self.output_gate.as_ref() {
            if self.output_full || !handle.gate.charge(handle.slot, needed) {
                self.output_full = true;
                return Err(Error::Limit(
                    LimitKind::OutputLimit,
                    crate::fiber::output_limit_message(limit),
                    self.span(),
                ));
            }
            self.output_bytes = self.output_bytes.saturating_add(needed);
            return Ok(());
        }
        if !crate::parallel::charge_output_budget(
            &mut self.output_bytes,
            &mut self.output_full,
            needed,
            limit,
        ) {
            return Err(Error::Limit(
                LimitKind::OutputLimit,
                crate::fiber::output_limit_message(limit),
                self.span(),
            ));
        }
        Ok(())
    }

    /// Refuses channel operations from a parallel collection worker even when
    /// they are reached through a helper declared outside the loop body.
    fn check_collection_channel_barrier(&self) -> Result<()> {
        if self.parallel_collection_worker {
            return Err(Error::Runtime(
                "parallel for each cannot send to a channel or use channel operations inside a worker; keep the loop pure"
                    .to_string(),
                self.span(),
            ));
        }
        Ok(())
    }

    /// Refuses an effectful standard-library call attempted by a parallel
    /// collection worker, closing the callable-value bypass left by the
    /// analyzer's syntactic purity barrier.
    fn check_collection_effect_barrier(&self, name: &str) -> Result<()> {
        if self.parallel_collection_worker && stdlib::is_effectful(name) {
            return Err(Error::Runtime(
                crate::parallel::collection_effect_message(name),
                self.span(),
            ));
        }
        Ok(())
    }

    /// Returns the program-wide speculative collection work budget, creating
    /// it lazily with the remaining program step budget as its aggregate cap.
    ///
    /// Each collection chunk still gets its own private deterministic budget
    /// derived from [`crate::parallel::planned_chunk_step_allowance`]; this
    /// value is the enclosing/replay budget a VM checks for forced-sequential
    /// execution and passes to nested replay workers.
    fn ensure_collection_work(
        &mut self,
        remaining_steps: usize,
    ) -> Arc<crate::parallel::CollectionWorkBudget> {
        if let Some(budget) = &self.collection_work {
            return Arc::clone(budget);
        }
        let budget = crate::parallel::CollectionWorkBudget::new(remaining_steps);
        self.collection_work = Some(Arc::clone(&budget));
        budget
    }

    /// The deterministic speculative budget a nested collection may partition
    /// among its chunks: the remaining program step budget, capped by what the
    /// enclosing chunk's private work budget still allows.
    fn collection_partition_budget(&self, remaining_steps: usize) -> usize {
        match &self.speculative_work {
            Some(parent) => remaining_steps.min(parent.remaining()),
            None => remaining_steps,
        }
    }

    /// Folds a joined nested collection's deterministic speculative usage back
    /// into the enclosing chunk's private work budget.
    fn consume_speculative_work(&self, amount: usize) {
        if let Some(parent) = &self.speculative_work {
            parent.consume(amount);
        }
    }

    /// How many `break` and `skip` statements this VM has evaluated, as
    /// `(breaks, skips)`.
    ///
    /// The printed lines say what a `break` *did*; this says whether the
    /// statement was reached at all, which is the half the output cannot
    /// distinguish. A `break` that was decoded and dropped and a `break` that
    /// ended a loop print the same lines in a loop that would have ended anyway.
    /// The bytecode VM counts the same two things over its opcodes, through
    /// [`crate::bytecode::vm::BytecodeVm::loop_control_counts`].
    pub fn loop_control_counts(&self) -> (usize, usize) {
        (self.break_statements, self.skip_statements)
    }

    /// The names this VM has bound that the standard library did not: what a
    /// `set`, a `to` or an `import` put here.
    ///
    /// A REPL asks for this three times over — to seed the analyzer so the next
    /// line can read a name an earlier line bound, to offer its own names for
    /// completion, and to list them for `:vars` and `:funcs`. It has to be the
    /// names the standard library did *not* put there: offering `abs` or `files`
    /// as a session's own is noise, and it is the only way to tell the two apart,
    /// since both live in `globals`.
    ///
    /// The local scopes are read as well as `globals`, because a name is not
    /// always a global: `to` binds a function with `Vm::declare` and
    /// `Vm::set_var`, which lands in the innermost live scope. Scanning
    /// `globals` alone therefore never offered a function the program had just
    /// defined, which is the name a REPL user is most likely to be reaching for
    /// next.
    ///
    /// Sorted and deduplicated, because `globals` and each scope are hash maps and
    /// their iteration order is not a result.
    ///
    /// The `module_member` names a module's members are published under are left
    /// out — see `CallContext::qualified_members`. They are in `globals` because that is
    /// where `Vm::call_method` looks for them, and a name the program never
    /// wrote is not one of its names: after `import MathUtils` this used to offer
    /// `MathUtils_circle_area` to completion and list it in `:vars`, which is a
    /// name no line of Redblue can call.
    pub fn user_names(&self) -> Vec<String> {
        let builtins = stdlib::builtins();
        let mut names: Vec<String> = self
            .globals
            .keys()
            .filter(|name| {
                // `$_` is the REPL's view of `_`, not a name a line bound, so it
                // is not one of the session's own names to list or complete.
                *name != "$_"
                    && !builtins.contains_key(*name)
                    && !self.context.qualified_members.contains(*name)
            })
            .cloned()
            .collect();
        for scope in &self.locals {
            names.extend(scope.keys().cloned());
        }
        names.retain(|name| name != THIS_TYPE_NAME);
        names.sort();
        names.dedup();
        names
    }

    /// Publishes `value` as the member `member` of `module`, under the
    /// `module_member` name a call through the module resolves to.
    ///
    /// Every writer of such a name goes through here, so the set of them is
    /// known exactly and [`Vm::user_names`] does not have to guess which globals
    /// are mangled names and which are a program's own.
    fn publish_member(&mut self, module: &str, member: &str, value: Value) {
        let name = qualified_member(module, member);
        self.record_qualified_member(&name);
        self.context.qualified_members.insert(name.clone());
        self.set_global(name, value);
    }

    /// Whether `name` is a module member this VM published from a module a
    /// program declared or imported.
    ///
    /// Not the same as "the name is bound": every builtin is bound in `globals`,
    /// so `files_read` answers here and is not a member any program published.
    /// What a program's module publishes goes through `Vm::publish_member`, and
    /// that is what is being asked about — a REPL's `.which` has to tell
    /// `files.read` (a stdlib member) from `MathUtils.circle_area` (a member of a
    /// module this session imported), and only the record of publication tells
    /// them apart.
    pub fn published_member(&self, name: &str) -> bool {
        self.context.qualified_members.contains(name)
    }

    /// The values this VM published under module-member names, sorted by name.
    ///
    /// A session switching to the bytecode engine seeds these alongside its own
    /// names: `M.circle_area(..)` resolves to `MathUtils_circle_area`, and the
    /// call has nothing to reach unless that binding crosses with the context
    /// that says which module the alias names.
    pub(crate) fn published_member_bindings(&self) -> Vec<(String, Value)> {
        let mut bindings: Vec<(String, Value)> = self
            .context
            .qualified_members
            .iter()
            .filter_map(|name| {
                self.globals
                    .get(name)
                    .map(|value| (name.clone(), value.clone()))
            })
            .collect();
        bindings.sort_by(|left, right| left.0.cmp(&right.0));
        bindings
    }

    /// Every module name an `import` bound in this program, paired with the
    /// module it names, sorted by the bound name.
    ///
    /// `import files as F` binds both `F` and `files`, and both are entries
    /// here: the tree a REPL prints is the names a program can write, not one
    /// canonical spelling of each module.
    pub fn imported_modules(&self) -> Vec<(String, String)> {
        let mut modules: Vec<(String, String)> = self
            .context
            .module_aliases
            .iter()
            .map(|(bound, module)| (bound.clone(), module.clone()))
            .collect();
        modules.sort();
        modules
    }

    /// The members `module` exposes, as `(member, value)`, sorted by member.
    ///
    /// Read from the same places a module resolves through: the standard
    /// library's member table, a `module … end` declaration's published
    /// members, and the names an imported module file declares — its functions
    /// under their qualified names, its `set` and `constant` names under the
    /// ordinary bindings the import gives them. A module name nothing publishes
    /// anything under is an empty list rather than an invented one.
    pub fn module_member_values(&self, module: &str) -> Vec<(String, Value)> {
        let mut members: std::collections::BTreeMap<String, Value> =
            std::collections::BTreeMap::new();

        if let Some((_, listed)) = crate::stdlib::MODULE_MEMBERS
            .iter()
            .find(|(name, _)| *name == module)
        {
            for member in *listed {
                if crate::stdlib::member_resolves(module, member) {
                    members.insert(
                        (*member).to_string(),
                        Value::Builtin(format!("{module}.{member}")),
                    );
                }
            }
        }

        if let Some(declared) = self.context.declared_modules.get(module) {
            for (member, _, value) in &declared.members {
                members.insert(member.clone(), value.clone());
            }
        }

        // A loaded module's members are read from the names its own body
        // declares rather than by stripping `module_` off every qualified name.
        // A prefix is not a boundary: module `alpha` and module `alpha_beta`
        // share one, so `alpha_beta_two` would otherwise be listed as `alpha`'s
        // member `beta_two`. A file's `set` and `constant` names are bound flat
        // rather than under a qualified name, so their ordinary binding is what
        // the import contributes and what `.env` lists under the module.
        if let Some(program) = self.context.modules.get(module) {
            for member in crate::parser::module_file_published_names(
                crate::runtime::module_body_for(program, module),
            ) {
                let qualified = qualified_member(module, &member);
                let value = if self.context.qualified_members.contains(&qualified) {
                    self.globals.get(&qualified)
                } else {
                    self.globals.get(&member)
                };
                if let Some(value) = value {
                    members.insert(member, value.clone());
                }
            }
        }

        members.into_iter().collect()
    }

    /// The declared fields and methods of the object type `name`, in declaration
    /// order, or `None` when no `object` declaration has that name.
    pub fn object_type_members(&self, name: &str) -> Option<(Vec<String>, Vec<String>)> {
        let object = self.context.objects.get(name)?;
        Some((
            object.fields.keys().cloned().collect(),
            object.methods.keys().cloned().collect(),
        ))
    }

    /// The object type `value` is an instance of, by the shape it carries.
    ///
    /// A declaration binds a record rather than a tagged object, and a copy of
    /// it — `set c to Counter`, or what a `create` method hands back — is a
    /// record too. The field names in declaration order are the shape both
    /// carry, so a value whose field order matches a declared object is that
    /// object's instance. `hint` disambiguates two declarations with the same
    /// shape when the expression names one of them; without a matching hint an
    /// ambiguous shape is a plain record rather than a guess.
    pub fn object_type_of_value(&self, value: &Value, hint: Option<&str>) -> Option<String> {
        value.with_kind(|kind| match kind {
            ValueKind::Object(object) => {
                if crate::fiber::is_handle_marker_name(&object.name)
                    || crate::channel::is_channel_marker_value(value)
                {
                    None
                } else {
                    Some(object.name.clone())
                }
            }
            ValueKind::Record(fields) => {
                let mut matches: Vec<&String> = self
                    .context
                    .objects
                    .iter()
                    .filter(|(_, object)| object.fields.keys().eq(fields.keys()))
                    .map(|(name, _)| name)
                    .collect();
                matches.sort();
                if let Some(hint) = hint {
                    if matches.iter().any(|name| name.as_str() == hint) {
                        return Some(hint.to_string());
                    }
                }
                if matches.len() == 1 {
                    Some(matches[0].clone())
                } else {
                    None
                }
            }
            _ => None,
        })
    }

    /// Every object type the program declared, as `(name, fields, methods)`,
    /// sorted by name.
    pub fn object_types(&self) -> Vec<(String, Vec<String>, Vec<String>)> {
        let mut types: Vec<(String, Vec<String>, Vec<String>)> = self
            .context
            .objects
            .iter()
            .map(|(name, object)| {
                (
                    name.clone(),
                    object.fields.keys().cloned().collect(),
                    object.methods.keys().cloned().collect(),
                )
            })
            .collect();
        types.sort_by(|left, right| left.0.cmp(&right.0));
        types
    }

    /// The value bound to `name`, wherever this VM keeps it.
    ///
    /// What a REPL's `:inspect` and `:vars` read, and neither of them could
    /// answer from its own bookkeeping: a `set`, a `to` and an `import` all bind
    /// here, not in the REPL's own map, so `:inspect <session-name>` reported
    /// "not found" for every name a session had actually bound.
    pub fn user_value(&self, name: &str) -> Option<&Value> {
        self.get_var_ref(name)
    }

    /// The names in [`Vm::user_names`] that hold a callable the program
    /// declared, sorted.
    ///
    /// `:funcs` is a listing, so it reads this rather than printing a sentence
    /// about where functions are stored: "User-defined functions are stored in
    /// the VM" told the user nothing they could not already see from the same
    /// line, and named none of the functions they had just written. A builtin is
    /// a [`Value::Builtin`] and is already excluded from [`Vm::user_names`], so
    /// what is left is what a `to` declared.
    ///
    /// A module's functions are not listed. They are reached as
    /// `MathUtils.circle_area(..)`, and [`Vm::user_names`] deliberately holds the
    /// published `MathUtils_circle_area` back rather than showing a name the user
    /// cannot type; the module's own name is one of the session's names, so it is
    /// still offered and inspectable.
    pub fn user_functions(&self) -> Vec<String> {
        self.user_names()
            .into_iter()
            .filter(|name| {
                self.user_value(name).is_some_and(|value| {
                    value.with_kind(|kind| matches!(kind, ValueKind::Function(_)))
                })
            })
            .collect()
    }

    /// Runs a module's declarations into this VM, under the name the `import`
    /// that reached it goes by.
    ///
    /// A module already loaded is left alone: importing it twice binds the same
    /// names twice, and binding a name twice is what a `set` refuses to do and a
    /// `constant` cannot do at all — the second declaration of the module's own
    /// `TAU` would be refused as a duplicate of the one the first import bound.
    ///
    /// The file is read and parsed once: the bindings and the record that the
    /// module is loaded both come out of that one `Program`. Reading it a second
    /// time could fail after some of the bindings were already installed, which
    /// would leave the program with half a module in it.
    fn load_module(&mut self, path: &str, name: &str, span: crate::Span) -> Result<()> {
        self.nested_fiber_driver_depth += 1;
        let outcome = self.load_module_inner(path, name, span);
        self.nested_fiber_driver_depth -= 1;
        outcome
    }

    /// The body of [`Vm::load_module`], run while the nested-driver guard is
    /// raised.
    fn load_module_inner(&mut self, path: &str, name: &str, span: crate::Span) -> Result<()> {
        if self.context.modules.contains_key(name) {
            return Ok(());
        }

        // An import is one unit: a module that fails part way through must not
        // leave the declarations it already bound behind. Every write below
        // records the key it touched in `import_undo_log`, so a failure replays
        // exactly those writes in reverse instead of copying every table the
        // importing program owns.
        self.begin_import();

        self.importing.push(name.to_string());
        let loaded = runtime::module_program(path, span);
        let program = match loaded {
            Ok(program) => program,
            Err(error) => {
                self.importing.pop();
                self.rollback_import();
                return Err(error);
            }
        };
        if let Some(message) = runtime::module_declaration_error(&program, name) {
            self.importing.pop();
            self.rollback_import();
            return Err(Error::Runtime(message, span));
        }
        let module_package = match self.pins.module_package(name) {
            Ok(package) => package,
            Err(error) => {
                self.importing.pop();
                self.rollback_import();
                return Err(error);
            }
        };
        let allowed = module_package
            .as_ref()
            .map(|package| package.allowed.as_slice())
            .unwrap_or(crate::capability::Capability::ALL);
        let package_name = module_package
            .as_ref()
            .map(|package| package.package.clone())
            .unwrap_or_else(|| name.to_string());
        let _module_package_guard = crate::capability::enter_package(package_name, allowed);
        let body = crate::runtime::module_body_for(&program, name);
        if let Some(message) = crate::parser::module_export_error(name, body) {
            self.importing.pop();
            self.rollback_import();
            return Err(Error::Runtime(message, span));
        }
        let published = crate::parser::module_file_published_names(body);
        // The module's variables and functions live in a scope of the module's
        // own. A listed variable is also bound into the importing program's
        // globals; one left out of an explicit export list stays here, where the
        // module's functions capture it and the importer never sees it.
        self.push_scope();

        // Run the module's top-level declarations in source order, the same
        // selection and order the bytecode compiler keeps: `set`/`constant`
        // bind through the loader, and function declarations bind into the
        // module scope. A module's top-level declaration can therefore call a
        // helper declared before it, as it can on the bytecode VM.
        let failure = {
            let mut loader = VmModuleLoader {
                vm: self,
                published: &published,
                private_constants: HashSet::new(),
            };
            runtime::module_bindings_named(&program, Some(name), &mut loader).err()
        };
        self.importing.pop();

        // The module's functions are reached as `Name.function`, which is the
        // `module_function` name a builtin namespace member has too, so the two
        // kinds of module are called the same way. Binding them is what makes
        // `import MathUtils as M` then `M.circle_area(5)` run.
        //
        // Every module function sees the module's hidden variables and the
        // sibling scope holding every function the module declared, private
        // and unlisted ones included, before export filtering chooses what to
        // publish. This mirrors the bytecode VM's `publish_module_functions`,
        // so an unlisted helper calling a later-declared sibling resolves the
        // same way on both engines.
        if failure.is_none() {
            let local_scope = self.locals.last().cloned().unwrap_or_default();
            let mut scope_map = local_scope.clone();
            let mut published_variables: Vec<(String, Value)> = Vec::new();
            for member in &published {
                if local_scope.contains_key(member) {
                    continue;
                }
                let Some(value) = self.globals.get(member).cloned() else {
                    continue;
                };
                scope_map.insert(member.clone(), value.clone());
                published_variables.push((member.clone(), value));
            }
            let module_scope = std::sync::Arc::new(scope_map);
            for member in &published {
                if let Some(value) = local_scope.get(member).cloned() {
                    let value = crate::value::attach_module_scope(value, &module_scope);
                    self.publish_member(name, member, value);
                }
            }
            for (member, value) in published_variables {
                let value = crate::value::attach_module_scope(value, &module_scope);
                self.set_global(member, value);
            }
        }
        self.pop_scope();
        if let Some(error) = failure {
            self.rollback_import();
            return Err(error);
        }

        self.record_module(name);
        self.context
            .modules
            .insert(name.to_string(), Arc::new(program));
        self.commit_import();
        Ok(())
    }

    /// Whether `module` marked `member` a `private` declaration.
    ///
    /// A module file keeps its declaration beside its name in
    /// `context.modules`, so the visibility a member was written with is read
    /// back from there; a module the program declared publishes exactly what
    /// its `export` named, and a name it does not publish is refused as a
    /// member it has no function for.
    fn member_is_private(&self, module: &str, member: &str) -> bool {
        let Some(program) = self.context.modules.get(module) else {
            return false;
        };
        crate::parser::module_private_names(crate::runtime::module_body_for(program, module))
            .iter()
            .any(|private| private == member)
    }

    /// Reads `receiver.member` when `receiver` names a module rather than holding
    /// an ordinary value. `None` means the receiver is not a module namespace and
    /// the property read should proceed as a normal value read.
    fn module_member_property(&self, receiver: &str, member: &str) -> Option<Result<Value>> {
        if self
            .locals
            .iter()
            .rev()
            .any(|scope| scope.contains_key(receiver))
        {
            return None;
        }
        if let Some(value) = self.globals.get(receiver) {
            let placeholder =
                value.is_nothing() && !self.context.explicit_nothing_bindings.contains(receiver);
            if !placeholder {
                return None;
            }
        }
        let module = self
            .context
            .module_aliases
            .get(receiver)
            .cloned()
            .unwrap_or_else(|| receiver.to_string());
        if !self.declares_module(&module) {
            return None;
        }
        if self.member_is_private(&module, member) {
            return Some(Err(Error::Runtime(
                format!("Module '{module}' member '{member}' is private"),
                self.span(),
            )));
        }
        let qualified = qualified_member(&module, member);
        if let Some(value) = self.get_var(&qualified) {
            return Some(Ok(value));
        }
        let alias_qualified = qualified_member(receiver, member);
        if alias_qualified != qualified {
            if let Some(value) = self.get_var(&alias_qualified) {
                return Some(Ok(value));
            }
        }
        Some(Ok(Value::Nothing()))
    }

    /// Whether `name` names a module this program built: a module file it
    /// imported, or a `module … end` it declared.
    ///
    /// This is the half of "is this a namespace" the program's own declarations
    /// answer, and it is what tells a module the program wrote apart from one
    /// [`stdlib::is_module`] lists. The two are asked apart on purpose: the
    /// stdlib's member table is the agreed surface of *its* modules, and applying
    /// it to a module the program declared refuses members the program just
    /// published — `module text … end` publishing `greet` is not
    /// `Module 'text' has no function 'greet'`. Where the two meet is
    /// [`stdlib::dotted_call_reaches`].
    ///
    /// Public because a REPL asks it about a name rather than about a call: a
    /// `module Foo … export all end` binds `Foo_greet` and no `Foo`, so the only
    /// evidence that the declaration ran is this. See
    /// `crate::repl::Repl::record_definitions`.
    pub fn declares_module(&self, name: &str) -> bool {
        self.context.modules.contains_key(name) || self.context.declared_modules.contains_key(name)
    }

    /// The value of a name a module body declares, or `None` when it declares
    /// nothing of that name — an `export` of a name the module does not define
    /// is what notices the absence, not this.
    fn declare_member(&mut self, name: &str) -> Option<Value> {
        let index = self
            .locals
            .iter()
            .rposition(|scope| scope.contains_key(name))?;
        self.locals[index].get(name).cloned()
    }

    /// Runs a `module Name ... export ... end` declaration.
    ///
    /// The body runs in a scope of its own, so a `set` inside a module is not a
    /// name of the program that declared it — the module is a boundary, which
    /// is the whole point of the declaration. What the module publishes is
    /// bound back as `Name.member`, the name a call through the module reaches.
    ///
    /// The body is a block like any other: a `break` or a `skip` written in it
    /// ends the statements after it there as well as the loop the declaration
    /// is written in, and a body left that way publishes nothing and declares
    /// nothing. A module body is *not* exempt from the caller's loop the way a
    /// function body is: a function body runs when it is called, while a module
    /// body runs where it is written, which is what makes a `break` in it a
    /// `break` in the loop around the declaration.
    fn declare_module(&mut self, name: &str, body: &[Stmt]) -> Result<Value> {
        if self.context.declared_modules.contains_key(name) {
            return Err(Error::Runtime(
                format!("Module '{name}' is already declared"),
                self.span(),
            ));
        }

        // What the module publishes is decided from its own declarations,
        // before anything runs: an `export` of a name the module does not
        // define is a fault in the declaration, and reporting it here leaves
        // the module unregistered rather than half-declared.
        if let Some(message) = crate::parser::module_export_error(name, body) {
            return Err(Error::Runtime(message, self.span()));
        }
        let declared = crate::parser::module_declared_names(body);
        let private = crate::parser::module_private_names(body);
        let exported = match crate::parser::module_exports(body) {
            // No `export` at all: a module publishes nothing, which is not an
            // error — the declaration says what it offers and offers nothing.
            None => Vec::new(),
            // `export all` publishes what the module did not mark `private`:
            // a private declaration is reachable inside the module and nowhere
            // else, so a blanket export cannot take it out of the module.
            Some((_, true)) => declared
                .iter()
                .filter(|member| !private.contains(member))
                .cloned()
                .collect(),
            Some((names, false)) => names,
        };

        let module_package = self.pins.declared_module_package(name)?;

        // Registered before the body runs, so an `import` of this module from
        // inside its own body is a circular import rather than a second
        // declaration or a miss.
        self.record_declared_module(name);
        self.context
            .declared_modules
            .insert(name.to_string(), DeclaredModule::default());
        self.importing.push(name.to_string());

        let _module_package_guard = module_package
            .map(|package| crate::capability::enter_package(package.package, package.allowed));

        let previous_module_scope_base = self.module_scope_base;
        let module_scope_base = self.locals.len();
        self.push_scope();
        self.module_scope_base = module_scope_base;
        self.module_depth += 1;
        let mut failure = None;
        for stmt in body {
            if failure.is_some() {
                continue;
            }
            // A `break` or a `skip` written in the module body ends the body as
            // well as the loop the declaration is written in, which is the block
            // rule every other block here already follows: the statements after
            // it are part of the turn the signal stopped. A module body runs
            // where it is written, so it is inside that loop exactly as an
            // `object` body is — and the signal is left pending for the loop,
            // which is the only thing that consumes it.
            if self.loop_control.is_some() {
                break;
            }
            // The `export` has already been read; running it again would
            // publish nothing.
            if !matches!(stmt.statement, Statement::Export { .. }) {
                if let Err(error) = self.execute_statement(stmt) {
                    failure = Some(error);
                }
            } else {
                self.record_line(stmt.span.line);
            }
        }

        // Read while the module's scope is still live: a member that is not
        // bound is not published, which is what stops a module offering a
        // function whose declaration failed.
        //
        // A body an exit left early publishes nothing either, for the same
        // reason a failed one does: the statements that would have bound the
        // members did not run, so there is nothing to read.
        let mut members = Vec::new();
        if failure.is_none() && self.loop_control.is_none() {
            // The module scope carries every binding the body made, not only
            // its functions: a function declared before a later `set` must see
            // that hidden variable, exactly as a function in a module file does.
            let module_scope = std::sync::Arc::new(self.locals.last().cloned().unwrap_or_default());
            for member in &exported {
                let Some(value) = self.declare_member(member) else {
                    continue;
                };
                let value = crate::value::attach_module_scope(value, &module_scope);
                let qualified = qualified_member(name, member);
                self.publish_member(name, member, value.clone());
                members.push((member.clone(), qualified, value));
            }
        }

        self.module_depth -= 1;
        self.module_scope_base = previous_module_scope_base;
        self.pop_scope();
        self.importing.pop();

        if let Some(error) = failure {
            self.record_declared_module(name);
            self.context.declared_modules.remove(name);
            return Err(error);
        }
        if self.loop_control.is_some() {
            // An abandoned body declares nothing: leaving the name registered
            // would answer a later `module` of the same name with `is already
            // declared` and a later `import` of it with a module that published
            // nothing. The bytecode VM drops it for the same reason on the way
            // out of an abrupt exit.
            self.record_declared_module(name);
            self.context.declared_modules.remove(name);
            return Ok(Value::Nothing());
        }

        self.record_declared_module(name);
        self.context
            .declared_modules
            .insert(name.to_string(), DeclaredModule { members });
        if !self.context.module_aliases.contains_key(name) {
            self.set_module_alias(name.to_string(), name.to_string());
        }
        Ok(Value::Nothing())
    }

    pub fn run(&mut self, program: &Program) -> Result<Value> {
        let result = self.run_statements(program);

        // Print collected output. Through the one boundary a program writes
        // through, so the WebAssembly playground can collect what the native
        // binary would have printed. Flushed on failure too: a line that ran
        // before an uncaught error was said, and losing it hides what the
        // program did before it stopped.
        if self.echo {
            for line in &self.output {
                crate::wasm::emit(&format!("{}\n", line));
            }
        }

        result
    }

    /// Whether [`Vm::run`] prints the buffered `say` lines. On by default.
    pub fn set_echo(&mut self, echo: bool) {
        self.echo = echo;
    }

    /// Runs `program` and answers with what it returned, printing nothing.
    ///
    /// [`Vm::run`] prints what the program *said*, which is right for a program
    /// and wrong for a question about a value: `.type f()` is not asking to hear
    /// what `f` prints, and a REPL that printed it would answer a question with
    /// output the user did not type. The lines are still buffered — nothing is
    /// lost, and a caller that wants them reads them with [`Vm::take_output`] —
    /// so this is about what reaches the terminal and not about the VM keeping
    /// a record.
    ///
    /// `print` and `console.log` do not go through this buffer: they write at
    /// the point they are reached, so a question has to keep them out of the
    /// program it evaluates rather than rely on there being nothing to print.
    pub fn run_quietly(&mut self, program: &Program) -> Result<Value> {
        self.run_statements(program)
    }

    /// The statements, without the printing or the collection [`Vm::run`] does.
    ///
    /// Split out so the two entry points cannot disagree about what a program
    /// *does* — both see the same result, and only [`Vm::run`] flushes the
    /// buffered lines.
    fn run_statements_uncollected(&mut self, program: &Program) -> Result<Value> {
        // The program's own manifest is checked before it runs, whatever its
        // statements are. An import in a branch that is never taken, or a
        // statement that fails first, must not let an out-of-range program
        // execute and only be refused afterwards. A module's own range stays
        // deferred to the `import` that loads it, where the program's `try` can
        // catch that refusal. An import-bearing program leaves a malformed
        // manifest to the import that can report it, exactly as the analyzer
        // does; a zero-import program has no such import and reports it here.
        self.pins
            .check_program_language_for(crate::analyzer::program_has_import(&program.statements))?;
        let program_package = self.pins.program_package()?;
        let _program_package_guard = program_package
            .map(|package| crate::capability::enter_package(package.package, package.allowed));

        self.module_runtime_scopes.clear();
        for value in self.globals.values() {
            reset_caches(value);
        }
        for scope in &self.locals {
            for value in scope.values() {
                reset_caches(value);
            }
        }
        for module in self.context.declared_modules.values() {
            for (_, _, value) in &module.members {
                reset_caches(value);
            }
        }
        for object in self.context.objects.values() {
            for method in object.methods.values() {
                reset_caches(method);
            }
        }
        let mut result = Value::Nothing();

        for statement in &program.statements {
            result = self.execute_statement(statement)?;
        }

        Ok(result)
    }

    fn push_scope(&mut self) {
        if let Some(scope) = self.recycled_locals.pop() {
            self.locals.push(scope);
        } else {
            self.locals.push(CapturedScope::new());
        }
    }

    /// Drops the innermost local scope, noting each value it held.
    ///
    /// A function frame or a loop turn can be the only thing keeping a cycle
    /// alive. Dropping its scope is the moment that cycle becomes garbage, so
    /// the scope is released and only then noted for
    /// [`crate::value::note_released_scope`]; otherwise the end-of-run pass
    /// would see no candidate and skip exactly the graph this scope just made
    /// unreachable.
    ///
    /// An unshared scope is cleared in place and kept for the next turn or
    /// frame, which is the common non-capturing loop case. A scope shared with
    /// a closure snapshot is dropped intact through the release note instead,
    /// so the closure keeps exactly the bindings it captured.
    fn pop_scope(&mut self) {
        if let Some(mut scope) = self.locals.pop() {
            if self.recycled_locals.len() >= MAX_RECYCLED_SCOPES {
                crate::value::note_released_scope(scope);
            } else if scope.clear_for_reuse() {
                self.recycled_locals.push(scope);
            } else {
                crate::value::note_released_scope(scope);
            }
        }
    }

    /// Drops local scopes down to `base`, noting what each one released.
    ///
    /// Truncation is how every frame and loop leaves its scopes, including on a
    /// failing path, so it goes through the same release note as a single pop.
    fn truncate_locals(&mut self, base: usize) {
        while self.locals.len() > base {
            self.pop_scope();
        }
    }

    /// Builds the function value for a declaration, closing over every local
    /// scope that is live where the declaration is executed.
    ///
    /// The capture is a copy taken at declaration time, so a variable the
    /// function reads is the value it had where the function was written, and
    /// a variable it assigns is assigned only for that one call. Globals are
    /// not captured and are read live, which is what a declaration that
    /// changes a global — a counter, a registry — is written to do.
    fn make_function(&self, name: &str, params: &[String], body: &[Stmt]) -> Value {
        self.make_function_with_contracts(name, params, body, &[], &[], Span::unknown())
    }

    /// Builds a function value carrying the declaration's contract clauses.
    fn make_function_with_contracts(
        &self,
        name: &str,
        params: &[String],
        body: &[Stmt],
        needs: &[Expr],
        guarantees: &[Expr],
        declaration: Span,
    ) -> Value {
        let captured: Captured = self.locals.clone();
        let function = FunctionValue::new(
            name.to_string(),
            params.to_vec(),
            FunctionBody::Statements(Arc::new(body.to_vec())),
            Arc::new(captured),
        );
        let function = if needs.is_empty() && guarantees.is_empty() {
            function
        } else {
            function
                .with_contracts(needs.to_vec(), guarantees.to_vec())
                .with_contract_span(declaration)
        };
        Value::Function(Box::new(function))
    }

    /// Runs `program` and collects unreachable cycle-capable values afterwards.
    ///
    /// Collection runs on both `Ok` and `Err`: a run that fails after creating
    /// an unreachable cycle must not leave it for a later host call. Wrapping
    /// the whole result keeps an `Ok` value alive across the walk as a root.
    fn run_statements(&mut self, program: &Program) -> Result<Value> {
        crate::value::collect_then(self.run_statements_uncollected(program))
    }

    fn get_var(&self, name: &str) -> Option<Value> {
        self.get_var_ref(name).cloned()
    }

    /// Binds `name` in the VM's globals, or removes it when `value` is `None`.
    ///
    /// The REPL uses this to keep `$_` equal to `_` between lines: the value is
    /// already the session's, and re-pointing the whole VM at its bindings would
    /// reset the counters and output buffer a run just finished with.
    pub(crate) fn set_global_binding(&mut self, name: &str, value: Option<Value>) {
        match value {
            Some(value) => {
                if value.is_nothing() {
                    self.context
                        .explicit_nothing_bindings
                        .insert(name.to_string());
                } else {
                    self.context.explicit_nothing_bindings.remove(name);
                }
                crate::value::note_released_optional(self.globals.insert(name.to_string(), value));
            }
            None => {
                self.context.explicit_nothing_bindings.remove(name);
                crate::value::note_released_optional(self.globals.remove(name));
            }
        }
    }

    /// The function a live scope binds `name` to, if it binds one.
    ///
    /// Scopes only, never `globals`: every builtin is a global, and the
    /// question here is whether the program itself declared the name. A read of
    /// `name` already resolves that way — see [`Vm::get_var_ref`] — and a call
    /// has to agree, or a module function named after a builtin would run the
    /// standard library's function on the module's own arguments. The registry's
    /// `math_matrix` is the case that found this: it declares `matrix_multiply`
    /// and its `multiply` alias calls it, and the builtin `matrix_multiply`
    /// answered `Expected a matrix, got list` for a list of rows.
    fn local_function(&self, name: &str) -> Option<FunctionValue> {
        for scope in self.locals.iter().rev() {
            if let Some(value) = scope.get(name) {
                if let Some(ValueKind::Function(function)) = value.kind_ref() {
                    return Some(function.as_ref().clone());
                }
            }
        }
        None
    }

    /// A function the program declared in `globals`, if `name` holds one.
    ///
    /// Builtins live in `globals` too, but as [`ValueKind::Builtin`]
    /// placeholders, so a [`ValueKind::Function`] under a builtin's spelling is
    /// a declaration that replaced it. A call resolves this after
    /// [`Vm::local_function`] and before the builtin table, matching
    /// `BytecodeVm::global_function`, so a global binding installed by an
    /// argument expression shadows the builtin on both engines.
    fn global_function(&self, name: &str) -> Option<FunctionValue> {
        if let Some(value) = self.globals.get(name) {
            if let Some(ValueKind::Function(function)) = value.kind_ref() {
                return Some(function.as_ref().clone());
            }
        }
        None
    }

    /// The binding a read of `name` resolves to, mutably.
    ///
    /// This is the one door a value is changed *through* rather than copied
    /// into, and `append` is the only caller: handing back a `&mut` is what
    /// lets it grow a list in place, because a `Value` read out of a scope has
    /// one more handle on the storage than the scope itself and `make_mut`
    /// would copy for it. The name resolves exactly as [`Vm::get_var`] does,
    /// and nothing is ever created here — a name that is not bound stays not
    /// bound, because growing a name into existence would be a `set`.
    fn get_var_mut(&mut self, name: &str) -> Option<&mut Value> {
        for scope in self.locals.iter_mut().rev() {
            if scope.contains_key(name) {
                return scope.get_mut(name);
            }
        }
        self.globals.get_mut(name)
    }

    /// [`Vm::get_var`] without the copy, for a caller that is only going to look
    /// at what is bound — `:vars` and `:inspect` both are.
    fn get_var_ref(&self, name: &str) -> Option<&Value> {
        // Check local scopes first
        for scope in self.locals.iter().rev() {
            if let Some(v) = scope.get(name) {
                return Some(v);
            }
        }
        // Check globals
        self.globals.get(name)
    }

    // -- rolling an import back ------------------------------------------------

    /// Starts recording writes for an import.
    fn begin_import(&mut self) {
        self.import_marks.push(self.import_undo_log.len());
    }

    /// Keeps the writes an import made, because it succeeded.
    ///
    /// The entries of an inner import stay in the log while an outer one is
    /// still running: if the outer import later fails, its rollback has to undo
    /// the inner import too. Once no import is running the log is emptied.
    fn commit_import(&mut self) {
        let Some(mark) = self.import_marks.pop() else {
            return;
        };
        if self.import_marks.is_empty() {
            self.import_undo_log.truncate(mark);
        }
    }

    /// Puts back every table an import wrote, newest write first.
    fn rollback_import(&mut self) {
        let Some(mark) = self.import_marks.pop() else {
            return;
        };
        while self.import_undo_log.len() > mark {
            let Some(undo) = self.import_undo_log.pop() else {
                break;
            };
            match undo {
                ImportUndo::Global { name, previous } => match previous {
                    Some(value) => {
                        self.globals.insert(name, value);
                    }
                    None => {
                        self.globals.remove(&name);
                    }
                },
                ImportUndo::ExplicitNothing { name, was_explicit } => {
                    if was_explicit {
                        self.context.explicit_nothing_bindings.insert(name);
                    } else {
                        self.context.explicit_nothing_bindings.remove(&name);
                    }
                }
                ImportUndo::Constant { name, was_bound } => {
                    if was_bound {
                        self.constants.insert(name);
                    } else {
                        self.constants.remove(&name);
                    }
                }
                ImportUndo::Module { name, previous } => match previous {
                    Some(program) => {
                        self.context.modules.insert(name, program);
                    }
                    None => {
                        self.context.modules.remove(&name);
                    }
                },
                ImportUndo::ModuleAlias { name, previous } => match previous {
                    Some(alias) => {
                        self.context.module_aliases.insert(name, alias);
                    }
                    None => {
                        self.context.module_aliases.remove(&name);
                    }
                },
                ImportUndo::DeclaredModule { name, previous } => match previous {
                    Some(module) => {
                        self.context.declared_modules.insert(name, module);
                    }
                    None => {
                        self.context.declared_modules.remove(&name);
                    }
                },
                ImportUndo::QualifiedMember {
                    name,
                    was_published,
                } => {
                    if was_published {
                        self.context.qualified_members.insert(name);
                    } else {
                        self.context.qualified_members.remove(&name);
                    }
                }
                ImportUndo::Object { name, previous } => match previous {
                    Some(object) => {
                        self.context.objects.insert(name, object);
                    }
                    None => {
                        self.context.objects.remove(&name);
                    }
                },
            }
        }
    }

    /// Records the value `name` had before a write lands on it.
    ///
    /// A no-op outside an import, so an ordinary `set` pays one empty check and
    /// no allocation.
    fn record_global(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::Global {
            name: name.to_string(),
            previous: self.globals.get(name).cloned(),
        });
    }

    fn set_global(&mut self, name: String, value: Value) {
        self.record_global(&name);
        if let Some(slot) = self.globals.get_mut(&name) {
            crate::value::note_released_optional(Some(std::mem::replace(slot, value)));
        } else {
            crate::value::note_released_optional(self.globals.insert(name, value));
        }
    }

    /// Updates an existing global in place without allocating a new key string,
    /// which is the hot path of a loop that assigns a top-level name each turn.
    fn set_global_str(&mut self, name: &str, value: Value) {
        self.record_global(name);
        if let Some(slot) = self.globals.get_mut(name) {
            crate::value::note_released_optional(Some(std::mem::replace(slot, value)));
        } else {
            crate::value::note_released_optional(self.globals.insert(name.to_string(), value));
        }
    }

    fn record_module(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::Module {
            name: name.to_string(),
            previous: self.context.modules.get(name).cloned(),
        });
    }

    fn record_module_alias(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::ModuleAlias {
            name: name.to_string(),
            previous: self.context.module_aliases.get(name).cloned(),
        });
    }

    fn set_module_alias(&mut self, name: String, alias: String) {
        self.record_module_alias(&name);
        self.context.module_aliases.insert(name, alias);
    }

    fn record_declared_module(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::DeclaredModule {
            name: name.to_string(),
            previous: self.context.declared_modules.get(name).cloned(),
        });
    }

    fn record_qualified_member(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::QualifiedMember {
            name: name.to_string(),
            was_published: self.context.qualified_members.contains(name),
        });
    }

    fn record_object(&mut self, name: &str) {
        if self.import_marks.is_empty() {
            return;
        }
        self.import_undo_log.push(ImportUndo::Object {
            name: name.to_string(),
            previous: self.context.objects.get(name).cloned(),
        });
    }

    /// Binds `name` to `value` as a constant, refusing a second declaration of
    /// a name that already holds one.
    ///
    /// The value goes into [`Vm::globals`] so that a read resolves through the
    /// one name-resolution path [`Vm::get_var`] already has, and the name goes
    /// into [`Vm::constants`] so that a later assignment is refused. A refused
    /// declaration leaves the first binding in place, so a module that
    /// declares the same name twice keeps the value it had.
    fn bind_constant(&mut self, name: &str, value: Value) -> Result<()> {
        self.refuse_duplicate_constant(name)?;
        if !self.import_marks.is_empty() {
            self.import_undo_log.push(ImportUndo::Constant {
                name: name.to_string(),
                was_bound: false,
            });
        }
        self.constants.insert(name.to_string());
        // A constant declared inside a call lands in the globals, exactly as a
        // `set` that reaches a global does — and, exactly as that `set` does,
        // it belongs to the frame that wrote it as far as `.locals` is
        // concerned. See [`DebugEvent::frame_writes`].
        if let Some(writes) = self.frame_writes.last_mut() {
            writes.insert(name.to_string());
        }
        self.note_explicit_global_value(name, &value);
        self.set_global(name.to_string(), value);
        Ok(())
    }

    /// Tracks whether a global write put an explicit `nothing` there, recording
    /// the previous mark so a failed import restores it.
    fn note_explicit_global_value(&mut self, name: &str, value: &Value) {
        let explicit = value.is_nothing();
        let was_explicit = self.context.explicit_nothing_bindings.contains(name);
        if explicit == was_explicit {
            return;
        }
        if !self.import_marks.is_empty() {
            self.import_undo_log.push(ImportUndo::ExplicitNothing {
                name: name.to_string(),
                was_explicit,
            });
        }
        if explicit {
            self.context
                .explicit_nothing_bindings
                .insert(name.to_string());
        } else {
            self.context.explicit_nothing_bindings.remove(name);
        }
    }

    /// The refusal [`Vm::bind_constant`] gives, split out so a module loader can
    /// ask before it writes anything.
    fn refuse_duplicate_constant(&self, name: &str) -> Result<()> {
        if self.constants.contains(name) {
            return Err(Error::Runtime(
                format!("Constant '{name}' is already declared"),
                self.span(),
            ));
        }
        Ok(())
    }

    /// The refusal every write onto a constant shares: `Cannot assign to
    /// constant 'NAME'`.
    ///
    /// Split out because there are two places a write can reach a program-level
    /// name — an assignment ([`Vm::set_var`]) and a module's own `set` run by
    /// [`Vm::load_module`] — and a name the program has bound as a constant is
    /// read-only whichever of them arrives.
    fn refuse_constant_rebind(&self, name: &str) -> Result<()> {
        if self.constants.contains(name) {
            return Err(Error::Runtime(
                format!("Cannot assign to constant '{name}'"),
                self.span(),
            ));
        }
        Ok(())
    }

    /// Binds a file module's private variable in the module's own scope, where
    /// its functions capture it and the importing program never reads it.
    fn bind_module_local(&mut self, name: &str, value: Value) {
        if let Some(scope) = self.locals.last_mut() {
            crate::value::note_released_optional(scope.insert_reusing(name, value));
        }
    }

    /// Binds a name an `import` contributes to the program, refusing to write
    /// onto a constant the program has already bound.
    ///
    /// The write lands in [`Vm::globals`] and not through [`Vm::set_var`],
    /// because a module's names are names of the whole program: the import may
    /// run inside a function body, and a local of the same name would otherwise
    /// capture the module's binding for the length of that scope.
    fn bind_module_name(&mut self, name: &str, value: Value) -> Result<()> {
        self.refuse_constant_rebind(name)?;
        self.bind_module_name_checked(name, value);
        Ok(())
    }

    /// Writes a module name after every target of the statement has passed the
    /// loader's check. The refusal is [`Vm::refuse_constant_rebind`], asked by
    /// `check_bind` before this runs.
    fn bind_module_name_checked(&mut self, name: &str, value: Value) {
        self.set_global(name.to_string(), value);
    }

    /// Binds a variable a module file publishes into the importing program's
    /// globals. Unlike an import placeholder, this is a real module value, so
    /// an exported `nothing` must count as an explicit binding.
    fn bind_module_value(&mut self, name: &str, value: Value) -> Result<()> {
        self.refuse_constant_rebind(name)?;
        self.bind_module_value_checked(name, value);
        Ok(())
    }

    /// The checked counterpart of [`Vm::bind_module_value`], for a loader that
    /// already validated all of the statement's targets.
    fn bind_module_value_checked(&mut self, name: &str, value: Value) {
        self.note_explicit_global_value(name, &value);
        self.set_global(name.to_string(), value);
    }

    /// Binds `name` in the innermost live scope that already has it, and in a
    /// global when no local scope does.
    ///
    /// This resolves a name exactly as [`Vm::get_var`] does, so a read and a
    /// write of one name agree. It used to write only into the innermost scope
    /// and fall straight through to a global otherwise, which meant that
    /// assigning to a variable of an enclosing scope — a parameter from inside
    /// a loop body, or a captured name from inside a function that closed over
    /// it — silently created a global of that name instead.
    ///
    /// A write that would land on a global is refused when that global is a
    /// constant, which is what makes `constant` a constant. A name a live local
    /// scope already holds is that local's, so it is written there and a
    /// constant is shadowed rather than overwritten.
    fn set_var(&mut self, name: &str, value: Value) -> Result<()> {
        for scope in self.locals.iter_mut().rev() {
            if scope.contains_key(name) {
                // A local rebind can release the last handle to a cycle just as
                // a global rebind can, so the displaced value is noted before
                // it drops.
                crate::value::note_released_optional(scope.insert_reusing(name, value));
                return Ok(());
            }
        }
        if self.module_depth > 0 {
            // A `set` in a module body is the module's own name, not a global
            // of the program that declared it — the boundary `module ... end`
            // exists to draw. A name already held by an enclosing scope is
            // still that scope's, which the loop above has already answered.
            // A `for each` opened inside this module body has a per-turn scope
            // above the module's own scope, so a `while` inside that loop still
            // writes into the turn scope; a loop opened outside the module sits
            // below the module scope and must not receive the write.
            if let Some(index) = self.iteration_scope {
                if index > self.module_scope_base {
                    if let Some(scope) = self.locals.get_mut(index) {
                        crate::value::note_released_optional(scope.insert_reusing(name, value));
                        return Ok(());
                    }
                }
            }
            // A `while` or `repeat` pushes a transient scope for the turn and
            // discards it when the turn ends, but neither loop opens a
            // per-turn scope of its own (SPEC.md "Loop Body Bindings and
            // Closures"). A body-local write with no enclosing sequence-loop
            // turn scope belongs to the module's own scope, matching the
            // bytecode VM's durable module/call scope rather than the transient
            // turn scope that is about to be truncated. A function called from
            // the module body runs in a frame above the module scope: its fresh
            // writes belong to that frame, not to the module, and disappear
            // when the call returns exactly as the bytecode VM's do. The
            // innermost of those two durable scopes is therefore the target; if
            // locals have been truncated below both bases, fall back to the
            // innermost live scope as the bytecode VM's `checked_sub` does, so
            // the write is never silently dropped.
            let durable_scope = self.module_scope_base.max(self.frame_scope_base);
            if let Some(scope) = self.locals.get_mut(durable_scope) {
                crate::value::note_released_optional(scope.insert_reusing(name, value));
            } else if let Some(scope) = self.locals.last_mut() {
                crate::value::note_released_optional(scope.insert_reusing(name, value));
            }
            return Ok(());
        }
        // A constant must be refused when the write would reach the program's
        // globals, before a fresh per-turn binding could shadow it. A write
        // inside a declared module body that falls past the locals scan stays
        // in the module's own scope, so it shadows a program constant rather
        // than rebinding it — the same rule the bytecode VM's `store_plain`
        // applies by refusing only a global target.
        self.refuse_constant_rebind(name)?;
        // A name first bound inside a for-each/range turn belongs to that turn,
        // unless an outer binding (a global, including a constant or builtin)
        // already exists to receive the assignment.
        if !self.globals.contains_key(name) {
            if let Some(index) = self.iteration_scope {
                if let Some(scope) = self.locals.get_mut(index) {
                    crate::value::note_released_optional(scope.insert_reusing(name, value));
                    return Ok(());
                }
            }
        }
        // A write that reaches a global from inside a call belongs to the frame
        // that made it as far as `.locals` is concerned — see
        // [`DebugEvent::frame_writes`]. At the top level there is no frame to
        // own it and nothing is recorded, which is why this is a `last` and not
        // an unconditional insert.
        if let Some(writes) = self.frame_writes.last_mut() {
            writes.insert(name.to_string());
        }
        self.note_explicit_global_value(name, &value);
        self.set_global_str(name, value);
        Ok(())
    }

    fn declare(&mut self, name: &str) {
        if let Some(scope) = self.locals.last_mut() {
            // A declaration that names something already bound in the scope
            // replaces that binding with `nothing`; note what it displaced so a
            // cycle reachable only through it still marks a candidate.
            crate::value::note_released_optional(scope.insert_reusing(name, Value::Nothing()));
        }
    }

    fn execute_statement(&mut self, stmt: &Stmt) -> Result<Value> {
        let previous_span = std::mem::replace(&mut self.current_span, stmt.span);
        self.statement_depth += 1;
        self.record_line(stmt.span.line);
        self.debug_before(stmt.span.line);
        // Opened before the step charge and before the body, closed on every
        // path out, so a statement that fails still has its cost recorded.
        self.profile_tick();
        let profile = self.profile_enter(stmt.span.line);
        let result = self
            .charge_step()
            .and_then(|()| self.execute_statement_body(&stmt.statement));
        self.profile_exit(profile);
        // Restored on the failing path as well as the succeeding one: a
        // statement that raised an error still finished, and leaving the counter
        // raised would make every later statement look nested inside it.
        self.statement_depth -= 1;
        self.current_span = previous_span;
        // A loop can build and drop a cycle on every turn, so waiting for the
        // run to return would keep each dropped cycle alive for the whole run.
        // Check on a cadence instead; `collect_then_step` consumes the
        // candidate flag and runs one bounded purple sweep step, doing nothing
        // when the work since the last check made no candidate.
        self.cycle_countdown -= 1;
        if self.cycle_countdown == 0 {
            self.cycle_countdown = crate::value::CYCLE_COLLECTION_INTERVAL;
            crate::value::collect_then_step(());
        }
        result
    }

    /// Starts collecting per-source-line self time for the next run.
    ///
    /// Only the tree-walker is timed: it is the engine a REPL session runs, and
    /// `.profile` is a question about the session the user is sitting in. A
    /// block that binds or reads something changes the session exactly as it
    /// would without the instrument; the timer only reads the clock.
    pub fn start_line_profile(&mut self) {
        self.line_timer = Some(LineTimer::default());
    }

    /// Stops collecting and answers what was collected, by source line.
    pub fn take_line_profile(&mut self) -> Option<Vec<(usize, u128)>> {
        self.line_timer.take().map(|timer| timer.totals)
    }

    /// Starts collecting statement and branch coverage for the next run.
    pub fn start_coverage(&mut self) {
        self.coverage = Some(Coverage::default());
    }

    /// Stops collecting and answers what was collected.
    pub fn take_coverage(&mut self) -> Option<Coverage> {
        self.coverage.take()
    }

    /// Starts deterministic function profiling for the next run.
    pub fn start_profiler(&mut self) {
        self.profiler = Some(Profiler::new());
    }

    /// Stops profiling and answers the finished report, if one was started.
    pub fn take_profile_report(&mut self) -> Option<ProfileReport> {
        self.profiler.take().map(Profiler::report)
    }

    /// Charges one statement to the active profiler, if any.
    fn profile_tick(&mut self) {
        if let Some(profiler) = self.profiler.as_mut() {
            profiler.tick();
        }
    }

    fn profile_call_enter(&mut self, name: &str) {
        if let Some(profiler) = self.profiler.as_mut() {
            profiler.enter(name);
        }
    }

    fn profile_call_exit(&mut self) {
        if let Some(profiler) = self.profiler.as_mut() {
            profiler.exit();
        }
    }

    /// Charges one work unit to a builtin call that ran to completion.
    ///
    /// Builtins execute in Rust rather than as Redblue statements, so there is
    /// no statement tick inside them and their work would otherwise be charged
    /// entirely to the statement that called them. A leaf frame named after the
    /// builtin gives a builtin-heavy program a hotspot row of its own. It is a
    /// leaf because the only builtins that run Redblue code — `map`, `filter`
    /// and `reduce` — are framed around their driver instead, so the functions
    /// they apply nest under the builtin rather than beside it.
    fn profile_builtin(&mut self, name: &str) {
        self.profile_call_enter(name);
        self.profile_tick();
        self.profile_call_exit();
    }

    /// Runs `run` with a profiler frame open for the higher-order builtin
    /// `name`, so the user functions it applies appear beneath it in the
    /// hotspot table and in folded stacks.
    fn profile_builtin_scope(
        &mut self,
        name: &str,
        run: impl FnOnce(&mut Self) -> Result<Value>,
    ) -> Result<Value> {
        self.profile_call_enter(name);
        self.profile_tick();
        let outcome = run(self);
        self.profile_call_exit();
        outcome
    }

    /// Records that `line` executed, if coverage is being collected.
    fn record_line(&mut self, line: usize) {
        if let Some(coverage) = self.coverage.as_mut() {
            coverage.record_line(line);
        }
    }

    /// Records that `arm` of the branch at `line`/`column` executed, if coverage
    /// is being collected.
    fn record_branch(&mut self, line: usize, column: usize, arm: usize) {
        if let Some(coverage) = self.coverage.as_mut() {
            coverage.record_branch(line, column, arm);
        }
    }

    /// Opens a timing frame for `line`, if this statement belongs to the
    /// program being profiled.
    ///
    /// Statements inside a user function call are not timed: their source lines
    /// belong to the function's declaration, not to the block the user typed, so
    /// their time stays in the call-site line rather than being attributed to a
    /// line the block never showed. That is every statement at `call_depth > 0`,
    /// not only the body's direct statements: a `catch` or `finally` body that
    /// runs inside the call has declaration lines too, even when it is unwinding
    /// a loop, because saving and restoring `loop_depth` around the call does not
    /// change which frame the code belongs to. A `finally` that unwinds a loop at
    /// the top level is still at depth zero and is timed like any other statement.
    fn profile_enter(&mut self, line: usize) -> bool {
        if self.call_depth != 0 {
            return false;
        }
        let Some(timer) = self.line_timer.as_mut() else {
            return false;
        };
        timer.stack.push(ActiveLine {
            line,
            started: Instant::now(),
            child_nanos: 0,
        });
        true
    }

    /// Closes the frame opened by [`Vm::profile_enter`] and books its self time.
    fn profile_exit(&mut self, entered: bool) {
        if !entered {
            return;
        }
        let Some(timer) = self.line_timer.as_mut() else {
            return;
        };
        let Some(frame) = timer.stack.pop() else {
            return;
        };
        let elapsed = frame.started.elapsed().as_nanos();
        let own = elapsed.saturating_sub(frame.child_nanos);
        if let Some((_, recorded)) = timer
            .totals
            .iter_mut()
            .find(|(line, _)| *line == frame.line)
        {
            *recorded += own;
        } else {
            timer.totals.push((frame.line, own));
        }
        if let Some(parent) = timer.stack.last_mut() {
            parent.child_nanos += elapsed;
        }
    }

    /// Installs the debugger, or takes it away again with `None`.
    ///
    /// The hook is asked before every statement and may only answer what to do
    /// next. It cannot change what a statement evaluates to, cannot raise an
    /// error and cannot skip a step charge — a program run with a debugger
    /// attached is the same program, observed.
    pub fn set_debug_hook(&mut self, hook: Option<DebugHook>) {
        self.debug_hook = hook;
    }

    /// Gives the attached debugger the chance to stop before this statement on
    /// `line` runs.
    ///
    /// Called first in [`Vm::execute_statement`], before the step charge and
    /// before the statement body, so a breakpoint on a line stops *on* that
    /// line rather than after it. Every diagnostic a program can raise still
    /// comes from the statement itself: the hook has no way to answer with an
    /// error.
    fn debug_before(&mut self, line: usize) {
        if self.debug_hook.is_none() {
            return;
        }
        // Two fields of the same VM at once: the hook is taken mutably and the
        // scopes it reads immutably, which is fine because they are disjoint.
        let event = DebugEvent {
            line,
            depth: self.call_depth,
            statement_depth: self.statement_depth,
            scopes: &self.locals,
            globals: &self.globals,
            builtins: &self.builtin_names,
            module_members: &self.context.qualified_members,
            context: &self.context,
            call_stack: &self.call_stack,
            scope_base: self.frame_scope_base,
            frame_writes: self.frame_writes.last(),
        };
        if let Some(hook) = self.debug_hook.as_mut() {
            let _ = hook(event);
        }
    }

    /// The source position of the statement being executed. Every runtime
    /// failure is reported against it.
    fn span(&self) -> Span {
        self.current_span
    }

    /// `set x to push(x, value)` grows `x`'s list in place when the binding is
    /// still the same value and no other binding shares its storage.
    ///
    /// `push` has to remain a value operation: reading `x` normally clones its
    /// handle, so the builtin's copy-on-write check sees two owners and copies
    /// the whole buffer every turn of `set items to push(items, i)` — the
    /// quadratic churn that made the 50k list-sum benchmark 33,918x slower than
    /// Rust. This path evaluates the second argument in source order, confirms
    /// the binding still names the same value node, checks the capability
    /// guard, and then applies [`Value::append`] to that node. Aliasing is
    /// preserved because `append` still runs `kind_mut` / `Shared::make_mut`
    /// copy-on-write whenever another binding or argument handle shares the
    /// storage. Any shape this path does not recognise (a shadowed `push`, a
    /// non-list target, an unbound name, a binding mutated by the argument
    /// expression) falls back to the ordinary call path without re-evaluating
    /// either argument.
    fn try_fast_push_set(&mut self, target: &str, value: &Expr) -> Result<bool> {
        let Expr::Call { name, args } = value else {
            return Ok(false);
        };
        if name != "push" || args.len() != 2 {
            return Ok(false);
        }
        let Expr::Variable(first_name, _) = &args[0] else {
            return Ok(false);
        };
        if first_name != target {
            return Ok(false);
        }
        let target_is_local = self.locals.iter().any(|scope| scope.contains_key(target));
        if !target_is_local {
            // A module body writes its own scope, not a global of the program,
            // and a constant cannot be rebound at all. Both shapes are left to
            // the ordinary `set` path so its refusal and shadowing rules hold.
            if self.module_depth > 0 || self.constants.contains(target) {
                return Ok(false);
            }
        }
        let Some(before) = self.get_var_ref(target).cloned() else {
            return Ok(false);
        };
        if before.as_list().is_none() {
            return Ok(false);
        }
        // Evaluate the argument the ordinary path would evaluate second, after
        // taking the target's old handle exactly as evaluating the first
        // argument would have.
        let appended = self.evaluate(&args[1])?;
        // Any user binding named `push` — in a local scope or in the globals
        // table — shadows the standard builtin, exactly as it does on the
        // ordinary call path. This check runs *after* evaluating the argument
        // above because that expression can call a function that rebinds a
        // global `push` with `set`; deciding earlier would append in place and
        // ignore the new shadow that the ordinary call path resolves.
        // `globals` also holds the builtin placeholders
        // (`stdlib::builtins_for` binds every one as `Value::Builtin(name)`),
        // so checking `get_var("push").is_some()` alone would always be true
        // and disable this path; only a binding other than the placeholder
        // counts as a user shadow.
        let push_is_shadowed = self.local_function("push").is_some()
            || self.get_var_ref("push").is_some_and(|bound| {
                !matches!(
                    bound.kind_ref(),
                    Some(ValueKind::Builtin(name)) if name.as_str() == "push"
                )
            });
        let must_fall_back = push_is_shadowed
            || (self.asking_a_question && stdlib::is_effectful("push"))
            || !self
                .get_var_ref(target)
                .is_some_and(|current| current.ptr_eq(&before));
        if must_fall_back {
            // `self.call` resolves a user-declared `push`, enforces the question
            // guard, and sees the old left handle a real call would have had.
            let ordinary = self.call("push", vec![before, appended], false)?;
            self.set_var(target, ordinary)?;
            return Ok(true);
        }
        let span = self.span();
        let guard_args = [before.clone(), appended.clone()];
        crate::capability::guard("push", &guard_args, span)?;
        drop(guard_args);
        drop(before);
        if !target_is_local {
            // Record the write for import rollback and debugger frame listings
            // before the binding is mutated in place, exactly as `set_var` would.
            self.record_global(target);
        }
        runtime::append_through(span, target, self.get_var_mut(target), appended)?;
        if !target_is_local {
            if let Some(writes) = self.frame_writes.last_mut() {
                writes.insert(target.to_string());
            }
        }
        self.profile_builtin("push");
        Ok(true)
    }

    fn execute_statement_body(&mut self, stmt: &Statement) -> Result<Value> {
        match stmt {
            Statement::Say(expr) => {
                let value = self.evaluate(expr)?;
                let line = value.to_string();
                self.charge_output(&line)?;
                self.output.push(line);
                Ok(Value::Nothing())
            }
            Statement::Print(expr) => {
                let value = self.evaluate(expr)?;
                // A question is not a request to hear anything, and `print` is
                // the one way out of the value system that does not go through a
                // builtin: it is a statement, so `[Vm::is_effectful`] cannot
                // name it, and it writes where the line is rather than into the
                // output buffer [`Vm::run_quietly`] declines to flush. It is
                // evaluated and dropped — so a `print` inside a `to` function a
                // question called is as silent as one at the top level, and a
                // program's own `print` is untouched.
                if !self.asking_a_question {
                    crate::wasm::emit(&value.to_string());
                }
                Ok(Value::Nothing())
            }
            Statement::Send { value, channel } => {
                // The source reads `send <value> to <channel>`, so evaluate the
                // value first and the channel second; operand side effects run
                // in written order on both engines.
                let payload = self.evaluate(value)?;
                let handle = self.evaluate(channel)?;
                self.check_channel_profile()?;
                self.check_collection_channel_barrier()?;
                let holds_slot = self.holds_runnable_slot;
                crate::channel::send(
                    &self.channel_program,
                    &[handle, payload],
                    holds_slot,
                    self.cancel_token.as_ref(),
                )
                .map_err(|failure| failure.into_error(self.span()))?;
                Ok(Value::Nothing())
            }
            Statement::Set { name, value } => {
                if !self.try_fast_push_set(name, value)? {
                    let val = self.evaluate(value)?;
                    self.set_var(name, val)?;
                }
                Ok(Value::Nothing())
            }
            Statement::SetMultiple { names, values } => {
                let mut evaluated = Vec::with_capacity(values.len());
                for value in values {
                    evaluated.push(self.evaluate(value)?);
                }
                // Check every target before writing any of them. A constant
                // among the names refuses the whole statement, not the run of
                // names that happens to come after it in store order, so a
                // caught failure leaves no name of this statement bound.
                //
                // The check runs in the same reverse order the bytecode VM's
                // `STORE` run uses below, so when more than one target is a
                // constant both engines name the same one.
                for name in names.iter().rev() {
                    if !self
                        .locals
                        .iter()
                        .rev()
                        .any(|scope| scope.contains_key(name))
                        && self.module_depth == 0
                    {
                        self.refuse_constant_rebind(name)?;
                    }
                }
                // The bytecode compiler emits one `STORE` per name in reverse,
                // because the operand stack holds the values in source order and
                // a `STORE` takes the top one. Binding in the same order here
                // keeps the two engines' store order identical; the pre-check
                // above is what makes a failure leave nothing behind.
                for (name, val) in names.iter().rev().zip(evaluated.into_iter().rev()) {
                    self.set_var(name, val)?;
                }
                Ok(Value::Nothing())
            }
            Statement::Constant { name, value } => {
                let val = self.evaluate(value)?;
                self.bind_constant(name, val)?;
                Ok(Value::Nothing())
            }
            Statement::SetProperty {
                object,
                property,
                value,
            } => {
                let val = self.evaluate(value)?;
                // Records and objects both carry writable fields. The old
                // record-only match dropped a write to an object such as a
                // `path` or `matrix` value, so `set p.text to ...` ran and
                // changed nothing. `Value::set_field` handles both kinds with
                // the same copy-on-write rule; a kind without fields is left
                // alone, exactly as the record-only branch did.
                //
                // Mutate the binding's own handle when it is the binding the
                // write will land in. Reading it out by value first adds a
                // second strong handle, which forces `set_field` to copy and
                // rebind, detaching a live weak reference from the node it
                // names. Shapes whose write path can refuse or shadow (a
                // module body, an import rollback, a global constant) keep the
                // copy-and-rebind path so their existing rules are unchanged.
                let target_is_local = self
                    .locals
                    .iter()
                    .rev()
                    .any(|scope| scope.contains_key(object));
                // A field write mutates the value a constant names, so it is
                // refused even inside a module body where a plain `set` would
                // shadow the constant instead. A live local of the same name
                // shadows the constant and stays writable.
                if !target_is_local && self.constants.contains(object) {
                    self.refuse_constant_rebind(object)?;
                }
                let keep_rebind_path =
                    !target_is_local && (self.module_depth > 0 || !self.import_marks.is_empty());
                if !keep_rebind_path {
                    let changed = self
                        .get_var_mut(object)
                        .is_some_and(|target| target.set_field(property, val));
                    if changed && !target_is_local {
                        if let Some(writes) = self.frame_writes.last_mut() {
                            writes.insert(object.to_string());
                        }
                    }
                    return Ok(Value::Nothing());
                }
                if let Some(mut target) = self.get_var(object) {
                    if target.set_field(property, val) {
                        self.set_var(object, target)?;
                    }
                }
                Ok(Value::Nothing())
            }
            Statement::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let line = self.current_span.line;
                let column = self.current_span.column;
                let cond = self.evaluate(condition)?;
                // A `break` or a `skip` in either branch ends the branch as
                // well as the loop: the statements after it in the same branch
                // are not part of what the program meant to run. The signal is
                // left pending for the loop, which is what consumes it.
                if cond.is_truthy() {
                    self.record_branch(line, column, 0);
                    self.run_block(then_branch)?;
                } else {
                    self.record_branch(line, column, 1);
                    self.run_block(else_branch)?;
                }
                Ok(Value::Nothing())
            }
            Statement::Unless { condition, body } => {
                // The body is taken exactly when the condition is false, so a
                // true condition leaves the interpreter where it was.
                let line = self.current_span.line;
                let column = self.current_span.column;
                let cond = self.evaluate(condition)?;
                if !cond.is_truthy() {
                    self.record_branch(line, column, 0);
                    // Through `run_block`, like the `if` branches above: an
                    // `unless` body is a block, so a `break` or a `skip` written
                    // in it ends the statements after it as well as the loop.
                    // Run as a plain statement list it would leave the rest of
                    // the body going while the signal was already raised, which
                    // is a leak the bytecode VM — whose `unless` body compiles
                    // into the enclosing block, so its `BREAK`/`SKIP` jumps
                    // over the rest — does not have.
                    self.run_block(body)?;
                } else {
                    self.record_branch(line, column, 1);
                }
                Ok(Value::Nothing())
            }
            Statement::When {
                value,
                arms,
                otherwise,
            } => {
                // The subject is read once, before the first arm, so no arm can
                // see a value an earlier one would have computed.
                let subject = self.evaluate(value)?;
                for arm in arms {
                    // Each arm gets a scope of its own for the names its pattern
                    // binds. The scope is opened before the match and closed on
                    // every path out — a match that failed, a guard that was
                    // false, and an arm that ran — so a binding never escapes
                    // the arm that made it and a failed guard cannot leave a
                    // name behind for the next arm to read.
                    let scope_base = self.locals.len();
                    self.push_scope();
                    let mut bindings = Vec::new();
                    let matched =
                        crate::pattern::match_pattern(&arm.pattern, &subject, &mut bindings);
                    if matched {
                        for (name, bound) in &bindings {
                            self.declare(name);
                            self.set_var(name, bound.clone())?;
                        }
                        let guard_result = match &arm.guard {
                            Some(guard) => self.evaluate(guard).map(|value| value.is_truthy()),
                            None => Ok(true),
                        };
                        match guard_result {
                            Ok(true) => {
                                let outcome = self.run_block(&arm.body);
                                // The arm's scope is closed before a failure,
                                // return, break or skip leaves the statement, so
                                // an arm that failed half way through cannot
                                // leave a binding of its pattern behind for the
                                // rest of the program.
                                self.truncate_locals(scope_base);
                                outcome?;
                                // A `break` or `skip` raised inside the arm is
                                // left pending for the loop that owns it, exactly
                                // as one raised in an `if` branch is; the
                                // bytecode VM's arm body compiles inline, so it
                                // lands on the same loop.
                                return Ok(Value::Nothing());
                            }
                            Ok(false) => {}
                            Err(error) => {
                                self.truncate_locals(scope_base);
                                return Err(error);
                            }
                        }
                    }
                    self.truncate_locals(scope_base);
                }
                if let Some(body) = otherwise {
                    self.run_block(body)?;
                    return Ok(Value::Nothing());
                }
                Err(Error::Runtime(
                    "when statement matched no pattern and has no otherwise".to_string(),
                    self.span(),
                ))
            }
            Statement::ForEach {
                variable,
                iterable,
                body,
            } => {
                let items = expect_for_each_list(self.evaluate(iterable)?, self.span())?;
                let mut loop_iterations = 0;
                let len = items.len();
                for index in 0..len {
                    let Some(item) = items.value_at(index) else {
                        break;
                    };
                    self.charge_iteration(&mut loop_iterations, "for each")?;
                    if self.run_iteration(Some(variable), Some(item), body)?
                        == Some(LoopControl::Break)
                        || self.return_is_pending()
                    {
                        break;
                    }
                }
                Ok(Value::Nothing())
            }
            Statement::ParallelForEach {
                variable,
                iterable,
                body,
            } => {
                let items = self.evaluate(iterable)?;
                let function =
                    self.make_function(ANONYMOUS_FUNCTION, std::slice::from_ref(variable), body);
                self.run_parallel_collection("for_each", vec![items, function])?;
                Ok(Value::Nothing())
            }
            Statement::ForRange {
                variable,
                start,
                end,
                step,
                body,
            } => {
                let start_val = self.evaluate(start)?;
                let end_val = self.evaluate(end)?;
                let step_val = match step {
                    Some(s) => self.evaluate(s)?,
                    None => Value::Number(1.0),
                };

                let span = self.span();
                let start = expect_range_number(&start_val, "from", span)?;
                let end = expect_range_number(&end_val, "to", span)?;
                let step = expect_range_number(&step_val, "by", span)?;

                let mut i = start;
                let mut loop_iterations = 0;
                // The step's sign is the direction of travel, so a negative
                // `by` counts down. A zero step never leaves the bound, and the
                // iteration guard is what stops it: a range is not special
                // enough to get its own escape.
                while range_has_next(i, end, step) {
                    self.charge_iteration(&mut loop_iterations, "for each from")?;
                    let value = Value::number(i, self.span())?;
                    // One turn through `run_iteration`, so a `break` or a
                    // `skip` written in the body of this range leaves it, and
                    // the loop's variable is bound and released on every path.
                    if self.run_iteration(Some(variable), Some(value), body)?
                        == Some(LoopControl::Break)
                        || self.return_is_pending()
                    {
                        break;
                    }
                    // The stepped value is checked too: a step that
                    // overflows the counter is the same failure as one that
                    // would put an infinity in the loop variable.
                    i = finite_number(i + step, self.span())?;
                }
                Ok(Value::Nothing())
            }
            Statement::Repeat { count, body } => {
                let count_val = self.evaluate(count)?;
                // The turn count is the count truncated towards zero, and a
                // count that is not a number runs no times — see
                // `expect_repeat_count`, which the bytecode VM reads the same
                // count through.
                let turns = expect_repeat_count(&count_val, self.span())?;
                let mut loop_iterations = 0;
                for _ in 0..turns {
                    self.charge_iteration(&mut loop_iterations, "repeat")?;
                    if self.run_iteration(None, None, body)? == Some(LoopControl::Break)
                        || self.return_is_pending()
                    {
                        break;
                    }
                }
                Ok(Value::Nothing())
            }
            // `repeat ... until <condition>`: the body has its turn and the
            // condition is read afterwards, so the first turn is one whatever
            // the condition would have said before it ran. A turn is charged at
            // the top of the loop, before the body runs, which is where the
            // bytecode VM charges it too — the filler its `top` is.
            //
            // A `skip` starts the next turn without reading the condition,
            // because "skip" means the same thing in every loop: go on to the
            // top of this one. In a loop whose condition is at its top that
            // reads the condition; here it goes straight back to the body.
            Statement::RepeatUntil {
                body,
                condition,
                condition_span,
            } => {
                let mut loop_iterations = 0;
                loop {
                    self.charge_iteration(&mut loop_iterations, "repeat")?;
                    match self.run_iteration(None, None, body)? {
                        Some(LoopControl::Break) => break,
                        Some(LoopControl::Skip) => continue,
                        None => {}
                    }
                    if self.return_is_pending() {
                        break;
                    }
                    if self.evaluate_at(condition, *condition_span)?.is_truthy() {
                        break;
                    }
                }
                Ok(Value::Nothing())
            }
            Statement::While { condition, body } => {
                let mut loop_iterations = 0;
                while self.evaluate(condition)?.is_truthy() {
                    self.charge_iteration(&mut loop_iterations, "while")?;
                    if self.run_iteration(None, None, body)? == Some(LoopControl::Break)
                        || self.return_is_pending()
                    {
                        break;
                    }
                }
                Ok(Value::Nothing())
            }
            Statement::Break => {
                self.break_statements += 1;
                self.raise_loop_control("break", LoopControl::Break)?;
                Ok(Value::Nothing())
            }
            Statement::Skip => {
                self.skip_statements += 1;
                self.raise_loop_control("skip", LoopControl::Skip)?;
                Ok(Value::Nothing())
            }
            Statement::Return(expr) | Statement::GiveBack(expr) => {
                let value = match expr {
                    Some(e) => self.evaluate(e)?,
                    None => Value::Nothing(),
                };
                // At the top level there is no function to leave, so the value
                // stays the statement's own and the program carries on exactly
                // as it did before this statement could unwind.
                if self.call_depth > 0 {
                    self.return_value = Some(value);
                    Ok(Value::Nothing())
                } else {
                    Ok(value)
                }
            }
            Statement::Function {
                name,
                params,
                body,
                cache,
                needs,
                guarantees,
                ..
            } => {
                // The cache lives in the function value, so rebinding a name
                // drops the memory of the declaration that had it and a loop
                // that declares a cached function cannot grow an unreachable
                // cache per turn. A closure that escaped keeps its own memory
                // because the clone it escaped as shares this value's cache.
                let function = match (
                    cache,
                    (self.make_function_with_contracts(
                        name,
                        params,
                        body,
                        needs,
                        guarantees,
                        self.span(),
                    ))
                    .into_kind(),
                ) {
                    (Some(capacity), ValueKind::Function(function)) => {
                        Value::Function(Box::new((*function).with_cache(*capacity)))
                    }
                    (_, function) => Value::from_kind(function),
                };
                self.declare(name);
                self.set_var(name, function)?;

                Ok(Value::Nothing())
            }
            Statement::AsyncFunction {
                name,
                params,
                body,
                cache,
                needs,
                guarantees,
                ..
            } => {
                if !needs.is_empty() || !guarantees.is_empty() {
                    return Err(Error::Parser(
                        crate::fiber::ASYNC_CONTRACTS_UNSUPPORTED.to_string(),
                        self.span(),
                    ));
                }
                let function = match (
                    cache,
                    (self.make_function_with_contracts(
                        name,
                        params,
                        body,
                        needs,
                        guarantees,
                        self.span(),
                    ))
                    .into_kind(),
                ) {
                    (Some(capacity), ValueKind::Function(function)) => {
                        Value::Function(Box::new((*function).with_cache(*capacity).with_async()))
                    }
                    (_, ValueKind::Function(function)) => {
                        Value::Function(Box::new((*function).with_async()))
                    }
                    (_, function) => Value::from_kind(function),
                };
                self.declare(name);
                self.set_var(name, function)?;

                Ok(Value::Nothing())
            }
            Statement::Method {
                name,
                params,
                body,
                cache,
                needs,
                guarantees,
                ..
            } => {
                let method = match (
                    cache,
                    (self.make_function_with_contracts(
                        name,
                        params,
                        body,
                        needs,
                        guarantees,
                        self.span(),
                    ))
                    .into_kind(),
                ) {
                    (Some(capacity), ValueKind::Function(function)) => {
                        Value::Function(Box::new((*function).with_cache(*capacity)))
                    }
                    (_, method) => Value::from_kind(method),
                };
                self.set_var(name, method)?;
                Ok(Value::Nothing())
            }
            Statement::Has { name, .. } => Err(Error::Runtime(
                format!("'has {name}' is only valid inside an object declaration"),
                self.span(),
            )),
            Statement::Object {
                name,
                extends,
                body,
            } => self.declare_object(name, extends.as_ref(), body),
            Statement::Using {
                resource,
                name,
                body,
            } => {
                // The resource is read once, in the enclosing scope, then bound
                // to `name` in a scope of its own for the body.
                let value = self.evaluate(resource)?;
                let scope_base = self.locals.len();
                self.push_scope();
                self.declare(name);
                self.set_var(name, value.clone())?;
                let outcome = self.run_block(body);
                // Hold whatever the body was unwinding while close runs, so a
                // return or loop signal does not stop the cleanup and a signal
                // raised inside close itself is distinguishable.
                let pending_loop = self.loop_control.take();
                let pending_return = self.return_value.take();
                let close_outcome = self.call_resource_close(&value);
                self.truncate_locals(scope_base);
                match close_outcome {
                    Err(error) => {
                        // A failing close replaces whatever was unwinding.
                        self.loop_control = None;
                        self.return_value = None;
                        Err(error)
                    }
                    Ok(_) => match outcome {
                        Err(error) => {
                            self.loop_control = None;
                            self.return_value = None;
                            Err(error)
                        }
                        Ok(_) => {
                            self.loop_control = pending_loop;
                            self.return_value = pending_return;
                            Ok(Value::Nothing())
                        }
                    },
                }
            }
            Statement::Try {
                body,
                catch_var,
                catch_kind,
                catch_body,
                finally_body,
            } => {
                // All three of the protected code, the catch and the finally run
                // through `run_block`, so a `break` or a `skip` written in any of
                // them stops the rest of that block. An abrupt exit from the
                // protected region is not a failure: the catch does not run, the
                // finally does, and the signal stays pending for the loop.
                let failure = self.run_block(body).err();

                // A catch is PRESENT whenever the parser saw one, which is not the
                // same as catch_var being Some: `catch` with no name binding parses
                // to catch_var == None with a non-empty body. Testing the Option
                // therefore (a) never ran a bare catch and (b) fell through to
                // `Ok(Value::Nothing())` below, silently swallowing the error. A
                // swallowed error is the interpreter lying about what happened.
                let has_catch = catch_var.is_some() || !catch_body.is_empty();

                if let Some(failure) = failure {
                    // A typed handler is a handler only for the kinds it names.
                    // One that does not match is not a handler at all, and the
                    // failure it declined belongs to whatever is written around
                    // it — which is the same road a `try` with no `catch` hands
                    // it down, and the same road both engines walk it.
                    let declined = catch_kind.is_some_and(|kind| !kind.matches(&failure));

                    // No catch to handle it, or one that declined it. The
                    // `finally` is owed anyway: a
                    // `try ... finally` promises its cleanup whatever the region
                    // does, and returning above `run_finally_body` skipped it on
                    // exactly the path where the cleanup is wanted — the region
                    // failing is what left the thing to clean up. The failure is
                    // propagated *after* the cleanup rather than instead of it,
                    // which is also what an enclosing `try` written around this
                    // one expects: `?` hands the failure to it, and it is the
                    // `catch` there that decides what the program does next.
                    if !has_catch || declined {
                        self.run_finally_body(finally_body)?;
                        // A cleanup that left the region abruptly is the way the
                        // region was left, so the failure is not the one leaving
                        // it and there is nothing for an enclosing `catch` to
                        // handle — propagating it would run that handler *after*
                        // being told to go, which is what the bytecode VM does
                        // not do and what the two engines disagreed about. This
                        // is the replacement a failing cleanup already makes
                        // ("a failing finally still leaves the outer try to catch
                        // the failure", `tests/test_control_flow.rb`), with an
                        // abrupt exit in place of a failure: the signal is
                        // pending exactly when the cleanup raised one, because a
                        // body that raised one instead of failing never got here.
                        // A `give back` or `return` in the cleanup leaves the
                        // region the same way, so it drops the failure too: the
                        // return is owed to the caller and the failure has no
                        // region left to be reported in.
                        if self.loop_control.is_none() && self.return_value.is_none() {
                            return Err(failure);
                        }
                        return Ok(Value::Nothing());
                    }
                    if let Err(catch_failure) =
                        self.run_catch_body(*catch_kind, catch_var.as_deref(), &failure, catch_body)
                    {
                        // The handler is part of the `try`, so its `finally` is
                        // owed when the handler itself fails too. The cleanup
                        // runs first; its own failure replaces the handler's,
                        // and an abrupt exit from it drops the handler's failure
                        // the same way it drops the protected region's.
                        self.run_finally_body(finally_body)?;
                        if self.loop_control.is_none() && self.return_value.is_none() {
                            return Err(catch_failure);
                        }
                        return Ok(Value::Nothing());
                    }
                }

                self.run_finally_body(finally_body)?;

                Ok(Value::Nothing())
            }
            Statement::Import(items) => {
                for item in items {
                    if self.importing.iter().any(|name| name == &item.name) {
                        // A module reaching itself is a cycle, and saying so is
                        // the difference between a clean error and a walk that
                        // never ends. The scan is over the chain of imports
                        // currently being loaded, which is as deep as the
                        // chain of module files — a bounded walk, not a walk
                        // that grows with the program.
                        return Err(Error::Runtime(
                            format!("Circular import of module '{}'", item.name),
                            self.span(),
                        ));
                    }

                    // The manifest is resolved once for the whole run — see
                    // `Vm::pins` — and every import here is answered from that
                    // one resolution. An `Err` is a manifest this program cannot
                    // be resolved from, and is passed on rather than ignored,
                    // because the answer to "that module cannot be resolved"
                    // must not be an import of whichever file happens to be at
                    // `modules/<name>.rb`.
                    let pinned = self.pins.module(&item.name)?;
                    // A module the program declares owns its name: an import
                    // uses the declaration rather than a same-named file. This
                    // is what makes a bundle run the code it embedded even when
                    // a sibling `modules/` directory is still present.
                    if self.context.declared_modules.contains_key(&item.name) {
                        // Nothing to load; the declaration is already live.
                    } else if let Some(path) =
                        module_file_in(&self.root, pinned.as_deref(), &item.name)
                    {
                        // The path is there but may not be readable: that is an
                        // Io error, not a miss, so it is reported rather than
                        // folded into the "cannot find" below.
                        let span = self.span();
                        self.load_module(&path, &item.name, span)?;
                    } else if !stdlib::is_module(&item.name) {
                        return Err(Error::Runtime(
                            format!("Cannot find module '{}'", item.name),
                            self.span(),
                        ));
                    }

                    let target_name = item.alias.clone().unwrap_or_else(|| item.name.clone());
                    // The alias is a name for the module, so a call through it
                    // reaches the module it names.
                    self.set_module_alias(target_name.clone(), item.name.clone());
                    // The module's own name names it too — `import json as J`
                    // leaves `json.parse` working — unless the program has bound
                    // that name already, which is the shadowing rule every
                    // declaration in the language follows.
                    if !self.context.module_aliases.contains_key(&item.name) {
                        self.set_module_alias(item.name.clone(), item.name.clone());
                    }

                    // A module this program declared has no file to read, so
                    // its published members are copied to the alias's own
                    // `alias_member` names here rather than by the loader.
                    if let Some(declared) = self.context.declared_modules.get(&item.name) {
                        let members: Vec<(String, String, Value)> = declared.members.clone();
                        for (member, _, value) in members {
                            self.publish_member(&target_name, &member, value);
                        }
                    }

                    // The names the import itself binds go through the same
                    // refusal as the names the module contributes: they are
                    // program-level names like they are. A name the program
                    // already holds is that program's, and an import does not
                    // take it over.
                    if self.get_var(&item.name).is_none() {
                        self.bind_module_name(&item.name, Value::Nothing())?;
                    }
                    if self.get_var(&target_name).is_none() {
                        self.bind_module_name(&target_name, Value::Nothing())?;
                    }
                }
                Ok(Value::Nothing())
            }
            Statement::Module { name, body } => self.declare_module(name, body),
            // An `export` outside a module declaration publishes nothing: there
            // is no module for it to publish into.
            Statement::Export { .. } => Ok(Value::Nothing()),
            Statement::Test { name: _, body } => {
                // Execute test body
                self.run_block(body)?;
                Ok(Value::Nothing())
            }
            Statement::Expr(expr) => self.evaluate(expr),
        }
    }

    /// The `catch` body of a `try`, in a scope of its own, with `catch_var`
    /// bound to the failure if there is one to bind.
    ///
    /// An untyped handler binds the word `error` — the text it has always bound,
    /// so `say error` in a handler written before typed failures still prints
    /// what it printed. A typed handler binds the failure itself: the record of
    /// its kind, its message and where it happened, which is the value there is
    /// something to read the kind off.
    ///
    /// The scope is truncated rather than popped on the way out, so a `catch`
    /// that fails part way through — or that a `break` leaves part way through
    /// — does not leave the name it binds alive in the enclosing block.
    fn run_catch_body(
        &mut self,
        catch_kind: Option<FailureKind>,
        catch_var: Option<&str>,
        failure: &Error,
        catch_body: &[Stmt],
    ) -> Result<()> {
        let bound = match catch_kind {
            Some(_) => failure_value(failure),
            None => Value::Text("error".to_string()),
        };
        let scope_base = self.locals.len();
        self.push_scope();
        self.nested_fiber_driver_depth += 1;
        let outcome = match catch_var {
            Some(var) => {
                self.declare(var);
                self.set_var(var, bound)
            }
            None => Ok(()),
        }
        .and_then(|()| self.run_block(catch_body));
        self.nested_fiber_driver_depth -= 1;
        self.truncate_locals(scope_base);
        outcome?;
        Ok(())
    }

    /// The `finally` body of a `try`, on the way out of its region however the
    /// region was left — by its own end, by a failure its `catch` handled, or by
    /// a `break` or a `skip` passing through it.
    ///
    /// A pending signal is *held* across the body rather than left in place while
    /// it runs. Two things depend on that. The cleanup is owed, so every
    /// statement of it runs: a field left pending would stop the block after its
    /// first statement, which is a `finally` that cleans up one thing and not the
    /// other. And the `finally` is a block in its own right, so a `break` written
    /// in it ends *it* — the statements after it in the same block — and names
    /// the loop the signal already named, which is then still that loop's to
    /// consume.
    /// Calls the zero-argument `close` function held by a `using` resource.
    ///
    /// The resource protocol is a `close` field holding a function value, the
    /// shape a record literal `{close: to () ... end}` names and the same field
    /// the bytecode compiler reads in its generated cleanup block.
    fn call_resource_close(&mut self, resource: &Value) -> Result<Value> {
        let close = crate::runtime::resource_close(self.span(), resource)?;
        match close.kind_ref() {
            Some(ValueKind::Function(function)) => {
                let function = function.as_ref().clone();
                self.call_user_function("close", &function, &[])
            }
            Some(ValueKind::Builtin(name)) => {
                let name = name.clone();
                self.call(&name, Vec::new(), false)
            }
            _ => unreachable!("resource_close returned a non-callable value"),
        }
    }

    fn run_finally_body(&mut self, finally_body: &[Stmt]) -> Result<()> {
        let pending = self.loop_control.take();
        // A `return` unwinding out of the protected region is held while the
        // cleanup runs, so the cleanup's statements all run; one written in the
        // cleanup itself replaces the value being carried, which is what "the
        // nearest statement to it asked for that" means for a return too.
        let pending_return = self.return_value.take();
        self.nested_fiber_driver_depth += 1;
        let outcome = self.run_block(finally_body);
        self.nested_fiber_driver_depth -= 1;
        if outcome.is_ok() {
            // A signal the `finally` raised replaces the one it was holding rather
            // than joining it: there is one loop to act on it, and the nearest
            // statement to it asked for that. A `break`/`skip` in the cleanup
            // therefore drops a suspended return — after the loop ends the
            // function carries on rather than delivering the old value — and a
            // `return` in the cleanup drops a suspended loop signal.
            if self.loop_control.is_some() {
                self.return_value = None;
            } else if self.return_value.is_some() {
                self.loop_control = None;
            } else {
                self.loop_control = pending;
                self.return_value = pending_return;
            }
        } else {
            // A cleanup that fails replaces whatever was unwinding: the return
            // or loop control that sent the program through the `finally` never
            // completed, so it must not resume after an enclosing `catch` takes
            // the failure. The failure itself is what leaves the region below.
            self.loop_control = None;
            self.return_value = None;
        }
        outcome?;
        Ok(())
    }

    /// Runs `statements` and answers what the last of them produced.
    ///
    /// Stops at the first `break` or a `skip` one of them raises and leaves the
    /// signal pending, because the block is not the thing that consumes it — the
    /// loop is. The signal is reported through [`Vm::loop_control`] for the
    /// caller to hand over, rather than returned here, so that every block in
    /// the language stops at one and none of them can swallow it.
    fn execute_statements(&mut self, statements: &[Stmt]) -> Result<Value> {
        let mut result = Value::Nothing();
        for stmt in statements {
            result = self.execute_statement(stmt)?;
            if self.loop_control.is_some() || self.return_is_pending() {
                return Ok(result);
            }
        }
        Ok(result)
    }

    /// Whether a `give back`/`return` is unwinding towards the caller.
    ///
    /// Every loop asks this after a turn: the return was raised somewhere in
    /// the body, so the rest of the loop's turns must not run and the pending
    /// value has to keep travelling outwards until the call frame that owns it
    /// takes it. Reading the field through one predicate keeps the loops and
    /// the `finally` unwinder from drifting about what "a return is pending"
    /// means, which is the whole reason a return can no longer be mistaken for
    /// an ordinary statement value.
    fn return_is_pending(&self) -> bool {
        self.return_value.is_some()
    }

    fn evaluate(&mut self, expr: &Expr) -> Result<Value> {
        match expr {
            Expr::Number(n) => Value::number(*n, self.span()),
            Expr::Text(s) => Ok(Value::Text(s.as_str())),
            Expr::YesNo(b) => Ok(Value::YesNo(*b)),
            Expr::Nothing => Ok(Value::Nothing()),
            Expr::Variable(name, _) => self.get_var(name).ok_or_else(|| {
                if name == "$_" {
                    Error::Runtime(
                        "no last result yet; '$_' names the last successful value and no line has produced one.".to_string(),
                        self.span(),
                    )
                } else {
                    Error::Runtime(format!("Unknown variable '{}'", name), self.span())
                }
            }),
            Expr::Binary { op, left, right } => {
                let l = self.evaluate(left)?;
                let r = self.evaluate(right)?;
                self.binary_op(op, l, r)
            }
            Expr::Unary { op, expr } => {
                let v = self.evaluate(expr)?;
                self.unary_op(op, v)
            }
            Expr::Call { name, args } => {
                let arg_values: Result<Vec<Value>> =
                    args.iter().map(|a| self.evaluate(a)).collect();
                self.call(name, arg_values?, false)
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
            } => self.call_method(receiver, method, args),
            Expr::Property { object, property } => {
                if let Expr::Variable(name, _) = object.as_ref() {
                    if let Some(result) = self.module_member_property(name, property) {
                        return result;
                    }
                }
                let obj = self.evaluate(object)?;
                runtime::property(self.span(), obj, property)
            }
            Expr::Index { object, index } => {
                let obj = self.evaluate(object)?;
                let idx = self.evaluate(index)?;
                runtime::index(self.span(), obj, idx)
            }
            Expr::InterpolatedText(parts) => {
                let mut result = String::new();
                for part in parts {
                    result.push_str(&self.evaluate(part)?.to_string());
                }
                Ok(Value::Text(result))
            }
            Expr::List(items) => {
                let values: Result<Vec<Value>> = items.iter().map(|i| self.evaluate(i)).collect();
                Ok(Value::list(values?))
            }
            Expr::Record(fields) => {
                let mut record = Fields::new();
                for (key, value) in fields {
                    record.insert(key.clone(), self.evaluate(value)?);
                }
                Ok(Value::record(record))
            }
            // The literal captures exactly where it is written, the same way a
            // named declaration does: `make_function` copies the live scopes,
            // so a literal passed to `map` sees its own environment rather than
            // whatever the caller binds.
            Expr::FunctionLiteral { params, body } => {
                Ok(self.make_function(ANONYMOUS_FUNCTION, params, body))
            }
            // The guarded call's own failure is discarded and becomes `nothing`.
            //
            // Three things are not "its own failure" and are re-raised rather than
            // discarded. A `break` or a `skip` inside the call is not a failure at
            // all, so a guarded call that leaves the loop still leaves the loop.
            // A failed `expect` is a test result rather than an error, and the
            // harness reads it off this VM rather than off the returned error — so
            // discarding it here would report a red test green, which is the one
            // thing a guard must never do. A resource limit is the host refusing
            // to keep going rather than this call going wrong: a recursion stopped
            // at the call-depth limit has not "carried on", and yielding `nothing`
            // for it would report the limit as a successful value and leave the
            // program running against a bound it has already reached.
            Expr::MightFail(inner) => {
                let assertions_before = self.assertions_failed;
                match self.evaluate(inner) {
                    Ok(value) => Ok(value),
                    Err(failure) => {
                        // A count rather than a yes/no, because once one failed
                        // `expect` is recorded the yes/no form cannot tell a
                        // later failure that is a test result from one that is
                        // not: a second failing `expect` inside a guard written
                        // after the first would be discarded as "already
                        // asserted", reporting a red test green. Only a count
                        // that has gone up names a result this expression
                        // recorded.
                        let asserted_now = self.assertions_failed > assertions_before;
                        if self.loop_control.is_some()
                            || asserted_now
                            || failure.is_resource_limit()
                        {
                            return Err(failure);
                        }
                        Ok(Value::Nothing())
                    }
                }
            }
            Expr::ChannelCreate { capacity } => {
                let args = match capacity {
                    Some(capacity) => vec![self.evaluate(capacity)?],
                    None => Vec::new(),
                };
                self.check_channel_profile()?;
                self.check_collection_channel_barrier()?;
                crate::channel::create(&self.channel_program, &args)
                    .map_err(|failure| failure.into_error(self.span()))
            }
            Expr::ChannelReceive { channel } => {
                let handle = self.evaluate(channel)?;
                self.check_channel_profile()?;
                self.check_collection_channel_barrier()?;
                let holds_slot = self.holds_runnable_slot;
                crate::channel::receive(
                    &self.channel_program,
                    &[handle],
                    holds_slot,
                    self.cancel_token.as_ref(),
                )
                .map_err(|failure| failure.into_error(self.span()))
            }
            Expr::Spawn { call, .. } => self.evaluate_spawn(call),
            Expr::Await { task } => {
                let task = self.evaluate(task)?;
                self.await_task(task)
            }
            Expr::Expect { actual, expected } => {
                let a = self.evaluate(actual)?;
                let e = self.evaluate(expected)?;
                match crate::testing::assertions::assert_values_equal(&e, &a) {
                    Ok(()) => Ok(Value::Nothing()),
                    Err(failure) => {
                        self.expectation_failure = Some(failure.clone());
                        self.assertions_failed += 1;
                        Err(Error::Runtime(failure.to_string(), self.span()))
                    }
                }
            }
        }
    }

    /// Evaluates `expr`, reporting any failure in it against `span` rather than
    /// against the statement being executed.
    ///
    /// Nearly every expression is written on the line of the statement that holds
    /// it, so [`Vm::evaluate`] answers for all of them. A `repeat ... until` is
    /// the one place it does not: its condition is on the `until` line, at the
    /// bottom of the loop, so a failure there belongs to the line its author wrote
    /// it on rather than to the `repeat` that opens the loop.
    fn evaluate_at(&mut self, expr: &Expr, span: Span) -> Result<Value> {
        let previous_span = std::mem::replace(&mut self.current_span, span);
        let result = self.evaluate(expr);
        self.current_span = previous_span;
        result
    }

    fn binary_op(&self, op: &BinaryOp, left: Value, right: Value) -> Result<Value> {
        runtime::binary_op(self.span(), op, left, right)
    }

    fn unary_op(&self, op: &UnaryOp, value: Value) -> Result<Value> {
        runtime::unary_op(self.span(), op, value)
    }

    fn call(&mut self, name: &str, mut args: Vec<Value>, from_module: bool) -> Result<Value> {
        // A function the program declared in a live scope is the meaning of
        // this name, exactly as it is for a read of it. Asking the builtins
        // first would let a standard-library function answer a call the
        // program wrote — see [`Vm::local_function`].
        if let Some(function) = self
            .local_function(name)
            .or_else(|| self.global_function(name))
        {
            return self.call_user_function(name, &function, &args);
        }
        if !from_module && stdlib::is_module_only_builtin(name) {
            // The internal module-only name is not part of the flat surface, but
            // a program may still declare a function or binding of that exact
            // spelling — these are ordinary identifiers. The declaration wins,
            // as it did before the utilities were stored under this name; only a
            // call with nothing declared behind it is refused.
            let declared = self
                .get_var_ref(name)
                .and_then(|value| match value.kind_ref() {
                    Some(ValueKind::Function(function)) => Some(function.as_ref().clone()),
                    _ => None,
                });
            if let Some(function) = declared {
                return self.call_user_function(name, &function, &args);
            }
            return Err(Error::Runtime(
                format!("Unknown function '{}'", name),
                self.span(),
            ));
        }
        // A parallel collection worker is speculatively executed and replayed
        // at the ordered merge, so no effectful standard-library call may run
        // inside it. The analyzer rejects the syntactic cases; this runtime
        // check closes the path where a callable is carried in a value (a
        // record field, a list element, or a function return).
        self.check_collection_effect_barrier(name)?;
        // The one place a builtin is reached, so it is the one place a refusal
        // has to be. See `Vm::refuse_effectful_builtins`: a question must not
        // change the world, and this fires before the effect rather than after
        // it. A name that is not effectful costs one table lookup and is the
        // overwhelmingly common case.
        if self.asking_a_question && stdlib::is_effectful(name) {
            return Err(Error::Runtime(
                format!(
                    "{} does something outside the value it answers, and this is a question \
                     about a value rather than a line to run",
                    name
                ),
                self.span(),
            ));
        }
        // `append` writes through a binding, so it needs the frame the free
        // `runtime::builtin` does not have; every other builtin is asked first.
        if name == "append" {
            return self.profile_builtin_scope("append", |vm| {
                let span = vm.span();
                let target = runtime::append_target(span, &args)?;
                runtime::append_through(span, target, vm.get_var_mut(target), args[1].clone())?;
                Ok(Value::Nothing())
            });
        }
        // `stdlib::builtin` is the one place a builtin name resolves, so a name
        // answered here cannot be missing from the bytecode VM. `runtime::builtin`
        // alone answers only the names that need a `Result`; the rest are
        // `stdlib::builtin_function`'s, and until this call existed they were
        // registered in the global table and answered by nothing.
        // The higher-order list calls (`map`, `filter`, `reduce`) are excluded
        // here and answered below: each is registered as a builtin name but has
        // to *call* a Redblue function, which the shared resolver cannot do.
        // Asking the resolver first would turn a working call into a refusal.
        if let Some(operation) = stdlib::list_operation(name) {
            return self.profile_builtin_scope(operation, |vm| match operation {
                "map" => vm.map_builtin(&mut args),
                "filter" => vm.filter_builtin(&mut args),
                "reduce" => vm.reduce_builtin(&args),
                _ => Err(Error::Runtime(
                    format!("Unknown function '{}'", name),
                    vm.span(),
                )),
            });
        }

        // The arguments were evaluated into a vector this call owns, so the
        // owning entry point can hand their handles over and a list
        // transformation can rewrite its buffer in place when this call holds
        // the only handle to it. See [`crate::stdlib::builtin_for_owned`].
        if let Some(value) = stdlib::builtin_for_owned(
            self.profile,
            self.span(),
            stdlib::resolve(name),
            &mut args,
            self.get_var(name).is_some(),
        )? {
            self.profile_builtin(stdlib::resolve(name));
            return Ok(value);
        }
        if let Some(value) = stdlib::builtin_for_with_user_binding(
            self.profile,
            self.span(),
            stdlib::resolve(name),
            &args,
            self.get_var(name).is_some(),
        )? {
            self.profile_builtin(stdlib::resolve(name));
            return Ok(value);
        }
        let function = self
            .get_var_ref(name)
            .and_then(|value| match value.kind_ref() {
                Some(ValueKind::Function(function)) => Some(function.as_ref().clone()),
                _ => None,
            });
        match function {
            Some(function) => self.call_user_function(name, &function, &args),
            None => Err(Error::Runtime(
                format!("Unknown function '{}'", name),
                self.span(),
            )),
        }
    }

    /// `map(list, function)` — the higher-order builtin, in the three spellings
    /// `SPEC.md` uses: `map(xs, f)`, `list.map(xs, f)` and `[1, 2, 3].map(f)`.
    /// The fourth, `xs.map(f)`, takes the list from the name rather than as an
    /// argument and is answered by [`Vm::call_method`], which is where the
    /// receiver is in hand.
    ///
    /// It lives here rather than in `runtime::builtin` because applying a
    /// Redblue function needs this walker's captured scopes and its call-depth
    /// budget. The function runs once per element in order and its result
    /// becomes the mapped element; a failure inside it fails the whole call,
    /// with the depth released as `call_user_function` releases it.
    ///
    /// The list is the receiver and is matched here; the function is the
    /// argument and is left to [`stdlib::map_function`], which is also what the
    /// method spelling asks. One operation has one wording: `map(xs, 5)` and
    /// `xs.map(5)` both name the `5`, and `map(xs, f, extra)` says how many
    /// arguments it was given instead of only that the shape was wrong. Only a
    /// first argument that is not a list is refused here, because that is the
    /// receiver and no argument check could describe it.
    fn map_builtin(&mut self, args: &mut [Value]) -> Result<Value> {
        let [first, rest @ ..] = args else {
            return Err(Error::Runtime(
                "map requires a list and a function".to_string(),
                self.span(),
            ));
        };
        if !matches!(first.kind_ref(), Some(ValueKind::List(_))) {
            return Err(Error::Runtime(
                "map requires a list and a function".to_string(),
                self.span(),
            ));
        }

        let function = stdlib::map_function(rest)
            .map_err(|message| Error::Runtime(message, self.span()))?
            .clone();
        let span = self.span();
        // The arguments were evaluated into a vector this call owns, so the
        // list receiver can be moved into the consuming transform and rewrite
        // its buffer in place when this call holds the only handle to it.
        let receiver = std::mem::replace(first, Value::Nothing());
        receiver.into_mapped_at(span, |item| {
            self.call_user_function(&function.name, &function, std::slice::from_ref(&item))
        })
    }

    /// `filter(list, predicate)` — the higher-order builtin behind both the flat
    /// spelling and `list.filter`.
    ///
    /// The predicate runs once per item in input order, and only its truthiness
    /// is asked. A unique receiver is compacted in place; a receiver still
    /// shared with another binding copies so that binding keeps its items. A
    /// failure inside the predicate fails the whole call before any partial
    /// answer can be returned.
    fn filter_builtin(&mut self, args: &mut [Value]) -> Result<Value> {
        let [first, rest @ ..] = args else {
            return Err(Error::Runtime(
                "filter requires a list and a function".to_string(),
                self.span(),
            ));
        };
        if !matches!(first.kind_ref(), Some(ValueKind::List(_))) {
            return Err(Error::Runtime(
                "filter requires a list and a function".to_string(),
                self.span(),
            ));
        }
        let function = stdlib::list_function("filter", rest)
            .map_err(|message| Error::Runtime(message, self.span()))?
            .clone();
        let span = self.span();
        let receiver = std::mem::replace(first, Value::Nothing());
        receiver.into_filtered_at(span, |item| {
            let accepted =
                self.call_user_function(&function.name, &function, std::slice::from_ref(&item))?;
            Ok(accepted.is_truthy())
        })
    }

    /// `reduce(list, function)`, `reduce(list, function, start)` and the
    /// equivalent `reduce(list, start, function)`.
    ///
    /// With a start value every item is folded onto it; without one the first
    /// item is the accumulator and the remaining items are folded. An empty list
    /// without a start value has nothing to fold from and is refused by name.
    /// When the start value is itself a function the two orders have the same
    /// shape, so the documented reducer-first order wins: the first function is
    /// the reducer and the second is the start value.
    fn reduce_builtin(&mut self, args: &[Value]) -> Result<Value> {
        let [first, rest @ ..] = args else {
            return Err(Error::Runtime(
                "reduce requires a list and a function".to_string(),
                self.span(),
            ));
        };
        let Some(items) = first.as_list() else {
            return Err(Error::Runtime(
                "reduce requires a list and a function".to_string(),
                self.span(),
            ));
        };
        let (function, initial) =
            stdlib::reduce_parts(rest).map_err(|message| Error::Runtime(message, self.span()))?;

        let mut remaining = items.iter();
        let mut accumulator = match initial {
            Some(start) => start.clone(),
            None => remaining.next().cloned().ok_or_else(|| {
                Error::Runtime(
                    "reduce requires a non-empty list when no start value is given".to_string(),
                    self.span(),
                )
            })?,
        };
        for item in remaining {
            accumulator =
                self.call_user_function(&function.name, function, &[accumulator, item.clone()])?;
        }
        Ok(accumulator)
    }

    /// Runs the body of a user function `name` in its own scope and returns the
    /// value of its last statement.
    ///
    /// The call depth is checked first and released again on every exit path,
    /// including an error, so a caught failure leaves the counter balanced.
    /// Resolves `receiver.method(args)`.
    ///
    /// A receiver that names a declared `object` is a method call on that
    /// type: the method is the one the nearest declaration of that name
    /// provides, and `this` is bound to the receiver for the length of the
    /// call. A receiver that names no object is a module function, spelled
    /// `module_function` — which is what `files.read` and `time.now` are.
    /// A receiver that reaches no module function but holds a **list** is the
    /// method spelling of the higher-order builtin, which is what `xs.map(f)`
    /// is and what SPEC.md's "First-Class Functions" section introduces
    /// function values with. Anything else is an error rather than a guess.
    fn call_method(&mut self, receiver: &Expr, method: &str, args: &[Expr]) -> Result<Value> {
        let arg_values: Result<Vec<Value>> = args.iter().map(|a| self.evaluate(a)).collect();
        let args = arg_values?;

        let name = match receiver {
            Expr::Variable(name, _) if name == "this" => self
                .get_var_ref(THIS_TYPE_NAME)
                .and_then(Value::as_text)
                .map(str::to_string)
                .unwrap_or_else(|| name.clone()),
            Expr::Variable(name, _) => name.clone(),
            _ => {
                let this = self.evaluate(receiver)?;
                // `xs.map(f)` is the method spelling of the higher-order builtin,
                // and a list is the one receiver that is not an object and still
                // has a method. Every other receiver is still the error below.
                if method == "map" && matches!(this.kind_ref(), Some(ValueKind::List(_))) {
                    let function = stdlib::map_function(&args)
                        .map_err(|message| Error::Runtime(message, self.span()))?
                        .clone();
                    return self.profile_builtin_scope("map", move |vm| {
                        let span = vm.span();
                        this.into_mapped_at(span, |item| {
                            vm.call_user_function(
                                &function.name,
                                &function,
                                std::slice::from_ref(&item),
                            )
                        })
                    });
                }
                return Err(Error::Runtime(
                    format!(
                        "Cannot call method '{}' on {}, which is not an object",
                        method, this
                    ),
                    self.span(),
                ));
            }
        };

        let object = match self.context.objects.get(&name) {
            Some(object) => object.clone(),
            None => {
                // A module function: the receiver names a module, so the
                // function is `module_function`. An alias is resolved to the
                // module it names first, so `import json as J` then
                // `J.parse(..)` reaches the same function `json.parse(..)`
                // does.
                let module = self
                    .context
                    .module_aliases
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| name.clone());
                let qualified = qualified_member(&module, method);
                // A member the module marked `private` is not published, and
                // the refusal names the boundary rather than pretending the
                // member does not exist: the module defines it, and a reader
                // who wrote `Module.member` needs to know why it is out of
                // reach. Only an imported module file carries its declaration
                // with it; a declared module publishes exactly its `export`.
                if self.member_is_private(&module, method) {
                    return Err(Error::Runtime(
                        format!("Module '{module}' member '{method}' is private"),
                        self.span(),
                    ));
                }
                // A profile that omits this module refuses the call by name
                // before the dotted-call rule or the internal fiber dispatch,
                // which would otherwise report the member as missing from a
                // module the language does have or run a primitive the profile
                // withheld. A module the program declared itself is the
                // program's own and is left to that rule.
                if !self.declares_module(&module) {
                    if let Some(message) = stdlib::profile_module_error(self.profile, &module) {
                        return Err(Error::Runtime(message, self.span()));
                    }
                }
                if module == crate::fiber::MODULE && !self.declares_module(&module) {
                    return self.call_fiber_module(method, args);
                }
                if module == crate::channel::MODULE && !self.declares_module(&module) {
                    return self.call_channel_module(method, args);
                }
                if module == crate::parallel::MODULE && !self.declares_module(&module) {
                    return self.call_parallel_module(method, args);
                }
                // The whole rule for a receiver that is not an object lives in
                // `stdlib::dotted_call_reaches`, which the bytecode VM asks
                // through the same function; see
                // [`crate::bytecode::vm::BytecodeVm::call_method`].
                //
                // Three things it decides, and each of them was a way for a
                // dotted call to answer something the language does not have:
                //
                // - the receiver has to name a module. It used not to: any
                //   `<receiver>_<member>` in the registry was enough to make the
                //   call, so every qualified builtin was a namespace and
                //   `random.seed(1)` answered through `random_seed`.
                // - a module the program declared or imported owns the name, so
                //   `stdlib::MODULE_MEMBERS` does not decide it. That table is
                //   the agreed surface of the *stdlib's* modules and says
                //   nothing about the members a program publishes.
                // - a stdlib module answers only for a pair the table holds, so
                //   `files_read` being registered is not by itself a reason
                //   `files.read` answers.
                if !stdlib::dotted_call_reaches(
                    &module,
                    method,
                    self.declares_module(&module),
                    self.get_var(&qualified).is_some(),
                    stdlib::module_member_name(&qualified).is_some(),
                ) {
                    // Nothing the module path can reach answers this, and `map`
                    // is the one member that is also a method on a list, so a
                    // name holding a list is asked here rather than refused.
                    // `xs.map(f)` is the program SPEC.md's "First-Class
                    // Functions" section uses to introduce function values, and
                    // before this it died as `xs_map`, a name nothing
                    // registers.
                    //
                    // It is asked *after* the module path, never before it, so a
                    // module function of the same spelling still wins: `list`
                    // bound to a list and called as `list.map(f)` is `list_map`
                    // with one argument, and stays the refusal that says so.
                    if method == "map" {
                        let receiver = self
                            .get_var(&name)
                            .filter(|value| matches!(value.kind_ref(), Some(ValueKind::List(_))));
                        if let Some(receiver) = receiver {
                            let function = stdlib::map_function(&args)
                                .map_err(|message| Error::Runtime(message, self.span()))?
                                .clone();
                            return self.profile_builtin_scope("map", move |vm| {
                                let span = vm.span();
                                receiver.into_mapped_at(span, |item| {
                                    vm.call_user_function(
                                        &function.name,
                                        &function,
                                        std::slice::from_ref(&item),
                                    )
                                })
                            });
                        }
                    }
                    return Err(Error::Runtime(
                        format!("Module '{module}' has no function '{method}'"),
                        self.span(),
                    ));
                }
                return self.call(&qualified, args, true);
            }
        };

        let function = match object
            .methods
            .get(method)
            .and_then(|value| value.kind_ref())
        {
            Some(ValueKind::Function(function)) => function.as_ref().clone(),
            _ => {
                return Err(Error::Runtime(
                    format!("Object '{name}' has no method '{method}'"),
                    self.span(),
                ))
            }
        };

        let this = self.evaluate(receiver)?;
        self.push_scope();
        self.declare("this");
        self.set_var("this", this)?;
        self.declare(THIS_TYPE_NAME);
        self.set_var(THIS_TYPE_NAME, Value::Text(name.clone()))?;
        let result = self.call_user_function(method, &function, &args);
        self.pop_scope();
        result
    }

    /// Registers an `object Name [extends Parent]` declaration and binds `Name`
    /// to a record of its resolved fields.
    ///
    /// Lookup order, and the whole of it: the declaration's own `has` fields
    /// and `to can` methods first, then the nearest parent's, then the
    /// grandparent's, and so on. The first declaration of a name in that walk
    /// wins and the further ones are not copied in, so a child field shadows
    /// its parent's field rather than merging with it.
    ///
    /// The chain is walked once, here, with every name it visits collected, so
    /// `object A extends A` and a two-object cycle are reported instead of
    /// walked again. A parent that is not declared is the same error.
    fn declare_object(
        &mut self,
        name: &str,
        extends: Option<&String>,
        body: &[Stmt],
    ) -> Result<Value> {
        if self.context.objects.contains_key(name) {
            return Err(Error::Runtime(
                format!("Object '{name}' is already declared"),
                self.span(),
            ));
        }

        let mut fields = Fields::new();
        let mut methods = Fields::new();
        let mut rest = Vec::new();
        for stmt in body {
            match &stmt.statement {
                Statement::Has {
                    name: field,
                    default,
                } => {
                    self.record_line(stmt.span.line);
                    let value = match default {
                        Some(expr) => self.evaluate(expr)?,
                        None => Value::Nothing(),
                    };
                    fields.insert(field.clone(), value);
                }
                Statement::Method {
                    name: method,
                    params,
                    body,
                    cache,
                    needs,
                    guarantees,
                    ..
                } => {
                    self.record_line(stmt.span.line);
                    let function = match (
                        cache,
                        (self.make_function_with_contracts(
                            method, params, body, needs, guarantees, stmt.span,
                        ))
                        .into_kind(),
                    ) {
                        (Some(capacity), ValueKind::Function(function)) => {
                            Value::Function(Box::new((*function).with_cache(*capacity)))
                        }
                        (_, function) => Value::from_kind(function),
                    };
                    methods.insert(method.clone(), function);
                }
                _ => rest.push(stmt.clone()),
            }
        }

        // Nearest parent first, so the child's own entries stay ahead of every
        // inherited one and `entry` keeps them there.
        let mut chain = Vec::new();
        let mut seen = vec![name.to_string()];
        let mut parent = extends.cloned();
        while let Some(current) = parent {
            if seen.contains(&current) {
                return Err(Error::Runtime(
                    format!(
                        "Object '{name}' extends '{current}', which is already in its own parent chain"
                    ),
                    self.span(),
                ));
            }
            let Some(object) = self.context.objects.get(&current).cloned() else {
                return Err(Error::Runtime(
                    format!("Object '{name}' extends '{current}', which is not declared"),
                    self.span(),
                ));
            };
            seen.push(current);
            parent = object.parent.clone();
            chain.push(object);
        }

        for object in &chain {
            for (field, value) in &object.fields {
                fields.entry(field.clone()).or_insert_with(|| value.clone());
            }
            for (method, function) in &object.methods {
                methods
                    .entry(method.clone())
                    .or_insert_with(|| function.clone());
            }
        }

        self.record_object(name);
        self.context.objects.insert(
            name.to_string(),
            ObjectType {
                parent: extends.cloned(),
                fields: fields.clone(),
                methods,
            },
        );
        let record = Value::record(fields);
        self.declare(name);
        self.set_var(name, record)?;

        // A body that is not a field or a method declaration runs in the
        // enclosing scope, in order, and after the type is registered, so a
        // nested `object` in the body may extend this one.
        self.run_block(&rest)?;

        Ok(Value::Nothing())
    }

    /// Checks a declaration's contract clauses in the callee's frame, reporting
    /// the clause text when one is not satisfied.
    fn check_contracts(
        &mut self,
        clauses: &[Expr],
        kind: &str,
        function: &str,
        span: Span,
    ) -> Result<()> {
        for clause in clauses {
            if !self.evaluate(clause)?.is_truthy() {
                return Err(Error::Runtime(
                    format!(
                        "ContractError: {kind} of '{function}' failed: {}",
                        crate::parser::describe_expr(clause)
                    ),
                    span,
                ));
            }
        }
        Ok(())
    }

    /// Dispatches the three `fiber.*` primitives. The receiver is handled here
    /// before module lookup because fiber operations need the live call stack
    /// rather than an ordinary Rust-level builtin call.
    fn call_fiber_module(&mut self, method: &str, args: Vec<Value>) -> Result<Value> {
        match method {
            "spawn" => self.spawn_fiber(args),
            "yield" => {
                let value = match args.len() {
                    0 => Value::Nothing(),
                    1 => args[0].clone(),
                    count => {
                        return Err(Error::Runtime(
                            crate::fiber::wrong_arity("yield", "at most one value", count),
                            self.span(),
                        ))
                    }
                };
                self.yield_fiber(value)
            }
            "resume" => self.resume_fiber(args),
            _ => Err(Error::Runtime(
                format!("Module 'fiber' has no function '{method}'"),
                self.span(),
            )),
        }
    }

    /// Refuses native channel syntax under a stdlib profile that withholds the
    /// `channel` runtime module, matching the module-call path's message.
    fn check_channel_profile(&self) -> Result<()> {
        if let Some(message) = stdlib::profile_module_error(self.profile, crate::channel::MODULE) {
            return Err(Error::Runtime(message, self.span()));
        }
        Ok(())
    }

    /// Dispatches `channel.create`, `channel.send`, `channel.receive` and
    /// `channel.close` against this program's shared channel table.
    fn call_channel_module(&mut self, method: &str, args: Vec<Value>) -> Result<Value> {
        self.check_collection_channel_barrier()?;
        let holds_slot = self.holds_runnable_slot;
        let outcome = match method {
            "create" => crate::channel::create(&self.channel_program, &args),
            "send" => crate::channel::send(
                &self.channel_program,
                &args,
                holds_slot,
                self.cancel_token.as_ref(),
            ),
            "receive" => crate::channel::receive(
                &self.channel_program,
                &args,
                holds_slot,
                self.cancel_token.as_ref(),
            ),
            "close" => crate::channel::close(&self.channel_program, &args),
            _ => {
                return Err(Error::Runtime(
                    format!("Module 'channel' has no function '{method}'"),
                    self.span(),
                ))
            }
        };
        outcome.map_err(|failure| failure.into_error(self.span()))
    }

    /// Dispatches `parallel.run` and joins every child before returning.
    fn call_parallel_module(&mut self, method: &str, args: Vec<Value>) -> Result<Value> {
        match method {
            "run" => self.run_parallel(args),
            "for_each" => self.run_parallel_collection(method, args),
            "map" => self.run_parallel_collection(method, args),
            "reduce" => self.run_parallel_collection(method, args),
            _ => Err(Error::Runtime(
                format!("Module 'parallel' has no function '{method}'"),
                self.span(),
            )),
        }
    }

    /// Runs `parallel.for_each`, `parallel.map` and `parallel.reduce` over the
    /// phase-169 work-stealing scheduler. Every item runs on a freshly forked,
    /// isolated VM and the ordered merge makes output, results and the first
    /// failing item deterministic regardless of which worker stole which chunk.
    /// Charges one item outcome's steps and output in deterministic item order,
    /// returning a step-budget or output-limit failure when that item cannot be
    /// admitted. Runtime errors from the item itself are returned by the caller
    /// after its output has been admitted.
    fn admit_collection_result(
        &mut self,
        state: &mut CollectionMergeState,
        output: Vec<String>,
        result: &std::result::Result<Value, Error>,
        used_steps: usize,
    ) -> Result<()> {
        let step_failed = used_steps > state.remaining_steps
            || result
                .as_ref()
                .err()
                .is_some_and(crate::parallel::is_step_budget_error);
        if step_failed {
            let unused = state.remaining_steps;
            state.remaining_steps = 0;
            self.steps = self.steps.max(state.max_steps);
            if let Some(shared) = &self.shared_steps {
                crate::parallel::advance_shared_steps(shared, unused, state.max_steps);
            }
        } else {
            state.remaining_steps -= used_steps;
            state.accepted_steps = state.accepted_steps.saturating_add(used_steps);
            self.steps = self.steps.max(
                state
                    .start_steps
                    .saturating_add(state.accepted_steps)
                    .min(state.max_steps),
            );
            if let Some(shared) = &self.shared_steps {
                crate::parallel::advance_shared_steps(shared, used_steps, state.max_steps);
            }
        }
        for line in output {
            let needed = line.len().saturating_add(1);
            if self.output_full || self.output_bytes.saturating_add(needed) > state.limit {
                self.output_full = true;
                return Err(Error::Limit(
                    LimitKind::OutputLimit,
                    crate::fiber::output_limit_message(state.limit),
                    state.span,
                ));
            }
            self.output_bytes += needed;
            self.output.push(line);
        }
        if step_failed {
            return Err(Error::Limit(
                LimitKind::StepBudget,
                crate::parallel::step_budget_message(state.max_steps),
                state.span,
            ));
        }
        if let Err(error) = result {
            if crate::parallel::is_output_limit_error(error) {
                self.output_full = true;
                return Err(Error::Limit(
                    LimitKind::OutputLimit,
                    crate::fiber::output_limit_message(state.limit),
                    state.span,
                ));
            }
        }
        Ok(())
    }

    /// Runs one item deterministically during ordered replay of an incomplete
    /// chunk, charging output through the chunk's ordered gate slot.
    ///
    /// The replay runs in its own fiber spawn journal so fibers spawned by a
    /// failed or cancelled item are rolled back instead of leaking into the
    /// shared task table and live-fiber cap. A successful item's journal is
    /// retained until the collection commits or rolls back as a whole.
    fn replay_collection_item(
        &self,
        ctx: &CollectionReplayContext,
        state: &CollectionMergeState,
        slot: usize,
        function: &FunctionValue,
        args: &[Value],
        journals: &mut crate::fiber::FiberSpawnTracker<FiberTask>,
    ) -> (std::result::Result<Value, Error>, bool, usize, Vec<String>) {
        let deterministic_steps = state
            .start_steps
            .saturating_add(state.accepted_steps)
            .min(state.max_steps);
        let mut worker = self.fork_for_parallel_worker();
        worker.max_call_depth = ctx.child_depth;
        worker.max_steps = ctx.max_steps;
        worker.steps = deterministic_steps;
        worker.shared_steps = None;
        worker.cancel_token = Some(Arc::clone(&ctx.scope_cancel));
        worker.output_gate = Some(crate::parallel::OutputGateHandle {
            gate: Arc::clone(&ctx.gate),
            slot,
        });
        // A replay at the top level is deterministic work charged to the
        // program's accepted step budget. A nested collection's replay runs
        // inside an enclosing speculative chunk, so it still charges that
        // chunk's private allowance rather than bypassing the cap.
        worker.speculative_work = self.speculative_work.clone();
        worker.collection_work = Some(Arc::clone(&ctx.work_budget));
        worker.parallel_collection_worker = true;
        let spawn_log = journals.begin(self.fiber_program.upgrade(), self.fiber_spawn_log.clone());
        worker.fiber_spawn_log = spawn_log.clone();
        let spawn_guard = spawn_log.map(crate::fiber::FiberSpawnGuard::new);
        let outcome = worker.call_user_function(&function.name, function, args);
        let used_steps = worker.steps.saturating_sub(deterministic_steps);
        let cancelled = crate::channel::take_cancellation(&outcome);
        let output = worker.take_output();
        if outcome.is_ok() {
            if let Some(guard) = spawn_guard {
                journals.retain(guard);
            }
        } else if let Some(guard) = spawn_guard {
            guard.rollback();
        }
        (outcome, cancelled, used_steps, output)
    }

    /// Runs `parallel.for_each`, `parallel.map` and `parallel.reduce` over the
    /// phase-169 work-stealing scheduler. Every item runs on a freshly forked,
    /// isolated VM and the ordered merge makes output, results and the first
    /// failing item deterministic regardless of which worker stole which chunk.
    fn run_parallel_collection(&mut self, method: &str, args: Vec<Value>) -> Result<Value> {
        let span = self.span();
        let call = crate::parallel::parse_collection_call(method, &args)
            .map_err(|failure| failure.into_error(span))?;
        if call.items.len() > self.max_iterations {
            return Err(Error::Limit(
                LimitKind::IterationLimit,
                format!(
                    "Maximum of {} iterations reached in parallel.{method}",
                    self.max_iterations
                ),
                span,
            ));
        }
        if method == "reduce" {
            return self.run_parallel_reduce(call, span);
        }
        let len = call.items.len();
        if len == 0 {
            return Ok(if method == "map" {
                Value::list(Vec::new())
            } else {
                Value::Nothing()
            });
        }
        let scope_cancel = crate::channel::CancelToken::child_of(self.cancel_token.clone());
        let start_steps = self
            .shared_steps
            .as_ref()
            .map(|shared| shared.load(Ordering::Acquire))
            .unwrap_or(self.steps)
            .max(self.steps);
        let max_steps = self.max_steps;
        let (_, child_depth) = crate::fiber::fiber_stack_and_depth(self.max_call_depth);
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        let remaining_step_budget = max_steps.saturating_sub(start_steps);
        let work_budget = self.ensure_collection_work(remaining_step_budget);
        let chunk_partition_budget = self.collection_partition_budget(remaining_step_budget);
        // A live fiber is shared mutable state across the whole program. The
        // tree-walking fiber is an OS thread that cannot be rewound after a
        // speculative chunk is discarded, and two chunks resuming the same
        // fiber would race on the task table, so run the collection in item
        // order instead of speculating against it. Decide this before
        // planning workers so a sequential run reserves zero worker slots.
        let fiber_active = self
            .fiber_program
            .upgrade()
            .is_some_and(|program| program.has_live_fibers());
        let sequential = work_budget.is_exhausted() || fiber_active;
        let (chunks, workers, reservation) = if sequential {
            crate::parallel::plan_collection_sequential(len, &self.channel_program)
                .map_err(|message| Error::Limit(LimitKind::ParallelWorkers, message, span))?
        } else {
            crate::parallel::plan_collection(len, &self.channel_program)
                .map_err(|message| Error::Limit(LimitKind::ParallelWorkers, message, span))?
        };
        let chunk_ranges = chunks.clone();
        let chunk_count = chunk_ranges.len();
        let gate = match &self.output_gate {
            Some(parent) => crate::parallel::ChunkOutputGate::child(
                Arc::clone(&parent.gate),
                parent.slot,
                chunk_count,
            ),
            None => crate::parallel::ChunkOutputGate::root(
                self.output_bytes,
                self.output_full,
                chunk_count,
                limit,
            ),
        };
        let function = call.function;
        let items = call.items;
        let mut state = CollectionMergeState {
            span,
            max_steps,
            limit,
            start_steps,
            accepted_steps: 0,
            remaining_steps: remaining_step_budget,
            first_cancelled_error: None,
            stop_merge: false,
        };
        let replay = CollectionReplayContext {
            max_steps,
            child_depth,
            gate: Arc::clone(&gate),
            work_budget: Arc::clone(&work_budget),
            scope_cancel: Arc::clone(&scope_cancel),
        };
        let mut fiber_journals = crate::fiber::FiberSpawnTracker::new();
        if sequential {
            let mut values = Vec::with_capacity(len);
            'sequential: for (chunk_index, range) in chunk_ranges.iter().enumerate() {
                for item_index in range.clone() {
                    let item = items[item_index].clone();
                    let (outcome, cancelled, used_steps, output) = self.replay_collection_item(
                        &replay,
                        &state,
                        chunk_index,
                        &function,
                        &[item],
                        &mut fiber_journals,
                    );
                    self.admit_collection_result(&mut state, output, &outcome, used_steps)?;
                    match outcome {
                        Ok(value) => values.push(value),
                        Err(error) if cancelled => {
                            state.record_cancellation(error);
                            break 'sequential;
                        }
                        Err(error) => return Err(error),
                    }
                }
                gate.finish(chunk_index);
            }
            drop(reservation);
            if let Some(error) = state.first_cancelled_error {
                crate::channel::record_cancellation(&error);
                return Err(error);
            }
            fiber_journals.commit_all();
            return Ok(if method == "map" {
                Value::list(values)
            } else {
                Value::Nothing()
            });
        }
        let mut tasks: Vec<Box<dyn FnOnce() -> CollectionChunkOutcome + Send>> =
            Vec::with_capacity(chunk_count);
        let mut chunk_work_budgets = Vec::with_capacity(chunk_count);
        for (chunk_index, range) in chunk_ranges.iter().enumerate() {
            let chunk_allowance = crate::parallel::planned_chunk_step_allowance(
                chunk_partition_budget,
                chunk_index,
                chunk_count,
            );
            let chunk_step_start = max_steps.saturating_sub(chunk_allowance);
            let chunk_budget = crate::parallel::CollectionWorkBudget::new(chunk_allowance);
            chunk_work_budgets.push(Arc::clone(&chunk_budget));
            let mut base = self.fork_for_parallel_worker();
            base.max_call_depth = child_depth;
            base.max_steps = max_steps;
            base.shared_steps = None;
            base.output_gate = Some(crate::parallel::OutputGateHandle {
                gate: Arc::clone(&gate),
                slot: chunk_index,
            });
            base.collection_work = Some(Arc::clone(&chunk_budget));
            base.speculative_work = None;
            base.parallel_collection_worker = true;
            let spawn_log =
                fiber_journals.begin(self.fiber_program.upgrade(), self.fiber_spawn_log.clone());
            base.fiber_spawn_log = spawn_log.clone();
            let spawn_guard = spawn_log.clone().map(crate::fiber::FiberSpawnGuard::new);
            let function = function.clone();
            let chunk_items: Vec<Value> = items[range.clone()].to_vec();
            let scope_cancel = Arc::clone(&scope_cancel);
            let chunk_budget = Arc::clone(&chunk_budget);
            let gate = Arc::clone(&gate);
            tasks.push(Box::new(move || {
                let mut outcomes = Vec::with_capacity(chunk_items.len());
                let mut chunk_output_bytes = 0usize;
                let mut chunk_consumed = 0usize;
                for item in chunk_items {
                    let item_start = crate::parallel::next_chunk_step_start(
                        chunk_step_start,
                        chunk_consumed,
                        max_steps,
                    );
                    if item_start >= max_steps {
                        return CollectionChunkOutcome {
                            chunk: crate::parallel::ChunkOutcome {
                                outcomes: Vec::new(),
                                incomplete: true,
                                output_bytes: chunk_output_bytes,
                            },
                            journal: None,
                        };
                    }
                    let mut worker = base.fork_for_parallel_worker();
                    worker.max_call_depth = child_depth;
                    worker.steps = item_start;
                    worker.max_steps = max_steps;
                    worker.shared_steps = None;
                    worker.cancel_token = Some(Arc::clone(&scope_cancel));
                    worker.output_gate = Some(crate::parallel::OutputGateHandle {
                        gate: Arc::clone(&gate),
                        slot: chunk_index,
                    });
                    worker.speculative_work = Some(Arc::clone(&chunk_budget));
                    worker.collection_work = Some(Arc::clone(&chunk_budget));
                    worker.parallel_collection_worker = true;
                    let outcome = worker.call_user_function(&function.name, &function, &[item]);
                    let used_steps = worker.steps.saturating_sub(item_start);
                    chunk_consumed = chunk_consumed.saturating_add(used_steps);
                    let cancelled = crate::channel::take_cancellation(&outcome);
                    let output = worker.take_output();
                    chunk_output_bytes = crate::parallel::accumulate_output_bytes(
                        chunk_output_bytes,
                        &output,
                        limit,
                    );
                    if outcome
                        .as_ref()
                        .err()
                        .is_some_and(crate::parallel::is_step_budget_error)
                    {
                        return CollectionChunkOutcome {
                            chunk: crate::parallel::ChunkOutcome {
                                outcomes: Vec::new(),
                                incomplete: true,
                                output_bytes: chunk_output_bytes,
                            },
                            journal: None,
                        };
                    }
                    let failed = outcome.is_err();
                    outcomes.push(crate::parallel::ItemOutcome {
                        output,
                        result: outcome,
                        cancelled,
                        steps: used_steps,
                    });
                    if failed {
                        break;
                    }
                }
                CollectionChunkOutcome {
                    chunk: crate::parallel::ChunkOutcome {
                        outcomes,
                        incomplete: false,
                        output_bytes: chunk_output_bytes,
                    },
                    journal: spawn_guard.map(crate::fiber::FiberSpawnGuard::disarm),
                }
            }));
        }
        let mut values = Vec::with_capacity(len);
        let run_result = crate::parallel::run_work_stealing_ordered(
            tasks,
            workers,
            &gate,
            |chunk_index, chunk| {
                let CollectionChunkOutcome { chunk, journal } = chunk;
                let mut journal_guard = journal.map(crate::fiber::FiberSpawnGuard::new);
                let crate::parallel::ChunkOutcome {
                    outcomes,
                    incomplete,
                    output_bytes,
                } = chunk;
                if state.stop_merge {
                    return Ok(crate::parallel::OrderedMergeControl::Stop);
                }
                if incomplete {
                    if let Some(guard) = journal_guard.take() {
                        guard.rollback();
                    }
                    gate.release(chunk_index, output_bytes);
                    for item_index in chunk_ranges[chunk_index].clone() {
                        let item = items[item_index].clone();
                        let (outcome, cancelled, used_steps, output) = self.replay_collection_item(
                            &replay,
                            &state,
                            chunk_index,
                            &function,
                            &[item],
                            &mut fiber_journals,
                        );
                        self.admit_collection_result(&mut state, output, &outcome, used_steps)?;
                        match outcome {
                            Ok(value) => values.push(value),
                            Err(error) if cancelled => {
                                return Ok(state.record_cancellation(error));
                            }
                            Err(error) => return Err(error),
                        }
                    }
                } else {
                    for outcome in outcomes {
                        let crate::parallel::ItemOutcome {
                            output,
                            result,
                            cancelled,
                            steps,
                        } = outcome;
                        self.admit_collection_result(&mut state, output, &result, steps)?;
                        match result {
                            Ok(value) => values.push(value),
                            Err(error) if cancelled => {
                                return Ok(state.record_cancellation(error));
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    if let Some(guard) = journal_guard.take() {
                        fiber_journals.retain(guard);
                    }
                }
                Ok(crate::parallel::OrderedMergeControl::Continue)
            },
        );
        drop(reservation);
        let nested_used: usize = chunk_work_budgets.iter().map(|budget| budget.used()).sum();
        self.consume_speculative_work(nested_used);
        match run_result {
            Ok(()) => {}
            Err(crate::parallel::OrderedRunError::Callback(error)) => {
                fiber_journals.rollback_retained();
                return Err(error);
            }
            Err(crate::parallel::OrderedRunError::Worker(message)) => {
                fiber_journals.rollback_retained();
                return Err(Error::Runtime(message, span));
            }
        }
        if let Some(error) = state.first_cancelled_error {
            fiber_journals.rollback_retained();
            crate::channel::record_cancellation(&error);
            return Err(error);
        }
        fiber_journals.commit_all();
        Ok(if method == "map" {
            Value::list(values)
        } else {
            Value::Nothing()
        })
    }

    fn run_parallel_reduce(
        &mut self,
        call: crate::parallel::CollectionCall,
        span: Span,
    ) -> Result<Value> {
        let crate::parallel::CollectionCall {
            items,
            function,
            start,
        } = call;
        if items.is_empty() {
            return match start {
                Some(start) => Ok(start),
                None => Err(Error::Runtime(
                    "parallel.reduce requires a non-empty list when no start value is given"
                        .to_string(),
                    span,
                )),
            };
        }
        let scope_cancel = crate::channel::CancelToken::child_of(self.cancel_token.clone());
        let start_steps = self
            .shared_steps
            .as_ref()
            .map(|shared| shared.load(Ordering::Acquire))
            .unwrap_or(self.steps)
            .max(self.steps);
        let max_steps = self.max_steps;
        let (_, child_depth) = crate::fiber::fiber_stack_and_depth(self.max_call_depth);
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        let remaining_step_budget = max_steps.saturating_sub(start_steps);
        let work_budget = self.ensure_collection_work(remaining_step_budget);
        let chunk_partition_budget = self.collection_partition_budget(remaining_step_budget);
        let fiber_active = self
            .fiber_program
            .upgrade()
            .is_some_and(|program| program.has_live_fibers());
        let sequential = work_budget.is_exhausted() || fiber_active;
        let (chunks, workers, reservation) = if sequential {
            crate::parallel::plan_collection_sequential(items.len(), &self.channel_program)
                .map_err(|message| Error::Limit(LimitKind::ParallelWorkers, message, span))?
        } else {
            crate::parallel::plan_collection(items.len(), &self.channel_program)
                .map_err(|message| Error::Limit(LimitKind::ParallelWorkers, message, span))?
        };
        let chunk_ranges = chunks.clone();
        let chunk_count = chunk_ranges.len();
        let gate = match &self.output_gate {
            Some(parent) => crate::parallel::ChunkOutputGate::child(
                Arc::clone(&parent.gate),
                parent.slot,
                chunk_count,
            ),
            None => crate::parallel::ChunkOutputGate::root(
                self.output_bytes,
                self.output_full,
                chunk_count,
                limit,
            ),
        };
        let overall_start = start.clone();
        let mut state = CollectionMergeState {
            span,
            max_steps,
            limit,
            start_steps,
            accepted_steps: 0,
            remaining_steps: remaining_step_budget,
            first_cancelled_error: None,
            stop_merge: false,
        };
        let replay = CollectionReplayContext {
            max_steps,
            child_depth,
            gate: Arc::clone(&gate),
            work_budget: Arc::clone(&work_budget),
            scope_cancel: Arc::clone(&scope_cancel),
        };
        let mut partials = Vec::with_capacity(chunk_count);
        let mut fiber_journals = crate::fiber::FiberSpawnTracker::new();
        if sequential {
            'sequential: for (chunk_index, range) in chunk_ranges.iter().enumerate() {
                let mut current = if range.start == 0 {
                    overall_start.clone()
                } else {
                    None
                };
                for item_index in range.clone() {
                    let item = items[item_index].clone();
                    if let Some(acc) = current.take() {
                        let (outcome, cancelled, used_steps, output) = self.replay_collection_item(
                            &replay,
                            &state,
                            chunk_index,
                            &function,
                            &[acc, item],
                            &mut fiber_journals,
                        );
                        self.admit_collection_result(&mut state, output, &outcome, used_steps)?;
                        match outcome {
                            Ok(next) => current = Some(next),
                            Err(error) if cancelled => {
                                state.record_cancellation(error);
                                break 'sequential;
                            }
                            Err(error) => return Err(error),
                        }
                    } else {
                        current = Some(item);
                    }
                }
                if let Some(partial) = current {
                    partials.push(partial);
                }
                gate.finish(chunk_index);
            }
            drop(reservation);
            if let Some(error) = state.first_cancelled_error {
                crate::channel::record_cancellation(&error);
                return Err(error);
            }
            let folded = self.fold_reduce_partials(
                partials,
                &function,
                &replay,
                span,
                limit,
                &mut fiber_journals,
            );
            return match folded {
                Ok(value) => {
                    fiber_journals.commit_all();
                    Ok(value)
                }
                Err(error) => {
                    fiber_journals.rollback_retained();
                    Err(error)
                }
            };
        }
        let mut tasks: Vec<Box<dyn FnOnce() -> ReduceChunkOutcome + Send>> =
            Vec::with_capacity(chunk_count);
        let mut chunk_work_budgets = Vec::with_capacity(chunk_count);
        for (chunk_index, range) in chunk_ranges.iter().enumerate() {
            let chunk_allowance = crate::parallel::planned_chunk_step_allowance(
                chunk_partition_budget,
                chunk_index,
                chunk_count,
            );
            let chunk_step_start = max_steps.saturating_sub(chunk_allowance);
            let chunk_budget = crate::parallel::CollectionWorkBudget::new(chunk_allowance);
            chunk_work_budgets.push(Arc::clone(&chunk_budget));
            let mut base = self.fork_for_parallel_worker();
            base.max_call_depth = child_depth;
            base.max_steps = max_steps;
            base.shared_steps = None;
            base.output_gate = Some(crate::parallel::OutputGateHandle {
                gate: Arc::clone(&gate),
                slot: chunk_index,
            });
            base.collection_work = Some(Arc::clone(&chunk_budget));
            base.speculative_work = None;
            base.parallel_collection_worker = true;
            let spawn_log =
                fiber_journals.begin(self.fiber_program.upgrade(), self.fiber_spawn_log.clone());
            base.fiber_spawn_log = spawn_log.clone();
            let spawn_guard = spawn_log.clone().map(crate::fiber::FiberSpawnGuard::new);
            let function = function.clone();
            let chunk_items: Vec<Value> = items[range.clone()].to_vec();
            let chunk_start = if range.start == 0 {
                overall_start.clone()
            } else {
                None
            };
            let scope_cancel = Arc::clone(&scope_cancel);
            let chunk_budget = Arc::clone(&chunk_budget);
            let gate = Arc::clone(&gate);
            tasks.push(Box::new(move || {
                let mut outcomes = Vec::with_capacity(chunk_items.len());
                let mut acc = chunk_start;
                let mut failed = false;
                let mut chunk_output_bytes = 0usize;
                let mut chunk_consumed = 0usize;
                for item in chunk_items {
                    if let Some(current) = acc.take() {
                        let item_start = crate::parallel::next_chunk_step_start(
                            chunk_step_start,
                            chunk_consumed,
                            max_steps,
                        );
                        if item_start >= max_steps {
                            return ReduceChunkOutcome {
                                chunk: crate::parallel::ChunkOutcome {
                                    outcomes: Vec::new(),
                                    incomplete: true,
                                    output_bytes: chunk_output_bytes,
                                },
                                partial: None,
                                journal: None,
                            };
                        }
                        let mut worker = base.fork_for_parallel_worker();
                        worker.max_call_depth = child_depth;
                        worker.steps = item_start;
                        worker.max_steps = max_steps;
                        worker.shared_steps = None;
                        worker.cancel_token = Some(Arc::clone(&scope_cancel));
                        worker.output_gate = Some(crate::parallel::OutputGateHandle {
                            gate: Arc::clone(&gate),
                            slot: chunk_index,
                        });
                        worker.speculative_work = Some(Arc::clone(&chunk_budget));
                        worker.collection_work = Some(Arc::clone(&chunk_budget));
                        worker.parallel_collection_worker = true;
                        let outcome =
                            worker.call_user_function(&function.name, &function, &[current, item]);
                        let used_steps = worker.steps.saturating_sub(item_start);
                        chunk_consumed = chunk_consumed.saturating_add(used_steps);
                        let cancelled = crate::channel::take_cancellation(&outcome);
                        let output = worker.take_output();
                        chunk_output_bytes = crate::parallel::accumulate_output_bytes(
                            chunk_output_bytes,
                            &output,
                            limit,
                        );
                        if outcome
                            .as_ref()
                            .err()
                            .is_some_and(crate::parallel::is_step_budget_error)
                        {
                            return ReduceChunkOutcome {
                                chunk: crate::parallel::ChunkOutcome {
                                    outcomes: Vec::new(),
                                    incomplete: true,
                                    output_bytes: chunk_output_bytes,
                                },
                                partial: None,
                                journal: None,
                            };
                        }
                        match outcome {
                            Ok(next) => {
                                outcomes.push(crate::parallel::ItemOutcome {
                                    output,
                                    result: Ok(Value::Nothing()),
                                    cancelled: false,
                                    steps: used_steps,
                                });
                                acc = Some(next);
                            }
                            Err(error) => {
                                outcomes.push(crate::parallel::ItemOutcome {
                                    output,
                                    result: Err(error),
                                    cancelled,
                                    steps: used_steps,
                                });
                                failed = true;
                                break;
                            }
                        }
                    } else {
                        acc = Some(item);
                        outcomes.push(crate::parallel::ItemOutcome {
                            output: Vec::new(),
                            result: Ok(Value::Nothing()),
                            cancelled: false,
                            steps: 0,
                        });
                    }
                }
                ReduceChunkOutcome {
                    chunk: crate::parallel::ChunkOutcome {
                        outcomes,
                        incomplete: false,
                        output_bytes: chunk_output_bytes,
                    },
                    partial: if failed { None } else { acc },
                    journal: spawn_guard.map(crate::fiber::FiberSpawnGuard::disarm),
                }
            }));
        }
        let run_result = crate::parallel::run_work_stealing_ordered(
            tasks,
            workers,
            &gate,
            |chunk_index, chunk_result| {
                let ReduceChunkOutcome {
                    chunk,
                    partial,
                    journal,
                } = chunk_result;
                let mut journal_guard = journal.map(crate::fiber::FiberSpawnGuard::new);
                let crate::parallel::ChunkOutcome {
                    outcomes,
                    incomplete,
                    output_bytes,
                } = chunk;
                if state.stop_merge {
                    return Ok(crate::parallel::OrderedMergeControl::Stop);
                }
                if incomplete {
                    if let Some(guard) = journal_guard.take() {
                        guard.rollback();
                    }
                    gate.release(chunk_index, output_bytes);
                    let mut current = if chunk_ranges[chunk_index].start == 0 {
                        overall_start.clone()
                    } else {
                        None
                    };
                    for item_index in chunk_ranges[chunk_index].clone() {
                        let item = items[item_index].clone();
                        if let Some(acc) = current.take() {
                            let (outcome, cancelled, used_steps, output) = self
                                .replay_collection_item(
                                    &replay,
                                    &state,
                                    chunk_index,
                                    &function,
                                    &[acc, item],
                                    &mut fiber_journals,
                                );
                            self.admit_collection_result(&mut state, output, &outcome, used_steps)?;
                            match outcome {
                                Ok(next) => current = Some(next),
                                Err(error) if cancelled => {
                                    return Ok(state.record_cancellation(error));
                                }
                                Err(error) => return Err(error),
                            }
                        } else {
                            current = Some(item);
                        }
                    }
                    if let Some(partial) = current {
                        partials.push(partial);
                    }
                } else {
                    for outcome in outcomes {
                        let crate::parallel::ItemOutcome {
                            output,
                            result,
                            cancelled,
                            steps,
                        } = outcome;
                        self.admit_collection_result(&mut state, output, &result, steps)?;
                        match result {
                            Ok(_) => {}
                            Err(error) if cancelled => {
                                return Ok(state.record_cancellation(error));
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    if let Some(partial) = partial {
                        partials.push(partial);
                    }
                    if let Some(guard) = journal_guard.take() {
                        fiber_journals.retain(guard);
                    }
                }
                Ok(crate::parallel::OrderedMergeControl::Continue)
            },
        );
        drop(reservation);
        let nested_used: usize = chunk_work_budgets.iter().map(|budget| budget.used()).sum();
        self.consume_speculative_work(nested_used);
        match run_result {
            Ok(()) => {}
            Err(crate::parallel::OrderedRunError::Callback(error)) => {
                fiber_journals.rollback_retained();
                return Err(error);
            }
            Err(crate::parallel::OrderedRunError::Worker(message)) => {
                fiber_journals.rollback_retained();
                return Err(Error::Runtime(message, span));
            }
        }
        if let Some(error) = state.first_cancelled_error {
            fiber_journals.rollback_retained();
            crate::channel::record_cancellation(&error);
            return Err(error);
        }
        let folded = self.fold_reduce_partials(
            partials,
            &function,
            &replay,
            span,
            limit,
            &mut fiber_journals,
        );
        match folded {
            Ok(value) => {
                fiber_journals.commit_all();
                Ok(value)
            }
            Err(error) => {
                fiber_journals.rollback_retained();
                Err(error)
            }
        }
    }

    /// Folds the deterministic left-to-right chunk partials of a reduce call in
    /// the parent VM, charging the ordered output and step budgets.
    fn fold_reduce_partials(
        &mut self,
        partials: Vec<Value>,
        function: &FunctionValue,
        replay: &CollectionReplayContext,
        span: Span,
        limit: usize,
        journals: &mut crate::fiber::FiberSpawnTracker<FiberTask>,
    ) -> Result<Value> {
        let mut partials = partials.into_iter();
        let mut acc = partials.next().unwrap_or(Value::Nothing());
        for partial in partials {
            let mut worker = self.fork_for_parallel_worker();
            worker.max_call_depth = replay.child_depth;
            worker.steps = self.steps;
            worker.max_steps = replay.max_steps;
            worker.shared_steps = None;
            worker.cancel_token = Some(Arc::clone(&replay.scope_cancel));
            worker.output_gate = Some(crate::parallel::OutputGateHandle {
                gate: Arc::clone(&replay.gate),
                slot: crate::parallel::MERGE_SLOT,
            });
            worker.speculative_work = self.speculative_work.clone();
            worker.collection_work = Some(Arc::clone(&replay.work_budget));
            worker.parallel_collection_worker = true;
            let spawn_log =
                journals.begin(self.fiber_program.upgrade(), self.fiber_spawn_log.clone());
            worker.fiber_spawn_log = spawn_log.clone();
            let spawn_guard = spawn_log.map(crate::fiber::FiberSpawnGuard::new);
            let before_steps = worker.steps;
            let outcome = worker.call_user_function(&function.name, function, &[acc, partial]);
            let used_steps = worker.steps.saturating_sub(before_steps);
            let output = worker.take_output();
            self.steps = self.steps.max(worker.steps.min(replay.max_steps));
            if let Some(shared) = &self.shared_steps {
                crate::parallel::advance_shared_steps(shared, used_steps, replay.max_steps);
            }
            let cancelled = crate::channel::take_cancellation(&outcome);
            for line in output {
                let needed = line.len().saturating_add(1);
                if self.output_full || self.output_bytes.saturating_add(needed) > limit {
                    self.output_full = true;
                    return Err(Error::Limit(
                        LimitKind::OutputLimit,
                        crate::fiber::output_limit_message(limit),
                        span,
                    ));
                }
                self.output_bytes += needed;
                self.output.push(line);
            }
            acc = match outcome {
                Ok(value) => {
                    if let Some(guard) = spawn_guard {
                        journals.retain(guard);
                    }
                    value
                }
                Err(error) if crate::parallel::is_output_limit_error(&error) => {
                    self.output_full = true;
                    return Err(Error::Limit(
                        LimitKind::OutputLimit,
                        crate::fiber::output_limit_message(limit),
                        span,
                    ));
                }
                Err(error) if cancelled => {
                    crate::channel::record_cancellation(&error);
                    return Err(error);
                }
                Err(error) => return Err(error),
            };
        }
        Ok(acc)
    }

    /// Runs each zero-argument task on its own worker VM and waits for all of
    /// them. Outputs are merged in argument order so the two engines agree;
    /// the earliest failing child's error is reported only after every child
    /// has finished, which is what makes the scope structured.
    fn run_parallel(&mut self, args: Vec<Value>) -> Result<Value> {
        let functions = crate::parallel::parse_tasks(&args)
            .map_err(|failure| failure.into_error(self.span()))?;
        if functions.is_empty() {
            return Ok(Value::list(Vec::new()));
        }
        let span = self.span();
        let start_steps = self
            .shared_steps
            .as_ref()
            .map(|shared| shared.load(Ordering::Acquire))
            .unwrap_or(self.steps)
            .max(self.steps);
        let _collection_work =
            self.ensure_collection_work(self.max_steps.saturating_sub(start_steps));
        let program = Arc::clone(&self.channel_program);
        let scope_cancel = crate::channel::CancelToken::child_of(self.cancel_token.clone());
        let shared_steps = match &self.shared_steps {
            Some(shared) => Arc::clone(shared),
            None => Arc::new(std::sync::atomic::AtomicUsize::new(self.steps)),
        };
        let (stack_size, child_depth) = crate::fiber::fiber_stack_and_depth(self.max_call_depth);
        let child_count = functions.len();
        let parent_held_slot = self.holds_runnable_slot;
        let scope = program
            .begin_parallel_scope(child_count, parent_held_slot, Arc::clone(&scope_cancel))
            .map_err(|message| Error::Limit(LimitKind::ParallelWorkers, message, span))?;
        if parent_held_slot {
            self.holds_runnable_slot = false;
        }
        let mut handles = Vec::with_capacity(child_count);
        for (index, function) in functions.into_iter().enumerate() {
            let name = function.name.clone();
            let mut worker = self.fork_for_parallel_worker();
            worker.steps = shared_steps.load(Ordering::Acquire);
            worker.max_steps = self.max_steps;
            worker.max_call_depth = child_depth;
            worker.shared_steps = Some(Arc::clone(&shared_steps));
            worker.cancel_token = Some(Arc::clone(&scope_cancel));
            worker.holds_runnable_slot = true;
            let child_scope = Arc::clone(&scope);
            #[cfg(test)]
            let child_fault = crate::parallel::take_child_fault();
            #[cfg(test)]
            let inject_spawn_failure =
                matches!(child_fault, crate::parallel::ChildFault::FailSpawn);
            #[cfg(not(test))]
            let inject_spawn_failure = false;
            let spawned = if inject_spawn_failure {
                Err(std::io::Error::other(
                    "injected parallel child spawn failure",
                ))
            } else {
                crate::parallel::spawn_worker(
                    format!("redblue-parallel-{index}"),
                    stack_size,
                    move || {
                        let mut guard = crate::channel::ParallelChildGuard::new(child_scope);
                        #[cfg(test)]
                        crate::parallel::panic_after_guard_if_injected(child_fault);
                        let outcome = worker.call_user_function(&function.name, &function, &[]);
                        if outcome.is_ok() {
                            guard.mark_succeeded();
                        }
                        let cancelled = crate::channel::take_cancellation(&outcome);
                        let output = worker.take_output();
                        drop(guard);
                        (outcome, cancelled, output)
                    },
                )
            };
            let entry = match spawned {
                Ok(handle) => Ok(handle),
                Err(error) => {
                    scope.finish_child(true);
                    Err(format!(
                        "parallel.run could not start child '{name}': {error}"
                    ))
                }
            };
            handles.push((name, entry));
        }
        let mut joined = Vec::with_capacity(handles.len());
        for (name, handle) in handles {
            match handle {
                Ok(handle) => match handle.join() {
                    Ok(outcome) => joined.push(outcome),
                    Err(_) => {
                        scope.cancel();
                        joined.push((
                            Err(Error::Runtime(
                                format!("parallel child '{name}' panicked before finishing"),
                                span,
                            )),
                            false,
                            Vec::new(),
                        ));
                    }
                },
                Err(message) => {
                    joined.push((Err(Error::Runtime(message, span)), false, Vec::new()))
                }
            }
        }
        if parent_held_slot {
            if !scope.parent_slot_restored() {
                program.acquire_slot();
            }
            self.holds_runnable_slot = true;
        }
        self.steps = self.steps.max(shared_steps.load(Ordering::Acquire));
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        let mut values = Vec::with_capacity(joined.len());
        let mut first_error = None;
        let mut first_cancelled_error = None;
        let mut output_limit_hit = false;
        for (outcome, cancelled, output) in joined {
            if !output_limit_hit {
                for line in output {
                    let needed = line.len().saturating_add(1);
                    if self.output_full || self.output_bytes.saturating_add(needed) > limit {
                        self.output_full = true;
                        output_limit_hit = true;
                        break;
                    }
                    self.output_bytes += needed;
                    self.output.push(line);
                }
            }
            match outcome {
                Ok(value) => values.push(value),
                Err(error) if crate::parallel::is_output_limit_error(&error) => {
                    self.output_full = true;
                    output_limit_hit = true;
                    values.push(Value::Nothing());
                }
                Err(error) => {
                    let error = crate::fiber::with_span(error, span);
                    if cancelled {
                        if first_cancelled_error.is_none() {
                            first_cancelled_error = Some(error);
                        }
                    } else if first_error.is_none() {
                        first_error = Some(error);
                    }
                    values.push(Value::Nothing());
                }
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        if output_limit_hit {
            self.output_full = true;
            return Err(Error::Limit(
                LimitKind::OutputLimit,
                crate::fiber::output_limit_message(limit),
                span,
            ));
        }
        if let Some(error) = first_cancelled_error {
            crate::channel::record_cancellation(&error);
            return Err(error);
        }
        Ok(Value::list(values))
    }

    /// Builds a VM for a new fiber: same bindings and declarations, but its own
    /// empty local stack and output buffer so the worker executes only the
    /// spawned function's own frames.
    fn fork_for_fiber(&self) -> Vm {
        let mut vm = self.fork();
        vm.fiber_program = self.fiber_program.inherit();
        vm.fiber_spawn_log = self.fiber_spawn_log.clone();
        vm.echo = false;
        // Keep a copy of the caller's live scopes inside the worker, just as
        // the caller's scopes remain below a direct call's frame. A recursive
        // function's declaration-time capture predates its own binding, so
        // without the caller's current top-level scope a spawned async
        // function could not call itself. Copies keep writes isolated.
        vm.locals = self.locals.clone();
        vm.output.clear();
        vm.output_bytes = 0;
        vm.output_full = false;
        vm.call_depth = 0;
        vm.call_stack.clear();
        vm.frame_scope_base = 0;
        vm.module_scope_base = 0;
        vm.frame_writes.clear();
        vm.loop_depth = 0;
        vm.iteration_scope = None;
        vm.loop_control = None;
        vm.return_value = None;
        vm.statement_depth = 0;
        vm.steps = self.steps;
        vm.max_call_depth = self.max_call_depth;
        vm.max_steps = self.max_steps;
        vm.max_iterations = self.max_iterations;
        vm.context = self.context.clone();
        vm.globals = self.globals.clone();
        vm.constants = self.constants.clone();
        vm.shared_steps = self.shared_steps.clone();
        vm.cancel_token = self.cancel_token.clone();
        vm.output_gate = self.output_gate.clone();
        vm.collection_work = self.collection_work.clone();
        vm.speculative_work = self.speculative_work.clone();
        vm.parallel_collection_worker = self.parallel_collection_worker;
        vm.holds_runnable_slot = self.holds_runnable_slot;
        vm.active_yield = None;
        vm.nested_fiber_driver_depth = 0;
        vm
    }

    /// Builds a VM for a parallel worker that keeps a copy of the enclosing
    /// lexical scopes as well as the bindings a fiber fork starts from, so a
    /// body can read a parameter or local of the function that started it while
    /// writes stay confined to the worker's cloned scopes.
    fn fork_for_parallel_worker(&self) -> Vm {
        let mut vm = self.fork_for_fiber();
        vm.locals = self.locals.clone();
        vm.frame_scope_base = self.frame_scope_base;
        // Without a collection output gate the worker gets the parent's
        // private output budget as its starting point; collection workers
        // override it with an ordered gate handle whose admission is
        // schedule-independent and charged before a line is retained.
        vm.output_bytes = self.output_bytes;
        vm.output_full = self.output_full;
        vm
    }

    fn fiber_state_snapshot(&self) -> FiberSnapshot {
        FiberSnapshot {
            globals: self.globals.clone(),
            constants: self.constants.clone(),
            context: self.context.clone(),
            output: Vec::new(),
            steps: self.steps,
            shared_steps: self.shared_steps.clone(),
        }
    }

    fn fiber_event_snapshot(&mut self) -> FiberSnapshot {
        let output = std::mem::take(&mut self.output);
        FiberSnapshot {
            globals: self.globals.clone(),
            constants: self.constants.clone(),
            context: self.context.clone(),
            output,
            steps: self.steps,
            shared_steps: self.shared_steps.clone(),
        }
    }

    fn apply_fiber_snapshot(&mut self, snapshot: FiberSnapshot) {
        self.globals = snapshot.globals;
        self.constants = snapshot.constants;
        self.context = snapshot.context;
        self.shared_steps = snapshot.shared_steps;
        // Re-enter the joiner's step frame. A fiber that ran inside a
        // collection worker inherited that chunk's window-anchored base (near
        // `max_steps`); carrying that base back out would shrink the enclosing
        // program's real budget even though the ordered merge already charged
        // the fiber's work once. The joiner's snapshot is the authority for
        // the counter on every resume; a step line spent by the fiber is
        // reported back in its yield/finish snapshot and merged there.
        self.steps = snapshot.steps;
    }

    /// Merges the worker's yielded output and spent steps into the joiner,
    /// charging the joiner's running totals rather than starting a fresh budget
    /// per yield or per fiber.
    fn merge_fiber_snapshot(&mut self, snapshot: FiberSnapshot) -> Result<()> {
        let FiberSnapshot {
            globals,
            constants,
            context,
            output,
            steps,
            shared_steps: _shared_steps,
        } = snapshot;
        if steps > self.max_steps {
            return Err(Error::Limit(
                LimitKind::StepBudget,
                crate::parallel::step_budget_message(self.max_steps),
                self.span(),
            ));
        }
        // The joiner keeps its own shared budget: the snapshot only carries the
        // worker's state, and the ordered merge charges its steps once.
        self.steps = self.steps.max(steps);
        self.globals = globals;
        self.constants = constants;
        self.context = context;
        let limit = crate::wasm::MAX_OUTPUT_BYTES;
        for line in output {
            let needed = line.len().saturating_add(1);
            if self.output_full || self.output_bytes.saturating_add(needed) > limit {
                self.output_full = true;
                return Err(Error::Limit(
                    LimitKind::OutputLimit,
                    crate::fiber::output_limit_message(limit),
                    self.span(),
                ));
            }
            self.output_bytes += needed;
            self.output.push(line);
        }
        Ok(())
    }

    fn spawn_fiber(&mut self, args: Vec<Value>) -> Result<Value> {
        let Some(first) = args.first() else {
            return Err(Error::Runtime(
                crate::fiber::spawn_requires_function(None),
                self.span(),
            ));
        };
        let function = match first.kind_ref() {
            Some(ValueKind::Function(function)) => function.as_ref().clone(),
            _ => {
                return Err(Error::Runtime(
                    crate::fiber::spawn_requires_function(Some(first)),
                    self.span(),
                ))
            }
        };
        self.spawn_function_task(function, args[1..].to_vec())
    }

    /// Spawns one task for `function` with `call_args`, answering its handle.
    ///
    /// Shared by `fiber.spawn`, the `spawn <call>` prefix and a direct call of
    /// an `async to` function. The worker runs the function body directly so
    /// an async function does not recursively spawn another task when its own
    /// frame starts.
    fn spawn_function_task(
        &mut self,
        function: FunctionValue,
        call_args: Vec<Value>,
    ) -> Result<Value> {
        let Some(program) = self.fiber_program.upgrade() else {
            return Err(Error::Runtime(
                "fiber was resumed after its joiner ended".to_string(),
                self.span(),
            ));
        };
        let Some(charge) = program.charge_live() else {
            return Err(Error::Limit(
                LimitKind::Fiber,
                crate::fiber::too_many_fibers(),
                self.span(),
            ));
        };
        let Some(id) = program.next_id() else {
            return Err(Error::Limit(
                LimitKind::Fiber,
                crate::fiber::fiber_id_exhausted(),
                self.span(),
            ));
        };
        let (command_sender, command_receiver) = std::sync::mpsc::channel();
        let (event_sender, event_receiver) = std::sync::mpsc::channel();
        let (stack_size, fiber_depth) = crate::fiber::fiber_stack_and_depth(self.max_call_depth);
        let mut worker_vm = self.fork_for_fiber();
        worker_vm.max_call_depth = fiber_depth;
        let spawned = std::thread::Builder::new()
            .name(format!("redblue-fiber-{id}"))
            .stack_size(stack_size)
            .spawn(move || {
                run_fiber_worker(
                    worker_vm,
                    command_receiver,
                    event_sender,
                    function,
                    call_args,
                )
            });
        if let Err(error) = spawned {
            return Err(Error::Runtime(
                format!("fiber.spawn could not start a fiber: {error}"),
                self.span(),
            ));
        }
        program.insert(
            id,
            FiberTask {
                sender: command_sender,
                receiver: event_receiver,
            },
            charge,
        );
        if let Some(log) = &self.fiber_spawn_log {
            log.record(id);
        }
        Ok(program.make_handle(id))
    }

    /// Evaluates `spawn <call>`: evaluates the call's arguments, resolves the
    /// called function, starts a task for it and answers its handle.
    fn evaluate_spawn(&mut self, call: &Expr) -> Result<Value> {
        match call {
            Expr::Call { name, args } => {
                let arg_values: Result<Vec<Value>> =
                    args.iter().map(|arg| self.evaluate(arg)).collect();
                let arg_values = arg_values?;
                let bound = self.get_var(name);
                let function = self
                    .local_function(name)
                    .or_else(|| self.global_function(name))
                    .or_else(|| {
                        bound.as_ref().and_then(|value| match value.kind_ref() {
                            Some(ValueKind::Function(function)) => Some(function.as_ref().clone()),
                            _ => None,
                        })
                    });
                let Some(function) = function else {
                    let message = match &bound {
                        Some(value) => crate::fiber::spawn_syntax_requires_function(Some(value)),
                        None => format!("spawn requires a function, but '{name}' is not declared"),
                    };
                    return Err(Error::Runtime(message, self.span()));
                };
                self.spawn_function_task(function, arg_values)
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
            } => {
                let arg_values: Result<Vec<Value>> =
                    args.iter().map(|arg| self.evaluate(arg)).collect();
                let arg_values = arg_values?;
                let Expr::Variable(receiver_name, _) = receiver.as_ref() else {
                    return Err(Error::Runtime(
                        crate::fiber::SPAWN_CALL_SHAPE_ERROR.to_string(),
                        self.span(),
                    ));
                };
                let module = self
                    .context
                    .module_aliases
                    .get(receiver_name)
                    .cloned()
                    .unwrap_or_else(|| receiver_name.clone());
                let qualified = qualified_member(&module, method);
                let bound = self.get_var(&qualified);
                let function = self
                    .local_function(&qualified)
                    .or_else(|| self.global_function(&qualified))
                    .or_else(|| {
                        bound.as_ref().and_then(|value| match value.kind_ref() {
                            Some(ValueKind::Function(function)) => Some(function.as_ref().clone()),
                            _ => None,
                        })
                    });
                let Some(function) = function else {
                    let message = match &bound {
                        Some(value) => crate::fiber::spawn_syntax_requires_function(Some(value)),
                        None => {
                            format!("spawn requires a function, but '{qualified}' is not declared")
                        }
                    };
                    return Err(Error::Runtime(message, self.span()));
                };
                self.spawn_function_task(function, arg_values)
            }
            _ => Err(Error::Runtime(
                crate::fiber::SPAWN_CALL_SHAPE_ERROR.to_string(),
                self.span(),
            )),
        }
    }

    /// Waits for a task handle to finish and answers its result.
    fn await_task(&mut self, task: Value) -> Result<Value> {
        let Some(program) = self.fiber_program.upgrade() else {
            return Err(Error::Runtime(
                "fiber was resumed after its joiner ended".to_string(),
                self.span(),
            ));
        };
        let Some(id) = program.handle_id(&task) else {
            return Err(Error::Runtime(
                crate::fiber::await_requires_handle(Some(&task)),
                self.span(),
            ));
        };
        if program.is_finished(id) {
            return Err(Error::Runtime(crate::fiber::await_finished(), self.span()));
        }
        let mut resumes = 0usize;
        loop {
            let value = self.resume_fiber(vec![task.clone()])?;
            if program.is_finished(id) {
                return Ok(value);
            }
            resumes += 1;
            if resumes > crate::fiber::MAX_AWAIT_RESUMES {
                drop(program.take(id));
                program.remember_finished(id);
                return Err(Error::Limit(
                    LimitKind::Fiber,
                    crate::fiber::too_many_await_resumes(),
                    self.span(),
                ));
            }
        }
    }

    fn yield_fiber(&mut self, value: Value) -> Result<Value> {
        if self.active_yield.is_none() {
            return Err(Error::Runtime(
                crate::fiber::yield_outside_fiber(),
                self.span(),
            ));
        }
        if self.nested_fiber_driver_depth > 0 {
            return Err(Error::Runtime(
                crate::fiber::yield_inside_driver(),
                self.span(),
            ));
        }
        let Some(context) = self.active_yield.take() else {
            return Err(Error::Runtime(
                crate::fiber::yield_outside_fiber(),
                self.span(),
            ));
        };
        let snapshot = self.fiber_event_snapshot();
        let span = self.span();
        if context
            .sender
            .send(FiberEvent::Yielded { value, snapshot })
            .is_err()
        {
            return Err(Error::Runtime(
                "fiber.yield could not reach its joiner".to_string(),
                span,
            ));
        }
        match context.receiver.recv() {
            Ok(FiberCommand::Resume { value, snapshot }) => {
                self.apply_fiber_snapshot(snapshot);
                self.active_yield = Some(context);
                Ok(value)
            }
            Err(_) => Err(Error::Runtime(
                "fiber was resumed after its joiner ended".to_string(),
                span,
            )),
        }
    }

    fn resume_fiber(&mut self, args: Vec<Value>) -> Result<Value> {
        let Some(program) = self.fiber_program.upgrade() else {
            return Err(Error::Runtime(
                "fiber was resumed after its joiner ended".to_string(),
                self.span(),
            ));
        };
        let handle_value = args.first();
        let id = handle_value
            .and_then(|value| program.handle_id(value))
            .ok_or_else(|| {
                Error::Runtime(
                    crate::fiber::resume_requires_handle(handle_value),
                    self.span(),
                )
            })?;
        if args.len() > 2 {
            return Err(Error::Runtime(
                crate::fiber::wrong_arity("resume", "a handle and an optional value", args.len()),
                self.span(),
            ));
        }
        let resume_value = args.get(1).cloned().unwrap_or(Value::Nothing());
        let Some(slot) = program.take(id) else {
            if program.is_finished(id) {
                return Err(Error::Runtime(crate::fiber::finished(), self.span()));
            }
            return Err(Error::Runtime(
                crate::fiber::resume_requires_handle(handle_value),
                self.span(),
            ));
        };
        let snapshot = self.fiber_state_snapshot();
        if slot
            .task
            .sender
            .send(FiberCommand::Resume {
                value: resume_value,
                snapshot,
            })
            .is_err()
        {
            program.remember_finished(id);
            return Err(Error::Runtime(
                "fiber is no longer running".to_string(),
                self.span(),
            ));
        }
        match slot.task.receiver.recv() {
            Ok(FiberEvent::Yielded { value, snapshot }) => {
                match self.merge_fiber_snapshot(snapshot) {
                    Ok(()) => {
                        program.put(id, slot);
                        Ok(value)
                    }
                    Err(error) => {
                        program.remember_finished(id);
                        Err(error)
                    }
                }
            }
            Ok(FiberEvent::Finished {
                result,
                snapshot,
                cancelled,
            }) => {
                let merged = self.merge_fiber_snapshot(snapshot);
                program.remember_finished(id);
                merged?;
                result.map_err(|error| {
                    if cancelled {
                        crate::channel::record_cancellation(&error);
                    }
                    crate::fiber::with_span(error, self.span())
                })
            }
            Err(_) => {
                program.remember_finished(id);
                Err(Error::Runtime(
                    "fiber ended without producing a result".to_string(),
                    self.span(),
                ))
            }
        }
    }

    /// The expanded runtime view of a module's scope, reused while a live view
    /// of the same raw scope is already held on the call stack.
    fn module_runtime_scope(&mut self, scope: &Arc<CapturedScope>) -> CapturedScope {
        let key = Arc::as_ptr(scope) as *const () as usize;
        let hit = self
            .module_runtime_scopes
            .get(&key)
            .and_then(|(weak_raw, weak_expanded)| {
                weak_raw
                    .upgrade()
                    .filter(|held| Arc::ptr_eq(held, scope))
                    .and_then(|_| weak_expanded.upgrade())
            });
        if let Some(expanded) = hit {
            return expanded;
        }
        self.module_runtime_scopes
            .retain(|_, (weak_raw, weak_expanded)| {
                weak_raw.strong_count() > 0 && weak_expanded.is_live()
            });
        let expanded = crate::value::module_runtime_scope(scope);
        self.module_runtime_scopes
            .insert(key, (Arc::downgrade(scope), expanded.downgrade()));
        expanded
    }

    /// Calls a user function, starting a task when the function is declared
    /// `async to`.
    fn call_user_function(
        &mut self,
        name: &str,
        function: &FunctionValue,
        args: &[Value],
    ) -> Result<Value> {
        if function.is_async() {
            return self.spawn_function_task(function.clone(), args.to_vec());
        }
        self.call_user_function_direct(name, function, args)
    }

    /// Runs a user function's body on the current stack.
    fn call_user_function_direct(
        &mut self,
        name: &str,
        function: &FunctionValue,
        args: &[Value],
    ) -> Result<Value> {
        let package = function.package().cloned();
        let _package_guard = crate::capability::enter_function_package(package.as_ref());
        // A decorated function is answered from memory before the call-depth
        // guard: a hit does not enter the body, so it does not cost a frame.
        // The lookup is by function identity, so two same-named declarations
        // never share a cache.
        //
        // A declaration that wrote a `needs` or `guarantees` clause cannot take
        // this path. A `needs` clause reads the parameters, so it can only be
        // evaluated once the frame exists; either clause may name state outside
        // the frame (`needs budget is greater than 0`,
        // `guarantees x <= limit`), so a remembered answer does not licence
        // skipping the caller's obligation. Those declarations look the cache up
        // again below, in the frame, after the precondition has held.
        if function.needs().is_empty() && function.guarantees().is_empty() {
            if let Some(value) = function.cached(args) {
                if let Some(profiler) = self.profiler.as_mut() {
                    profiler.record_cached_call(name);
                }
                return Ok(value);
            }
        }
        if self.call_depth >= self.max_call_depth {
            return Err(Error::Limit(
                LimitKind::CallDepth,
                format!(
                    "Maximum call depth of {} reached while calling '{}'",
                    self.max_call_depth, name
                ),
                self.span(),
            ));
        }

        // The captured scopes go on the stack *above* the caller's frames, and
        // the parameters above those, so the body reads its own environment
        // rather than a same-named binding of whoever called it, and a
        // parameter shadows what it captured.
        let caller_depth = self.locals.len();
        for scope in function.captured.iter() {
            self.locals.push(scope.clone());
        }
        if let Some(scope) = function.module_scope().cloned() {
            let expanded = self.module_runtime_scope(&scope);
            self.locals.push(expanded);
        }
        // Where this frame's own scopes begin: above the captured ones it
        // dragged in, so `.locals` inside the frame lists the frame's bindings
        // and not its caller's world. Saved and restored with the frame.
        let caller_scope_base = self.frame_scope_base;
        self.frame_scope_base = self.locals.len();
        self.push_scope();
        for (index, param) in function.params.iter().enumerate() {
            let value = args.get(index).cloned().unwrap_or(Value::Nothing());
            self.declare(param);
            self.set_var(param, value)?;
        }
        // The frame is on the stack while its body runs and only then: every
        // statement the body evaluates sees it, and the caller's statements
        // before the call and after the return do not. Both lists pop on every
        // path out of the call, including the failing one.
        self.call_stack.push(name.to_string());
        self.frame_writes.push(HashSet::new());
        self.call_depth += 1;
        // A function body is not lexically inside the caller's loop, so a
        // `break` written there has no loop of its own and must be refused
        // rather than reaching out and ending the caller's iteration. The
        // depth is restored on the way out, including the failing path.
        //
        // The pending signal is saved with it: a call made while a `break` or a
        // `skip` is raised — from a `finally` running on the way out of a loop —
        // is still inside the region that raised it, so the signal belongs to
        // the loop's caller and the call must not touch it.
        let caller_loop_depth = std::mem::replace(&mut self.loop_depth, 0);
        let caller_iteration_scope = self.iteration_scope.take();
        let caller_loop_control = self.loop_control.take();
        // A `return` pending outside this call belongs to whoever made the call
        // — a `finally` running on the way out of its function, say — so it is
        // held across the body and put back below, exactly as the loop signal is.
        let caller_return = self.return_value.take();
        // A function value the bytecode VM built names a compiled block instead
        // of statements, and cannot be run by this walker. `rb run` only ever
        // builds statements itself, so reaching this is a caller mixing the two
        // VMs rather than a program that did something.
        let FunctionBody::Statements(body) = &function.body else {
            self.call_depth -= 1;
            self.loop_depth = caller_loop_depth;
            self.iteration_scope = caller_iteration_scope;
            self.loop_control = caller_loop_control;
            self.return_value = caller_return;
            self.truncate_locals(caller_depth);
            self.frame_scope_base = caller_scope_base;
            self.frame_writes.pop();
            self.call_stack.pop();
            return Err(Error::Runtime(
                format!(
                    "'{}' has a compiled body, which only `rb vm` can run",
                    function.name
                ),
                self.span(),
            ));
        };
        // The precondition is checked in the frame, before the body and before
        // the cache is consulted, so a `needs` clause holds on a cache hit too.
        // A cache hit still runs the postcondition in that frame: it may name
        // state outside the frame, so the remembered answer must satisfy the
        // clauses against the current state rather than the state it was first
        // proved against. The body's own frame scope is restored from the
        // snapshot recorded with the answer, so a postcondition may also name a
        // local the body introduced without the body running again.
        let track_frame_snapshot = !function.guarantees().is_empty();
        let mut frame_snapshot: Option<CapturedScope> = None;
        let mut was_hit = false;
        let mut profile_open = false;
        let outcome = match self.check_contracts(
            function.needs(),
            "precondition",
            name,
            function.declaration_span(),
        ) {
            Ok(()) => match function.cached_entry(args) {
                Some((value, frame)) => {
                    was_hit = true;
                    if track_frame_snapshot {
                        if !frame.is_empty() {
                            if let Some(scope) = self.locals.get_mut(self.frame_scope_base) {
                                *scope = frame.clone();
                            }
                        }
                        frame_snapshot = Some(frame);
                    }
                    if let Some(profiler) = self.profiler.as_mut() {
                        profiler.record_cached_call(name);
                    }
                    Ok(value)
                }
                None => {
                    self.profile_call_enter(name);
                    profile_open = true;
                    let outcome = self.execute_statements(body);
                    if outcome.is_ok() && track_frame_snapshot {
                        frame_snapshot = self.locals.get(self.frame_scope_base).cloned();
                    }
                    outcome
                }
            },
            Err(error) => Err(error),
        };
        if profile_open {
            self.profile_call_exit();
        }
        let returned = self.return_value.take();
        // What the call answers with: the `give back` / `return` value when the
        // body raised one, and the body's own last value otherwise.
        let outcome = outcome.map(|value| returned.unwrap_or(value));
        let outcome = match outcome {
            Ok(value) => self.check_guarantees(function, name, value),
            Err(error) => Err(error),
        };
        self.call_depth -= 1;
        self.loop_depth = caller_loop_depth;
        self.iteration_scope = caller_iteration_scope;
        self.loop_control = caller_loop_control;
        self.return_value = caller_return;
        // Truncated rather than popped one at a time, so the stack is balanced
        // even when the body failed part way through and left a scope behind.
        self.truncate_locals(caller_depth);
        self.frame_scope_base = caller_scope_base;
        self.frame_writes.pop();
        self.call_stack.pop();

        if !was_hit {
            if let Ok(value) = &outcome {
                match frame_snapshot {
                    Some(frame) => function.remember_with_frame(args, value.clone(), frame),
                    None => function.remember(args, value.clone()),
                }
            }
        }

        outcome
    }

    /// Binds the value the call answers with as `result` and checks the
    /// declaration's `guarantees` clauses.
    ///
    /// The frame is still live here — the caller unwinds it after this returns
    /// — so a postcondition may name the parameters, the body's own locals and
    /// `result`. `result` is bound in the frame scope the body used and lives no
    /// longer than the check, so it is invisible outside the clause.
    fn check_guarantees(
        &mut self,
        function: &FunctionValue,
        name: &str,
        value: Value,
    ) -> Result<Value> {
        if function.guarantees().is_empty() {
            return Ok(value);
        }
        self.declare("result");
        self.set_var("result", value.clone())?;
        self.check_contracts(
            function.guarantees(),
            "postcondition",
            name,
            function.declaration_span(),
        )
        .map(|()| value)
    }
}

/// Runs one spawned fiber on its dedicated stack until it yields or finishes.
///
/// The fiber blocks inside `yield_fiber` waiting for its joiner's next command,
/// so a single OS thread is active at a time and the interleaving is
/// deterministic. Shared program state is synchronised at every resume and
/// yield, while the fiber's own Rust call stack preserves its locals.
fn run_fiber_worker(
    mut vm: Vm,
    command_receiver: std::sync::mpsc::Receiver<FiberCommand>,
    event_sender: std::sync::mpsc::Sender<FiberEvent>,
    function: FunctionValue,
    args: Vec<Value>,
) {
    let Ok(FiberCommand::Resume { snapshot, .. }) = command_receiver.recv() else {
        return;
    };
    vm.apply_fiber_snapshot(snapshot);
    vm.active_yield = Some(FiberYieldContext {
        sender: event_sender.clone(),
        receiver: command_receiver,
    });
    let result = vm.call_user_function_direct(&function.name, &function, &args);
    let cancelled = crate::channel::take_cancellation(&result);
    let snapshot = vm.fiber_event_snapshot();
    let _ = event_sender.send(FiberEvent::Finished {
        result,
        snapshot,
        cancelled,
    });
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::HashMap;

    /// The frame base is an index into the locals stack, and it says where the
    /// frame's own scopes begin inside it.
    ///
    /// `observe_bindings` replaces that stack wholesale - it hands the VM the
    /// bindings of an observed step, and the step's scopes are not the scopes
    /// the VM was holding. A base left over from before the replacement is an
    /// index into a stack that no longer exists, so it points at the wrong
    /// scopes, and `DebugEvent::scope_base` would hand the watcher the
    /// caller's bindings as the frame's own.
    ///
    /// The base is only non-zero while a call is open, so the test makes one:
    /// a function that calls another puts a frame on the stack, and the base
    /// moves past the scopes the call captured.
    #[test]
    fn edge_observing_bindings_restarts_the_frame_base() {
        let mut vm = Vm::new();

        // The base is only non-zero while a call is open, and no call is open
        // here, so it is put where a live frame would have put it: the point is
        // that `observe_bindings` restarts it whatever it was.
        assert_eq!(
            vm.frame_scope_base, 0,
            "a VM with no call open has its frame base at the top of the stack"
        );
        vm.frame_scope_base = 3;

        // The bindings of an observed step replace the stack. The base must be
        // restarted with them, not carried over from the stack they replaced.
        vm.observe_bindings(&[], &HashMap::new());

        assert_eq!(
            vm.frame_scope_base, 0,
            "the frame base is an index into the locals stack, and \
             observe_bindings replaced that stack, so the base has to be \
             restarted with it"
        );
    }

    /// A program VM starts with an empty reader table.
    ///
    /// A host that builds a `Vm` per program on one thread — the API the REPL
    /// itself drives — must not inherit the streaming readers the previous
    /// program left open. The table is thread-scoped, so without a reset when
    /// the VM is built, a program that leaked all 64 slots makes the next
    /// program's first `files.open_lines` fail even though the leaky program
    /// has ended.
    #[test]
    fn edge_a_fresh_vm_releases_the_readers_the_previous_program_leaked() {
        let _serial = crate::value::cycle_test_lock();
        {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target/tmp/p177-vm-reset")
                .join(format!("vm-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("scratch directory");
            let path = dir.join("two.txt");
            std::fs::write(&path, "one\ntwo\n").expect("fixture written");
            let path_text = path
                .to_string_lossy()
                .replace('\\', "\\\\")
                .replace('"', "\\\"");

            let leaky = crate::lexer::Lexer::tokenize(&format!(
                "set path to \"{path_text}\"\n\
             set held to []\n\
             repeat 64 times\n\
                 set handle to files.open_lines(path)\n\
                 append(\"held\", handle)\n\
                 set line to files.next_line(handle)\n\
             end\n\
             set message to \"\"\n\
             try\n\
                 set extra to files.open_lines(path)\n\
             catch error of Runtime failure\n\
                 set message to failure.message\n\
             end\n\
             contains(message, \"open file readers\")"
            ))
            .and_then(crate::parser::parse)
            .expect("the leaky fixture is a valid program");
            let next = crate::lexer::Lexer::tokenize(&format!(
                "set handle to files.open_lines(\"{path_text}\")\n\
             set line to files.next_line(handle)\n\
             files.close(handle)\n\
             line"
            ))
            .and_then(crate::parser::parse)
            .expect("the second fixture is a valid program");

            // Both programs run on this test's one thread, each through the
            // program-VM constructor a host would use. The first leaves all 64
            // readers open and every handle unreachable when it ends.
            let mut first = Vm::new();
            let leaked = first.run(&leaky).expect("the leaky program runs");
            assert_eq!(
                leaked.to_string(),
                "yes",
                "the leaky program must fill the table and be refused one more"
            );

            let mut second = Vm::new();
            let line = second.run(&next).expect(
                "the next program on this thread must start with every reader slot free, \
             not inherit the readers the leaky program left open",
            );
            assert_eq!(line.to_string(), "one");

            // The leaky program again, then check the two directory-rooted
            // constructors. `new_in` is the session/scratch constructor: it shares
            // the running program's thread and must leave its live readers alone.
            let mut third = Vm::new();
            let leaked = third.run(&leaky).expect("the leaky program runs again");
            assert_eq!(
                leaked.to_string(),
                "yes",
                "the leaky program must fill the table and be refused one more"
            );
            let mut scratch = Vm::new_in(&dir);
            let refused = scratch.run(&next).expect_err(
                "a non-program VM must not reset the reader table and release the \
             running program's readers",
            );
            assert!(
                format!("{refused}").contains("open file readers"),
                "expected the 64-reader limit to hold, got: {refused}"
            );

            // A host starting a program found in a directory uses the
            // program-boundary constructor, which does release the readers the
            // previous program left open.
            let mut fourth = Vm::new_program_in(&dir);
            let line = fourth.run(&next).expect(
                "a program VM in a directory must start with every reader slot free, \
             not inherit the readers the previous program left open",
            );
            assert_eq!(line.to_string(), "one");

            let _ = std::fs::remove_dir_all(&dir);
        }
        crate::value::collect_cycles();
    }

    /// A user function's body is not part of the block being profiled, so its
    /// time belongs to the line that called it. The body's own lines are never
    /// timed, even though they run inside the call-site statement.
    #[test]
    fn profile_keeps_a_user_function_body_at_its_call_site() {
        let _serial = crate::value::cycle_test_lock();
        {
            let source = "\
to add_up(n)
    set total to 0
    for each i from 1 to n
        set total to total + i
    end
    give back total
end
set answer to add_up(20000)
";
            let program = crate::lexer::Lexer::tokenize(source)
                .and_then(|tokens| crate::parser::Parser::new(tokens).parse())
                .expect("the profiling fixture is a valid program");

            let mut vm = Vm::new();
            vm.start_line_profile();
            vm.run(&program).expect("the fixture runs");

            let timings = vm
                .take_line_profile()
                .expect("a profile was started and not yet taken");
            assert!(
                timings.iter().any(|(line, _)| *line == 8),
                "the call-site line is timed: {:?}",
                timings
            );
            for body_line in 2..=6 {
                assert!(
                    !timings.iter().any(|(line, _)| *line == body_line),
                    "line {body_line} is inside the function body and must stay \
                 attributed to the call site, not itself: {:?}",
                    timings
                );
            }
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_a_return_in_either_branch_leaves_the_trailing_return_unreached() {
        let _serial = crate::value::cycle_test_lock();
        let source = "\
to classify(n)
    if n > 0 then
        return \"positive\"
    else
        return \"other\"
    end
    return \"unreachable\"
end
classify({})
";
        for (argument, expected) in [(5, "positive"), (-1, "other")] {
            let value = crate::run_source_value(&source.replace("{}", &argument.to_string()))
                .expect("the classified program runs");
            assert!(
                matches!(value.kind(), ValueKind::Text(ref text) if text.as_str() == expected),
                "classify({argument}) should answer {expected:?}, not {value:?}"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_a_give_back_inside_two_loops_returns_the_outer_answer() {
        let _serial = crate::value::cycle_test_lock();
        let value = crate::run_source_value(
            "to first_match(xs, target)\n\
             \x20   for each a in xs\n\
             \x20       for each b in xs\n\
             \x20           if b is target then\n\
             \x20               give back a + b\n\
             \x20           end\n\
             \x20       end\n\
             \x20   end\n\
             \x20   give back 0\n\
             end\n\
             first_match([1, 2, 3], 2)\n",
        )
        .expect("the nested-loop program runs");
        assert!(
            matches!(value.kind(), ValueKind::Number(answer) if answer == 3.0),
            "the return should leave both loops with 1 + 2, not {value:?}"
        );
    }

    #[test]
    fn edge_a_give_back_with_a_failing_expression_is_reported_at_the_call() {
        let _serial = crate::value::cycle_test_lock();
        let error = crate::run_source_value(
            "to f()\n\
             \x20   give back 1 / 0\n\
             end\n\
             f()\n",
        )
        .expect_err("a failing return expression must be reported");
        assert!(
            error.message().contains("Division by zero"),
            "the failure should name the division, not be swallowed: {error:?}"
        );
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_a_return_from_a_nested_function_inside_a_finally_leaves_only_that_function() {
        let _serial = crate::value::cycle_test_lock();
        let value = crate::run_source_value(
            "to outer()\n\
             \x20   try\n\
             \x20       give back 1\n\
             \x20   finally\n\
             \x20       set inner to to () give back 99\n\
             \x20       set unused to inner()\n\
             \x20   end\n\
             end\n\
             outer()\n",
        )
        .expect("the nested-function program runs");
        assert!(
            matches!(value.kind(), ValueKind::Number(answer) if answer == 1.0),
            "the inner function's return must stay inside the finally, not replace the outer answer: {value:?}"
        );
    }

    #[test]
    fn edge_a_valueless_return_from_a_repeat_loop_answers_nothing() {
        let _serial = crate::value::cycle_test_lock();
        let value = crate::run_source_value(
            "to nothing_from_loop()\n\
             \x20   set i to 0\n\
             \x20   repeat 3 times\n\
             \x20       set i to i + 1\n\
             \x20       if i is 2 then\n\
             \x20           give back\n\
             \x20       end\n\
             \x20   end\n\
             \x20   give back 42\n\
             end\n\
             nothing_from_loop()\n",
        )
        .expect("the valueless-return program runs");
        assert!(
            matches!(value.kind(), ValueKind::Nothing),
            "a valueless return from a loop must answer nothing, not the trailing answer: {value:?}"
        );
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_a_return_with_a_failing_expression_inside_a_loop_is_reported() {
        let _serial = crate::value::cycle_test_lock();
        let error = crate::run_source_value(
            "to f()\n\
             \x20   repeat 1 times\n\
             \x20       give back 1 / 0\n\
             \x20   end\n\
             end\n\
             f()\n",
        )
        .expect_err("a failing return expression inside a loop must be reported");
        assert!(
            error.message().contains("Division by zero"),
            "the loop return's failure should name the division, not be swallowed: {error:?}"
        );
        crate::value::collect_cycles();
    }

    /// Builds a record whose `self` field holds a closure that captures the
    /// record again, and returns a weak handle to the record's field storage so
    /// a test can tell whether the cycle was actually freed.
    fn self_cycle_record() -> (Value, crate::intrusive::SharedWeak<Fields>) {
        let record = Value::record(Fields::new());
        let watch = crate::value::Shared::downgrade(match record.kind_ref() {
            Some(ValueKind::Record(fields)) => fields,
            _ => panic!("expected a record, got {:?}", record.kind()),
        });
        let mut captured = CapturedScope::new();
        captured.insert("record".to_string(), record.clone());
        let closure = Value::Function(Box::new(FunctionValue::new(
            "self_cycle".to_string(),
            Vec::new(),
            FunctionBody::Statements(Arc::new(Vec::<Stmt>::new())),
            Arc::new(vec![captured]),
        )));
        let fields = crate::value::Shared::as_ptr(match record.kind_ref() {
            Some(ValueKind::Record(fields)) => fields,
            _ => panic!("expected a record, got {:?}", record.kind()),
        }) as *mut Fields;
        // SAFETY: the test is single-threaded and the map is not borrowed across
        // the call. Writing through the owned map closes the cycle on the node
        // the closure captured; `set_field` would copy the map and leave the
        // closure pointing at the pre-copy node.
        unsafe {
            (*fields).insert("self".to_string(), closure);
        }
        (record, watch)
    }

    #[test]
    fn edge_a_cycle_released_only_by_a_loop_scope_is_collected_at_run_end() {
        let _serial = crate::value::cycle_test_lock();
        let (record, watch) = self_cycle_record();
        let mut vm = Vm::new();

        // The loop turn binds the only outside handle in its own scope and ends
        // without touching a global, so truncating that scope is the sole
        // release the end-of-run pass has to notice.
        vm.run_iteration(Some("item"), Some(record), &[])
            .expect("the loop turn should run");
        vm.run(&Program {
            annotations: Vec::new(),
            statements: Vec::new(),
        })
        .expect("the empty program should run");

        assert!(
            watch.upgrade().is_none(),
            "the end-of-run pass must reclaim a cycle whose last handle was a loop scope slot"
        );
    }

    #[test]
    fn edge_a_dropped_cycle_is_collected_mid_run_by_the_statement_cadence() {
        let _serial = crate::value::cycle_test_lock();
        let (record, watch) = self_cycle_record();
        let mut vm = Vm::new();
        vm.set_global_binding("box", Some(record));

        // The first statement drops the cycle's only outside binding; the rest
        // are trivial statements that carry the run past the mid-run cadence.
        // Executing them one at a time mirrors the loop `run` drives, so a
        // collection observed here happens *during* the run, not in the
        // end-of-run pass that wraps it.
        let mut source = String::from("set box to nothing\nset n to 0\n");
        for _ in 0..crate::value::CYCLE_COLLECTION_INTERVAL {
            source.push_str("set n to n + 1\n");
        }
        let tokens = crate::lexer::Lexer::tokenize(&source).expect("source lexes");
        let program = crate::parser::parse(tokens).expect("source parses");

        let mut collected_mid_run = false;
        for statement in &program.statements {
            vm.execute_statement(statement)
                .expect("the statement should run");
            // A weak count does not take a strong handle to the fields the way
            // `upgrade` does; a transient strong handle seen by a concurrent
            // collector's root pass on another test thread would look external
            // and keep the cycle alive.
            if watch.strong_count() == 0 {
                collected_mid_run = true;
                break;
            }
        }
        // A collector running on another test thread may have taken the shared
        // candidate flag; it is collecting this cycle in parallel and simply
        // has not finished yet. Keep executing trivial statements (still with
        // no end-of-run pass) until the collection is observable.
        let last = program
            .statements
            .last()
            .expect("the program has trivial statements");
        let mut extra = 0;
        while !collected_mid_run && extra < crate::value::CYCLE_COLLECTION_INTERVAL * 16 {
            vm.execute_statement(last)
                .expect("the extra statement should run");
            extra += 1;
            if watch.strong_count() == 0 {
                collected_mid_run = true;
            }
        }

        assert!(
            collected_mid_run,
            "a cycle dropped inside a run must be reclaimed by the mid-run cadence, not only at return"
        );
    }

    #[test]
    #[should_panic(expected = "cycle storage is gone")]
    fn edge_a_mid_run_collected_cycle_cannot_be_revived() {
        let _serial = crate::value::cycle_test_lock();
        let (record, watch) = self_cycle_record();
        let mut vm = Vm::new();
        vm.set_global_binding("box", Some(record));

        // Run the whole statement list by hand so only the mid-run cadence can
        // have collected the dropped cycle; there is no end-of-run pass here.
        let mut source = String::from("set box to nothing\nset n to 0\n");
        for _ in 0..crate::value::CYCLE_COLLECTION_INTERVAL {
            source.push_str("set n to n + 1\n");
        }
        let tokens = crate::lexer::Lexer::tokenize(&source).expect("source lexes");
        let program = crate::parser::parse(tokens).expect("source parses");
        for statement in &program.statements {
            vm.execute_statement(statement)
                .expect("the statement should run");
        }
        // A concurrent pass on another test thread may still be completing the
        // collection this run armed; keep executing trivial statements (with no
        // end-of-run pass) rather than sampling before it finishes.
        let last = program
            .statements
            .last()
            .expect("the program has trivial statements");
        let mut extra = 0;
        while watch.strong_count() > 0 && extra < crate::value::CYCLE_COLLECTION_INTERVAL * 16 {
            vm.execute_statement(last)
                .expect("the extra statement should run");
            extra += 1;
        }

        let _revived = watch.upgrade().expect("cycle storage is gone");
    }

    #[test]
    fn edge_explicit_limits_normalize_zero_call_depth_for_stack_and_vm() {
        let _serial = crate::value::cycle_test_lock();
        let source = "to add(n)\n    if n is 0 then\n        give back 0\n    end\n    give back n + add(n - 1)\nend\nadd(3)\n";
        let tokens = crate::lexer::Lexer::tokenize(source).expect("source lexes");
        let program = crate::parser::parse(tokens).expect("source parses");
        let (vm, result) = run_isolated_with_limits(&program, 0, 0, 0);
        assert_eq!(
            result.expect("the program should run"),
            Value::Number(6.0),
            "a zero call depth must run at the default depth, not a one-frame stack"
        );
        assert_eq!(
            vm.max_call_depth, MAX_CALL_DEPTH,
            "a zero call depth must select MAX_CALL_DEPTH"
        );
        assert_eq!(vm.max_iterations, MAX_ITERATIONS);
        assert_eq!(vm.max_steps, MAX_STEPS);

        let vm = Vm::with_limits_and_depth(0, 0, 0);
        assert_eq!(vm.max_call_depth, MAX_CALL_DEPTH);
        assert_eq!(vm.max_iterations, MAX_ITERATIONS);
        assert_eq!(vm.max_steps, MAX_STEPS);

        let vm = Vm::with_limits_and_depth(7, 11, 13);
        assert_eq!(vm.max_call_depth, 7);
        assert_eq!(vm.max_iterations, 11);
        assert_eq!(vm.max_steps, 13);
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_a_fiber_handle_from_another_vm_is_refused() {
        let _serial = crate::value::cycle_test_lock();
        {
            let source = "set f to fiber.spawn(to () give back 1 end)\n";
            let tokens = crate::lexer::Lexer::tokenize(source).expect("source lexes");
            let program = crate::parser::parse(tokens).expect("source parses");
            let mut first = Vm::new();
            first.run(&program).expect("the program spawns a fiber");
            let handle = first.get_var("f").expect("f is bound to a fiber handle");
            drop(first);

            let mut second = Vm::new();
            let error = second
                .resume_fiber(vec![handle])
                .expect_err("a handle from another VM must be refused");
            assert!(
                error
                    .to_string()
                    .contains("fiber.resume requires a fiber handle"),
                "a foreign VM's handle must not resolve in this VM, got: {error}"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_parallel_spawn_failure_is_clean_in_the_tree_walking_engine() {
        let _serial = crate::value::cycle_test_lock();
        let source = "set first to to () give back 1 end\n\
            set sibling to to ()\n\
                say \"sibling ran\"\n\
                give back 2\n\
            end\n\
            parallel.run([first, sibling])\n";
        let tokens = crate::lexer::Lexer::tokenize(source).expect("source lexes");
        let program = crate::parser::parse(tokens).expect("source parses");
        crate::parallel::inject_child_fault(crate::parallel::ChildFault::FailSpawn);
        let mut vm = Vm::new();
        vm.set_echo(false);
        let error = vm
            .run(&program)
            .expect_err("an injected spawn failure must surface as a clean error");
        let message = error.to_string();
        assert!(
            message.contains("could not start child"),
            "a spawn failure must name the child that could not start, got: {message}"
        );
        assert!(
            message.contains("injected parallel child spawn failure"),
            "a spawn failure must preserve its underlying cause, got: {message}"
        );
        assert!(
            vm.take_output().iter().any(|line| line == "sibling ran"),
            "the scope must still join its surviving sibling before returning"
        );
        assert_eq!(
            vm.channel_program.debug_counts().2,
            0,
            "a failed spawn must release its reserved live-worker slot"
        );
    }

    #[test]
    fn edge_parallel_child_panic_is_clean_in_the_tree_walking_engine() {
        let _serial = crate::value::cycle_test_lock();
        let source = "set first to to () give back 1 end\n\
            set sibling to to ()\n\
                say \"sibling ran\"\n\
                give back 2\n\
            end\n\
            parallel.run([first, sibling])\n";
        let tokens = crate::lexer::Lexer::tokenize(source).expect("source lexes");
        let program = crate::parser::parse(tokens).expect("source parses");
        crate::parallel::inject_child_fault(crate::parallel::ChildFault::PanicAfterGuard);
        let mut vm = Vm::new();
        vm.set_echo(false);
        let error = vm
            .run(&program)
            .expect_err("an injected child panic must surface as a clean error");
        let message = error.to_string();
        assert!(
            message.contains("panicked before finishing"),
            "a child panic must become a Runtime error, got: {message}"
        );
        assert!(
            vm.take_output().iter().any(|line| line == "sibling ran"),
            "the scope must still join its surviving sibling before returning"
        );
        assert_eq!(
            vm.channel_program.debug_counts().2,
            0,
            "a panicking child's guard must release its live-worker slot"
        );
    }

    #[test]
    fn edge_parallel_map_workers_charge_the_enclosing_step_budget_in_flight() {
        let _serial = crate::value::cycle_test_lock();
        {
            let source = "set c to channel.create()\n\
            set work to to (x)\n\
                channel.send(c, x)\n\
                give back x\n\
            end\n";
            let tokens = crate::lexer::Lexer::tokenize(source).expect("source lexes");
            let program = crate::parser::parse(tokens).expect("source parses");
            let mut vm = Vm::new();
            vm.set_echo(false);
            vm.run(&program).expect("definitions run");
            let work = vm.get_var("work").expect("work is defined");
            let used = vm.steps;
            vm.max_steps = used;
            vm.shared_steps = Some(Arc::new(std::sync::atomic::AtomicUsize::new(used)));
            let error = vm
                .run_parallel_collection(
                    "map",
                    vec![
                        Value::list(vec![Value::Number(1.0), Value::Number(2.0)]),
                        work,
                    ],
                )
                .expect_err("workers must observe the enclosing shared step budget");
            assert!(
                error.to_string().contains("Step budget"),
                "unexpected budget error: {error}"
            );
            assert!(
                matches!(error, Error::Limit(..)),
                "step budget exhaustion must be a Limit error"
            );
            assert_eq!(
                vm.channel_program.debug_buffered_bytes(),
                0,
                "no worker may execute its body after the enclosing budget is exhausted"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_parallel_single_granted_worker_prints_multi_chunk_output_in_order() {
        let _serial = crate::value::cycle_test_lock();
        {
            let source = r#"
parallel for each x in [1, 2, 3]
    say to_text(x)
end
"#;
            let tokens = crate::lexer::Lexer::tokenize(source).expect("source lexes");
            let program = crate::parser::parse(tokens).expect("source parses");
            let cap = crate::parallel::MAX_LIVE_PARALLEL_WORKERS;
            let mut vm = Vm::new();
            let reservation = vm
                .channel_program
                .reserve_collection_workers(cap - 1)
                .expect("reserving all but one live worker slot succeeds");
            let outcome = vm.run_quietly(&program);
            let output = vm.take_output();
            drop(reservation);
            assert!(
                outcome.is_ok(),
                "single-worker multi-chunk output must not deadlock or fail: {outcome:?}"
            );
            assert_eq!(
                output,
                vec!["1", "2", "3"],
                "the one granted worker must run chunks in ascending index order"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_parallel_live_worker_cap_is_enforced_through_the_tree_walking_engine() {
        let _serial = crate::value::cycle_test_lock();
        {
            let source = "parallel.run([to () give back 1 end])\n";
            let tokens = crate::lexer::Lexer::tokenize(source).expect("source lexes");
            let program = crate::parser::parse(tokens).expect("source parses");
            let cap = crate::parallel::MAX_LIVE_PARALLEL_WORKERS;
            let mut vm = Vm::new();
            vm.channel_program
                .enter_parallel_scope(cap, false)
                .expect("the program can reserve exactly the live-worker cap");
            let error = vm
                .run(&program)
                .expect_err("a new scope past the live-worker cap must be refused");
            let message = error.to_string();
            assert!(
                message.contains("parallel workers may be live"),
                "the live-worker cap must be a clean Limit error, got: {message}"
            );
            assert!(
                matches!(error, Error::Limit(..)),
                "the live-worker cap must use the Limit failure kind"
            );
            assert_eq!(
                vm.channel_program.debug_counts().2,
                cap,
                "a refused scope must not consume live-worker slots"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_parallel_cancelled_merge_steps_match_sequential_and_parallel_paths() {
        let _serial = crate::value::cycle_test_lock();
        {
            let source = r#"set started to channel.create()
set waiting to channel.create()
set waiter to to ()
  channel.send(started, 1)
  give back channel.receive(waiting)
end
to collection_child()
  set f to fiber.spawn(waiter)
  set out to parallel.map([1, 2, 3, 4], to (x)
    say "item " + to_text(x)
    give back fiber.resume(f)
  end)
  say "after map"
  give back "done"
end
to failing()
  channel.receive(started)
  give back 1 / 0
end
try
  parallel.run([collection_child, failing])
catch error
  say "caught"
end
"#;
            let tokens = crate::lexer::Lexer::tokenize(source).expect("source lexes");
            let program = crate::parser::parse(tokens).expect("source parses");

            let mut parallel = Vm::new();
            let parallel_outcome = parallel.run_quietly(&program);
            let parallel_output = parallel.take_output();

            let mut sequential = Vm::new();
            sequential.collection_work = Some(crate::parallel::CollectionWorkBudget::new(0));
            let sequential_outcome = sequential.run_quietly(&program);
            let sequential_output = sequential.take_output();

            assert_eq!(
                parallel_outcome.is_ok(),
                sequential_outcome.is_ok(),
                "both the parallel and forced-sequential collection paths must finish the same way"
            );
            assert_eq!(
                parallel_output, sequential_output,
                "both merge paths must admit the same output prefix before stopping"
            );
            assert_eq!(
                sequential_output,
                vec!["item 1".to_string(), "caught".to_string()]
            );
            assert_eq!(
                parallel.steps, sequential.steps,
                "both merge paths must charge the same steps through the cancelled item"
            );
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_module_runtime_scope_cache_does_not_retain_dead_raw_scope() {
        let _serial = crate::value::cycle_test_lock();
        {
            let mut vm = Vm::new();
            let mut scope = CapturedScope::new();
            let sibling = FunctionValue::new(
                "sibling".to_string(),
                Vec::new(),
                FunctionBody::Statements(Arc::new(Vec::new())),
                Arc::new(Vec::new()),
            );
            scope.insert("sibling".to_string(), Value::Function(Box::new(sibling)));
            let raw = Arc::new(scope);
            let weak_raw = Arc::downgrade(&raw);

            let expanded = vm.module_runtime_scope(&raw);
            assert_eq!(
                vm.module_runtime_scopes.len(),
                1,
                "expanding a module scope should populate the cache"
            );
            match expanded
                .get("sibling")
                .expect("the expanded scope should hold the module function")
                .kind()
            {
                ValueKind::Function(function) => assert!(
                    function
                        .module_scope()
                        .is_some_and(|scope| Arc::ptr_eq(scope, &raw)),
                    "the expanded sibling should carry the raw module scope"
                ),
                other => panic!("expected a function sibling, got {other:?}"),
            }
            drop(expanded);
            drop(raw);
            assert!(
            weak_raw.upgrade().is_none(),
            "the module runtime scope cache must not keep the raw module scope alive through a cached expanded view"
        );

            let fresh = Arc::new(CapturedScope::new());
            let fresh_expanded = vm.module_runtime_scope(&fresh);
            assert_eq!(
                vm.module_runtime_scopes.len(),
                1,
                "a cache miss must prune dead entries instead of retaining them"
            );
            drop(fresh_expanded);
        }
        crate::value::collect_cycles();
    }

    #[test]
    fn edge_popped_module_runtime_scope_with_live_weak_cache_handle_is_not_recycled() {
        let mut vm = Vm::new();
        let mut scope = CapturedScope::new();
        scope.insert("secret".to_string(), Value::Number(9.0));
        let raw = Arc::new(scope);
        let key = Arc::as_ptr(&raw) as *const () as usize;
        let expanded = vm.module_runtime_scope(&raw);
        vm.locals.push(expanded);
        vm.pop_scope();
        let (_, weak_expanded) = vm
            .module_runtime_scopes
            .get(&key)
            .expect("the expanded module scope should be cached");
        assert!(
            !weak_expanded.is_live(),
            "popping a scope named by a cached weak handle must drop its map, not reuse it for a later turn"
        );
        assert!(
            vm.recycled_locals.is_empty(),
            "a scope with a live weak cache handle must not enter the reuse pool"
        );
    }

    #[test]
    fn edge_recycled_locals_pool_is_bounded() {
        let mut vm = Vm::new();
        let depth = MAX_RECYCLED_SCOPES + 32;
        for _ in 0..depth {
            vm.push_scope();
        }
        for _ in 0..depth {
            vm.pop_scope();
        }
        assert_eq!(
            vm.recycled_locals.len(),
            MAX_RECYCLED_SCOPES,
            "the recycled scope pool must stay capped instead of retaining peak nesting depth"
        );
    }

    #[test]
    fn edge_parallel_cancelled_reduce_stops_ordered_merge() {
        let _serial = crate::value::cycle_test_lock();
        {
            let source = r#"set started to channel.create()
set waiting to channel.create()
set waiter to to ()
  channel.send(started, 1)
  give back channel.receive(waiting)
end
to collection_child()
  set f to fiber.spawn(waiter)
  set out to parallel.reduce([1, 2, 3, 4], to (acc, x)
    say "item " + to_text(x)
    give back fiber.resume(f) + acc
  end, 0)
  say "after reduce"
  give back "done"
end
to failing()
  channel.receive(started)
  give back 1 / 0
end
try
  parallel.run([collection_child, failing])
catch error
  say "caught"
end
"#;
            let tokens = crate::lexer::Lexer::tokenize(source).expect("source lexes");
            let program = crate::parser::parse(tokens).expect("source parses");

            let mut parallel = Vm::new();
            let parallel_outcome = parallel.run_quietly(&program);
            let parallel_output = parallel.take_output();

            let mut sequential = Vm::new();
            sequential.collection_work = Some(crate::parallel::CollectionWorkBudget::new(0));
            let sequential_outcome = sequential.run_quietly(&program);
            let sequential_output = sequential.take_output();

            assert_eq!(
                parallel_outcome.is_ok(),
                sequential_outcome.is_ok(),
                "both reduce paths must finish the same way"
            );
            assert_eq!(
                parallel_output, sequential_output,
                "both reduce merge paths must admit the same output prefix before stopping"
            );
            assert_eq!(
                sequential_output,
                vec!["item 1".to_string(), "caught".to_string()]
            );
            assert_eq!(
                parallel.steps, sequential.steps,
                "both reduce merge paths must charge the same steps through the cancelled item"
            );
        }
        crate::value::collect_cycles();
    }
}
