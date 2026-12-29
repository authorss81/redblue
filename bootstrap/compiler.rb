// bootstrap/compiler.rb — bootstrap stage S2.
//
// `rb compile` is stage 1: `src/lexer.rs` -> `src/parser.rs` ->
// `src/bytecode/codegen.rs` -> `Chunk::encode`. This file is stage 2: the same
// four stages, written in Redblue, so that a Redblue program can produce a
// `.rbc`.
//
//     rb run bootstrap/compiler.rb <input.rb> <output.rbc>
//
// The only claim this file may make is byte-for-byte equality with stage 1 for
// every program both accept. `tests/bootstrap_selfhost_test.rs` is what checks
// it, against `compile_source(source).encode()` and nothing else — so a stage 2
// that compiles *something* without compiling the *same* something fails.
//
// Three rules make the equality hold, and each is a difference between the two
// implementations rather than a convenience:
//
//   1. The source is read as **bytes**, not as characters. The lexer walks a
//      `Vec<char>` in stage 1 and a list of byte values here, and what the
//      format stores for a text constant is its UTF-8 bytes — so a stage 2
//      that counted characters would write different length fields for every
//      non-ASCII string.
//   2. A name is interned and a string literal is not. `Compiler::text` in
//      `src/bytecode/codegen.rs` looks a name up before appending it, while
//      `Expr::Text` appends every occurrence. The pool is in order of first
//      use, so the two rules have to be the same two rules.
//   3. A nested block's body is compiled **before** the instruction naming it,
//      because that is when its constants enter the pool.
//
// Nothing here reads a clock, a hash-map order or a path: the same source gives
// the same bytes on every run.
//
// Every function below computes into a variable and returns once, at its own
// level. `give back` and `return` now leave the function from a nested block, so
// that shape is a style choice rather than a workaround; keeping it makes this
// compiler read the same way it did when the pair was two statements.

// ---------------------------------------------------------------------------
// The reserved operands of `src/bytecode/format.rs`. `NO_CONST` and `NO_BLOCK`
// are the maximum `u32`, which a constant pool can never reach, so they can
// never be confused with an index; `STATEMENT_MARKER` is one below it.
// ---------------------------------------------------------------------------

constant NO_CONST to 4294967295
constant STATEMENT_MARKER to 4294967294
constant END_TRY_MARKER to 4294967295

// The intern table's bucket count. A name is looked up in the bucket its hash
// selects, so interning is proportional to the bucket and not to every name the
// program has used. The count is a power of two so the modulo is cheap; 256
// buckets keeps a self-compilation's thousand-odd names to a handful per bucket
// while the table is still small enough to rebuild cheaply on an insertion.
constant INTERN_BUCKETS to 256

// The fifth is the code generator's last accumulator, the sixth and seventh are
// the lexer's and the patcher's, and all seven are named for the same reason:
// a Redblue binding is program-wide, and `append` grows the list a name holds.
set G_POOL to []
set G_INTERN to []
set G_INTERN_BUCKETS to []
set G_INTERN_BUCKETS_NEXT to []
set G_CODE to []
set G_JUMPS to []
set G_BLOCKS to []
// The seventh is not the code generator's: it is the file being written, and it
// is named for the same reason. `G_BYTES` is emptied by `encode` and read once.
set G_BYTES to []
// And these two are the lexer's token list and one block's patched code. Each is
// emptied by the function that fills it and read there.
set G_TOKENS to []
set G_PATCHED to []
// The drop pass's scratch lists: candidates, loops, the plan, the rewoven code
// and its offset map. They belong to the whole compilation only because a
// function's binding is program-wide; each is emptied where it is filled.
set G_DROPS_CANDIDATES to []
set G_DROPS_LOOPS to []
set G_DROPS_PLAN to []
set G_DROPS_OUT to []
set G_DROPS_POSITIONS to []
set G_DROPS_FINAL to []
// The number of binary nodes `fold_num` actually folded this compilation. An
// optional third argument writes it to a file so the self-host test can pin
// that folding a left-deep chain is linear rather than quadratic; the
// two-argument form that produces the reference bytes never reads it.
set G_FOLD_CALLS to 0
// The module names, import names and import aliases the parsed program can
// name as a property receiver, matching `Compiler::module_receivers` in
// `src/bytecode/codegen.rs`. The parser fills it before code generation, so a
// property read before its declaration still agrees with stage 1.
set G_MODULE_NAMES to []

// ---------------------------------------------------------------------------
// Entry
// ---------------------------------------------------------------------------

to main()
    set main_args to 0
    set main_args to sys.argv()
    if length(main_args) is not 2 then
        if length(main_args) is not 3 then
            refuse(0, "usage: rb run bootstrap/compiler.rb <input.rb> <output.rbc> [fold-count]")
        end
    end
    set main_source to read_source(main_args[0])
    set main_tokens to lex(main_source)
    set main_program to parse_program(main_tokens)
    set main_chunk to compile_program(main_program)
    bytes.write(main_args[1], encode(main_chunk))
    if length(main_args) is 3 then
        bytes.write(main_args[2], bytes.from_text(to_text(G_FOLD_CALLS)))
    end
    give back 0
end

// The file to compile, as bytes. Read as text and converted, so a file that is
// not UTF-8 is refused here rather than half-lexed — the same refusal the Rust
// frontend makes when it reads a source file.
to read_source(path)
    set read_source_ok to 0
    set read_source_text to 0
    set read_source_ok to yes
    set read_source_text to ""
    try
        set read_source_text to files.read(path)
    catch failure
        set read_source_ok to no
    end
    if read_source_ok is no then
        refuse(0, "cannot read " + path)
    end
    give back bytes.from_text(read_source_text)
end

// ---------------------------------------------------------------------------
// Failure
// ---------------------------------------------------------------------------

// `rb run` reports a runtime error with a non-zero status, and Redblue has no
// `exit`, so this is how the compiler stops: the message goes to stderr first,
// then the out-of-range read raises and ends the program. Without the raise the
// compiler would carry on and write a file nobody asked for, which is the one
// outcome worse than a crash.
to refuse(line, message)
    set refuse_stop_here to 0
    console.error("bootstrap/compiler.rb: " + to_text(line) + ": " + message)
    set refuse_stop_here to [0]
    say refuse_stop_here[1]
end

// ---------------------------------------------------------------------------
// Numbers as bytes
//
// A `Constant::Number` is eight little-endian bytes of the `f64` the frontend
// produced, and a Redblue number *is* an `f64`. So the compiler's one hard
// numeric problem is reading the bits of a number it already holds, with no
// `to_bits` to call.
//
// The split used here is the one that keeps every intermediate value exactly
// representable, because an `f64` has 53 bits of significand and the pattern
// has 64:
//
//     bits  0..32 = the low half of the mantissa fraction
//     bits 32..64 = sign | biased exponent | the high half of the fraction
//
// Both halves are then below 2^32, so both are exact in an `f64`, and each byte
// is a `% 256` away. The exponent comes from scaling the magnitude by powers of
// two, which is exact at every magnitude, subnormals included.
// ---------------------------------------------------------------------------

// `2^k`, by squaring: exact for every `k` a finite number can need.
to pow2(k)
    if k < 0 then
        refuse(0, "pow2 was asked for a negative power")
    end
    set pow2_result to 1
    set pow2_base to 2
    set pow2_rest to k
    while pow2_rest > 0
        if pow2_rest mod 2 is 1 then
            set pow2_result to pow2_result * pow2_base
        end
        set pow2_rest to (pow2_rest - pow2_rest mod 2) / 2
        // Squared only while another bit is still wanted: one more square than
        // that is an infinity, and an infinity in a constant pool is a
        // program the frontend refuses to compile.
        if pow2_rest > 0 then
            set pow2_base to pow2_base * pow2_base
        end
    end
    give back pow2_result
end

// `2^-k`, by halving: exact down to the smallest subnormal.
to inv_pow2(k)
    set inv_pow2_result to 0
    set inv_pow2_i to 0
    set inv_pow2_result to 1
    set inv_pow2_i to 0
    while inv_pow2_i < k
        set inv_pow2_result to inv_pow2_result / 2
        set inv_pow2_i to inv_pow2_i + 1
    end
    give back inv_pow2_result
end

// `floor(log2(mag))` for a finite `mag > 0`, by scaling until it is in [1, 2).
to exponent_of(mag)
    set exponent_of_e to 0
    set exponent_of_m to 0
    set exponent_of_e to 0
    set exponent_of_m to mag
    while exponent_of_m >= 2
        set exponent_of_m to exponent_of_m / 2
        set exponent_of_e to exponent_of_e + 1
    end
    while exponent_of_m < 1
        set exponent_of_m to exponent_of_m * 2
        set exponent_of_e to exponent_of_e - 1
    end
    give back exponent_of_e
end

// The eight bytes of `n`, little-endian. `neg_zero` carries the sign of a zero
// constant: Redblue comparisons treat `-0` and `+0` as equal, so the sign bit
// cannot be read back off `n`, and the parser/folder must pass the sign it
// knows from the syntax or the folding rule. A nonzero result still takes its
// sign from `n < 0`.
to number_bytes(n, neg_zero)
    set number_bytes_scaled to 0
    if n is not n then
        refuse(0, "a NaN cannot be a bytecode constant")
    end
    set number_bytes_raw to []
    set number_bytes_sign to 0
    set number_bytes_mag to n
    if n < 0 then
        set number_bytes_sign to 1
        set number_bytes_mag to 0 - n
    end

    // Zero: `+0.0` is eight zero bytes and `-0.0` sets the sign bit of the
    // high byte, exactly as `(-0.0f64).to_le_bytes()` writes it in stage 1.
    if number_bytes_mag is 0 then
        set number_bytes_raw to [0, 0, 0, 0, 0, 0, 0, 0]
        if neg_zero is yes then
            set number_bytes_raw to [0, 0, 0, 0, 0, 0, 0, 128]
        end
    else
        set number_bytes_e to exponent_of(number_bytes_mag)
        set number_bytes_biased to 0
        set number_bytes_fraction to 0
        if number_bytes_mag < inv_pow2(1022) then
            // Subnormal: the exponent field is zero and the whole mantissa is
            // the number_bytes_fraction, at a scale of 2^-1074. `number_bytes_mag / 2^-1074` is an exact
            // integer below 2^52, so the division rounds to exactly it.
            set number_bytes_fraction to number_bytes_mag / inv_pow2(1074)
        else
            set number_bytes_biased to number_bytes_e + 1023
            // The number_bytes_fraction is `number_bytes_mag` number_bytes_scaled into [1, 2) with the leading bit
            // taken off. Doubling is exact and needs no power of two the `f64`
            // cannot hold, which matters at the bottom of the range: the
            // smallest normal needs a scale of 2^1074, and 2^1074 is an
            // infinity.
            set number_bytes_scaled to number_bytes_mag
            while number_bytes_scaled >= pow2(53)
                set number_bytes_scaled to number_bytes_scaled / 2
            end
            while number_bytes_scaled < pow2(52)
                set number_bytes_scaled to number_bytes_scaled * 2
            end
            set number_bytes_fraction to number_bytes_scaled - pow2(52)
        end

        // The number_bytes_fraction's number_bytes_high half and its number_bytes_low half. The number_bytes_low half is below 2^32
        // and the number_bytes_high half is `number_bytes_sign | number_bytes_biased exponent | number_bytes_high half`, below 2^32
        // too, so both are exact here and both are `% 256` away from bytes.
        set number_bytes_low to number_bytes_fraction mod pow2(32)
        set number_bytes_mant_high to (number_bytes_fraction - number_bytes_low) / pow2(32)
        set number_bytes_high to number_bytes_biased * pow2(20) + number_bytes_mant_high
        if number_bytes_sign is 1 then
            set number_bytes_high to number_bytes_high + pow2(31)
        end
        set number_bytes_raw to cat(u32_le(number_bytes_low), u32_le(number_bytes_high))
    end
    give back number_bytes_raw
end

// ---------------------------------------------------------------------------
// The encoding
// ---------------------------------------------------------------------------

// Two short byte lists joined. Redblue's `+` adds numbers and joins texts — it
// does not concatenate lists — so the encoder needs this for the two- and
// three-part names it builds. It is `push` in a loop, which is fine for four
// bytes and a dotted name and is *not* fine for a whole file: that is what
// `put` below is for.
to cat(first, second)
    set cat_out to 0
    set cat_out to first
    for each each_byte in second
        set cat_out to push(cat_out, each_byte)
    end
    give back cat_out
end

// One byte at a time, onto the list `G_BYTES` names.
//
// The file used to be built with `cat(out, more)`, which grew a local with
// `push` and handed the whole file back: a `.rbc` of `n` bytes cost `n` copies
// of a list that grew to `n` elements, so encoding was quadratic and the cost
// fell on the *file* rather than on the program. Compiling this file into its
// own `.rbc` means encoding 162 139 bytes, and 162 139 copies of a list that
// reaches 162 139 elements is most of six minutes — the compiler could not be
// run on the compiler. `append` grows the list a name holds in place, so every
// byte written here costs one push and nothing else.
to put(bytes)
    for each each_byte in bytes
        append("G_BYTES", each_byte)
    end
end

// Four little-endian bytes of `v`, for `0 <= v < 2^32`. Each step divides by
// 256, which is exact, so every byte is the remainder of an exact integer.
to u32_le(v)
    set u32_le_b0 to 0
    set u32_le_rest to 0
    set u32_le_b1 to 0
    set u32_le_b2 to 0
    set u32_le_b3 to 0
    set u32_le_b0 to v mod 256
    set u32_le_rest to (v - u32_le_b0) / 256
    set u32_le_b1 to u32_le_rest mod 256
    set u32_le_rest to (u32_le_rest - u32_le_b1) / 256
    set u32_le_b2 to u32_le_rest mod 256
    set u32_le_rest to (u32_le_rest - u32_le_b2) / 256
    set u32_le_b3 to u32_le_rest
    give back [u32_le_b0, u32_le_b1, u32_le_b2, u32_le_b3]
end

// A `.rbc`: the magic, the format version, the constant pool, then the block
// tree in the order a depth-first walk visits it. `Chunk::encode` in
// `src/bytecode/format.rs` is the specification of that layout.
//
// The bytes go onto `G_BYTES` rather than through a value that is threaded
// back out of every call, because the layout is written in one order — this
// header, the pool, then each block record followed by its children — and a
// single buffer written in that order is the same bytes for a fraction of the
// work.
to encode(chunk)
    set G_BYTES to []
    put([82, 69, 68, 26])
    put([10, 0])
    put(u32_le(length(chunk.p)))
    for each each_entry in chunk.p
        put([each_entry.t])
        // A text constant is the one each_entry with a length in front of it.
        if each_entry.t is 3 then
            put(u32_le(length(each_entry.b)))
        end
        put(each_entry.b)
    end
    encode_block(chunk.main)
    give back G_BYTES
end

// One block record, then its children: preorder, which is what
// `write_block_tree` writes — it pops `main` first and pushes each block's
// children in reverse, so they come out first-to-last.
to encode_block(block)
    put([block.k])
    put(u32_le(block.a))
    put(u32_le(length(block.ps)))
    for each each_param in block.ps
        put(u32_le(length(each_param)))
        put(each_param)
    end
    put(u32_le(length(block.n)))
    put(block.n)
    put(u32_le(length(block.code)))
    for each each_instruction in block.code
        put([each_instruction.o])
        put(u32_le(each_instruction.a))
        put(u32_le(each_instruction.x))
        put(u32_le(each_instruction.l))
        put(u32_le(each_instruction.c))
    end
    put(u32_le(length(block.b)))
    for each each_child in block.b
        encode_block(each_child)
    end
    give back 0
end

// ---------------------------------------------------------------------------
// Lexer
//
// `Lexer::tokenize` in `src/lexer.rs` is the specification: the same character
// classes, the same escapes, the same single `Newline` token for a CRLF pair.
// ---------------------------------------------------------------------------

to is_digit(c)
    give back c >= 48 and c <= 57
end

// A byte that can begin an identifier. Stage 1 asks `char::is_alphabetic`,
// which every non-ASCII letter satisfies too, and a non-ASCII character is its
// own UTF-8 bytes — so consuming every byte above 127 is consuming the
// characters, one identifier either way.
to is_alpha(c)
    give back (c >= 65 and c <= 90) or (c >= 97 and c <= 122) or c is 95 or c >= 128
end

to is_alnum(c)
    give back is_digit(c) or is_alpha(c)
end

// The whitespace stage 1 skips: everything `char::is_whitespace` calls
// whitespace except the two characters that end a line.
to is_space(c)
    give back c is 32 or c is 9 or c is 11 or c is 12
end

// `src[i]`, or -1 past the end. The lexer looks one and two characters ahead on
// every operator, and a source that ends with one is a source, not a crash.
to byte_at(src, i)
    set byte_at_value to 0
    set byte_at_value to -1
    if i >= 0 then
        if i < length(src) then
            set byte_at_value to src[i]
        end
    end
    give back byte_at_value
end

// The column of the position after the token that began at `start` in column
// `col`: a token with no line break advances by the UTF-8 characters it
// consumed (continuation bytes do not advance the column), and a token that
// holds a line break resumes at column 1 and counts the characters after its
// last line break. Tracking the column as the lexer advances costs one pass
// over the token's bytes; asking a `column_at` helper instead scanned back over
// the whole line prefix for every token, which made lexing a long single-line
// program quadratic — a single-line list or JSON literal in a generated
// program made stage 2 do billions of steps. Character columns are needed both
// for adjacency checks (`ret -1` vs `ret - 1`) and because v10 instructions
// carry absolute source columns that must match stage 1's character columns.
to column_after(src, start, next_pos, newlines, col)
    set column_after_col to 0
    set column_after_i to 0
    set column_after_b to 0
    set column_after_stop to 0
    set column_after_from to start
    // Columns are counted in source characters, not bytes: every UTF-8
    // continuation byte leaves the column where it was, so a token after a
    // non-ASCII character gets the same column stage 1 reports.
    set column_after_col to col
    if newlines > 0 then
        set column_after_col to 1
        set column_after_i to next_pos - 1
        set column_after_stop to no
        while column_after_stop is no
            if column_after_i < start then
                set column_after_stop to yes
            else
                set column_after_b to src[column_after_i]
                if column_after_b is 10 or column_after_b is 13 then
                    set column_after_from to column_after_i + 1
                    set column_after_stop to yes
                else
                    set column_after_i to column_after_i - 1
                end
            end
        end
    end
    set column_after_i to column_after_from
    while column_after_i < next_pos
        set column_after_b to src[column_after_i]
        if column_after_b < 128 then
            set column_after_col to column_after_col + 1
        else
            if column_after_b >= 192 then
                set column_after_col to column_after_col + 1
            end
        end
        set column_after_i to column_after_i + 1
    end
    give back column_after_col
end

// How many bytes the UTF-8 character beginning with `b` occupies: 1 for ASCII,
// then 2, 3 or 4 from the leading byte. A byte that cannot begin a character is
// 1, so a malformed file is copied rather than guessed at.
to char_width(b)
    set char_width_width to 0
    set char_width_width to 1
    if b >= 192 then
        set char_width_width to 2
        if b >= 224 then
            set char_width_width to 3
            if b >= 240 then
                set char_width_width to 4
            end
        end
    end
    give back char_width_width
end

to lex(src)
    set lex_pos to 0
    set lex_line to 0
    set lex_col to 0
    set lex_c to 0
    set lex_r to 0
    // The token list grows by `append` rather than by `set ... to push(...)`.
    // `push` copies the list it is given, so a file of `n` tokens cost `n` copies
    // of a list that grew to `n` entries — and lexing this file produces 18 205
    // of them, which is most of the seconds the compiler used to spend reading
    // itself. `append` grows `G_TOKENS` in place and costs one push a token.
    set G_TOKENS to []
    set lex_pos to 0
    set lex_line to 1
    set lex_col to 1
    while lex_pos < length(src)
        set lex_c to src[lex_pos]
        if lex_c is 239 and byte_at(src, lex_pos + 1) is 187 and byte_at(src, lex_pos + 2) is 191 then
            // A byte-order mark is a file artefact, not a source character:
            // some editors write it at the start of a file and some on every
            // lex_line. Stage 1 skips it wherever it finds it.
            set lex_pos to lex_pos + 3
            set lex_col to lex_col + 1
        else
            set lex_r to lex_one(src, lex_pos, lex_line, lex_col)
            set lex_col to column_after(src, lex_pos, lex_r[1], lex_r[2], lex_col)
            set lex_pos to lex_r[1]
            set lex_line to lex_line + lex_r[2]
            if lex_r[0] is not "skip" then
                append("G_TOKENS", lex_r[0])
            end
        end
    end
    append("G_TOKENS", {k: "eof", l: lex_line, c: 1})
    give back G_TOKENS
end

// One step of the loop: returns `[token, next position, newlines]`, or
// `["skip", next position, 0]` for whitespace and for a comment. `col` is the
// 1-based byte column of `pos`, carried by `lex` so every token records its
// column without rescanning the line.
to lex_one(src, pos, line, col)
    set lex_one_c to 0
    set lex_one_result to 0
    set lex_one_c to src[pos]
    set lex_one_result to nothing
    if is_space(lex_one_c) then
        set lex_one_result to ["skip", pos + 1, 0]
    end
    if type_of(lex_one_result) is "nothing" then
        if lex_one_c is 10 or lex_one_c is 13 then
            set lex_one_p to pos + 1
            if lex_one_c is 13 and byte_at(src, pos + 1) is 10 then
                set lex_one_p to pos + 2
            end
            set lex_one_result to [{k: "nl", l: line, c: col}, lex_one_p, 1]
        end
    end
    if type_of(lex_one_result) is "nothing" then
        if lex_one_c is 47 and byte_at(src, pos + 1) is 47 then
            set lex_one_p to pos
            set lex_one_at_end to no
            while lex_one_at_end is no
                if lex_one_p >= length(src) then
                    set lex_one_at_end to yes
                else
                    if src[lex_one_p] is 10 then
                        set lex_one_at_end to yes
                    else
                        if src[lex_one_p] is 13 then
                            set lex_one_at_end to yes
                        else
                            set lex_one_p to lex_one_p + 1
                        end
                    end
                end
            end
            set lex_one_result to ["skip", lex_one_p, 0]
        end
    end
    if type_of(lex_one_result) is "nothing" then
        if is_digit(lex_one_c) or (lex_one_c is 46 and is_digit(byte_at(src, pos + 1))) then
            set lex_one_result to lex_number(src, pos, line, col)
        end
    end
    if type_of(lex_one_result) is "nothing" then
        if lex_one_c is 34 then
            set lex_one_result to lex_text(src, pos, line, col)
        end
    end
    if type_of(lex_one_result) is "nothing" then
        if is_alpha(lex_one_c) then
            set lex_one_result to lex_word(src, pos, line, col)
        end
    end
    if type_of(lex_one_result) is "nothing" then
        set lex_one_result to lex_operator(src, pos, line, col)
    end
    give back lex_one_result
end

// Digits, at most one `.`, then at most one exponent — exactly the shape
// `Lexer::read_number` accepts, with the same rule that a `+` or `-` is the
// operator that follows the number rather than part of it, so `5-2` is five
// minus two.
to lex_number(src, pos, line, col)
    set lex_number_text to 0
    set lex_number_has_exponent to 0
    set lex_number_after_exponent to 0
    set lex_number_p to 0
    set lex_number_stop to 0
    set lex_number_c to 0
    set lex_number_take to 0
    set lex_number_text to []
    set lex_number_has_exponent to no
    set lex_number_after_exponent to no
    set lex_number_p to pos
    set lex_number_stop to no
    while lex_number_stop is no
        if lex_number_p >= length(src) then
            set lex_number_stop to yes
        else
            set lex_number_c to src[lex_number_p]
            set lex_number_take to no
            if is_digit(lex_number_c) or lex_number_c is 46 then
                set lex_number_take to yes
                set lex_number_after_exponent to no
            else
                if (lex_number_c is 101 or lex_number_c is 69) and lex_number_has_exponent is no then
                    set lex_number_take to yes
                    set lex_number_has_exponent to yes
                    set lex_number_after_exponent to yes
                else
                    if lex_number_after_exponent is yes and (lex_number_c is 43 or lex_number_c is 45) then
                        set lex_number_take to yes
                        set lex_number_after_exponent to no
                    end
                end
            end
            if lex_number_take is yes then
                set lex_number_text to push(lex_number_text, lex_number_c)
                set lex_number_p to lex_number_p + 1
            else
                set lex_number_stop to yes
            end
        end
    end

    set lex_number_literal to bytes.text(lex_number_text)
    set lex_number_ok to yes
    set lex_number_value to 0
    try
        set lex_number_value to to_number(lex_number_literal)
    catch failure
        set lex_number_ok to no
    end
    if lex_number_ok is no then
        refuse(line, "invalid number '" + lex_number_literal + "'")
    end
    give back [{k: "num", l: line, c: col, v: lex_number_value}, lex_number_p, 0]
end

// The body of a text literal, as bytes: the escapes `Lexer::read_text`
// translates, and every other byte as itself.
to lex_text(src, pos, line, col)
    set lex_text_out to 0
    set lex_text_p to 0
    set lex_text_lines to 0
    set lex_text_stop to 0
    set lex_text_out to []
    set lex_text_p to pos + 1
    set lex_text_lines to 0
    set lex_text_stop to no
    while lex_text_stop is no
        if lex_text_p >= length(src) then
            refuse(line, "unterminated string")
        end
        set lex_text_c to src[lex_text_p]
        if lex_text_c is 34 then
            set lex_text_p to lex_text_p + 1
            set lex_text_stop to yes
        else
            if lex_text_c is 92 then
                set lex_text_p to lex_text_p + 1
                if lex_text_p >= length(src) then
                    refuse(line, "unterminated string")
                end
                set lex_text_e to src[lex_text_p]
                if lex_text_e is 110 then
                    set lex_text_out to push(lex_text_out, 10)
                    set lex_text_p to lex_text_p + 1
                else
                    if lex_text_e is 116 then
                        set lex_text_out to push(lex_text_out, 9)
                        set lex_text_p to lex_text_p + 1
                    else
                        if lex_text_e is 114 then
                            set lex_text_out to push(lex_text_out, 13)
                            set lex_text_p to lex_text_p + 1
                        else
                            if lex_text_e is 92 or lex_text_e is 34 then
                                set lex_text_out to push(lex_text_out, lex_text_e)
                                set lex_text_p to lex_text_p + 1
                            else
                                // Any other escape stands for the character
                                // itself, as stage 1 does — and a non-ASCII one
                                // is every byte of that character, not just
                                // the first.
                                set lex_text_width to char_width(lex_text_e)
                                set lex_text_i to 0
                                while lex_text_i < lex_text_width
                                    set lex_text_out to push(lex_text_out, byte_at(src, lex_text_p))
                                    set lex_text_p to lex_text_p + 1
                                    set lex_text_i to lex_text_i + 1
                                end
                            end
                        end
                    end
                end
            else
                set lex_text_out to push(lex_text_out, lex_text_c)
                if lex_text_c is 10 then
                    set lex_text_lines to lex_text_lines + 1
                end
                set lex_text_p to lex_text_p + 1
            end
        end
    end
    give back [{k: "text", l: line, c: col, b: lex_text_out}, lex_text_p, lex_text_lines]
