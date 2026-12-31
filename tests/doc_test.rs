//! `rb doc` turns `///` doc-comments and declarations into Markdown.

use std::process::Command;

const MODULE_SOURCE: &str = r#"/// Circle helpers.
module MathUtils
    /// The ratio of a circle's circumference to its diameter.
    constant PI to 3.14159

    /// Area of a circle.
    to circle_area(radius)
        give back PI * radius * radius
    end

    to undocumented()
        give back 1
    end

    export all
end
"#;

const OBJECT_SOURCE: &str = r#"/// A point in the plane.
object Point
    /// The x coordinate.
    has x default 0

    /// Makes a point.
    to can create(x, y)
        set this.x to x
        set this.y to y
    end
end
"#;

const EXTENDS_SOURCE: &str = r#"/// A derived point.
object Point extends Base
    /// The y coordinate.
    has y
end
"#;

const BARE_METHOD_SOURCE: &str = r#"/// A point.
object Point
    /// Makes a point.
    to create(x, y)
        set this.x to x
        set this.y to y
    end
end
"#;

#[test]
fn doc_generates_signatures_and_prose() {
    let markdown = redblue::doc::generate(MODULE_SOURCE).expect("valid module source");

    assert!(
        markdown.contains("## `Module MathUtils`"),
        "module heading missing:\n{markdown}"
    );
    assert!(
        markdown.contains("Circle helpers."),
        "module prose missing:\n{markdown}"
    );
    assert!(
        markdown.contains("### `constant PI`"),
        "constant heading missing:\n{markdown}"
    );
    assert!(
        markdown.contains("### `to circle_area(radius)`"),
        "function signature missing:\n{markdown}"
    );
    assert!(
        markdown.contains("Area of a circle."),
        "function prose missing:\n{markdown}"
    );
    assert!(
        markdown.contains("The ratio of a circle's circumference to its diameter."),
        "constant prose missing:\n{markdown}"
    );
}

#[test]
fn doc_renders_object_fields_and_methods() {
    let markdown = redblue::doc::generate(OBJECT_SOURCE).expect("valid object source");

    assert!(
        markdown.contains("## `object Point`"),
        "object heading missing:\n{markdown}"
    );
    assert!(
        markdown.contains("### `has x default ...`"),
        "field heading missing:\n{markdown}"
    );
    assert!(
        markdown.contains("### `to can create(x, y)`"),
        "method heading missing:\n{markdown}"
    );
    assert!(
        markdown.contains("The x coordinate."),
        "field prose missing:\n{markdown}"
    );
    assert!(
        markdown.contains("Makes a point."),
        "method prose missing:\n{markdown}"
    );
}

#[test]
fn doc_renders_bare_to_method_without_inventing_can() {
    let markdown = redblue::doc::generate(BARE_METHOD_SOURCE).expect("valid object source");

    assert!(
        markdown.contains("### `to create(x, y)`"),
        "a bare `to` method must keep its signature:\n{markdown}"
    );
    assert!(
        !markdown.contains("to can create"),
        "a bare `to` method must not gain a `can` it never had:\n{markdown}"
    );
    assert!(
        markdown.contains("Makes a point."),
        "method prose missing:\n{markdown}"
    );
}

#[test]
fn edge_doc_markers_inside_multiline_string_are_not_documentation() {
    let source = "set s to \"a\n/// bogus\n// b\"\nconstant A to 1\n";
    let markdown = redblue::doc::generate(source).expect("valid source");

    assert!(
        !markdown.contains("bogus"),
        "text inside a multi-line string must not become prose:\n{markdown}"
    );
    assert!(
        markdown.contains("## `constant A`"),
        "the declaration after the string must still be listed:\n{markdown}"
    );
    assert!(
        markdown.contains("_No documentation._"),
        "the string's contents must not document the next declaration:\n{markdown}"
    );
}

#[test]
fn edge_doc_after_multiline_string_is_still_recognised() {
    let source = "set s to \"a\nb\"\n/// Kept.\nconstant A to 1\n";
    let markdown = redblue::doc::generate(source).expect("valid source");

    assert!(
        markdown.contains("Kept."),
        "a real doc comment after a string must still be prose:\n{markdown}"
    );
}

