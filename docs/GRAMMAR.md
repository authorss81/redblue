# Redblue Grammar Specification

## Version 1.0 - EBNF Notation

### Notation

```
// Comments start with //
KEYWORD   - uppercase keywords
'text'    - literal text
[ x ]     - optional (0 or 1)
{ x }     - repetition (0 or more)
( x | y ) - choice (x or y)
x y       - sequence (x followed by y)
```

---

## 1. Lexical Structure

### 1.1 Whitespace and Comments

```
whitespace    = { ' ' | '\t' | '\n' | '\r' }
comment       = '//' { any_character_except_newline } newline
newline       = '\n' | '\r' | '\r\n'
```

### 1.2 Identifiers

```
identifier    = ( letter | '_' ) { letter | digit | '_' }
letter        = 'a'..'z' | 'A'..'Z' | unicode_letter
digit         = '0'..'9'
last_value    = '$_'
```

**Note:** Identifiers can contain Unicode letters (e.g., `nom`, `名前`, `имя`)

The exact two characters `$_` are the session's last value and lex as one
identifier. `$` is not otherwise an identifier character, and only the exact
`$_` is a name: a longer run such as `$_foo` is not a new spelling.

### 1.3 Keywords (Reserved)

```
keywords = 'set' | 'constant' | 'to' | 'is' | 'nothing' | 'yes' | 'no'
         | 'if' | 'then' | 'else' | 'end' | 'unless'
         | 'for' | 'each' | 'in' | 'from' | 'times' | 'while' | 'repeat'
         | 'until'
         | 'break' | 'skip' | 'return'
         | 'give' 'back'             // `give back <expr>` is one form
         | 'might' 'fail'            // `might fail <call>` is one form
         | 'say' | 'print'
         | 'module' | 'import' | 'export' | 'public' | 'private' | 'as'
         | 'and' | 'or' | 'not' | 'mod'
         | 'try' | 'catch' | 'finally'
         | 'test' | 'expect'
         | 'object' | 'has' | 'can' | 'this' | 'extends'
```

`let`, `fn` and `ret` are **not** keywords and are not in this table: they are
positional statement aliases (§4.2, §4.4, §4.5). Outside the statement shapes
`let <target> =`, `fn <name>` and `ret [expression]` they remain ordinary
identifiers, so a program may still name a variable or function `let`, `fn` or
`ret`.

A word is listed here only while the parser has a rule that reads it. A reserved
word the parser cannot read is not a feature: it cannot be an identifier either,
and the rejection names an internal token kind rather than the word the writer
typed. Nine words — `are`, `ask`, `async`, `done`, `new`, `parallel`, `that`,
`wait`, `when` — were listed and read by nothing; they are identifiers now, so
they are not listed here. `when`, `parallel` and `async` are also contextual
words in the implemented `when_statement`, `parallel_for_statement` and
`async to` declaration (§4.3, §4.8); `spawn`/`await` are contextual expression
prefixes too, and all stay ordinary names elsewhere. The legacy productions
that remain unimplemented keep a **Not implemented** note: §4.8's `async_call` /
`parallel_block` and §7's `object_literal`. `object_literal` is therefore not
an alternative of `primary` in §5.1. The table is checked against
`Lexer::keywords()` by `tests/keyword_reservation_test.rs`, so a word added
here without a parser arm fails the suite rather than shipping.

### 1.4 Literals

