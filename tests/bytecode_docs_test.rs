//! Guards that `docs/BYTECODE.md` describes the bytecode this build actually
//! implements.
//!
//! The document calls itself normative, so a stale opening tells a reader to
//! write a different format than the encoder writes. These tests read the
//! document exactly as a reader would and compare it against
//! `redblue::bytecode::FORMAT_VERSION`.

use std::fs;
use std::path::Path;

use redblue::bytecode::FORMAT_VERSION;

fn document() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/BYTECODE.md");
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("docs/BYTECODE.md should be readable: {error}"))
}

fn native_study() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("NATIVE.md");
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("NATIVE.md should be readable: {error}"))
}

/// Collapse every whitespace run (including Markdown line wraps) so a harmless
/// reflow cannot change what the prose says.
fn normalized_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn companion_docs() -> (String, String) {
    let bootstrap_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/BOOTSTRAP.md");
    let readme_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md");
    let bootstrap = fs::read_to_string(&bootstrap_path)
        .unwrap_or_else(|error| panic!("docs/BOOTSTRAP.md should be readable: {error}"));
    let readme = fs::read_to_string(&readme_path)
        .unwrap_or_else(|error| panic!("README.md should be readable: {error}"));
    (bootstrap, readme)
}

/// Whether the prose claims that nothing runs a `.rbc`.
///
/// Markdown emphasis and inline code are invisible to a reader, so a guard
/// that matches only the plain spelling cannot catch the historical
/// `Nothing *runs* a \`.rbc\` yet` sentence it was added to prevent. Strip the
/// markup, fold case and collapse whitespace before matching so any spelling
/// of the claim is rejected.
fn claims_nothing_runs_a_rbc(text: &str) -> bool {
    let unmarked: String = text
        .chars()
        .filter(|character| !matches!(character, '*' | '`' | '_'))
        .collect();
    let normalized = unmarked
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    normalized.contains("nothing runs a .rbc")
}

/// The companion documents must agree with `docs/BYTECODE.md`: they may not
/// repeat the stale "nothing runs a `.rbc`" claim and must name the VM.
fn validate_companion_docs(bootstrap: &str, readme: &str) -> Result<(), String> {
    for (name, text) in [("docs/BOOTSTRAP.md", bootstrap), ("README.md", readme)] {
        if claims_nothing_runs_a_rbc(text) {
            return Err(format!(
                "{name} still claims `Nothing runs a .rbc`; `rb vm` runs one"
            ));
        }
        if !text.contains("rb vm") {
            return Err(format!(
                "{name} does not name `rb vm` as the tool that runs a `.rbc`"
            ));
        }
    }
    Ok(())
}

/// The version the document states in its opening `**Format version: N.**`.
///
/// Every `**Format version: N.**` marker must agree: a document that opens with
/// the current version but repeats an older one later still tells a reader that
/// the older version is in play, so it has drifted just as surely as a stale
/// opening.
fn stated_format_version(document: &str) -> Result<u16, String> {
    let marker = "**Format version: ";
    let mut versions = Vec::new();
    let mut rest = document;
    let mut first_marker = true;
    while let Some(start) = rest.find(marker) {
        if first_marker {
            let prefix = &rest[..start];
            if let Some(offset) = prefix.to_lowercase().find("format version") {
                let earlier: String = prefix[offset..].chars().take(32).collect();
                return Err(format!(
                    "a format version statement appears before the opening marker: {earlier:?}"
                ));
            }
            first_marker = false;
        }
        let after = &rest[start + marker.len()..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return Err(format!(
                "the format version statement has no number: {:?}",
                after.chars().take(24).collect::<String>()
            ));
        }
        let suffix = &after[digits.len()..];
        if !suffix.starts_with(".**") {
            return Err(format!(
                "the format version statement must end with `.**`: {:?}",
                after.chars().take(24).collect::<String>()
            ));
        }
        let version = digits.parse::<u16>().map_err(|error| {
            format!("the stated format version {digits:?} is not a u16: {error}")
        })?;
        versions.push(version);
        rest = &suffix[3..];
    }
    let Some(&first) = versions.first() else {
        return Err(
            "docs/BYTECODE.md no longer states its format version as `**Format version: N.**`"
                .to_string(),
        );
    };
    if versions.iter().any(|version| *version != first) {
        return Err(format!(
            "docs/BYTECODE.md states more than one format version: {versions:?}"
        ));
    }
    Ok(first)
}