#[test]
fn doc_renders_object_extends_clause() {
    let markdown = redblue::doc::generate(EXTENDS_SOURCE).expect("valid object source");

    assert!(
        markdown.contains("## `object Point extends Base`"),
        "object extends signature missing:\n{markdown}"
    );
    assert!(
        markdown.contains("A derived point."),
        "object prose missing:\n{markdown}"
    );
}

#[test]
fn doc_renders_field_without_default() {
    let markdown = redblue::doc::generate(EXTENDS_SOURCE).expect("valid object source");

    assert!(
        markdown.contains("### `has y`"),
        "field without a default must render without `default ...`:\n{markdown}"
    );
    assert!(
        !markdown.contains("has y default"),
        "a defaultless field must not claim a default:\n{markdown}"
    );
    assert!(
        markdown.contains("The y coordinate."),
        "field prose missing:\n{markdown}"
    );
}

#[test]
fn edge_blank_line_breaks_doc_association() {
    let source = "/// Section banner.\n\nto detached()\n    give back 1\nend\n";
    let markdown = redblue::doc::generate(source).expect("valid source");

    assert!(
        markdown.contains("## `to detached()`"),
        "the declaration must still be listed:\n{markdown}"
    );
    assert!(
        !markdown.contains("Section banner."),
        "a blank line must break the association:\n{markdown}"
    );
    assert!(
        markdown.contains("_No documentation._"),
        "a detached comment must leave the declaration undocumented:\n{markdown}"
    );
}

#[test]
fn edge_ordinary_comments_between_prose_and_declaration_are_skipped() {
    let source = "/// Documented despite the comments.\n// implementation note\n// second note\nto kept()\n    give back 1\nend\n";
    let markdown = redblue::doc::generate(source).expect("valid source");

    assert!(
        markdown.contains("Documented despite the comments."),
        "ordinary comments must not detach the prose:\n{markdown}"
    );
    assert!(
        !markdown.contains("_No documentation._"),
        "the declaration must keep its documentation:\n{markdown}"
    );
}

#[test]
fn edge_second_doc_run_before_declaration_is_merged() {
    let source = "/// first\n// note\n/// second\nto foo()\n    give back 1\nend\n";
    let markdown = redblue::doc::generate(source).expect("valid source");

    assert!(
        markdown.contains("first"),
        "the earlier doc run must not be discarded:\n{markdown}"
    );
    assert!(
        markdown.contains("second"),
        "the later doc run must not be discarded:\n{markdown}"
    );
    assert!(
        !markdown.contains("_No documentation._"),
        "the declaration must keep the merged documentation:\n{markdown}"
    );
}

#[test]
fn edge_four_slashes_is_not_documentation() {
    let source = "//// banner\nto plain()\n    give back 1\nend\n";
    let markdown = redblue::doc::generate(source).expect("valid source");

    assert!(
        !markdown.contains("banner"),
        "a `////` banner must not become prose:\n{markdown}"
    );
    assert!(
        markdown.contains("_No documentation._"),
        "a `////` banner must leave the declaration undocumented:\n{markdown}"
    );
}

#[test]
fn edge_undocumented_items_are_marked() {
    let markdown = redblue::doc::generate(MODULE_SOURCE).expect("valid module source");

    assert!(
        markdown.contains("### `to undocumented()`"),
        "an undocumented declaration must still be listed:\n{markdown}"
    );
    assert!(
        markdown.contains("_No documentation._"),
        "an undocumented declaration must be marked:\n{markdown}"
    );
}

#[test]
fn edge_empty_source_has_only_the_header() {
    let markdown = redblue::doc::generate("").expect("empty source is valid");
    assert_eq!(markdown, "# API Reference\n\n");
}

#[test]
fn edge_unicode_docstrings_are_preserved() {
    let source = "/// Résumé — 円の面積 🚀\nto area(radius)\n    give back radius\nend\n";
    let markdown = redblue::doc::generate(source).expect("valid source");

    assert!(
        markdown.contains("Résumé — 円の面積 🚀"),
        "UTF-8 prose was not preserved:\n{markdown}"
    );
}

#[test]
fn edge_malformed_source_is_rejected() {
    let source = "/// Broken.\nto broken()\n    give back 1\n";
    let error = redblue::doc::generate(source).expect_err("unclosed function must fail");
    assert!(
        error.to_string().contains("Expected 'end'"),
        "the parser error must name the missing end: {error}"
    );
}