end

// An identifier or a keyword. The bytes are kept beside the kind, because the
// kind alone is not enough: the constant pool holds names as bytes.
to lex_word(src, pos, line, col)
    set lex_word_p to 0
    set lex_word_p to pos
    set lex_word_at_end to no
    while lex_word_at_end is no
        if lex_word_p >= length(src) then
            set lex_word_at_end to yes
        else
            if is_alnum(src[lex_word_p]) then
                set lex_word_p to lex_word_p + 1
            else
                set lex_word_at_end to yes
            end
        end
    end
    set lex_word_raw to []
    set lex_word_i to pos
    while lex_word_i < lex_word_p
        set lex_word_raw to push(lex_word_raw, src[lex_word_i])
        set lex_word_i to lex_word_i + 1
    end
    give back [{k: keyword_of(bytes.text(lex_word_raw)), l: line, c: col, b: lex_word_raw}, lex_word_p, 0]
end

// The keyword table of `src/lexer.rs`, in the same order, as two parallel
// lists: a word's answer is its index, and one linear scan finds it. Only the
// words `KEYWORDS` reserves belong here: `are`, `ask`, `async`, `done`, `new`,
// `parallel`, `that`, `wait` and `when` are ordinary identifiers in stage 1
// (`tests/keyword_reservation_test.rs`) and must lex as `id` here too.
to keyword_of(word)
    set keyword_of_words to 0
    set keyword_of_kinds to 0
    set keyword_of_kind to 0
    set keyword_of_i to 0
    set keyword_of_words to ["set", "constant", "to", "is", "if", "then", "else", "end", "unless", "for", "each", "in", "from", "times", "while", "repeat", "until", "break", "skip", "return", "give", "back", "might", "fail", "say", "print", "try", "catch", "finally", "and", "or", "not", "mod", "yes", "no", "nothing", "module", "import", "export", "as", "test", "expect", "object", "has", "can", "this", "extends"]
    set keyword_of_kinds to ["set", "constant", "to", "is", "if", "then", "else", "end", "unless", "for", "each", "in", "from", "times", "while", "repeat", "until", "break", "skip", "return", "giveback", "giveback", "mightfail", "mightfail", "say", "print", "try", "catch", "finally", "and", "or", "not", "mod", "yes", "no", "nothing", "module", "import", "export", "as", "test", "expect", "object", "has", "can", "this", "extends"]
    set keyword_of_kind to "id"
    set keyword_of_i to 0
    while keyword_of_i < length(keyword_of_words)
        if keyword_of_words[keyword_of_i] is word then
            set keyword_of_kind to keyword_of_kinds[keyword_of_i]
        end
        set keyword_of_i to keyword_of_i + 1
    end
    give back keyword_of_kind
end

// The operators, longest match first: `<=`, `>=`, `==`, `!=` and a bare `!`,
// which stage 1 reads as a prefix for the parser to bind.
to lex_operator(src, pos, line, col)
    set lex_operator_codes to 0
    set lex_operator_kinds to 0
    set lex_operator_c to 0
    set lex_operator_next to 0
    set lex_operator_kind to 0
    set lex_operator_p to 0
    set lex_operator_i to 0
    // `%` is the same token as the `mod` keyword in stage 1 — `Lexer::tokenize`
    // reads it as `TokenKind::Mod` — so the parser sees one operator, not two.
    set lex_operator_codes to [43, 45, 42, 47, 37, 40, 41, 91, 93, 123, 125, 44, 46, 58, 60, 62, 61, 33]
    set lex_operator_kinds to ["plus", "minus", "star", "slash", "mod", "lparen", "rparen", "lbrack", "rbrack", "lbrace", "rbrace", "comma", "dot", "colon", "lt", "gt", "eq", "not"]
    set lex_operator_c to src[pos]
    set lex_operator_next to byte_at(src, pos + 1)
    set lex_operator_kind to "unknown"
    set lex_operator_p to pos + 1

    set lex_operator_i to 0
    while lex_operator_i < length(lex_operator_codes)
        if lex_operator_codes[lex_operator_i] is lex_operator_c then
            set lex_operator_kind to lex_operator_kinds[lex_operator_i]
        end
        set lex_operator_i to lex_operator_i + 1
    end

    if lex_operator_kind is "lt" and lex_operator_next is 61 then
        set lex_operator_kind to "le"
        set lex_operator_p to pos + 2
    end
    if lex_operator_kind is "gt" and lex_operator_next is 61 then
        set lex_operator_kind to "ge"
        set lex_operator_p to pos + 2
    end
    if lex_operator_kind is "eq" and lex_operator_next is 61 then
        // `==` is a distinct kind from `=` so the terse `let x = 1` parser can
        // refuse `let x == 1` exactly as stage 1's token width check does; the
        // expression parser reads both as equality.
        set lex_operator_kind to "eqeq"
        set lex_operator_p to pos + 2
    end
    if lex_operator_kind is "not" and lex_operator_next is 61 then
        set lex_operator_kind to "ne"
        set lex_operator_p to pos + 2
    end
    if lex_operator_kind is "unknown" then
        refuse(line, "unexpected character " + to_text(lex_operator_c))
    end
    give back [{k: lex_operator_kind, l: line, c: col}, lex_operator_p, 0]
end

// ---------------------------------------------------------------------------
// Parser
//
// `src/parser.rs` is the specification: the same precedence chain, the same
// statement dispatch, the same blocks. Every function returns
// `[node, next position]`.
// ---------------------------------------------------------------------------

to token_kind(tokens, pos)
    set token_kind_kind to 0
    set token_kind_kind to "eof"
    if pos >= 0 then
        if pos < length(tokens) then
            set token_kind_kind to tokens[pos].k
        end
    end
    give back token_kind_kind
end

to token_line(tokens, pos)
    set token_line_line to 0
    set token_line_line to 0
    if pos >= 0 then
        if pos < length(tokens) then
            set token_line_line to tokens[pos].l
        end
    end
    give back token_line_line
end

// The 1-based character column of the token at `pos`, recorded by the lexer so
// the terse-alias lookahead can tell `ret -1` from `ret - 1` and `ret(3)` from
// `ret (3)` exactly as stage 1 does, and so every emitted instruction carries
// the same source column as stage 1.
to token_column(tokens, pos)
    set token_column_column to 0
    if pos >= 0 then
        if pos < length(tokens) then
            set token_column_column to tokens[pos].c
        end
    end
    give back token_column_column
end

// The word at `pos`, or `""` when the token is not an identifier. The comparison
// operators are words to the lexer, so the parser matches them by name exactly
// as stage 1 does.
to word_at(tokens, pos)
    set word_at_word to 0
    set word_at_word to ""
    if token_kind(tokens, pos) is "id" then
        set word_at_word to bytes.text(tokens[pos].b)
    end
    give back word_at_word
end

to expect_kind(tokens, pos, kind)
    if token_kind(tokens, pos) is not kind then
        refuse(token_line(tokens, pos), "expected " + kind + " but got " + token_kind(tokens, pos))
    end
    give back pos + 1
end

to skip_newlines(tokens, pos)
    set skip_newlines_p to 0
    set skip_newlines_p to pos
    while token_kind(tokens, skip_newlines_p) is "nl"
        set skip_newlines_p to skip_newlines_p + 1
    end
    give back skip_newlines_p
end

// Whether `kind` is one of the kinds a block body stops at.
to contains(kinds, kind)
    set contains_found to 0
    set contains_i to 0
    set contains_found to no
    set contains_i to 0
    while contains_i < length(kinds)
        if kinds[contains_i] is kind then
            set contains_found to yes
        end
        set contains_i to contains_i + 1
    end
    give back contains_found
end

// The deepest a block body or an expression may nest — the same bound
// `parser::MAX_BLOCK_DEPTH` and `MAX_NESTING_DEPTH` use.
to check_depth(line, depth, what)
    if depth > 64 then
        refuse(line, what + " nest more than 64 levels deep")
    end
    give back depth
end

// ---------------------------------------------------------------------------
// Statements
//
// A note on the shape of everything below, because it decides how it is
// written. A name a Redblue function assigns is one **program-wide** name: the
// VM binds it where no scope holds it and keeps it after the function returns
// (see FINDINGS.md). So a name assigned here is shared by every live invocation
// of this function, and a recursive function that keeps one in a variable
// across a call reads back the innermost call's value.
//
// Two rules follow, and every function below follows both:
//
//   1. State a recursive function carries — the list it is building, the node it
//      is building it from, the position it is at — is a **parameter**, and the
//      next invocation gets it by tail call.
//   2. A value computed before a call is either a parameter of that call, or it
//      is assigned again afterwards, or it is re-derived from the tokens.
//
// `token_kind`, `token_line`, `skip_newlines`, `contains`, `word_at`,
// `expect_kind` and `check_depth` are leaves: they call nothing that calls back,
// so a name read on either side of one of them is safe. Everything else is a
// call that could be inside a nested parse.
// ---------------------------------------------------------------------------

// `[statements, next position]`
to parse_program(tokens)
    set G_MODULE_NAMES to []
    set parse_program_body to parse_statements(tokens, 0, 0, [])
    give back parse_program_body[0]
end

// The statement list of a program or of a block body, built by a loop rather
// than a call per statement: the compiler runs under a call-depth limit, and a
// generated program can hold more statements than that limit. The position and
// the list are parameters so a nested block's parse cannot overwrite the loop
// state of the block that contains it. Each statement parse consumes at least
// one token and `skip_newlines` consumes the rest, so every iteration advances
// `pos` and the loop reaches `eof` after the last statement; it cannot spin on
// one token. The loop counts nothing, so it behaves the same for one statement,
// exactly `MAX_CALL_DEPTH` statements, and every count beyond that; only block
// nesting consumes call depth.
to parse_statements(tokens, pos, depth, body)
    if depth is 0 then
        set G_MODULE_NAMES to []
    end
    set pos to skip_newlines(tokens, pos)
    while token_kind(tokens, pos) is not "eof"
        set parse_statements_r to parse_statement(tokens, pos, depth, token_line(tokens, pos), token_column(tokens, pos))
        if parse_statements_r[0] is not nothing then
            set body to push(body, parse_statements_r[0])
        end
        set pos to skip_newlines(tokens, parse_statements_r[1])
    end
    give back [body, pos]
end

// `Parser::terse_let_ahead`: whether the statement at `pos` is the terse
// `let <name> = ...` alias rather than an expression on a variable named
// `let`. Mirrors the Rust lookahead, including the `at` disambiguation.
to terse_let_alias_ahead(tokens, pos)
    set terse_let_alias_ahead_yes to no
    set terse_let_alias_ahead_next to token_kind(tokens, pos + 1)
    if terse_let_alias_ahead_next is not "eof" then
        if token_line(tokens, pos + 1) is token_line(tokens, pos) then
            if terse_let_alias_ahead_next is "id" then
                if word_at(tokens, pos + 1) is "at" then
                    set terse_let_alias_ahead_after to token_kind(tokens, pos + 2)
                    set terse_let_alias_ahead_index to no
                    if terse_let_alias_ahead_after is not "eof" then
                        if token_line(tokens, pos + 2) is token_line(tokens, pos + 1) then
                            if is_operand_start(tokens, pos + 2) then
                                if terse_let_alias_ahead_after is not "to" then
                                    set terse_let_alias_ahead_index to yes
                                end
                            end
                        end
                    end
                    if terse_let_alias_ahead_index is no then
                        set terse_let_alias_ahead_yes to yes
                    end
                else
                    set terse_let_alias_ahead_yes to yes
                end
            end
            if terse_let_alias_ahead_next is "this" then
                set terse_let_alias_ahead_yes to yes
            end
        end
    end
    give back terse_let_alias_ahead_yes
end

// `Parser::terse_fn_ahead`: whether the statement at `pos` is the terse
// `fn <name>(...)` declaration rather than an expression on a variable named
// `fn`. Mirrors the Rust lookahead, including the `at` disambiguation and the
// malformed-header literal shapes.
to terse_fn_alias_ahead(tokens, pos)
    set terse_fn_alias_ahead_yes to no
    if token_kind(tokens, pos) is "id" then
        if word_at(tokens, pos) is "fn" then
            set terse_fn_alias_ahead_next to token_kind(tokens, pos + 1)
            if terse_fn_alias_ahead_next is not "eof" then
                if token_line(tokens, pos + 1) is token_line(tokens, pos) then
                    if terse_fn_alias_ahead_next is "id" then
                        if word_at(tokens, pos + 1) is "at" then
                            set terse_fn_alias_ahead_after to token_kind(tokens, pos + 2)
                            set terse_fn_alias_ahead_index to no
                            // `fn at(x)` writes the parameter list tight against
                            // the name `at`, so it is the declaration.
                            if terse_fn_alias_ahead_after is "lparen" then
                                if token_line(tokens, pos + 2) is token_line(tokens, pos + 1) then
                                    if token_column(tokens, pos + 2) is token_column(tokens, pos + 1) + 2 then
                                        set terse_fn_alias_ahead_index to no
                                        set terse_fn_alias_ahead_yes to yes
                                    end
                                end
                            end
                            if terse_fn_alias_ahead_after is not "eof" then
                                if token_line(tokens, pos + 2) is token_line(tokens, pos + 1) then
                                    if is_operand_start(tokens, pos + 2) then
                                        if terse_fn_alias_ahead_after is not "to" then
                                            set terse_fn_alias_ahead_index to yes
                                        end
                                    end
                                end
                            end
                            if terse_fn_alias_ahead_index is no then
                                set terse_fn_alias_ahead_yes to yes
                            end
                        else
                            set terse_fn_alias_ahead_yes to yes
                        end
                    end
                    if terse_fn_alias_ahead_next is "num" then
                        set terse_fn_alias_ahead_yes to yes
                    end
                    if terse_fn_alias_ahead_next is "text" then
                        set terse_fn_alias_ahead_yes to yes
                    end
                    if terse_fn_alias_ahead_next is "yes" then
                        set terse_fn_alias_ahead_yes to yes
                    end
                    if terse_fn_alias_ahead_next is "no" then
                        set terse_fn_alias_ahead_yes to yes
                    end
                    if terse_fn_alias_ahead_next is "nothing" then
                        set terse_fn_alias_ahead_yes to yes
                    end
                    if terse_fn_alias_ahead_next is "lbrace" then
                        set terse_fn_alias_ahead_yes to yes
                    end
                    if terse_fn_alias_ahead_next is "this" then
                        set terse_fn_alias_ahead_yes to yes
                    end
                    if terse_fn_alias_ahead_next is "not" then
                        set terse_fn_alias_ahead_yes to yes
                    end
                    if terse_fn_alias_ahead_next is "expect" then
                        set terse_fn_alias_ahead_yes to yes
                    end
                end
            end
        end
    end
    give back terse_fn_alias_ahead_yes
end

// `Parser::terse_ret_ahead`: whether the statement at `pos` is the terse
// `ret [expr]` return rather than an expression on a variable named `ret`.
// Token columns decide the adjacency cases (`ret -1` vs `ret - 1`,
// `ret(3)` vs `ret (3)`), as they do in stage 1.
to terse_ret_alias_ahead(tokens, pos)
    set terse_ret_alias_ahead_yes to no
    set terse_ret_alias_ahead_next to token_kind(tokens, pos + 1)
    if terse_ret_alias_ahead_next is "eof" then
        set terse_ret_alias_ahead_yes to yes
    end
    if terse_ret_alias_ahead_next is not "eof" then
        if token_line(tokens, pos + 1) is not token_line(tokens, pos) then
            set terse_ret_alias_ahead_yes to yes
        end
        if token_line(tokens, pos + 1) is token_line(tokens, pos) then
            set terse_ret_alias_ahead_yes to yes
            if terse_ret_alias_ahead_next is "eq" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "eqeq" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "ne" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "dot" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "lt" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "le" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "gt" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "ge" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "plus" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "star" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "slash" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "mod" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "and" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "or" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "is" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "in" then
                set terse_ret_alias_ahead_yes to no
            end
            if terse_ret_alias_ahead_next is "minus" then
                set terse_ret_alias_ahead_yes to no
                set terse_ret_alias_ahead_first_end to token_column(tokens, pos) + 3
                set terse_ret_alias_ahead_next_end to token_column(tokens, pos + 1) + 1
                if token_column(tokens, pos + 1) > terse_ret_alias_ahead_first_end then
                    if token_kind(tokens, pos + 2) is not "eof" then
                        if token_line(tokens, pos + 2) is token_line(tokens, pos + 1) then
                            if token_column(tokens, pos + 2) is terse_ret_alias_ahead_next_end then
                                set terse_ret_alias_ahead_yes to yes
                            end
                        end
                    end
                end
            end
            if terse_ret_alias_ahead_next is "lparen" or terse_ret_alias_ahead_next is "lbrack" then
                if token_column(tokens, pos + 1) is not (token_column(tokens, pos) + 3) then
                    set terse_ret_alias_ahead_yes to yes
                else
                    set terse_ret_alias_ahead_yes to no
                end
            end
            if terse_ret_alias_ahead_next is "id" then
                if word_at(tokens, pos + 1) is "at" then
                    set terse_ret_alias_ahead_yes to yes
                    set terse_ret_alias_ahead_after to token_kind(tokens, pos + 2)
                    if terse_ret_alias_ahead_after is not "eof" then
                        if token_line(tokens, pos + 2) is token_line(tokens, pos + 1) then
                            if is_operand_start(tokens, pos + 2) then
                                if terse_ret_alias_ahead_after is not "to" then
                                    set terse_ret_alias_ahead_yes to no
                                end
                            end
                        end
                    end
                end
            end
        end
    end
    give back terse_ret_alias_ahead_yes
end

// The spelling of the token at `pos` in a diagnostic, matching stage 1's
// `token_spelling`. Words (identifiers and keywords) keep the bytes the
// lexer read, and symbols use their source punctuation, so an error names what
// the writer typed rather than the lexer's internal kind (`plus`, `comma`,
// `lparen`, `eof`, …).
to token_spelling(tokens, pos)
    set token_spelling_k to token_kind(tokens, pos)
    set token_spelling_word to token_spelling_k
    set token_spelling_has_word to no
    if token_spelling_k is "text" then
        set token_spelling_word to "text"
    else
        if token_spelling_k is "num" then
            set token_spelling_word to "number"
        else
            if pos >= 0 then
                if pos < length(tokens) then
                    if type_of(tokens[pos].b) is not "nothing" then
                        set token_spelling_word to bytes.text(tokens[pos].b)
                        set token_spelling_has_word to yes
                    end
                end
            end
        end
    end
    if token_spelling_has_word is no then
        if token_spelling_k is "eq" then
            set token_spelling_word to "="
        end
        if token_spelling_k is "eqeq" then
            set token_spelling_word to "=="
        end
        if token_spelling_k is "ne" then
            set token_spelling_word to "!="
        end
        if token_spelling_k is "lt" then
            set token_spelling_word to "<"
        end
        if token_spelling_k is "le" then
            set token_spelling_word to "<="
        end
        if token_spelling_k is "gt" then
            set token_spelling_word to ">"
        end
        if token_spelling_k is "ge" then
            set token_spelling_word to ">="
        end
        if token_spelling_k is "plus" then
            set token_spelling_word to "+"
        end
        if token_spelling_k is "minus" then
            set token_spelling_word to "-"
        end
        if token_spelling_k is "star" then
            set token_spelling_word to "*"
        end
        if token_spelling_k is "slash" then
            set token_spelling_word to "/"
        end
        if token_spelling_k is "mod" then
            set token_spelling_word to "%"
        end
        if token_spelling_k is "not" then
            set token_spelling_word to "!"
        end
        if token_spelling_k is "lparen" then
            set token_spelling_word to "("
        end
        if token_spelling_k is "rparen" then
            set token_spelling_word to ")"
        end
        if token_spelling_k is "lbrack" then
            set token_spelling_word to "["
        end
        if token_spelling_k is "rbrack" then
            set token_spelling_word to "]"
        end
        if token_spelling_k is "lbrace" then
            set token_spelling_word to "{"
        end
        if token_spelling_k is "rbrace" then
            set token_spelling_word to "}"
        end
        if token_spelling_k is "comma" then
            set token_spelling_word to ","
        end
        if token_spelling_k is "dot" then
            set token_spelling_word to "."
        end
        if token_spelling_k is "colon" then
            set token_spelling_word to ":"
        end
        if token_spelling_k is "nl" then
            set token_spelling_word to "newline"
        end
        if token_spelling_k is "eof" then
            set token_spelling_word to "end of input"
        end
    end
    give back "'" + token_spelling_word + "'"
end

// `Parser::expect_terse_equal`: the single `=` that separates the target of a
// terse `let` assignment from its value. `==` is refused (it compares), and a
// worded delimiter (`to`, `is`) or `!=` is named as the mixed spelling it is.
to expect_terse_equal(tokens, pos, line)
    set expect_terse_equal_k to token_kind(tokens, pos)
    set expect_terse_equal_p to pos
    if expect_terse_equal_k is "eq" then
        set expect_terse_equal_p to pos + 1
    end
    if expect_terse_equal_k is "eqeq" then
        refuse(token_line(tokens, pos), "A `let` assignment uses one '='; '==' compares for equality")
    end
    if expect_terse_equal_k is "to" or expect_terse_equal_k is "is" or expect_terse_equal_k is "ne" then
        refuse(token_line(tokens, pos), "A `let` assignment uses '=' not " + token_spelling(tokens, pos) + "; `set ... to` is the English form, and the two styles cannot be mixed")
    end
    if expect_terse_equal_k is not "eq" then
        refuse(token_line(tokens, pos), "Expected '=' after the name in a `let` assignment, found " + token_spelling(tokens, pos))
    end
    give back expect_terse_equal_p
end

// `Parser::parse_terse_set`: `let NAME = value`, `let NAME.field = value`,
// `let A, B = x, y` and `let this = value`, building the same `set`,
// `setproperty` and `setmultiple` nodes `parse_set` builds for `set ... to`.
to parse_terse_set(tokens, pos, line, column)
    set parse_terse_set_out to nothing
    set parse_terse_set_name_pos to pos + 1
    set parse_terse_set_k to token_kind(tokens, parse_terse_set_name_pos)
    set parse_terse_set_is_this to no
    if parse_terse_set_k is "this" then
        set parse_terse_set_is_this to yes
    end
    if parse_terse_set_k is not "id" then
        if parse_terse_set_k is not "this" then
            refuse(token_line(tokens, parse_terse_set_name_pos), "expected a variable name")
        end
    end
    set parse_terse_set_name to tokens[parse_terse_set_name_pos].b
    set parse_terse_set_name_line to token_line(tokens, parse_terse_set_name_pos)
    set parse_terse_set_after to parse_terse_set_name_pos + 1

    if token_kind(tokens, parse_terse_set_after) is "dot" then
        set parse_terse_set_prop_pos to parse_terse_set_after + 1
        if token_kind(tokens, parse_terse_set_prop_pos) is not "id" then
            refuse(token_line(tokens, parse_terse_set_prop_pos), "expected a property name")
        end
        set parse_terse_set_eq to expect_terse_equal(tokens, parse_terse_set_prop_pos + 1, line)
        set parse_terse_set_r to parse_expression(tokens, parse_terse_set_eq, 0, 0)
        set parse_terse_set_out to [{s: "setproperty", l: line, col: column, o: parse_terse_set_name, p: tokens[parse_terse_set_prop_pos].b, e: parse_terse_set_r[0]}, parse_terse_set_r[1]]
    end

    if token_kind(tokens, parse_terse_set_after) is "comma" then
        if parse_terse_set_is_this is yes then
            refuse(parse_terse_set_name_line, "`let this` cannot be one of several targets; `let this = value` takes a single value")
        end
        set parse_terse_set_names to [parse_terse_set_name]
        set parse_terse_set_name_lines to [parse_terse_set_name_line]
        set parse_terse_set_names_pos to parse_terse_set_after
        set parse_terse_set_last_comma_line to token_line(tokens, parse_terse_set_names_pos)
        while token_kind(tokens, parse_terse_set_names_pos) is "comma"
            set parse_terse_set_last_comma_line to token_line(tokens, parse_terse_set_names_pos)
            if token_kind(tokens, parse_terse_set_names_pos + 1) is not "id" then
                refuse(token_line(tokens, parse_terse_set_names_pos + 1), "expected a variable name")
            end
            set parse_terse_set_names to push(parse_terse_set_names, tokens[parse_terse_set_names_pos + 1].b)
            set parse_terse_set_name_lines to push(parse_terse_set_name_lines, token_line(tokens, parse_terse_set_names_pos + 1))
            set parse_terse_set_names_pos to parse_terse_set_names_pos + 2
        end
        set parse_terse_set_values_pos to expect_terse_equal(tokens, parse_terse_set_names_pos, line)
        set parse_terse_set_values to []
        set parse_terse_set_value_r to parse_expression(tokens, parse_terse_set_values_pos, 0, 0)
        set parse_terse_set_values to push(parse_terse_set_values, parse_terse_set_value_r[0])
        set parse_terse_set_values_pos to parse_terse_set_value_r[1]
        while token_kind(tokens, parse_terse_set_values_pos) is "comma"
            set parse_terse_set_last_comma_line to token_line(tokens, parse_terse_set_values_pos)
            set parse_terse_set_value_r to parse_expression(tokens, parse_terse_set_values_pos + 1, 0, 0)
            set parse_terse_set_values to push(parse_terse_set_values, parse_terse_set_value_r[0])
            set parse_terse_set_values_pos to parse_terse_set_value_r[1]
        end
        if length(parse_terse_set_names) is not length(parse_terse_set_values) then
            refuse(parse_terse_set_last_comma_line, "Multiple assignment has " + to_text(length(parse_terse_set_names)) + " names but " + to_text(length(parse_terse_set_values)) + " values")
        end
        set parse_terse_set_seen to []
        set parse_terse_set_i to 0
        while parse_terse_set_i < length(parse_terse_set_names)
            if contains(parse_terse_set_seen, parse_terse_set_names[parse_terse_set_i]) then
                refuse(parse_terse_set_name_lines[parse_terse_set_i], "Multiple assignment declares '" + bytes.text(parse_terse_set_names[parse_terse_set_i]) + "' more than once")
            end
            set parse_terse_set_seen to push(parse_terse_set_seen, parse_terse_set_names[parse_terse_set_i])
            set parse_terse_set_i to parse_terse_set_i + 1
        end
        set parse_terse_set_out to [{s: "setmultiple", l: line, col: column, ns: parse_terse_set_names, vs: parse_terse_set_values}, parse_terse_set_values_pos]
    end

    if type_of(parse_terse_set_out) is "nothing" then
        set parse_terse_set_eq to expect_terse_equal(tokens, parse_terse_set_after, line)
        set parse_terse_set_r to parse_expression(tokens, parse_terse_set_eq, 0, 0)
        set parse_terse_set_end to parse_terse_set_r[1]
        if token_kind(tokens, parse_terse_set_end) is "comma" then
            set parse_terse_set_value_count to 1
            set parse_terse_set_last_comma_line to token_line(tokens, parse_terse_set_end)
            while token_kind(tokens, parse_terse_set_end) is "comma"
                set parse_terse_set_last_comma_line to token_line(tokens, parse_terse_set_end)
                set parse_terse_set_extra to parse_expression(tokens, parse_terse_set_end + 1, 0, 0)
                set parse_terse_set_end to parse_terse_set_extra[1]
                set parse_terse_set_value_count to parse_terse_set_value_count + 1
            end
            refuse(parse_terse_set_last_comma_line, "A let with 1 name cannot take " + to_text(parse_terse_set_value_count) + " values")
        end
        set parse_terse_set_out to [{s: "set", l: line, col: column, n: parse_terse_set_name, e: parse_terse_set_r[0]}, parse_terse_set_end]
    end
    give back parse_terse_set_out
