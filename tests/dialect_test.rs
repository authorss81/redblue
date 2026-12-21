//! `rb format --to=<dialect>` — keyword dialect projection.
//!
//! The AST is language-agnostic: a program written in Spanish, French, Chinese,
//! Japanese or Hindi parses to the same tree as its English spelling, so the
//! formatter can project that one tree into any dialect and back without
//! changing a single instruction the VM runs.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use redblue::bytecode::compile_source;
use redblue::dialect::{self, Dialect};
use redblue::formatter::{self, FormatStyle};

const ENGLISH: &str = "set count to 10\nif count is greater than 5 then\n    say \"Hello\"\nend\n";

const DIALECTS: [Dialect; 5] = [
    Dialect::Spanish,
    Dialect::French,
    Dialect::Chinese,
    Dialect::Japanese,
    Dialect::Hindi,
];

fn scratch_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/dialect-test")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir should be creatable");
    dir
}

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .output()
        .expect("rb should be runnable")
}

#[test]
fn format_to_spanish_round_trips_to_identical_bytecode() {
    let canonical = formatter::format_with_style(ENGLISH, FormatStyle::English).unwrap();
    let spanish = dialect::translate(
        ENGLISH,
        Dialect::English,
        Dialect::Spanish,
        FormatStyle::English,
    )
    .unwrap();

    assert!(
        spanish.contains("establecer"),
        "the assignment keyword was not projected: {spanish}"
    );
    assert!(
        !spanish.contains("set "),
        "the canonical keyword survived projection: {spanish}"
    );

    let back = dialect::translate(
        &spanish,
        Dialect::Spanish,
        Dialect::English,
        FormatStyle::English,
    )
    .unwrap();

    assert_eq!(
        back, canonical,
        "the dialect output did not round-trip to canonical text"
    );
    assert_eq!(
        compile_source(&back).unwrap().encode(),
        compile_source(ENGLISH).unwrap().encode(),
        "the dialect output did not round-trip to identical bytecode"
    );
}

#[test]
fn every_dialect_round_trips_to_identical_bytecode() {
    let canonical = formatter::format_with_style(ENGLISH, FormatStyle::English).unwrap();
    let expected = compile_source(ENGLISH).unwrap().encode();

    for dialect in DIALECTS {
        let projected =
            dialect::translate(ENGLISH, Dialect::English, dialect, FormatStyle::English).unwrap();

        assert_ne!(
            projected,
            canonical,
            "{} did not change any spelling: {projected}",
            dialect.name()
        );
        assert_eq!(
            dialect::detect(&projected),
            Some(dialect),
            "{} output was not recognised as {}: {projected}",
            dialect.name(),
            dialect.name()
        );

        // `--to=english` on dialect source is the reverse translation, and it
        // has to land on the exact canonical text and bytecode.
        let back = dialect::translate(&projected, dialect, Dialect::English, FormatStyle::English)
            .unwrap();
        assert_eq!(
            back,
            canonical,
            "{} did not round-trip to canonical text",
            dialect.name()
        );
        assert_eq!(
            compile_source(&back).unwrap().encode(),
            expected,
            "{} did not round-trip to identical bytecode",
            dialect.name()
        );

        // Written straight into the same dialect it stays byte-for-byte put.
        let again = dialect::translate(&projected, dialect, dialect, FormatStyle::English).unwrap();
        assert_eq!(
            again,
            projected,
            "{} projection was not idempotent",
            dialect.name()
        );
    }
}

#[test]
fn edge_translated_keywords_inside_string_literals_stay_untouched() {
    let source = "say \"establecer si fin 设置 如果 decir\"\nsay \"a to the end\"\n";
    let canonical = formatter::format_with_style(source, FormatStyle::English).unwrap();

    for dialect in DIALECTS {
        let projected =
            dialect::translate(source, Dialect::English, dialect, FormatStyle::English).unwrap();

        assert!(
            projected.contains("\"establecer si fin 设置 如果 decir\""),
            "{} rewrote a string literal: {projected}",
            dialect.name()
        );
        assert!(
            projected.contains("\"a to the end\""),
            "{} rewrote a string literal: {projected}",
            dialect.name()
        );

        let back = dialect::translate(&projected, dialect, Dialect::English, FormatStyle::English)
            .unwrap();
        assert_eq!(
            back,
            canonical,
            "{} string-literal round trip diverged",
            dialect.name()
        );
    }
}