```
// Numbers
number_literal     = ['-'] digit { digit } [ '.' digit { digit } ]
                   | ['-'] digit { digit } [ '.' ] [ exponent ]
exponent           = ('e' | 'E') ['+' | '-'] digit { digit }

// Text (Strings)
text_literal       = '"' { any_unicode_character_except_quote | escape } '"'
escape             = '\' ( 'n' | 't' | 'r' | '"' | '\' | 'u' hex_digit hex_digit hex_digit hex_digit )
hex_digit          = digit | 'a'..'f' | 'A'..'F'

// The escape set is closed. A `\` followed by anything else is a LexerError at
// the backslash, and so is a `\` followed by `u` and fewer than four hex digits
// — a short run is not padded out to four, and a fifth digit is ordinary text
// after the escape, so `\u1f600` is `\u1f60` then `0`. A `\` followed by a
// surrogate half is a LexerError too: `\uD83D` names no character of its own.

// Boolean
boolean_literal    = 'yes' | 'no'

// Nothing
nothing_literal   = 'nothing'

// List literal. A list may span lines: a newline is insignificant after the
// opening `[`, after every comma, and before the closing `]`. Anywhere else a
// newline is an error — a newline in the middle of an expression still fails,
// and so does a newline where the comma between two items is missing.
list_literal       = '[' { newline } [ expression { ',' { newline } expression } [ ',' ] { newline } ] ']'

// Record literal. The same three newline positions are accepted: after the
// opening `{`, after every comma, and before the closing `}`. A newline after
// the colon, or where a comma is missing between fields, is still refused with
// a positioned `ParserError`.
record_literal     = '{' { newline } [ property { ',' { newline } property } [ ',' ] { newline } ] '}'
property           = identifier ':' expression
```

### 1.5 Operators

```
// Arithmetic
add_op       = '+'
sub_op       = '-'
mul_op       = '*'
div_op       = '/'
mod_op       = 'mod' | '%'

// Comparison
eq_op        = 'is' | 'is equal to' | '==' | '='
// NOT IMPLEMENTED (partial): the `isnt` spelling is not read; write `is not` or `!=`.
neq_op       = 'is not' | 'isnt' | '!='
lt_op        = 'is less than' | '<'
lte_op       = 'is less than or equal to' | '<='
gt_op        = 'is greater than' | '>'
gte_op       = 'is greater than or equal to' | '>='

// Logical
// NOT IMPLEMENTED (partial): the `&&` spelling is not read; write `and`.
and_op       = 'and' | '&&'
// NOT IMPLEMENTED (partial): the `||` spelling is not read; write `or`.
or_op        = 'or' | '||'
not_op       = 'not' | '!'

// Special operators
in_op        = 'in'
has_op       = 'has'
of_op        = 'of'
to_op        = 'to'
```

---

## 2. Type System

### 2.1 Type Expressions

Gradual annotations are implemented for a small vocabulary: `number`, `text`,
`yes/no`, `nothing`, `anything`, a union `A or B`, `list of <type>`, and a
generic instantiation `name of <type>` (`stack of number`, `pair of text and
number`). They are optional everywhere they are written, and a program that
writes none is unchecked. None of the words is reserved — a type is read only
after a colon has already said a type follows, so `set number to 1` still binds
an ordinary name.

The five productions that read a `type_expression` back — §4.1's annotated
`declaration`, §4.5's `function_decl` and `parameter`, §4.6's `property_decl` —
are implemented: each parses, and the analyzer reports a contradiction it can
see as a spanned `AnalyzerError`. `tests/type_annotation_test.rs` runs each form
and requires the refusals the notes below still claim, and
`tests/generic_type_annotation_test.rs` pins the generic instantiations. The
richer type expressions in the second half of the block (`record of`, `object`,
`function`) are still Not Implemented.