end

// `Parser::parse_terse_ret`: `ret [expr]` builds the same `return` node
// `parse_return` builds for `give back [expr]`. The operand must start on the
// same line as `ret`, so a bare `ret` leaves the next line its own statement.
to parse_terse_ret(tokens, pos, line, column)
    set parse_terse_ret_out to nothing
    set parse_terse_ret_operand to pos + 1
    if token_line(tokens, parse_terse_ret_operand) is line then
        if is_expression_start(tokens, parse_terse_ret_operand) then
            set parse_terse_ret_r to parse_expression(tokens, parse_terse_ret_operand, 0, 0)
            set parse_terse_ret_out to [{s: "return", l: line, col: column, e: parse_terse_ret_r[0]}, parse_terse_ret_r[1]]
        end
    end
    if type_of(parse_terse_ret_out) is "nothing" then
        set parse_terse_ret_out to [{s: "return", l: line, col: column, e: nothing}, pos + 1]
    end
    give back parse_terse_ret_out
end

// Whether the statement at `pos` is an expression rather than one of the
// keyword or terse-alias statements `parse_statement` handles. A pure function
// of the token stream, re-read after a nested parse for the reason
// `is_statement_keyword` is.
to is_expression_statement(tokens, pos)
    set is_expression_statement_yes to no
    if is_statement_keyword(tokens, pos) is no then
        set is_expression_statement_yes to yes
    end
    if token_kind(tokens, pos) is "id" then
        if word_at(tokens, pos) is "let" then
            if terse_let_alias_ahead(tokens, pos) is yes then
                set is_expression_statement_yes to no
            end
        end
        if word_at(tokens, pos) is "ret" then
            if terse_ret_alias_ahead(tokens, pos) is yes then
                set is_expression_statement_yes to no
            end
        end
        if word_at(tokens, pos) is "fn" then
            if terse_fn_alias_ahead(tokens, pos) is yes then
                set is_expression_statement_yes to no
            end
        end
        if word_at(tokens, pos) is "when" then
            if when_statement_ahead(tokens, pos) is yes then
                set is_expression_statement_yes to no
            end
        end
    end
    give back is_expression_statement_yes
end

