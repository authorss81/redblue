//! Phase-323: TOML writer, safe YAML/XML modules and streaming JSON/CSV readers.
//!
//! Every case runs through both the tree-walking interpreter and the bytecode
//! VM, because the new modules are builtins reached by both engines.

use std::path::{Path, PathBuf};

use redblue::bytecode::compile_source;
use redblue::bytecode::vm::BytecodeVm;
use redblue::{run_source, run_source_value, Value, ValueKind};

#[track_caller]
fn tree(source: &str) -> Value {
    run_source_value(source)
        .unwrap_or_else(|error| panic!("tree-walker should run:\n{source}\n{error:?}"))
}

#[track_caller]
fn bytecode(source: &str) -> Value {
    let chunk = compile_source(source)
        .unwrap_or_else(|error| panic!("source should compile:\n{source}\n{error:?}"));
    let mut vm = BytecodeVm::new();
    vm.run(&chunk)
        .unwrap_or_else(|error| panic!("bytecode VM should run:\n{source}\n{error:?}"))
}

#[track_caller]
fn both(source: &str) -> Value {
    let walked = tree(source);
    let compiled = bytecode(source);
    assert_eq!(
        walked, compiled,
        "the two engines disagree about the value of:\n{source}"
    );
    walked
}

#[track_caller]
fn both_refuse(source: &str, needle: &str) {
    let walked = run_source(source)
        .expect_err("the tree-walker should have refused the program")
        .message()
        .to_string();
    assert!(
        walked.to_lowercase().contains(&needle.to_lowercase()),
        "the tree-walker's refusal does not mention '{needle}':\n{source}\n{walked}"
    );

    let chunk = compile_source(source)
        .unwrap_or_else(|error| panic!("source should compile:\n{source}\n{error:?}"));
    let mut vm = BytecodeVm::new();
    let compiled = vm
        .run(&chunk)
        .expect_err("the bytecode VM should have refused the program")
        .message()
        .to_string();
    assert!(
        compiled.to_lowercase().contains(&needle.to_lowercase()),
        "the bytecode VM's refusal does not mention '{needle}':\n{source}\n{compiled}"
    );
}

fn scratch(tag: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/p323")
        .join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch directory");
    dir
}