```
// Implemented. `anything` is the gradual unknown — a value whose type the
// analyzer does not know is accepted wherever an annotation is checked — and
// `A or B` is how an optional value is written. Parentheses group a type back
// into one operand, as in `list of (number or text)`.
type_expression  = union_type
union_type       = primitive_type { 'or' primitive_type }
primitive_type   = 'number' | 'text' | 'yes/no' | 'nothing' | 'anything'
                 | list_type | generic_type
                 | '(' type_expression ')'
list_type        = 'list of' primitive_type
// Implemented. A generic instantiation names the type and its arguments. The
// name is any identifier except number, text, anything, list, record, function.
// Arguments are checked pairwise: stack of number is not stack of text, and
// pair of number is not pair of number and text. It is nominal: no concrete
// runtime value inhabits it, so `set s : stack of number to [1, 2]` is an
// analyzer error, while an unannotated expression stays accepted. Each argument
// is a generic_argument, so `and` binds to the outermost generic: `pair of
// stack of number and text` is a pair of a stack of number and the text, and
// `triple of number and stack of text and yes/no` is a triple of number, a
// stack of text and yes/no. A nested instantiation that needs its own `and`
// list or union is grouped in parentheses: `pair of (stack of number and text)
// and text`.
generic_type     = identifier 'of' generic_argument { 'and' generic_argument }
// Implemented. One argument of a generic instantiation. A bare nested
// instantiation takes exactly one argument of its own — the next `and`
// belongs to the enclosing generic — and `list of` reads its element here too,
// so `stack of number or nothing` stays an optional stack.
generic_argument = 'number' | 'text' | 'yes/no' | 'nothing' | 'anything'
                 | 'list of' generic_argument | identifier 'of' generic_argument
                 | '(' type_expression ')'

// NOT IMPLEMENTED. The `record of { … }` type is still refused: the parser
// reads no record type, so it is kept here as the shape a future implementation
// has to match.
record_type      = 'record of' '{' type_field { ',' type_field } '}'
// NOT IMPLEMENTED, for the reason `record_type` gives.
type_field       = identifier ':' type_expression
// NOT IMPLEMENTED: `object Name` and `extends` are not read.
object_type      = 'object' identifier [ 'extends' identifier ]
// NOT IMPLEMENTED: `function` and `to` are not read as a type.
function_type    = 'function' [ type_expression ] 'to' [ type_expression ]
                 | 'function' '(' [ type_expression { ',' type_expression } ] ')' 'to' [ type_expression ]
```

---

## 3. Program Structure

### 3.1 Module

```
module           = 'module' identifier
                   { import_statement }
                   { statement }
                   [ export_statement ]
                   'end'

import_statement = 'import' identifier [ 'as' identifier ] { ',' identifier [ 'as' identifier ] }

export_statement = 'export' identifier { ',' identifier }
                 | 'export' 'all'

// A module declaration's `to` declarations may carry `'public'` or `'private'`
// (§4.5). A declaration with none is public, so every module written before
// the modifier keeps the surface it always had.
```
**Not Implemented:** the parser refuses `import a.b as c` with `ParserError: Dotted imports are not implemented; use 'import name' or 'import name as alias'`. Use `import a` or `import a as b` instead.

### 3.2 Standalone Script
```
script           = { statement }
```

---

## 4. Statements

### 4.1 Declaration Statements

```
// Variable declaration, with an optional gradual annotation: `set x : number to
// 1` declares `x` as a number and `set x to 1` is unchecked. The
// multiple-assignment form below carries no annotation.
declaration      = 'set' identifier [ ':' type_expression ] 'to' expression

// Multiple assignment; the name and value lists have equal length and each name appears once
declaration      = 'set' identifier { ',' identifier } 'to' expression { ',' expression }

// Constant declaration, with the same optional annotation as `set`.
declaration      = 'constant' identifier [ ':' type_expression ] 'to' expression
```

Multiple assignment evaluates every right-hand expression before it binds any
name, so `set x, y to y, x` swaps the two values. The name and value counts must
match, a name may appear only once, and a right-hand side that fails leaves no
name of the statement bound.

A `constant` binds a name of the whole program, so it may be declared once
only — a second declaration of the same name is a runtime error
(`Constant 'NAME' is already declared`) — and no `set` may rebind it
(`Cannot assign to constant 'NAME'`), a module's own `set` bound by an `import`
included. A local of the same name shadows it for the length of its scope.
Reading it before its declaration is an unknown variable, as it is for any name;
a function body declared above the declaration reads it, because a body runs
when it is called.

### 4.2 Assignment Statements

```
// NOT IMPLEMENTED. Assignment is written with `set` (§4.1); a bare `x to 1`,
// `r.a to 1` or `xs[0] to 1` is a parser error.
assignment       = identifier 'to' expression
                 | identifier '.' identifier 'to' expression
                 | identifier '[' expression ']' 'to' expression