#[test]
fn edge_empty_source_projects_losslessly() {
    for dialect in DIALECTS {
        let projected = dialect::translate("", Dialect::English, dialect, FormatStyle::English)
            .expect("an empty program is still a valid program");
        assert_eq!(
            projected,
            "",
            "{} invented text for empty source",
            dialect.name()
        );

        let back = dialect::translate(&projected, dialect, Dialect::English, FormatStyle::English)
            .unwrap();
        assert_eq!(back, "");
    }
}

#[test]
fn edge_comments_and_symbols_are_untouched() {
    let source = "// keep set si fin 设置 as text\nset total to 5 % 2\nif total == 1 then\n    say total\nend\n";

    let canonical = formatter::format_with_style(source, FormatStyle::English).unwrap();
    assert!(canonical.contains("// keep set si fin 设置 as text"));

    let spanish = dialect::translate(
        source,
        Dialect::English,
        Dialect::Spanish,
        FormatStyle::English,
    )
    .unwrap();
    assert!(
        spanish.contains("// keep set si fin 设置 as text"),
        "a comment was rewritten: {spanish}"
    );
    assert!(
        spanish.contains("establecer total a 5 % 2"),
        "a symbol was rewritten: {spanish}"
    );
    assert!(
        spanish.contains("si total es 1 entonces"),
        "a keyword or operator was not projected: {spanish}"
    );

    let back = dialect::translate(
        &spanish,
        Dialect::Spanish,
        Dialect::English,
        FormatStyle::English,
    )
    .unwrap();
    assert_eq!(back, canonical);
    assert_eq!(
        compile_source(&back).unwrap().encode(),
        compile_source(source).unwrap().encode()
    );
}

#[test]
fn nested_blocks_and_multiword_keywords_round_trip() {
    let source = "\
to risky()
    try
        if yes then
            repeat 2 times
                say \"tick\"
            end
        else
            give back nothing
        end
    catch error
        give back might fail compute()
    finally
        say \"done\"
    end
end
to compute()
    give back 1
end
";
    let expected = compile_source(source).unwrap().encode();
    let canonical = formatter::format_with_style(source, FormatStyle::English).unwrap();

    for dialect in DIALECTS {
        let projected =
            dialect::translate(source, Dialect::English, dialect, FormatStyle::English).unwrap();

        let back = dialect::translate(&projected, dialect, Dialect::English, FormatStyle::English)
            .unwrap_or_else(|e| panic!("{} did not parse back: {e}", dialect.name()));
        assert_eq!(
            back,
            canonical,
            "{} nesting round trip changed the canonical text",
            dialect.name()
        );
        assert_eq!(
            compile_source(&back).unwrap().encode(),
            expected,
            "{} nesting round trip changed the bytecode",
            dialect.name()
        );
    }
}

#[test]
fn edge_identifier_colliding_with_a_dialect_word_is_rejected() {
    // `a` is a perfectly good English name, and also Spanish for `to`. Once
    // projected, `establecer a a 1` would read the name as the keyword, so the
    // projection has to refuse rather than silently change the meaning.
    let source = "set a to 1\nsay a\n";
    let error = dialect::translate(
        source,
        Dialect::English,
        Dialect::Spanish,
        FormatStyle::English,
    )
    .expect_err("a colliding identifier must be refused");
    assert!(
        error.contains("'a'") && error.contains("spanish"),
        "the refusal did not name the identifier and dialect: {error}"
    );
}