fn quoted(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

// ------------------------------------------------------------------ TOML

#[test]
fn edge_toml_stringify_round_trips_nested_values_deterministically() {
    let source = r#"
set doc to {
    z: 1,
    a: "hi\nthere",
    nested: {b: yes, a: 2.5},
    list: [1, "two", no],
    empty: []
}
set text to toml.stringify(doc)
set roundtrip to toml.parse(text)
[roundtrip is doc, text]
"#;
    let value = both(source);
    let ValueKind::List(items) = value.kind() else {
        panic!("expected [roundtrip, text], got {value}");
    };
    assert!(
        items[0] == Value::YesNo(true),
        "toml.parse(toml.stringify(doc)) must equal doc"
    );
    let ValueKind::Text(text) = items[1].kind() else {
        panic!("expected text");
    };
    let text = text.to_string();
    assert_eq!(
        text,
        "a = \"hi\\nthere\"\n\
         empty = []\n\
         list = [1, \"two\", false]\n\
         nested = {a = 2.5, b = true}\n\
         z = 1",
        "tables and keys must be emitted in sorted order"
    );
}

#[test]
fn edge_toml_stringify_refuses_non_record_and_nothing_values() {
    both_refuse("toml.stringify(1)", "toml.stringify");
    both_refuse("toml.stringify([1, 2])", "toml.stringify");
    both_refuse("toml.stringify({a: nothing})", "toml.stringify");
}

#[test]
fn edge_toml_stringify_quotes_keys_and_strings_that_need_it() {
    let json = r#"{"a key":"say \"hi\" \\ ok","":"empty key","a.b":-0.5}"#;
    let redblue_string = json.replace('\\', "\\\\").replace('"', "\\\"");
    let source = format!(
        "set doc to json.parse(\"{redblue_string}\")\nset text to toml.stringify(doc)\n[toml.parse(text) is doc, text]\n"
    );
    let value = both(&source);
    let ValueKind::List(items) = value.kind() else {
        panic!("expected list");
    };
    assert!(
        items[0] == Value::YesNo(true),
        "quoted keys must round-trip"
    );
    let ValueKind::Text(text) = items[1].kind() else {
        panic!("expected text");
    };
    assert!(text.to_string().contains("\"\" = \"empty key\""));
}

// ------------------------------------------------------------------ YAML

#[test]
fn edge_yaml_round_trips_mappings_sequences_and_scalars() {
    let source = r#"
set doc to {
    name: "Ada",
    note: "line\nbreak",
    active: yes,
    count: 3,
    ratio: 0.25,
    missing: nothing,
    tags: ["one", "two"],
    nested: {b: 2, a: [1, no]}
}
set text to yaml.stringify(doc)
set roundtrip to yaml.parse(text)
[roundtrip is doc, text]
"#;
    let value = both(source);
    let ValueKind::List(items) = value.kind() else {
        panic!("expected list");
    };
    assert!(
        items[0] == Value::YesNo(true),
        "yaml.parse(yaml.stringify(doc)) must equal doc"
    );
    let ValueKind::Text(text) = items[1].kind() else {
        panic!("expected text");
    };
    let text = text.to_string();
    assert!(
        text.find("active:").unwrap() < text.find("name:").unwrap(),
        "yaml.stringify keys must be sorted: {text}"
    );
}

#[test]
fn edge_yaml_parses_anchors_and_refuses_alias_bombs() {
    let value = both("yaml.parse(\"a: &a [1, 2, 3]\\nb: *a\\n\")");
    assert_eq!(
        value,
        tree("yaml.parse(\"a: [1, 2, 3]\\nb: [1, 2, 3]\\n\")"),
        "a small alias expands to the anchored value"
    );

    let bomb = "a: &a [x, x, x, x, x, x, x, x]\n\
                b: &b [*a, *a, *a, *a, *a, *a, *a, *a]\n\
                c: &c [*b, *b, *b, *b, *b, *b, *b, *b]\n\
                d: &d [*c, *c, *c, *c, *c, *c, *c, *c]\n\
                e: [*d, *d, *d, *d, *d, *d, *d, *d]\n";
    let escaped = bomb
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n");
    both_refuse(&format!("yaml.parse(\"{escaped}\")"), "alias");
}

#[test]
fn edge_yaml_refuses_custom_tags_undefined_aliases_and_malformed_input() {
    both_refuse("yaml.parse(\"!ruby/object:User {}\")", "tag");
    both_refuse("yaml.parse(\"a: !!python/object x\")", "tag");
    both_refuse("yaml.parse(\"a: *missing\")", "alias");
    both_refuse("yaml.parse(\"a: [1, 2\")", "yaml");
}

#[test]
fn edge_yaml_plain_scalars_keep_apostrophes_and_comments() {
    let source = r#"
set doc to yaml.parse("name: O'Brien # note\nquoted: \"a # b\" # tail\nlist: [O'Brien, 2] # flow\nmap: {who: O'Brien, note: 'it''s # here'}\n")
[doc.name, doc.quoted, doc.list[0], doc.list[1], doc.map.who, doc.map.note]
"#;
    let expected = tree(r#"["O'Brien", "a # b", "O'Brien", 2, "O'Brien", "it's # here"]"#);
    assert_eq!(
        both(source),
        expected,
        "an apostrophe in a plain scalar must not start a quoted scalar"
    );
}

#[test]
fn edge_yaml_plain_scalar_with_colon() {
    let source = r#"
set url to yaml.parse("http://example.com")
set clock to yaml.parse("12:30")
set keyed to yaml.parse("http://example.com: value")
set flow to yaml.parse("{url: http://example.com}")
[url, clock, keys(keyed), flow.url]
"#;
    assert_eq!(
        both(source),
        tree(r#"["http://example.com", "12:30", ["http://example.com"], "http://example.com"]"#),
        "a colon not followed by whitespace must stay inside a plain scalar"
    );
}

#[test]
fn edge_yaml_refuses_duplicate_mapping_keys_with_line_number() {
    both_refuse("yaml.parse(\"a: 1\\na: 2\")", "line 2: duplicate");
    both_refuse(
        "yaml.parse(\"outer:\\n  x: 1\\n  x: 2\")",
        "line 3: duplicate",
    );
    both_refuse("yaml.parse(\"m: {a: 1, a: 2}\")", "line 1: duplicate");
}

// ------------------------------------------------------------------ XML

#[test]
fn edge_xml_round_trips_and_orders_attributes_deterministically() {
    let source = r#"
set node to xml.parse("<root z=\"1\" a=\"2\"><child>hi &amp; bye</child><empty/></root>")
set text to xml.stringify(node)
set roundtrip to xml.parse(text)
[node is roundtrip, text]
"#;
    let value = both(source);
    let ValueKind::List(items) = value.kind() else {
        panic!("expected list");
    };
    assert!(items[0] == Value::YesNo(true), "xml must round-trip");
    let ValueKind::Text(text) = items[1].kind() else {
        panic!("expected text");
    };
    assert_eq!(
        text.to_string(),
        "<root a=\"2\" z=\"1\"><child>hi &amp; bye</child><empty/></root>",
        "attributes must be sorted and entities escaped"
    );
}

#[test]
fn edge_xml_disables_doctype_xxe_and_unknown_entities() {
    let doctype = r#"<!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><foo>&xxe;</foo>"#;
    let escaped = doctype.replace('\\', "\\\\").replace('"', "\\\"");
    both_refuse(&format!("xml.parse(\"{escaped}\")"), "DOCTYPE");
    both_refuse("xml.parse(\"<a>&nbsp;</a>\")", "entity");
    both_refuse("xml.parse(\"<a></b>\")", "xml");
    both_refuse("xml.parse(\"<a>\")", "xml");
}

#[test]
fn edge_xml_rejects_numeric_character_references_outside_the_xml_charset() {
    for source in [
        r#"xml.parse("<a>&#0;</a>")"#,
        r#"xml.parse("<a>&#1;</a>")"#,
        r#"xml.parse("<a>&#xB;</a>")"#,
        r#"xml.parse("<a x='&#x0;'/>")"#,
    ] {
        both_refuse(source, "not allowed in XML");
    }
    assert_eq!(
        both(r#"xml.parse("<a>&#65;&#x42;</a>").children[0]"#),
        tree("\"AB\""),
        "valid numeric character references must still decode"
    );
}

#[test]
fn edge_xml_reads_comments_cdata_and_processing_instructions() {
    let source = r#"
set xml_text to "<?xml version=\"1.0\"?>\n<!-- before <ignored/> -->\n<root><!-- inside -->head<a><![CDATA[x < y & z]]></a>tail<?target data?><b/><!-- end --></root>\n<!-- after -->\n<?pi done?>"
set node to xml.parse(xml_text)
[
    node.name,
    length(node.children),
    node.children[0],
    node.children[1].name,
    node.children[1].children[0],
    node.children[2],
    node.children[3].name
]
"#;
    assert_eq!(
        both(source),
        tree(r#"["root", 4, "head", "a", "x < y & z", "tail", "b"]"#),
        "comments and processing instructions must be skipped while CDATA is text"
    );
}

#[test]
fn edge_xml_refuses_unterminated_comments_pis_and_cdata() {
    both_refuse("xml.parse(\"<!-- never ends\")", "unterminated comment");
    both_refuse(
        "xml.parse(\"<a><!-- never ends</a>\")",
        "unterminated comment",
    );
    both_refuse("xml.parse(\"<a/><!-- trailing\")", "unterminated comment");
    both_refuse(
        "xml.parse(\"<?pi never ends\")",
        "unterminated processing instruction",
    );
    both_refuse(
        "xml.parse(\"<a><?pi never ends</a>\")",
        "unterminated processing instruction",
    );
    both_refuse(
        "xml.parse(\"<a/><?pi trailing\")",
        "unterminated processing instruction",
    );
    both_refuse(
        "xml.parse(\"<a><![CDATA[never ends</a>\")",
        "unterminated CDATA",
    );
}

#[test]
fn edge_xml_caps_entity_expansion() {
    let payload = "&#65;".repeat(10_500);
    let source = format!("xml.parse(\"<a>{payload}</a>\")");
    both_refuse(&source, "entity expansion");
}

#[test]
fn edge_xml_parse_refuses_the_depth_limit() {
    let depth = 130;
    let document = format!("{}{}", "<a>".repeat(depth), "</a>".repeat(depth));
    let source = format!("xml.parse(\"{document}\")");
    both_refuse(&source, "nesting exceeds");
}

#[test]
fn edge_toml_and_yaml_stringify_refuse_deeply_nested_values() {
    for call in ["toml.stringify({deep: deep})", "yaml.stringify(deep)"] {
        let source = format!(
            "set deep to \"leaf\"\n\
             set i to 0\n\
             while i < 101\n\
                 set deep to [deep]\n\
                 set i to i + 1\n\
             end\n\
             {call}"
        );
        both_refuse(&source, "nest");
    }
}

#[test]
fn edge_xml_stringify_refuses_bad_values_and_names() {
    both_refuse(
        "xml.stringify({name: \"\", attributes: {}, children: []})",
        "xml",
    );
    both_refuse(
        "xml.stringify({name: \"a b\", attributes: {}, children: []})",
        "xml",
    );
    both_refuse(
        "xml.stringify({name: \"a\", attributes: {x: 1}, children: []})",
        "xml",
    );
    both_refuse(
        r#"xml.stringify({name: "a", attributes: json.parse("{\"bad name\": \"x\"}"), children: []})"#,
        "attribute name",
    );
    both_refuse(
        r#"xml.stringify({name: "a", attributes: json.parse("{\"1<\": \"y\"}"), children: []})"#,
        "attribute name",
    );
}

// ------------------------------------------------------------------ JSON streaming

#[test]
fn edge_json_open_lines_streams_values_and_closes_on_eof() {
    let dir = scratch("json-stream");
    let path = dir.join("items.jsonl");
    std::fs::write(&path, "\u{feff}{\"a\": 1}\n\n  {\"a\": 2}\r\n{\"a\": 3}\n")
        .expect("fixture written");
    let value = both(&format!(
        "set h to json.open_lines(\"{path}\")\n\
         set out to []\n\
         set item to json.next_item(h)\n\
         while item is not nothing\n\
             append(\"out\", item.a)\n\
             set item to json.next_item(h)\n\
         end\n\
         json.close(h)\n\
         out",
        path = quoted(&path)
    ));
    assert_eq!(
        value,
        tree("[1, 2, 3]"),
        "streaming JSON must skip blank lines and decode values in order"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_json_open_lines_refuses_closed_handles_and_bad_arguments() {
    let dir = scratch("json-closed");
    let path = dir.join("one.jsonl");
    std::fs::write(&path, "1\n").expect("fixture written");
    let source = format!(
        "set h to json.open_lines(\"{path}\")\n\
         json.close(h)\n\
         json.next_item(h)",
        path = quoted(&path)
    );
    both_refuse(&source, "closed");
    both_refuse(
        "json.next_item({kind: \"json_reader\", id: 1, token: \"x\"})",
        "json",
    );
    both_refuse("json.open_lines(\"/no/such/file\")", "Failed to open");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_json_stream_error_names_line_and_closes_the_handle() {
    let dir = scratch("json-bad");
    let path = dir.join("bad.jsonl");
    std::fs::write(&path, "{\"ok\": true}\nnot json\n").expect("fixture written");
    let source = format!(
        "set h to json.open_lines(\"{path}\")\n\
         set first to json.next_item(h)\n\
         set message to \"\"\n\
         try\n\
             json.next_item(h)\n\
         catch error of Runtime e\n\
             set message to e.message\n\
         end\n\
         set after to json.next_item(h)\n\
         set close_ok to no\n\
         try\n\
             json.close(h)\n\
             set close_ok to yes\n\
         catch error of Runtime e\n\
             set close_ok to no\n\
         end\n\
         set has_line to contains(message, \"line 2\")\n\
         set has_path to contains(message, \"bad.jsonl\")\n\
         [first.ok, has_line, has_path, after is nothing, close_ok]",
        path = quoted(&path)
    );
    assert_eq!(
        both(&source).to_string(),
        "[yes, yes, yes, yes, yes]",
        "a malformed line must name its line and file and finish the handle"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_json_stream_processes_100k_rows_without_building_one_value() {
    let dir = scratch("json-100k");
    let path = dir.join("big.jsonl");
    let mut content = String::with_capacity(2_000_000);
    for index in 0..100_000 {
        content.push_str("{\"i\":");
        content.push_str(&index.to_string());
        content.push_str("}\n");
    }
    std::fs::write(&path, content).expect("fixture written");
    let source = format!(
        "set h to json.open_lines(\"{path}\")\n\
         set count to 0\n\
         set total to 0\n\
         set item to json.next_item(h)\n\
         while item is not nothing\n\
             set count to count + 1\n\
             set total to total + item.i\n\
             set item to json.next_item(h)\n\
         end\n\
         json.close(h)\n\
         [count, total]",
        path = quoted(&path)
    );
    assert_eq!(
        both(&source).to_string(),
        "[100000, 4999950000]",
        "100k rows must stream in bounded memory"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_json_stream_refuses_an_oversized_record() {
    let dir = scratch("json-big-line");
    let path = dir.join("huge.jsonl");
    let mut line = String::from("\"");
    line.push_str(&"x".repeat(1_500_000));
    line.push_str("\"\n");
    std::fs::write(&path, line).expect("fixture written");
    let source = format!(
        "set h to json.open_lines(\"{path}\")\n\
         json.next_item(h)",
        path = quoted(&path)
    );
    both_refuse(&source, "maximum record size");
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------------------ CSV streaming

#[test]
fn edge_csv_open_stream_matches_csv_parse_for_quoted_and_multiline_fields() {
    let dir = scratch("csv-stream");
    let path = dir.join("rows.csv");
    let content = "name,note\r\n\
                   Ada,\"hello, world\"\r\n\
                   Grace,\"line1\nline2\"\r\n\
                   \"  pad  \",\"say \"\"hi\"\"\"\r\n\
                   \r\n\
                   last,row";
    std::fs::write(&path, content).expect("fixture written");
    let source = format!(
        "set path to \"{path}\"\n\
         set h to csv.open_stream(path)\n\
         set rows to []\n\
         set row to csv.next_row(h)\n\
         while row is not nothing\n\
             append(\"rows\", row)\n\
             set row to csv.next_row(h)\n\
         end\n\
         csv.close(h)\n\
         [rows, rows is csv.parse(files.read(path))]",
        path = quoted(&path)
    );
    let value = both(&source);
    let ValueKind::List(items) = value.kind() else {
        panic!("expected list");
    };
    assert!(
        items[1] == Value::YesNo(true),
        "streaming CSV must agree with csv.parse row for row"
    );
    // The textual form of a nested list with a newline is awkward to spell
    // literally, so assert the row shapes directly as well.
    let ValueKind::List(rows) = items[0].kind() else {
        panic!("expected rows");
    };
    assert_eq!(rows.len(), 6, "six rows, including the blank one");
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|row| match row.kind() {
            ValueKind::List(cells) => cells
                .iter()
                .map(|cell| match cell.kind() {
                    ValueKind::Text(text) => text.to_string(),
                    other => panic!("expected text cell, got {other:?}"),
                })
                .collect(),
            other => panic!("expected row, got {other:?}"),
        })
        .collect();
    assert_eq!(
        cells,
        vec![
            vec!["name".to_string(), "note".to_string()],
            vec!["Ada".to_string(), "hello, world".to_string()],
            vec!["Grace".to_string(), "line1\nline2".to_string()],
            vec!["  pad  ".to_string(), "say \"hi\"".to_string()],
            vec!["".to_string()],
            vec!["last".to_string(), "row".to_string()],
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_csv_stream_refuses_closed_handles_bad_arguments_and_overflow() {
    let dir = scratch("csv-bad");
    let path = dir.join("one.csv");
    std::fs::write(&path, "a,b\n").expect("fixture written");
    both_refuse(
        &format!(
            "set h to csv.open_stream(\"{path}\")\n\
         csv.close(h)\n\
         csv.next_row(h)",
            path = quoted(&path)
        ),
        "closed",
    );
    both_refuse(
        "csv.next_row({kind: \"csv_reader\", id: 1, token: \"x\"})",
        "csv",
    );
    both_refuse("csv.open_stream(\"/no/such/file\")", "Failed to open");

    let huge = dir.join("huge.csv");
    let mut line = String::from("a,");
    line.push_str(&"x".repeat(1_500_000));
    line.push('\n');
    std::fs::write(&huge, line).expect("fixture written");
    both_refuse(
        &format!(
            "set h to csv.open_stream(\"{path}\")\n\
         csv.next_row(h)",
            path = quoted(&huge)
        ),
        "maximum record size",
    );

    let unterminated = dir.join("open.csv");
    std::fs::write(&unterminated, "a,\"never closed\n").expect("fixture written");
    both_refuse(
        &format!(
            "set h to csv.open_stream(\"{path}\")\n\
         csv.next_row(h)",
            path = quoted(&unterminated)
        ),
        "unterminated",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_csv_stream_error_finishes_the_handle_for_next_and_close() {
    let dir = scratch("csv-error-finish");
    let path = dir.join("bad.csv");
    std::fs::write(&path, "a,\"never closed\n").expect("fixture written");
    let source = format!(
        "set h to csv.open_stream(\"{path}\")\n\
         set message to \"\"\n\
         try\n\
             csv.next_row(h)\n\
         catch error of Runtime e\n\
             set message to e.message\n\
         end\n\
         set after to csv.next_row(h)\n\
         set close_ok to no\n\
         try\n\
             csv.close(h)\n\
             set close_ok to yes\n\
         catch error of Runtime e\n\
             set close_ok to no\n\
         end\n\
         set has_path to contains(message, \"bad.csv\")\n\
         set has_line to contains(message, \"line 1\")\n\
         [contains(message, \"unterminated\"), has_path, has_line, after is nothing, close_ok]",
        path = quoted(&path)
    );
    assert_eq!(
        both(&source).to_string(),
        "[yes, yes, yes, yes, yes]",
        "a CSV error must name its file and line and finish the handle"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_csv_stream_processes_100k_rows_and_releases_slots_at_eof() {
    let dir = scratch("csv-100k");
    let path = dir.join("big.csv");
    let mut content = String::with_capacity(1_300_000);
    for index in 0..100_000 {
        content.push_str(&index.to_string());
        content.push_str(",row\n");
    }
    std::fs::write(&path, content).expect("fixture written");
    let source = format!(
        "set h to csv.open_stream(\"{path}\")\n\
         set count to 0\n\
         set row to csv.next_row(h)\n\
         while row is not nothing\n\
             set count to count + 1\n\
             set row to csv.next_row(h)\n\
         end\n\
         csv.close(h)\n\
         count",
        path = quoted(&path)
    );
    assert_eq!(both(&source).to_string(), "100000");

    // Opening and draining one file many times without leaking descriptors:
    // the EOF path releases the slot even before csv.close is called.
    let repeat = format!(
        "set i to 0\n\
         set count to 0\n\
         while i < 200\n\
             set h to csv.open_stream(\"{path}\")\n\
             set row to csv.next_row(h)\n\
             if row is not nothing then\n\
                 set count to count + 1\n\
             end\n\
             csv.close(h)\n\
             set i to i + 1\n\
         end\n\
         count",
        path = quoted(&path)
    );
    assert_eq!(both(&repeat).to_string(), "200");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_stream_readers_reject_non_path_arguments() {
    both_refuse("json.open_lines(1)", "path");
    both_refuse("csv.open_stream(1)", "path");
}

#[test]
fn edge_csv_bom_is_stripped_for_parse_and_streaming() {
    let dir = scratch("csv-bom");
    let path = dir.join("bom.csv");
    std::fs::write(&path, "\u{feff}name,note\r\nAda,ok\r\n").expect("fixture written");
    let source = format!(
        "set h to csv.open_stream(\"{path}\")\n\
         set rows to []\n\
         set row to csv.next_row(h)\n\
         while row is not nothing\n\
             append(\"rows\", row)\n\
             set row to csv.next_row(h)\n\
         end\n\
         csv.close(h)\n\
         set parsed to csv.parse(files.read(\"{path}\"))\n\
         [rows is parsed, rows[0][0], parsed[0][0]]",
        path = quoted(&path)
    );
    assert_eq!(
        both(&source),
        tree(r#"[yes, "name", "name"]"#),
        "a UTF-8 BOM at the start of a CSV file must not become part of the first cell"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn edge_xml_stringify_rejects_control_characters() {
    let bad_attribute = "xml.stringify({name: \"a\", attributes: {x: \"\\u0001\"}, children: []})";
    assert!(
        run_source(bad_attribute).is_err(),
        "a forbidden XML control character in an attribute must be refused"
    );
    both_refuse(bad_attribute, "not allowed in XML");
    both_refuse(
        "xml.stringify({name: \"a\", attributes: {}, children: [\"ok\\u000Bbad\"]})",
        "not allowed in XML",
    );
}

#[test]
fn edge_stream_readers_refuse_handles_of_another_kind() {
    let dir = scratch("stream-wrong-kind");
    let json_path = dir.join("one.jsonl");
    let csv_path = dir.join("one.csv");
    std::fs::write(&json_path, "1\n").expect("json fixture written");
    std::fs::write(&csv_path, "a\n").expect("csv fixture written");
    both_refuse(
        &format!(
            "set j to json.open_lines(\"{json}\")\n\
             csv.next_row(j)",
            json = quoted(&json_path)
        ),
        "csv.next_row",
    );
    both_refuse(
        &format!(
            "set c to csv.open_stream(\"{csv}\")\n\
             json.next_item(c)",
            csv = quoted(&csv_path)
        ),
        "json.next_item",
    );
    let _ = std::fs::remove_dir_all(&dir);
}