// Terse assignment aliases. `let` is not a reserved word (§1.3): it is an
// ordinary identifier everywhere except at the start of these statement
// shapes, where `let <target> =` builds the same statement as `set ... to`.
// `let a, b = x, y` mirrors §4.1's multiple assignment and requires equal
// name and value counts; `let this = value` targets `this` alone and is
// single-valued (`let this, b = …` is refused), and `let obj.field = value` /
// `let this.field = value` mirror property writes. Mixing the two spellings (`let x to 1`, `set x = 1`) is a parser error.
terse_assignment = 'let' identifier '=' expression
                 | 'let' 'this' '=' expression
                 | 'let' identifier ',' identifier { ',' identifier } '=' expression ',' expression { ',' expression }
                 | 'let' identifier '.' identifier '=' expression
                 | 'let' 'this' '.' identifier '=' expression
```

### 4.3 Control Flow Statements

```
// If statement
if_statement     = 'if' expression
                    'then'
                    { statement }
                    { 'else if' expression
                      'then'
                      { statement } }
                    [ 'else'
                      { statement } ]
                    'end'

// `else if` must start on the same line as `else`: that `if` is the next arm of
// the chain and the chain shares one `end`. Written across a newline, the `if`
// is a nested statement in the else body and needs its own `end`.

// When statement (pattern matching). `when` is contextual: it is an ordinary
// identifier outside this statement.
when_statement    = 'when' expression
                    { 'matches' pattern [ 'if' expression ] 'then'
                      { statement } }
                    [ 'otherwise' { statement } ]
                    'end'

// Unless statement
unless_statement = 'unless' expression
                    'then'
                    { statement }
                    'end'

// For loop (iteration)
for_statement    = 'for' 'each' identifier 'in' expression
                    { statement }
                    'end'

// For loop (range)
for_statement    = 'for' 'each' identifier 'from' expression 'to' expression [ 'by' expression ]
                    { statement }
                    'end'

// Repeat loop
repeat_statement = 'repeat' expression 'times'
                    { statement }
                    'end'

// While loop
while_statement  = 'while' expression
                    { statement }
                    'end'

// Repeat until
repeat_until     = 'repeat'
                    { statement }
                    'until' expression
```

The contextual `parallel for each` loop is implemented alongside these loop
forms and documented in `SPEC.md`; its word `parallel` remains an ordinary
identifier outside that statement (it opens the loop only when `for` follows on
the same line). It accepts only the list form, not a numeric range.

The analyzer also rejects effectful calls inside a `parallel for each` body and
inside callbacks passed to `parallel.map`, `parallel.reduce` and
`parallel.for_each`: direct effectful stdlib module calls (including import
aliases), transitively effectful named helpers and callable bindings, and
effectful object methods. A local binder or parameter shadows an effectful name
in the enclosing scope; reading or aliasing a callable is not a call, only invoking it is. Collections run sequentially in item order on the calling VM when the remaining step budget is exhausted or any live fiber exists; see `SPEC.md`.

### 4.4 Jump Statements

```
break_statement  = 'break'
skip_statement   = 'skip'
return_statement = 'return' [ expression ]
                 | 'give back' [ expression ]
                 // Terse alias; `ret` is not a reserved word (§1.3) and stays
                 // an ordinary identifier outside this statement shape.
                 | 'ret' [ expression ]