#[test]
fn doc_success_prints_markdown_and_exits_zero() {
    let directory = std::path::Path::new("target/tmp");
    std::fs::create_dir_all(directory).expect("create the temp directory");
    let path = directory.join(format!("phase144_valid_{}.rb", std::process::id()));
    std::fs::write(
        &path,
        "/// Adds two numbers.\nto add(a, b)\n    give back a + b\nend\n",
    )
    .expect("write a valid source file");

    let output = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("doc")
        .arg(&path)
        .output()
        .expect("the rb binary must be runnable");
    let _ = std::fs::remove_file(&path);

    assert!(
        output.status.success(),
        "`rb doc` on a valid file must exit zero, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("# API Reference"),
        "the Markdown header must be printed:\n{stdout}"
    );
    assert!(
        stdout.contains("## `to add(a, b)`"),
        "the declaration heading must be printed:\n{stdout}"
    );
    assert!(
        stdout.contains("Adds two numbers."),
        "the doc-comment prose must be printed:\n{stdout}"
    );
}

#[test]
fn doc_output_order_is_repeatable() {
    let first = redblue::doc::generate(MODULE_SOURCE).expect("valid module source");
    let second = redblue::doc::generate(MODULE_SOURCE).expect("valid module source");
    assert_eq!(first, second, "two runs must produce identical Markdown");

    let area = first.find("to circle_area(radius)").expect("area listed");
    let undocumented = first
        .find("to undocumented()")
        .expect("undocumented listed");
    assert!(
        area < undocumented,
        "declarations must be rendered in source order:\n{first}"
    );
}

#[test]
fn edge_missing_file_reports_a_named_error() {
    let missing = format!("target/tmp/phase144_missing_{}.rb", std::process::id());
    let output = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("doc")
        .arg(&missing)
        .output()
        .expect("the rb binary must be runnable");

    assert!(
        !output.status.success(),
        "`rb doc` on a missing file must exit non-zero"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Error reading file"),
        "the failure must name the read error, got: {stderr}"
    );
    assert!(
        stderr.contains(&missing),
        "the failure must name the missing path, got: {stderr}"
    );
}

#[test]
fn edge_bare_doc_reports_guidance() {
    let output = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("doc")
        .output()
        .expect("the rb binary must be runnable");

    assert!(
        !output.status.success(),
        "`rb doc` without a file must exit non-zero"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("`rb doc` needs a file"),
        "the failure must explain that a file is required, got: {stderr}"
    );
    assert!(
        stderr.contains("rb doc modules/MathUtils.rb"),
        "the failure must show how to pass a file, got: {stderr}"
    );
}

#[test]
fn edge_cli_malformed_source_reports_doc_error() {
    let directory = std::path::Path::new("target/tmp");
    std::fs::create_dir_all(directory).expect("create the temp directory");
    let path = directory.join(format!("phase144_malformed_{}.rb", std::process::id()));
    std::fs::write(&path, "/// Broken.\nto broken()\n    give back 1\n")
        .expect("write a malformed source file");

    let output = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("doc")
        .arg(&path)
        .output()
        .expect("the rb binary must be runnable");
    let _ = std::fs::remove_file(&path);

    assert!(
        !output.status.success(),
        "`rb doc` on malformed source must exit non-zero"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Doc error:"),
        "the failure must be labelled as a doc error, got: {stderr}"
    );
    assert!(
        stderr.contains("Expected 'end'"),
        "the failure must name the missing end, got: {stderr}"
    );
}

#[test]
fn doc_renders_enum_variant_payload_types() {
    let source = "\
enum Option<T>
    Some of T
    None
end
enum Pair
    Both of number and text
end
";
    let markdown = redblue::doc::generate(source).expect("valid source");

    assert!(
        markdown.contains("## `enum Option<T>`"),
        "generic enum heading missing:\n{markdown}"
    );
    assert!(
        markdown.contains("### `Some of T`"),
        "variant payload type must be documented:\n{markdown}"
    );
    assert!(
        markdown.contains("### `None`"),
        "unit variant heading missing:\n{markdown}"
    );
    assert!(
        markdown.contains("### `Both of number and text`"),
        "multi-type variant payload must be documented:\n{markdown}"
    );
}