/// The version the document says "This build reads and writes `N`" for.
///
/// The opening marker is not the only place the version is stated: the prose
/// under `### Format version` names it again, and a document that updates one
/// while leaving the other stale tells a reader two different formats.
fn reads_and_writes_version(document: &str) -> Result<u16, String> {
    let marker = "reads and writes `";
    let mut versions = Vec::new();
    let mut rest = document;
    while let Some(start) = rest.find(marker) {
        let after = &rest[start + marker.len()..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return Err(format!(
                "the `reads and writes` statement has no number: {:?}",
                after.chars().take(24).collect::<String>()
            ));
        }
        let suffix = &after[digits.len()..];
        if !suffix.starts_with('`') {
            return Err(format!(
                "the `reads and writes` statement must close its number with a backtick: {:?}",
                after.chars().take(24).collect::<String>()
            ));
        }
        let version = digits.parse::<u16>().map_err(|error| {
            format!("the `reads and writes` version {digits:?} is not a u16: {error}")
        })?;
        versions.push(version);
        rest = &suffix[1..];
    }
    let Some(&first) = versions.first() else {
        return Err(
            "docs/BYTECODE.md no longer says `This build reads and writes `N``".to_string(),
        );
    };
    if versions.iter().any(|version| *version != first) {
        return Err(format!(
            "docs/BYTECODE.md says `reads and writes` more than one version: {versions:?}"
        ));
    }
    Ok(first)
}

/// Checks every drift the normative document must not have. Returns the
/// version it stated so callers can see what was compared.
fn validate(document: &str) -> Result<u16, String> {
    if claims_nothing_runs_a_rbc(document) {
        return Err(
            "docs/BYTECODE.md still claims `Nothing runs a .rbc`; `rb vm` runs one".to_string(),
        );
    }
    let stated = stated_format_version(document)?;
    if stated != FORMAT_VERSION {
        return Err(format!(
            "docs/BYTECODE.md states format version {stated}, but \
             src/bytecode/format.rs declares FORMAT_VERSION = {FORMAT_VERSION}"
        ));
    }
    let writes = reads_and_writes_version(document)?;
    if writes != FORMAT_VERSION {
        return Err(format!(
            "docs/BYTECODE.md says this build reads and writes `{writes}`, but \
             src/bytecode/format.rs declares FORMAT_VERSION = {FORMAT_VERSION}"
        ));
    }
    Ok(stated)
}

#[test]
fn documented_format_version_matches_the_encoder() {
    let document = document();
    let documented = validate(&document).expect("the document should not have drifted");
    assert_eq!(documented, FORMAT_VERSION);
}

#[test]
fn document_names_the_bytecode_vm_as_implemented() {
    let document = document();
    assert!(
        document.contains("`rb vm file.rbc`"),
        "docs/BYTECODE.md should say `rb vm file.rbc` runs bytecode"
    );
    assert!(
        document.contains("**S1b** implements"),
        "docs/BYTECODE.md should describe stage S1b as implemented"
    );
}

#[test]
fn edge_stale_documented_version_is_rejected() {
    let original = document();
    let current = format!("**Format version: {FORMAT_VERSION}.**");
    let stale = original.replacen(&current, "**Format version: 4.**", 1);
    assert_ne!(
        original, stale,
        "the document should open with version {FORMAT_VERSION}"
    );
    assert_eq!(stated_format_version(&stale), Ok(4));

    let error = validate(&stale).expect_err("a copy that says version 4 must be rejected");
    assert!(
        error.contains("format version 4")
            && error.contains(&format!("FORMAT_VERSION = {FORMAT_VERSION}")),
        "the rejection should name both versions, got: {error}"
    );
}