// Whether a statement-starting `ret` is this return or an expression on the
// ordinary variable `ret` depends on same-line token adjacency:
//   - `ret (` / `ret [` with whitespace between `ret` and the bracket is a
//     return of a parenthesised expression or list literal; `ret(` and `ret[`
//     tight against `ret` are a call or index on the variable `ret`.
//   - `ret -1` / `ret -x` (whitespace before `-`, none between `-` and its
//     operand) is a return of a negated operand; `ret - 1` and `ret-1`
//     subtract from the variable `ret`.
//   - `ret at` followed by an operand start (`ret at[0]`, `ret at(0)`,
//     `ret at - 1`) is an index expression on the variable `ret`; bare
//     `ret at`, `ret at.x` and `ret at + 1` return `at`.
//   - `ret` followed by `.`, `=`, `!=`, a comparison, `is`, `in`, `+`, `*`,
//     `/`, `mod`, `and` or `or` stays an expression statement on `ret`; a
//     newline after `ret` makes it a bare return; any other same-line token
//     starts the returned expression.
```

Neither `break` nor `skip` takes an operand: both act on the innermost loop the
statement is written inside, and end the block they were written in as well as
the loop — a `catch`, `finally`, `test`, `object` or `module` body, or an `unless`
body, inside a loop is inside that loop. With no enclosing loop they are a
runtime error, `'<keyword>' is only valid inside a loop`, which
`try ... catch error` catches; a function body is not inside the loop that called
it, so a `break` in one is refused too. See SPEC.md, "Break and Skip".

### 4.5 Function Declaration

```
// The return annotation is the `':' type_expression` bracket: `to f(a) : number`
// declares what the function gives back, and `to f(a)` is unchecked.
//
// `needs` and `guarantees` are contract clauses, checked at run time — see
// SPEC.md, "Function Contracts". `needs` is written at the head of the body,
// after the parameter list, and `guarantees` at the tail, before `end`; each
// takes one expression and a declaration may write as many of each as it likes.
//
// Both words are contextual, not reserved: they are clause keywords only at
// those two positions and only when the next token starts an expression and the
// word is not a name followed by `(`, `.`, `[`, `at` or `-`, so `guarantees(1)`
// is a call; write a leading minus as `needs 0 - x < 5`.
//
// NOT IMPLEMENTED (partial) in the `gives` clause: `gives` is not a clause
// keyword — it is an ordinary identifier, so `to f(a) gives number` is refused
// by the analyzer.
// `[ 'public' | 'private' ] 'to' ...`: `private to helper()` is reachable
// only inside its module; a declaration with no modifier is public, and
// `public to f()` is the explicit spelling of that default.
function_decl    = [ 'public' | 'private' ] 'to' identifier [ '(' [ parameter { ',' parameter } ] ')' ]
                   [ ':' type_expression ]
                   { 'needs' expression }
                   { statement }
                   { 'guarantees' expression }
                   'end'

// The `:` annotation is implemented: `to f(x : number)` declares the parameter's
// type. NOT IMPLEMENTED (partial) in the `of` form: `to f(x of number)` is
// refused, so `to f(x)` and `to f(x : number)` are what parse today.
parameter        = identifier [ ':' type_expression ]
                 | identifier 'of' type_expression

// Terse function declaration alias. `fn` is not a reserved word (§1.3): it is
// an ordinary identifier everywhere except at the start of `fn name(...)`,
// where it builds the same Function declaration as `to name(...)`.
terse_function_decl = 'fn' identifier [ '(' [ parameter { ',' parameter } ] ')' ]
                      [ ':' type_expression ]
                      { statement }
                      'end'
```

### 4.6 Object Declaration

```
object_decl      = 'object' identifier [ 'extends' identifier ]
                    { property_decl | method_decl }
                    'end'

// `has x : number` annotates the field's type, which the analyzer checks on a
// `default` and on a later `set Object.x`. `has x` and `has x default 1` are the
// unannotated forms; a property with no default is given its value by writing
// to the declaration — see SPEC.md, "Lookup order and shadowing".
property_decl    = 'has' identifier [ ':' type_expression ] [ 'default' expression ]

