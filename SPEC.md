# Redblue Specification

**Version**: 1.0-draft  
**Status**: Design Phase  
**Last Updated**: March 2026

---

## Table of Contents

1. [Introduction](#introduction)
2. [Lexical Structure](#lexical-structure)
3. [Types](#types)
4. [Variables and Values](#variables-and-values)
5. [Expressions](#expressions)
6. [Statements](#statements)
7. [Functions](#functions)
8. [Objects](#objects)
9. [Modules](#modules)
10. [Error Handling](#error-handling)
11. [Asynchronous Programming](#asynchronous-programming)
12. [Standard Library](#standard-library)
13. [Grammar](#grammar)

---

## Introduction

Redblue is a general-purpose programming language designed for readability. Its syntax is based on natural English sentences, making code self-documenting and accessible to beginners while remaining powerful enough for professional software development.

### Design Goals

1. **Readability**: Code should be understandable by reading it aloud
2. **Simplicity**: Minimal keywords, no symbolic clutter
3. **Power**: Full support for modern programming paradigms
4. **Performance**: Comparable to Python for typical workloads

### Hello World

```redblue
say "Hello, World!"
```

---

## Lexical Structure

### Identifiers

Identifiers name variables, functions, and objects.

```
identifier = letter { letter | digit | '_' }
letter = 'a'..'z' | 'A'..'Z' | unicode_letter
```

**Valid identifiers:**
```redblue
set name to "Alice"
set _private to 10
set camelCase to 20
set 名前 to "Japanese"  // Unicode allowed
```

### Keywords

Redblue reserves 49 words, each with a rule in the parser that reads it:

| Category | Keywords |
|----------|----------|
| Variables | set, constant, to, is, nothing, yes, no |
| Control | if, then, else, end, unless |
| Loops | for, each, in, from, times, while, repeat, until |
| Jumps | break, skip, return, give back |
| Errors | might fail, try, catch, finally |
| Output | say, print |
| Modules | module, import, export, public, private, as |
| Logic | and, or, not, mod |
| Tests | test, expect |
| Objects | object, has, can, this, extends |

`give back` and `might fail` are two words each, which is why 49 words make 47
keyword forms. Every other word here is reserved on its own. A word that is not
on this list is an ordinary identifier; see the appendix at the end for the ones
that used to be listed and are not any more. `needs` and `guarantees` are not
reserved either: they are contextual clause keywords of a callable body only,
which is what "Function Contracts" describes.

### Literals

```redblue
// Numbers
set n to 42
set f to 3.14
set neg to -10

// Text (Strings)
set s to "Hello, World!"
set multi to "Line 1
Line 2"

// Boolean
set flag to yes
set flag to no

// Nothing
set empty to nothing

// Lists
set arr to [1, 2, 3]
set words to ["hello", "world"]

// Records
set person to { name: "Alice", age: 30 }
```

#### Escapes in a text literal

A text literal carries five one-character escapes and one that names a code
point:

| Written | Reads as |
|---|---|
| `\n` | line feed |
| `\t` | tab |
| `\r` | carriage return |
| `\"` | `"` |
| `\\` | `\` |
| `\uXXXX` | the character the four hex digits name |

```redblue
say "caf\u00e9"      // café — U+00E9, one character
say "A\u0042C"       // ABC
```

`\uXXXX` is *exactly* four hex digits, in either case. It is not padded, not
read past the fourth digit, and not braced: `\u1f600` is `\u1f60` followed by a
literal `0`, because four digits cannot name a code point above U+FFFF. A file
that can hold the character itself should write the character — the escape is
for the code points a file cannot otherwise carry.

Everything the grammar does not spell out is a `LexerError` naming the line and
column of the backslash, never a different string:

```redblue
say "\q"            // LexerError: Unknown escape '\q' in text
say "\uZZZZ"        // LexerError: Unicode escape needs four hex digits
say "\u00"          // LexerError: Unicode escape needs four hex digits
say "\ud83d"        // LexerError: \uD83D is half a surrogate pair; no character
say "abc\           // LexerError: Unterminated string
```

A half of a surrogate pair is refused because it names no character of its own:
a lone surrogate has no UTF-8 encoding, so the only thing a decoder could put
there is a character nobody wrote.

### Comments

```redblue
// Single line comment

// This is a multi-line
// comment spanning
// multiple lines
```

### Whitespace

Whitespace is ignored except as a statement separator. Use newlines or `end` to close blocks.

---

## Types

### Primitive Types

| Type | Description | Example |
|------|-------------|---------|
| `number` | Integers and decimals | `42`, `3.14`, `-10` |
| `text` | Unicode strings | `"Hello"` |
| `yes/no` | Boolean values | `yes`, `no` |
| `nothing` | Null/void | `nothing` |

These four name the kinds a *value* can have, which is what the table above
documents. None of them is reserved: `set number to 1` is an ordinary program
that binds an ordinary name. They are also the words a gradual type
annotation names, written after a colon — `set x : number to 1` — which the
analyzer checks; see "Explicit Types" and `docs/GRAMMAR.md` §2.

### Complex Types

Not implemented for the type declarations this section shows (`list of`,
`record of`, `function` and the type names after them are ordinary identifiers,
not reserved words, so each line below is a program the front end refuses).
What *is* implemented is a gradual annotation after a colon: a binding, a
constant, a parameter, a field or a return may be annotated with `number`,
`text`, `yes/no`, `nothing`, `anything`, a union `A or B`, `list of <type>`, or
a generic instantiation `name of <type>` — `stack of number`, `pair of text and
number`; the analyzer checks the obvious contradictions and stays silent about
the unknown, so an unannotated program behaves exactly as before. A generic
instantiation is checked by name, by the number of arguments, and argument by
argument all the way down, so `stack of text` is not a `stack of number` and
`pair of number` is not a `pair of number and text`. A generic instantiation is
nominal: no concrete runtime value inhabits it, so `set s : stack of number to
[1, 2]` and `set s : stack of number to 1` are analyzer errors, while an
unannotated expression (the gradual unknown) stays accepted. `and` joins the
arguments of the outermost instantiation, so `pair of stack of number and text`
is a pair of a stack of number and the text; a nested instantiation that needs
arguments of its own is grouped in parentheses, as in `pair of (stack of number
and text) and text`. See "Explicit Types" and "Type Annotations" below, and
`docs/GRAMMAR.md` §2, where the declaration forms still marked Not Implemented
are the ones refused here.

Each declaration below stays refused:

- `set numbers to list of number` — `AnalyzerError: Unknown variable 'list'`,
  then the same for `of` and `number`, because the parser reads three
  identifiers in a row;
- `set Point to record { x: number, y: number }` — `AnalyzerError: Unknown
  variable 'record'`. The record literal Redblue does have is spelled `{ x:
  1 }`, with the braces and no leading word; see "Records";
- `set Person to object` — `ParserError: Unexpected token 'object'`.
The examples in the block below are those refusals, not declarations.

```redblue
// List of a type
set numbers to list of number
set names to list of text

// Record type
set Point to record { x: number, y: number }

// Object type
set Person to object
```

### Type Inference

Not implemented. Redblue does not infer types: there is no static type for a
variable to be inferred. The comments below name the kind of value a variable
holds at runtime, not a type the analyzer works out:

```redblue
set x to 10        // x holds a number value
set name to "Hi"   // name holds a text value
```

### Explicit Types

The `as` spelling is still not implemented: `set x to 10 as number` is a
`ParserError: Unexpected token 'as'`, because `as` is reserved for `import ...
as ...` and the expression reader has no rule for it here. The colon spelling
is implemented: `set x : number to 1` declares `x` as a number, and
`set x : number to "text"` is an `AnalyzerError` pointing at the colon.

```redblue
set x to 10 as number
set name to "Hi" as text
```

---

## Variables and Values

### Declaration

```redblue
set name to value
set x to 1
set greeting to "Hello"
```

### Assignment

```redblue
set name to new_value
```

### Constants

```redblue
constant PI to 3.14159
constant MAX_SIZE to 1000
```

---

## Expressions

### Arithmetic

```redblue
set sum to 1 + 2
set diff to 5 - 3
set product to 4 * 3
set quotient to 10 / 2
set remainder to 10 mod 3
```

#### Numeric semantics

A `number` is a 64-bit float. Every operation on numbers is **total**: it either
returns a number or fails with a runtime error. There is no third outcome in
which an operation returns something that is not a number.

| Expression | Outcome |
|---|---|
| `1 / 0`, `0 / 0`, `-1 / 0` | runtime error: `Division by zero` |
| `5 % 0`, `5 % 0.0`, `5 % -0.0` | runtime error: `Modulo by zero` |
| `-0.0` | the number `0`: negative zero is not a distinct value |
| `1e308 * 1e308` | runtime error: `infinity is not a finite number` |
| `1e400` (a literal too large to hold) | runtime error: `infinity is not a finite number` |
| `1e-400` (a literal too small to hold) | the number `0`: see "Underflow", below |
| `1.2.3`, `2..3`, `3e` (not a number) | lex error: `Invalid number '…'` |
| `-5 % 3` | `-2`: a remainder takes the sign of the dividend |
| `5-2` | `3`: a sign belongs to a literal only after its exponent |

Three consequences are worth stating plainly:

1. **A number is always finite.** `NaN`, `infinity` and `-infinity` cannot
   enter a `number`, from arithmetic, from a literal, from `json.parse`, or from
   a library function. There is no way to obtain one, so there is no value whose
   comparisons are all false.
2. **Whole numbers are exact only to 2^53.** `9007199254740993` reads as
   `9007199254740992`. A whole number wider than 2^53 is printed in full rather
   than through a 64-bit integer, so it never reports a number the program does
   not hold.
3. **Non-finite numbers still print.** A number that is not finite can only be
   built by a host program embedding Redblue, and it prints as `not a number`,
   `infinity` or `negative infinity`. `json.stringify` of one is `null`, which is
   what a JSON writer emits for it.

#### Literals

A number literal is digits, at most one `.`, then at most one exponent: an `e`,
an optional sign, and digits. Anything else is a mistake in the source and is
reported as a lex error naming the literal — never read as `0`.

```
5-2        // 5 minus 2, because the sign is not after an exponent
5 + 2      // the same, written with spaces
1e-3       // 0.001: here the sign is after the exponent, so it is part of it
2e-3       // 0.002
1.5e+2     // 150
.5         // 0.5
5.         // 5
1.2.3      // lex error: Invalid number '1.2.3'
```

#### Underflow

A literal too small to hold is **not** an error, because there is nothing
outside the reals below it to report: `1e-400` is the number `0`. Overflow is
different — the answer lies outside the reals and the operation fails rather
than naming a number the program does not hold. A `0` produced by underflow is
an ordinary `0` in every other respect, so it is an ordinary zero divisor:
`1 / 1e-400` is `Division by zero`.

### Comparison

```redblue
// Text comparison
if name is "Alice" then
if x is greater than 10 then
if x is less than or equal to 100 then

// Alternative operators
if x > 10 then     // is greater than
if x >= 10 then    // is greater than or equal to
if x < 10 then     // is less than
if x <= 10 then    // is less than or equal to
if x == 10 then    // is equal to
if x != 10 then    // is not
```

### Logical

```redblue
if x is greater than 0 and x is less than 100 then
if status is "active" or status is "pending" then
if not is_empty then
```

### String Interpolation

```redblue
set greeting to "Hello, {name}!"
set message to "Value: {x + y}"
```

### Property Access

```redblue
set first to person.name
set x_coord to point.x
```

### Function Call

```redblue
set len to text.length("hello")
set result to math.sqrt(2)
```

### List Operations

```redblue
// Indexing
set first to items at 0
set last to items at -1

// Bracketed indexing — the same operation
set first to items[0]
set last to items[-1]

// Length
set count to length of items
set same to length(items)

// Contains
if "hello" is in words then
```

`items at N` and `items[N]` are one indexing operation written two ways, and
one set of bounds behind both: an index that names no element is the same
runtime error either way, naming the index as it was written. A negative index
counts from the end, so `items at -1` is the last element — the same answer
`items[-1]` has always given.

The index is the **arithmetic** after `at`: `items at 0` and `items at n + 1`
index by the value of `0` and of `n + 1`. A comparison is not part of the index —
`items at 0 is 10` is `items at 0` compared with `10`, exactly as `items[0] is 10`
is — so `is`, `and` and `or` stay outside it. A second `at` is therefore part of
that index rather than a second step: `items at 1 at 0` asks for `1 at 0` first,
which is not a list, and fails `Cannot index non-list`. To step twice, bind the
step in between (`set row to items at 1` then `row at 0`), or write the bracketed
form `items[1][0]`.

`at` and `length` are ordinary names, not reserved words. `at` is read as an
index only when an operand follows it on the same line, so `set at to 0` and
`say at` are the variable they have always been and `items at at` is an index
whose operand is that variable. `length of` is read only as the two words
together, so `length(items)`, `say length`, and a program that binds its own
`length` are untouched. Neither form takes its operand from the next line:
`items at` at the end of a line is the variable `at`, and `length of` at the end
of a line is a syntax error where it is written.

`length of X` is `length(X)`, which is a builtin and nothing else: a text
answers its length in characters and a list answers its element count, and
anything else is the runtime error `length requires a list or text`.

`is in` tests **list membership**: the right side must be a `list`, and the
answer is `yes` when the left side equals one of its elements by value. There
is no substring form — `x is in "abc"` is a runtime error
`Right side of 'in' must be a list`, not a search — and no `is not in`;
write `if not (x is in haystack)`.

---

## Statements

### If-Then-Else

```redblue
if condition then
    // statements
end

if condition then
    // then branch
else
    // else branch
end

if x > 0 then
    say "positive"
else if x < 0 then
    say "negative"
else
    say "zero"
end
```

`else if` begins on the same line as its `else`: that `if` is the next arm of
the chain, and the whole chain shares one `end`. Written on the following line,
the `if` is an ordinary nested `if` in the `else` body, so it needs its own
`end` before the outer one.

`then` is required after the condition on both the `if` and the `unless`, and
after an `else if` condition as well. It is the word the parser reads to know
where the condition ends and the body begins; leaving it out is a
`ParserError: Expected 'then'`, not an accepted shorthand. The examples keep
`then` on the same line as the condition it closes; the parser also accepts it
on the following line.

### When (Pattern Matching)

`when` tests a value against patterns in order. Each arm starts with `matches`,
an optional `if` guards it, and `otherwise` is the fallback; `when` stays an
ordinary identifier. A pattern is a number, text, `yes`/`no`, `nothing`, a name
to bind, a list `[a, ...rest]` with optional tail binding, or a record pattern.
A value whose type or shape does not fit is a miss, and the arms continue.

```redblue
set value to 2
when value matches 1 then
    say "one"
matches 2 then
    say "two"
otherwise
    say "other"
end
```

### Unless

```redblue
unless is_valid then
    say "Invalid!"
end
```

### For Loop (Iteration)

```redblue
for each item in items
    say item
end
```

### Parallel For Loop (Iteration)

`parallel for each` is the explicit opt-in spelling for a pure collection loop
whose iterations are scheduled over the work-stealing worker pool:

```redblue
set items to ["a", "b"]
parallel for each item in items
    say uppercase(item)
end
```

The word `parallel` is contextual: it starts this loop only when `for` follows
on the same line, and remains an ordinary identifier everywhere else. The loop
draws from a list just like `for each ... in`, rejects the numeric range form,
and refuses in the analyzer any assignment to a variable or object field
declared outside the loop body and any `send` statement in the body (including
one inside a callable declared within the body), so shared state and channels
cannot escape a worker.

The analyzer also enforces a purity barrier over parallel work: the body of a
`parallel for each` loop and the callback argument of `parallel.map`,
`parallel.reduce` and `parallel.for_each` may not call an effectful
standard-library function (directly, through an `import ... as` alias, or
through a transitively effectful named function or callable binding) or an
effectful object method (`Type.method(...)` or `this.method(...)`), because a
collection worker may be speculatively executed and replayed at the ordered
merge. Name resolution follows ordinary scopes, so a loop binder, parameter or
plain local variable that shadows an effectful helper name is not refused.
Reading or aliasing a callable is not a call; invoking it or passing it as a
callback is refused. Forward helpers resolve locally; literal bindings inherit literal purity; aliasing into an unnamed value is the caller's responsibility.

Every iteration runs on an isolated copy of the surrounding VM, and per-item
output, mapped values and the first worker failure are merged in item order
regardless of which worker ran which chunk. Map and reduce pipelines can also be
written as module calls: `parallel.map(items, f)` returns a list in input order,
`parallel.reduce(items, f[, start])` is an ordered reduction over `f(acc, item)`
(an empty list without a start is refused), and `parallel.for_each(items, f)` is
the statement form's functional spelling. Chunk partials and per-item outcomes
are always combined in deterministic item order regardless of which worker ran
which chunk; for parallel chunk folding to be independent of grouping, the
reducer should be associative. Lists up to 64 items are reduced at per-item
granularity and match sequential left folding; longer lists are folded per
chunk (each chunk left-folds its items in item order, and the chunk partials are
left-folded in chunk order). All three use a bounded number of worker threads
and reject non-list inputs, wrong callback arities, and lists longer than the
VM's iteration limit. A single-chunk collection spawns no worker thread and
reserves no worker slot. A multi-chunk collection reserves one dedicated
first-chunk thread plus a scheduler pool of up to 16 workers (capped at 64
chunks); when only one live-worker slot remains free it instead runs all chunk
tasks sequentially in submission order on the calling thread with zero
reservation and zero spawned threads, and when no live-worker slot remains free
it refuses with a `ParallelWorkers` limit error (`Error::Limit(LimitKind::ParallelWorkers, ...)`),
so a nested collection can fail with that limit when the program-wide budget of
256 live parallel workers is held by an enclosing collection. When the remaining
step budget is already exhausted or any live fiber exists, the collection
instead runs sequentially in item order on the calling VM with zero worker
slots reserved rather than scheduling work-stealing workers, because live
fibers share mutable task state that cannot be speculatively replayed.

Collection workers account for steps and output deterministically. The remaining program step budget
is partitioned across deterministic chunks (allowances sum to the remaining budget and depend only
on chunk count, never scheduling); each chunk's items advance through its allowance window carrying
consumed steps forward. A chunk that exhausts its window is discarded and replayed in item order at
the ordered merge, which charges each item's steps against the program-wide `max_steps` total as the
sole admission point (an item past the budget fails with `Step budget of N reached before the
program finished`). A heavy item can therefore still use the remaining program budget even when the
list produced many chunks, without every chunk speculatively running the full budget at once. For
output, every chunk charges through an ordered gate (a root gate seeded with committed bytes, or a
child gate forwarding to the enclosing chunk) so only the next chunk may charge until earlier
chunks finish; the gate enforces the program's `MAX_OUTPUT_BYTES` aggregate limit, refunds
speculative charges from replayed chunks, and the ordered merge appends lines and rechecks the program
total, refusing any line past the cap with `Output past the limit`. A small collection whose merged output is under the cap never fails merely because of how many chunks it was split into.

### For Loop (Range)

```redblue
for each i from 1 to 10
    say i
end

// With step
for each i from 0 to 100 by 5
    say i
end

// A negative step counts down
for each i from 5 to 1 by -1
    say i
end
```

Both ends are inclusive: `from 3 to 3` visits 3 once, and a range whose step can
never reach its end — `from 5 to 1` — visits nothing at all.

The step decides the direction. A positive step counts up while the counter is
at or below `to`; a negative one counts down while it is at or above it. An
omitted step is `1`. A zero step never moves the counter, so the loop is endless
and is stopped by the same iteration limit every other loop obeys.

`from`, `to` and `by` must all be numbers. A bound that is not one is a
`RuntimeError` naming the argument and the type it was given, not a loop that
quietly runs zero times.

### Repeat Loop

```redblue
repeat 10 times
    say "Hello"
end
```

### While Loop

```redblue
while x > 0
    set x to x - 1
end
```

### Repeat Until

```redblue
repeat
    set x to x + 1
until x > 10
```

### Loop Body Bindings and Closures

`for each` over a list and `for each ... from` open a fresh scope for every
turn. The loop variable and any name first bound by `set` inside the body belong
to that turn: a function declared in the turn captures the value that turn gave
it, and the name is not visible after the loop. Assigning a name that already
exists outside the loop updates that outer binding instead.

`while`, `repeat ... times`, and `repeat ... until` do not open a per-turn scope
of their own. A name first bound by `set` inside one of them belongs to the
innermost enclosing `for each` / `for ... from` turn when it is written inside
one, so it lives for the rest of that outer turn and its `while` iterations
share the binding; with no enclosing sequence loop it belongs to the enclosing
scope (a global at top level). In particular, a `while` inside a `for each`
writes its body-local `set` into that enclosing turn scope, while a `for each`
inside a `while` opens its own fresh per-turn scope for each inner turn.

### Break and Skip

```redblue
for each item in items
    if item is nothing then
        skip
    end
    process item
end

for each i from 1 to 100
    if i is 50 then
        break
    end
    say i
end
```

`break` leaves the loop it is written in and `skip` goes on to its next turn,
abandoning the rest of this one. Neither takes an operand: there is nothing for
one to say, because the loop they act on is the one around them and the turn they
go to is the next one. Either ends the block it was written in as well as the
loop, so the statements after one in the same `if` branch, `unless` body, `try`
body, `catch` body, `finally` body or `test` body are part of the turn the signal
stopped and do not run. A `finally` is still owed on the way out — an abrupt exit
from a protected region is not a failure — and the loop's variable is still bound
while it runs, because the turn it stopped has not ended until it has. Each block
is given its turn in that order too: the blocks the signal passes through are
finished one at a time, so a `finally` written inside one of them runs while that
block's scope is live and a `finally` written around all of them runs once they
are gone.

The loop is the one *around* the statement, wherever the statement was written: a
`break` in a `catch`, `finally`, `test`, `object` or `module` body inside a loop
leaves that loop. A module body is in it for the same reason an `object` body is:
the declaration runs where it is written, so a `break` in the module body around a
loop is a `break` in that loop — and the module is then left declaring nothing,
because the statements that would have published it did not run.

```redblue
set saved to nothing
for each name in names
    try
        set record to files.read("records/{name}.rb")
    catch error
        break
    end
    set saved to record
end
```

With no enclosing loop there is nothing to leave, and saying so is the point: a
`break` in no loop is a mistake in the program, and a mistake that runs to
completion reporting success is worse than one that stops with a message naming
the statement.

```redblue
break
```

```
RuntimeError: 'break' is only valid inside a loop
```

Two placements are refused for the same reason, and with the same message:

- **A function body.** A function body is not written inside the loop that calls
  it, so a `break` there is in no loop even when the call was made from one. The
  caller's loop survives the refusal and goes on to its next turn. A `module`
  declared inside a function body inherits this: its body is written inside a
  function body, so it is in no loop either.
- **An `object` body outside any loop.** The statements of an `object` body are run
  once, when the type is declared, so a `break` in one is a `break` in no loop. The
  same body written inside a loop leaves that loop, as above.

The refusal is a runtime error rather than a compile error, so `try ... catch
error` catches it like any other and the program carries on afterwards.

---

## Functions

### Declaration

```redblue
to greet(name)
    say "Hello, {name}!"
end
```

### Return Values

```redblue
to add(a, b)
    give back a + b
end

to max(a, b)
    if a > b then
        give back a
    else
        give back b
    end
end
```

`max(9, 2)` answers `9` and `max(3, 5)` answers `5`: a `give back`
leaves the function from inside the branch it is written in, not only the block.
The same is true of `return`, and of a `give back` inside a loop, `try`, `catch`
or `finally` body.

### Parameters

```redblue
to create_user(name, email, age)
    // parameters
end

// With default values
to greet(name, greeting default "Hello")
    say "{greeting}, {name}!"
end
```

### Type Annotations

A parameter, a return and a field may carry a `: <type>` annotation, checked by
the analyzer: `to add(a : number, b : number) : number` is implemented, and so
is `has total : number` on an object. The `as` spelling is still refused: `to
add(a as number, b as number) as number` is a parser error at the first `as`,
because `as` is reserved for `import ... as ...` and the parameter reader has
no rule for it. A parameter with no annotation, and a program with no
annotations anywhere, behaves exactly as it always did.

A method's parameter annotation is checked at a call whose receiver names the
object declaration itself (`Box.add(..)`) or `this` inside the object's own
body. Any other receiver is the gradual unknown: the analyzer does not track
the object a variable holds, so `set c to Box.create()` followed by
`c.add("text")` is not checked against `Box`'s declaration. A method's return
annotation is checked inside the method body, so it applies to every receiver.

```redblue
to add(a as number, b as number) as number
    give back a + b
end
```

### Function Contracts

A callable may declare what must hold on entry — a `needs` clause — and what
must hold on exit — a `guarantees` clause. Both are checked at run time and a
violation raises a catchable `ContractError`:

```redblue
to withdraw(balance, amount)
    needs amount > 0
    needs amount <= balance
    set remaining to balance - amount
    give back remaining
    guarantees remaining >= 0
    guarantees result is less than balance
end
```

`needs` clauses are written at the head of the body, immediately after the
parameter list, and before the first body statement. `guarantees` clauses are
written at the tail, immediately before `end`. Each clause holds one expression,
and a declaration may write as many of each as it likes; they are checked in the
order they are written, and the first that is false stops the call. Only named `to`/`fn` function and method declarations carry clauses; function literals do not accept them yet.

A `needs` clause is checked in the callee's frame before the body runs — after
the arguments are bound to the parameters, so it may name them, and before any
body statement, so a violated precondition leaves the body untouched. A
`guarantees` clause is checked in that same frame once the body has finished, on
every exit path: `give back`, `return`, and falling off the end. Because the
frame is still live, a postcondition may name the parameters, a local the body
introduced, `this` inside a method, and `result`, which holds the value the call
answers with.

A violated clause fails with

```
ContractError: precondition of 'withdraw' failed: amount > 0
ContractError: postcondition of 'withdraw' failed: remaining >= 0
```

which `try ... catch error` catches like any other runtime failure. A condition
that itself fails — dividing by zero, calling a missing function — surfaces as
that failure rather than as a `ContractError`.

`needs` and `guarantees` are **contextual** keywords, not reserved words: they
are read as clause keywords only at the head and the tail of a callable body,
when the next token can start an expression and the word is not a name followed
by `(`, `.`, `[`, `at` or `-`. A word followed by one of those is an expression
statement: `guarantees(1)` is a call, `guarantees at 0` is a worded index, and
`guarantees - 1` is a subtraction. In other words, a condition may not begin
with `(`, `[`, `-`, or the word `at`, so write `guarantees not (x)` or
`needs 0 - x < 5`. Everywhere else they are ordinary identifiers, so
`set needs to 1` and `to guarantees(x) … end` keep their meanings.

A contract belongs to the declaration, not to the call: an `lru_cache`
decorated callable checks its `needs` and `guarantees` clauses on every call,
cached or not, because a clause may read state outside the frame. A cache hit
still answers from memory without rerunning the body, but it restores the frame
locals recorded with the answer and checks the postcondition against them.

Contracts are enforced by the interpreter (`rb run`). The bytecode compiler
refuses a declaration that carries one rather than dropping the clause.

### First-Class Functions

```redblue
set double to to (x) give back x * 2

set numbers to [1, 2, 3]
set doubled to numbers.map(double)
```

A function literal is an expression, so a function is a value: it can be held in
a name, passed as an argument, stored in a list or a record, and read back out
again. The block form — the literal written across several lines and closed with
its own `end` — means exactly the same thing:

```redblue
set double to to (x)
    give back x * 2
end
```

Both forms above capture the bindings live where they were written, by value and
not by reference: a literal defined inside a function sees that function's
locals, never the caller's.

### Closures

```redblue
to make_counter(start)
    set count to start
    give back to
        give back count
        add 1 to count
    end
end
```

---

## Objects

### Declaration

```redblue
object Person
    has name
    has age
    has email default nothing
    
    to introduce()
        say "I'm {this.name}"
    end
    
    to can email(message)
        // email implementation
    end
end
```

### Instantiation

Not implemented. There is no `new`: the word is an ordinary identifier, and
`new Person` reads as two identifiers in a row and is a parser error. A
declaration is its own prototype, so a program writes to the declaration where
it would otherwise construct one — see "Lookup order and shadowing".

```redblue
set Person.name to "Alice"
set Person.age to 30
```

### Constructor

A `to create` method is a constructor written on the declaration itself, and is
called as one. `this` is the prototype, so `give back this` hands back the
declaration rather than a fresh copy — see "Lookup order and shadowing".

```redblue
object Person
    has name
    has age
    
    to create(person_name, person_age)
        set this.name to person_name
        set this.age to person_age
        give back this
    end
end

set person to Person.create("Alice", 30)
```

### Inheritance

```redblue
object Employee extends Person
    has salary
    has department
    
    to get_bonus()
        give back this.salary * 0.1
    end
end
```

### Lookup order and shadowing

A declaration is both the type and its prototype: `object Person ... end` binds
the name `Person` to a record of the fields the declaration resolves to, so
`type_of(Person)` is `"record"` and `Person` is the value a method sees as
`this`.

Lookup order, for both fields and methods, is **nearest declaration first**: the
child's own `has` fields and `to can` methods, then the parent's, then the
grandparent's, and so on. The first declaration of a name in that order wins
and the further ones are not copied in, so a child field or method **shadows**
its parent's rather than merging with it. `Employee.role()` is the child's
`role`, and `Person.role()` is still the parent's. A field and a method of one
name are separate: `Employee.name` is the field, `Employee.name()` is the
method.

Four rules follow from that order:

| Rule | Why |
|---|---|
| The parent must be declared before the child | The chain is walked once, at declaration. An undeclared parent is an error, not an empty base. |
| The chain is acyclic by construction | `object A extends A` is a one-object cycle and is reported as one; a two-object cycle cannot be written, because `A` is already declared when `B` is and re-declaring a name is refused. |
| `has` twice keeps the later default | One field, one default, in the position of the first mention. |
| A write is a write to that prototype | `set Person.name to "Ada"` changes the record `Person` names. A child declared afterwards still starts from the *declared* defaults, not from those writes. |

A method writes to the object it was called on through `this`
(`set this.name to name`) and hands the result back with `give back this`, which
is the constructor SPEC.md § Constructor is written as. The write does not
escape to the declaration by itself: a record is a value, so a method that
mutates `this` and returns nothing leaves the prototype as it was.

A call is a method call when the receiver names a declared object, and a module
function (`receiver_function`, as `files.read` is) when it does not. `this` is
bound by a method call and by nothing else, so reaching for it in free code is
an error rather than an empty record. A method on a receiver that names no
object is not guessed at: a missing method and a non-object receiver are each
their own error.

### Properties

```redblue
object Circle
    has radius
    has color default "white"
    
    to area()
        give back PI * this.radius * this.radius
    end
end
```

---

## Modules

### Declaration

```redblue
module MathUtils
    constant PI to 3.14159
    
    to circle_area(radius)
        give back PI * radius * radius
    end
    
    export all
end
```

### Import

```redblue
import MathUtils

set area to MathUtils.circle_area(5)
```

### Import with Alias

```redblue
import MathUtils as M

set area to M.circle_area(5)
```

### Name resolution inside a module

A bare name in a module body means what the module declared, even when the
standard library publishes a function of the same spelling.

```redblue
module mm
    to matrix_multiply(left, right)
        give back "the module's own function"
    end

    to multiply(left, right)
        give back matrix_multiply(left, right)
    end

    export all
end
```

`matrix_multiply` is also a builtin - the member behind `matrix.multiply`. Inside
`mm`, the declaration is what the name holds, so `mm.multiply` answers
`"the module's own function"`. A module is therefore free to name its functions
after standard-library functions, which is what a package porting a library with
its own vocabulary does; the builtins answer only names the module left
undeclared.

### Constants

`constant NAME to <expr>` binds a name to a value that no later assignment may
replace. It exists so a module can give its functions one shared value —
`PI`, a conversion rate, a prefix — that is written once.

```redblue
constant TAU to 6.28318

to radians_to_degrees(radians)
    give back radians * 180 / TAU
end
```

The rules:

- The value is the expression's value **where the declaration runs**, and every
  statement after it reads the name through ordinary lookup.
- A function body declared above the declaration reads the name, because a body
  runs when it is called. The call is what has to come after: a body called
  before the declaration runs before the name is bound, and the read is then the
  unknown variable any other name read too early gives.
- A name may hold one constant only. Declaring it twice is an error
  (`Constant 'TAU' is already declared`) and leaves the first value in place.
- No `set` rebinds a constant: `set TAU to 7` fails with
  `Cannot assign to constant 'TAU'`, including from inside a function body and
  including a module's own `set` bound by an `import`.
- Reading the name before its declaration is an error, the same unknown-variable
  error any other name read too early gives.
- A local of the same name — a parameter, a loop variable — shadows the constant
  inside its own scope and leaves it unchanged afterwards.

An `import` binds a module's `set` and `constant` names into the importing
program, where they read as ordinary names from the `import` onwards, and
importing the same module again is a no-op rather than a second binding of the
same names.

`rb compile` writes the declaration into the `.rbc` as its own instruction
(`DECLARE_CONST`, format version 3), not as the store a `set` compiles to, so a
compiled file says the name is read-only. See `docs/BYTECODE.md`.

---

## Error Handling

### Try-Catch

```redblue
try
    set data to files.read("config.rb")
    process data
catch error
    say "Error: {error}"
end
```

A `catch` may name what it caught, and that name is bound for the body of the
`catch` alone — not before the `try` and not after its `end`:

```redblue
try
    set data to files.read("config.rb")
catch error problem
    say "Error: {problem}"
end
```

The two spellings are one word apart and both are the same handler: `catch error`
binds a name spelled `error`, and `catch error problem` binds a name spelled
`problem`. `error` is a word to the lexer, not a keyword, so which of the two a
line is writing is decided by whether a second name follows it **on the same
line**. A `catch error` whose body starts on the next line is the first spelling,
whatever the body's first word is.

An untyped handler binds the name to the text `error` — the word that says a
failure was handled, and the whole of what such a handler can say about what it
caught. A handler that names a kind binds the failure itself instead, which is
what the next section is about.

### Handling Failures by Kind

A `try` has **one** `catch`. There is no second `catch` and no chain of handlers
to try in turn, but a handler can ask what kind of failure it caught and match on
it: `catch error of <Type>` runs its body only for the kinds `<Type>` names.

```redblue
try
    set record to files.read("records/cleo.rb")
catch error of Io problem
    say "could not read the record: {problem.message}"
    give back
end
```

A failure of any other kind is not handled here. A handler that does not match
does not run at all — the `finally` beside it is still owed — and the failure
belongs to whatever is written around this `try`: a `catch` there takes it, and a
program with nothing around it stops with it as its own.

The list of names is closed, and it is short:

| Name | The failures it matches |
|---|---|
| `Error` | every kind below — what an untyped `catch` matches, spelled as a match |
| `Runtime` | the program's own expression went wrong: a type mismatch, an index past the end of a list, a division by zero, a name that is not bound |
| `Io` | the host's filesystem and environment: a file that is not there, a path that cannot be read, a module that cannot be loaded |
| `Limit` | one of the host's resource limits: the step budget, the call-depth limit, or a loop's iteration cap |

Any other name is refused by the parser, which quotes the name that was written
and the four that exist — `catch error of FileError` does not compile into a
handler that matches no failure at all. So is `of` with nothing after it: the
kind is on the same line as the `of`, and `catch error of` alone is refused
rather than read as a handler binding the name `of`. The host's other kinds,
`Lexer`, `Parser` and `Analyzer`, are not in the list: they are raised before the
program runs, so there is no `try` inside a program that could catch one.

### The Caught Failure

A handler that names a kind binds the failure, and the failure is a record of
four fields:

| Field | What it holds |
|---|---|
| `kind` | the kind that was caught — `Runtime`, `Io` or `Limit` — even by a handler that matched `Error` |
| `message` | the failure's own message, which an untyped handler's `error` cannot give you |
| `line` | the line it happened on, or `0` for a failure with no position |
| `column` | the column it happened at, or `0` for a failure with no position |

```redblue
try
    set sum to 1 + "a"
catch error of Runtime problem
    say "{problem.kind} on line {problem.line}"
    say problem.message
end
```

```
Runtime on line 2
Cannot add non-numbers
```

The failure is a value like any other: it goes into a list, into a record, and
back out of a function. `0` is a line no source file has, which is how a failure
with no position says so without a second spelling. `line` and `column` are the
position of the failing statement on both engines: a `.rbc` instruction carries
the same source line and column as the tree-walking interpreter reports.

The CLI contract follows the same rule. Lexer, parser, analyzer and runtime
diagnostics carry the exact source line and column on every path. The default
`rb run` engine (the tiered bytecode VM, like `rb vm`) and the
`rb run --interpreter` tree-walking fallback therefore report the same position
for a failure both engines reach.

The name a typed handler binds is an ordinary name, and it is optional:
`catch error of Runtime problem` binds `problem`, and `catch error of Runtime`
binds `error` — the same word the untyped handler binds it as, written where the
untyped handler writes it. What a typed handler binds is not the word, though: an
untyped handler's `error` is the text `error`, and a typed one's is the record
below.

The kind a failure was matched on is not the name it is *reported* under when
nothing caught it: an uncaught `Io` failure prints `IoError`, and an uncaught
`Limit` prints `RuntimeError`, because a limit is a runtime failure.

### Handling Failures by Hand

Matching a kind is not the only way to handle a failure. Sometimes the failing
operation is the thing that answers — `might fail` turns a failure into a value
the program can test — and a handler that matched `Error` would swallow the
distinction the program was asking about:

```redblue
try
    set record to files.read("records/cleo.rb")
catch error problem
    say "could not read the record: {problem}"
    give back
end
```

```redblue
set result to might fail network.get("https://example.com")
if result is nothing then
    say "the network call failed"
end
```

### Finally

```redblue
try
    set file to might fail files.read("data.rb")
    process file
finally
    say "closing data.rb"
end
```

The `finally` needs no `catch` beside it, and it is owed however its region is
left. In the block above, `might fail` catches the failure and leaves `nothing`
in `file`; if the read had succeeded, the region would continue, and the
`finally` is owed in both cases — after a caught failure and after an uncaught
one, which the next example shows. Its cleanup reports what it was doing, so the
side effect is visible even when the region's own work does not finish:

```redblue
try
    set size to 1 + "a"
finally
    print "closing what was opened\n"
end
```

```
closing what was opened
Error: RuntimeError: Cannot add non-numbers
```

A `try` with no `catch` is not a handler and never was one: the failure belongs
to whatever is written around it, so a `catch` there takes it, and a program with
nothing around it stops with it as its own.

Two things in a `finally` are not that failure being reported. A `finally` that
*fails* replaces it, so the failure that reaches the `try` around this one is the
cleanup's own. And a `finally` that leaves its region abruptly — a `break`, a
`skip`, a `give back` or a `return` — drops it: the region was left by the jump
rather than by the failure, so there is nothing for a `catch` written around this
`try` to handle, and the statements after the `finally` do not run.

```redblue
set log to ""
for each name in ["ada", "bob", "cleo"]
    try
        try
            set size to 1 + name
        finally
            if name is "bob" then skip end
            set log to log + "read " + name + "\n"
        end
    catch error
        set log to log + "missing " + name + "\n"
    end
end
say log
```

```
read ada
missing ada
read cleo
missing cleo
```

`bob` contributes neither line. The cleanup was told to abandon that turn, and
the turn was abandoned: the `catch` around the `try` did not run for it. Before
this rule, the tree-walking VM ran that `catch` anyway and the bytecode VM did
not — the same program, two answers, both exiting 0.

### `might fail`

`might fail <call>` discards a failure of that call and produces `nothing`, so
the program carries on where it would otherwise have stopped:

```redblue
set config to might fail files.read("config.rb")
if config is nothing then
    say "using defaults"
end
```

It is two words. Neither half is the guard alone — `might read("x")` and
`fail read("x")` are errors — and the guarded operand is a call. A number or a
list literal cannot fail, so accepting one would read as though discarding a
failure were something it could do; `might fail 1 + 1` is an error naming the
operand that is not a call.

It is an expression, so it works anywhere a value is taken: as an argument, a
list element, a record value, or a parenthesized operand.

```redblue
set report to {body: might fail files.read("config.rb")}
might fail files.write("output.txt", report body)
```

#### What a guard does not discard

Three things are not a failure of the guarded call, and a `might fail` passes them
on rather than turning them into `nothing`:

- **A loop control.** A `break` or a `skip` inside the guarded call is not a
  failure at all, so a guarded call that leaves the loop still leaves the loop.
- **A failed `expect`.** An `expect` that fails is a test result, and the test
  harness reads it as one. A guard that discarded it would report a red test
  green.
- **A resource limit.** The step budget, the call-depth limit, and a loop's
  iteration cap are the host refusing to keep going, not the call going wrong. A
  program stopped at the call-depth limit has not carried on — it has been
  stopped — so reporting `nothing` for it would turn a runaway recursion into a
  successful value and leave the program running against a bound it has already
  reached:

```redblue
to endless(n)
    give back endless(n + 1)
end

set stopped to might fail endless(1)
```

```
RuntimeError: Maximum call depth of 1000 reached while calling 'endless'
```

The limit stops it either way; `might fail` is not an escape hatch from it. A
failure of the call itself is still discarded:

```redblue
set stopped to might fail files.read("config.rb")   // -> nothing
```

### Raising Errors

There is no `raise`, and no `give back error "..."`. Redblue has no statement
that fails on the writer's account: `give back` hands a value back to the caller,
and a value is not a failure. What `error` would be here is a name like any other
— `give back error "Cannot divide by zero"` reads `error` as a variable, and a
function that has never been given one fails the analyzer naming it.

A function signals a failure by performing an operation that fails, which is the
only thing that can fail:

```redblue
to divide(a, b)
    if b is equal to 0 then
        give back 1 / 0          // the RuntimeError this function owes its caller
    end
    give back a / b
end

set result to might fail divide(1, 0)   // -> nothing
```

---

## Asynchronous Programming

An `async to` declaration defines a function whose call starts a task and
returns a handle. `spawn` starts another call directly, `await` waits for a
task and answers its result, and `new channel` with `send ... to` and
`receive from` passes values between tasks. `async`, `spawn` and `await`
remain ordinary identifiers outside these same-line statement and expression
shapes. An `async to` declaration may also carry an `lru_cache(n)` decorator
(`lru_cache(10) async to f(x)`), and contracts (`needs`/`guarantees`) on
`async to` declarations are not yet supported — the analyzer and both engines
refuse them with the same diagnostic. Not implemented: the legacy `wait` and
`parallel ... until done` forms.

```redblue
async to double(x)
    give back x * 2
end
set task to spawn double(21)
say await task   // -> 42
```

---

## Standard Library

### console

```redblue
say "Hello"                      // print with a newline
print "Hello"                    // print without one
console.log("Hello")             // `say` under its module spelling
console.error("Could not read")  // diagnostics go to stderr
console.clear()                  // clear the screen
set name to input("Your name? ")  // read one line from the terminal
```

`say` and `print` are keywords rather than module functions, so there is no
`console.say` and no `console.print`: a module has the functions that are spelled
`<module>_<member>` in the registry, and those two are not. `console.log` is the
module spelling of `say` and answers `nothing`, so `say console.log("x")` prints
`x` and then `nothing`. `console.error` writes to stderr rather than stdout, so a
program that collects its output can keep its diagnostics separate from it.
`console.clear` writes the terminal's clear sequence to stdout and answers
`nothing`; on a stream that is not a terminal the sequence is still written.

`input` is the whole of the language's input: it writes its first argument as a
prompt, reads one line from the terminal, and answers that line as text with the
line terminator removed — `"abc"` from `abc\n` and from `abc` alike, since a pipe
whose last line has no newline is still a line. At the end of the input it
answers the empty text rather than refusing, so a program that runs out of input
sees an empty answer instead of an error. The prompt is optional:
`input()` reads a line and asks nothing. It is a registered builtin rather than a
module function, so there is no `console.input` — the same rule as for `say` and
`print` — and it takes parentheses like any other call.

There is no `ask`. It was a reserved word with no rule in the parser to read it,
which is how this section came to name it, and it is an ordinary identifier
again — `set ask to 1` is a program. Both spellings are refused: `ask("n")` is
`Unknown function 'ask'`, and `ask "n"` — which is not a call at all, because a
function is only called with parentheses — is `Unknown variable 'ask'`.

### logging

```redblue
logging.set_level("info")          // debug, info, warn, error or off
set threshold to logging.level()   // "info"
logging.set_timestamps(no)         // deterministic records, with no timestamp
logging.set_destination("stdout")  // "stderr", "stdout" or a file path
logging.debug("looking up a row")  // below the threshold: not written
logging.info("read 12 rows")
logging.warn("the cache is cold")
logging.error("the file does not exist")
logging.reset()                    // threshold off, destination stderr, timestamps on
```

A record is written only when its level is at or above the threshold. The levels
are ordered `debug`, `info`, `warn`, `error`, and the threshold is one of those
four or `off`. The **default is `off`**, so a call added to a library writes
nothing and cannot change what the program using it prints; a program has to ask
for diagnostics before it gets any. The threshold is set with
`logging.set_level` and read back with `logging.level`. `logging.reset` restores
the defaults.

The destination is `stderr` by default, which keeps diagnostics off the
program's output stream, and `logging.set_destination` takes either the exact
text `stderr`, the exact text `stdout`, or any other text as a file path. A file
destination is appended to, one record per write, through the same filesystem as
`files.write`, so a record written by one engine is readable by the other. A
destination that cannot be written — a missing directory, a directory instead of
a file — is a catchable `IoError` naming `logging`, not a process abort. On Unix
the same holds for a genuinely closed or broken `stdout`/`stderr` descriptor; the
suite pins that with a read-only descriptor and a pipe whose reader is gone. Other
targets write through the standard handle, which reports a closed or broken stream
as the same `IoError`; the suite cannot close a child's descriptor portably, so
that path is exercised on Unix only.

A record has the shape `[timestamp] [LEVEL] message`, or `[LEVEL] message` when
timestamps are off. Timestamps are **on by default**, because a log a reader
cannot place in time is less useful; they make a record nondeterministic, so
`logging.set_timestamps(no)` is the deterministic mode and is what a golden
output or a corpus comparison should use. The timestamp is UTC, to the
millisecond, in the form `2026-11-03T12:34:56.789Z`. A host with no clock — the
WebAssembly playground before `rb_set_clock` — writes the record without the
timestamp field rather than failing the run or aborting; the same situation
makes `time.now()` a catchable error, because a logging call still has a record
to write. The message is written exactly as given, including an empty message
and the newlines of a multi-line one; the record itself ends with one newline.

`logging.debug`, `logging.info`, `logging.warn` and `logging.error` each take one
message. The four are functions of the module, so their bare spellings are not a
second surface. The tree-walking VM and the bytecode VM share one implementation
of the threshold, destination and formatting, so the same program writes the
same records under both.

### text

```redblue
set upper to text.uppercase("hello")  // "HELLO"
set lower to text.lowercase("HELLO")  // "hello"
set trimmed to text.trim("  hi  ")    // "hi"
set parts to text.split("a,b,c", by ",")  // ["a", "b", "c"]
set joined to text.join(["a", "b", "c"], by ",")  // "a,b,c"
set holds to text.contains("abc", "b")  // yes
set starts to text.starts_with("abc", "ab")  // yes
set ends to text.ends_with("abc", "bc")  // yes
set swapped to text.replace("a-b", "-", "+")  // "a+b"
set size to text.length("héllo")  // 5
set wrapped to text.wrap("the quick brown fox", 9)  // ["the quick", "brown fox"]
set changes to text.diff("a\nb\n", "a\nB\n")  // a standard unified diff
set body to text.dedent("    one\n    two\n")  // "one\ntwo\n"
set greeting to text.template("Hello <<name>>!", {name: "Ada"})  // "Hello Ada!"
set padded to text.pad("x", 3, "-")  // "x--"
set aligned to text.align("x", 5, "right")  // "    x"
set part to text.slice("a1b22c", 1, 2)  // "1b"
set first_at to text.index_of("a1b22c", "b")  // 2
set last_at to text.last_index_of("a1b22c", "b")  // 2
set occurrences to text.count("banana", "a")  // 3
set clusters to text.graphemes("e\u0301")  // ["e\u0301"]
set cluster_count to text.grapheme_count("e\u0301")  // 1
```

`length` counts **characters**, where a character is one Unicode scalar value:
`length("héllo")` is 5 and `length("世界")` is 2. It is not a glyph count —
`é`, an `e` and a combining acute accent, is one glyph, two characters and a
length of 2. The **byte** count is still available and is spelled as a list by
`length(bytes.from_text("héllo"))`, which is 6, so a program that wants the
byte values rather than the count asks § bytes below for them.
`tests/test_text.rb` pins both numbers in six tests and
`corpus/unicode-0001..0008` record the character counts, including the case the
rule exists for.

`length` answers a text and a list, and it is the same function under each of the
three spellings: `length(xs)`, `text.length(xs)` and `list.length(xs)`. A record is
not a length — `length({a: 1})` is `RuntimeError: length requires a list or text`,
in all three spellings, and `tests/test_text.rb` pins the refusal as a caught
error. Both dotted spellings are module members, so both are written
above and in README.md — a name that answers without a document saying so is
surface nobody agreed to.

`wrap` answers a list of lines no longer than the width. A word is moved to the
next line whole; only a word that is itself longer than the width is broken, into
width-sized pieces, so every line the function answers is within the width.
Existing newlines start a new line, CRLF is read as a line ending, and an empty
text wraps to an empty list. Horizontal whitespace separates words and is
normalised: a run of spaces, a tab or any other Unicode whitespace becomes the
single space between two words rather than being preserved. The width is a whole
number of characters, at least 1 and at most 1,000,000; anything else is a
catchable `RuntimeError` naming `wrap`.

`diff` answers a **standard unified diff** between its two texts, with
`--- original` and `+++ changed` headers and three lines of context around each
change. Identical texts answer the empty text. A text whose last line has no
newline is written with the standard `\ No newline at end of file` marker, so
the output can be applied by any unified-diff reader. A text longer than
1,000,000 lines is refused, as is a pair whose line counts multiply past 4,000,000, with a catchable `RuntimeError` naming `diff`.

`dedent` removes the longest leading whitespace that every non-blank line
shares. A blank line does not vote, and a non-blank line with no leading
whitespace makes the shared prefix empty, which leaves every line exactly as it
was. Line endings are preserved, so CRLF input stays CRLF.

`template` replaces `<<name>>` placeholders with fields of its record. The
delimiters are literal text rather than braces because `{…}` already means
interpolation inside a Redblue string. `<<<<` writes a literal `<<`, so a
template can contain its own opening delimiter; `>>` outside a placeholder needs
no escape. An unknown placeholder is a catchable `RuntimeError` that names the
missing field. Values are written with their usual text form, so a text is
inserted without quotes and a number as its number.

`pad` right-pads a text to a width with a fill of one or more characters, and
`align` pads to a width on the named side: `"left"`, `"right"` or `"center"`.
Both count **characters**, not bytes, so padding `"é"` to 3 adds two characters
and padding `"日本"` to 5 adds three, regardless of their UTF-8 length. A width
past 1,000,000 is refused, and text already at or past the width is answered
unchanged. An empty fill and an unknown side are catchable errors naming the function.

`slice` answers the `length` characters starting at the character index `start`.
Both indices count **characters**, not bytes, so `text.slice("héllo", 1, 2)` is
`"él"` and never cuts a multi-byte character in half. `start` may equal the
length of the text only when `length` is 0, which answers the empty text. A
negative or fractional `start` or `length`, and a slice that reaches past the
end, are catchable `RuntimeError`s naming `slice` and the offending argument.

`index_of` and `last_index_of` answer the character index of the first and last
occurrence of `needle`, or `nothing` when it is absent. `count` answers the
number of non-overlapping occurrences, and answers `0` when the needle is
absent. All three search by characters, so `text.index_of("日本語", "語")` is 2
rather than the byte offset 6. An empty needle is a catchable `RuntimeError`
naming the needle, as is a needle that is not text.

`slice`, `index_of`, `last_index_of` and `count` add to the text functions.
They are spelled as module members only — `text.slice("abc", 1, 2)` and so on —
so a bare `slice(x, n, m)` remains an ordinary name a program may declare.

`graphemes` answers the **extended grapheme clusters** of a text as a list of
texts, and `grapheme_count` answers how many there are. A cluster is one
user-perceived glyph rather than one scalar value: `e` followed by U+0301 is two
characters and one grapheme, a family emoji joined by zero-width joiners is one
grapheme, and a pair of regional indicators is one flag grapheme. The empty text
answers `[]` and `0`. A value that is not a text is a catchable `RuntimeError`
naming the function. These two are module members only — `text.graphemes("abc")`
and `text.grapheme_count("abc")` — and they do not change `length` or
`text.slice`, which still count Unicode scalar values.

These twelve are spelled as module members only — `text.wrap`, `text.diff` and the rest — so a
bare `wrap(x, n)` remains an ordinary name a program may declare. The earlier text functions keep their flat spellings.

### math

```redblue
set pi to PI
set e to E
set absolute to math.abs(-3)   // 3
set floored to math.floor(1.7)  // 1
set ceiling to math.ceil(1.2)  // 2
set sqrt2 to math.sqrt(2)
set rounded to math.round(3.7)  // 4
set powered to math.pow(2, 10)  // 1024
set s to math.sin(0)  // 0
set c to math.cos(0)  // 1
set t to math.tan(0)  // 0
set lg to math.log(1)  // 0
set raised to math.exp(0)  // 1
set xs to [1, 2, 3, 4]
set ys to [2, 4, 6, 8]
set m to math.mean(xs)  // 2.5
set middle to math.median(xs)  // 2.5
set modes to math.mode(xs)  // [1, 2, 3, 4]
set v to math.variance(xs)  // 1.25
set sd to math.standard_deviation(xs)
set q1 to math.percentile(xs, 25)  // 1.75
set r to math.correlation(xs, ys)  // 1
set cov to math.covariance(xs, ys)  // 2.5
set rho to math.spearman(xs, ys)  // 1
set zs to math.z_scores(xs)  // population z-scores
set fit to math.linear_regression(xs, ys)  // y = 2x + 0
```

#### Descriptive statistics

`mean`, `median`, `mode`, `variance`, `standard_deviation`, `percentile` and
`correlation` summarise a list of numbers. Each has a flat spelling and a
`math.` spelling, and both reach the same function.

- `mean` is the arithmetic mean, `sum(xs) / length(xs)`.
- `median` sorts the list; an odd-length list answers its middle value, and an
  even-length list answers the **interpolated** middle, the mean of the two
  central values. `median([1, 2, 3, 4])` is `2.5`, not `2`.
- `mode` answers **every** value tied for the highest count, in ascending
  numeric order. A list whose values all occur once therefore has every value
  as a mode, rather than no mode.
- `variance` and `standard_deviation` are the **population** forms: they divide
  by `n`, not `n - 1`, so the variance of a one-element list is `0`. A variance
  whose squared deviation leaves the finite `number` range is a catchable
  `Runtime` error rather than an infinity; for example `variance([1e308,
  -1e308])` is refused even though its mean is `0`.
- `percentile(xs, p)` sorts ascending, takes `p` from `0` to `100`, and
  interpolates linearly at position `(n - 1) * p / 100`. With four values,
  `percentile([1, 2, 3, 4], 25)` sits a quarter of the way from `1` to `2` and
  answers `1.75`; ranks `0` and `100` answer the smallest and largest values.
- `correlation(xs, ys)` is Pearson's correlation coefficient, from `-1` to `1`.
  The two lists must have the same length and at least two elements, and a list
  that never varies has no correlation to report and is refused.

The dotted spellings are `math.mean(xs)`, `math.median(xs)`, `math.mode(xs)`,
`math.variance(xs)`, `math.standard_deviation(xs)`,
`math.percentile(xs, p)` and `math.correlation(xs, ys)`, and each has the flat
spelling of the same name.

Every one of these refuses an empty list where a value is required, and refuses
a list holding anything other than numbers, naming the index and kind of the
first item that is not a number. A failure is a catchable `Runtime` error, not a
silent `0`.

#### Online statistics, correlation and regression

`mean` sums through compensated summation, with an exact power-of-two scale
applied when the direct sum overflows, so `mean([1e308, 1e308, 1e308])` is
`1e308` and a cancelling stream such as
`[10000000000000000, 1, -10000000000000000]` keeps its low-order residual.
`variance` accumulates through Welford's recurrence, with an exact power-of-two
scale applied first when values are extreme, so `variance` of a shifted stream
such as `[1000000001, 1000000002, 1000000003]` is the same `0.666...` a small
stream of the same shape gives. `variance([1e154, -1e154])` is `1e308`; a
variance whose true value leaves the finite `number` range is a catchable
`Runtime` error. For Rust embedders, `redblue::statistics::Welford` is a public
online accumulator: `Welford::from_slice` accumulates a stream and
`Welford::merge` combines two independently accumulated streams with Chan's
parallel update. It is a library API rather than a Redblue builtin (the
language's list functions do not expose streaming accumulators), and a merged
`m2` may saturate to infinity when the combined sum of squared deviations
exceeds the finite range.

`covariance(xs, ys)` is the **population** covariance, dividing the paired
centered products by `n`; the two lists must have the same length and hold at
least two numbers. `spearman(xs, ys)` is Pearson's correlation of the average
ranks of the two lists: tied values share the mean of the ranks they occupy, and
a list that never varies has no rank correlation and is refused. `z_scores(xs)`
answers `(value - mean) / standard_deviation` for each value using the
population standard deviation; an empty list or one that never varies is
refused, and the calculation is scaled so extreme finite values do not overflow.

`linear_regression(xs, ys)` fits the least-squares line `y = slope * x +
intercept` and answers a record with fields `slope`, `intercept`, `r_squared`
(also spelled `r2`) and `correlation`. The two lists must have the same length
and at least two numbers, and neither may be constant; a fit with an infinite
slope or intercept is a catchable `Runtime` error rather than a stored infinity.
The new functions keep both spellings: `covariance(xs, ys)` and
`math.covariance(xs, ys)`, `spearman` and `math.spearman`, `z_scores` and
`math.z_scores`, `linear_regression` and `math.linear_regression`.

`PI` and `E` are globals, not module members: a module has functions, so
`math.PI` is not a name in the language.

`math.random` is not implemented. The random builtins are spelled flat: `random`,
`random_seed`, `random_number`, `random_choice` and `random_shuffle`.

```redblue
random_seed(42)                // every draw after this is reproducible
set n to random(1, 6)          // a whole number from 1 to 6, both ends included
set f to random_number(0, 1)   // a number from 0 up to (not including) 1
set one to random_choice(xs)    // one member of a list
set mixed to random_shuffle(xs) // the same members, in a seeded order
```

`random_seed` makes the draws after it reproducible: the same seed gives the
same sequence of draws, in one process or in two. A program that never seeds
draws from a fixed default seed rather than from the clock, so Redblue's output
is reproducible by default and a program has to *ask* for variation it cannot
reproduce. A seed outside the range of a 64-bit machine integer has no bits left
to give and takes the nearest bound, so `random_seed(1e300)` is the seed
`random_seed(9223372036854775807)` names; the two ends are different seeds from
each other. `random` answers a whole number and `random_number` a fraction; both
refuse a range whose low end is above its high end, because such a range has no
member. A range may be written with two arguments, with one — which is the high
end, with zero as the low end, so `random(6)` is a die numbered zero through six
and `random_number(10)` is `[0, 10)` — or with none, which is `[0, 100]` for
`random` and `[0, 1)` for `random_number`. `random` answers one of the whole
numbers in its range, so a fractional bound narrows the range rather than making
the draw a fraction: `random(0, 100.5)` answers `0` to `100`, and a range holding
no whole number at all, such as `random(0.2, 0.8)`, is refused. `random_choice`
refuses an empty list, since it has no member to choose.

### decimal

A `number` is a 64-bit float, and that is the right type for measurement and
the wrong type for money: `0.1 + 0.2` is not `0.3`, and no amount of rounding
makes a column of invoices add up. A `decimal` is an exact base-10 value for
that work.

`decimal.from_text(text)` reads ordinary decimal text and keeps every digit.
A decimal normally holds at most 18 places after the point. Addition,
subtraction, multiplication and remainder are exact while the result fits; a
result that would need more than 18 places, or that leaves the integer range, is
a runtime error rather than a rounded value. Division answers to 18 places,
rounded half away from zero, even when either operand was quantized wider.
`decimal.sum(xs)` adds a list of decimals exactly, and the empty list is the
decimal zero.

The module spells its members `decimal.from_text`, `decimal.from_number`,
`decimal.to_text`, `decimal.to_number`, `decimal.sum`, `decimal.sub`,
`decimal.mul`, `decimal.div`, `decimal.rem`, `decimal.abs`, `decimal.neg`,
`decimal.cmp`, `decimal.min`, `decimal.max`, `decimal.round`, `decimal.floor`,
`decimal.ceil`, `decimal.quantize` and `decimal.div_with_mode`; `decimal.cmp`
answers -1, 0 or 1 in exact numeric order. Explicit rounding takes one of
`half_even`, `half_up`, `half_down`, `down`, `up`, `floor` or `ceil`.
`decimal.quantize(d, places, mode)` fixes the result to exactly that many places
and holds scales above 18 with a BigInt-backed mantissa, up to 1,000 places; a
scale past that limit is a catchable runtime error. `decimal.round(d, places,
mode)` stays within the ordinary 18-place bound; it also accepts a rounding mode
as its second argument (`decimal.round(d, "up")`) to round to zero places, with
no third argument. Division by zero and modulo by zero are descriptive runtime
errors as well. The flat `abs`, `floor`, `ceil` and `round` functions also keep
a decimal a decimal, and round ties away from zero. `abs` of the one decimal an
`i128` cannot make positive, `-170141183460469231731687303715884105728`, is a
catchable runtime error rather than a wrapped value; `neg` of that same decimal
is likewise a catchable runtime error rather than a wrapped value.

A decimal and a `number` never mix implicitly. `decimal.from_text("0.1") + 0.2`
is a runtime error naming both kinds, because the number `0.1` is not exactly
one tenth and treating it as if it were is the defect this type removes. The
conversions are named and explicit: `decimal.from_number(n)` and
`decimal.to_number(d)` both say out loud when an `f64` is substituted;
`decimal.to_number` is lossy within the finite `number` range and refuses a
decimal whose magnitude would overflow that range with a catchable runtime
error.

```redblue
set price to decimal.from_text("19.99")
set tax to decimal.from_text("1.60")
set total to decimal.mul(decimal.sub(decimal.from_text("21.59"), tax), decimal.from_number(decimal.to_number(decimal.from_text("1"))))
say decimal.to_text(decimal.sum([price, tax]))                 // 21.59
say decimal.to_text(decimal.abs(decimal.neg(decimal.sub(price, tax))))  // 18.39
say decimal.to_text(decimal.div(decimal.rem(decimal.from_text("7.5"), decimal.from_text("2")), decimal.from_text("3")))  // 0.5
say decimal.to_text(decimal.min(decimal.max(price, tax), decimal.round(decimal.quantize(decimal.from_text("1.005"), 2, "half_even"), 1, "half_up")))  // 1
say decimal.cmp(decimal.floor(decimal.ceil(decimal.div_with_mode(decimal.from_text("1"), decimal.from_text("524288"), "up"))), decimal.from_text("0"))  // 1
```

**The `number` boundary is 2^53.** A whole `number` is exact only up to
`9007199254740992` (2^53); the next whole number, `9007199254740993`, is held
as `9007199254740992` because an `f64` cannot tell them apart. Use `decimal` for
fractional amounts beyond that boundary, or `bigint` for integers that must stay
exact past it. This limit applies to `number` values and to literals read
as numbers; decimal and bigint text are not subject to it, and
`decimal.from_number` is where a number has already lost the distinction.

### bigint

A `bigint` is an exact arbitrary-precision signed integer, capped at 1,000 base-`10^9` limbs (9,000 decimal digits):
an operation or parse whose result exceeds that cap is refused with a catchable `Limit` error "The bigint is too large"
rather than exhausting the host. It is the explicit opt-in type for arithmetic whose integer result must stay exact
past the `2^53` precision boundary of a `number` and past `i64`, so `bigint.from_text("9007199254740993") + 1`
is exactly `9007199254740994` and factorial of 50 is exact.

The module spells its members `bigint.from_text(text)`,
`bigint.from_number(number)`, `bigint.to_text(bigint)`,
`bigint.to_number(bigint)` and `bigint.abs(bigint)`. `bigint.from_text` trims
whitespace, accepts an optional leading `+` or `-` and ASCII digits, and
refuses empty text, fractions, exponents and every other character with a catchable `RuntimeError`.
`bigint.from_number` converts a finite whole `number` and refuses a fraction or
non-finite value. `bigint.to_number` converts back to an `f64`, which is lossy
past `2^53` and refuses a value outside the finite `f64` range with a catchable `RuntimeError`; `bigint.to_text` and `bigint.abs` do not round.

`+`, `-`, `*`, `/`, `%`, unary `-`, and the comparisons `is`, `is not`, `<`,
`<=`, `>`, `>=` operate exactly on two bigints. `+`, `-`, `*`, `/` and `%`
between a bigint and a whole finite `number` promote the number to a bigint and
answer a bigint; a fractional number is refused explicitly, so convert text or
use an integer. Comparison and equality between a bigint and any number compare
the exact integer against the number instead of rounding the bigint to an
`f64`. Division and modulo truncate toward zero, keep the dividend's sign on the
remainder, and division or modulo by zero is a catchable `RuntimeError`.
`abs`, `floor`, `ceil` and `round` accept a bigint and answer the same bigint
unchanged apart from `abs` removing its sign.

```redblue
set exact to bigint.from_text("9007199254740993")
say bigint.to_text(exact + 1)            // 9007199254740994
say bigint.abs(exact - bigint.from_text("10000000000000000000"))
set small to bigint.from_number(42)
say small is 42                          // yes
say bigint.to_number(small)              // 42
set product to bigint.from_number(1)
set i to 1
repeat 10 times
    set product to product * i
    set i to i + 1
end
say bigint.to_text(product)              // 3628800
try
    set bad to exact / bigint.from_text("0")
catch error
    say "division by zero is caught"
end
```

### files and path

```redblue
set content to files.read("data.rb")
might fail files.write("output.rb", content)
might fail files.append("log.rb", "new line")
set lines to files.lines("data.rb")  // one entry per line
set reader to files.open_lines("data.rb")   // a streaming handle, one line at a time
set first to files.next_line(reader)        // the next line, or nothing at end of file
files.close(reader)
files.copy("data.rb", "copy.rb")
files.rename("copy.rb", "moved.rb")
files.delete("moved.rb")
if files.exists("config.rb") then
    // ...
end
```

```redblue
set folder to path.parent("data/records.rb")    // "data"
set name to path.filename("data/records.rb")    // "records.rb"
set stem to path.stem("data/records.rb")        // "records"
set kind to path.extension("data/records.rb")   // "rb"
set full to path.join("data", "records.rb")     // data<separator>records.rb
set absolute to path.is_absolute(full)          // no
set here to path.resolve("data")                // an absolute path
set cleaned to path.normalize("data/./records") // data<separator>records
set entries to path.list(".")                   // sorted entry names
```

`path.join` takes its separator from the platform, so the same program builds
`data/records.rb` on POSIX and `data\records.rb` on Windows. It takes one or more
parts, and an absolute part discards everything joined before it: joining
`"data"` and `"/records.rb"` is `"/records.rb"`, not `"data//records.rb"`. On
Windows a part that carries a drive but no root, such as `"D:other"`, also
replaces everything before it, as the host's `PathBuf::push` does. A path
value is accepted wherever these functions take a path, and `files.read`,
`files.write`, `files.append`, `files.exists`, `files.lines`, `files.delete`,
`files.copy`, `files.rename` and `bytes.write` accept either a path value or the
text form every existing program writes.

`path.parent` answers `nothing` for a root such as `/`, and for a bare filename
that has no directory part. A trailing separator names a directory without
changing its last name, so `path.filename("data/records/")` is `"records"` and
`path.stem` and `path.extension` read that same name. `path.resolve` makes a path
absolute against the working directory and removes `.` and `..` segments
lexically; it does not consult the filesystem, so it answers for a path that does
not exist yet. The WebAssembly playground has no working directory to resolve
against, so there `path.resolve` is refused with an `IoError` that names the
platform; the native `rb` binary performs the resolution described here.
`path.normalize` performs the same `.` and `..` folding and separator collapsing
as `path.resolve`, but it does not consult the working directory, so a relative
path stays relative: `path.normalize("data/./records")` is `data<separator>records`
and `path.normalize("./")` is `.`. A leading `..` that cannot fold into a
component stays at the front of a relative path, and `..` cannot climb above a
root. The separator comes from the platform, as it does for `path.join`.
`path.list` answers the names directly inside a directory, sorted, so the same
directory always prints the same list; an empty directory is an empty list rather
than an error, and a directory that does not exist is an `IoError`.

`files.copy` and `files.rename` refuse rather than write half a file: a copy
whose source is not there, or a rename onto a path that cannot be written, is an
`IoError` naming the path. `files.rename` moves as well as renames, so a copy
written to a temporary path and then renamed is one file at the end rather than
two.

`files.open_lines` opens a file for reading one line at a time and answers a
handle for it. `files.next_line(handle)` answers the next line, or `nothing` at
end of file, and `files.close(handle)` releases the reader. The lines are the
same lines `files.lines` answers — CRLF stripped, a blank line kept, and a last
line with no newline still a line — but the reader holds one line rather than
the whole file, so a file larger than memory can be walked with a `while`
loop. An open reader follows the file it opened, as a file descriptor does:
rewriting or appending to the path before the reader has buffered it is seen at
the reader's current offset, and deleting or renaming the path leaves it
reading the bytes it opened. A reader that reaches end of file, meets a line that is not
valid UTF-8, or is closed releases its file handle. `next_line` on a finished
reader keeps answering `nothing`, closing a finished reader succeeds, and using
a closed or forged handle is a catchable error. A handle carries the reader's
id and a serial drawn from the host's random source: the id is never reused and
the serial cannot be derived from the id, so a record built without the serial
`files.open_lines` answered cannot name a live reader. The handle is an
ordinary record, so its printed and serialised forms include the random serial
and differ between runs and builds; printed text is a debugging view, not a
stable identifier. A program holds at most 64 readers open at once and
remembers the most recent 1,024 finished readers: opening one more while every
slot is open is a catchable error, and a handle whose reader finished longer
ago than that is treated as closed. The reader table belongs to the running
program; a program that ends releases every reader it left open, and the REPL
releases them on `:reset`. A path that is not there is an `IoError` naming the
path, as `files.read` gives.

### list

```redblue
set doubled to list.map([1, 2, 3], to (x) give back x * 2)
set size to list.length([1, 2, 3])  // 3
set ordered to list.sort([3, 1, 2])                                    // [1, 2, 3]
set backwards to list.reverse([1, 2, 3])                               // [3, 2, 1]
set evens to list.filter([1, 2, 3, 4], to (x) give back x mod 2 is 0 end)
set total to list.reduce([1, 2, 3], to (a, b) give back a + b end, 0)
set pairs to list.zip([1, 2], ["a", "b"])                              // [[1, a], [2, b]]
set indexed to list.enumerate(["a", "b"])                              // [[0, a], [1, b]]
set fields to keys({b: 2, a: 1})                                       // ["b", "a"]
set cells to values({b: 2, a: 1})                                      // [2, 1]
```

`map`, `filter` and `reduce` are higher-order builtins, and each is a member
of `list`; the flat `filter(xs, f)` and `reduce(xs, f[, start])` answer the same way. `sort(xs)` orders a homogeneous list ascending when its items are
numbers, text, `yes`/`no` values, decimals, bigints, dates, or durations; a homogeneous
list of any other kind is refused. `sort(xs, field)` orders records by one
field; `sort` is stable and refuses a list that mixes kinds. `reverse(xs)` answers the list backwards, and
`reduce(xs, f)` folds from the first item (an empty list is refused).

`map` works in three spellings: `map(xs, f)`, `list.map(xs, f)` and
`[1, 2, 3].map(f)`. `list.length` is `length` under its module spelling, as
§ text writes it for a text; `list.sort`, `list.reverse`, `list.filter`,
`list.reduce`, `list.zip` and `list.enumerate` are the dotted spellings of those
builtins. `reduce(xs, f, start)` folds from `start`, so an empty list answers
`start`; `reduce(xs, start, f)` is the same call with the start value before the function. When the start value is itself a function the two orders have the same shape, so the reducer comes first: `reduce(xs, f, start)` with `f` the reducer and `start` the function seed.

The third spelling takes its receiver **literally**. A dotted call resolves its
receiver against modules and objects first, so a module or object named `xs`
wins; when `xs` names no module or object but holds a list, `xs.map(f)` is the
same call as `map(xs, f)`. The other higher-order members keep their `list`
spelling; a variable receiver names a list method only for `map`.

`pop(xs)` and `shift(xs)` read one end of a list without changing it: `pop`
answers the last item and `shift` the first. Neither removes the item, because
Redblue's lists are copy-on-write, so the list bound to `xs` is the same list
after the call. An empty list has no item at either end, so `pop([])` and
`shift([])` are catchable `RuntimeError`s naming the function and saying the
list is empty (for example, `pop has no item: the list is empty`) rather than a
fabricated value. A singleton answers its only item from both, and anything
that is not a list is refused by name.

```redblue
set xs to [1, 2, 3]
set last to pop(xs)     // 3; xs is still [1, 2, 3]
set first to shift(xs)  // 1; xs is still [1, 2, 3]
```

`keys(record)` and `values(record)` enumerate a record's fields. Both answer a
list in the record's **insertion order**, which is the order the fields were
written or, for `json.parse`, the order they appear in the document:
`keys({b: 2, a: 1})` is `["b", "a"]` and `values({b: 2, a: 1})` is `[2, 1]`.
An empty record answers the empty list, and `length(keys(r))` counts the fields.
Both functions require a record; `keys(5)` and `values("x")` are catchable
`RuntimeError`s naming the function and the type they were handed. `length` is
unchanged and still refuses a record itself — a record is enumerated with
`keys` or `values`, not measured directly.

#### type checks and conversion

`is_number`, `is_text`, `is_list` and `is_record` answer `yes` or `no` for the
kind of value they are given. Every value has an answer, including `nothing`:

```redblue
say is_number(1)                      // yes
say is_number("1")                    // no
say is_text("hi")                     // yes
say is_text(1)                        // no
say is_list([1])                      // yes
say is_list("hi")                     // no
say is_record({a: 1})                 // yes
say is_record(collections.deque())    // no: an object is not a record
```

A record and an object are different values. `{a: 1}` is a record; a value the
standard library makes, such as `collections.deque()` or
`path.join("a", "b")`, is an object. `is_record` answers `yes` for the first and
`no` for the second, and `type_of` names the difference (`"record"` against
`"object"`). A declared `object … end` binds a record, so `is_record(Person)` is
`yes`.

`to_text(value)` writes any value in its usual text form — a number as its
number, a text without quotes, `nothing` as `nothing` — so `to_text("")` is the
empty text and `to_text([1, 2])` is `[1, 2]`. It requires an argument and refuses
a call with none.

`to_number(text)` reads a number from text. Surrounding whitespace is ignored, so
`to_number(" 3 ")` is `3`, and a fraction stays a fraction:
`to_number("3.5")` is `3.5`. It requires a text; a number or a list is refused
with `to_number requires a text argument`. Text that is not a number is refused
by a `RuntimeError` that names the text it could not read, so `to_number("x")`
says `Cannot read 'x' as a number`, and the empty text says
`Cannot read '' as a number`. A text whose value leaves the finite `number`
range, such as `to_number("1e999")`, is refused rather than answered as
infinity. A leading sign is read, so `to_number("+3")` is `3` and
`to_number("-3.5")` is `-3.5`, but the whole text has to be the number: text
with anything left over, such as `to_number("3x")` or `to_number("0x10")`, is
refused and named rather than read as a prefix or a different radix. A
whitespace-only text is not the empty text, and is refused the same way.

`to_list(value)` turns text into its words: a text is split on whitespace, so
`to_list("a b")` is `["a", "b"]` and `to_list("")` is the empty list. Any
whitespace separates words, including tabs and the carriage return of a CRLF
line ending, so `to_list("a\tb\r\nc")` is `["a", "b", "c"]`. A single word with
no whitespace, such as `to_list("ab")`, is a one-element list `["ab"]`. A list
is answered unchanged, and any other kind of value is refused by name.

#### Weak references

```redblue
set record to {a: 1}
set w to weak(record)
say is_alive(w)        // yes while another strong owner exists
set strong to upgrade(w)  // the record, or nothing once it has been freed
```

`weak(value)` builds a non-owning reference to a heap-backed value (a list,
record, object, function, text, date, duration, decimal or bigint). It refuses
inline scalars (`nothing`, a number or `yes`/`no`), builtins and other weak
handles with a clean runtime error naming the builtin. It never keeps the
target alive, so a parent/child cycle broken by a weak child pointer reclaims
as soon as the strong owner is released.

`upgrade(w)` returns the target value while it is alive and `nothing` once the
last strong owner has been released. A transient in-place write is retried for
a bounded window, so a short mutation does not make a live target answer
`nothing`; a long-held write or detached transform still does. `is_alive(w)`
answers `yes` or `no`. A weak reference is truthy while its target is alive and
falsy once the target has been released. Passing a non-weak value to `upgrade`
or `is_alive` is a clean runtime error naming the builtin.

### network

```redblue
set response to network.get("https://api.example.com")
set response to network.post("https://api.example.com", data)
```

Both calls block until the response arrives, so there is nothing to write in
front of them. `wait` is an ordinary identifier, and the `wait`-prefixed spelling
this section used to carry did not parse. See "Asynchronous Programming" above.

### ffi

```redblue
try
    set library to ffi.open("libm.so.6")
    set symbol to ffi.symbol(library, "cos")
    set answer to ffi.call(symbol, "double(double)", [0.5])
    ffi.close(library)
catch error problem
    say "ffi needs --allow-ffi"
end
```

`ffi` is the opt-in bridge to a native shared library, and it is the one module a
program cannot use by default: every call is refused with a `PermissionError`
unless `rb run` was started with `--allow-ffi`. Reading a file and reaching the
network are authorities every program already had, which is why they stay
available when no sandbox is asked for; a native call is authority no program has
ever had, so there is no compatibility mode that grants it. `--allow-ffi` takes
no path — it is the whole capability or nothing.

Run without the flag, the block above catches the refusal and says so. With
`--allow-ffi`, `ffi.open` answers an opaque **library** handle for a path that
names a regular file, `ffi.symbol` answers a **symbol** handle for a C identifier
in that library, and `ffi.close` marks a handle closed, after which using it is a
clean error rather than a dangling pointer. Closing a library also closes the
symbols looked up in it: a symbol handle whose library is closed is refused by
name even if the library's slot has since been reused. A handle is a record a
program can print, and the registry checks all of it: the kind, the id, and the
serial the registry issued for that slot. An edited record, a record that names
no live slot, and a handle left over from a recycled slot are all refused by
name. The serial is a per-process counter rather than a secret: it is printed in
the record, so a record rebuilt from a handle the program was given names that
same live slot and validates; uniqueness, not secrecy, is what keeps a stale
handle from naming a recycled slot.

`--allow-ffi` is also the authority for the one filesystem question the bridge
asks: `ffi.open` checks that the path names a regular file. A scoped
`--allow-read=<path>` does not restrict that check, and `--allow-ffi` does not
grant reading the file's contents.

`ffi.call` takes a C signature — `void`, `int`, `long`, `float`, `double`,
`char*`, `void*` or `bool`, as in `int(char*, int)` — and a list of arguments. It
refuses a signature it cannot parse, a `void` parameter, more than 16 parameters,
the wrong number of arguments, and any argument that is not the type the
signature names: a fraction where an `int` is wanted, a number outside the `int`
range, a number larger than 2^53 where a `long` is wanted, a non-finite number or
a number an `f32` cannot carry where a `float` is wanted, text carrying a NUL
byte where a `char*` is wanted, or a non-`yes`/`no` value where a `bool` is wanted, or a
library handle where a `void*` is wanted. This build validates the declaration
and does not yet marshal the call, so a signature that passes every check is
refused with a `RuntimeError` naming the missing native stage rather than
answering a value it did not compute.

### json and csv

```redblue
set obj to json.parse("{ \"name\": \"Alice\" }")  // {name: Alice}
set text to json.stringify(obj)                   // {"name": "Alice"}
set rows to csv.parse("name,age\nAlice,30")       // [[name, age], [Alice, 30]]
set report to csv.stringify(rows)                 // "name,age\nAlice,30"
set lines to json.stringify_lines([obj])          // one JSON value per line
set decoded to json.parse_lines(lines)            // [obj]
set config to toml.parse("name = \"Ada\"\n")      // {name: Ada}
set toml_text to toml.stringify({name: "Ada"})    // "name = \"Ada\""
```

A text is written between double quotes, and a quote *inside* one is escaped
`\"` — there are no single-quoted strings, so `'{"name": "Alice"}'` is a
`LexerError` at the first quote rather than a JSON document.

There is no `formats` module. JSON, CSV, TOML, YAML, XML and the archive formats
are their own modules, spelled `json.*`, `csv.*`, `toml.*`, `yaml.*`, `xml.*`,
`zip.*` and `tar.*`.

`csv.stringify` writes a row of text cells and quotes a cell when it contains a
comma, a quote, a carriage return or a newline, when it has leading or trailing
whitespace, or when it is empty. A quote inside a quoted cell is doubled. The
last two reasons are not cosmetic: `csv.parse` trims a bare field and reads
empty text as no rows, so without the quotes the reader would not get the value
back. A row with no cells is refused because CSV has no spelling that
`csv.parse` reads back as an empty row; an empty list of rows writes the empty
document. A leading UTF-8 BOM in `csv.parse` or `csv.open_stream` is stripped.

`json.stringify_lines` writes one JSON value per line and
`json.parse_lines` reads them back, skipping blank lines. A newline inside a
value is escaped by the JSON writer, so it cannot break the line structure.
Empty text is an empty list, and a malformed line is a catchable error naming
the line number.

`toml.parse` reads this subset of TOML:

- comments from `#` to the end of the line, outside strings;
- bare keys (`A-Z a-z 0-9 _ -`), quoted keys, and dotted keys such as
  `server.port = 80`;
- tables (`[server]`) and arrays of tables (`[[users]]`);
- basic strings with `\" \\ \b \t \n \f \r \uXXXX \UXXXXXXXX`, and
  literal strings in single quotes;
- multiline basic (`"""`) and literal (`'''`) strings, where a newline
  immediately after the opening delimiter is trimmed, inner newlines are kept,
  and a backslash at the end of a line continues a multiline basic string;
- decimal integers with `_` separators, and hexadecimal, octal and binary
  integers with `0x`, `0o` and `0b`;
- decimal floats with an exponent, and the booleans `true` and `false`;
- arrays, including nested arrays, and inline tables such as
  `{name = "Ada", port = 80}`.

It does **not** support date and time values, non-finite floats (`inf`, `nan`),
or dotted keys that reach through an array of tables.
A non-finite float is refused rather than stored as a number Redblue cannot
represent. An integer a Redblue number cannot hold exactly is refused by line
rather than rounded, and re-opening a table or turning an array value into an
array of tables is refused like any other duplicate definition. A duplicate key
is refused, and every refusal is a catchable `RuntimeError` naming the line. A
leading UTF-8 BOM is accepted.

`toml.stringify` writes a record as a TOML document with keys sorted, quoting
keys and strings where TOML requires it and refusing `nothing` or a non-finite
number. `yaml.parse` reads a safe subset of YAML — mappings, sequences, quoted
and plain scalars, anchors and bounded aliases — and refuses custom `!` tags,
undefined aliases and alias expansion past the node limit. `yaml.stringify`
writes block-style YAML with sorted keys. `xml.parse` reads elements, attributes,
text, comments, CDATA and processing instructions while refusing `DOCTYPE`,
external entities and unknown entities; `xml.stringify` writes an element record
`{name, attributes, children}` with sorted attributes, escaped text and a refusal for characters XML forbids.

`json.open_lines(path)`, `json.next_item(handle)` and `json.close(handle)` stream
a JSON Lines file one value at a time, skipping blank lines and closing the
handle on the first malformed line. `csv.open_stream(path)`, `csv.next_row(handle)`
and `csv.close(handle)` stream CSV rows without holding the whole document,
using the same quoting and trimming rules as `csv.parse`. A single physical line
or reconstructed record past 1,048,576 bytes is refused with an error naming the
maximum record size.

Streaming handles and the safe YAML and XML modules are used like this:

```text
files.write("stream.jsonl", "{\"a\": 1}\n")
set json_handle to json.open_lines("stream.jsonl")
set json_item to json.next_item(json_handle)      // {a: 1}
json.close(json_handle)
files.write("stream.csv", "name,age\nAda,30\n")
set csv_handle to csv.open_stream("stream.csv")
set csv_row to csv.next_row(csv_handle)           // [name, age]
csv.close(csv_handle)
set yaml_text to yaml.stringify(obj)              // "name: Alice"
set yaml_doc to yaml.parse(yaml_text)             // {name: Alice}
set xml_text to xml.stringify({name: "root", attributes: {}, children: ["hi"]})
set xml_doc to xml.parse(xml_text)                // {name: root, ...}
```

### zip and tar

```redblue
zip.write("records.zip", {a: "alpha"})   // a stored zip archive on disk
set zipped to zip.read("records.zip")    // {a: alpha}
tar.write("records.tar", {a: "alpha"})
set unarchived to tar.read("records.tar")
```

`zip.write` writes a stored (uncompressed) zip archive and `zip.read` reads one.
`tar.write` and `tar.read` do the same for a tar archive. Both take a record of
entry names to contents, where a content is text or a byte list. Reading answers
text for an entry whose bytes are valid UTF-8 and a byte list otherwise. A zip
entry using a compression method other than stored is refused by name, naming
the method (for example `compression method 8 (deflate)`); encrypted entries are
refused as encrypted.

### bytes

```redblue
set data to bytes.from_text("Hi")        // [72, 105] — a byte list
set back to bytes.text(data)             // "Hi"
bytes.write("out.bin", data)             // write a byte list to a file
```

A byte is the whole number 0 to 255. `files.write` writes the UTF-8 encoding of
a text, so `bytes` is how a program writes a byte it cannot spell — which a
compiler writing a bytecode file cannot avoid. A value that is not a byte, or a
byte list that is not valid UTF-8, is a refusal naming the byte rather than a
wrapped value or a replacement character three files later.

A byte buffer is a byte list, and `bytes.create(size)` answers one of `size`
zeros (at most 1048576 entries, 8 MiB of eight-byte `Value` handles). A
fixed-width word is packed and unpacked by name: the width says how many bytes,
and the suffix says the byte order, because an unwritten order is the bug.

```redblue
set b to bytes.create(8)                      // eight zero bytes
say bytes.write_u8(b, 0, 255)                 // [255, 0, 0, 0, 0, 0, 0, 0]
say bytes.write_u16_le(b, 0, 4660)            // [52, 18, 0, 0, 0, 0, 0, 0]
say bytes.write_u16_be(b, 0, 4660)            // [18, 52, 0, 0, 0, 0, 0, 0]
say bytes.write_u32_le(b, 0, 305419896)       // [120, 86, 52, 18, 0, 0, 0, 0]
say bytes.write_u32_be(b, 0, 305419896)       // [18, 52, 86, 120, 0, 0, 0, 0]
set b to bytes.write_u64_le(b, 0, 4822678189205111)
say bytes.read_u8(b, 0)                       // 119 — the low byte
say bytes.read_u16_le(b, 0)                   // 26231 — two bytes, low first
say bytes.read_u16_be(b, 0)                   // 30566 — two bytes, high first
say bytes.read_u32_le(b, 0)                   // 1146447479
say bytes.read_u32_be(b, 0)                   // 2003195204
say bytes.read_u64_le(b, 0)                   // 4822678189205111
set c to bytes.write_u64_be(b, 0, 4822678189205111)
say bytes.read_u64_be(c, 0)                   // 4822678189205111
```

`bytes.read_u8(bytes, offset)`, `bytes.read_u16_le(bytes, offset)`,
`bytes.read_u16_be(bytes, offset)`, `bytes.read_u32_le(bytes, offset)`,
`bytes.read_u32_be(bytes, offset)`, `bytes.read_u64_le(bytes, offset)` and
`bytes.read_u64_be(bytes, offset)` answer one whole number, and the matching
`bytes.write_u8(bytes, offset, value)`, `bytes.write_u16_le(bytes, offset, value)`,
`bytes.write_u16_be(bytes, offset, value)`, `bytes.write_u32_le(bytes, offset, value)`,
`bytes.write_u32_be(bytes, offset, value)`, `bytes.write_u64_le(bytes, offset, value)`
and `bytes.write_u64_be(bytes, offset, value)` answer a **new** byte list with the
word's bytes replaced. A write takes a value that fits the width — 0 to 255,
65535, 4294967295, or 18446744073709549568 for `u64` (the largest whole number
an `f64` holds below 2^64; the literal 18446744073709551615 rounds to 2^64 and
is refused) — and any other value is refused by name rather than wrapped. A
`read_u64` whose word no Redblue number can hold exactly is refused rather than
rounded; an offset or word past the end of the buffer is a catchable `Runtime`
failure naming the call, never a wrapped read.

### hex and base64

```redblue
set data to bytes.from_text("Hi")
say hex.encode(data)             // 4869
say hex.decode("4869")           // [72, 105]
say base64.encode(data)          // SGk=
say base64.decode("SGk=")        // [72, 105]
say base64.decode("SGk")         // [72, 105] — padding is optional on input
```

Both encoders take either a text or a byte list and answer text; `hex.encode`
writes lowercase hexadecimal and `base64.encode` writes the standard alphabet
with canonical `=` padding. Both decoders take text and answer a byte list.
`base64.decode` accepts the same bytes fully padded or with no padding; a
partial pad or `=` followed by data is a catchable `Runtime` failure naming
that symbol. No invalid input is skipped. An empty text is an empty byte list,
and a single byte is a one-element byte list.

### hash

```redblue
say hash.sha256("abc")                  // ba7816bf8f01...20015ad
say hash.sha256(bytes.from_text("abc")) // the same digest
say hash.sha512("abc")                  // ddaf35a19361...54ca49f
```

`hash.sha256` and `hash.sha512` take either a text, hashed as its UTF-8 bytes,
or a byte list, and answer a lowercase hexadecimal digest. The digests are the
`sha2` crate's, not an implementation in Redblue. There is no sentinel for bad
input: a value that is neither text nor a byte list raises a catchable
`Runtime` failure naming the function.

### uuid

```redblue
set id to uuid.generate()                       // a new random UUID each call
say uuid.parse(id)                              // the same canonical text
say uuid.parse("550E8400-E29B-41D4-A716-446655440000") // 550e8400-e29b-41d4-a716-446655440000
say uuid.parse("{550e8400-e29b-41d4-a716-446655440000}") // the same
say uuid.parse("urn:uuid:550e8400-e29b-41d4-a716-446655440000") // the same
```

`uuid.generate()` answers a new random version-4 UUID in canonical lowercase.
`uuid.parse` accepts the hyphenated, simple, braced and `urn:uuid:` forms in
either case and answers the canonical lowercase hyphenated text. A text that is
not a UUID raises a catchable `Runtime` failure naming `uuid.parse`; there is no
sentinel value.

### collections

```redblue
set counts to collections.counter(["a", "b", "a"])
set a_count to collections.count(counts, "a")        // 2
set common to collections.most_common(counts)         // [["a", 2], ["b", 1]]
set d to collections.defaultdict(0)
set read to collections.get(d, "missing")             // {value: 0, dict: ...}
set d to collections.put(d, "missing", 5)
set q to collections.deque([1, 2, 3])
set q to collections.push_left(q, 0)
set q to collections.push_right(q, 3)
set left to collections.pop_left(q)
set right to collections.pop_right(q)
set point to collections.namedtuple(["x", "y"], [3, 4])
set x to collections.field(point, "x")                // 3
```

A counter is the record `{counts: [[key, count], ...], missing: 0}`.
`collections.counter` groups equal values in one pass, so a list of mixed
numbers, texts, records, lists, `yes`/`no` and `nothing` counts each equal value
separately. The pairs keep the order their keys first appeared in, and
`collections.most_common` sorts stably by descending count, so equal counts keep
that order. `collections.count` answers the counter's own `missing` value for a
key it has not seen — zero for a counter this module made — rather than
`nothing`. Construction is linear, but a lookup (`collections.count` or
`collections.get`) scans the stored pairs, so reading n distinct keys is O(n²);
the records stay ordinary lists that a program can inspect and rewrite.

A defaultdict is the record `{entries: [[key, value], ...], factory}`.
`collections.get(dict, key)` answers `{value, dict}`; when the key is absent it
adds it with the factory value and answers the updated dict. `collections.put`
is the writer, named `put` rather than `set` because `set` is a keyword. Redblue
values are copied, so the factory is a **value** and every missing key gets a
copy of it: `collections.defaultdict([])` gives each new key its own empty list,
and a program that wants a different value for each key writes it with
`collections.put`.

Both records refuse a hand-written `counts` or `entries` list that repeats a
key. Otherwise `collections.count` would answer one copy while
`collections.most_common` listed both, and `collections.put` would update only
the first copy and leave a stale second one. A repeated key is a catchable
`RuntimeError` naming the key.

A deque is an opaque value holding two persistent stacks, `front` and `back`,
with the front stack holding its items in reverse. A deque made by
`collections.deque` is an object source cannot construct, so its trees are
trusted and an operation does not walk them again; a hand-written record
carrying `kind: "deque"`, `front` and `back` is still read, but every node is
validated before use. Each stack is a spine of complete binary trees rather
than one record per item, so the nesting depth of a deque of n items is
logarithmic and a program can say, compare or drop a large deque without
recursing once per item. A deque holds at most 1,000,000 items: the constructor
and every push refuse a larger one, so a deque that exists is one every
operation can use. A pop answers `{value, deque}` so the shorter deque is the
one to bind; an empty deque answers `nothing` as the value rather than refusing.
Two deques made by this module compare equal when they hold equal items in the
same order, however their ends are split, and that is also the key rule for
Counter and defaultdict. `length(deque)` answers how many items the deque holds;
it reads the stored sizes rather than walking the items, and a hand-written
record that claims to be a deque is validated before its sizes are trusted.
This is what a list work queue does not have: `shift` reads the first item but
does not remove it, so the only removal from the front is `skip(xs, 1)`, which
copies the rest of the list on every call. A deque has no JSON form, so
`json.stringify` refuses one rather than writing `null`, which would say it is
`nothing`; the REPL's `.json` refuses it for the same reason.

A named tuple is an ordinary record whose fields are named at run time:
`collections.namedtuple(names, values)` refuses a name that is not text, a
repeated name, and a length mismatch. `collections.field(record, name)` answers
the field, and a missing field is a `RuntimeError` naming it. That is the
difference from reading a record's property, which answers `nothing` for a field
that is not there: a named record says when the name is wrong instead of letting
`nothing` travel on as a value.

### sys

```redblue
set options to [{name: "count", type: "number"}]
set parsed to sys.parse(options)
for each argument in sys.argv()
    say argument
end
```

`sys.argv()` is the list of arguments after the program path, and it is empty
for a program run from the REPL or from a test, because only `rb run` collects
them. `sys.parse(declaration)` reads those arguments against a list of flag
records and answers a record with one field per flag, plus `arguments`, `help`
and `usage`; `sys.parse(declaration, arguments)` reads an explicit list instead.
A flag has a `name`, a `type` (`text`, `number`, `yes/no` or `path`), and
optionally `takes_value`, `default`, `required` and `help`. A declaration
error, an unknown flag, a missing required flag and a value of the wrong type
are catchable `RuntimeError`s naming the flag, and `--help`/`-h` answers the
generated usage without requiring the rest. The `Cli` module in `modules/`
wraps this: its `run` function prints the usage and skips the body
when help is asked for, and calls `body(parsed)` otherwise; its `run_with`
function takes the argument list explicitly.

### time

```redblue
set stamp to time.now()                  // a record: seconds, nanoseconds
time.sleep(0.5)                          // pause for half a second
say time.format(1704067200, "%Y-%m-%d")  // "2024-01-01"
say time.format(time.date(2024, 2, 9))   // 2024-02-09 00:00:00
say time.parse("2024-01-01T12:00:00+02:00") // 2024-01-01 10:00:00
say time.unix("2024-01-01 00:00:00")     // 1704067200
say time.from_unix(1704067200)           // 2024-01-01 00:00:00
say is_number(time.monotonic_ns())       // yes
say time.elapsed_ms() >= 0                // yes
say to_text(time.in_zone(0, "America/New_York")) // 1969-12-31 19:00:00
say to_text(time.to_zone(0, "UTC"))      // 1970-01-01 00:00:00
say time.offset_seconds(0, "America/New_York") // -18000
say time.is_dst(0, "America/New_York")   // no
say length(time.zones()) is greater than 20 // yes
```

`time.now()` is a record of `seconds` and `nanoseconds` since
1970-01-01T00:00:00Z, and `time.sleep` answers `nothing` once the pause is over.
`time.format` takes a date value or a number of seconds since the same instant
and a format string; with no format string it writes `%Y-%m-%d %H:%M:%S`.
`time.parse` reads an ISO-8601 timestamp as a date, applying any zone offset so
the value is the UTC reading of the instant. `time.parse(text, layout)` reads
text in a caller-chosen layout instead, the shape another system emits.
`time.unix` is the other direction:
it takes a timestamp text or a date value and answers the seconds since the same
instant, read as UTC wherever it runs. A date that holds a fractional second
answers a fractional number of seconds rather than dropping it, so
`time.unix(time.parse("2024-02-29T23:59:58.5Z"))` is `1709251198.5`.
`time.from_unix(seconds)` is the inverse and turns such seconds into a date
value, preserving the sub-second part to nanosecond precision. A fractional
number is split with Euclidean floor division: the whole second is the floor
and the remainder is its non-negative fraction, so `time.from_unix(-0.5)` is
`1969-12-31 23:59:59.500` with `.nanosecond` equal to `500000000`,
`time.from_unix(-1.9)` is `1969-12-31 23:59:58.100`, and
`time.unix(time.from_unix(-0.5))` answers `-0.5`. `time.format` names the same
instant and writes the fraction only when the layout asks for it (`%f` or
`%.f`); its default layout remains `%Y-%m-%d %H:%M:%S`, which still names the
whole second that contains the instant. For compatibility with the layout it
read before `time.parse` existed, `time.unix` also accepts
`YYYY-MM-DD HH:MM:SS` with one- or two-digit month, day, hour, minute and
second fields, and a leap second (`:60`) in that layout answers the second it
always did. The shared window ends at `10000-01-01T00:00:00Z`; a fraction in
that final second is past the end, so `time.unix` refuses it instead of
answering a number `time.format` will not take.

Two monotonic clocks measure elapsed time without following wall-clock changes:
`time.monotonic_ns()` answers nanoseconds since a fixed process origin and never
moves backwards, and `time.elapsed_ms()` answers milliseconds since the same
origin (or, given one earlier monotonic reading, the milliseconds elapsed since
that reading). Because Redblue numbers are IEEE-754 `f64`, a nanosecond reading
is exact only up to `2^53` nanoseconds (about 104 days); past that bound the
reading is rounded to the nearest representable number, with the spacing growing
to a few nanoseconds and eventually more, so `time.monotonic_ns()` should be
treated as a monotonic counter with `f64` precision rather than an exact
nanosecond count. `time.elapsed_ms()` refuses a negative, non-finite or
larger-than-`u64` reading with a catchable `Runtime` error. `time.sleep` is the
one call in this section that blocks — the
other calls are computed and returned immediately, so `time.format` and
`time.unix` cost no wall time whatever the clock says. A program that wants a
timer rather than a pause has to read the clock itself — `time.now()` twice and
`time.sleep` between them, or two `time.monotonic_ns()` readings. The calls that
block besides `time.sleep` are `network.get` and `network.post`, which wait for
a response.

#### Dates and durations

A **date** is a first-class value: it can be stored in a record or a list,
passed to and returned from a function, compared, and printed. A **duration** is
a signed span of time, and it is a first-class value too.

```redblue
set start to time.datetime(2024, 2, 29, 23, 30, 0)
set next  to time.add_months(start, 1)      // 2024-03-29 23:30:00
set span  to next - start                   // a duration of 29 days
say to_text(span)                           // 29 days

set later to start + time.duration(86400)   // exactly one day later
say later                                   // 2024-03-01 23:30:00

set jan to time.date(2024, 1, 31)
say to_text(time.add_months(jan, 1))        // 2024-02-29 00:00:00
say to_text(time.add_years(jan, 1))         // 2025-01-31 00:00:00
say to_text(time.add_days(jan, 1))          // 2024-02-01 00:00:00
say to_text(time.add_hours(jan, 24))        // 2024-02-01 00:00:00
say to_text(time.add_minutes(jan, 60))      // 2024-01-31 01:00:00
say to_text(time.add_seconds(jan, 1))       // 2024-01-31 00:00:01
```

`time.date(year, month, day)` makes a date at midnight, and
`time.datetime(year, month, day, hour, minute, second)` makes one at the stated
time. Both read whole numbers and refuse a component that is not a real part of
the calendar (`2024-02-30`, month `13`, hour `24`) with a catchable runtime
error naming the builtin. `time.duration(seconds)` makes a duration from a
number of seconds; the number may be negative or fractional (to millisecond
precision).

The operators are defined on these values:

| Expression | Answer |
|---|---|
| `date < date`, `date <= date`, `date > date`, `date >= date` | `yes` or `no` |
| `date is date` | `yes` when the two readings are identical |
| `date - date` | a duration, negative when the left date is earlier |
| `date + duration`, `duration + date` | the date moved by that span |
| `date - duration` | the date moved back by that span |
| `duration + duration`, `duration - duration` | a duration |
| `duration < duration`, and the other orderings | `yes` or `no` |

A date or a duration compared with a number is a **runtime error**, not a
coercion, whether the comparison is an ordering or `is`/`is not`:
`time.date(2024, 1, 1) < 5` and `time.date(2024, 1, 1) is 5` both name the two
kinds they mixed, and `try … catch error of Runtime` can catch either. Adding a
date to a date, or subtracting a date from a duration, is refused the same way.

The components of a date are read as properties: `year`, `month`, `day`, `hour`,
`minute`, `second`, `nanosecond`, and `weekday` (Monday is `1`, Sunday is `7`). The components
of a duration are `days`, `hours`, `minutes`, `seconds` (the remainder inside
the last day, hour and minute), `total_seconds`, and `nanoseconds`. A negative
span carries its sign in each component, so `time.duration(-1.5).seconds` is
`-1` and its `nanoseconds` is `-500000000`; the components sum to
`total_seconds`. An unknown property answers `nothing`, as a missing record
field does.

Calendar arithmetic is `time.add_years`, `time.add_months`, `time.add_days`,
`time.add_hours`, `time.add_minutes` and `time.add_seconds`; each takes a date
and a whole number, and a negative number moves the date backwards. Years and
months are calendar units, not fixed spans:

- **Month-end overflow clamps to the last day of the target month.**
  `time.add_months(time.date(2024, 1, 31), 1)` is `2024-02-29`; the same call in
  2023 is `2023-02-28`; and `time.add_months(time.date(2024, 3, 31), -1)` is
  `2024-02-29`.
- **29 February plus one year is 28 February.** `time.add_years` clamps the same
  way, so `time.add_years(time.date(2024, 2, 29), 1)` is `2025-02-28`.
- Days, hours, minutes and seconds are fixed spans: one day is always 24 hours
  and one hour is always 60 minutes. A move that leaves the range of dates the
  implementation can represent is a runtime error naming the builtin.

**Timezone stance.** A date is *timezone-naive*: it has no zone, no offset and
no daylight-saving rule. The components are the same reading everywhere, so
`2024-03-10` is not a 23-hour day and `2024-11-03` is not a 25-hour day
— adding 24 hours always lands on the same clock time on the next calendar
day. A zone-free text is read as UTC by `time.parse` and `time.unix`; an
explicit offset in `time.parse` is applied to the reading.

The runtime embeds 117 common IANA timezone names so programs can ask for zone rules without carrying them by hand. Each zone carries its standard offset and its
current or recent DST rule family; the table is a documented subset of tzdata rather than the full historical database. Pre-1970 offsets, rare historical rule changes,
Africa/Casablanca's Ramadan UTC+0 suspension (Casablanca is modelled as fixed UTC+1), Asia/Almaty's pre-March-2024 offset (Almaty is modelled as fixed UTC+5 throughout), and
Europe/Dublin's negative-DST label are simplified. `time.in_zone(instant, "America/New_York")` answers the local wall-clock date an instant (a date, number or ISO text) has in
that zone; `time.format(instant, layout, "Europe/Berlin")` writes that local reading at the zone's offset, including `%z` and `%:z`. The inverse is
`time.to_zone(local_date, "America/New_York")`: it reads a bare wall-clock date (a date value, number or zone-free ISO text) in that zone and answers the corresponding UTC
instant; ISO text carrying an explicit `Z` or `±HH:MM` offset is refused with a catchable `Runtime` error rather than reinterpreted as a wall clock. In a spring-forward gap
(for example `2024-03-10 02:30` in New York) no local time exists and the call is a catchable error naming the zone and the time; in an autumn fall-back hour the earlier
instant is chosen deterministically. `time.offset_seconds(instant, "America/New_York")` answers the offset east of UTC at that instant and
`time.is_dst(instant, "America/New_York")` answers whether daylight saving time is in effect; both accept the instant and zone in either order.
`time.zones()` answers the sorted list of embedded IANA names, starting with `UTC`-style canonicals such as `America/New_York`, `Europe/Berlin`, `Asia/Tokyo` and `UTC`.
An unknown zone name is a catchable `Runtime` error naming the invalid zone.
All timezone lookups validate the zone name before reading the instant, and every refusal is a catchable `Runtime` error;
none of these calls panics, reads host tzdata, or changes behaviour between the tree-walking and bytecode engines.
Both `time.in_zone` and `time.to_zone` accept the date and zone arguments in either order, as do `time.offset_seconds` and `time.is_dst`,
and `time.in_zone` takes an optional third layout string that renders the local reading with its offset.
No timezone call consults the network or the process locale.

`time.parse` accepts these ISO-8601 shapes, and nothing else:

| Input | Example | Answer |
|---|---|---|
| date only | `2024-02-29` | midnight on that day |
| date and time | `2024-02-29T23:59:58` | that clock reading, read as UTC |
| space instead of `T` | `2024-02-29 23:59:58` | the same instant |
| fraction | `2024-02-29T23:59:58.123456789` | the fraction is kept to the nanosecond |
| comma fraction | `2024-02-29T23:59:58,123456789` | the same instant; ISO-8601 allows either mark |
| `Z` zone | `2024-02-29T23:59:58Z` | the same instant |
| offset zone | `2024-01-01T12:00:00+02:00` | `2024-01-01 10:00:00` in UTC |

The year is one or more digits. Four is ISO-8601's ordinary form; one to three
are accepted because the old `time.unix` layout accepted them, and more than
four are accepted because `%Y` writes the expanded year. An optional leading `-`
or `+` is accepted, so the expanded-year forms `%Y` writes (`-10000` and
`+10000`) read back. A timestamp with no zone is read as UTC, the same stance a
date value has.

`time.parse(text, layout)` takes the same `chrono` layout language
`time.format` writes, so a program can read the shape another system emits:
`time.parse("29/02/2024 23:59:58", "%d/%m/%Y %H:%M:%S")` is
`2024-02-29 23:59:58`. The layout may name a date only (midnight is used), a
date and time, or a date and time with a zone; a zone offset is applied exactly
as in the ISO form, and a zone-free layout is read as UTC. Text that does not
match the layout, an empty text, and a layout `chrono` cannot read are
catchable `time.parse` runtime errors naming the builtin, the text and the
layout. The one-argument form is unchanged and remains the strict ISO-8601
surface below.

`time.parse` does not accept, each a catchable runtime error naming the builtin
and the byte position where the text stopped matching: a leap second (`:60`), a
fraction with no digits or more than nine after either decimal mark, a time with
no seconds (`HH:MM`), an offset without minutes, trailing characters, and a day
that does not exist (`30` February, `29` February in a common year). It also
requires two digits for every field, unlike the old `time.unix` layout.
`time.format` refuses a layout `chrono` cannot read the same way. A date can
also be printed with `say` or `to_text`, which writes `YYYY-MM-DD HH:MM:SS` and
appends the fraction when the value holds one.

### regex

```redblue
say regex.match("id=42", "id=([0-9]+)")      // {text: id=42, ...}
say regex.is_match("id=42", "^id")           // yes
say regex.capture("id=42", "id=([0-9]+)", 1) // 42
say regex.replace("id=42", "id=([0-9]+)", "user-$1") // user-42
say regex.split("a1b22c", "[0-9]+")          // [a, b, c]
```

The module binds the `regex` crate named in
[LIBRARIES.md](LIBRARIES.md) § 2; the engine is not written in Redblue.
`regex.match` searches anywhere in the text and answers a match record, or
`nothing` when there is no match. The record is ordinary data: `m.text` is the
whole match, `m.start` and `m.finish` are character positions like `length`
counts, and `m.groups` is a list whose `0` entry is the whole match and whose
`n` entry is capture group `n`. A group that did not participate is `nothing`.
Two match records with the same captures compare equal; there is no identity
behind them.

`regex.replace` substitutes every non-overlapping match and understands `$1`,
`$name` and `${name}` capture references. A reference to a group the pattern
does not have is a catchable `Runtime` failure naming the group, rather than the
empty text a replacement engine would otherwise put there. `regex.split` splits
on a pattern and leaves a text whole when the pattern does not match. An empty
pattern is a valid pattern and matches at position zero.

A pattern that does not compile is a catchable `Runtime` failure carrying the
crate's message; it is never a panic. The `regex` crate is linear-time, so a
pattern that backtracks catastrophically in another engine cannot hang a
Redblue program. `text.split` is unchanged: its separator is still literal, and
`regex.split` is the pattern form.

### matrix

```
set a to matrix.from_lists([[1, 2], [3, 4]])        // a 2x2 matrix
set z to matrix.zeros(2, 3)                          // every element is 0
set o to matrix.ones(2, 3)                           // every element is 1
set i to matrix.identity(2)                          // a 2x2 identity
set shape to matrix.shape(a)                         // [2, 2]
set rows to matrix.to_lists(a)                       // [[1, 2], [3, 4]]
set sum to matrix.add(a, a)                          // elementwise
set difference to matrix.subtract(a, a)              // elementwise
set product to matrix.multiply(a, a)                 // elementwise, not matrix product
set quotient to matrix.divide(a, o)                  // elementwise
set scaled to matrix.scale(a, 0.5)                   // every element times 0.5
set dot to matrix.matmul(a, a)                       // matrix product
set transposed to matrix.transpose(a)                // rows and columns exchanged
set total to matrix.sum(a)                           // 10
set average to matrix.mean(a)                        // 2.5
set smallest to matrix.min(a)                        // 1
set largest to matrix.max(a)                         // 4
set cell to matrix.at(a, 1, 0)                       // 3
set first_row to matrix.row(a, 0)                    // [1, 2]
set first_column to matrix.column(a, 0)              // [1, 3]
set inner to matrix.dot([1, 2, 3], [4, 5, 6])        // 32; dot of two matrices is their Frobenius product
set length to matrix.norm([3, 4])                    // 5; matrix.norm(a) is the Frobenius norm
set rank to matrix.rank(a)                           // 2
set diagonal to matrix.trace(a)                      // 5
set determinant to matrix.det(a)                     // -2
set inverse to matrix.inv(a)                         // a matrix inv(a) with a * inv(a) = identity
set solution to matrix.solve(a, [5, 11])             // [1, 2]; solves a * x = b
set factors to matrix.lu(a)                          // {P, L, U} with P * a = L * U
set factors to matrix.qr(a)                          // {Q, R} with a = Q * R
set factors to matrix.cholesky(matrix.from_lists([[4, 0], [0, 9]])) // L with L * L^T = a
set factors to matrix.svd(a)                         // {U, S, V, Vt} with a = U * S * V^T
set values to matrix.eigvals(matrix.from_lists([[2, 0], [0, 3]])) // [2, 3]
```

The `matrix` module is a **binding to the `ndarray` crate**, in the sense
[LIBRARIES.md](LIBRARIES.md) § 2 requires: a dense numeric kernel is native work,
and an interpreted loop over a matrix would be slower by orders of magnitude. It
is not a matrix implementation written in Redblue.

A matrix is an ordinary object named `matrix` with three fields: `rows`, `cols`
and row-major `data`. It is not a new `Value` variant, so it prints and compares
as data without changing the language's value kinds. `matrix.to_lists` is the
explicit conversion back to nested Redblue lists, and `matrix.from_lists` builds
a matrix from them. Every row must have the same length; a ragged list is a
catchable `Runtime` failure naming the row that differs.

**Promotion rule.** Every element is an `f64`, because every Redblue number is an
`f64`. An integer-looking value is promoted to `f64` on the way in, and it is
never truncated on the way out: `matrix.scale(matrix.from_lists([[1, 2]]), 0.5)`
is `[[0.5, 1]]`, not `[[0, 0]]`. No operation has an integer mode. A value past
`2^53` loses the bits `f64` cannot hold, exactly as the same literal does outside
a matrix. A result that is not finite is refused with a catchable `Runtime`
failure rather than stored as `NaN` or infinity, so an overflowing product cannot
enter a program as a value no comparison can settle.

`matrix.add`, `matrix.subtract`, `matrix.multiply` and `matrix.divide` are
elementwise and require **exactly equal shapes**. There is no broadcasting: a
`1x1` matrix added to a `1x2` matrix is a failure naming both shapes, not a
silent expansion. `matrix.matmul` is the matrix product and requires the left
column count to equal the right row count; a mismatch names both shapes. A zero
divisor in `matrix.divide` is refused by name.

Empty and zero-dimension matrices are defined rather than special cases.
`matrix.zeros(0, 0)` has shape `[0, 0]`, `matrix.to_lists` of it is `[]`, and
`matrix.sum` of it is `0`. A `2x0` matrix times a `0x3` matrix is a `2x3` matrix
of zeros. `matrix.mean`, `matrix.min` and `matrix.max` of an empty matrix have no
answer and are catchable failures naming the empty matrix. `matrix.mean` and
`matrix.sum` use compensated summation, and when a sum would overflow they
scale every element by an exact power of two before summing, so a large finite
mean or sum stays finite and a residual left by cancellation is not lost.

`matrix.at`, `matrix.row` and `matrix.column` index a matrix; `m[row]` is the
same row as `matrix.row(m, row)`. A fractional, negative or out-of-range index is
a catchable `Runtime` failure naming the index and the bound, never a panic.
Dimensions are whole numbers of at least zero, and a matrix whose element count
would exceed the module's limit is refused before it is allocated. A
`matrix.matmul` also has a work limit, because the element ceiling bounds
storage and not arithmetic: a product is refused before the kernel starts when
it would need more than 500,000,000 scalar multiply-adds. The refusal is a
catchable `Runtime` failure naming both shapes and the limit, so a program
cannot turn a small amount of source into an unbounded native loop. A product of
two `1,000 by 1,000` matrices is past that limit (it needs a billion
multiply-adds); a `700 by 700` product is under it.

**Linear algebra.** `matrix.dot` takes two equal-length vectors and answers
their dot product, or two matrices of the same shape and answers the sum of
elementwise products. `matrix.norm` is the Euclidean length of a vector or the
Frobenius norm of a matrix, computed with scaling so extreme finite entries do
not overflow. `matrix.rank` counts independent rows by Gaussian elimination,
`matrix.trace` sums the diagonal of a square matrix, and `matrix.det` answers
the determinant of a square matrix by multiplying its elimination pivots and
answering `0` only for an exact zero pivot. `matrix.trace`, `matrix.det`,
`matrix.inv`, `matrix.solve`, `matrix.lu` and `matrix.eigvals` require a square
matrix and refuse other shapes; `matrix.inv` and `matrix.solve` refuse singularity rather than infinity or `NaN`.

`matrix.inv(a)` answers the inverse of a non-singular square matrix.
`matrix.solve(a, b)` solves `a * x = b`: when `b` is a list of `n` numbers the
answer is a list of `n` numbers, and when `b` is an `n`-by-`m` matrix the answer
is an `n`-by-`m` matrix. A right-hand side whose row count does not match the
left side, or that is neither a matrix nor a list, is refused by name.
Singularity is an exact zero pivot: a tiny but non-zero pivot is solved
normally, while a non-finite elimination or solution value is refused by name
with a catchable `Runtime` error. `matrix.inv` estimates `n^3 + n^3`
multiply-adds and `matrix.solve` estimates `n^3 + n^2 * m` against the same
500,000,000 limit.

`matrix.lu(a)` answers the record `{P, L, U}` of a partial-pivoted
factorization with `P * a = L * U`, `L` unit lower-triangular and `U`
upper-triangular. `matrix.qr(a)` answers `{Q, R}` with `a = Q * R` and `Q`
having orthonormal columns; `R` is upper-triangular (or upper-trapezoidal for a
wide matrix). `matrix.cholesky(a)` requires a symmetric positive-definite square
matrix and answers the lower-triangular factor `L` with `L * L^T = a`; the
matrix value also answers the properties `.L` (the factor itself) and `.U`
(`L^T`), computed from its data rather than stored as extra fields, and a
non-symmetric or non-positive-definite matrix is refused by name.
`matrix.svd(a)` answers `{U, S, V, Vt}` in thin form, with `U` holding
orthonormal columns and `S` diagonal singular values sorted descending,
`Vt = V^T`, and `a = U * S * V^T`. `matrix.eigvals(a)` answers the real
eigenvalues of a square matrix in ascending order, using Jacobi rotations for a
symmetric matrix and a shifted QR iteration on the Hessenberg form otherwise; a
matrix with complex eigenvalues or an unconverged run is refused with a
catchable `Runtime` error naming the operation. Each decomposition checks its
estimated work, including sweep/iteration bounds, against the same 500,000,000
multiply-add limit as `matrix.matmul`; a non-finite result is refused, not stored.

### tui

The `tui` module renders terminal dashboards without reading a real terminal.
Every function is a pure function of its arguments, so the same call writes the
same characters on `rb run` and `rb vm`, and no test waits on a keypress.

```redblue
say tui.frame("Status", 12, 4)
say tui.hsplit(tui.frame("L", 5, 3), tui.frame("R", 5, 3), 1)
say tui.vsplit("top", "bottom")
say tui.gauge(0.5, 10)
say tui.list(["one", "two"], 1)
say tui.select(["one", "two"], 0, "down")
say tui.poll_key([])
```

`tui.frame(title, width, height)` draws a box of `width` display columns and `height`
rows; both are whole numbers from 2 to 1024, a title with a line break is refused, and a
title wider than the interior is truncated by display columns. Double-width CJK and emoji
glyphs count as two, so the border stays aligned. `tui.hsplit(left, right, gap)` places
two rendered blocks side by side, padding the shorter one; `gap` is a whole number from
0 to 1024, and `tui.vsplit(top, bottom)` stacks them. A split past 4 MiB of rendered
output is refused. `tui.gauge(ratio, width)` draws a bar for a ratio from 0 to 1
inclusive, with a width from 1 to 1024. `tui.list(options, selected)` marks the selected
option with `> ` and requires at least one one-line text option and an in-range index.
`tui.select(options, selected, key)` also requires one-line text options and answers the
index after `up`/`down`/`home`/`end` (or `k`/`j`), wrapping at the ends, and leaves it
alone for any other key. `tui.poll_key(events)` is the non-blocking poll that answers
the first queued key text, or `nothing` when empty. Negative or fractional dimensions, a
gauge ratio outside 0..1, an empty option list, an out-of-range index, a split past the
output ceiling and a non-text event are catchable `RuntimeError`s naming the function.

### window

The `window` module provides a deterministic headless RGBA8 pixel surface and a
non-blocking, program-supplied synthetic input event queue. It creates no OS-level
window and reads no OS input devices in this build. It is opt-in like `ffi`: every
`window.*` call is refused with a
catchable `PermissionError` unless `rb run` was started with `--allow-window`, and
`--allow-window` takes no path. The capability is checked before arguments, so a
denied call with missing arguments still reports the missing grant.

```redblue
try
    set win to window.open("Demo", 64, 64)
    window.fill(win, [0, 0, 0, 255])
    window.present(win, window.pixels(win))
    say window.size(win)
    window.push_event(win, {kind: "resize", width: 32, height: 32})
    say window.poll_event(win)
    window.close(win)
    say window.backend()
catch error problem
    say "window needs --allow-window"
end
```

`window.open(title, width, height)` answers an opaque window handle record
owning a zero-filled RGBA8 surface. `title` is text of at most 256 bytes; `width` and `height`
are whole numbers from 1 to 4096, and a surface over 16 MiB is refused before
allocation. A program may hold at most 64 live windows, and the live surfaces of
one program together may not exceed 64 MiB; an `window.open` or `resize` event
that would push the total past that budget is refused with a catchable `Runtime`
error naming the limit. Handles carry a kind, an id
and an opaque per-open serial token drawn from the random source and carried as an
object whose internal name is never printed, so a handle's display is the stable
`{kind: window, id: <id>, token: <object>}`. The registry authenticates the token by
its allocation identity — the exact object instance `window.open` minted — rather
than by comparing its internal name, so even a separately constructed object spelling
that name cannot forge a handle; a forged record, a record of another kind, a window
closed with `window.close`, and a handle reused after close are all catchable
`Runtime` failures naming the call. `window.close` releases the window and its
surface and answers `nothing`.

The surface is row-major RGBA8 — four bytes per pixel, red, green, blue, alpha,
with the top-left pixel first — matching the `rbos` framebuffer layout.
`window.size(handle)` answers `{width, height}`. `window.pixels(handle)` copies the
current surface into a list of whole numbers from 0 to 255, refusing a surface larger
than 262144 bytes with a catchable `RuntimeError` naming `window.pixels` and the limit
rather than materialising one list value per byte, and
`window.present(handle, pixels)` replaces the whole surface with a list of exactly
`width * height * 4` such bytes. `window.fill(handle, rgba)` fills every pixel with a
four-entry RGBA list; a wrong list length or a byte outside 0..255 is refused.
`window.backend()` answers
`{backend: "headless", surface: "rgba8", parity: "rbos-framebuffer", gpu: yes/no}`,
so a UI can target the deterministic headless framebuffer on Linux, Windows and test
hosts without branching.

`window.push_event(handle, event)` validates and queues one input event; `event` is a
record whose `kind` is `key_down` or `key_up` (with a non-empty text `key` of at most 64
bytes), `pointer_move`, `pointer_down` or `pointer_up` (with whole-number `x` and `y`
coordinates from -1000000 to 1000000, plus a non-empty text `button` of at most 32
bytes for the button events), or `resize` (with whole-number `width` and `height` in
the same 1..4096 and 16 MiB limits as `window.open`). A `resize` updates the window's
size and reallocates its surface, copying the overlapping top-left pixels and zeroing
the rest. A malformed event is rejected by naming `window.push_event` and the field.
Each window's queue holds at most 1024 events; pushing past that is refused until
`window.poll_event(handle)` drains events. `window.poll_event(handle)` never blocks:
it answers the oldest queued event record (with its normalised fields) or `nothing`
when the queue is empty.

### files path sys

```redblue
set took_it to files.create_exclusive(lock_path)        // yes, or no if it exists
files.create_exclusive(lock_path, "pid 45")             // atomic create with content
set locked to files.try_lock(lock_path)                 // the lock-file spelling
set real to path.realpath(records_path)                 // absolute, symlinks followed
set target to path.readlink(link_path)                  // what the symbolic link names
set aliased to path.same_file(records_path, link_path)  // yes when both name one file
set info to path.lstat(link_path)                       // {kind, size, is_symlink}
sys.exit(status)                                        // stop with a process status
```

## Iteration and memoisation

### Iteration helpers

The helpers below take lists and answer lists. None of them is lazy: Redblue has
no iterator value, so there is nothing for a lazy helper to hand back, and each
one builds and returns a new list when it is called. The table says so per
helper because on a list-valued language that has to be written down rather
than assumed.

| Helper | Answer | Lazy? |
|---|---|---|
| `chain(a, b, ...)` | materialises a list of every argument list's items in the order given; no lists is the empty list | materialises |
| `zip(a, b, ...)` | materialises `[a-item, b-item, ...]` rows, one item from each list; it takes at least two lists and **stops at the shorter** input, never padding with `nothing` | materialises |
| `enumerate(xs)` | materialises `[index, item]` pairs with indexes from zero | materialises |
| `product(a, b)` | materialises every `[a-item, b-item]` combination, first input outermost | materialises |
| `groupby(xs)` | materialises `{key, items}` records, in first-appearance order, grouping equal keys together | materialises |
| `take(xs, n)` | materialises the first `n` items; `n` below zero is empty and past the end is the whole list; a positive fractional `n` is refused | materialises |
| `skip(xs, n)` | materialises the list without its first `n` items, bounded the same way; a positive fractional `n` is refused | materialises |

```redblue
set both to chain([1, 2], [3])                  // [1, 2, 3]
set pairs to zip([1, 2], ["a", "b"])            // [[1, a], [2, b]]
set rows to zip([1, 2], ["a", "b"], [yes, no])  // [[1, a, yes], [2, b, no]]
set indexed to enumerate(["a", "b"])            // [[0, a], [1, b]]
set grid to product([1, 2], ["a"])              // [[1, a], [2, a]]
set buckets to groupby([2, 1, 2])               // [{key: 2, items: [2, 2]}, {key: 1, items: [1]}]
set first to take([1, 2, 3], 2)                 // [1, 2]
set rest to skip([1, 2, 3], 2)                  // [3]
```

`groupby` compares keys with Redblue equality, so two equal lists or records
share a group. Its groups are ordered by where their key first appeared, not by
the key's value, so `groupby([2, 1, 2])` lists the `2` group first. A keyed
lookup finds a group, so the work grows with the input rather than comparing
every item with every earlier key.

`product` materialises at most 1,000,000 pairs in one call. A call whose answer
would be longer is refused with a resource-limit failure instead of trying to
build it: the step budget charges a builtin call once, so it cannot be the guard
for a result whose length is the product of its two inputs.

### Memoisation

A function declaration may be decorated with an LRU cache:

```redblue
lru_cache(128) to fib(n)
    if n < 2 then
        give back n
    end
    give back fib(n - 1) + fib(n - 2)
end
```

The capacity is a whole number of at least one and may be omitted, in which case
it is 128. A call whose arguments equal an earlier call's arguments answers from
the cache without running the body; a miss runs the body and records its answer.
A function value among the arguments is matched by identity rather than by the
language's `is`: two declarations can produce functions with the same name,
parameters and captures but different bodies, and neither may answer from the
other's entry. The same rule reaches a function nested in a list or a record.
When the cache is full, the least recently used entry is evicted. Only successful
answers are recorded, so a failed call is tried again. The cache belongs to the
function value the declaration produces, not to one spelling of calling it or to
its name: a direct call and an element of `map` all consult the same memory and
answer a hit without running the body. The decorator is written on a plain `to`
declaration, a `to can` declaration, or an `async to` declaration, inside an
object or on its own; a
decorated method's memory belongs to the method value, just as a decorated
function's belongs to the function value, and it is cleared with the run like
every other cache. A method-shaped call reaches a cache when the value it calls
was produced by a decorated declaration or method. Two closures produced by two executions of one
declaration, or two same-named declarations in different scopes, have separate
memories, and neither answers for the other. A declaration that replaces the
binding of a name drops the memory of the function value it replaced.
`lru_cache` is not a reserved word: it is recognised only in front of a `to`
declaration, including `to can`, and a variable of that name still works.

---

## Packages, package versions and language versions

A package's own version and the version of the Redblue language that runs it
are independent numbers with different reasons to move.

- A package's `version` says what release of *that package* it is. Fixing a bug
  in a package changes this number and changes nothing about the language.
- The *language version* says which release of Redblue can run the package.
  Adding syntax, changing a rule, or removing a form changes the language
  version and changes nothing about any package's own version.

A package therefore does not encode the language version in its own version
number, and does not mirror the language's version. It declares the range of
language versions it supports in its manifest:

```text
name report
version 1.4.2
language 0.2.0 to 0.4.0
dependency MathUtils =1.0.0
```

`language <low> to <high>` is inclusive at both ends: a package declaring
`0.2.0 to 0.4.0` runs on `0.2.0` and on `0.4.0`, and is refused on `0.1.9` or
`0.4.1`. Both the package version and the language version are numbers of the
same `major.minor.patch` shape, but they are never compared with each other. A
component is written without leading zeros: `1.0.0`, not `01.0.0`. Such a
component is refused rather than normalized, so a version always reads back as
the author wrote it. This applies to every version the manifest reader accepts,
not only to the endpoints of `language`: a manifest that already says
`version 01.0.0` or pins `dependency X =01.0.0` is now refused where an earlier
compiler normalized it to `1.0.0`. Rewrite those components without the leading
zero; that older spelling is intentionally invalidated. A directory under
`modules/<name>/` that is version-shaped but has a leading-zero component is
reported as malformed rather than silently treated as unpublished when no valid
version answers the requirement.

The field is optional. A manifest written before `language` existed keeps
resolving, which is what makes the addition backwards compatible; the resolver
refuses only a package that declared a range and is outside it. `rb new` writes
the running compiler's language version as both ends of the range in a fresh
manifest, so a new package starts out stating the language it needs instead of
leaving the reader to infer it. The program's
own manifest is checked before its first statement runs, whether or not it has
an `import`: an out-of-range program is refused before any of its `say`,
`files.write` or other side effects, and before any other failure can hide the
language refusal. That refusal is a `Runtime` error naming the package, the
package's version, the range it declared, and the language version running it.

When a program runs, every module manifest is checked at the `import` that
settles it, so a module's range is its own, not the importing program's, and
because that check happens at the import, a `try` around that import can catch
the failure. A read-only pass that only asks which names an import binds does
not enforce a module's range: it runs before the program, where a failure could
not be caught by the program's own `try`. The ordering is deliberate — the
program is refused first, then its imports as they execute — and both engines
use it.

A host that embeds the resolver and calls `resolve`, `resolve_in` or
`resolve_without_writing` directly asks for the whole dependency graph up front.
Those calls validate every module's range while they resolve, so their refusal
comes before any program runs and cannot be caught by a `try`. That eager
validation is the resolver API's own contract, not the path `rb run` takes;
a running program uses the per-import check above.

A malformed line elsewhere in the manifest does not hide the language refusal:
the `language` line is read on its own, so the package is still refused for its
range rather than for the typo. When no usable `language` line is present the
malformed file is reported instead — by the analyzer at the import that found
it, by the analyzer's pre-analysis check when a zero-import program has no
import at which to report it, or by the bytecode engine's pre-run check.

`rb version` prints the compiler's release; the language version is the version
of the language it implements, and a package states the latter in its manifest.

---

## Grammar

See [GRAMMAR.md](GRAMMAR.md) for the complete EBNF grammar specification.

---

## Appendix: Keywords Reference

| Keyword | Description |
|---------|-------------|
| set | Declare/assign variable |
| to | Assignment or function declaration |
| is | Comparison |
| nothing | Null value |
| yes/no | Boolean literals |
| if/then/else/end | Conditional statements |
| unless | Negative condition |
| for/each/in/from/times | Loop constructs |
| while/repeat/until | Loop constructs |
| break/skip | Loop control |
| return/give back | Function return |
| might fail | Error-prone operation |
| constant | Declare a name that may not be rebound |
| module/import/export/public/private/as | Module system and member visibility |
| and/or/not | Logical operators |
| mod | Remainder |
| try/catch/finally | Error handling |
| object/has/can | Object declarations, properties, methods |
| this/extends | Reference to the receiver; inheritance |
| say/print | Output |
| test/expect | Test blocks |

A word that is not on this list is an ordinary identifier, including `are`,
`ask`, `async`, `done`, `new`, `parallel`, `that`, `wait` and `when`. They were
reserved by the lexer with no rule anywhere in the parser to read them, which
made them unusable as names as well as unimplemented; they are identifiers again.
`when` and `parallel` are contextual statement words, `async` opens an `async to`
declaration, and `spawn`/`await` are contextual expression prefixes; all stay
ordinary names outside those shapes. Legacy async/parallel forms are not part
of the language. `until` is reserved and belongs to the `while`/`repeat` forms above.
`takes`, `called`, `either`, `neither`, `every`, `error`, `number`,
`text`, `list` and `record` have never been reserved and are ordinary
identifiers too. `needs` and `guarantees` are contextual clause keywords of a
callable body only — see "Function Contracts".

---

*This specification is a draft. Implementation details may change before v1.0.*

---

## REPL Themes

The REPL's colour is chosen by a named theme. A theme holds one colour parameter
for every `Paint` role — prompt, heading, result, error, dim, the three brand
roles, keyword, string, number, comment, builtin and operator — so changing the
palette never means editing a paint call. The one exception is `none`, the
explicit no-colour theme: it deliberately holds no parameters and paints every
role with nothing.

`rb` ships nine themes:

| Theme | Purpose |
|---|---|
| `:theme dark` | The default palette, chosen for a dark terminal background. |
| `:theme light` | Dark inks and no faint white, for a light terminal background. |
| `:theme none` | No colour at all; byte-identical to running with colour disabled. |
| `:theme monokai` | A vibrant high-contrast Monokai palette. |
| `:theme dracula` | The cool purple Dracula palette. |
| `:theme nord` | The arctic blue Nord palette. |
| `:theme solarized-dark` | The precise Solarized palette for dark terminals. |
| `:theme gruvbox` | The warm retro Gruvbox palette. |
| `:theme sunset` | A warm dusk palette of orange, pink and gold. |

`:themes` renders a live swatch card: every shipped theme appears with its name,
description, and a row of colour-block swatches and labelled samples for every
role, drawn through the real colour painter so it reflects the palette rather
than repeating it. `:theme <name>` switches the session immediately: the next
line printed already uses the new palette, with no restart.

```text
:themes
:theme monokai
:theme dracula
:theme nord
:theme solarized-dark
:theme gruvbox
:theme sunset
:theme light
:theme none
```

Theme names are matched case-insensitively and with surrounding whitespace
ignored, because they are typed by a human. An unknown name is an error that
lists the available themes and, when a name is close, suggests the nearest one;
it does not silently keep the old one. Switching to `none` (or choosing a name
that does not exist) leaves the session usable — the following programs still
run and print normally.

Colour detection is unchanged: `REDBLUE_COLOR=always|never|auto` overrides it,
`NO_COLOR` disables colour, and otherwise stdout being a terminal decides. A
theme only chooses colours when colour is enabled.

---

## File Extensions

- **`.rbl`** (canonical): Recommended extension for all new Redblue source files, packages, applications, OS modules, and test suites. Avoids OS/editor/GitHub Linguist collisions with Ruby (`.rb`).
- **`.redblue`** (explicit): Supported unambiguous extension for standalone scripts and configurations.
- **`.rb`** (legacy compatibility): Continues to be accepted by `rb` (`run`, `compile`, `disasm`, `test`, `bundle`, and module resolution) for backwards compatibility with existing corpora and scripts.

### Member visibility (`public` / `private`)

A `to` declaration in a module may carry `private` or `public`. A declaration
with no modifier is `public`, so a module written before the modifier keeps the
surface it always had.

```redblue
module PaymentProcessor
    private to secret_rounding(amount)
        give back amount
    end

    public to process_payment(amount)
        give back secret_rounding(amount)
    end

    export all
end

import PaymentProcessor
set ok to PaymentProcessor.process_payment(10)
// PaymentProcessor.secret_rounding(10)  -> AnalyzerError:
// Module 'PaymentProcessor' member 'secret_rounding' is private
```

The rules:

- A `private` declaration is the module's own: its other functions call it by
  its bare name, and no importer reaches it.
- `export all` publishes only the declarations not marked `private`. An
  `export` list naming a `private` declaration is refused with
  `Module 'M' exports 'x', which is private`.
- Calling a `private` member of an imported module file from outside is refused
  by the analyzer and, if the program is run without the analyzer, by both VMs,
  as `Module 'M' member 'x' is private`. A `private` member of a `module … end`
  declaration is never published: a dotted call to it is refused by the
  analyzer as `Module 'M' member 'x' is private` and, if the program is run
  without the analyzer, by both VMs as `Module 'M' has no function 'x'`.
- The modifier marks a `to` declaration only. `private set`, `private constant`
  and two modifiers on one declaration (`public private to f()`) are
  `ParserError`s naming the offending word.
- A top-level `private to` or `public to` is accepted in any file because a
  bare file is indistinguishable from a module until another program imports
  it. In a standalone script that nothing imports the modifier is inert: the
  declaration remains callable inside its own file, and there is no external
  surface for it to hide. Inside an object body, a function body or any other
  non-module block the modifier is still a `ParserError`.
