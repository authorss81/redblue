# Redblue

[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.70+-dea584.svg?logo=rust)](https://www.rust-lang.org)
[![CI](https://github.com/authorss81/redblue/actions/workflows/ci.yml/badge.svg)](https://github.com/authorss81/redblue/actions/workflows/ci.yml)

**Redblue** is a programming language designed to be as readable as plain English. Write code that reads like natural sentences while maintaining the power of modern programming languages.

```redblue
try
    say 1 / 0
catch
    say "recovered"
end

test "division by zero is caught, not fatal"
    set caught to no
    try
        say 1 / 0
    catch
        set caught to yes
    end
    expect caught to be yes
end
```

Errors are values you catch. Tests live beside the code and must assert something that can fail. That is the whole philosophy in fifteen lines.

## What it can do

**Readable control flow.** No braces, no semicolons — blocks close with `end`:

```redblue
set total to 0
for each n in [1, 2, 3]
    if n is 2 then
        skip
    end
    set total to total + n
end
say total
```

**Errors that don't lie.** Every error carries a source span, failures are catchable, and a bare `catch` runs even with no name binding:

```redblue
set empty to []
try
    set x to empty[0]
catch err
    say err
end
```

**Testing built in, not bolted on.** Test blocks use `expect ... to be ...`, and the calls `expect(actual, expected)` and `assert(actual, expected)` assert the same thing, and every test must be able to fail:

```redblue
test "empty list index is an error"
    set empty to []
    try
        set x to empty[0]
    catch error
        set caught to yes
    end
    expect caught to be yes
end
```

**Values that behave.** Numbers are 64-bit floats and always finite — `1 / 0` is a clean runtime error, never infinity. Text is fully Unicode. Records keep insertion order. Objects support inheritance and method dispatch, closures capture lexically.

**Two engines that must agree.** Programs run on the tree-walking interpreter or compile to versioned bytecode (`.rbc`). A differential harness runs 370 programs on both and compares outcomes — if the engines ever disagree, it's a bug, and there's a test proving it.

**Errors you can read.** Every error names its kind and points at the line:

```
Error: AnalyzerError: Unknown variable 'y'
  --> err.rb:2:1
2 | say y
  | ^
```

## Quick Start

### Build

```bash
git clone https://github.com/authorss81/redblue.git
cd redblue
cargo build --release
# the binary is at ./target/release/rb
```

**The binary is not on your PATH after building.** `cargo build` puts it in
`target/release/`, and `rb` alone will not be found. Either invoke it by path:

```bash
./target/release/rb          # Linux / macOS
.\target\release\rb.exe      # Windows
```

or add the directory to your PATH once:

```bash
# Linux / macOS — quote the path, it contains spaces in a default checkout
export PATH="$HOME/3D Objects/a/rb/redblue/target/release:$PATH"
```

```bash
# Windows PowerShell
$env:PATH += ";$env:USERPROFILE\3D Objects\a\rb\redblue\target\release"
```

Then `rb`, `rb help` and so on work from any directory.

```bash
# Run a file (canonical .rbl; .redblue and legacy .rb also supported)
rb run hello.rbl

# `rb run` uses the tiered bytecode VM by default. Its instructions carry the
# failing statement's source line and column, so runtime errors report the same
# exact position as the tree-walking interpreter
# (as do frontend lexer/parser/analyzer errors). `--interpreter` selects the
# tree-walking fallback.
rb run --interpreter hello.rbl

# Run with a specific standard library profile (core or the default full)
rb run --profile core hello.rbl
rb run --profile=core hello.rbl

# Start REPL
rb

# Format code
rb format hello.rbl

# Lint code
rb lint hello.rbl

# Run tests (discovers *_test.rbl, *_test.redblue, and *_test.rb)
rb test

# Compile to bytecode, inspect it, run it on the VM
rb compile hello.rbl
rb dis hello.rbc
rb vm hello.rbc
```

### Examples

```redblue
// variables.rb
set name to "Alice"
set age to 30
set fruits to ["apple", "banana", "orange"]

say name
say age
say fruits
```

```redblue
// loops.rb
for each number from 1 to 5
    say number
end

set items to ["a", "b", "c"]
for each item in items
    say item
end
```

```redblue
// files.rb
import files

files.write("output.txt", "Hello from Redblue!")
set content to files.read("output.txt")
say content
```

## Language at a glance

| Form | Meaning |
|---|---|
| `set x to <expr>` | assignment |
| `say <expr>` | print |
| `if … then … else … end` | conditional |
| `for each x in <list> … end` | iteration |
| `for each i from A to B … end` | range loop |
| `while … end`, `repeat … until …` | loops |
| `break` / `skip` | leave / skip one iteration |
| `unless … then … end` | negated conditional |
| `x is 5`, `x is not 5` | equality (also `==`, `!=`) |
| `x is greater than 4` | comparison (also `<`, `<=`, `>`, `>=`) |
| `a and b`, `a or b`, `not x` | logic |
| `list[0]` | indexing (out of bounds is a clean error) |
| `7 mod 3` | remainder |
| `to name(params) … end` | function declaration |
| `to (x) … end` | function literal |
| `object Name … has x … to f() … end` | object with fields and methods |
| `Child extends Parent` | inheritance |
| `test "name" … end` | test block |
| `expect a to be b` | assertion |
| `try … catch [err] … finally … end` | catchable errors |
| `import Mod`, `import a, b as c` | modules |
| `constant PI to 3.14159` | module-level constant |

Full grammar: [`docs/GRAMMAR.md`](docs/GRAMMAR.md). Design rationale: [`PHILOSOPHY.md`](PHILOSOPHY.md). Specification: [`SPEC.md`](SPEC.md). Library policy — what is written in Redblue, what is a Rust binding, and what is not built: [`LIBRARIES.md`](LIBRARIES.md).

## Standard Library

Before adding a module or builtin, read [`LIBRARIES.md`](LIBRARIES.md): it is the
standing decision on whether a capability is written in Redblue, bound to a Rust
crate, or not built at all.

### Files and Path
```
files.read(path)      // Read file as text
files.write(path, content)
files.append(path, content)
files.exists(path)   // Check if file exists
files.lines(path)    // Read as list of lines
files.open_lines(path)   // Open a streaming line reader, holding one line at a time
files.next_line(handle)  // The next line, or nothing at end of file
files.close(handle)      // Release the reader and its file handle
files.delete(path)
files.copy(from, to)     // Copy a file
files.rename(from, to)   // Rename it, or move it
files.create_exclusive(path)         // Create only if absent: yes, or no if it exists
files.create_exclusive(path, content) // The same, writing the content atomically
files.try_lock(path)     // Take an atomic lock file: yes if this call owns it

path.join("data", "records.rb")   // join with the platform's separator
path.parent("data/records.rb")    // "data", or nothing for a root
path.filename("data/records.rb")  // "records.rb"; a trailing separator is ignored
path.stem("data/records.rb")      // "records"
path.extension("data/records.rb") // "rb"
path.is_absolute("data")          // no
path.resolve("data")              // an absolute path with . and .. removed
path.normalize("data/./records.rb") // clean it, but keep it relative
path.list("data")                 // sorted entry names; [] for an empty directory
path.realpath("data/link.rb")     // absolute path with every symlink followed
path.readlink("data/link.rb")     // the target a symbolic link names
path.same_file("data/a.rb", "data/b.rb") // yes when both name one file
path.lstat("data/link.rb")        // {kind, size, is_symlink}, without following the link
```

The files functions and `bytes.write` accept either a text path or a path value, so
`files.read(path.join("data", "records.rb"))` and
`files.read("data/records.rb")` are the same call. `path.join` uses the
platform's separator and lets an absolute part replace what came before it.
`path.normalize` removes `.` and `..` and repeated separators while keeping a
relative path relative, which is what a program wants when it has built a path
and only needs to clean it. The WebAssembly playground has no working directory,
so `path.resolve` is refused
there with an `IoError` naming the platform; run the native `rb` binary to
resolve a path.

### Bytes
```
bytes.from_text(text)        // Text to a list of byte values (0 to 255)
bytes.text(bytes)            // A byte list back to text
bytes.write(path, bytes)     // Write a byte list to a file
bytes.create(size)           // A byte list of `size` zeros (at most 1048576)
bytes.read_u8(b, off)        // One byte; the read_u16/32/64_le/be calls below
bytes.read_u16_le(b, off)    // 2 bytes, low byte first, as a whole number
bytes.read_u16_be(b, off)    // 2 bytes, high byte first
bytes.read_u32_le(b, off)    // 4 bytes, low byte first
bytes.read_u32_be(b, off)    // 4 bytes, high byte first
bytes.read_u64_le(b, off)    // 8 bytes, low byte first
bytes.read_u64_be(b, off)    // 8 bytes, high byte first
bytes.write_u8(b, off, v)    // A new list with one byte set
bytes.write_u16_le(b, off, v) // 2 bytes, low byte first
bytes.write_u16_be(b, off, v) // 2 bytes, high byte first
bytes.write_u32_le(b, off, v) // 4 bytes, low byte first
bytes.write_u32_be(b, off, v) // 4 bytes, high byte first
bytes.write_u64_le(b, off, v) // 8 bytes, low byte first
bytes.write_u64_be(b, off, v) // 8 bytes, high byte first
```
A write takes a value that fits the width and answers a new list with the word's
bytes replaced; the `u64` ceiling is 18446744073709549568 (the largest whole
number an `f64` holds below 2^64), and an offset past the end or a too-wide
value is refused rather than wrapped.

### Base64, Hex, Hash and UUID
```
base64.encode(bytes)     // Standard base64 with canonical = padding
base64.decode(text)      // A byte list; padded or unpadded input
hex.encode(bytes)        // Lowercase hexadecimal text
hex.decode(text)         // A byte list
hash.sha256(text or bytes) // Lowercase SHA-256 digest
hash.sha512(text or bytes) // Lowercase SHA-512 digest
uuid.generate()          // A new random version-4 UUID, canonical lowercase
uuid.parse(text)         // Canonical lowercase; accepts hyphenated, simple, braced and urn:uuid: forms
```
A decoder never skips bad input: `hex.decode` and `base64.decode` raise a
catchable `Runtime` failure naming the offending position. `hex.encode` and
`base64.encode` take a text or a byte list; the decoders answer a byte list.
`uuid.parse` raises on a text that is not a UUID, and `hash.sha256` /
`hash.sha512` raise on an input that is not text or a byte list.

### Collections
```
collections.counter(items)                // {counts: [[key, count], ...], missing: 0}
collections.count(counter, key)           // the count, or the counter's missing value
collections.most_common(counter)          // [[key, count], ...], most common first
collections.defaultdict(factory)          // {entries: [], factory}
collections.get(dict, key)                // {value, dict}; a missing key is added
collections.put(dict, key, value)         // the dict with the key set
collections.deque()                       // an empty deque
collections.deque(items)                  // a deque of the items
collections.push_left(deque, value)       // add at the front
collections.push_right(deque, value)      // add at the back
collections.pop_left(deque)               // {value, deque}, or nothing at the front
collections.pop_right(deque)              // {value, deque}, or nothing at the back
length(deque)                             // the number of items the deque holds
collections.namedtuple(names, values)     // a record with those named fields
collections.field(record, name)           // the field; a missing field is an error
```

A counter counts equal values of any kind in one pass and keeps first-appearance
order; `collections.count` answers zero for a key it has never seen.
A defaultdict's factory is a value copied into each missing key, and `get`
answers `{value, dict}` so the updated dictionary is the one to bind. The writer
is `put` because `set` is a keyword. A deque pushes and pops at both ends and
answers `{value, deque}` from a pop; its stack trees keep traversal depth
logarithmic, so a large deque never becomes one nested record per item. A named
tuple is a record, and `collections.field` refuses a missing name rather than
answering `nothing` the way a record property does.

### Time
```
time.now()             // Get current timestamp
time.sleep(seconds) // Sleep for N seconds
time.format(timestamp_or_date, "format")
time.parse("YYYY-MM-DDTHH:MM:SS+HH:MM")         // ISO-8601 text to a date
time.parse("29/02/2024", "%d/%m/%Y")            // text in a chosen layout
time.unix("YYYY-MM-DD HH:MM:SS")
time.from_unix(seconds)                        // Seconds to a date, read as UTC
time.date(year, month, day)                    // A date at midnight
time.datetime(year, month, day, hour, minute, second)
time.duration(seconds)                         // A signed span of time
time.add_years(date, years)                    // Calendar arithmetic
time.add_months(date, months)                  // Clamps at month end
time.add_days(date, days)                      // Fixed 24-hour days
time.add_hours(date, hours)
time.add_minutes(date, minutes)
time.add_seconds(date, seconds)
// dates compare with < <= > >=, subtract to a duration, and add a duration
time.monotonic_ns()                    // Nanoseconds from a fixed monotonic origin (f64-exact to 2^53 ns, ~104 days)
time.elapsed_ms()                      // Milliseconds from that origin (or from a reading)
time.in_zone(instant, "America/New_York")   // Local wall-clock date in an IANA zone
time.to_zone(local_date, "America/New_York") // Wall time read in that zone, as UTC
time.offset_seconds(instant, "America/New_York") // Seconds east of UTC
time.is_dst(instant, "America/New_York")    // Whether daylight saving time is active
time.zones()                           // Sorted list of embedded IANA zone names
```

### Sys
```
sys.argv()             // Arguments after the program path (empty outside `rb run`)
sys.parse(declaration) // Parse those arguments into a record of typed flags
sys.parse(declaration, arguments)
sys.exit(code)         // Stop the program with a process status
```

### Network
```
network.get(url)     // HTTP GET
network.post(url, body)
```

### FFI
```
ffi.open(path)                          // needs rb run --allow-ffi
ffi.symbol(library, name)               // a C identifier in that library
ffi.call(symbol, signature, arguments)  // a C signature, e.g. "int(char*, int)"
ffi.close(handle)                       // using a closed handle is a clean error
```
The native bridge is opt-in: without `--allow-ffi` every `ffi.*` call is a
`PermissionError`, and `--allow-ffi` takes no path. Handles are opaque records
that cannot be forged or reused after `ffi.close`, and `ffi.call` type-checks the
signature and every argument before it refuses: this build validates a
declaration and does not yet marshal the native call.

### JSON, CSV, TOML, YAML and XML
```
json.parse(text)     // Parse JSON to record
json.stringify(value)
json.parse_lines(text)      // one JSON value per line -> list
json.stringify_lines(list)  // a list -> one JSON value per line
json.open_lines(path)       // streaming JSON Lines reader handle
json.next_item(handle)      // next JSON value, or nothing at end of file
json.close(handle)          // release the JSON reader
csv.parse(text)     // Parse CSV to list of lists
csv.stringify(rows) // Write rows, quoting commas, quotes, newlines and space
csv.open_stream(path)       // streaming CSV reader handle
csv.next_row(handle)        // next row, or nothing at end of file
csv.close(handle)           // release the CSV reader
toml.parse(text)    // the documented TOML subset -> record
toml.stringify(record)      // record -> sorted TOML document
yaml.parse(text)            // safe YAML subset -> value
yaml.stringify(value)       // value -> block-style YAML with sorted keys
xml.parse(text)             // XML document -> element record
xml.stringify(element)      // element record -> XML with sorted attributes
```

### Zip and Tar
```
zip.write(path, files)  // files is a record of names to text or byte lists
zip.read(path)          // the same record, text when the bytes are UTF-8
tar.write(path, files)
tar.read(path)
```

### Math
```
PI, E                          // Constants, not module members: no math.PI
math.abs(x), math.floor(x), math.ceil(x)
math.round(x), math.sqrt(x), math.pow(x, y)
math.sin(x), math.cos(x), math.tan(x)
math.log(x), math.exp(x)
math.mean(xs), math.median(xs), math.mode(xs)
math.variance(xs), math.standard_deviation(xs)
math.percentile(xs, p), math.correlation(xs, ys)
math.covariance(xs, ys), math.spearman(xs, ys)
math.z_scores(xs), math.linear_regression(xs, ys)
// every one of them is also spelled flat: abs(x), sqrt(x), mean(xs), ...
// math.random is not implemented, and there is no math.random
```

### Decimal
```
decimal.from_text("19.99")     // exact base-10 text; max 18 places after the point
decimal.from_number(19.99)     // the number's shortest round-tripping text
decimal.to_text(d)             // the exact decimal text
decimal.to_number(d)           // an f64, lossy when d is finer than an f64 holds
decimal.sum(xs)                // add a list of decimals exactly; [] is decimal zero
decimal.sub(a, b), decimal.mul(a, b), decimal.div(a, b), decimal.rem(a, b)
decimal.abs(d), decimal.neg(d), decimal.cmp(a, b)
decimal.min(a, b), decimal.max(a, b)
decimal.round(d, places, mode) // half_even, half_up, half_down, down, up, floor, ceil
decimal.floor(d), decimal.ceil(d)
decimal.quantize(d, places, mode)     // fixed scale; above 18 uses BigInt precision
decimal.div_with_mode(a, b, mode)     // division with an explicit tie rule
abs(d), floor(d), ceil(d), round(d)   // stay decimal; round ties away from zero
```

A decimal never mixes implicitly with a `number`: `decimal.from_text("0.1") + 0.2`
is a runtime error naming both kinds. Convert with `decimal.from_number` or
`decimal.to_number` when that is what the program means. A `number` is exact only
to 2^53; use a decimal for money and fractional amounts, and a bigint for
integers past that boundary.

### BigInt
```
bigint.from_text("9007199254740993")  // exact arbitrary-precision integer text
bigint.from_number(42)                // converts a finite whole number
bigint.to_text(n)                     // exact signed decimal text
bigint.to_number(n)                   // an f64, lossy past 2^53; refuses overflow
bigint.abs(n)                         // the same bigint without its sign
```

A bigint is an exact arbitrary-precision signed integer used explicitly for
arithmetic past the `2^53` precision boundary of a `number`. `+`, `-`, `*`,
`/`, `%`, unary `-`, equality and ordering are exact on bigints; arithmetic
with a whole finite number promotes that number to a bigint, while a fractional
number is refused with a catchable runtime error. Division and modulo truncate
toward zero and refuse a zero divisor. `abs`, `floor`, `ceil` and `round` keep
a bigint a bigint. Values are capped at 9,000 decimal digits, and an operation or parse past that limit raises a catchable limit error instead of exhausting the host.

### Text
```
text.uppercase("text"), text.lowercase("text"), text.trim("text")
text.split("text", by), text.join(list, by)
text.contains("text", sub)
text.starts_with("text", prefix), text.ends_with("text", suffix)
text.replace("text", from, to)
text.length("text")      // characters, not bytes: text.length("héllo") is 5
text.wrap("text", width) // a list of lines no longer than width; whitespace runs become one space
text.diff(old, new)      // a standard unified diff; empty when the texts are equal
text.dedent("text")      // remove the common leading whitespace
text.template("Hi <<name>>!", {name: "Ada"})  // "Hi Ada!"; <<<< writes a literal <<
text.pad("x", 3, "-")    // "x--"
text.align("x", 5, "right")  // "    x"; left, right or center
text.slice("a1b22c", 1, 2)  // "1b"; a start and a length, both in characters
text.index_of("a1b22c", "b")  // 2; nothing when the needle is absent
text.last_index_of("a1b22c", "b")  // 2; nothing when the needle is absent
text.count("banana", "a")  // 3 non-overlapping occurrences; 0 when absent
text.graphemes("e\u0301")  // ["e\u0301"]; extended grapheme clusters, not scalars
text.grapheme_count("e\u0301")  // 1; a flag or ZWJ emoji cluster counts as one
// slice, index_of, last_index_of and count count Unicode characters, not bytes,
// so text.slice("héllo", 1, 2) is "él". An empty needle is a catchable error.
// These six are module members only, like wrap; a bare `slice` is not a builtin.
// length and text.slice still count scalars; graphemes and grapheme_count count
// extended grapheme clusters, so the two measurements stay separate.
// uppercase, lowercase, trim, split, join, contains, starts_with, ends_with,
// replace and length are also spelled flat.
```

### Console
```
say "Hello"                      // print with a newline
print "Hello"                    // print without one
console.log("Hello")             // `say` under its module spelling
console.error("Could not read")  // diagnostics go to stderr
console.clear()                  // clear the screen
set name to input("Your name? ")  // read one line from the terminal
```

### Logging
```
logging.set_level("info")          // debug, info, warn, error or off; default off
logging.level()                    // the current threshold
logging.set_timestamps(no)         // deterministic records without a timestamp
logging.set_destination("app.log") // a file path, or "stderr" / "stdout"
logging.debug("looking up a row")
logging.info("read 12 rows")
logging.warn("the cache is cold")
logging.error("the file does not exist")
logging.reset()                    // threshold off, stderr, timestamps on
```

The default threshold is `off`, so a library can call `logging.info` without
changing its caller's output. Records go to stderr unless a file or stdout is
chosen, carry a level and a message, and carry a UTC timestamp unless
timestamps are turned off for deterministic output.

### List
```
list.map(xs, to (x) give back x * 2)  // every member, through a function
list.length([1, 2, 3])                 // 3
list.filter(xs, to (x) give back x > 1 end)  // keep what the predicate accepts
list.reduce([1, 2, 3], to (a, b) give back a + b end, 0)  // fold, with a start
list.sort([3, 1, 2])                   // [1, 2, 3], stably
list.reverse([1, 2, 3])                // [3, 2, 1]
list.zip([1, 2], ["a", "b"])           // [[1, a], [2, b]]
list.enumerate(["a", "b"])             // [[0, a], [1, b]]
length(xs), push(xs, x)                // flat list builtins
append("xs", x)                        // grows the list bound to xs; answers nothing
pop(xs), shift(xs)                     // last / first item; the list is unchanged
keys({b: 2, a: 1})                     // ["b", "a"], in insertion order
values({b: 2, a: 1})                   // [2, 1], in insertion order
```

`pop` answers the last item and `shift` the first, and neither removes it: the
list is copy-on-write, so `xs` is the same list after the call. An empty list
has no item to read and is refused by name with `the list is empty`, as is a
value that is not a list. An item that is itself `nothing` is still an item:
`pop([nothing])` and `shift([nothing])` answer `nothing` rather than a refusal.

`append` is the one list call that takes a name rather than a list: the first
argument is the text name of a binding, `append("xs", 1)` grows the list bound to
`xs` at its end, and the call answers `nothing` rather than a new list. A name
that is unbound, or bound to something other than a list, is refused by name.

`keys(record)` and `values(record)` enumerate a record's fields in insertion
order, so a record from `json.parse` can be read back field by field. Both answer
a list; an empty record answers `[]`, and `length(keys(r))` counts the fields.
A value that is not a record is refused by name and by the type it was handed.
`length` itself still answers only a list or text, not a record.

#### Type checks and conversion
```
is_number(x), is_text(x), is_list(x), is_record(x)  // yes or no for any value
to_text(x)             // any value in its usual text form; "" stays empty
to_number("3.5")       // 3.5; " 3 " is 3; "x" is refused by name
to_list("a b")         // ["a", "b"]; to_list("ab") is ["ab"]; [] stays a list
```

`is_record` answers `yes` for a record (`{a: 1}`) and `no` for an object such as
`collections.deque()` or `path.join("a", "b")`; `type_of` names the difference.
`to_number` requires a text and names the text it cannot read, including the
empty text and a text past the finite `number` range. A fraction stays a
fraction, so `to_number("3.5")` is `3.5`, and scientific notation is read too:
`to_number("2.5e3")` is `2500`. A leading plus is read as well, so
`to_number("+3")` is `3`, but a text with anything left over after the number is
refused whole: `to_number("3x")` names `'3x'` rather than answering `3`, and a
whitespace-only text is refused the same way. `to_list` splits text on any
whitespace — spaces, tabs and newlines — so `to_list("a b")` is `["a", "b"]`, a
single word (even one character) is a one-element list, and an empty text is the
empty list; a list is answered unchanged and any other kind is refused. The
predicates never coerce: `is_number("1")` is `no` because the value is text, and
`is_text(1)` is `no` for the same reason.

#### Weak references
```
weak(value)        // non-owning handle; does not keep the target alive
upgrade(w)         // the target value, or nothing once it has been freed
is_alive(w)        // yes or no, whether the target still has an owner
```

`weak` breaks parent/child cycles by construction: a child holding
`weak(parent)` lets both reclaim as soon as no strong binding remains, without
waiting for the trial-deletion collector. `upgrade` returns the target while it
is alive and `nothing` after the last strong owner drops. `weak` refuses inline
scalars, and `upgrade`/`is_alive` refuse any non-weak value, with a clean
runtime error naming the builtin.

### Regex
```
regex.match(text, pattern)             // a match record, or nothing
regex.is_match(text, pattern)          // yes/no, searching anywhere
regex.capture(text, pattern, group)    // a captured text, or nothing
regex.replace(text, pattern, "user-$1")// every match, with capture references
regex.split(text, pattern)             // the text between matches
// text.split keeps its literal separator; regex.split is the pattern form.
```

### Matrix
```
matrix.from_lists([[1, 2], [3, 4]])  // a 2x2 matrix; rows must be rectangular
matrix.zeros(2, 3)                    // every element is 0
matrix.ones(2, 3)                     // every element is 1
matrix.identity(2)                    // a 2x2 identity
matrix.shape(a)                       // [rows, columns]
matrix.to_lists(a)                    // the rows as nested lists
matrix.add(a, b)                      // elementwise; equal shapes required
matrix.subtract(a, b)                 // elementwise; equal shapes required
matrix.multiply(a, b)                 // elementwise; equal shapes required
matrix.divide(a, b)                   // elementwise; a zero divisor is refused
matrix.scale(a, 0.5)                  // every element times 0.5
matrix.matmul(a, b)                   // matrix product; inner dimensions must match
matrix.transpose(a)                   // rows and columns exchanged
matrix.sum(a)                         // the sum; an empty matrix sums to 0
matrix.mean(a)                        // the mean; an empty matrix is refused
matrix.min(a)                         // the smallest element
matrix.max(a)                         // the largest element
matrix.at(a, 1, 0)                    // one element
matrix.row(a, 0)                      // one row as a list
matrix.column(a, 0)                   // one column as a list
matrix.dot(u, v)                      // vector dot product; matrix.dot(a, b) is the Frobenius product
matrix.norm(v)                        // Euclidean norm; matrix.norm(a) is the Frobenius norm
matrix.rank(a)                        // number of independent rows
matrix.trace(a)                       // sum of the diagonal
matrix.det(a)                         // determinant
matrix.inv(a)                         // inverse of a non-singular square matrix
matrix.solve(a, b)                    // solve a * x = b; b and the answer are a list or a matrix
matrix.lu(a)                          // {P, L, U} with P * a = L * U
matrix.qr(a)                          // {Q, R} with a = Q * R
matrix.cholesky(a)                    // lower L with L * L^T = a; also answers .L and .U
matrix.svd(a)                         // {U, S, V, Vt} with a = U * S * V^T
matrix.eigvals(a)                     // sorted real eigenvalues of a square matrix
```

`matrix` is a binding to the `ndarray` crate, not an implementation in Redblue.
Every element is an `f64`, so integers are promoted on the way in and never
truncated on the way out; a result that is not finite is refused rather than
stored as `NaN` or infinity. Elementwise operations require exactly equal shapes
and never broadcast. `matrix.at`, `matrix.row` and `matrix.column` refuse a
fractional, negative or out-of-range index. A `0x0` matrix is defined: its sum is
`0`, its rows are `[]`, and its mean, minimum and maximum are refused because an
empty matrix has none. `matrix.solve`, `matrix.inv`, `matrix.lu`, `matrix.qr`,
`matrix.cholesky`, `matrix.svd` and `matrix.eigvals` provide linear algebra:
solving `a * x = b`, inversion, LU/QR/Cholesky/SVD factorizations and sorted
real eigenvalues. `matrix.inv` and `matrix.solve` refuse singular inputs,
`matrix.cholesky` refuses non-positive-definite inputs, and `matrix.lu`/`matrix.qr`
still factor singular or rank-deficient matrices, and `matrix.qr`/`matrix.svd`
accept rectangular matrices. Square-only operations (`matrix.trace`,
`matrix.det`, `matrix.inv`, `matrix.solve`, `matrix.lu`, `matrix.cholesky` and
`matrix.eigvals`) refuse non-square inputs, `matrix.eigvals` refuses
complex-eigenvalue and unconverged inputs, and every decomposition refuses
inputs past the work limit; each is a catchable runtime error naming the
operation.

### TUI
```
tui.frame(title, width, height)   // A box of the given width and height
tui.hsplit(left, right, gap)      // Two blocks side by side
tui.vsplit(top, bottom)           // Two blocks stacked
tui.gauge(ratio, width)           // A progress bar for a ratio from 0 to 1
tui.list(options, selected)       // Options with the selected one marked
tui.select(options, selected, key)// The selected index after up/down/home/end (or k/j)
tui.poll_key(events)              // The next queued key, or nothing when empty
```

`tui` renders deterministic text and never reads a real terminal: every call is
a pure function of its arguments, so a dashboard looks the same on `rb run` and
`rb vm`. Dimensions are whole numbers (2..1024 for a frame, 1..1024 for a
gauge), a gauge ratio is between 0 and 1 inclusive, and an option list must be
non-empty with an in-range selection. An `hsplit` gap is a whole number from 0
to 1024. Widths are measured in display columns, so a double-width glyph counts
as two, and a split that would render more than 4 MiB is refused. A bad argument
is a catchable `RuntimeError` naming the function.

### Window
```
window.open(title, width, height)      // needs rb run --allow-window
window.close(handle)                   // release the window and its surface
window.size(handle)                    // {width, height}
window.present(handle, pixels)         // copy a full RGBA8 frame onto the surface
window.pixels(handle)                  // the current surface as a byte list
window.fill(handle, rgba)              // fill every pixel with one RGBA colour
window.poll_event(handle)              // oldest queued event, or nothing; never blocks
window.push_event(handle, event)       // queue one validated input event
window.backend()                       // {backend, surface, parity, gpu}
```
The `window` module provides an opt-in deterministic headless RGBA8 pixel surface
with the same row-major layout the `rbos` framebuffer uses, and a non-blocking,
program-supplied synthetic input event queue. It creates no OS-level window and reads
no OS input devices in this build. Without `--allow-window` every call is a catchable
`PermissionError` naming the call and the flag; `--allow-window` takes no path.
`window.open` accepts a title up to 256 bytes and whole-number dimensions from 1 to
4096 whose RGBA surface is at most 16 MiB, answers an opaque handle record that cannot
be forged or reused after `window.close`, and a program holds at most 64 live windows.
The handle's per-open serial token is random and never printed (`say handle` shows
`{kind: window, id: 0, token: <object>}`), and the registry authenticates that token
by its allocation identity rather than by name, so even an object spelling the same
internal name cannot forge a handle. `window.present` requires exactly
`width * height * 4` byte values from 0 to 255; `window.fill` takes four RGBA bytes.
`window.pixels` turns each surface byte into a list value, so it refuses a surface
larger than 262144 bytes with a runtime error rather than materialising millions of
values. `window.push_event` accepts `key_down`/`key_up` (`key`), `pointer_move`,
`pointer_down`/`pointer_up` (`x`, `y` and `button` for button events), and `resize`
(`width`, `height`, reallocating the surface while preserving the top-left overlap).
A window queues at most 1024 events; `window.poll_event` drains them oldest-first and
answers `nothing` when empty. The headless backend reports `parity: "rbos-framebuffer"`
so UI code behaves identically on Linux, Windows and headless test hosts.

## Project Structure

```
redblue/
├── src/
│   ├── lib.rs           # Main library
│   ├── main.rs          # CLI entry
│   ├── lexer.rs         # Tokenizer
│   ├── parser.rs        # AST builder
│   ├── analyzer.rs      # Semantic analysis
│   ├── interpreter.rs   # Tree-walking interpreter
│   ├── bytecode/        # Bytecode format, compiler, disassembler, VM
│   ├── stdlib.rs        # Standard library
│   ├── formatter.rs     # Code formatter
│   ├── linter.rs        # Code linter
│   ├── lsp.rs           # Language server
│   ├── repl/            # REPL
│   └── testing/         # Test harness
├── tests/               # Rust + Redblue test suites
├── corpus/              # Differential-test programs
├── examples/            # Example programs
├── modules/             # Importable modules
└── tooling/vscode/      # Editor extension (highlighting)
```

## Development

```bash
# Build
cargo build

# Run tests
cargo test

# Format code
cargo fmt

# Lint
cargo clippy
```

## Status & Verification

- [x] **Core language**: Lexer, recursive-descent parser, semantic analyzer, tree-walking interpreter.
- [x] **Bytecode Compiler & Virtual Machine**: Deterministic bytecode compilation (`rb compile`), bytecode chunk format v10 with integrity checks, disassembler (`rb dis`), and standalone VM (`rb vm`).
- [x] **Extensive Verification Suite**: **3,061+ tests** passing across 86 test binaries with 0 failures, 0 ignored tests, and zero clippy warnings.
- [x] **Differential Dual-Engine Testing**: Automated differential test harness verifying that the tree-walking interpreter and bytecode VM produce identical outputs and error diagnostics across 370+ test programs.
- [x] **Standard Library**: Native & bound modules including `files`, `time`, `network`, `json`, `csv`, `math`, `text`, `list` (with `sort`, `reverse`, `zip`, `enumerate`, `filter`, `reduce`), `matrix` (`ndarray` binding), `regex`, and `logging`.
- [x] **Developer Tooling**: Formatter (`rb format`), linter (`rb lint`), project scaffolding (`rb new`), directory-aware test runner (`rb test`).
- [x] **Self-Hosting Bootstrap**: 4-stage self-hosting compiler (`bootstrap/compiler.rbl`) verifying byte-identical bytecode fixed points (`stage1.rbc == stage2.rbc`).
- [ ] **Package Management & Ecosystem**: Hermetic package registry and index (`authorss81/rb-pkg`).
- [ ] **IDE & Language Server Protocol**: Standalone LSP daemon and editor extensions (`authorss81/rb-ide`).

## Philosophy & Strategic Niche: The Auditable Language for the AI Era

Redblue is engineered around a core principle: **code should read like natural, unambiguous English**.

### Why English-Like Syntax in the Era of AI?
The rise of autonomous AI coding agents has transformed software engineering. Writing code is increasingly fast and cheap; the primary bottleneck is **human verification and auditability**.

When automated systems or AI agents generate code for **tax calculation, banking rules, insurance claims, medical protocols, legal compliance, or smart contracts**, domain experts (auditors, risk officers, compliance attorneys, doctors) must be able to read and verify the logic without deciphering cryptic symbols or language quirks.

Redblue serves as an **executable specification**:
- **Dual Syntax Flexibility**: Developers can use universal mathematical operators (`+`, `-`, `*`, `/`, `>`, `<`, `>=`, `<=`, `==`, `!=`) for dense arithmetic expressions, while using readable English words (`if ... then ... else ... end`, `give back`, `for each`) for control flow and architecture.
- **Explicit Block Scoping**: Like Ruby, Lua, and Julia, Redblue uses explicit `end` keywords rather than fragile significant whitespace. This guarantees deterministic parsing over network streams, LLM token streams, and copy-paste refactorings.
- **Fail-Safe Determinism**: No implicit type coercion, no `NaN`/infinity edge-case surprises (e.g. `1 / 0` is always a catchable runtime error), and complete Unicode fidelity.

## License

MIT License - see [LICENSE](LICENSE)

---

*Code should read like English prose.*

## REPL themes

The REPL ships nine colour themes: `dark` (the default for dark terminals),
`light` (dark inks for a light terminal), `none` (no colour, byte-identical to
running with colour off), plus the vibrant presets `monokai`, `dracula`, `nord`,
`solarized-dark`, `gruvbox` and `sunset`. Use `:themes` to see a live swatch
card for every theme — colour-block samples for each role — and `:theme <name>`
to switch at runtime; the next line printed uses the new palette, with no
restart.

```text
:themes
:theme dark
:theme light
:theme none
:theme monokai
:theme dracula
:theme nord
:theme solarized-dark
:theme gruvbox
:theme sunset
```

Theme names are case-insensitive and ignore surrounding whitespace. An unknown
name is reported with the themes that do exist (and a suggestion when the typo
is close), and switching to `none` or mistyping a name leaves the session
usable.

---

## File Extensions

Redblue's canonical extension is **`.rbl`** (unambiguous across GitHub Linguist, editors, and OS file associations even when Ruby is installed); **`.redblue`** (explicit) and legacy **`.rb`** remain fully supported by `rb`.