// The optional `':' type_expression` bracket declares what the method gives
// back: `to bump() : number` and `to can bump() : number` are checked, and an
// unannotated method is unchecked. A parameter annotation is checked at a call
// whose receiver names the object itself (`Box.add(..)`) or `this`; any other
// receiver is the gradual unknown, as SPEC.md "Type Annotations" says.
//
// `needs` and `guarantees` are the same contract clauses a function declares —
// see §4.5 and SPEC.md, "Function Contracts" — checked in the method's frame,
// where `this` is also in scope.
method_decl      = 'to' identifier [ '(' [ parameter { ',' parameter } ] ')' ]
                    [ ':' type_expression ]
                    { 'needs' expression }
                    { statement }
                    { 'guarantees' expression }
                    'end'

method_decl      = 'to' 'can' identifier [ '(' [ parameter { ',' parameter } ] ')' ]
                    [ ':' type_expression ]
                    { 'needs' expression }
                    { statement }
                    { 'guarantees' expression }
                    'end'
```

### 4.7 Try Statement (Error Handling)

```
try_statement    = 'try'
                    { statement }
                    { 'catch' [ identifier [ identifier ]
                                [ 'of' failure_kind
                                  [ identifier ] ] ]
                      { statement } }
                    [ 'finally'
                      { statement } ]
                    'end'

failure_kind     = 'Error' | 'Runtime' | 'Io' | 'Limit'
```

A `catch` names what it caught by naming it, and the name is an `identifier` like
any other — `error` is not a keyword. So `catch e` binds `e`, `catch error` binds
a name spelled `error`, and `catch error e` is the same handler with the name
written after the word, which is read when a second identifier follows `error` on
the same line. A handler may instead match the kind of failure it caught:
`catch error of <failure_kind>` binds the failure and runs its body only for that
kind, and a failure of any other kind is not handled there — it belongs to
whatever is written around the `try`. The list of names is closed; anything else
after `of` is a parse error, as is `of` with no name after it at all, and
`SPEC.md` § "Handling Failures by Kind" says what each name matches. `of` is
read as an ordinary identifier that happens to be spelled `of`, so it is not a
keyword and a program may still bind that name.

The word is matched exactly, the way every other word in the language is: `catch
ERROR err` is a `catch` that binds a name spelled `ERROR`, and `err` is left
behind as an orphan statement. Two things the rule depends on follow from the
name being an ordinary identifier — a `catch error <name>` may bind a name
spelled `error` again (`catch error error` binds `error`), and the binder belongs
to the `catch` body alone, so it is not readable before the `try`, after the
`end`, or in a `finally` beside it. `rb format` writes the canonical `catch
<name>` — or `catch error of <failure_kind> <name>` for a typed handler — and
drops the handler word; the formatted program reads back to the same tree and
handles the same failures.

The `catch` is optional, and a `try` without one is not a handler: the `finally`
is still owed however its region is left — a failure runs it before the failure is
reported on — and the failure is then the enclosing program's to catch, or its
own to stop with. See `SPEC.md`, "Finally".

Two things in that `finally` are not the failure being reported:

- a `finally` that **fails** replaces it — the failure that reaches the enclosing
  `try` is the cleanup's own;
- a `finally` that leaves its region **abruptly** — a `break` or a `skip` — drops
  it, because the region was left by the jump rather than by the failure, so a
  `catch` written around the `try` does not run. See `SPEC.md`, "Finally".

### 4.8 Async Statements

`async to` declares a function whose call starts a task and answers its handle;
`await <task>` waits for that task's result (`§5.3`); `spawn <call>` starts a
call as a task directly (`§5.3`). The three words are contextual, not reserved:
`async`, `spawn` and `await` remain ordinary identifiers outside those
same-line shapes, and `new channel`, `send ... to` and `receive from` carry
the bounded/unbounded channel primitives between tasks. `parallel for each` is
the loop in §4.3. Not implemented: the legacy `async_call` and `parallel_block`
forms below.

```
async_function   = 'async' function_decl

// NOT IMPLEMENTED: legacy declaration form; `async` is not a reserved word.
async_call       = 'async' declaration

// NOT IMPLEMENTED: legacy block form; `parallel` and `done` are ordinary names.
parallel_block   = 'parallel'
                    { declaration 'wait' }
                    'until' 'done'