#[test]
fn edge_stale_reads_and_writes_version_is_rejected() {
    let original = document();
    let current = format!("This build reads and writes `{FORMAT_VERSION}`.");
    let stale = original.replacen(&current, "This build reads and writes `4`.", 1);
    assert_ne!(
        original, stale,
        "the document should say this build reads and writes `{FORMAT_VERSION}`"
    );

    let error = validate(&stale)
        .expect_err("a copy whose prose still says reads and writes `4` must be rejected");
    assert!(
        error.contains("reads and writes `4`")
            && error.contains(&format!("FORMAT_VERSION = {FORMAT_VERSION}")),
        "the rejection should name both versions, got: {error}"
    );
}

#[test]
fn edge_missing_or_malformed_version_is_rejected() {
    for malformed in [
        "",
        "# The Redblue bytecode format\n",
        "**Format version: **\n",
        "**Format version: six.**\n",
    ] {
        let error =
            validate(malformed).expect_err("a document without a numeric version must be rejected");
        assert!(
            error.contains("format version"),
            "the rejection should explain the missing or malformed version, got: {error}"
        );
    }
}

#[test]
fn edge_version_marker_with_trailing_garbage_is_rejected() {
    let malformed = format!("**Format version: {FORMAT_VERSION}beta.**\n");
    let error =
        validate(&malformed).expect_err("trailing garbage after the digits must be rejected");
    assert!(
        error.contains("must end with `.**`"),
        "the rejection should name the required closer, got: {error}"
    );
}

#[test]
fn edge_version_marker_without_closing_emphasis_is_rejected() {
    let malformed = format!("**Format version: {FORMAT_VERSION}\n");
    let error = validate(&malformed)
        .expect_err("a version marker without its closing `.**` must be rejected");
    assert!(
        error.contains("must end with `.**`"),
        "the rejection should name the missing closer, got: {error}"
    );
}

#[test]
fn edge_version_marker_closer_allows_following_prose() {
    let marked = format!(
        "**Format version: {FORMAT_VERSION}.** This document follows the marker.\n\
         A `u16`. This build reads and writes `{FORMAT_VERSION}`.\n"
    );
    assert_eq!(
        validate(&marked),
        Ok(FORMAT_VERSION),
        "prose after the closing `.**` must not be mistaken for a malformed version"
    );
}

#[test]
fn edge_nothing_runs_claim_is_rejected() {
    for stale_claim in ["Nothing runs a .rbc", "Nothing runs a `.rbc`"] {
        let doctored = format!("{}\n{stale_claim} yet.\n", document().trim_end());
        let error = validate(&doctored)
            .expect_err("a document claiming nothing runs a `.rbc` must be rejected");
        assert!(
            error.contains("Nothing runs a .rbc"),
            "the rejection should name the stale claim, got: {error}"
        );
    }
}

#[test]
fn edge_italicized_nothing_runs_claim_is_rejected() {
    let doctored = format!("{}\nNothing *runs* a `.rbc` yet.\n", document().trim_end());
    let error = validate(&doctored).expect_err(
        "the historical italicized claim must be rejected, not just the plain spelling",
    );
    assert!(
        error.contains("Nothing runs a .rbc"),
        "the rejection should name the stale claim, got: {error}"
    );
}

#[test]
fn edge_italicized_companion_claim_is_rejected() {
    let (bootstrap, readme) = companion_docs();
    let stale = format!("{}\nNothing *runs* a `.rbc` yet.\n", bootstrap.trim_end());
    let error = validate_companion_docs(&stale, &readme)
        .expect_err("an italicized stale claim in a companion document must be rejected");
    assert!(
        error.contains("Nothing runs a .rbc"),
        "the rejection should name the stale claim, got: {error}"
    );
}

#[test]
fn edge_native_study_does_not_repeat_the_stale_version() {
    let study = native_study();
    let study = normalized_whitespace(&study);
    let stale = "still says \"Format version: 4\"";
    assert!(
        !study.contains(stale),
        "NATIVE.md must not repeat the corrected `docs/BYTECODE.md` version-4 claim"
    );
    assert!(
        !study.contains("Format version: 4"),
        "NATIVE.md must not name the obsolete format version 4"
    );
    assert!(
        study.contains(&format!("Format version: {FORMAT_VERSION}")),
        "NATIVE.md should name the current documented format version, {FORMAT_VERSION}"
    );
}