#[test]
fn edge_canonical_english_is_never_detected_as_a_dialect() {
    // Every dialect spells `yes`/`no`/`nothing` with a word that is a valid
    // English name. A canonical program using one of those names must stay
    // English: `say nada` is a `say` of the variable `nada`, not a Spanish
    // `say nothing`, and rewriting it would change what the program means.
    let colliding = [
        "nada",      // Spanish: nothing
        "verdadero", // Spanish: yes
        "falso",     // Spanish: no
        "rien",      // French: nothing
        "vrai",      // French: yes
        "faux",      // French: no
        "无",        // Chinese: nothing
        "真",        // Chinese/Japanese: yes
        "假",        // Chinese: no
        "無",        // Japanese: nothing
        "偽",        // Japanese: no
        "खाली",      // Hindi: nothing
        "सच",        // Hindi: yes
        "झूठ",        // Hindi: no
    ];

    for word in colliding {
        for source in [
            format!("say {word}\n"),
            format!("set x to {word}\n"),
            // A lone atom word is also a valid English expression statement
            // naming a variable, so it must not be enough to switch dialects.
            format!("{word}\n"),
        ] {
            assert_eq!(
                dialect::detect(&source),
                Some(Dialect::English),
                "canonical English using '{word}' was detected as a dialect: {source}"
            );
        }
    }

    let dir = scratch_dir("english-collision");
    for (name, source) in [
        ("say-nada.rb", "say nada\n"),
        ("set-to-nada.rb", "set x to nada\n"),
        ("bare-nada.rb", "nada\n"),
    ] {
        let file = dir.join(name);
        fs::write(&file, source).expect("scratch source should be writable");

        let output = run(&["format", file.to_str().unwrap()]);
        assert!(
            output.status.success(),
            "rb format rejected canonical English: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            source,
            "rb format rewrote a canonical English program: {source}"
        );
    }
}

#[test]
fn edge_english_name_esto_is_not_spanish() {
    // `this` is a complete expression on its own, so another dialect's spelling
    // of it is a perfectly valid canonical English variable name: `esto + 1`
    // is English arithmetic on a variable, not Spanish `this + 1`. Detection
    // must leave canonical English alone and `rb format` must keep the bytes.
    let names = [
        "esto", // Spanish: this
        "ceci", // French: this
        "这个", // Chinese: this
        "これ", // Japanese: this
        "यह",   // Hindi: this
    ];

    for name in names {
        for source in [
            format!("{name} + 1\n"),
            format!("{name}.nombre\n"),
            format!("{name}\n"),
        ] {
            assert_eq!(
                dialect::detect(&source),
                Some(Dialect::English),
                "canonical English naming a variable '{name}' was detected as a dialect: {source}"
            );
        }
    }

    let dir = scratch_dir("english-this-collision");
    for (name, source) in [
        ("esto-add.rb", "esto + 1\n"),
        ("esto-property.rb", "esto.value\n"),
        ("ceci-add.rb", "ceci + 1\n"),
    ] {
        let file = dir.join(name);
        fs::write(&file, source).expect("scratch source should be writable");

        let output = run(&["format", file.to_str().unwrap()]);
        assert!(
            output.status.success(),
            "rb format rejected canonical English: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            source,
            "rb format rewrote a canonical English program: {source}"
        );
    }

    // A dialect program that also opens a statement is still detected as that
    // dialect, so `this` is still projected where it is a keyword.
    assert_eq!(
        dialect::detect("establecer x a esto\n"),
        Some(Dialect::Spanish)
    );
}