```

### 4.9 Expression Statement

```
expression_stmt  = expression
```

---

## 5. Expressions

### 5.1 Primary Expressions

```
primary          = identifier
                 | literal
                 | '(' expression ')'
                 | list_literal
                 | record_literal
                 | function_literal
                 | 'length' 'of' additive                  // worded length
```

`length` and `at` are ordinary identifiers. `length 'of'` is the worded form
only as the two words together, and `postfix 'at' additive` is the worded index
only when an operand follows `at` on the same line — otherwise `at` is the name
it has always been.

The operand of both is an **additive** expression (§ 5.5), not a whole
expression. That is what makes `length of xs is 3` and `length(xs) is 3` the same
program rather than one that measures a comparison, and it is the only difference
from the bracketed and called spellings, which take an `expression` because a
closing `]` or `)` already ends them.

### 5.2 Postfix Expressions

```
postfix          = primary
                 | postfix '.' identifier              // property access
                 | postfix '(' [ argument { ',' argument } ] ')'  // function call
                 | postfix '[' expression ']'         // indexing
                 | postfix 'at' additive               // indexing, worded
```

The index of `'at'` is the additive expression that follows it, so `xs at n + 1`
indexes by `n + 1` while `xs at 0 is 10` compares the element with `10` —
`is`, `and` and `or` are looser than the operand and stay outside it. A second
`at` belongs to that index rather than to `xs`, so `xs at 1 at 0` is
`xs at (1 at 0)`: the two spellings of the operator do not agree on associativity,
which is why the precedence table below gives them separate rows. Bind the
intermediate value to step twice (`set row to xs at 1`, then `row at 0`), or write
the bracketed form `xs[1][0]`.

Neither worded form takes its operand from the next line. `xs at` at the end of a
line is the variable `at` (§ 5.1), so the line ends there and the analyzer
refuses it; `length of` at the end of a line is a syntax error where it is
written. The two answers differ because `at` is an ordinary name and `length of`
is not.

### 5.3 Prefix Expressions

```
prefix           = postfix
                 | 'not' prefix
                 | '-' prefix                          // negation
                 | 'await' prefix                      // wait for a task
                 | 'spawn' call                        // start a call as a task
```

### 5.4 Multiplicative Expressions

```
multiplicative   = prefix
                 | multiplicative '*' prefix           // multiply
                 | multiplicative '/' prefix           // divide
                 | multiplicative 'mod' prefix         // modulo (same as '%')
```

### 5.5 Additive Expressions

```
additive         = multiplicative
                 | additive '+' multiplicative         // add
                 | additive '-' multiplicative        // subtract
```

### 5.6 Comparison Expressions

```
comparison       = additive
                 | comparison 'is equal to' additive   // ==
                 | comparison 'is not' additive       // !=
                 | comparison 'is less than' additive // <
                 | comparison 'is greater than' additive // >
                 | comparison 'is less than or equal to' additive // <=
                 | comparison 'is greater than or equal to' additive // >=
                 | comparison 'is in' additive         // in (list membership)
```

### 5.7 Logical AND Expressions

```
logical_and      = comparison
                 | logical_and 'and' comparison
```

### 5.8 Logical OR Expressions

```
logical_or       = logical_and
                 | logical_or 'or' logical_and
```

### 5.9 Conditional Expression (Ternary)

```
// NOT IMPLEMENTED. There is no `? :` operator and no worded conditional
// expression; both forms are refused.
conditional      = logical_or
                 | logical_or '?' expression ':' conditional
                 | logical_or 'if' expression 'else' conditional
```

### 5.10 Assignment Expression

```
// NOT IMPLEMENTED. `x to 2` is not an expression either; assignment is the
// `set` declaration of §4.1.
assignment_expr  = conditional
                 | identifier 'to' assignment_expr    // assignment
```

### 5.11 Expression (Final)

```
expression       = assignment_expr
                | 'might fail' call                  // error propagation