#[test]
fn edge_future_documented_version_is_rejected() {
    let current = format!("**Format version: {FORMAT_VERSION}.**");
    let future = format!("**Format version: {}.**", FORMAT_VERSION + 1);
    let doctored = document().replacen(&current, &future, 1);
    assert_ne!(
        document(),
        doctored,
        "the document should state its current version"
    );

    let error =
        validate(&doctored).expect_err("a version newer than FORMAT_VERSION must be rejected");
    assert!(
        error.contains(&format!("FORMAT_VERSION = {FORMAT_VERSION}")),
        "the rejection should name the encoder's version, got: {error}"
    );
}

#[test]
fn edge_zero_documented_version_is_rejected() {
    let current = format!("**Format version: {FORMAT_VERSION}.**");
    let doctored = document().replacen(&current, "**Format version: 0.**", 1);
    assert_ne!(
        document(),
        doctored,
        "the document should state its current version"
    );

    let error = validate(&doctored).expect_err("version 0 must be rejected");
    assert!(
        error.contains("format version 0"),
        "the rejection should name version 0, got: {error}"
    );
}

#[test]
fn edge_stale_version_before_the_marker_is_rejected() {
    let doctored = format!("Format version: 4\n\n{}", document());
    let error = validate(&doctored)
        .expect_err("a stale version stated before the opening marker must be rejected");
    assert!(
        error.contains("before the opening marker"),
        "the rejection should explain that the stale statement precedes the marker, got: {error}"
    );
}

#[test]
fn edge_plain_version_line_before_the_marker_is_rejected() {
    let doctored = format!("This document follows format version 4.\n\n{}", document());
    let error = validate(&doctored)
        .expect_err("plain prose naming an older version before the marker must be rejected");
    assert!(
        error.contains("before the opening marker"),
        "the rejection should name the pre-marker version statement, got: {error}"
    );
}

#[test]
fn edge_second_stale_version_marker_is_rejected() {
    let doctored = format!("{}\n**Format version: 4.**\n", document().trim_end());
    let error = validate(&doctored)
        .expect_err("a document repeating an older version after the opening must be rejected");
    assert!(
        error.contains("more than one format version") && error.contains('4'),
        "the rejection should name the conflicting versions, got: {error}"
    );
}

#[test]
fn document_states_its_version_once() {
    let markers = document().matches("**Format version: ").count();
    assert_eq!(
        markers, 1,
        "docs/BYTECODE.md should state its version exactly once, found {markers} markers"
    );
}

#[test]
fn edge_repeated_current_version_marker_is_accepted() {
    let doctored = format!(
        "{}\n**Format version: {FORMAT_VERSION}.**\n",
        document().trim_end()
    );
    assert_eq!(
        validate(&doctored),
        Ok(FORMAT_VERSION),
        "repeating the current version must not be rejected as drift"
    );
}

#[test]
fn document_companions_agree_the_vm_runs_bytecode() {
    let (bootstrap, readme) = companion_docs();
    validate_companion_docs(&bootstrap, &readme)
        .expect("the companion docs should not have drifted");
    assert!(
        bootstrap.contains("[BYTECODE.md](BYTECODE.md)"),
        "docs/BOOTSTRAP.md should point at the normative bytecode document"
    );
    assert!(
        readme.contains(&format!("format v{FORMAT_VERSION}")),
        "README.md should name the current bytecode format version, {FORMAT_VERSION}"
    );
}

#[test]
fn edge_companion_docs_repeating_the_stale_claim_are_rejected() {
    let (bootstrap, readme) = companion_docs();
    let stale = format!("{}\nNothing runs a `.rbc` yet.\n", bootstrap.trim_end());
    let error = validate_companion_docs(&stale, &readme)
        .expect_err("a companion document repeating the stale claim must be rejected");
    assert!(
        error.contains("Nothing runs a .rbc"),
        "the rejection should name the stale claim, got: {error}"
    );
}

#[test]
fn edge_companion_docs_missing_the_vm_are_rejected() {
    let (bootstrap, _) = companion_docs();
    let readme_without_vm = "Bytecode exists, but no tool runs it.";
    let error = validate_companion_docs(&bootstrap, readme_without_vm)
        .expect_err("a companion document that never names `rb vm` must be rejected");
    assert!(
        error.contains("does not name `rb vm`"),
        "the rejection should explain the missing VM, got: {error}"
    );
}