#[test]
fn cli_terse_style_projects_to_a_dialect() {
    let dir = scratch_dir("cli-terse-dialect");
    let terse_file = dir.join("terse.rb");
    let source = "to greet()\n    give back 1\nend\nset x to 5\nsay x\n";
    fs::write(&terse_file, source).expect("scratch source should be writable");

    let english = run(&["format", "--style=terse", terse_file.to_str().unwrap()]);
    assert!(
        english.status.success(),
        "rb format --style=terse failed: {}",
        String::from_utf8_lossy(&english.stderr)
    );
    let english = String::from_utf8_lossy(&english.stdout).to_string();
    assert!(english.contains("ret 1"), "{english}");
    assert!(english.contains("let x = 5"), "{english}");
    assert!(english.contains("say x"), "{english}");

    let spanish = run(&[
        "format",
        "--style=terse",
        "--to=spanish",
        terse_file.to_str().unwrap(),
    ]);
    assert!(
        spanish.status.success(),
        "rb format --style=terse --to=spanish failed: {}",
        String::from_utf8_lossy(&spanish.stderr)
    );
    let spanish_text = String::from_utf8_lossy(&spanish.stdout).to_string();
    assert!(spanish_text.contains("decir x"), "{spanish_text}");
    assert!(spanish_text.contains("ret 1"), "{spanish_text}");
    assert!(spanish_text.contains("let x = 5"), "{spanish_text}");
    assert!(spanish_text.contains("fin"), "{spanish_text}");
    assert!(!spanish_text.contains("say x"), "{spanish_text}");

    let spanish_file = dir.join("terse-spanish.rb");
    fs::write(&spanish_file, &spanish_text).expect("scratch dialect should be writable");

    // `--from=spanish` reads the mixed terse/dialect file back to canonical
    // English terse output — the exact bytes the English terse style produced.
    let back = run(&[
        "format",
        "--style=terse",
        "--from=spanish",
        "--to=english",
        spanish_file.to_str().unwrap(),
    ]);
    assert!(
        back.status.success(),
        "rb format --style=terse --from=spanish failed: {}",
        String::from_utf8_lossy(&back.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&back.stdout), english);

    // `--check` on the projected terse file reports it as already formatted.
    let check = run(&[
        "format",
        "--style=terse",
        "--to=spanish",
        "--check",
        spanish_file.to_str().unwrap(),
    ]);
    assert!(
        check.status.success(),
        "a terse dialect file was reported as unformatted: {}",
        String::from_utf8_lossy(&check.stderr)
    );
}

#[test]
fn edge_unknown_dialect_is_rejected_listing_supported_dialects() {
    assert_eq!(Dialect::parse("klingon"), None);
    assert_eq!(Dialect::parse("spanish"), Some(Dialect::Spanish));

    let dir = scratch_dir("unknown-dialect");
    let source = dir.join("hello.rb");
    fs::write(&source, ENGLISH).expect("scratch source should be writable");

    let output = run(&["format", "--to=klingon", source.to_str().unwrap()]);
    assert!(!output.status.success(), "an unknown dialect was accepted");
    let stderr = String::from_utf8_lossy(&output.stderr);
    for name in Dialect::ACCEPTED {
        assert!(
            stderr.contains(name),
            "the refusal did not name '{name}': {stderr}"
        );
    }
}

#[test]
fn malformed_dialect_source_is_rejected() {
    let broken = "establecer count a 1\nsi count es mayor que 5 entonces\n    decir \"Hola\"\n";
    let error = dialect::translate(
        broken,
        Dialect::Spanish,
        Dialect::English,
        FormatStyle::English,
    )
    .expect_err("an unclosed Spanish block must be rejected");
    assert!(
        error.contains("Parser error") || error.contains("Lexer error"),
        "a malformed program did not report its parse failure: {error}"
    );

    let dir = scratch_dir("malformed");
    let source = dir.join("broken.rb");
    fs::write(&source, broken).expect("scratch source should be writable");
    let output = run(&[
        "format",
        "--from=spanish",
        "--to=english",
        source.to_str().unwrap(),
    ]);
    assert!(
        !output.status.success(),
        "a malformed program was formatted"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Format error"),
        "the failure was not reported: {stderr}"
    );
}

#[test]
fn edge_french_module_with_canonical_keyword_is_french() {
    // `module` is both the canonical keyword and French's own spelling. Its
    // presence must not short-circuit detection to English.
    let source = "module Foo\n    dire \"bonjour\"\nfin\n";
    assert_eq!(dialect::detect(source), Some(Dialect::French));

    let canonical = dialect::translate(
        source,
        Dialect::French,
        Dialect::English,
        FormatStyle::English,
    )
    .expect("a French module should translate back to canonical English");
    assert!(canonical.contains("module Foo"), "{canonical}");
    assert!(canonical.contains("say \"bonjour\""), "{canonical}");
    assert!(canonical.contains("end"), "{canonical}");
    assert_eq!(dialect::detect(&canonical), Some(Dialect::English));

    // A canonical keyword such as `no` inside Spanish is still Spanish.
    let spanish = "si x es no entonces\n    decir \"hola\"\nfin\n";
    assert_eq!(dialect::detect(spanish), Some(Dialect::Spanish));
}