```

`might fail` is two words. Neither half is the guard on its own: `might f()` and
`fail f()` are `ParserError`s, because the pair is the form.

The guarded operand is a **call** — a function call or a method call. A prefix
that took any expression would accept `might fail 1 + 1`, whose right-hand side
cannot fail at all and which would read as though discarding a failure were
something a number could do, so anything that is not a call is a `ParserError`
naming the operand that is not one. `docs/GRAMMAR.md` previously wrote
`'might fail' expression` here, which claimed the general prefix; that was wrong
and is corrected above.

A guarded call is an expression, so it may be an argument, a record value, the
operand of an operator when parenthesized, or a statement of its own:

```redblue
set report to {body: might fail files.read("config.txt")}
say (might fail files.read("config.txt")) is nothing
might fail files.write("output.txt", body)
```

---

## 6. Function Literals

```
function_literal = 'to' [ '(' [ parameter { ',' parameter } ] ')' ] { statement } [ 'end' ]
```

The parameter list is optional, so `to give back 42 end` and `to () give back
42 end` are both literals of no parameters.

The closing `end` is optional only for a body written entirely on the `to`'s own
line — the form `SPEC.md` § First-Class Functions uses, where the end of the
line closes the literal:

```redblue
set double to to (x) give back x * 2
set doubled to list.map([1, 2, 3], to (x) give back x * 2)
```

A body that runs onto a second line needs its `end`; without it the parser
reports a spanned error naming the `end` it wanted rather than reading the rest
of the file as the body.

---

## 7. Object Literals

Not implemented, and `new` is not a reserved word: it is an ordinary identifier,
so `new Person(...)` reads as two identifiers in a row and is a parser error. The
production is kept here as the shape a future implementation has to match;
nothing below parses today. `object_literal` is therefore not an alternative of
`primary` in §5.1. A declaration is its own prototype in the meantime, so the
worked spelling is a write to the declaration — see `SPEC.md`, "Lookup order and
shadowing".

```
object_literal   = 'new' identifier '(' [ argument { ',' argument } ] ')'
```

---

## 8. Precedence Table (Lowest to Highest)

| Precedence | Operator(s) | Associativity |
|------------|-------------|---------------|
| 1 | `or` | Left |
| 2 | `and` | Left |
| 3 | `is`, `is not`, `is in` | Left |
| 4 | `<`, `<=`, `>`, `>=` | Left |
| 5 | `+`, `-` | Left |
| 6 | `*`, `/`, `mod`, `%` | Left |
| 7 | `not`, unary `-` | Right |
| 8 | `length of` | — (primary, operand is an additive) |
| 9 | property access, call, index `xs[...]` | Left |
| 10 | worded index `xs at ...` | Right — the operand is an additive, so a second `at` belongs to the first: `xs at 1 at 0` is `xs at (1 at 0)`. See § 5.2 |

---

## 9. Syntax Examples

### Hello World
```redblue
say "Hello, World!"
```

### Variable Declaration
```redblue
set name to "Alice"
set age to 30
set items to [1, 2, 3]
```

### If Statement
```redblue
if age is greater than 18 then
    say "You can vote"
else
    say "Too young to vote"
end
```

### For Loop
```redblue
for each i from 1 to 10
    say i
end
```

### Function
```redblue
to add(a, b)
    give back a + b
end

set result to add(1, 2)
```

### Object
```redblue
object Person
    has name
    has age
    
    to introduce()
        say "I'm {this.name}"
    end
end

set Person.name to "Bob"
Person.introduce()
```

### Try/Catch
```redblue
try
    set data to might fail files.read("config.txt")
    say data
catch error
    say "Failed to read file: {error message}"
end
```

---

## 10. Grammar Files

This grammar will be implemented using:
- **Lexer**: Custom tokenizer or Logos/Lark
- **Parser**: Recursive descent or Lark parser generator
- **Validator**: Semantic analysis after parsing

---

*Grammar v1.0 - March 2026*