// The statement dispatch of `Parser::parse_statement_inner`, one flat branch per
// keyword so that no branch nests inside another. `line` is a parameter because
// the line is needed after the branch's own parse has run.
to parse_statement(tokens, pos, depth, line, column)
    set parse_statement_stmt to nothing
    set parse_statement_pos to pos

    // The terse positional aliases phase 163 added to the Rust parser, using
    // the same lookahead as `Parser::terse_let_ahead` / `terse_ret_ahead`.
    // Outside those statement shapes `let` and `ret` stay ordinary names, so
    // they fall through to the expression parser like any other identifier.
    if token_kind(tokens, pos) is "id" then
        if word_at(tokens, pos) is "let" then
            if terse_let_alias_ahead(tokens, pos) is yes then
                set parse_statement_r to parse_terse_set(tokens, pos, line, column)
                set parse_statement_stmt to parse_statement_r[0]
                set parse_statement_pos to parse_statement_r[1]
            end
        end
        if word_at(tokens, pos) is "ret" then
            if terse_ret_alias_ahead(tokens, pos) is yes then
                set parse_statement_r to parse_terse_ret(tokens, pos, line, column)
                set parse_statement_stmt to parse_statement_r[0]
                set parse_statement_pos to parse_statement_r[1]
            end
        end
        if word_at(tokens, pos) is "fn" then
            if terse_fn_alias_ahead(tokens, pos) is yes then
                set parse_statement_r to parse_function(tokens, pos, depth, line, column)
                set parse_statement_stmt to parse_statement_r[0]
                set parse_statement_pos to parse_statement_r[1]
            end
        end
        if word_at(tokens, pos) is "when" then
            if when_statement_ahead(tokens, pos) is yes then
                set parse_statement_r to parse_when(tokens, pos, depth, line, column)
                set parse_statement_stmt to parse_statement_r[0]
                set parse_statement_pos to parse_statement_r[1]
            end
        end
    end

    if token_kind(tokens, pos) is "say" then
        set parse_statement_r to parse_expression(tokens, pos + 1, 0, 0)
        set parse_statement_stmt to {s: "say", l: line, col: column, e: parse_statement_r[0]}
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "print" then
        set parse_statement_r to parse_expression(tokens, pos + 1, 0, 0)
        set parse_statement_stmt to {s: "print", l: line, col: column, e: parse_statement_r[0]}
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "set" then
        set parse_statement_r to parse_set(tokens, pos + 1, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "constant" then
        set parse_statement_r to parse_constant(tokens, pos + 1, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "import" then
        set parse_statement_r to parse_import(tokens, pos + 1)
        set parse_statement_stmt to {s: "import", l: line, col: column, items: parse_statement_r[0]}
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "if" then
        set parse_statement_r to parse_if(tokens, pos, depth, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "unless" then
        set parse_statement_r to parse_unless(tokens, pos, depth, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "for" then
        set parse_statement_r to parse_for(tokens, pos, depth, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "repeat" then
        set parse_statement_r to parse_repeat(tokens, pos, depth, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "while" then
        set parse_statement_r to parse_while(tokens, pos, depth, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "break" then
        set parse_statement_stmt to {s: "break", l: line, col: column}
        set parse_statement_pos to pos + 1
    end
    if token_kind(tokens, pos) is "skip" then
        set parse_statement_stmt to {s: "skip", l: line, col: column}
        set parse_statement_pos to pos + 1
    end
    if token_kind(tokens, pos) is "return" or token_kind(tokens, pos) is "giveback" then
        set parse_statement_r to parse_return(tokens, pos, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "to" then
        set parse_statement_r to parse_function(tokens, pos, depth, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "object" then
        set parse_statement_r to parse_object(tokens, pos, depth, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "try" then
        set parse_statement_r to parse_try(tokens, pos, depth, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "module" then
        set parse_statement_r to parse_module(tokens, pos, depth, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "export" then
        set parse_statement_r to parse_export(tokens, pos + 1, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "test" then
        set parse_statement_r to parse_test(tokens, pos, depth, line, column)
        set parse_statement_stmt to parse_statement_r[0]
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "expect" then
        set parse_statement_r to parse_expect(tokens, pos + 1)
        set parse_statement_stmt to {s: "expr", l: line, col: column, e: {k: "expect", a: parse_statement_r[0][0], b: parse_statement_r[0][1]}}
        set parse_statement_pos to parse_statement_r[1]
    end
    if token_kind(tokens, pos) is "nl" then
        set parse_statement_pos to pos + 1
    end
    // Whether any branch above ran, decided by re-reading the token rather than
    // by a flag: a nested `parse_statement` would have overwritten the flag,
    // because a name a Redblue function assigns is one program-wide name.
    if is_expression_statement(tokens, pos) is yes then
        set parse_statement_r to parse_expression(tokens, pos, 0, 0)
        set parse_statement_stmt to {s: "expr", l: line, col: column, e: parse_statement_r[0]}
        set parse_statement_pos to parse_statement_r[1]
    end

    set parse_statement_out to [parse_statement_stmt, parse_statement_pos]
    give back parse_statement_out
end

// Whether the statement at `pos` begins with a keyword this dispatcher reads,
// rather than with an expression. A pure function of the token stream, so that
// asking it after a nested parse gives the same answer as asking it before one.
to is_statement_keyword(tokens, pos)
    set is_statement_keyword_k to token_kind(tokens, pos)
    set is_statement_keyword_yes to no
    if is_statement_keyword_k is "say" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "print" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "set" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "constant" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "import" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "if" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "unless" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "for" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "repeat" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "while" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "break" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "skip" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "return" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "giveback" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "to" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "object" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "try" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "module" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "export" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "test" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "expect" then
        set is_statement_keyword_yes to yes
    end
    if is_statement_keyword_k is "nl" then
        set is_statement_keyword_yes to yes
    end
    give back is_statement_keyword_yes
end

// `give back` with no value, or the expression after it. Split out because a
// branch of `parse_statement` cannot return from it.
//
// `give` and `back` are each a `giveback` token, so the pair is two tokens and
// one statement. Reading only the first left the second to start a statement of
// its own, which made `give back 5` a valueless return plus the expression `5`.
to parse_return(tokens, pos, line, column)
    set parse_return_out to nothing
    set parse_return_pos to pos + 1
    if token_kind(tokens, pos) is "giveback" and token_kind(tokens, parse_return_pos) is "giveback" then
        set parse_return_pos to parse_return_pos + 1
    end
    if is_expression_start(tokens, parse_return_pos) then
        set parse_return_r to parse_expression(tokens, parse_return_pos, 0, 0)
        set parse_return_out to [{s: "return", l: line, col: column, e: parse_return_r[0]}, parse_return_r[1]]
    end
    if type_of(parse_return_out) is "nothing" then
        set parse_return_out to [{s: "return", l: line, col: column, e: nothing}, parse_return_pos]
    end
    give back parse_return_out
end

// `Parser::is_expression_start`: what may follow a `give back` with no value.
//
// This table is the stage-1 `Parser::kind_starts_expression`, arm for arm and in
// the same order. It has to be, and not merely be close: a kind missing here is
// a kind the stage-2 parser will not read as the head of an expression, so a
// stage-2 run silently produces a *different program* rather than an error. That
// is what happened with `nothing`: `say xs at nothing` became one `say` of one
// `index` under stage 1 and a `say xs` plus two stray statements under stage 2,
// and the two wrote files of 213 and 246 bytes.
//
// `nothing` is a primary here, so it is in the table; `might fail` is *not* a
// primary here — `parse_primary` refuses it in a sentence that says which runner
// does compile it, exactly as it refuses a function literal — but it is in the
// table anyway, because the table's job is to say what an expression may start
// with, and a table that has to be re-edited the day stage 2 gains the primary
// is a table that will be re-edited late.
to is_expression_start(tokens, pos)
    set is_expression_start_k to token_kind(tokens, pos)
    set is_expression_start_starts to no
    if is_expression_start_k is "num" then
        set is_expression_start_starts to yes
    end
    if is_expression_start_k is "text" then
        set is_expression_start_starts to yes
    end
    if is_expression_start_k is "yes" then
        set is_expression_start_starts to yes
    end
    if is_expression_start_k is "no" then
        set is_expression_start_starts to yes
    end
    if is_expression_start_k is "nothing" then
        set is_expression_start_starts to yes
    end
    if is_expression_start_k is "id" then
        set is_expression_start_starts to yes
    end
    if is_expression_start_k is "lparen" then
        set is_expression_start_starts to yes
    end
    if is_expression_start_k is "lbrack" then
        set is_expression_start_starts to yes
    end
    if is_expression_start_k is "lbrace" then
        set is_expression_start_starts to yes
    end
    if is_expression_start_k is "not" then
        set is_expression_start_starts to yes
    end
    if is_expression_start_k is "minus" then
        set is_expression_start_starts to yes
    end
    if is_expression_start_k is "to" then
        set is_expression_start_starts to yes
    end
    // `this` is a primary — `parse_primary` reads it as the ordinary variable
    // it is. Leaving it out split `give back this` into a valueless `give back`
    // plus a separate statement, exactly as the missing `nothing` row did.
    if is_expression_start_k is "this" then
        set is_expression_start_starts to yes
    end
    if is_expression_start_k is "mightfail" then
        set is_expression_start_starts to yes
    end
    // `expect … to be …` is an expression: `give back expect …` and the terse
    // formatter's `ret expect …` return one.
    if is_expression_start_k is "expect" then
        set is_expression_start_starts to yes
    end
    give back is_expression_start_starts
end

// `Parser::kind_starts_operand`: what may be the operand of a worded form, the
// thing that follows the `at` of `xs at 0` and the `of` of `length of xs`.
//
// The same table as `is_expression_start` less `mightfail`, and for the same
// reason it is a table of its own on the Rust side: a worded operand is read at
// level 3 — `+ -` and everything tighter — so `is`, `and` and `or` stay outside
// it, and `might fail` is not something that level can read at all. Asking
// `is_expression_start` instead is what made `xs at might fail f()` an index
// under stage 1 and a refusal under stage 2: the two engines disagreeing about
// whether a program is well formed, over a token neither of them can use there.
to is_operand_start(tokens, pos)
    set is_operand_start_k to token_kind(tokens, pos)
    set is_operand_start_starts to no
    if is_operand_start_k is "num" then
        set is_operand_start_starts to yes
    end
    if is_operand_start_k is "text" then
        set is_operand_start_starts to yes
    end
    if is_operand_start_k is "yes" then
        set is_operand_start_starts to yes
    end
    if is_operand_start_k is "no" then
        set is_operand_start_starts to yes
    end
    if is_operand_start_k is "nothing" then
        set is_operand_start_starts to yes
    end
    if is_operand_start_k is "id" then
        set is_operand_start_starts to yes
    end
    if is_operand_start_k is "lparen" then
        set is_operand_start_starts to yes
    end
    if is_operand_start_k is "lbrack" then
        set is_operand_start_starts to yes
    end
    if is_operand_start_k is "lbrace" then
        set is_operand_start_starts to yes
    end
    if is_operand_start_k is "not" then
        set is_operand_start_starts to yes
    end
    if is_operand_start_k is "minus" then
        set is_operand_start_starts to yes
    end
    if is_operand_start_k is "to" then
        set is_operand_start_starts to yes
    end
    // `this` is a primary — `parse_primary` below reads it as the ordinary
    // variable it is — so it is an operand like every other primary. Without it
    // stage 2 refused `length of this` and split `this.xs at this` into two
    // statements, exactly as stage 1 did.
    if is_operand_start_k is "this" then
        set is_operand_start_starts to yes
    end
    give back is_operand_start_starts
end

// `set NAME to <expr>` and `set NAME.field to <expr>`.
to parse_set(tokens, pos, line, column)
    set parse_set_k to token_kind(tokens, pos)
    set parse_set_out to nothing
    if parse_set_k is not "id" then
        if parse_set_k is not "this" then
            refuse(line, "expected a variable name after 'set'")
        end
    end
    set parse_set_stmt to nothing
    if token_kind(tokens, pos + 1) is "dot" then
        if token_kind(tokens, pos + 2) is not "id" then
            refuse(line, "expected a property name")
        end
        set parse_set_q to expect_kind(tokens, pos + 3, "to")
        set parse_set_r to parse_expression(tokens, parse_set_q, 0, 0)
        set parse_set_stmt to {s: "setproperty", l: line, col: column, o: tokens[pos].b, p: tokens[pos + 2].b, e: parse_set_r[0]}
        set parse_set_out to [parse_set_stmt, parse_set_r[1]]
    end
    if token_kind(tokens, pos + 1) is "comma" then
        // `set a, b to e1, e2`: values first, then stores in reverse name order,
        // matching `Statement::SetMultiple` in `src/bytecode/codegen.rs`.
        //
        // `src/parser.rs` reports both malformed forms at a token rather than
        // at the statement: the arity mismatch at the last comma, the duplicate
        // at the offending name. Tracking both and using its wording keeps the
        // two compilers' diagnostics the same for the same malformed source.
        set parse_set_names to [tokens[pos].b]
        set parse_set_names_pos to pos + 1
        set parse_set_last_comma to line
        while token_kind(tokens, parse_set_names_pos) is "comma"
            set parse_set_last_comma to token_line(tokens, parse_set_names_pos)
            if token_kind(tokens, parse_set_names_pos + 1) is not "id" then
                refuse(token_line(tokens, parse_set_names_pos + 1), "expected a variable name")
            end
            set parse_set_names to push(parse_set_names, tokens[parse_set_names_pos + 1].b)
            set parse_set_names_pos to parse_set_names_pos + 2
        end
        set parse_set_values_pos to expect_kind(tokens, parse_set_names_pos, "to")
        set parse_set_values to []
        set parse_set_value_r to parse_expression(tokens, parse_set_values_pos, 0, 0)
        set parse_set_values to push(parse_set_values, parse_set_value_r[0])
        set parse_set_values_pos to parse_set_value_r[1]
        while token_kind(tokens, parse_set_values_pos) is "comma"
            set parse_set_last_comma to token_line(tokens, parse_set_values_pos)
            set parse_set_value_r to parse_expression(tokens, parse_set_values_pos + 1, 0, 0)
            set parse_set_values to push(parse_set_values, parse_set_value_r[0])
            set parse_set_values_pos to parse_set_value_r[1]
        end
        if length(parse_set_names) is not length(parse_set_values) then
            refuse(parse_set_last_comma, "Multiple assignment has " + to_text(length(parse_set_names)) + " names but " + to_text(length(parse_set_values)) + " values")
        end
        set parse_set_seen to []
        set parse_set_name_pos to pos
        for each each_set_name in parse_set_names
            if contains(parse_set_seen, each_set_name) then
                refuse(token_line(tokens, parse_set_name_pos), "Multiple assignment declares '" + bytes.text(each_set_name) + "' more than once")
            end
            set parse_set_seen to push(parse_set_seen, each_set_name)
            set parse_set_name_pos to parse_set_name_pos + 2
        end
        set parse_set_stmt to {s: "setmultiple", l: line, col: column, ns: parse_set_names, vs: parse_set_values}
        set parse_set_out to [parse_set_stmt, parse_set_values_pos]
    end
    if type_of(parse_set_stmt) is "nothing" then
        if token_kind(tokens, pos + 1) is not "dot" then
            set parse_set_q to expect_kind(tokens, pos + 1, "to")
            set parse_set_r to parse_expression(tokens, parse_set_q, 0, 0)
            set parse_set_stmt to {s: "set", l: line, col: column, n: tokens[pos].b, e: parse_set_r[0]}
            set parse_set_out to [parse_set_stmt, parse_set_r[1]]
        end
    end
    give back parse_set_out
end

// `constant NAME to <expr>`.
to parse_constant(tokens, pos, line, column)
    if token_kind(tokens, pos) is not "id" then
        refuse(line, "expected a name after 'constant'")
    end
    set parse_constant_p to expect_kind(tokens, pos + 1, "to")
    set parse_constant_r to parse_expression(tokens, parse_constant_p, 0, 0)
    set parse_constant_out to [{s: "constant", l: line, col: column, n: tokens[pos].b, e: parse_constant_r[0]}, parse_constant_r[1]]
    give back parse_constant_out
end

// `import Name [as Alias], ...` — `to` is the older alias keyword and is
// accepted too, because programs in `tests/` use it.
to parse_import(tokens, pos)
    set parse_import_alias to []
    if token_kind(tokens, pos) is not "id" then
        refuse(token_line(tokens, pos), "expected a module name")
    end
    set parse_import_k to token_kind(tokens, pos + 1)
    set parse_import_out to nothing
    if parse_import_k is "as" or parse_import_k is "to" then
        if token_kind(tokens, pos + 2) is not "id" then
            refuse(token_line(tokens, pos + 1), "expected an alias name")
        end
        set parse_import_alias to tokens[pos + 2].b
        set parse_import_out to parse_import_more(tokens, pos + 3, [{n: tokens[pos].b, a: parse_import_alias}])
    end
    if type_of(parse_import_out) is "nothing" then
        set parse_import_out to parse_import_more(tokens, pos + 1, [{n: tokens[pos].b, a: []}])
    end
    for each each_import_name in parse_import_out[0]
        append("G_MODULE_NAMES", each_import_name.n)
        if length(each_import_name.a) is not 0 then
            append("G_MODULE_NAMES", each_import_name.a)
        end
    end
    give back parse_import_out
end

to parse_import_more(tokens, pos, items)
    set parse_import_more_out to nothing
    if token_kind(tokens, pos) is "comma" then
        if token_kind(tokens, pos + 1) is not "id" then
            refuse(token_line(tokens, pos + 1), "expected a module name")
        end
        set parse_import_more_k to token_kind(tokens, pos + 2)
        set parse_import_more_tail to nothing
        if parse_import_more_k is "as" or parse_import_more_k is "to" then
            if token_kind(tokens, pos + 3) is not "id" then
                refuse(token_line(tokens, pos + 2), "expected an alias name")
            end
            set parse_import_more_tail to tokens[pos + 3].b
        end
        if type_of(parse_import_more_tail) is "nothing" then
            set parse_import_more_next to push(items, {n: tokens[pos + 1].b, a: []})
            set parse_import_more_out to parse_import_more(tokens, pos + 3, parse_import_more_next)
        end
        if type_of(parse_import_more_tail) is not "nothing" then
            set parse_import_more_next to push(items, {n: tokens[pos + 1].b, a: parse_import_more_tail})
            set parse_import_more_out to parse_import_more(tokens, pos + 4, parse_import_more_next)
        end
    end
    if type_of(parse_import_more_out) is "nothing" then
        set parse_import_more_out to [items, pos]
    end
    give back parse_import_more_out
end

// The `{ statement } end` tail every block form shares: every statement up to the
// token that ends the block, with the newlines between them skipped. A loop, for
// the same reason as `parse_statements`: the body can hold more statements than
// the compiler's call-depth limit. `done` is a parameter alongside the position
// and the body so a nested block's parse has its own loop state, and the loop
// counts nothing, so only block nesting consumes call depth, never the number
// of statements in the body.
to parse_block_body(tokens, pos, depth, stops)
    give back parse_block_statements(tokens, pos, depth, stops, [], no)
end

to parse_block_statements(tokens, pos, depth, stops, body, done)
    set pos to skip_newlines(tokens, pos)
    while done is no
        if token_kind(tokens, pos) is "eof" then
            set done to yes
        else
            if contains(stops, token_kind(tokens, pos)) then
                set done to yes
            else
                set parse_block_statements_r to parse_statement(tokens, pos, depth, token_line(tokens, pos), token_column(tokens, pos))
                if parse_block_statements_r[0] is not nothing then
                    set body to push(body, parse_block_statements_r[0])
                end
                set pos to skip_newlines(tokens, parse_block_statements_r[1])
            end
        end
    end
    give back [body, pos]
end

// `if <expr> then ... else ... end`.
to parse_if(tokens, pos, depth, line, column)
    set parse_if_cond to parse_expression(tokens, pos + 1, 0, 0)
    give back parse_if_then(tokens, parse_if_cond[1], depth, line, column, parse_if_cond[0])
end

to parse_if_then(tokens, pos, depth, line, column, cond)
    set parse_if_then_p to expect_kind(tokens, skip_newlines(tokens, pos), "then")
    set parse_if_then_body to parse_block_body(tokens, parse_if_then_p, check_depth(line, depth + 1, "blocks"), ["end", "else"])
    set parse_if_then_out to nothing
    if token_kind(tokens, parse_if_then_body[1]) is "else" then
        set parse_if_then_out to parse_if_else_branch(tokens, parse_if_then_body[1] + 1, depth + 1, line, column, cond, parse_if_then_body[0])
    end
    if type_of(parse_if_then_out) is "nothing" then
        set parse_if_then_q to expect_kind(tokens, parse_if_then_body[1], "end")
        set parse_if_then_out to [{s: "if", l: line, col: column, c: cond, t: parse_if_then_body[0], e: []}, parse_if_then_q]
    end
    give back parse_if_then_out
end

// The `else` branch, and the `end` that closes the `if` after it. `then_branch`
// is a parameter rather than a name read out of `parse_if_then_body`, because
// the body parsed here can hold another `if ... else`, which runs
// `parse_if_then` again — and a name a Redblue function assigns is one
// program-wide name, so `parse_if_then_body` would come back holding the
// *inner* branch and the outer `if` would compile the wrong statements.
//
// An `if` on the same line as `else` is the next arm of this chain, not a
// nested statement in its else body: it shares the one `end` the whole chain
// closes on. A newline between the words keeps the nested-statement reading.
to parse_if_else_branch(tokens, pos, depth, line, column, cond, then_branch)
    set parse_if_else_branch_after to skip_newlines(tokens, pos)
    set parse_if_else_branch_else_line to token_line(tokens, pos - 1)
    set parse_if_else_branch_out to nothing
    if token_kind(tokens, parse_if_else_branch_after) is "if" then
        if token_line(tokens, parse_if_else_branch_after) is parse_if_else_branch_else_line then
            set parse_if_else_branch_nested to parse_if(tokens, parse_if_else_branch_after, depth, token_line(tokens, parse_if_else_branch_after), token_column(tokens, parse_if_else_branch_after))
            set parse_if_else_branch_out to [{s: "if", l: line, col: column, c: cond, t: then_branch, e: [parse_if_else_branch_nested[0]]}, parse_if_else_branch_nested[1]]
        end
    end
    if type_of(parse_if_else_branch_out) is "nothing" then
        set parse_if_else_branch_tail to parse_block_body(tokens, pos, depth, ["end"])
        set parse_if_else_branch_out to parse_if_finish(tokens, parse_if_else_branch_tail[1], line, column, cond, then_branch, parse_if_else_branch_tail[0])
    end
    give back parse_if_else_branch_out
end

to parse_if_finish(tokens, pos, line, column, cond, then_branch, else_branch)
    set parse_if_finish_q to expect_kind(tokens, pos, "end")
    set parse_if_finish_out to [{s: "if", l: line, col: column, c: cond, t: then_branch, e: else_branch}, parse_if_finish_q]
    give back parse_if_finish_out
end

// `unless` has no `else` arm: the grammar refuses one, so a block that writes
// one is a parse error here as it is in stage 1.
to parse_unless(tokens, pos, depth, line, column)
    set parse_unless_cond to parse_expression(tokens, pos + 1, 0, 0)
    give back parse_unless_then(tokens, parse_unless_cond[1], depth, line, column, parse_unless_cond[0])
end

to parse_unless_then(tokens, pos, depth, line, column, cond)
    set parse_unless_then_p to expect_kind(tokens, skip_newlines(tokens, pos), "then")
    set parse_unless_then_body to parse_block_body(tokens, parse_unless_then_p, check_depth(line, depth + 1, "blocks"), ["end"])
    set parse_unless_then_q to expect_kind(tokens, parse_unless_then_body[1], "end")
    set parse_unless_then_out to [{s: "unless", l: line, col: column, c: cond, t: parse_unless_then_body[0]}, parse_unless_then_q]
    give back parse_unless_then_out
end

// `for each x in <list>` or `for each i from <a> to <b> [by <step>]`. `by` is
// matched as the identifier the lexer produced, because it is not a keyword: a
// parameter may be named `by`.
to parse_for(tokens, pos, depth, line, column)
    if token_kind(tokens, pos + 1) is not "each" then
        refuse(line, "expected 'each' after 'for'")
    end
    if token_kind(tokens, pos + 2) is not "id" then
        refuse(line, "expected a variable name")
    end
    give back parse_for_body(tokens, pos + 3, depth, line, column, tokens[pos + 2].b)
end

to parse_for_body(tokens, pos, depth, line, column, variable)
    set parse_for_body_out to nothing
    if token_kind(tokens, pos) is "from" then
        set parse_for_body_start to parse_expression(tokens, pos + 1, 0, 0)
        set parse_for_body_q to expect_kind(tokens, parse_for_body_start[1], "to")
        set parse_for_body_stop to parse_expression(tokens, parse_for_body_q, 0, 0)
        set parse_for_body_out to parse_for_range(tokens, parse_for_body_stop[1], depth, line, column, variable, parse_for_body_start[0], parse_for_body_stop[0])
    end
    if type_of(parse_for_body_out) is "nothing" then
        set parse_for_body_q to expect_kind(tokens, pos, "in")
        set parse_for_body_iter to parse_expression(tokens, parse_for_body_q, 0, 0)
        set parse_for_body_out to parse_for_each(tokens, parse_for_body_iter[1], depth, line, column, variable, parse_for_body_iter[0])
    end
    give back parse_for_body_out
end

to parse_for_each(tokens, pos, depth, line, column, variable, iterable)
    set parse_for_each_body to parse_block_body(tokens, pos, check_depth(line, depth + 1, "blocks"), ["end"])
    set parse_for_each_q to expect_kind(tokens, parse_for_each_body[1], "end")
    set parse_for_each_out to [{s: "foreach", l: line, col: column, v: variable, e: iterable, t: parse_for_each_body[0]}, parse_for_each_q]
    give back parse_for_each_out
end

to parse_for_range(tokens, pos, depth, line, column, variable, start, stop)
    set parse_for_range_out to nothing
    if word_at(tokens, pos) is "by" then
        set parse_for_range_step to parse_expression(tokens, pos + 1, 0, 0)
        set parse_for_range_out to parse_for_range_body(tokens, parse_for_range_step[1], depth, line, column, variable, start, stop, parse_for_range_step[0], yes)
    end
    if type_of(parse_for_range_out) is "nothing" then
        set parse_for_range_out to parse_for_range_body(tokens, pos, depth, line, column, variable, start, stop, nothing, no)
    end
    give back parse_for_range_out
end

to parse_for_range_body(tokens, pos, depth, line, column, variable, start, stop, step, has_step)
    set parse_for_range_body_inner to parse_block_body(tokens, pos, check_depth(line, depth + 1, "blocks"), ["end"])
    set parse_for_range_body_q to expect_kind(tokens, parse_for_range_body_inner[1], "end")
    set parse_for_range_body_out to [{s: "forrange", l: line, col: column, v: variable, a: start, b: stop, step: step, has_step: has_step, t: parse_for_range_body_inner[0]}, parse_for_range_body_q]
    give back parse_for_range_body_out
end

// `repeat <expr> times ... end` or `repeat ... until <condition>`.
to parse_repeat(tokens, pos, depth, line, column)
    set parse_repeat_out to nothing
    if opens_post_test_loop(tokens, pos + 1) then
        set parse_repeat_out to parse_repeat_until(tokens, pos + 1, depth, line, column)
    end
    if type_of(parse_repeat_out) is "nothing" then
        set parse_repeat_count to parse_expression(tokens, pos + 1, 0, 0)
        set parse_repeat_out to parse_repeat_body(tokens, parse_repeat_count[1], depth, line, column, parse_repeat_count[0])
    end
    give back parse_repeat_out
end

to opens_post_test_loop(tokens, pos)
    set opens_post_test_loop_yes to no
    set opens_post_test_loop_k to token_kind(tokens, pos)
    if opens_post_test_loop_k is "nl" then
        set opens_post_test_loop_yes to yes
    end
    if opens_post_test_loop_k is "eof" then
        set opens_post_test_loop_yes to yes
    end
    if opens_post_test_loop_k is not "nl" then
        if opens_post_test_loop_k is not "eof" then
            set opens_post_test_loop_yes to line_ends_in_until(tokens, pos)
        end
    end
    give back opens_post_test_loop_yes
end

to line_ends_in_until(tokens, pos)
    set line_ends_in_until_line to token_line(tokens, pos)
    set line_ends_in_until_i to pos
    set line_ends_in_until_done to no
    set line_ends_in_until_yes to no
    while line_ends_in_until_done is no
        if line_ends_in_until_i >= length(tokens) then
            set line_ends_in_until_done to yes
        else
            if token_line(tokens, line_ends_in_until_i) is not line_ends_in_until_line then
                set line_ends_in_until_done to yes
            else
                if token_kind(tokens, line_ends_in_until_i) is "until" then
                    set line_ends_in_until_yes to yes
                    set line_ends_in_until_done to yes
                end
                if token_kind(tokens, line_ends_in_until_i) is "times" then
                    set line_ends_in_until_done to yes
                end
                if token_kind(tokens, line_ends_in_until_i) is "eof" then
                    set line_ends_in_until_done to yes
                end
            end
        end
        if line_ends_in_until_done is no then
            set line_ends_in_until_i to line_ends_in_until_i + 1
        end
    end
    give back line_ends_in_until_yes
end

to parse_repeat_until(tokens, pos, depth, line, column)
    set parse_repeat_until_body to parse_block_body(tokens, skip_newlines(tokens, pos), check_depth(line, depth + 1, "blocks"), ["until", "end"])
    if token_kind(tokens, parse_repeat_until_body[1]) is not "until" then
        refuse(token_line(tokens, parse_repeat_until_body[1]), "A `repeat` loop is closed by an `until <condition>`, and this one has not got one")
    end
    set parse_repeat_until_line to token_line(tokens, parse_repeat_until_body[1])
    set parse_repeat_until_col to token_column(tokens, parse_repeat_until_body[1])
    set parse_repeat_until_cond to parse_expression(tokens, parse_repeat_until_body[1] + 1, 0, 0)
    set parse_repeat_until_out to [{s: "repeatuntil", l: line, col: column, t: parse_repeat_until_body[0], c: parse_repeat_until_cond[0], cl: parse_repeat_until_line, cc: parse_repeat_until_col}, parse_repeat_until_cond[1]]
    give back parse_repeat_until_out
end

to parse_repeat_body(tokens, pos, depth, line, column, count)
    set parse_repeat_body_p to expect_kind(tokens, pos, "times")
    set parse_repeat_body_inner to parse_block_body(tokens, parse_repeat_body_p, check_depth(line, depth + 1, "blocks"), ["end"])
    set parse_repeat_body_q to expect_kind(tokens, parse_repeat_body_inner[1], "end")
    set parse_repeat_body_out to [{s: "repeat", l: line, col: column, e: count, t: parse_repeat_body_inner[0]}, parse_repeat_body_q]
    give back parse_repeat_body_out
end

// Whether the statement at `pos` is `when <expr> ...`.
to when_statement_ahead(tokens, pos)
    set when_statement_ahead_yes to no
    if word_at(tokens, pos) is "when" then
        if is_expression_start(tokens, pos + 1) then
            set when_statement_ahead_yes to yes
        end
    end
    give back when_statement_ahead_yes
end

// `when <value> matches <pattern> [if <guard>] then ... otherwise ... end`.
to parse_when(tokens, pos, depth, line, column)
    set parse_when_value to parse_expression(tokens, pos + 1, 0, 0)
    give back parse_when_arms(tokens, skip_newlines(tokens, parse_when_value[1]), depth, line, column, parse_when_value[0], [])
end

// The `matches` arms of one `when`, in a loop whose arm list and cursor are
// parameters: a wide `when` with hundreds of arms must not spend a call frame
// per arm, and a nested `when` in an arm body must not overwrite the outer arm
// list or cursor. The arm body's result is handed to `parse_when_arm_body_done`
// as a parameter, never read back from a program-wide name after the call.
to parse_when_arms(tokens, pos, depth, line, column, value, arms)
    set pos to skip_newlines(tokens, pos)
    while word_at(tokens, pos) is "matches"
        set parse_when_arms_step to parse_when_arms_after_arm(tokens, arms, parse_when_arm(tokens, pos + 1, depth, line))
        set arms to parse_when_arms_step[0]
        set pos to parse_when_arms_step[1]
    end
    if word_at(tokens, pos) is "otherwise" then
        give back parse_when_otherwise(tokens, skip_newlines(tokens, pos + 1), depth, line, column, value, arms)
    end
    if length(arms) is 0 then
        refuse(token_line(tokens, pos), "A 'when' statement needs at least one 'matches' arm before 'otherwise' or 'end'")
    end
    set parse_when_arms_end to expect_kind(tokens, pos, "end")
    give back [{s: "when", l: line, col: column, v: value, arms: arms, o: [], ho: no}, parse_when_arms_end]
end

// The arm result is a parameter, and this helper never recurses, so a nested
// `when` in the arm body cannot overwrite the outer arm's parse result.
to parse_when_arms_after_arm(tokens, arms, arm_r)
    give back [push(arms, arm_r[0]), skip_newlines(tokens, arm_r[1])]
end

// One `matches` arm, as `[arm record, position after its body]`.
to parse_when_arm(tokens, pos, depth, line)
    set parse_when_arm_pattern to parse_pattern(tokens, pos)
    if token_kind(tokens, parse_when_arm_pattern[1]) is "if" then
        give back parse_when_arm_guard(tokens, parse_when_arm_pattern[1] + 1, depth, line, parse_when_arm_pattern[0])
    end
    give back parse_when_arm_then(tokens, parse_when_arm_pattern[1], depth, line, parse_when_arm_pattern[0], nothing)
end

to parse_when_arm_guard(tokens, pos, depth, line, pattern)
    set parse_when_arm_guard_r to parse_expression(tokens, pos, 0, 0)
    give back parse_when_arm_then(tokens, parse_when_arm_guard_r[1], depth, line, pattern, parse_when_arm_guard_r[0])
end

to parse_when_arm_then(tokens, pos, depth, line, pattern, guard)
    set parse_when_arm_then_kind to expect_kind(tokens, skip_newlines(tokens, pos), "then")
    give back parse_when_arm_body_done(pattern, guard, parse_when_arm_body(tokens, skip_newlines(tokens, parse_when_arm_then_kind), depth, line))
end

to parse_when_arm_body_done(pattern, guard, body_r)
    give back [{p: pattern, g: guard, t: body_r[0]}, body_r[1]]
end

to parse_when_otherwise(tokens, pos, depth, line, column, value, arms)
    give back parse_when_otherwise_body(tokens, depth, line, column, value, arms, parse_when_arm_body(tokens, pos, depth, line))
end

to parse_when_otherwise_body(tokens, depth, line, column, value, arms, body_r)
    set parse_when_otherwise_body_pos to skip_newlines(tokens, body_r[1])
    if length(arms) is 0 then
        refuse(token_line(tokens, parse_when_otherwise_body_pos), "A 'when' statement needs at least one 'matches' arm before 'otherwise' or 'end'")
    end
    set parse_when_otherwise_body_end to expect_kind(tokens, parse_when_otherwise_body_pos, "end")
    give back [{s: "when", l: line, col: column, v: value, arms: arms, o: body_r[0], ho: yes}, parse_when_otherwise_body_end]
end

// The body of one `when` arm. The loop state is in parameters so a nested
// `when` parsed by `parse_statement` cannot overwrite it, and the arm spends
// one level of the same 64-level block budget stage 1 charges. The budget is
// reported at `line`, the `when` statement's own line, because stage 1 enters
// the block while the cursor still sits on `when`; using the first body token
// would name a different line for an arm that starts on the next line.
to parse_when_arm_body(tokens, pos, depth, line)
    give back parse_when_arm_statements(tokens, skip_newlines(tokens, pos), check_depth(line, depth + 1, "blocks"), [], no)
end

to parse_when_arm_statements(tokens, pos, depth, body, done)
    while done is no
        if at_when_arm_end(tokens, pos) then
            set done to yes
        else
            set parse_when_arm_statements_step to parse_when_arm_statements_after(tokens, body, parse_statement(tokens, pos, depth, token_line(tokens, pos), token_column(tokens, pos)))
            set body to parse_when_arm_statements_step[0]
            set pos to parse_when_arm_statements_step[1]
        end
    end
    give back [body, pos]
end

// The statement result is a parameter, so a nested `when` in that statement
// cannot overwrite the outer body accumulator or continuation.
to parse_when_arm_statements_after(tokens, body, stmt_r)
    if stmt_r[0] is nothing then
        give back [body, skip_newlines(tokens, stmt_r[1])]
    end
    give back [push(body, stmt_r[0]), skip_newlines(tokens, stmt_r[1])]
end

to at_when_arm_end(tokens, pos)
    set at_when_arm_end_yes to no
    if word_at(tokens, pos) is "matches" then
        set at_when_arm_end_yes to yes
    end
    if word_at(tokens, pos) is "otherwise" then
        set at_when_arm_end_yes to yes
    end
    if token_kind(tokens, pos) is "end" then
        set at_when_arm_end_yes to yes
    end
    if token_kind(tokens, pos) is "eof" then
        set at_when_arm_end_yes to yes
    end
    give back at_when_arm_end_yes
end

to parse_pattern(tokens, pos)
    set parse_pattern_r to parse_pattern_at(tokens, pos, 0)
    set parse_pattern_names to pattern_bindings(parse_pattern_r[0])
    set parse_pattern_seen to []
    for each each_pattern_name in parse_pattern_names
        if contains(parse_pattern_seen, each_pattern_name) then
            refuse(token_line(tokens, parse_pattern_r[1]), "A pattern may not bind '" + bytes.text(each_pattern_name) + "' twice; rename one of them")
        end
        set parse_pattern_seen to push(parse_pattern_seen, each_pattern_name)
    end
    give back parse_pattern_r
end

to parse_pattern_at(tokens, pos, depth)
    if depth > 64 then
        refuse(token_line(tokens, pos), "pattern nests more than 64 levels deep")
    end
    set parse_pattern_at_k to token_kind(tokens, pos)
    if parse_pattern_at_k is "lbrack" then
        give back parse_list_pattern(tokens, pos, depth)
    end
    if parse_pattern_at_k is "lbrace" then
        give back parse_record_pattern(tokens, pos, depth)
    end
    give back parse_pattern_at_leaf(tokens, pos, parse_pattern_at_k)
end

// The token kind is a parameter and this helper never recurses, so a nested
// list or record pattern parsed by `parse_pattern_at` cannot change which
// branch the outer pattern takes.
to parse_pattern_at_leaf(tokens, pos, k)
    if k is "num" then
        give back [{pk: "num", v: tokens[pos].v, nz: no}, pos + 1]
    end
    if k is "minus" then
        if token_kind(tokens, pos + 1) is "num" then
            // Match stage 1's unary negation of the literal: `-0` and `-0.0`
            // produce negative zero, whose sign bit must reach the pattern
            // constant even though `0 - 0` evaluates to positive zero here.
            set parse_pattern_leaf_value to tokens[pos + 1].v
            set parse_pattern_leaf_negzero to no
            if parse_pattern_leaf_value is 0 then
                set parse_pattern_leaf_negzero to yes
            else
                set parse_pattern_leaf_value to 0 - parse_pattern_leaf_value
            end
            give back [{pk: "num", v: parse_pattern_leaf_value, nz: parse_pattern_leaf_negzero}, pos + 2]
        end
        refuse(token_line(tokens, pos + 1), "Expected a number after '-' in a pattern")
    end
    if k is "text" then
        give back [{pk: "text", b: tokens[pos].b}, pos + 1]
    end
    if k is "yes" then
        give back [{pk: "yesno", v: yes}, pos + 1]
    end
    if k is "no" then
        give back [{pk: "yesno", v: no}, pos + 1]
    end
    if k is "nothing" then
        give back [{pk: "nothing"}, pos + 1]
    end
    if k is "id" then
        give back [{pk: "bind", n: tokens[pos].b}, pos + 1]
    end
    if k is "eof" then
        refuse(token_line(tokens, pos), "Expected a pattern but got Eof")
    end
    refuse(token_line(tokens, pos), "Expected a pattern but got " + token_spelling(tokens, pos))
end

to at_rest_marker(tokens, pos)
    set at_rest_marker_yes to no
    if token_kind(tokens, pos) is "dot" then
        if token_kind(tokens, pos + 1) is "dot" then
            if token_kind(tokens, pos + 2) is "dot" then
                set at_rest_marker_yes to yes
            end
        end
    end
    give back at_rest_marker_yes
end

to parse_list_pattern(tokens, pos, depth)
    give back parse_list_pattern_items(tokens, pos + 1, depth, [], [], no)
end

// The cursor, items, rest binding and done flag are parameters so a nested list
// pattern parsed by `parse_pattern_at` cannot overwrite the outer list's state.
to parse_list_pattern_items(tokens, pos, depth, items, rest, done)
    while done is no
        set pos to skip_newlines(tokens, pos)
        if token_kind(tokens, pos) is "rbrack" then
            set pos to pos + 1
            set done to yes
        else
            if at_rest_marker(tokens, pos) then
                set pos to pos + 3
                if token_kind(tokens, pos) is not "id" then
                    refuse(token_line(tokens, pos), "Expected a name after '...' in a list pattern")
                end
                set rest to tokens[pos].b
                set pos to skip_newlines(tokens, pos + 1)
                if token_kind(tokens, pos) is "comma" then
                    set pos to skip_newlines(tokens, pos + 1)
                end
                if token_kind(tokens, pos) is not "rbrack" then
                    refuse(token_line(tokens, pos), "A rest pattern '...name' must be the last element of a list pattern")
                end
                set pos to pos + 1
                set done to yes
            else
                set parse_list_pattern_items_step to parse_list_pattern_items_after(tokens, items, parse_pattern_at(tokens, pos, depth + 1))
                set items to parse_list_pattern_items_step[0]
                set pos to parse_list_pattern_items_step[1]
            end
        end
    end
    give back [{pk: "list", items: items, rest: rest}, pos]
end

// The parsed element is a parameter and this helper never recurses, so a nested
// pattern cannot overwrite the element the outer list is appending.
to parse_list_pattern_items_after(tokens, items, item_r)
    set parse_list_pattern_items_after_items to push(items, item_r[0])
    set parse_list_pattern_items_after_pos to skip_newlines(tokens, item_r[1])
    if token_kind(tokens, parse_list_pattern_items_after_pos) is "comma" then
        give back [parse_list_pattern_items_after_items, parse_list_pattern_items_after_pos + 1]
    end
    if token_kind(tokens, parse_list_pattern_items_after_pos) is "rbrack" then
        give back [parse_list_pattern_items_after_items, parse_list_pattern_items_after_pos]
    end
    refuse(token_line(tokens, parse_list_pattern_items_after_pos), "Expected ',' or ']' after a list pattern element")
end

to parse_record_pattern(tokens, pos, depth)
    give back parse_record_pattern_fields(tokens, pos + 1, depth, [], nothing, no)
end

// The cursor, fields, current key and done flag are parameters so a nested
// record pattern parsed for a field value cannot overwrite the outer record's
// state or its field name. `key` starts as `nothing`, never `[]`: an empty
// text literal is a valid field name whose token bytes are an empty list.
to parse_record_pattern_fields(tokens, pos, depth, fields, key, done)
    while done is no
        set pos to skip_newlines(tokens, pos)
        if token_kind(tokens, pos) is "rbrace" then
            set pos to pos + 1
            set done to yes
        else
            set key to nothing
            if token_kind(tokens, pos) is "id" then
                set key to tokens[pos].b
            end
            if token_kind(tokens, pos) is "text" then
                set key to tokens[pos].b
            end
            if type_of(key) is "nothing" then
                refuse(token_line(tokens, pos), "Expected a field name in a record pattern")
            end
            set pos to skip_newlines(tokens, pos + 1)
            if token_kind(tokens, pos) is not "colon" then
                refuse(token_line(tokens, pos), "Expected ':' after '" + bytes.text(key) + "' in a record pattern")
            end
            set parse_record_pattern_fields_step to parse_record_pattern_fields_after(tokens, key, fields, parse_pattern_at(tokens, skip_newlines(tokens, pos + 1), depth + 1))
            set fields to parse_record_pattern_fields_step[0]
            set pos to parse_record_pattern_fields_step[1]
        end
    end
    give back [{pk: "record", fields: fields}, pos]
end

// The parsed field value is a parameter and this helper never recurses, so a
// nested pattern cannot overwrite the outer field name or fields list.
to parse_record_pattern_fields_after(tokens, key, fields, value_r)
    set parse_record_pattern_fields_after_fields to push(fields, {k: key, p: value_r[0]})
    set parse_record_pattern_fields_after_pos to skip_newlines(tokens, value_r[1])
    if token_kind(tokens, parse_record_pattern_fields_after_pos) is "comma" then
        give back [parse_record_pattern_fields_after_fields, parse_record_pattern_fields_after_pos + 1]
    end
    if token_kind(tokens, parse_record_pattern_fields_after_pos) is "rbrace" then
        give back [parse_record_pattern_fields_after_fields, parse_record_pattern_fields_after_pos]
    end
    refuse(token_line(tokens, parse_record_pattern_fields_after_pos), "Expected ',' or '}' after a record pattern field")
end

// Pattern binding names, in traversal order, for the duplicate-binding check.
// Every list of items is walked by a loop with the accumulator in a parameter,
// for the reason `parse_statements` gives: a pattern may hold more items than
// the call-depth limit allows frames for, while only list/record nesting itself
// consumes call depth (and `parse_pattern_at` bounds that).
to pattern_bindings(pat)
    set pattern_bindings_out to []
    if pat.pk is "bind" then
        set pattern_bindings_out to [pat.n]
    end
    if pat.pk is "list" then
        set pattern_bindings_out to pattern_bindings_list(pat.items, 0, pat.rest, [])
    end
    if pat.pk is "record" then
        set pattern_bindings_out to pattern_bindings_fields(pat.fields, 0, [])
    end
    give back pattern_bindings_out
end

to pattern_bindings_list(items, i, rest, acc)
    while i < length(items)
        set acc to pattern_bindings_join(acc, pattern_bindings(items[i]))
        set i to i + 1
    end
    if length(rest) > 0 then
        set acc to push(acc, rest)
    end
    give back acc
end

to pattern_bindings_fields(fields, i, acc)
    while i < length(fields)
        set acc to pattern_bindings_join(acc, pattern_bindings(fields[i].p))
        set i to i + 1
    end
    give back acc
end

to pattern_bindings_join(first, second)
    set pattern_bindings_join_out to first
    for each each_pattern_binding in second
        set pattern_bindings_join_out to push(pattern_bindings_join_out, each_pattern_binding)
    end
    give back pattern_bindings_join_out
end

// The encoded bytes of a `Constant::Pattern`, as `write_pattern` writes them.
// Item and field lists use the same loop-plus-parameter shape as the binding
// walk above, so a long pattern never recurses once per element; the
// accumulator never changes its meaning across a nested `encode_pattern` call.
to encode_pattern(pat)
    set encode_pattern_out to []
    if pat.pk is "num" then
        set encode_pattern_out to cat([0], number_bytes(pat.v, pat.nz))
    end
    if pat.pk is "text" then
        set encode_pattern_out to cat([1], cat(u32_le(length(pat.b)), pat.b))
    end
    if pat.pk is "yesno" then
        set encode_pattern_out to [2, 1]
        if pat.v is no then
            set encode_pattern_out to [2, 0]
        end
    end
    if pat.pk is "nothing" then
        set encode_pattern_out to [3]
    end
    if pat.pk is "bind" then
        set encode_pattern_out to cat([4], cat(u32_le(length(pat.n)), pat.n))
    end
    if pat.pk is "list" then
        set encode_pattern_out to encode_pattern_list(pat.items, 0, pat.rest, cat([5], u32_le(length(pat.items))))
    end
    if pat.pk is "record" then
        set encode_pattern_out to encode_pattern_record(pat.fields, 0, cat([6], u32_le(length(pat.fields))))
    end
    give back encode_pattern_out
end

to encode_pattern_list(items, i, rest, acc)
    while i < length(items)
        set acc to cat(acc, encode_pattern(items[i]))
        set i to i + 1
    end
    if length(rest) > 0 then
        give back cat(cat(acc, [1]), cat(u32_le(length(rest)), rest))
    end
    give back cat(acc, [0])
end

to encode_pattern_record(fields, i, acc)
    while i < length(fields)
        set acc to cat(acc, cat(cat(u32_le(length(fields[i].k)), fields[i].k), encode_pattern(fields[i].p)))
        set i to i + 1
    end
    give back acc
end

// `while <expr> ... end` — no `then`: `while` takes the condition and the body.
to parse_while(tokens, pos, depth, line, column)
    set parse_while_cond to parse_expression(tokens, pos + 1, 0, 0)
    give back parse_while_body(tokens, parse_while_cond[1], depth, line, column, parse_while_cond[0])
end

to parse_while_body(tokens, pos, depth, line, column, cond)
    set parse_while_body_inner to parse_block_body(tokens, pos, check_depth(line, depth + 1, "blocks"), ["end"])
    set parse_while_body_q to expect_kind(tokens, parse_while_body_inner[1], "end")
    set parse_while_body_out to [{s: "while", l: line, col: column, c: cond, t: parse_while_body_inner[0]}, parse_while_body_q]
    give back parse_while_body_out
end

// `to name(params) ... end`
to parse_function(tokens, pos, depth, line, column)
    give back parse_callable(tokens, pos + 1, check_depth(line, depth + 1, "blocks"), line, column, "function")
end

// `to can name(params) ... end` inside an object body. `can` is optional
// because SPEC.md writes the constructor without it.
to parse_method(tokens, pos, depth, line, column)
    set parse_method_out to nothing
    if token_kind(tokens, pos + 1) is "can" then
        set parse_method_out to parse_callable(tokens, pos + 2, depth, line, column, "method")
    end
    if type_of(parse_method_out) is "nothing" then
        set parse_method_out to parse_callable(tokens, pos + 1, depth, line, column, "method")
    end
    give back parse_method_out
end

// The shared tail of `to name(...)` and `to can name(...)`.
to parse_callable(tokens, pos, depth, line, column, kind)
    if token_kind(tokens, pos) is not "id" then
        refuse(token_line(tokens, pos), "expected a function name")
    end
    give back parse_callable_params(tokens, pos + 1, depth, line, column, kind, tokens[pos].b)
end

to parse_callable_params(tokens, pos, depth, line, column, kind, name)
    set parse_callable_params_out to nothing
    if token_kind(tokens, pos) is "lparen" then
        set parse_callable_params_out to parse_callable_args(tokens, pos + 1, depth, line, column, kind, name, [])
    end
    if type_of(parse_callable_params_out) is "nothing" then
        set parse_callable_params_body to parse_block_body(tokens, pos, depth, ["end"])
        set parse_callable_params_q to expect_kind(tokens, parse_callable_params_body[1], "end")
        set parse_callable_params_out to [{s: kind, l: line, col: column, n: name, ps: [], t: parse_callable_params_body[0]}, parse_callable_params_q]
    end
    give back parse_callable_params_out
end

// The `(a, b)` of a callable, when it has one. The list is optional, so
// `to f give back 1 end` and `to f() give back 1 end` are the same function.
to parse_callable_args(tokens, pos, depth, line, column, kind, name, params)
    set parse_callable_args_out to nothing
    if token_kind(tokens, pos) is "id" then
        set parse_callable_args_next to push(params, tokens[pos].b)
        set parse_callable_args_p to pos + 1
        if token_kind(tokens, parse_callable_args_p) is "comma" then
            set parse_callable_args_out to parse_callable_args(tokens, parse_callable_args_p + 1, depth, line, column, kind, name, parse_callable_args_next)
        end
        if type_of(parse_callable_args_out) is "nothing" then
            set parse_callable_args_q to expect_kind(tokens, parse_callable_args_p, "rparen")
            set parse_callable_args_out to parse_callable_finish(tokens, parse_callable_args_q, depth, line, column, kind, name, parse_callable_args_next)
        end
    end
    if type_of(parse_callable_args_out) is "nothing" then
        set parse_callable_args_q to expect_kind(tokens, pos, "rparen")
        set parse_callable_args_out to parse_callable_finish(tokens, parse_callable_args_q, depth, line, column, kind, name, params)
    end
    give back parse_callable_args_out
end

to parse_callable_finish(tokens, pos, depth, line, column, kind, name, params)
    set parse_callable_finish_body to parse_block_body(tokens, pos, depth, ["end"])
    set parse_callable_finish_q to expect_kind(tokens, parse_callable_finish_body[1], "end")
    set parse_callable_finish_out to [{s: kind, l: line, col: column, n: name, ps: params, t: parse_callable_finish_body[0]}, parse_callable_finish_q]
    give back parse_callable_finish_out
end

// `has name [default <expr>]`. `default` is not a keyword, so it is matched by
// name, as stage 1 does.
to parse_has(tokens, pos, line, column)
    if token_kind(tokens, pos + 1) is not "id" then
        refuse(line, "expected a field name after 'has'")
    end
    set parse_has_out to nothing
    if word_at(tokens, pos + 2) is "default" then
        set parse_has_r to parse_expression(tokens, pos + 3, 0, 0)
        set parse_has_out to [{s: "has", l: line, col: column, n: tokens[pos + 1].b, d: parse_has_r[0]}, parse_has_r[1]]
    end
    if type_of(parse_has_out) is "nothing" then
        set parse_has_out to [{s: "has", l: line, col: column, n: tokens[pos + 1].b, d: nothing}, pos + 2]
    end
    give back parse_has_out
end

// An object body splits: `has` and `to can` are declarations the object reads,
// and everything else is a statement of the enclosing block. The codegen makes
// the same split, so the two agree about which half a statement lands in.
to parse_object(tokens, pos, depth, line, column)
    if token_kind(tokens, pos + 1) is not "id" then
        refuse(line, "expected an object name")
    end
    give back parse_object_parent(tokens, pos + 2, depth, line, column, tokens[pos + 1].b)
end

to parse_object_parent(tokens, pos, depth, line, column, name)
    set parse_object_parent_out to nothing
    if token_kind(tokens, pos) is "extends" then
        if token_kind(tokens, pos + 1) is not "id" then
            refuse(line, "expected a parent object name")
        end
        set parse_object_parent_out to parse_object_body(tokens, pos + 2, depth, line, column, name, tokens[pos + 1].b)
    end
    if type_of(parse_object_parent_out) is "nothing" then
        set parse_object_parent_out to parse_object_body(tokens, pos, depth, line, column, name, [])
    end
    give back parse_object_parent_out
end

to parse_object_body(tokens, pos, depth, line, column, name, parent)
    give back parse_object_statements(tokens, skip_newlines(tokens, pos), depth, line, column, name, parent, [])
end

to parse_object_statements(tokens, pos, depth, line, column, name, parent, body)
    set parse_object_statements_p to skip_newlines(tokens, pos)
    set parse_object_statements_out to nothing
    if token_kind(tokens, parse_object_statements_p) is "end" then
        set parse_object_statements_out to parse_object_finish(tokens, parse_object_statements_p + 1, line, column, name, parent, body)
    end
    if token_kind(tokens, parse_object_statements_p) is "eof" then
        refuse(line, "expected 'end' to close the object")
    end
    if type_of(parse_object_statements_out) is "nothing" then
        set parse_object_statements_r to parse_object_member(tokens, parse_object_statements_p, depth, line)
        set parse_object_statements_next to body
        if parse_object_statements_r[0] is not nothing then
            set parse_object_statements_next to push(body, parse_object_statements_r[0])
        end
        set parse_object_statements_out to parse_object_statements(tokens, parse_object_statements_r[1], depth, line, column, name, parent, parse_object_statements_next)
    end
    give back parse_object_statements_out
end

// One member of an object body: a `has`, a `to can`, or an ordinary statement.
to parse_object_member(tokens, pos, depth, line)
    set parse_object_member_out to nothing
    // A `has` and a `to can` are lines of their own: each carries the line it
    // was written on, not the line of the `object` above it.
    if token_kind(tokens, pos) is "has" then
        set parse_object_member_out to parse_has(tokens, pos, token_line(tokens, pos), token_column(tokens, pos))
    end
    if token_kind(tokens, pos) is "to" then
        set parse_object_member_out to parse_method(tokens, pos, depth, token_line(tokens, pos), token_column(tokens, pos))
    end
    if token_kind(tokens, pos) is not "has" then
        if token_kind(tokens, pos) is not "to" then
            set parse_object_member_out to parse_statement(tokens, pos, depth, token_line(tokens, pos), token_column(tokens, pos))
        end
    end
    give back parse_object_member_out
end

to parse_object_finish(tokens, pos, line, column, name, parent, body)
    set parse_object_finish_out to [{s: "object", l: line, col: column, n: name, parent: parent, t: body}, pos]
    give back parse_object_finish_out
end

// `try ... catch ... finally ... end`
to parse_try(tokens, pos, depth, line, column)
    set parse_try_body to parse_block_body(tokens, pos + 1, check_depth(line, depth + 1, "blocks"), ["catch", "finally", "end"])
    give back parse_try_catch(tokens, parse_try_body[1], depth, line, column, parse_try_body[0])
end

to parse_try_catch(tokens, pos, depth, line, column, body)
    set parse_try_catch_out to nothing
    if token_kind(tokens, pos) is "catch" then
        set parse_try_catch_out to parse_try_catch_body(tokens, pos + 1, depth, line, column, body, [], [])
    end
    if type_of(parse_try_catch_out) is "nothing" then
        set parse_try_catch_out to parse_try_finally(tokens, pos, depth, line, column, body, [], [], [])
    end
    give back parse_try_catch_out
end

to parse_try_catch_body(tokens, pos, depth, line, column, body, catch_name, catch_kind)
    set parse_try_catch_body_out to nothing
    // `catch error of <Type> [name]` — the word `of` and the kind after it on
    // the same line as `error`. Read before the arms below, because `of` is a
    // word the lexer hands back as an identifier and the arm for a plain binder
    // would take it: a typed handler would bind the name `of` and leave the kind
    // a statement of its own, which is what this used to do.
    set parse_try_catch_body_out to parse_try_catch_typed(tokens, pos, depth, line, column, body)
    // `catch error <name>` — the word `error` with a second identifier after it
    // on the same line — binds the name after it. Same rule as the Rust parser:
    // `catch error` on its own still binds a name spelled `error`.
    if type_of(parse_try_catch_body_out) is "nothing" then
        if word_at(tokens, pos) is "error" then
            if token_kind(tokens, pos + 1) is "id" then
                if token_line(tokens, pos + 1) is token_line(tokens, pos) then
                    set parse_try_catch_body_out to parse_try_catch_body_tail(tokens, pos + 2, depth, line, column, body, tokens[pos + 1].b, catch_kind)
                end
            end
        end
    end
    if type_of(parse_try_catch_body_out) is "nothing" then
        if token_kind(tokens, pos) is "id" then
            set parse_try_catch_body_out to parse_try_catch_body_tail(tokens, pos + 1, depth, line, column, body, tokens[pos].b, catch_kind)
        end
    end
    if type_of(parse_try_catch_body_out) is "nothing" then
        set parse_try_catch_body_out to parse_try_catch_body_tail(tokens, pos, depth, line, column, body, catch_name, catch_kind)
    end
    give back parse_try_catch_body_out
end

// The typed handler, and `nothing` when the tokens are not one — so the caller
// falls through to the plain arms rather than binding the name `of`.
to parse_try_catch_typed(tokens, pos, depth, line, column, body)
    set parse_try_catch_typed_of to no
    if word_at(tokens, pos) is "error" then
        if word_at(tokens, pos + 1) is "of" then
            if token_line(tokens, pos + 1) is token_line(tokens, pos) then
                set parse_try_catch_typed_of to yes
            end
        end
    end
    set parse_try_catch_typed_out to nothing
    if parse_try_catch_typed_of is yes then
        // `catch error of` with no kind after it is refused rather than read as
        // a binder: `of` names a kind or it is a refusal, and stage 1 refuses it
        // the same way.
        set parse_try_catch_typed_kind to failure_kind_at(tokens, pos + 2, pos)
        // No name after the kind: the handler binds the word `error`, which is
        // where the untyped handler binds it too. As bytes, like every other
        // name a block header is written with — the encoder writes them as they
        // are, and a text would be written as nothing at all.
        set parse_try_catch_typed_name to bytes.from_text("error")
        set parse_try_catch_typed_q to pos + 3
        if token_kind(tokens, pos + 3) is "id" then
            if token_line(tokens, pos + 3) is token_line(tokens, pos) then
                set parse_try_catch_typed_name to tokens[pos + 3].b
                set parse_try_catch_typed_q to pos + 4
            end
        end
        set parse_try_catch_typed_out to parse_try_catch_body_tail(tokens, parse_try_catch_typed_q, depth, line, column, body, parse_try_catch_typed_name, parse_try_catch_typed_kind)
    end
    give back parse_try_catch_typed_out
end

// The kind written after `of`, refused unless it is one of the four names a
// program may write: the same closed list `FailureKind::KINDS` is in stage 1
// (`src/failure.rs`), refused the same way, because a handler naming a kind that
// does not exist would compile to a block matching nothing at all.
to failure_kind_at(tokens, pos, of_pos)
    set failure_kind_at_name to 0
    set failure_kind_at_name to ""
    set failure_kind_at_ok to no
    if token_kind(tokens, pos) is "id" then
        if token_line(tokens, pos) is token_line(tokens, of_pos) then
            set failure_kind_at_name to bytes.text(tokens[pos].b)
            if failure_kind_at_name is "Error" then
                set failure_kind_at_ok to yes
            end
            if failure_kind_at_name is "Runtime" then
                set failure_kind_at_ok to yes
            end
            if failure_kind_at_name is "Io" then
                set failure_kind_at_ok to yes
            end
            if failure_kind_at_name is "Limit" then
                set failure_kind_at_ok to yes
            end
        end
    end
    if failure_kind_at_ok is no then
        if length(failure_kind_at_name) > 0 then
            refuse(token_line(tokens, pos), "'" + failure_kind_at_name + "' is not a failure kind; a catch matches Error, Runtime, Io, Limit")
        end
        refuse(token_line(tokens, pos), "expected a failure kind after 'of'; a catch matches Error, Runtime, Io, Limit")
    end
    give back tokens[pos].b
end

to parse_try_catch_body_tail(tokens, pos, depth, line, column, body, catch_name, catch_kind)
    set parse_try_catch_body_tail_inner to parse_block_body(tokens, pos, depth, ["finally", "end"])
    set parse_try_catch_body_tail_out to nothing
    set parse_try_catch_body_tail_out to parse_try_finally(tokens, parse_try_catch_body_tail_inner[1], depth, line, column, body, catch_name, catch_kind, parse_try_catch_body_tail_inner[0])
    give back parse_try_catch_body_tail_out
end

to parse_try_finally(tokens, pos, depth, line, column, body, catch_name, catch_kind, catch_body)
    set parse_try_finally_out to nothing
    if token_kind(tokens, pos) is "finally" then
        set parse_try_finally_inner to parse_block_body(tokens, pos + 1, depth, ["end"])
        set parse_try_finally_q to expect_kind(tokens, parse_try_finally_inner[1], "end")
        set parse_try_finally_out to [{s: "try", l: line, col: column, t: body, cn: catch_name, ck: catch_kind, c: catch_body, f: parse_try_finally_inner[0]}, parse_try_finally_q]
    end
    if type_of(parse_try_finally_out) is "nothing" then
        set parse_try_finally_q to expect_kind(tokens, pos, "end")
        set parse_try_finally_out to [{s: "try", l: line, col: column, t: body, cn: catch_name, ck: catch_kind, c: catch_body, f: []}, parse_try_finally_q]
    end
    give back parse_try_finally_out
end

// `module NAME ... end`
to parse_module(tokens, pos, depth, line, column)
    if token_kind(tokens, pos + 1) is not "id" then
        refuse(line, "expected a module name")
    end
    set parse_module_body to parse_block_body(tokens, pos + 2, check_depth(line, depth + 1, "blocks"), ["end"])
    set parse_module_q to expect_kind(tokens, parse_module_body[1], "end")
    append("G_MODULE_NAMES", tokens[pos + 1].b)
    set parse_module_out to [{s: "module", l: line, col: column, n: tokens[pos + 1].b, t: parse_module_body[0]}, parse_module_q]
    give back parse_module_out
end

// `export name, ...` or `export all`.
to parse_export(tokens, pos, line, column)
    set parse_export_out to nothing
    if word_at(tokens, pos) is "all" then
        set parse_export_out to parse_export_more(tokens, pos + 1, line, column, [], yes)
    end
    if type_of(parse_export_out) is "nothing" then
        if token_kind(tokens, pos) is "id" then
            set parse_export_out to parse_export_more(tokens, pos + 1, line, column, [tokens[pos].b], no)
        end
    end
    if type_of(parse_export_out) is "nothing" then
        refuse(token_line(tokens, pos), "expected a name to export after 'export'")
    end
    give back parse_export_out
end

to parse_export_more(tokens, pos, line, column, names, all)
    set parse_export_more_out to nothing
    if token_kind(tokens, pos) is "comma" then
        set parse_export_more_out to parse_export_more(tokens, pos + 1, line, column, names, all)
    end
    if type_of(parse_export_more_out) is "nothing" then
        set parse_export_more_out to [{s: "export", l: line, col: column, names: names, all: all}, pos]
    end
    give back parse_export_more_out
end

// `test "name" ... end`
to parse_test(tokens, pos, depth, line, column)
    set parse_test_out to nothing
    if token_kind(tokens, pos + 1) is "text" then
        set parse_test_out to parse_test_body(tokens, pos + 2, depth, line, column, tokens[pos + 1].b)
    end
    if type_of(parse_test_out) is "nothing" then
        if token_kind(tokens, pos + 1) is "id" then
            set parse_test_out to parse_test_body(tokens, pos + 2, depth, line, column, tokens[pos + 1].b)
        end
    end
    if type_of(parse_test_out) is "nothing" then
        refuse(line, "expected a test name")
    end
    give back parse_test_out
end

to parse_test_body(tokens, pos, depth, line, column, name)
    set parse_test_body_inner to parse_block_body(tokens, pos, check_depth(line, depth + 1, "blocks"), ["end"])
    set parse_test_body_q to expect_kind(tokens, parse_test_body_inner[1], "end")
    set parse_test_body_out to [{s: "test", l: line, col: column, n: name, t: parse_test_body_inner[0]}, parse_test_body_q]
    give back parse_test_body_out
end

// `expect <actual> to [be] <expected>`
to parse_expect(tokens, pos)
    set parse_expect_actual to parse_expression(tokens, pos, 0, 0)
    give back parse_expect_be(tokens, expect_kind(tokens, parse_expect_actual[1], "to"), parse_expect_actual[0])
end

to parse_expect_be(tokens, pos, actual)
    set parse_expect_be_p to pos
    if word_at(tokens, parse_expect_be_p) is "be" then
        set parse_expect_be_p to parse_expect_be_p + 1
    end
    set parse_expect_be_expected to parse_expression(tokens, parse_expect_be_p, 0, 0)
    set parse_expect_be_out to [[actual, parse_expect_be_expected[0]], parse_expect_be_expected[1]]
    give back parse_expect_be_out
end

// ---------------------------------------------------------------------------
// Expressions
//
// `Parser::parse_expression`: the precedence chain of `parse_or`..
// `parse_multiplication` as one function over five levels. Level 0 is `or`,
// 1 is `and`, 2 is comparison, 3 is `+ -`, 4 is `* / mod`, and 5 falls through to
// the unary and postfix forms. `level` walks the precedence chain; `depth`
// counts nesting, which is a different thing: one operator on level 0 is one
// nesting level in stage 1 and none of the six frames this function costs.
// ---------------------------------------------------------------------------

// `[node, next position]`
to parse_expression(tokens, pos, level, depth)
    if depth > 64 then
        refuse(token_line(tokens, pos), "expressions nest more than 64 levels deep")
    end
    set parse_expression_out to nothing
    if level is 5 then
        set parse_expression_out to parse_unary(tokens, pos, depth)
    end
    if type_of(parse_expression_out) is "nothing" then
        set parse_expression_out to parse_expression_rest(tokens, pos, level, depth)
    end
    give back parse_expression_out
end

// One precedence level's left operand, then the level's operators — as a tail
// recursion, so the node it is building is a parameter of the next step.
to parse_expression_rest(tokens, pos, level, depth)
    set parse_expression_rest_left to parse_expression(tokens, pos, level + 1, depth)
    give back parse_levels(tokens, parse_expression_rest_left[1], level, depth, parse_expression_rest_left[0])
end

// The operator loop of one level. The operator it read is handed to
// `parse_operand`, which hands it back: a name this compiler assigns is one
// program-wide name, and a nested parse would otherwise overwrite it between
// reading it and using it.
to parse_levels(tokens, pos, level, depth, node)
    set parse_levels_read to read_operator(tokens, pos, level)
    set parse_levels_kind to parse_levels_read[0]
    set parse_levels_width to parse_levels_read[1]
    set parse_levels_out to nothing
    if parse_levels_kind is "" then
        set parse_levels_out to [node, pos]
    end
    if type_of(parse_levels_out) is "nothing" then
        set parse_levels_step to parse_operand(tokens, pos + parse_levels_width, level + 1, depth, parse_levels_kind, parse_levels_width)
        set parse_levels_next to bin_node(parse_levels_step[2], node, parse_levels_step[0])
        set parse_levels_out to parse_levels(tokens, parse_levels_step[1], level, depth, parse_levels_next)
    end
    give back parse_levels_out
end

// `[node, position, operator kind, operator width]` — the operator in and the
// operator out, so that the caller can build the binary node with it after this
// call has returned.
to parse_operand(tokens, pos, level, depth, kind, width)
    set parse_operand_node to parse_expression(tokens, pos, level, depth)
    set parse_operand_out to [parse_operand_node[0], parse_operand_node[1], kind, width]
    give back parse_operand_out
end

// A binary node, built by a call so that `kind` — which the caller read before
// its own call and must use after — is read at the call rather than across it.
to bin_node(kind, left, right)
    set bin_node_out to {k: "bin", op: kind, l: left, r: right}
    give back bin_node_out
end

// The operator at `pos` for `level`, as `[op, tokens consumed]` — `["", 0]`
// when the level's operators are not what comes next.
to read_operator(tokens, pos, level)
    set read_operator_k to token_kind(tokens, pos)
    set read_operator_op to ""
    set read_operator_width to 0
    set read_operator_resolved to no

    if level is 2 then
        if read_operator_k is "is" then
            set read_operator_r to read_is_operator(tokens, pos)
            set read_operator_op to read_operator_r[0]
            set read_operator_width to read_operator_r[1]
            set read_operator_resolved to yes
        end
    end

    if read_operator_resolved is no then
        if level is 0 then
            if read_operator_k is "or" then
                set read_operator_op to "or"
                set read_operator_width to 1
            end
        end
        if level is 1 then
            if read_operator_k is "and" then
                set read_operator_op to "and"
                set read_operator_width to 1
            end
        end
        if level is 2 then
            if read_operator_k is "eq" then
                set read_operator_op to "eq"
                set read_operator_width to 1
            end
            if read_operator_k is "eqeq" then
                set read_operator_op to "eq"
                set read_operator_width to 1
            end
            if read_operator_k is "ne" then
                set read_operator_op to "ne"
                set read_operator_width to 1
            end
            if read_operator_k is "lt" then
                set read_operator_op to "lt"
                set read_operator_width to 1
            end
            if read_operator_k is "gt" then
                set read_operator_op to "gt"
                set read_operator_width to 1
            end
            if read_operator_k is "le" then
                set read_operator_op to "le"
                set read_operator_width to 1
            end
            if read_operator_k is "ge" then
                set read_operator_op to "ge"
                set read_operator_width to 1
            end
        end
        if level is 3 then
            if read_operator_k is "plus" then
                set read_operator_op to "add"
                set read_operator_width to 1
            end
            if read_operator_k is "minus" then
                set read_operator_op to "sub"
                set read_operator_width to 1
            end
        end
        if level is 4 then
            if read_operator_k is "star" then
                set read_operator_op to "mul"
                set read_operator_width to 1
            end
            if read_operator_k is "slash" then
                set read_operator_op to "div"
                set read_operator_width to 1
            end
            if read_operator_k is "mod" then
                set read_operator_op to "mod"
                set read_operator_width to 1
            end
        end
    end
    set read_operator_out to [read_operator_op, read_operator_width]
    give back read_operator_out
end

// The comparison that follows an `is`, in either its word form
// (`is greater than or equal to`) or its symbolic one (`is =`, `is not`). A
// word counts as an operator only when the whole phrase is there, so a variable
// named `greater` still compares for equality.
//
// The width is how many tokens the whole comparison consumes, `is` included,
// which is what the caller adds to the position it found the operator at.
to read_is_operator(tokens, pos)
    set read_is_operator_result to ""
    set read_is_operator_width to 0
    set read_is_operator_first to word_at(tokens, pos + 1)
    set read_is_operator_second to word_at(tokens, pos + 2)
    set read_is_operator_k to token_kind(tokens, pos + 1)

    if read_is_operator_first is "equal" then
        if token_kind(tokens, pos + 2) is "to" then
            set read_is_operator_result to "eq"
            set read_is_operator_width to 3
        end
    end
    if read_is_operator_first is "greater" then
        if read_is_operator_second is "than" then
            set read_is_operator_result to "gt"
            set read_is_operator_width to 3
            if or_equal_to_ahead(tokens, pos + 3) then
                set read_is_operator_result to "ge"
                set read_is_operator_width to 6
            end
        end
    end
    if read_is_operator_first is "less" then
        if read_is_operator_second is "than" then
            set read_is_operator_result to "lt"
            set read_is_operator_width to 3
            if or_equal_to_ahead(tokens, pos + 3) then
                set read_is_operator_result to "le"
                set read_is_operator_width to 6
            end
        end
    end
    if read_is_operator_result is "" then
        if read_is_operator_k is "eq" then
            set read_is_operator_result to "eq"
            set read_is_operator_width to 2
        end
        if read_is_operator_k is "eqeq" then
            set read_is_operator_result to "eq"
            set read_is_operator_width to 2
        end
        if read_is_operator_k is "not" then
            set read_is_operator_result to "ne"
            set read_is_operator_width to 2
        end
        if read_is_operator_k is "in" then
            set read_is_operator_result to "in"
            set read_is_operator_width to 2
        end
    end
    // A bare `is` is equality, and is the only token it consumes.
    if read_is_operator_result is "" then
        set read_is_operator_result to "eq"
        set read_is_operator_width to 1
    end
    set read_is_operator_out to [read_is_operator_result, read_is_operator_width]
    give back read_is_operator_out
end

// Whether the whole `or equal to` tail of a compound comparison is there. It is
// matched as one phrase rather than as an `or`, so `x is greater than or equal
// to y` is one comparison and not `(x is greater than y) or equal to y`.
to or_equal_to_ahead(tokens, pos)
    set or_equal_to_ahead_found to no
    if token_kind(tokens, pos) is "or" then
        if word_at(tokens, pos + 1) is "equal" then
            if token_kind(tokens, pos + 2) is "to" then
                set or_equal_to_ahead_found to yes
            end
        end
    end
    give back or_equal_to_ahead_found
end

// `not` and `-`, which bind tighter than every binary operator.
to parse_unary(tokens, pos, depth)
    set parse_unary_out to nothing
    if token_kind(tokens, pos) is "not" then
        set parse_unary_inner to parse_unary(tokens, pos + 1, depth + 1)
        set parse_unary_out to [{k: "un", op: "not", e: parse_unary_inner[0]}, parse_unary_inner[1]]
    end
    if type_of(parse_unary_out) is "nothing" then
        if token_kind(tokens, pos) is "minus" then
            set parse_unary_inner to parse_unary(tokens, pos + 1, depth + 1)
            set parse_unary_out to [{k: "un", op: "neg", e: parse_unary_inner[0]}, parse_unary_inner[1]]
        end
    end
    if type_of(parse_unary_out) is "nothing" then
        set parse_unary_out to parse_postfix(tokens, pos, depth)
    end
    give back parse_unary_out
end

// `.property`, `(args)` and `[index]`, each of which turns what has been parsed
// so far into something else. The expression parsed so far is a parameter of the
// next step, because a nested parse would overwrite a name kept in a variable.
to parse_postfix(tokens, pos, depth)
    set parse_postfix_base to parse_primary(tokens, pos, depth)
    give back parse_postfix_more(tokens, parse_postfix_base[1], depth, parse_postfix_base[0])
end

// The word `at` followed by an operand **on the same line**. Same rule as the
// Rust parser's `Parser::at_index_ahead`, and for the same reason: `at` is not a
// reserved word and must not become one, so `set at to 0`, `say at` and
// `xs at at` are the names they have always been. `is_operand_start`, not
// `is_expression_start`: the operand is read at level 3, so a token that level
// cannot read must not be swallowed as an index here.
to at_index_ahead(tokens, pos)
    set at_index_ahead_ok to no
    if word_at(tokens, pos) is "at" then
        if is_operand_start(tokens, pos + 1) then
            if token_line(tokens, pos + 1) is token_line(tokens, pos) then
                set at_index_ahead_ok to yes
            end
        end
    end
    give back at_index_ahead_ok
end

// The words `length of` on the same line — the only shape in which `length` is
// the worded form rather than the variable, the builtin, or a program's own
// binding of the name.
to length_of_ahead(tokens, pos)
    set length_of_ahead_ok to no
    if word_at(tokens, pos) is "length" then
        if word_at(tokens, pos + 1) is "of" then
            if token_line(tokens, pos + 1) is token_line(tokens, pos) then
                set length_of_ahead_ok to yes
            end
        end
    end
    give back length_of_ahead_ok
end

to parse_postfix_more(tokens, pos, depth, node)
    set parse_postfix_more_out to nothing
    if token_kind(tokens, pos) is "dot" then
        if token_kind(tokens, pos + 1) is not "id" then
            refuse(token_line(tokens, pos), "expected a property name")
        end
        set parse_postfix_more_next to {k: "prop", o: node, p: tokens[pos + 1].b}
        set parse_postfix_more_out to parse_postfix_more(tokens, pos + 2, depth, parse_postfix_more_next)
    end
    if type_of(parse_postfix_more_out) is "nothing" then
        if token_kind(tokens, pos) is "lparen" then
            set parse_postfix_more_args to parse_arguments(tokens, pos + 1, depth, [])
            set parse_postfix_more_call to make_call(node, parse_postfix_more_args[0], tokens, pos)
            set parse_postfix_more_out to parse_postfix_more(tokens, parse_postfix_more_args[1], depth, parse_postfix_more_call)
        end
    end
    if type_of(parse_postfix_more_out) is "nothing" then
        if token_kind(tokens, pos) is "lbrack" then
            set parse_postfix_more_index to parse_expression(tokens, pos + 1, 0, depth + 1)
            set parse_postfix_more_next to {k: "index", o: node, i: parse_postfix_more_index[0]}
            set parse_postfix_more_q to expect_kind(tokens, parse_postfix_more_index[1], "rbrack")
            set parse_postfix_more_out to parse_postfix_more(tokens, parse_postfix_more_q, depth, parse_postfix_more_next)
        end
    end
    // `xs at 0` — the worded index SPEC.md § List Operations documents. It is
    // the same `index` node as `[0]`, not a second kind, so stage 1 and stage 2
    // cannot answer differently about its bounds. `at_index_ahead` is what keeps
    // `at` an ordinary name.
    //
    // The operand is read at level 3, not level 0, and that is the whole point:
    // `xs at 0 is 10` is `(xs at 0) is 10`, the same reading `xs[0] is 10` gets.
    // Read at level 0 it was `xs at (0 is 10)`, which indexes by a comparison and
    // fails `Index must be a number` — while the bracket spelling of the very
    // same operation worked. `at n + 1` still indexes by `n + 1`, because level 3
    // is `+ -` and everything tighter.
    if type_of(parse_postfix_more_out) is "nothing" then
        if at_index_ahead(tokens, pos) then
            set parse_postfix_more_worded to parse_expression(tokens, pos + 1, 3, depth + 1)
            set parse_postfix_more_next to {k: "index", o: node, i: parse_postfix_more_worded[0]}
            set parse_postfix_more_out to parse_postfix_more(tokens, parse_postfix_more_worded[1], depth, parse_postfix_more_next)
        end
    end
    if type_of(parse_postfix_more_out) is "nothing" then
        set parse_postfix_more_out to [node, pos]
    end
    give back parse_postfix_more_out
end

// `(a, b)` — the arguments of a call, with the position after the `)`.
to parse_arguments(tokens, pos, depth, args)
    set parse_arguments_out to nothing
    if token_kind(tokens, pos) is "rparen" then
        set parse_arguments_out to [args, pos + 1]
    end
    if token_kind(tokens, pos) is "eof" then
        set parse_arguments_out to [args, pos]
    end
    if type_of(parse_arguments_out) is "nothing" then
        set parse_arguments_arg to parse_expression(tokens, pos, 0, depth + 1)
        set parse_arguments_next to push(args, parse_arguments_arg[0])
        set parse_arguments_p to parse_arguments_arg[1]
        set parse_arguments_more to nothing
        if token_kind(tokens, parse_arguments_p) is "comma" then
            set parse_arguments_more to parse_arguments(tokens, parse_arguments_p + 1, depth, parse_arguments_next)
        end
        if type_of(parse_arguments_more) is "nothing" then
            set parse_arguments_more to [parse_arguments_next, expect_kind(tokens, parse_arguments_p, "rparen")]
        end
        set parse_arguments_out to parse_arguments_more
    end
    give back parse_arguments_out
end

// `receiver.method(args)` and `name(args)` are one expression each: which of
// the two it is depends on what the call was written on, and the runtime
// decides whether the receiver names an object or a module.
to make_call(node, args, tokens, pos)
    set make_call_call to nothing
    if node.k is "var" then
        set make_call_call to {k: "call", n: node.n, args: args}
    end
    if node.k is "prop" then
        set make_call_call to {k: "mcall", o: node.o, m: node.p, args: args}
    end
    if type_of(make_call_call) is "nothing" then
        refuse(token_line(tokens, pos), "expected a function name")
    end
    give back make_call_call
end

to parse_primary(tokens, pos, depth)
    set parse_primary_out to nothing
    if token_kind(tokens, pos) is "num" then
        set parse_primary_out to [{k: "num", v: tokens[pos].v}, pos + 1]
    end
    if type_of(parse_primary_out) is "nothing" then
        if token_kind(tokens, pos) is "text" then
            set parse_primary_out to parse_text_literal(tokens[pos].b)
            if type_of(parse_primary_out) is "nothing" then
                set parse_primary_out to {k: "text", b: tokens[pos].b}
            end
            set parse_primary_out to [parse_primary_out, pos + 1]
        end
    end
    if type_of(parse_primary_out) is "nothing" then
        if token_kind(tokens, pos) is "yes" then
            set parse_primary_out to [{k: "yes"}, pos + 1]
        end
    end
    if type_of(parse_primary_out) is "nothing" then
        if token_kind(tokens, pos) is "no" then
            set parse_primary_out to [{k: "no"}, pos + 1]
        end
    end
    if type_of(parse_primary_out) is "nothing" then
        if token_kind(tokens, pos) is "nothing" then
            set parse_primary_out to [{k: "nothing"}, pos + 1]
        end
    end
    // `length of x` — the worded length. It compiles to the same `call` node as
    // `length(x)`, so the builtin stays the one place that answers and the two
    // spellings cannot drift. Checked before the plain-identifier arm below,
    // because `length` reaches that arm as an ordinary name when it is not
    // followed by `of`.
    //
    // The operand is read at level 3 for the reason `xs at 0 is 10` is: at level
    // 0, `length of xs is 3` measured the comparison `xs is 3` and failed
    // `length requires a list or text`, while `length(xs) is 3` answered `yes`.
    if type_of(parse_primary_out) is "nothing" then
        if length_of_ahead(tokens, pos) then
            if is_operand_start(tokens, pos + 2) is not yes then
                refuse(token_line(tokens, pos), "expected something to measure after 'length of'")
            end
            set parse_primary_operand to parse_expression(tokens, pos + 2, 3, depth + 1)
            // `tokens[pos].b`, not the text "length": a name reaches the constant
            // pool as bytes, and a text would intern a different entry and put a
            // different length in the encoded chunk.
            set parse_primary_out to [{k: "call", n: tokens[pos].b, args: [parse_primary_operand[0]]}, parse_primary_operand[1]]
        end
    end
    // `this` is a plain variable that only a method call binds.
    if type_of(parse_primary_out) is "nothing" then
        if token_kind(tokens, pos) is "id" then
            set parse_primary_out to [{k: "var", n: tokens[pos].b}, pos + 1]
        end
    end
    if type_of(parse_primary_out) is "nothing" then
        if token_kind(tokens, pos) is "this" then
            set parse_primary_out to [{k: "var", n: tokens[pos].b}, pos + 1]
        end
    end
    if type_of(parse_primary_out) is "nothing" then
        if token_kind(tokens, pos) is "lparen" then
            set parse_primary_out to parse_parenthesised(tokens, pos + 1, depth)
        end
    end
    if type_of(parse_primary_out) is "nothing" then
        if token_kind(tokens, pos) is "lbrack" then
            set parse_primary_items to parse_list_items(tokens, pos + 1, depth, [])
            set parse_primary_out to [{k: "list", items: parse_primary_items[0]}, expect_kind(tokens, parse_primary_items[1], "rbrack")]
        end
    end
    if type_of(parse_primary_out) is "nothing" then
        if token_kind(tokens, pos) is "lbrace" then
            set parse_primary_fields to parse_record_fields(tokens, pos + 1, depth, [])
            set parse_primary_out to [{k: "record", fields: parse_primary_fields[0]}, expect_kind(tokens, parse_primary_fields[1], "rbrace")]
        end
    end

    // A function literal is an expression in the grammar, and stage 1 refuses to
    // compile one rather than compiling it to something the bytecode VM would
    // read differently from the tree-walker. Stage 2 refuses it the same way
    // rather than inventing a third answer.
    if type_of(parse_primary_out) is "nothing" then
        if token_kind(tokens, pos) is "to" then
            refuse(token_line(tokens, pos), "'to (x) ... end' as an expression is not compiled yet; run programs that use one with 'rb run'")
        end
    end
    // `might fail <call>` is refused the same way, and for the same reason: the
    // guard needs a jump, a patched recovery and a constant, and stage 2 emits
    // none of those here, so a program that uses one is said to be refused rather
    // than compiled to something the bytecode VM would read differently. The
    // `mightfail` entry in `is_expression_start` is what makes this the arm that
    // catches it: without it the guard fell through to the arm below and the
    // refusal read `unexpected token mightfail`, which names the symptom and not
    // the gap. Either way stage 2 refuses, so the disagreement with stage 1 is
    // visible — which is the property `tests/bootstrap_selfhost_test.rs` pins.
    if type_of(parse_primary_out) is "nothing" then
        if token_kind(tokens, pos) is "mightfail" then
            refuse(token_line(tokens, pos), "'might fail <call>' is not compiled yet; run programs that use one with 'rb run'")
        end
    end
    // `expect … to be …` is an expression as well as a statement: a returned
    // expectation (`give back expect …`) is one `expect` node, and both VMs
    // give it the value `nothing` when the comparison holds.
    if type_of(parse_primary_out) is "nothing" then
        if token_kind(tokens, pos) is "expect" then
            set parse_primary_expect to parse_expect(tokens, pos + 1)
            set parse_primary_out to [{k: "expect", a: parse_primary_expect[0][0], b: parse_primary_expect[0][1]}, parse_primary_expect[1]]
        end
    end
    if type_of(parse_primary_out) is "nothing" then
        refuse(token_line(tokens, pos), "unexpected token " + token_kind(tokens, pos))
    end
    give back parse_primary_out
end

// ---------------------------------------------------------------------------
// `{expr}` interpolation
//
// A `{...}` is a substitution only when it is well formed: a `{` with a
// matching `}` whose contents read as one whole expression. Everything else —
// an unmatched brace, an empty pair, a JSON document in a string — stays the
// characters it was written as, which is what `src/parser.rs` answers and what
// keeps a program that ran yesterday running today.
// ---------------------------------------------------------------------------

// The index of the `}` that closes the `{` at `open`, or -1 when the pair is
// never closed. Braces are counted, so a record written inside the expression
// closes its own pair rather than ending this one.
to interp_close(b, open)
    set interp_close_depth to 1
    set interp_close_i to open + 1
    set interp_close_j to -1
    while interp_close_i < length(b)
        if b[interp_close_i] is 123 then
            set interp_close_depth to interp_close_depth + 1
        end
        if b[interp_close_i] is 125 then
            set interp_close_depth to interp_close_depth - 1
            if interp_close_depth is 0 then
                set interp_close_j to interp_close_i
                set interp_close_i to length(b)
            end
        end
        if interp_close_i < length(b) then
            set interp_close_i to interp_close_i + 1
        end
    end
    give back interp_close_j
end

// The expression the bytes between `first` and `last` hold, or `nothing` when
// they do not hold one. The lexer and the parser here `refuse` rather than hand
// back an error, so the caller reads this under `try`: a refusal and a `nothing`
// are the same answer, and both mean the braces are text.
to interp_read(b, first, last)
    set interp_read_out to nothing
    set interp_read_bytes to []
    set interp_read_i to first
    while interp_read_i < last
        set interp_read_bytes to push(interp_read_bytes, b[interp_read_i])
        set interp_read_i to interp_read_i + 1
    end
    set interp_read_tokens to lex(interp_read_bytes)
    set interp_read_r to parse_expression(interp_read_tokens, 0, 0, 0)
    // Everything inside the braces has to be the expression: a prefix of a
    // larger one is text, not a substitution.
    if token_kind(interp_read_tokens, interp_read_r[1]) is "eof" then
        set interp_read_out to interp_read_r[0]
    end
    give back interp_read_out
end

// A text literal read into its parts: an `interp` node when it holds a
// substitution, and `nothing` when it does not — which the `text` arm of
// `parse_primary` answers as a plain text literal, exactly as before.
to parse_text_literal(b)
    set parse_text_literal_out to nothing
    set parse_text_literal_parts to []
    set parse_text_literal_used to no
    set parse_text_literal_lit to []
    set parse_text_literal_i to 0
    while parse_text_literal_i < length(b)
        if b[parse_text_literal_i] is not 123 then
            set parse_text_literal_lit to push(parse_text_literal_lit, b[parse_text_literal_i])
            set parse_text_literal_i to parse_text_literal_i + 1
        else
            set parse_text_literal_close to interp_close(b, parse_text_literal_i)
            if parse_text_literal_close is -1 then
                set parse_text_literal_lit to push(parse_text_literal_lit, 123)
                set parse_text_literal_i to parse_text_literal_i + 1
            else
                set parse_text_literal_expr to nothing
                if parse_text_literal_close > parse_text_literal_i + 1 then
                    try
                        set parse_text_literal_expr to interp_read(b, parse_text_literal_i + 1, parse_text_literal_close)
                    catch error
                        set parse_text_literal_expr to nothing
                    end
                end
                if type_of(parse_text_literal_expr) is "nothing" then
                    set parse_text_literal_lit to push(parse_text_literal_lit, 123)
                    set parse_text_literal_i to parse_text_literal_i + 1
                else
                    if length(parse_text_literal_lit) > 0 then
                        set parse_text_literal_parts to push(parse_text_literal_parts, {k: "text", b: parse_text_literal_lit})
                        set parse_text_literal_lit to []
                    end
                    set parse_text_literal_parts to push(parse_text_literal_parts, parse_text_literal_expr)
                    set parse_text_literal_used to yes
                    set parse_text_literal_i to parse_text_literal_close + 1
                end
            end
        end
    end
    if parse_text_literal_used is yes then
        if length(parse_text_literal_lit) > 0 then
            set parse_text_literal_parts to push(parse_text_literal_parts, {k: "text", b: parse_text_literal_lit})
        end
        set parse_text_literal_out to {k: "interp", parts: parse_text_literal_parts}
    end
    give back parse_text_literal_out
end

to parse_parenthesised(tokens, pos, depth)
    set parse_parenthesised_inner to parse_expression(tokens, pos, 0, depth + 1)
    set parse_parenthesised_out to [parse_parenthesised_inner[0], expect_kind(tokens, parse_parenthesised_inner[1], "rparen")]
    give back parse_parenthesised_out
end

// `[a, b, ]` — the items, and the position of the `]`. Built by tail recursion
// with the list as a parameter.
to parse_list_items(tokens, pos, depth, items)
    set parse_list_items_out to nothing
    if token_kind(tokens, pos) is "rbrack" then
        set parse_list_items_out to [items, pos]
    end
    if token_kind(tokens, pos) is "eof" then
        set parse_list_items_out to [items, pos]
    end
    if type_of(parse_list_items_out) is "nothing" then
        set parse_list_items_item to parse_expression(tokens, pos, 0, depth + 1)
        set parse_list_items_next to push(items, parse_list_items_item[0])
        set parse_list_items_p to parse_list_items_item[1]
        // A second name for the outcome, because the first was overwritten by
        // the parse above: a name a Redblue function assigns is one
        // program-wide name, and this function recurses.
        set parse_list_items_more to nothing
        if token_kind(tokens, parse_list_items_p) is "comma" then
            set parse_list_items_more to parse_list_items(tokens, parse_list_items_p + 1, depth, parse_list_items_next)
        end
        if type_of(parse_list_items_more) is "nothing" then
            set parse_list_items_more to [parse_list_items_next, parse_list_items_p]
        end
        set parse_list_items_out to parse_list_items_more
    end
    give back parse_list_items_out
end

// `{key: value, ...}` — the fields, and the position of the `}`.
to parse_record_fields(tokens, pos, depth, fields)
    set parse_record_fields_out to nothing
    if token_kind(tokens, pos) is "rbrace" then
        set parse_record_fields_out to [fields, pos]
    end
    if token_kind(tokens, pos) is "eof" then
        set parse_record_fields_out to [fields, pos]
    end
    if type_of(parse_record_fields_out) is "nothing" then
        if token_kind(tokens, pos) is not "id" then
            refuse(token_line(tokens, pos), "expected a field name")
        end
        set parse_record_fields_value to parse_expression(tokens, expect_kind(tokens, pos + 1, "colon"), 0, depth + 1)
        set parse_record_fields_next to push(fields, {k: tokens[pos].b, v: parse_record_fields_value[0]})
        set parse_record_fields_p to parse_record_fields_value[1]
        set parse_record_fields_more to nothing
        if token_kind(tokens, parse_record_fields_p) is "comma" then
            set parse_record_fields_more to parse_record_fields(tokens, parse_record_fields_p + 1, depth, parse_record_fields_next)
        end
        if type_of(parse_record_fields_more) is "nothing" then
            set parse_record_fields_more to [parse_record_fields_next, parse_record_fields_p]
        end
        set parse_record_fields_out to parse_record_fields_more
    end
    give back parse_record_fields_out
end
// ---------------------------------------------------------------------------
// Code generation
//
// `src/bytecode/codegen.rs` is the specification. It carries a `Ctx` through
// every call, and this file cannot: a Redblue binding is copied when it is
// read, so a `ctx` threaded through a call would copy the whole instruction
// list on every instruction emitted, and a program of n instructions would cost
// n^2 copies of the run so far. It was the reason a self-compilation did not
// finish (`phases/phase-022/FINDINGS.md` measures n^1.94 and extrapolates to
// roughly 24 minutes for this file alone).
//
// So the five lists `ctx` carried are names here, and `append` grows them:
//
//   G_POOL     the constant pool, in order of first use
//   G_INTERN   the intern table's entries: every name once, with its pool index
//   G_INTERN_BUCKETS  the hash buckets, each a list of G_INTERN indexes
//   G_CODE     the instructions of the block being compiled
//   G_JUMPS    the patches that block's jumps still need
//   G_BLOCKS   the nested blocks that block has compiled
//
// `G_POOL`, `G_INTERN` and `G_INTERN_BUCKETS` belong to the whole program and
// are never saved. The
// other three belong to the block being compiled, so `compile_block` saves them
// and puts them back: a nested block is compiled *into* its parent's run while
// it is being built, and its own instructions are what the block record keeps.
// ---------------------------------------------------------------------------

to compile_program(program)
    set compile_program_main to 0
    // The block is built first and the pool read after it: a record literal
    // reads its fields where it is written, and the pool is empty until the
    // block has been compiled into it.
    set compile_program_main to compile_block(program, 0, [109, 97, 105, 110], 0, [], 0, 0, 0, [], yes, "statements")
    give back {p: G_POOL, main: compile_program_main}
end

// `Compiler::block`: one declaration compiled into a block of its own.
//
// A block is compiled *in the middle of* its enclosing run, the way `src/
// bytecode/codegen.rs` compiles it in the middle of the enclosing `Ctx`, and the
// run it was interrupting is cut back to what it was at the end. So the three
// block-scoped names work like this:
//
//   G_BLOCKS  is swapped for an empty list and put back, because a block's
//             children are its own and the enclosing block's stay its own.
//   G_CODE    and G_JUMPS are not swapped but *cut*: the block's instructions
//             are appended to the enclosing run and taken back out again by
//             `take_from`, which returns both the block's half and the
//             enclosing run without it.
//
// The copy `take_from` makes is the price of that shape, and it is paid once per
// block rather than once per instruction, which is the whole difference between
// a self-compilation that finishes and one that does not.
//
// Where the enclosing run is — its two start offsets and its children — is
// *passed in*, and that is not style. A `set` inside a function writes a
// program-wide name, so a name this block saved for itself would be the name its
// own nested block had already saved over: the inner block's offsets would be
// read as the outer block's, and the outer block's code would lose its first
// instructions. A parameter is the only binding in Redblue that belongs to one
// call, so the enclosing state arrives as one.
to compile_block(body, kind, name, arity, params, depth, code_start, jumps_start, outer_blocks, reads_value, body_kind)
    if depth > 64 then
        refuse(0, "program nests blocks more than 64 levels deep")
    end
    set G_BLOCKS to []
    compile_statements(body, depth, reads_value, body_kind)
    set compile_block_code to take_from(G_CODE, code_start)
    set compile_block_jumps to take_from(G_JUMPS, jumps_start)
    set compile_block_own_blocks to G_BLOCKS
    set G_CODE to compile_block_code[1]
    set G_JUMPS to compile_block_jumps[1]
    set G_BLOCKS to outer_blocks
    set compile_block_patched to apply_patches(compile_block_code[0], compile_block_jumps[0], code_start)
    set compile_block_final to insert_drops(compile_block_patched, kind, params, name)
    give back {k: kind, n: name, a: arity, ps: params, code: compile_block_final, b: compile_block_own_blocks}
end

// Phase 156. A `DROP` (opcode 53) releases a local binding at its last use
// rather than leaving it for frame teardown. The rules are the ones in
// `src/bytecode/codegen.rs`'s `insert_drops`: only a parameter, a catch name or
// a loop's own variable is a candidate, a drop moves past anything that can
// capture the enclosing scope or observe it from a handler block, and only a
// loop's own variable may drop inside that loop because its header `STORE`
// binds it again on the next turn.
//
// Opcode numbers below are the frozen byte values from
// `src/bytecode/opcode.rs`: NOP=0, LOAD=3, STORE=4, CALL=29, CALL_METHOD=30,
// JUMP=34, JUMP_IF_FALSE=35, DEF_FUNCTION=38, DEF_METHOD=39, DEF_OBJECT=40,
// TEST=44, DECLARE_CONST=46, MODULE=47, MIGHT_FAIL=49,
// MATCH=50, END_MATCH=51, MATCH_FAIL=52, DROP=53.
to insert_drops(code, kind, params, name)
    if kind is 3 then
        give back code
    end
    if kind is 7 then
        give back code
    end
    set G_DROPS_CANDIDATES to []
    if kind is 1 then
        insert_drop_params(params)
    end
    if kind is 2 then
        insert_drop_params(params)
    end
    if kind is 5 then
        if length(name) > 0 then
            set insert_drops_catch_key to intern_lookup(name)
            if insert_drops_catch_key >= 0 then
                append("G_DROPS_CANDIDATES", insert_drops_catch_key)
            end
        end
    end
    insert_drop_loop_headers(code)
    set insert_drops_sorted to sort(G_DROPS_CANDIDATES)
    set insert_drops_keys to []
    set insert_drops_previous to -1
    for each each_key in insert_drops_sorted
        if each_key is not insert_drops_previous then
            append("insert_drops_keys", each_key)
            set insert_drops_previous to each_key
        end
    end
    if length(insert_drops_keys) is 0 then
        give back code
    end
    set insert_drops_barrier to 0
    set insert_drops_i to 0
    while insert_drops_i < length(code)
        set insert_drops_opcode to code[insert_drops_i].o
        if insert_drops_opcode is 38 then
            // DEF_FUNCTION
            set insert_drops_barrier to insert_drops_later(insert_drops_barrier, insert_drops_i + 1)
        end
        if insert_drops_opcode is 39 then
            // DEF_METHOD
            set insert_drops_barrier to insert_drops_later(insert_drops_barrier, insert_drops_i + 1)
        end
        if insert_drops_opcode is 40 then
            // DEF_OBJECT
            set insert_drops_barrier to insert_drops_later(insert_drops_barrier, insert_drops_i + 1)
        end
        if insert_drops_opcode is 44 then
            // TEST
            set insert_drops_barrier to insert_drops_later(insert_drops_barrier, insert_drops_i + 1)
        end
        if insert_drops_opcode is 47 then
            // MODULE
            set insert_drops_barrier to insert_drops_later(insert_drops_barrier, insert_drops_i + 1)
        end
        if insert_drops_opcode is 0 then
            // NOP carrying the end-of-try marker
            if code[insert_drops_i].a is END_TRY_MARKER then
                set insert_drops_barrier to insert_drops_later(insert_drops_barrier, insert_drops_i + 1)
            end
        end
        set insert_drops_i to insert_drops_i + 1
    end
    set G_DROPS_PLAN to []
    for each each_key in insert_drops_keys
        set insert_drops_name to []
        if each_key < length(G_POOL) then
            if G_POOL[each_key].t is 3 then
                set insert_drops_name to G_POOL[each_key].b
            end
        end
        set insert_drops_last_ref to -1
        set insert_drops_i to 0
        while insert_drops_i < length(code)
            set insert_drops_instr to code[insert_drops_i]
            if (insert_drops_instr.o is 3) or (insert_drops_instr.o is 4) or (insert_drops_instr.o is 46) then
                // LOAD, STORE, DECLARE_CONST
                if insert_drops_instr.a is each_key then
                    set insert_drops_last_ref to insert_drops_i
                end
            end
            if insert_drops_instr.o is 29 then
                // CALL: the callee name is resolved against the local scope
                // without a preceding LOAD.
                if insert_drops_instr.a is each_key then
                    set insert_drops_last_ref to insert_drops_i
                end
            end
            if insert_drops_instr.o is 30 then
                // CALL_METHOD: a dotted receiver name is resolved against the
                // local scope without a preceding LOAD.
                if insert_drops_receiver_is(insert_drops_instr.a, insert_drops_name) then
                    set insert_drops_last_ref to insert_drops_i
                end
            end
            set insert_drops_i to insert_drops_i + 1
        end
        if insert_drops_last_ref >= 0 then
            set insert_drops_boundary to insert_drops_last_ref + 1
            if insert_drops_barrier > insert_drops_boundary then
                set insert_drops_boundary to insert_drops_barrier
            end
            set insert_drops_more to yes
            while insert_drops_more and (insert_drops_boundary < length(code))
                if code[insert_drops_boundary].o is 4 then
                    // STORE: do not split a consecutive store run.
                    set insert_drops_boundary to insert_drops_boundary + 1
                else
                    set insert_drops_more to no
                end
            end
            // The store-run extension above can move the boundary past a
            // loop's top or back edge, so containment is checked *after* it,
            // mirroring `src/bytecode/codegen.rs`: a drop may only land inside
            // the loop whose own variable it releases. A loop variable is only
            // safe to release inside its own loop, so when a barrier pushes the
            // boundary past the back edge while the last use was inside the
            // loop, the drop is skipped rather than moved out of the loop: past
            // the back edge the iteration scope is gone and a DROP there would
            // remove the binding the loop shadowed. A last use after the loop
            // reads the post-loop binding and keeps its release.
            set insert_drops_innermost_top to -1
            set insert_drops_innermost_var to -1
            set insert_drops_owner_top to -1
            set insert_drops_owner_back to -1
            for each each_loop in G_DROPS_LOOPS
                if each_loop.v is each_key then
                    if each_loop.t > insert_drops_owner_top then
                        set insert_drops_owner_top to each_loop.t
                        set insert_drops_owner_back to each_loop.b
                    end
                end
                if each_loop.t <= insert_drops_boundary then
                    if insert_drops_boundary <= each_loop.b then
                        if each_loop.t > insert_drops_innermost_top then
                            set insert_drops_innermost_top to each_loop.t
                            set insert_drops_innermost_var to each_loop.v
                        end
                    end
                end
            end
            set insert_drops_keep to yes
            if insert_drops_innermost_top >= 0 then
                if insert_drops_innermost_var is not each_key then
                    set insert_drops_keep to no
                end
            end
            if insert_drops_innermost_top < 0 then
                if insert_drops_owner_top >= 0 then
                    if insert_drops_last_ref < insert_drops_owner_back then
                        set insert_drops_keep to no
                    end
                end
            end
            if insert_drops_keep then
                append("G_DROPS_PLAN", {at: insert_drops_boundary, key: each_key})
            end
        end
    end
    if length(G_DROPS_PLAN) is 0 then
        give back code
    end
    set G_DROPS_OUT to []
    set G_DROPS_POSITIONS to []
    set insert_drops_i to 0
    while insert_drops_i <= length(code)
        append("G_DROPS_POSITIONS", length(G_DROPS_OUT))
        for each each_drop in G_DROPS_PLAN
            if each_drop.at is insert_drops_i then
                set insert_drops_line to 0
                set insert_drops_column to 0
                if insert_drops_i > 0 then
                    set insert_drops_line to code[insert_drops_i - 1].l
                    set insert_drops_column to code[insert_drops_i - 1].c
                end
                // DROP
                append("G_DROPS_OUT", {o: 53, a: each_drop.key, x: 0, l: insert_drops_line, c: insert_drops_column})
            end
        end
        if insert_drops_i < length(code) then
            append("G_DROPS_OUT", code[insert_drops_i])
        end
        set insert_drops_i to insert_drops_i + 1
    end
    set G_DROPS_FINAL to []
    for each each_instr in G_DROPS_OUT
        set insert_drops_target to each_instr.a
        if (each_instr.o is 34) or (each_instr.o is 35) or (each_instr.o is 49) then
            // JUMP, JUMP_IF_FALSE, MIGHT_FAIL
            if each_instr.a >= 0 then
                if each_instr.a < length(G_DROPS_POSITIONS) then
                    set insert_drops_target to G_DROPS_POSITIONS[each_instr.a]
                end
            end
        end
        append("G_DROPS_FINAL", {o: each_instr.o, a: insert_drops_target, x: each_instr.x, l: each_instr.l, c: each_instr.c})
    end
    give back G_DROPS_FINAL
end

to insert_drop_params(params)
    for each each_param in params
        set insert_drop_params_key to intern_lookup(each_param)
        if insert_drop_params_key >= 0 then
            append("G_DROPS_CANDIDATES", insert_drop_params_key)
        end
    end
end

to insert_drop_loop_headers(code)
    set G_DROPS_LOOPS to []
    set insert_drop_loop_headers_i to 0
    while insert_drop_loop_headers_i < length(code)
        set insert_drop_loop_headers_instr to code[insert_drop_loop_headers_i]
        if (insert_drop_loop_headers_instr.o is 34) or (insert_drop_loop_headers_instr.o is 35) then
            // JUMP or JUMP_IF_FALSE with a backward target marks a loop.
            if insert_drop_loop_headers_instr.a < insert_drop_loop_headers_i then
                set insert_drop_loop_headers_top to insert_drop_loop_headers_instr.a
                set insert_drop_loop_headers_var to -1
                if code[insert_drop_loop_headers_top].o is 4 then
                    // STORE at the loop header binds the loop's variable.
                    set insert_drop_loop_headers_var to code[insert_drop_loop_headers_top].a
                end
                append("G_DROPS_LOOPS", {t: insert_drop_loop_headers_top, b: insert_drop_loop_headers_i, v: insert_drop_loop_headers_var})
                if insert_drop_loop_headers_var >= 0 then
                    append("G_DROPS_CANDIDATES", insert_drop_loop_headers_var)
                end
            end
        end
        set insert_drop_loop_headers_i to insert_drop_loop_headers_i + 1
    end
end

to insert_drops_later(current, candidate)
    if candidate > current then
        give back candidate
    end
    give back current
end

// Whether `dotted_index` names `raw` as the receiver before its first dot.
// A dotted `CALL_METHOD` pools `receiver.method` as one text constant and
// resolves the receiver name against the local scope, so the receiver is a
// reference even though no `LOAD` instruction precedes the call.
to insert_drops_receiver_is(dotted_index, raw)
    if length(raw) is 0 then
        give back no
    end
    if dotted_index >= length(G_POOL) then
        give back no
    end
    if G_POOL[dotted_index].t is not 3 then
        give back no
    end
    set insert_drops_receiver_bytes to G_POOL[dotted_index].b
    set insert_drops_receiver_dot to -1
    set insert_drops_receiver_i to 0
    while insert_drops_receiver_i < length(insert_drops_receiver_bytes)
        if insert_drops_receiver_dot < 0 then
            if insert_drops_receiver_bytes[insert_drops_receiver_i] is 46 then
                set insert_drops_receiver_dot to insert_drops_receiver_i
            end
        end
        set insert_drops_receiver_i to insert_drops_receiver_i + 1
    end
    if insert_drops_receiver_dot < 0 then
        give back no
    end
    if insert_drops_receiver_dot is not length(raw) then
        give back no
    end
    set insert_drops_receiver_match to yes
    set insert_drops_receiver_i to 0
    while insert_drops_receiver_i < length(raw)
        if insert_drops_receiver_bytes[insert_drops_receiver_i] is not raw[insert_drops_receiver_i] then
            set insert_drops_receiver_match to no
        end
        set insert_drops_receiver_i to insert_drops_receiver_i + 1
    end
    give back insert_drops_receiver_match
end

// `xs` from `start` on, and `xs` without them: what a block being compiled in
// the middle of an enclosing run needs to be able to say.
to take_from(xs, start)
    set take_from_taken to []
    set take_from_kept to []
    set take_from_i to 0
    while take_from_i < length(xs)
        if take_from_i < start then
            set take_from_kept to push(take_from_kept, xs[take_from_i])
        else
            set take_from_taken to push(take_from_taken, xs[take_from_i])
        end
        set take_from_i to take_from_i + 1
    end
    give back [take_from_taken, take_from_kept]
end

// A nested block: compiled first, so its constants enter the pool before the
// instruction that names it, then appended to this block's own children.
to nested_block(body, kind, name, arity, params, depth, reads_value, body_kind)
    append("G_BLOCKS", compile_block(body, kind, name, arity, params, depth, length(G_CODE), length(G_JUMPS), G_BLOCKS, reads_value, body_kind))
    give back length(G_BLOCKS) - 1
end

to compile_statements(body, depth, reads_value, body_kind)
    for each each_stmt in body
        compile_statement(each_stmt, depth, reads_value, body_kind)
    end
end

to emit(opcode, arg, aux, line, column)
    append("G_CODE", {o: opcode, a: arg, x: aux, l: line, c: column})
end

// A jump whose target is not known yet: the slot, and what to do with it once
// the block is complete.
to emit_jump(opcode, line, column)
    set emit_jump_slot to length(G_CODE)
    emit(opcode, 0, 0, line, column)
    append("G_JUMPS", {slot: emit_jump_slot, at: "here", value: 0})
end

// The same, with the slot it recorded: a caller whose patch target is not the
// end of the block needs to know where the jump is, and cannot keep that in a
// name across the code it compiles next.
to emit_jump_at(opcode, line, column)
    set emit_jump_at_slot to length(G_CODE)
    emit(opcode, 0, 0, line, column)
    append("G_JUMPS", {slot: emit_jump_at_slot, at: "here", value: 0})
    give back emit_jump_at_slot
end

// A jump that points at an instruction already emitted.
to patch_at(slot, offset)
    append("G_JUMPS", {slot: slot, at: "there", value: offset})
end

// Points every recorded jump at its target. A jump that landed at the end of the
// block is resolved here, which is why the file needs no instruction after the
// last statement for one to land on.
//
// `start` is where this block's code began in the run it was compiled into, and
// both halves of a patch are offsets into that run: the slot the jump is at and
// the offset it points at. They are turned back into positions in the block's own
// code here, because that is the only code this list is applied to — the block
// that recorded a patch has already had the enclosing block's instructions cut
// away from in front of them.
// The list is built by `append`, for the reason `lex` gives: `push` would copy
// a list that grows to the length of the block's code once per instruction.
// `G_PATCHED` is emptied here rather than bound as a local, and no two of these
// run at once — every caller patches one block and hands the result straight to
// the record that becomes it.
to apply_patches(code, patches, start)
    set apply_patches_i to 0
    set apply_patches_arg to 0
    set G_PATCHED to []
    set apply_patches_i to 0
    while apply_patches_i < length(code)
        set apply_patches_arg to code[apply_patches_i].a
        for each each_patch in patches
            if each_patch.slot - start is apply_patches_i then
                if each_patch.at is "here" then
                    set apply_patches_arg to length(code)
                else
                    set apply_patches_arg to each_patch.value - start
                end
            end
        end
        append("G_PATCHED", {o: code[apply_patches_i].o, a: apply_patches_arg, x: code[apply_patches_i].x, l: code[apply_patches_i].l, c: code[apply_patches_i].c})
        set apply_patches_i to apply_patches_i + 1
    end
    give back G_PATCHED
end

// The pool index `raw` already has, or `-1` when it has none. The drop pass asks
// this rather than `intern`: a name it has not seen is one it cannot drop, and
// interning it would add a constant the reference bytes do not have.
to intern_lookup(raw)
    intern_init()
    set intern_lookup_bucket to intern_hash(raw) mod INTERN_BUCKETS
    set intern_lookup_chain to G_INTERN_BUCKETS[intern_lookup_bucket]
    set intern_lookup_found to -1
    set intern_lookup_i to 0
    while intern_lookup_i < length(intern_lookup_chain)
        if G_INTERN[intern_lookup_chain[intern_lookup_i]].k is raw then
            set intern_lookup_found to G_INTERN[intern_lookup_chain[intern_lookup_i]].n
        end
        set intern_lookup_i to intern_lookup_i + 1
    end
    give back intern_lookup_found
end

// The intern table. A name used a hundred times is one entry, so the pool is
// the same whichever way round the source used them.
//
// A lookup used to walk every entry, and a self-compilation walks the table for
// every name it emits, so the cost was the number of names times the number of
// entries. `intern_hash` names a bucket instead, and only that bucket's entries
// are compared. The entries stay in `G_INTERN` in insertion order, so a new
// name still takes the next pool index and the emitted bytes are unchanged.
to intern(raw)
    intern_init()
    set intern_bucket to intern_hash(raw) mod INTERN_BUCKETS
    set intern_chain to G_INTERN_BUCKETS[intern_bucket]
    set intern_found to -1
    set intern_i to 0
    while intern_i < length(intern_chain)
        if intern_found < 0 then
            if G_INTERN[intern_chain[intern_i]].k is raw then
                set intern_found to intern_chain[intern_i]
            end
        end
        set intern_i to intern_i + 1
    end
    set intern_result to 0
    if intern_found >= 0 then
        set intern_result to G_INTERN[intern_found].n
    end
    if intern_found < 0 then
        set intern_index to length(G_POOL)
        append("G_POOL", {t: 3, b: raw})
        append("G_INTERN", {k: raw, n: intern_index})
        intern_bucket_add(intern_bucket, length(G_INTERN) - 1)
        set intern_result to intern_index
    end
    give back intern_result
end

// A polynomial rolling hash over the name's bytes, reduced so every
// intermediate below the multiply is exact in an `f64`. The exact value does not matter; what matters
// is that the same bytes give the same bucket on every run, in both the
// tree-walker and the bytecode VM.
to intern_hash(raw)
    set intern_hash_value to 0
    set intern_hash_i to 0
    while intern_hash_i < length(raw)
        set intern_hash_value to (intern_hash_value * 31 + raw[intern_hash_i]) mod 2147483647
        set intern_hash_i to intern_hash_i + 1
    end
    give back intern_hash_value
end

// The bucket array, built on the first lookup. Every bucket starts empty.
to intern_init()
    if length(G_INTERN_BUCKETS) is 0 then
        set intern_init_i to 0
        while intern_init_i < INTERN_BUCKETS
            append("G_INTERN_BUCKETS", [])
            set intern_init_i to intern_init_i + 1
        end
    end
end

// The index is added to one bucket. The bucket is rebuilt rather than changed
// in place because Redblue has no index assignment, and the table is rebuilt
// with it because a bucket is held by value.
//
// This is the documented trade-off: insertion stays O(INTERN_BUCKETS) per new
// name, while a lookup walks one bucket. At 256 the fixed cost is paid once per
// distinct name and is dwarfed by the repeated lookups a compilation makes — a
// name is emitted many times, which is the case this table exists to make
// cheap. A future list index assignment would let the bucket be updated in
// place, but the language has none today.
to intern_bucket_add(bucket, entry_index)
    set intern_bucket_add_chain to push(G_INTERN_BUCKETS[bucket], entry_index)
    set G_INTERN_BUCKETS_NEXT to []
    set intern_bucket_add_i to 0
    while intern_bucket_add_i < length(G_INTERN_BUCKETS)
        if intern_bucket_add_i is bucket then
            append("G_INTERN_BUCKETS_NEXT", intern_bucket_add_chain)
        else
            append("G_INTERN_BUCKETS_NEXT", G_INTERN_BUCKETS[intern_bucket_add_i])
        end
        set intern_bucket_add_i to intern_bucket_add_i + 1
    end
    set G_INTERN_BUCKETS to G_INTERN_BUCKETS_NEXT
end

// `Compiler::text`: intern a name and use it as an operand.
to emit_name(opcode, raw, aux, line, column)
    emit(opcode, intern(raw), aux, line, column)
end

// A constant that is **not** interned: a literal, appended every time it is
// written.
to emit_const(tag, raw, line, column)
    set emit_const_index to 0
    set emit_const_index to length(G_POOL)
    append("G_POOL", {t: tag, b: raw})
    emit(1, emit_const_index, 0, line, column)
end

// `Constant::Nothing`, which is the value a `return` with no value returns.
to emit_nothing(line, column)
    set emit_nothing_index to 0
    set emit_nothing_index to length(G_POOL)
    append("G_POOL", {t: 0, b: []})
    emit(1, emit_nothing_index, 0, line, column)
end

// Add a `Constant::Pattern` to the pool and return its index without emitting
// an instruction: `MATCH` names it directly.
to add_pattern_constant(pat)
    set add_pattern_constant_bytes to encode_pattern(pat)
    set add_pattern_constant_index to length(G_POOL)
    append("G_POOL", {t: 4, b: add_pattern_constant_bytes})
    give back add_pattern_constant_index
end

to patch_slots(slots, target)
    for each each_patch_slot in slots
        patch_at(each_patch_slot, target)
    end
end

to compile_when(stmt, depth)
    // Read the line off the `stmt` parameter again after the arms compile:
    // the body may hold a nested `when`, which runs this function again and
    // would overwrite a name this function assigned for itself.
    compile_expr(stmt.v, stmt.l, stmt.col)
    set compile_when_done to compile_when_arm_loop(stmt.arms, 0, depth, stmt.l, stmt.col, [])
    compile_when_finish(stmt, depth, stmt.l, stmt.col, compile_when_done)
end

// The arms are compiled in a loop whose cursor and done-jump list are
// parameters: a wide `when` with hundreds of arms must not spend a call frame
// per arm, and a nested `when` compiled in an arm body must not overwrite the
// outer arm loop's state.
to compile_when_arm_loop(arms, idx, depth, line, column, to_done)
    while idx < length(arms)
        set to_done to compile_when_arm(arms[idx], depth, line, column, to_done)
        set idx to idx + 1
    end
    give back to_done
end

to compile_when_arm(arm, depth, line, column, to_done)
    set compile_when_arm_const to add_pattern_constant(arm.p)
    emit(50, compile_when_arm_const, 0, line, column)
    set compile_when_arm_fail to emit_jump_at(35, line, column)
    if arm.g is nothing then
        give back compile_when_arm_body(arm, depth, line, column, to_done, [compile_when_arm_fail])
    end
    give back compile_when_arm_guard(arm, depth, line, column, to_done, compile_when_arm_fail)
end

to compile_when_arm_guard(arm, depth, line, column, to_done, fail_slot)
    compile_expr(arm.g, line, column)
    set compile_when_arm_guard_fail2 to emit_jump_at(35, line, column)
    give back compile_when_arm_body(arm, depth, line, column, to_done, [fail_slot, compile_when_arm_guard_fail2])
end

to compile_when_arm_body(arm, depth, line, column, to_done, fail_slots)
    compile_statements(arm.t, depth, no, "statements")
    emit(51, 0, 0, line, column)
    emit(2, 0, 0, line, column)
    set compile_when_arm_body_done_slot to emit_jump_at(34, line, column)
    set compile_when_arm_body_done to push(to_done, compile_when_arm_body_done_slot)
    set compile_when_arm_body_fail_pos to length(G_CODE)
    patch_slots(fail_slots, compile_when_arm_body_fail_pos)
    emit(51, 0, 0, line, column)
    give back compile_when_arm_body_done
end

to compile_when_finish(stmt, depth, line, column, to_done)
    emit(2, 0, 0, line, column)
    if stmt.ho is yes then
        compile_statements(stmt.o, depth, no, "statements")
    else
        emit(52, 0, 0, line, column)
    end
    set compile_when_finish_end to length(G_CODE)
    patch_slots(to_done, compile_when_finish_end)
end

to compile_statement(stmt, depth, reads_value, body_kind)
    set compile_statement_charges to 0

    // The marker that begins every statement the tree-walking VM compile_statement_charges a step
    // for. The two exceptions are the statements a declaration *reads* rather
    // than runs: an `export` in a module body, and a `has` or `to can` in an
    // object body.
    set compile_statement_charges to yes
    if body_kind is "module" then
        if stmt.s is "export" then
            set compile_statement_charges to no
        end
    end
    if body_kind is "object" then
        if stmt.s is "has" then
            set compile_statement_charges to no
        end
        if stmt.s is "method" then
            set compile_statement_charges to no
        end
    end
    if compile_statement_charges is yes then
        emit(0, STATEMENT_MARKER, 0, stmt.l, stmt.col)
    end

    if stmt.s is "say" then
        compile_expr(stmt.e, stmt.l, stmt.col)
        emit(5, 0, 0, stmt.l, stmt.col)
    end
    if stmt.s is "print" then
        compile_expr(stmt.e, stmt.l, stmt.col)
        emit(6, 0, 0, stmt.l, stmt.col)
    end
    if stmt.s is "expr" then
        compile_expr(stmt.e, stmt.l, stmt.col)
        // A block nobody reads the value of is a statement, and a statement
        // consumes what it produced. Every expression leaves one value — an
        // `expect` answers `nothing` on both VMs — so the discard is emitted
        // for each of them.
        if reads_value is no then
            emit(2, 0, 0, stmt.l, stmt.col)
        end
    end
    if stmt.s is "set" then
        compile_expr(stmt.e, stmt.l, stmt.col)
        emit_name(4, stmt.n, 0, stmt.l, stmt.col)
    end
    if stmt.s is "setmultiple" then
        for each each_set_value in stmt.vs
            compile_expr(each_set_value, stmt.l, stmt.col)
        end
        set compile_statement_store_i to length(stmt.ns) - 1
        while compile_statement_store_i >= 0
            emit_name(4, stmt.ns[compile_statement_store_i], 0, stmt.l, stmt.col)
            set compile_statement_store_i to compile_statement_store_i - 1
        end
    end
    if stmt.s is "constant" then
        compile_expr(stmt.e, stmt.l, stmt.col)
        emit_name(46, stmt.n, 0, stmt.l, stmt.col)
    end
    if stmt.s is "setproperty" then
        // The receiver LOAD carries aux 1, the compiler signal that lets the
        // VM treat an unbound target as the tree-walker's no-op without
        // scanning the value expression's bytecode.
        emit_name(3, stmt.o, 1, stmt.l, stmt.col)
        compile_expr(stmt.e, stmt.l, stmt.col)
        emit_name(8, cat(cat(stmt.o, [46]), stmt.p), 0, stmt.l, stmt.col)
    end
    if stmt.s is "if" then
        // A condition written as `yes` or `no` already says which branch runs,
        // so only that branch is compiled. No jump has been emitted yet, so
        // pruning one cannot leave a target pointing at an instruction that is
        // no longer there.
        if stmt.c.k is "yes" then
            compile_statements(stmt.t, depth, no, "statements")
        end
        if stmt.c.k is "no" then
            compile_statements(stmt.e, depth, no, "statements")
        end
        if stmt.c.k is not "yes" then
            if stmt.c.k is not "no" then
                compile_expr(stmt.c, stmt.l, stmt.col)
                set compile_statement_r to emit_jump_at(35, stmt.l, stmt.col)
                // The slot travels as a parameter into the branch: a name in a variable
                // would not survive the nested parse of that branch, because a name a
                // Redblue function assigns is one program-wide name.
                compile_if_branches(stmt, depth, compile_statement_r)
            end
        end
    end
    if stmt.s is "unless" then
        compile_expr(stmt.c, stmt.l, stmt.col)
        // There is no `JumpIfTrue`, so the condition is negated and the existing
        // jump runs the body exactly when it was false.
        emit(28, 0, 0, stmt.l, stmt.col)
        set compile_statement_r to emit_jump_at(35, stmt.l, stmt.col)
        compile_unless_body(stmt, depth, compile_statement_r)
    end
    if stmt.s is "foreach" then
        compile_expr(stmt.e, stmt.l, stmt.col)
        emit(36, 0, 0, stmt.l, stmt.col)
        emit_name(4, stmt.v, 0, stmt.l, stmt.col)
        compile_loop_body(stmt, depth, length(G_CODE) - 1, stmt.l, stmt.col)
    end
    if stmt.s is "forrange" then
        compile_expr(stmt.a, stmt.l, stmt.col)
        compile_expr(stmt.b, stmt.l, stmt.col)
        // Only the bounds the range actually has are compiled. A `for each i
        // from 1 to 3` leaves `step` unset, and stage 1 pushes no step for it
        // and emits no `POP` to undo one: `GET_RANGE`'s arity is the only thing
        // that says how many bounds were pushed.
        if stmt.has_step is yes then
            compile_expr(stmt.step, stmt.l, stmt.col)
        end
        emit(37, 0, range_arity(stmt.has_step), stmt.l, stmt.col)
        emit_name(4, stmt.v, 0, stmt.l, stmt.col)
        compile_loop_body(stmt, depth, length(G_CODE) - 1, stmt.l, stmt.col)
    end
    if stmt.s is "repeat" then
        compile_expr(stmt.e, stmt.l, stmt.col)
        emit(37, 0, 1, stmt.l, stmt.col)
        emit_name(4, [36, 99, 111, 117, 110, 116, 101, 114], 0, stmt.l, stmt.col)
        compile_loop_body(stmt, depth, length(G_CODE) - 1, stmt.l, stmt.col)
    end
    if stmt.s is "repeatuntil" then
        compile_repeat_until(stmt, depth, length(G_CODE))
    end
    if stmt.s is "when" then
        compile_when(stmt, depth)
    end
    if stmt.s is "while" then
        compile_while(stmt, depth, length(G_CODE))
    end
    if stmt.s is "break" then
        emit(32, 0, 0, stmt.l, stmt.col)
    end
    if stmt.s is "skip" then
        emit(33, 0, 0, stmt.l, stmt.col)
    end
    if stmt.s is "return" then
        if stmt.e is nothing then
            emit_nothing(stmt.l, stmt.col)
        else
            compile_expr(stmt.e, stmt.l, stmt.col)
        end
        emit(31, 0, 0, stmt.l, stmt.col)
    end
    if stmt.s is "function" then
        set compile_statement_r to nested_block(stmt.t, 1, stmt.n, length(stmt.ps), stmt.ps, depth, yes, "statements")
        emit(38, compile_statement_r, length(stmt.ps), stmt.l, stmt.col)
        emit_name(4, stmt.n, 0, stmt.l, stmt.col)
    end
    if stmt.s is "method" then
        set compile_statement_r to nested_block(stmt.t, 2, stmt.n, length(stmt.ps), stmt.ps, depth, yes, "statements")
        emit(39, compile_statement_r, length(stmt.ps), stmt.l, stmt.col)
    end
    if stmt.s is "has" then
        if stmt.d is nothing then
            emit_nothing(stmt.l, stmt.col)
        else
            compile_expr(stmt.d, stmt.l, stmt.col)
        end
        emit_name(41, stmt.n, 0, stmt.l, stmt.col)
    end
    if stmt.s is "object" then
        compile_object(stmt, depth)
    end
    if stmt.s is "try" then
        compile_try(stmt, depth, stmt.l, stmt.col)
    end
    if stmt.s is "import" then
        for each each_item in stmt.items
            set compile_statement_module_name to intern(each_item.n)
            if length(each_item.a) is 0 then
                // An import with no alias binds its module's own name, so the
                // operand is never the reserved one.
                emit(43, compile_statement_module_name, compile_statement_module_name, stmt.l, stmt.col)
                emit_name(4, each_item.n, 0, stmt.l, stmt.col)
            else
                set compile_statement_bound to intern(each_item.a)
                emit(43, compile_statement_module_name, compile_statement_bound, stmt.l, stmt.col)
                emit_name(4, each_item.a, 0, stmt.l, stmt.col)
            end
        end
    end
    if stmt.s is "module" then
        // The enclosing run's offsets and children are passed in rather than
        // saved in a name, for the reason `compile_block` gives.
        compile_module(stmt, depth, length(G_CODE), length(G_JUMPS), G_BLOCKS)
    end
    if stmt.s is "test" then
        set compile_statement_r to nested_block(stmt.t, 4, stmt.n, 0, [], depth, yes, "statements")
        emit(44, compile_statement_r, 0, stmt.l, stmt.col)
    end
    // An `export` outside a module declaration publishes nothing, and one inside
    // one was already compiled into the run of `EXPORT`s the module's own block
    // opens with. Neither emits here.
    end

// An object body compiles as two halves, and the split is the tree-walking
// VM's: `has` and `to can` go into the block that assembles the type, and
// everything else compiles into the *enclosing* block, after the `STORE` that
// binds the name.
to compile_object(stmt, depth)
    set compile_object_line to 0
    set compile_object_declarations to 0
    set compile_object_rest to 0
    set compile_object_line to stmt.l
    set compile_object_column to stmt.col
    set compile_object_declarations to []
    set compile_object_rest to []
    for each each_inner in stmt.t
        if each_inner.s is "has" then
            set compile_object_declarations to push(compile_object_declarations, each_inner)
        else
            if each_inner.s is "method" then
                set compile_object_declarations to push(compile_object_declarations, each_inner)
            else
                set compile_object_rest to push(compile_object_rest, each_inner)
            end
        end
    end
    set compile_object_r to nested_block(compile_object_declarations, 3, stmt.n, 0, [], depth, no, "object")
    // The parent goes in as a name, interned like every other name in the
    // program: a flag saying "this one extends something" would leave the file
    // unable to say what.
    if length(stmt.parent) is 0 then
        emit(40, compile_object_r, NO_CONST, compile_object_line, compile_object_column)
    else
        set compile_object_parent_name to intern(stmt.parent)
        emit(40, compile_object_r, compile_object_parent_name, compile_object_line, compile_object_column)
    end
    emit_name(4, stmt.n, 0, compile_object_line, compile_object_column)
    compile_statements(compile_object_rest, depth, no, "statements")
end

// `try ... catch ... finally ... end`: the handlers become blocks of their own,
// so the protected code stays a straight run of instructions with no patching.
to compile_try(stmt, depth, line, column)
    set compile_try_catch_index to NO_CONST
    if length(stmt.cn) > 0 then
        set compile_try_catch_index to nested_block(stmt.c, 5, stmt.cn, 0, compile_try_catch_params(stmt.ck), depth, no, "statements")
    else
        if length(stmt.c) > 0 then
            set compile_try_catch_index to nested_block(stmt.c, 5, [], 0, compile_try_catch_params(stmt.ck), depth, no, "statements")
        end
    end
    set compile_try_finally_index to NO_CONST
    if length(stmt.f) > 0 then
        set compile_try_finally_index to nested_block(stmt.f, 6, [], 0, [], depth, no, "statements")
    end
    // Both the `TRY` and the marked `NOP` below take the line as a *parameter*:
    // the handler bodies are compiled between them, and a nested `try` would
    // overwrite a name held in a variable.
    emit(42, compile_try_catch_index, compile_try_finally_index, line, column)
    compile_statements(stmt.t, depth, no, "statements")
    // The marked `NOP` closes the protected region: it is where the handlers are
    // popped and the `finally` runs, whether or not the protected code failed.
    emit(0, END_TRY_MARKER, 0, line, column)
    end

// The parameter list a catch block is written with: the kind a typed handler
// matches, and nothing for an untyped one.
//
// The kind rides in `ps`, a field every block header already had and that only
// function declarations used (`src/bytecode/format.rs`), so `TRY`'s two operands
// stay what they were and a typed catch changes no `.rbc` shape. The VM reads it
// where it installs the handler, and a catch body is entered by that handler
// rather than by a call, so a parameter here binds nothing: it is metadata, and
// `arity` stays 0 for a catch either way.
to compile_try_catch_params(kind)
    set compile_try_catch_params_out to []
    if length(kind) > 0 then
        set compile_try_catch_params_out to [kind]
    end
    give back compile_try_catch_params_out
end

// `module NAME ... end`: a block run in a scope of its own, opening with the run
// of `EXPORT`s that says what it publishes.
to compile_module(stmt, depth, code_start, jumps_start, outer_blocks)
    set compile_module_line to 0
    set compile_module_line to stmt.l
    set compile_module_column to 0
    set compile_module_column to stmt.col
    if depth >= 64 then
        refuse(compile_module_line, "program nests blocks more than 64 levels deep")
    end
    // The same cut `compile_block` makes, and for the same reason: a module is a
    // block of its own, built before the `MODULE` that names it.
    set G_BLOCKS to []
    compile_exports(stmt.t, compile_module_line, compile_module_column)
    compile_statements(stmt.t, depth + 1, no, "module")
    set compile_module_code to take_from(G_CODE, code_start)
    set compile_module_jumps to take_from(G_JUMPS, jumps_start)
    set compile_module_own_blocks to G_BLOCKS
    set G_CODE to compile_module_code[1]
    set G_JUMPS to compile_module_jumps[1]
    set G_BLOCKS to outer_blocks
    append("G_BLOCKS", {k: 7, n: stmt.n, a: 0, ps: [], code: apply_patches(compile_module_code[0], compile_module_jumps[0], code_start), b: compile_module_own_blocks})
    emit(47, length(G_BLOCKS) - 1, 0, compile_module_line, compile_module_column)
end

// The run of `EXPORT`s a module declaration opens with. The names come from the
// same two rules stage 1 reads them with: the *last* `export` in the body says
// what is published, and a module publishes the names its body declares.
to compile_exports(body, line, column)
    set compile_exports_names to 0
    set compile_exports_all to 0
    set compile_exports_found to 0
    set compile_exports_names to []
    set compile_exports_all to no
    set compile_exports_found to no
    for each each_stmt in body
        if each_stmt.s is "export" then
            set compile_exports_names to each_stmt.names
            set compile_exports_all to each_stmt.all
            set compile_exports_found to yes
        end
    end

    if compile_exports_found is yes then
        set compile_exports_declared to []
        for each each_stmt in body
            if each_stmt.s is "function" then
                set compile_exports_declared to push(compile_exports_declared, each_stmt.n)
            end
            if each_stmt.s is "set" then
                set compile_exports_declared to push(compile_exports_declared, each_stmt.n)
            end
            if each_stmt.s is "setmultiple" then
                for each each_set_name in each_stmt.ns
                    set compile_exports_declared to push(compile_exports_declared, each_set_name)
                end
            end
            if each_stmt.s is "constant" then
                set compile_exports_declared to push(compile_exports_declared, each_stmt.n)
            end
        end

        // `export compile_exports_all` compile_exports_names nothing, so the list it publishes is the compile_exports_declared
        // one.
        set compile_exports_published to compile_exports_names
        if compile_exports_all is yes then
            set compile_exports_published to compile_exports_declared
        end
        for each each_name in compile_exports_published
            // An `export` of a each_name the module does not define is written with
            // the reserved operand, which is what a reader refuses rather than
            // publishes. The refusal itself is not made here: the tree-walking
            // VM reports it when the declaration runs.
            set compile_exports_flag to NO_CONST
            if compile_exports_all is yes then
                set compile_exports_flag to 0
            else
                if contains(compile_exports_declared, each_name) then
                    set compile_exports_flag to 0
                end
            end
            emit_name(48, each_name, compile_exports_flag, line, column)
        end
    end
    end

// How many bounds a `for each i from <a> to <b>` loop passes: the end, plus the
// step when it has one.
to range_arity(has_step)
    set range_arity_count to 2
    if has_step is yes then
        set range_arity_count to 3
    end
    give back range_arity_count
end
// The body of a loop and the jump back to its head. `top` is the instruction
// the jump goes back to, passed as a parameter because the body is compiled
// between finding it and using it — and recorded as a patch rather than written
// into the jump, because it is an offset into the run this block is compiled into
// and only `apply_patches` knows where in the block's own code that run began.
to compile_loop_body(stmt, depth, top, line, column)
    compile_statements(stmt.t, depth, no, "statements")
    set compile_loop_body_back to length(G_CODE)
    emit(34, top, 0, line, column)
    patch_at(compile_loop_body_back, top)
    end

// The `repeat ... until` loop: one body run before the condition, and a
// `JumpIfFalse` back to the top when the condition is false. `top` is a
// parameter for the reason `compile_while`'s is: a nested `repeat ... until`
// compiled in the body would otherwise overwrite a name held in a variable, and
// the outer loop's back-edge would target the inner loop's top.
to compile_repeat_until(stmt, depth, top)
    emit(0, 0, 0, stmt.l, stmt.col)
    compile_statements(stmt.t, depth, no, "statements")
    compile_expr(stmt.c, stmt.cl, stmt.cc)
    set compile_repeat_until_slot to length(G_CODE)
    emit(35, top, 0, stmt.cl, stmt.cc)
    patch_at(compile_repeat_until_slot, top)
end

// `while` compiles its condition first and jumps back to it, so its head is the
// length of the code before the condition rather than after it.
//
// The slot of that `JumpIfFalse` travels to `compile_while_body` as a parameter
// for the reason `compile_if_branches`'s does: a name a Redblue function
// assigns is one program-wide name, so a `while` inside this loop's body runs
// `compile_while` again and would overwrite the slot this loop is holding. It
// did, and the loop then patched the *inner* loop's jump with the outer one's
// exit and left its own to default to the end of the block. Only compiling the
// compiler found it: `lex_text` has a `while` inside a `while`, and every
// corpus program it reached had one or the other.
to compile_while(stmt, depth, top)
    compile_expr(stmt.c, stmt.l, stmt.col)
    set compile_while_slot to emit_jump_at(35, stmt.l, stmt.col)
    compile_while_body(stmt, depth, top, compile_while_slot)
    end

// The body of a `while` and the two patches that close it: the condition's
// `JumpIfFalse` out of the loop, and the jump at the end of the body back to the
// condition.
to compile_while_body(stmt, depth, top, slot)
    compile_statements(stmt.t, depth, no, "statements")
    set compile_while_body_back to length(G_CODE)
    emit(34, top, 0, stmt.l, stmt.col)
    patch_at(slot, length(G_CODE))
    patch_at(compile_while_body_back, top)
    end

// The two branches of an `if`, once its `JumpIfFalse` has been emitted. `slot`
// is where that jump is, and it is a parameter because the body below it is a
// nested parse that would otherwise overwrite a name held in a variable.
to compile_if_branches(stmt, depth, slot)
    compile_statements(stmt.t, depth, no, "statements")
    if length(stmt.e) is 0 then
        patch_at(slot, length(G_CODE))
    else
        set compile_if_branches_r to emit_jump_at(34, stmt.l, stmt.col)
        // The patch that sends the false branch past the `else` is recorded
        // before the `else` is compiled, and its target is the instruction the
        // `else` begins at: the one after the jump that skips over it, which is
        // where the run stands now.
        patch_at(slot, length(G_CODE))
        compile_if_else(stmt, depth, compile_if_branches_r)
    end
    end

// The `else` branch of an `if`, and the patch that sends the jump over it to
// the end of the block. `end_slot` is where that jump is: the branch is
// compiled between finding it and using it, so it travels as a parameter.
to compile_if_else(stmt, depth, end_slot)
    compile_statements(stmt.e, depth, no, "statements")
    patch_at(end_slot, length(G_CODE))
    end

// The body of an `unless`, and the patch that ends it.
to compile_unless_body(stmt, depth, slot)
    compile_statements(stmt.t, depth, no, "statements")
    patch_at(slot, length(G_CODE))
    end

// The opcode of a binary operator.
to binary_opcode(op)
    set binary_opcode_opcode to 0
    set binary_opcode_opcode to 0
    if op is "add" then
        set binary_opcode_opcode to 13
    end
    if op is "sub" then
        set binary_opcode_opcode to 14
    end
    if op is "mul" then
        set binary_opcode_opcode to 15
    end
    if op is "div" then
        set binary_opcode_opcode to 16
    end
    if op is "mod" then
        set binary_opcode_opcode to 17
    end
    if op is "eq" then
        set binary_opcode_opcode to 18
    end
    if op is "ne" then
        set binary_opcode_opcode to 19
    end
    if op is "lt" then
        set binary_opcode_opcode to 20
    end
    if op is "le" then
        set binary_opcode_opcode to 21
    end
    if op is "gt" then
        set binary_opcode_opcode to 22
    end
    if op is "ge" then
        set binary_opcode_opcode to 23
    end
    if op is "and" then
        set binary_opcode_opcode to 24
    end
    if op is "or" then
        set binary_opcode_opcode to 25
    end
    if op is "in" then
        set binary_opcode_opcode to 26
    end
    give back binary_opcode_opcode
end

// The numeric value an expression already has, when it is a literal or a
// chain of literal arithmetic. `["none"]` says it is not one, and the caller
// compiles the expression normally.
//
// The value travels as a parameter between the two sides because a `set` inside
// a Redblue function writes a program-wide name: the left side's result would
// otherwise be overwritten by the recursive call that computes the right side.
// Arithmetic that the tree-walking VM refuses — a non-finite result, a division
// or remainder by zero — is caught here and left as instructions, exactly where
// `src/bytecode/codegen.rs` leaves it.
//
// A binary node that does not fold keeps the fold result of each side:
// `["none"]` for a non-binary node, and `["none", left, right]` for a binary
// one. `compile_expr` hands those results to its children, so a line is folded
// by one post-order walk and compiled from that same walk. Without the child
// results the compiler re-folded the whole left subtree at every ancestor, and a
// left-deep chain whose deepest node cannot fold (`1 / 0 + 1 + 1 …`) made
// stage 2 quadratic where the memoized Rust pass is linear. The near-
// MAX_NESTING_DEPTH chain in `tests/bootstrap_selfhost_test.rs` is the shape
// this keeps linear, and `edge_deep_literal_chain` checks its bytes against
// stage 1.
to fold_num(expr)
    if expr.k is "num" then
        give back ["num", expr.v, no]
    end
    if expr.k is "bin" then
        set G_FOLD_CALLS to G_FOLD_CALLS + 1
        give back fold_num_bin(expr.op, fold_num(expr.l), expr.r)
    end
    give back ["none"]
end

// Whether a folded number is negative, including negative zero whose sign is
// carried beside its value because `-0` and `+0` compare equal in Redblue.
to fold_num_is_negative(value, neg_zero)
    set fold_num_is_negative_out to no
    if value < 0 then
        set fold_num_is_negative_out to yes
    end
    if value is 0 then
        if neg_zero is yes then
            set fold_num_is_negative_out to yes
        end
    end
    give back fold_num_is_negative_out
end

// The sign of a zero result from `op`, following IEEE-754: addition is negative
// only when both zeros are negative; subtraction only when the left zero is
// negative and the right zero positive; multiplication and division take the
// XOR of operand signs; remainder keeps the sign of the dividend.
to fold_num_zero_negative(op, left_value, left_neg_zero, right_value, right_neg_zero)
    set fold_num_zero_negative_out to no
    set fold_num_zero_negative_left to fold_num_is_negative(left_value, left_neg_zero)
    set fold_num_zero_negative_right to fold_num_is_negative(right_value, right_neg_zero)
    if op is "add" then
        if left_value is 0 and right_value is 0 then
            if left_neg_zero is yes and right_neg_zero is yes then
                set fold_num_zero_negative_out to yes
            end
        end
    end
    if op is "sub" then
        if left_value is 0 and right_value is 0 then
            if left_neg_zero is yes and right_neg_zero is no then
                set fold_num_zero_negative_out to yes
            end
        end
    end
    if op is "mul" then
        if fold_num_zero_negative_left is not fold_num_zero_negative_right then
            set fold_num_zero_negative_out to yes
        end
    end
    if op is "div" then
        if fold_num_zero_negative_left is not fold_num_zero_negative_right then
            set fold_num_zero_negative_out to yes
        end
    end
    if op is "mod" then
        if fold_num_zero_negative_left is yes then
            set fold_num_zero_negative_out to yes
        end
    end
    give back fold_num_zero_negative_out
end

to fold_num_bin(op, left, right_expr)
    set fold_num_bin_right to fold_num(right_expr)
    set fold_num_bin_out to ["none", left, fold_num_bin_right]
    if left[0] is "num" then
        if fold_num_bin_right[0] is "num" then
            set fold_num_bin_arithmetic to no
            if op is "add" then
                set fold_num_bin_arithmetic to yes
            end
            if op is "sub" then
                set fold_num_bin_arithmetic to yes
            end
            if op is "mul" then
                set fold_num_bin_arithmetic to yes
            end
            if op is "div" then
                set fold_num_bin_arithmetic to yes
            end
            if op is "mod" then
                set fold_num_bin_arithmetic to yes
            end
            if fold_num_bin_arithmetic is yes then
                set fold_num_bin_value to 0
                set fold_num_bin_ok to yes
                // Division and remainder by zero are decided here so the
                // outcome does not depend on which failure the `try` happens to
                // catch. A non-finite result needs no separate guard: Redblue's
                // `+ - * / mod` build their result through the same number
                // constructor the VM uses, which raises for an infinity or NaN,
                // so the `try` already turns overflow into "do not fold".
                if op is "div" then
                    if fold_num_bin_right[1] is 0 then
                        set fold_num_bin_ok to no
                    end
                end
                if op is "mod" then
                    if fold_num_bin_right[1] is 0 then
                        set fold_num_bin_ok to no
                    end
                end
                if fold_num_bin_ok is yes then
                    try
                        set fold_num_bin_value to fold_num_apply(op, left[1], fold_num_bin_right[1])
                    catch error fold_num_bin_failure
                        set fold_num_bin_ok to no
                    end
                end
                if fold_num_bin_ok is yes then
                    set fold_num_bin_neg_zero to no
                    if fold_num_bin_value is 0 then
                        set fold_num_bin_neg_zero to fold_num_zero_negative(op, left[1], left[2], fold_num_bin_right[1], fold_num_bin_right[2])
                    end
                    set fold_num_bin_out to ["num", fold_num_bin_value, fold_num_bin_neg_zero]
                end
            end
        end
    end
    give back fold_num_bin_out
end

to fold_num_apply(op, left, right)
    if op is "add" then
        give back left + right
    end
    if op is "sub" then
        give back left - right
    end
    if op is "mul" then
        give back left * right
    end
    if op is "div" then
        give back left / right
    end
    give back left mod right
end

to compile_expr(expr, line, column)
    compile_expr_with_fold(expr, line, column, fold_num(expr))
end

// Compile `expr`, reusing the fold result `folded` its parent already computed.
// A binary node carries the results of both sides, so compiling it never walks
// a subtree that `fold_num` has already walked.
to compile_expr_with_fold(expr, line, column, folded)
    if folded[0] is "num" then
        emit_const(1, number_bytes(folded[1], folded[2]), line, column)
    end
    if folded[0] is not "num" then
    if expr.k is "num" then
        emit_const(1, number_bytes(expr.v, no), line, column)
    end
    if expr.k is "text" then
        emit_const(3, expr.b, line, column)
    end
    if expr.k is "interp" then
        for each each_part in expr.parts
            compile_expr(each_part, line, column)
        end
        emit(12, length(expr.parts), 0, line, column)
    end
    if expr.k is "yes" then
        emit_const(2, [1], line, column)
    end
    if expr.k is "no" then
        emit_const(2, [0], line, column)
    end
    if expr.k is "nothing" then
        emit_nothing(line, column)
    end
    if expr.k is "var" then
        emit_name(3, expr.n, 0, line, column)
    end
    if expr.k is "bin" then
        compile_expr_with_fold(expr.l, line, column, folded[1])
        compile_expr_with_fold(expr.r, line, column, folded[2])
        emit(binary_opcode(expr.op), 0, 0, line, column)
    end
    if expr.k is "un" then
        compile_expr(expr.e, line, column)
        set compile_expr_opcode to 27
        if expr.op is "not" then
            set compile_expr_opcode to 28
        end
        emit(compile_expr_opcode, 0, 0, line, column)
    end
    if expr.k is "call" then
        for each each_arg in expr.args
            compile_expr(each_arg, line, column)
        end
        emit_name(29, expr.n, length(expr.args), line, column)
    end
    if expr.k is "mcall" then
        // A receiver that is a plain name is not loaded: `CALL_METHOD` already
        // carries `receiver.method` and resolves it against the receiver's
        // *name*. Loading it would ask for a binding that need not exist —
        // `json.parse` names a module and `json` is never a variable.
        if expr.o.k is not "var" then
            compile_expr(expr.o, line, column)
        end
        for each each_arg in expr.args
            compile_expr(each_arg, line, column)
        end
        if expr.o.k is "var" then
            emit_name(30, cat(cat(expr.o.n, [46]), expr.m), length(expr.args), line, column)
        else
            emit_name(30, expr.m, length(expr.args), line, column)
        end
    end
    if expr.k is "prop" then
        // A receiver that is a plain name carries aux 2 on its LOAD only when
        // it can name a module/import alias, so the VM can resolve
        // `Module.member` while ordinary record/object/`this` property reads
        // keep their plain load (and stay eligible for native/JIT lowering).
        if expr.o.k is "var" then
            set compile_prop_aux to 0
            if contains(G_MODULE_NAMES, expr.o.n) then
                set compile_prop_aux to 2
            end
            emit_name(3, expr.o.n, compile_prop_aux, line, column)
        end
        if expr.o.k is not "var" then
            compile_expr(expr.o, line, column)
        end
        emit_name(7, expr.p, 0, line, column)
    end
    if expr.k is "index" then
        compile_expr(expr.o, line, column)
        compile_expr(expr.i, line, column)
        emit(9, 0, 0, line, column)
    end
    if expr.k is "list" then
        for each each_item in expr.items
            compile_expr(each_item, line, column)
        end
        emit(10, length(expr.items), 0, line, column)
    end
    if expr.k is "record" then
        for each each_field in expr.fields
            emit_name(1, each_field.k, 0, line, column)
            compile_expr(each_field.v, line, column)
        end
        emit(11, length(expr.fields), 0, line, column)
    end
    if expr.k is "expect" then
        compile_expr(expr.a, line, column)
        compile_expr(expr.b, line, column)
        emit(45, 0, 0, line, column)
    end
    end
    end

main()