#[test]
fn edge_dialect_statement_word_as_english_call_is_not_rewritten() {
    // A statement-opening dialect spelling in call position is a canonical
    // English function name, not evidence of that dialect.
    let dir = scratch_dir("english-call-collision");
    for (file_name, word, source) in [
        ("decir-call.rb", "decir", "decir(1)\n"),
        ("imprimir-call.rb", "imprimir", "imprimir(1)\n"),
        ("para-call.rb", "para", "para(5)\n"),
    ] {
        assert_eq!(
            dialect::detect(source),
            Some(Dialect::English),
            "canonical English call to '{word}' was detected as a dialect: {source}"
        );

        let file = dir.join(file_name);
        fs::write(&file, source).expect("scratch source should be writable");
        let output = run(&["format", file.to_str().unwrap()]);
        assert!(
            output.status.success(),
            "rb format rejected canonical English call to '{word}': {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            source,
            "rb format rewrote canonical English call to '{word}'"
        );
    }
}

#[test]
fn cli_spaced_dialect_flags_and_missing_value() {
    let dir = scratch_dir("cli-spaced-dialect-flags");
    let file = dir.join("canonical.rb");
    fs::write(&file, ENGLISH).expect("scratch source should be writable");

    let canonical = formatter::format_with_style(ENGLISH, FormatStyle::English).unwrap();

    let spanish = run(&["format", "--to", "spanish", file.to_str().unwrap()]);
    assert!(
        spanish.status.success(),
        "rb format --to spanish failed: {}",
        String::from_utf8_lossy(&spanish.stderr)
    );
    let spanish_text = String::from_utf8_lossy(&spanish.stdout).to_string();
    assert!(
        spanish_text.contains("establecer count a 10"),
        "{spanish_text}"
    );
    assert!(!spanish_text.contains("set count"), "{spanish_text}");

    let spanish_file = dir.join("spanish.rb");
    fs::write(&spanish_file, &spanish_text).expect("scratch dialect should be writable");

    let back = run(&[
        "format",
        "--from",
        "spanish",
        "--to",
        "english",
        spanish_file.to_str().unwrap(),
    ]);
    assert!(
        back.status.success(),
        "rb format --from spanish --to english failed: {}",
        String::from_utf8_lossy(&back.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&back.stdout), canonical);

    for flag in ["--to", "--from"] {
        let missing = run(&["format", flag]);
        assert!(
            !missing.status.success(),
            "rb format accepted {flag} without a value"
        );
        let stderr = String::from_utf8_lossy(&missing.stderr);
        assert!(
            stderr.contains(&format!("{flag} needs a value")),
            "missing-value refusal did not explain {flag}: {stderr}"
        );
    }
}

#[test]
fn cli_formats_to_a_dialect_and_back_to_canonical_english() {
    let dir = scratch_dir("cli-round-trip");
    let canonical_file = dir.join("canonical.rb");
    let spanish_file = dir.join("spanish.rb");
    fs::write(&canonical_file, ENGLISH).expect("scratch source should be writable");

    let canonical = run(&["format", canonical_file.to_str().unwrap()]);
    assert!(canonical.status.success());
    let canonical = String::from_utf8_lossy(&canonical.stdout).to_string();
    assert!(canonical.contains("set count to 10"));

    let spanish = run(&["format", "--to=spanish", canonical_file.to_str().unwrap()]);
    assert!(spanish.status.success());
    let spanish = String::from_utf8_lossy(&spanish.stdout).to_string();
    assert!(spanish.contains("establecer count a 10"), "{spanish}");
    assert!(!spanish.contains("set count"), "{spanish}");

    fs::write(&spanish_file, &spanish).expect("scratch dialect should be writable");

    // No `--from`: the dialect is detected from the file itself.
    let back = run(&["format", "--to=english", spanish_file.to_str().unwrap()]);
    assert!(back.status.success());
    assert_eq!(String::from_utf8_lossy(&back.stdout), canonical);

    // A dialect file formatted into its own dialect is already formatted.
    let check = run(&[
        "format",
        "--to=spanish",
        "--check",
        spanish_file.to_str().unwrap(),
    ]);
    assert!(
        check.status.success(),
        "a dialect file was reported as unformatted: {}",
        String::from_utf8_lossy(&check.stderr)
    );
}
