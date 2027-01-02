//! End-to-end transcript tests for the `rb lsp` JSON-RPC 2.0 stdio server.
//!
//! Each test spawns the real binary, frames requests with Content-Length
//! headers, and inspects the JSON-RPC responses and notifications it emits.
//! This pins the transport and document synchronisation as well as the
//! language features the server advertises in `initialize`.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const SESSION_LIMIT: Duration = Duration::from_secs(25);

fn frame(message: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(message).expect("message serializes");
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(&body);
    out
}

fn parse_output(bytes: &[u8]) -> Vec<Value> {
    let mut messages = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        let Some(header_end) = bytes[index..]
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map(|position| index + position)
        else {
            break;
        };
        let header = String::from_utf8_lossy(&bytes[index..header_end]);
        let length = header
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("Content-Length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .expect("response carries Content-Length");
        let body_start = header_end + 4;
        let body_end = body_start + length;
        let body = &bytes[body_start..body_end];
        messages.push(serde_json::from_slice(body).expect("response body is JSON"));
        index = body_end;
    }
    messages
}

struct Run {
    messages: Vec<Value>,
    stderr: String,
    code: Option<i32>,
}

fn run_lsp(messages: &[Value]) -> Run {
    let mut input = Vec::new();
    for message in messages {
        input.extend_from_slice(&frame(message));
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the rb binary should start");

    let mut stdin = child.stdin.take().expect("stdin is piped");
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let errors = thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });

    let deadline = Instant::now() + SESSION_LIMIT;
    let status = loop {
        match child.try_wait().expect("child status is readable") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                writer.join().ok();
                let _ = reader.join();
                let _ = errors.join();
                panic!("rb lsp did not exit within {:?}", SESSION_LIMIT);
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    };
    writer.join().expect("writer thread");
    let output = reader.join().expect("reader thread");
    let stderr = errors.join().expect("stderr thread");
    Run {
        messages: parse_output(&output),
        stderr,
        code: status.code(),
    }
}

fn run_lsp_raw(input: &[u8]) -> (Option<i32>, String, Vec<Value>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the rb binary should start");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let bytes = input.to_vec();
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(&bytes);
    });
    let output = child.wait_with_output().expect("wait for rb lsp");
    writer.join().ok();
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).to_string(),
        parse_output(&output.stdout),
    )
}

fn request(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

fn initialize(id: i64) -> Value {
    request(
        id,
        "initialize",
        json!({
            "processId": null,
            "rootUri": "file:///virtual-redblue-lsp-workspace",
            "capabilities": {}
        }),
    )
}

fn open(uri: &str, text: &str) -> Value {
    notification(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "redblue", "version": 1, "text": text}}),
    )
}

fn response(messages: &[Value], id: i64) -> &Value {
    messages
        .iter()
        .find(|message| message.get("id").and_then(Value::as_i64) == Some(id))
        .unwrap_or_else(|| panic!("missing response id {id}: {messages:?}"))
}

fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

fn unique_temp_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("rb-lsp-{tag}-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp workspace is creatable");
    dir
}

#[test]
fn lsp_server_speaks_jsonrpc_and_shuts_down_cleanly() {
    let uri = "file:///virtual-redblue-lsp-workspace/doc.rbl";
    let source = "/// Adds one.\nto add_one(value)\n    give back value + 1\nend\n\nset   message   to   \"😀 café\"\nto caller()\n    set unused to 1\n    say add_one(message)\nend\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri, source),
        request(
            2,
            "textDocument/hover",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 8, "character": 10}
            }),
        ),
        request(
            3,
            "textDocument/signatureHelp",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 8, "character": 17}
            }),
        ),
        request(
            4,
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
        ),
        request(5, "workspace/symbol", json!({"query": "call"})),
        request(
            6,
            "textDocument/semanticTokens/full",
            json!({"textDocument": {"uri": uri}}),
        ),
        request(
            7,
            "textDocument/inlayHint",
            json!({
                "textDocument": {"uri": uri},
                "range": {
                    "start": {"line": 8, "character": 8},
                    "end": {"line": 8, "character": 23}
                }
            }),
        ),
        request(
            8,
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": {
                    "start": {"line": 7, "character": 8},
                    "end": {"line": 7, "character": 14}
                },
                "context": {"diagnostics": []}
            }),
        ),
        request(
            9,
            "textDocument/formatting",
            json!({"textDocument": {"uri": uri}, "options": {"tabSize": 4, "insertSpaces": true}}),
        ),
        request(10, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);

    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);

    let init = response(&run.messages, 1);
    let capabilities = &init["result"]["capabilities"];
    assert_eq!(capabilities["textDocumentSync"]["change"], 2);
    assert_eq!(capabilities["hoverProvider"], true);
    assert!(capabilities["signatureHelpProvider"].is_object());
    assert_eq!(capabilities["renameProvider"]["prepareProvider"], true);
    assert_eq!(capabilities["inlayHintProvider"], true);
    assert_eq!(capabilities["semanticTokensProvider"]["full"], true);
    assert_eq!(capabilities["codeActionProvider"], true);
    assert_eq!(capabilities["documentFormattingProvider"], true);
    assert_eq!(capabilities["callHierarchyProvider"], true);

    let diagnostics: Vec<&Value> = run
        .messages
        .iter()
        .filter(|m| {
            m.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics")
        })
        .collect();
    assert!(!diagnostics.is_empty(), "didOpen must publish diagnostics");
    let warnings = diagnostics[0]["params"]["diagnostics"]
        .as_array()
        .expect("diagnostics array");
    assert!(
        warnings.iter().any(|d| d["message"]
            .as_str()
            .unwrap_or("")
            .contains("Unused variable: 'unused'")),
        "the unused local must be reported: {warnings:?}"
    );

    let hover = response(&run.messages, 2);
    let hover_text = hover["result"]["contents"]["value"].as_str().unwrap_or("");
    assert!(
        hover_text.contains("add_one"),
        "hover names declaration: {hover}"
    );
    assert!(
        hover_text.contains("Adds one."),
        "hover carries doc comment: {hover}"
    );

    let signature = response(&run.messages, 3);
    assert_eq!(
        signature["result"]["signatures"][0]["label"],
        "add_one(value)"
    );
    assert_eq!(signature["result"]["activeParameter"], 0);

    let symbols = response(&run.messages, 4)["result"]
        .as_array()
        .expect("documentSymbol array");
    let names: Vec<&str> = symbols
        .iter()
        .filter_map(|symbol| symbol["name"].as_str())
        .collect();
    assert!(names.contains(&"add_one"), "document symbols: {names:?}");
    assert!(names.contains(&"caller"), "document symbols: {names:?}");

    let workspace = response(&run.messages, 5)["result"]
        .as_array()
        .expect("workspace symbol array");
    assert!(workspace.iter().any(|symbol| symbol["name"] == "caller"));

    let semantic: Vec<u64> = response(&run.messages, 6)["result"]["data"]
        .as_array()
        .expect("semantic tokens data")
        .iter()
        .map(|value| value.as_u64().expect("semantic token integer"))
        .collect();
    assert_eq!(
        semantic,
        vec![
            0, 0, 13, 9, 0, 1, 0, 2, 0, 0, 0, 3, 7, 3, 0, 0, 7, 1, 10, 0, 0, 1, 5, 2, 0, 0, 5, 1,
            10, 0, 1, 4, 4, 0, 0, 0, 5, 4, 0, 0, 0, 5, 5, 2, 0, 0, 6, 1, 10, 0, 0, 2, 1, 7, 0, 1,
            0, 3, 0, 0, 2, 0, 3, 0, 0, 0, 6, 7, 1, 0, 0, 10, 2, 0, 0, 0, 5, 9, 6, 0, 1, 0, 2, 0, 0,
            0, 3, 6, 3, 0, 0, 6, 1, 10, 0, 0, 1, 1, 10, 0, 1, 4, 3, 0, 0, 0, 4, 6, 1, 0, 0, 7, 2,
            0, 0, 0, 3, 1, 7, 0, 1, 4, 3, 0, 0, 0, 4, 7, 3, 0, 0, 7, 1, 10, 0, 0, 1, 7, 1, 0, 0, 7,
            1, 10, 0, 1, 0, 3, 0, 0
        ],
        "semantic tokens must pin type indices, modifiers and UTF-16 deltas"
    );

    let hints = response(&run.messages, 7)["result"]
        .as_array()
        .expect("inlay hints");
    assert!(
        hints.iter().any(|hint| hint["label"] == "value: "),
        "call-site parameter hint expected: {hints:?}"
    );

    let actions = response(&run.messages, 8)["result"]
        .as_array()
        .expect("code actions");
    let prefix = actions
        .iter()
        .find(|action| {
            action["title"]
                .as_str()
                .unwrap_or("")
                .contains("unused variable 'unused'")
        })
        .unwrap_or_else(|| panic!("missing unused-variable quick fix: {actions:?}"));
    assert_eq!(prefix["kind"], "quickfix");
    assert_eq!(prefix["edit"]["changes"][uri][0]["newText"], "_");

    let edits = response(&run.messages, 9)["result"]
        .as_array()
        .expect("formatting edits");
    assert!(!edits.is_empty(), "messy source should need formatting");
    let formatted = edits[0]["newText"].as_str().unwrap_or("");
    assert!(
        formatted.contains("set message to \"😀 café\""),
        "{formatted}"
    );

    let shutdown = response(&run.messages, 10);
    assert!(shutdown["result"].is_null());
}

#[test]
fn lsp_server_renames_across_open_documents_and_refuses_reserved_names() {
    let uri_a = "file:///virtual-redblue-lsp-workspace/a.rbl";
    let uri_b = "file:///virtual-redblue-lsp-workspace/b.rbl";
    let source_a = "to greet(name)\n    give back name\nend\nsay greet(\"x\")\nset n to abs(-1)\n";
    let source_b = "say greet(\"y\")\nimport a\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri_a, source_a),
        open(uri_b, source_b),
        request(
            2,
            "textDocument/prepareRename",
            json!({
                "textDocument": {"uri": uri_a},
                "position": {"line": 0, "character": 3}
            }),
        ),
        request(
            3,
            "textDocument/rename",
            json!({
                "textDocument": {"uri": uri_a},
                "position": {"line": 0, "character": 3},
                "newName": "welcome"
            }),
        ),
        request(
            4,
            "textDocument/prepareRename",
            json!({
                "textDocument": {"uri": uri_a},
                "position": {"line": 3, "character": 0}
            }),
        ),
        request(
            5,
            "textDocument/rename",
            json!({
                "textDocument": {"uri": uri_a},
                "position": {"line": 4, "character": 10},
                "newName": "magnitude"
            }),
        ),
        request(
            6,
            "textDocument/rename",
            json!({
                "textDocument": {"uri": uri_a},
                "position": {"line": 0, "character": 3},
                "newName": "if"
            }),
        ),
        request(7, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);

    let prepare = response(&run.messages, 2);
    assert_eq!(prepare["result"]["start"]["line"], 0);
    assert_eq!(prepare["result"]["start"]["character"], 3);
    assert_eq!(prepare["result"]["end"]["character"], 8);

    let rename = response(&run.messages, 3);
    let changes = &rename["result"]["changes"];
    let edits_a = changes[uri_a].as_array().expect("doc a edits");
    let edits_b = changes[uri_b].as_array().expect("doc b edits");
    assert_eq!(edits_a.len(), 2, "declaration and call in a: {edits_a:?}");
    assert_eq!(edits_b.len(), 1, "call in b: {edits_b:?}");
    assert_eq!(edits_b[0]["newText"], "welcome");
    assert!(edits_a.iter().all(|edit| edit["newText"] == "welcome"));

    let keyword_prepare = response(&run.messages, 4);
    assert!(
        keyword_prepare["result"].is_null(),
        "keywords are not renameable"
    );

    let builtin_rename = response(&run.messages, 5);
    assert!(
        builtin_rename.get("error").is_some(),
        "renaming builtin abs must fail: {builtin_rename}"
    );

    let reserved_rename = response(&run.messages, 6);
    assert!(
        reserved_rename.get("error").is_some(),
        "renaming to keyword if must fail: {reserved_rename}"
    );
}

#[test]
fn lsp_server_translates_utf16_positions_and_incremental_changes() {
    let uri = "file:///virtual-redblue-lsp-workspace/unicode.rbl";
    let source = "set message to \"😀 café\"\nsay \"😀\" + message\n";
    let line_one = "say \"😀\" + message";
    let message_char = utf16_len(&line_one[..line_one.find("message").unwrap()]) + 2;
    let declaration = "set message to \"😀 café\"";
    let café_start = utf16_len(&declaration[..declaration.find("café").unwrap()]);
    let café_end = café_start + utf16_len("café");
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri, source),
        request(
            2,
            "textDocument/hover",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 1, "character": message_char}
            }),
        ),
        notification(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": 2},
                "contentChanges": [
                    {
                        "range": {
                            "start": {"line": 0, "character": café_start},
                            "end": {"line": 0, "character": café_end}
                        },
                        "text": "tea"
                    },
                    {
                        "range": {
                            "start": {"line": 1, "character": 0},
                            "end": {"line": 1, "character": utf16_len(line_one)}
                        },
                        "text": "say message"
                    }
                ]
            }),
        ),
        request(
            3,
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
        ),
        notification(
            "textDocument/didClose",
            json!({"textDocument": {"uri": uri}}),
        ),
        request(4, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);

    let hover = response(&run.messages, 2);
    let value = hover["result"]["contents"]["value"].as_str().unwrap_or("");
    assert!(
        value.contains("message"),
        "UTF-16 column after an emoji must resolve the identifier: {hover}"
    );

    let diagnostic_notifications: Vec<&Value> = run
        .messages
        .iter()
        .filter(|m| {
            m.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics")
        })
        .collect();
    assert!(
        diagnostic_notifications.len() >= 3,
        "open, change, close notifications"
    );
    let after_change = diagnostic_notifications[1]["params"]["diagnostics"]
        .as_array()
        .expect("diagnostics array");
    assert!(
        after_change.is_empty(),
        "incremental UTF-16 edit should leave a clean file: {after_change:?}"
    );
    let after_close = diagnostic_notifications[2]["params"]["diagnostics"]
        .as_array()
        .expect("diagnostics array");
    assert!(after_close.is_empty(), "didClose clears diagnostics");
}

#[test]
fn lsp_server_offers_unused_import_typo_and_call_hierarchy_actions() {
    let uri = "file:///virtual-redblue-lsp-workspace/actions.rbl";
    let source = "import math\nset total to 1\nsay totl\n";
    let calls_uri = "file:///virtual-redblue-lsp-workspace/calls.rbl";
    let calls_source = "to leaf()\n    give back 1\nend\nto parent()\n    say leaf()\nend\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri, source),
        open(calls_uri, calls_source),
        request(
            2,
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 2, "character": 8}},
                "context": {"diagnostics": []}
            }),
        ),
        request(
            3,
            "textDocument/prepareCallHierarchy",
            json!({
                "textDocument": {"uri": calls_uri},
                "position": {"line": 3, "character": 3}
            }),
        ),
        request(
            4,
            "textDocument/prepareCallHierarchy",
            json!({
                "textDocument": {"uri": calls_uri},
                "position": {"line": 0, "character": 3}
            }),
        ),
        request(5, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);

    let actions = response(&run.messages, 2)["result"]
        .as_array()
        .expect("code actions")
        .clone();
    let titles: Vec<String> = actions
        .iter()
        .filter_map(|action| action["title"].as_str().map(str::to_string))
        .collect();
    assert!(
        titles
            .iter()
            .any(|title| title.contains("Remove unused import 'math'")),
        "unused import quick fix: {titles:?}"
    );
    assert!(
        titles
            .iter()
            .any(|title| title.contains("Prefix unused variable 'total'")),
        "unused variable quick fix: {titles:?}"
    );
    assert!(
        titles
            .iter()
            .any(|title| title.contains("Replace 'totl' with 'total'")),
        "typo quick fix: {titles:?}"
    );
    let typo_action = actions
        .iter()
        .find(|action| {
            action["title"]
                .as_str()
                .unwrap_or("")
                .contains("Replace 'totl'")
        })
        .expect("typo action");
    assert_eq!(typo_action["edit"]["changes"][uri][0]["newText"], "total");

    let parent_item = response(&run.messages, 3)["result"][0].clone();
    let leaf_item = response(&run.messages, 4)["result"][0].clone();
    assert_eq!(parent_item["name"], "parent");
    assert_eq!(leaf_item["name"], "leaf");

    let run_calls = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(calls_uri, calls_source),
        request(
            2,
            "textDocument/prepareCallHierarchy",
            json!({
                "textDocument": {"uri": calls_uri},
                "position": {"line": 3, "character": 3}
            }),
        ),
        request(
            3,
            "textDocument/prepareCallHierarchy",
            json!({
                "textDocument": {"uri": calls_uri},
                "position": {"line": 0, "character": 3}
            }),
        ),
        // Placeholders replaced below with a second transcript containing the
        // actual response items is unnecessary: outgoing/incoming are tested
        // with literal item payloads carrying the same uri and name.
        request(
            4,
            "callHierarchy/outgoingCalls",
            json!({
                "item": {
                    "name": "parent",
                    "kind": 12,
                    "uri": calls_uri,
                    "range": {"start": {"line": 3, "character": 0}, "end": {"line": 6, "character": 3}},
                    "selectionRange": {"start": {"line": 3, "character": 3}, "end": {"line": 3, "character": 9}}
                }
            }),
        ),
        request(
            5,
            "callHierarchy/incomingCalls",
            json!({
                "item": {
                    "name": "leaf",
                    "kind": 12,
                    "uri": calls_uri,
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 2, "character": 3}},
                    "selectionRange": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 7}}
                }
            }),
        ),
        request(6, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run_calls.code, Some(0), "stderr:\n{}", run_calls.stderr);
    let outgoing = response(&run_calls.messages, 4)["result"]
        .as_array()
        .expect("outgoing calls");
    assert!(
        outgoing.iter().any(|call| call["to"]["name"] == "leaf"),
        "parent calls leaf: {outgoing:?}"
    );
    let incoming = response(&run_calls.messages, 5)["result"]
        .as_array()
        .expect("incoming calls");
    let parent_call = incoming
        .iter()
        .find(|call| call["from"]["name"] == "parent")
        .unwrap_or_else(|| panic!("leaf is called by parent: {incoming:?}"));
    assert!(
        !parent_call["fromRanges"]
            .as_array()
            .expect("fromRanges")
            .is_empty(),
        "incoming call carries the call-site range"
    );
}

#[test]
fn lsp_server_reports_protocol_errors_for_bad_input() {
    assert!(
        redblue::lsp_server::decode_message(b"{ not json").is_err(),
        "malformed JSON must return an error"
    );
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        request(2, "redblue/doesNotExist", json!({})),
        request(
            3,
            "textDocument/hover",
            json!({"textDocument": {"uri": "file:///missing.rbl"}, "position": {"line": 0, "character": 0}}),
        ),
        request(
            4,
            "textDocument/semanticTokens/full",
            json!({"textDocument": {"uri": "file:///missing.rbl"}}),
        ),
        request(
            5,
            "textDocument/formatting",
            json!({"textDocument": {"uri": "file:///missing.rbl"}, "options": {}}),
        ),
        request(
            6,
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": "file:///missing.rbl"}}),
        ),
        request(7, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);
    let unknown = response(&run.messages, 2);
    assert_eq!(unknown["error"]["code"], -32601);
    for id in [3, 4, 5, 6] {
        let missing = response(&run.messages, id);
        assert_eq!(
            missing["error"]["code"], -32602,
            "unopened document request {id} must fail consistently: {missing}"
        );
    }
}

#[test]
fn edge_lsp_server_rejects_malformed_json_frame_without_crashing() {
    let mut input = Vec::new();
    input.extend_from_slice(&frame(&initialize(1)));
    let malformed = b"{ definitely not json";
    input.extend_from_slice(format!("Content-Length: {}\r\n\r\n", malformed.len()).as_bytes());
    input.extend_from_slice(malformed);
    input.extend_from_slice(&frame(&request(2, "shutdown", json!({}))));
    input.extend_from_slice(&frame(&notification("exit", json!({}))));

    let mut child = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("rb lsp starts");
    let mut stdin = child.stdin.take().expect("stdin");
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let output = child.wait_with_output().expect("wait for rb lsp");
    writer.join().ok();
    assert_eq!(output.status.code(), Some(0));
    let messages = parse_output(&output.stdout);
    assert!(
        messages
            .iter()
            .any(|message| message["error"]["code"] == -32700),
        "malformed JSON produces a parse error: {messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|message| message.get("id") == Some(&json!(2))),
        "server keeps serving after a parse error"
    );
}

#[test]
fn edge_lsp_server_handles_empty_document_and_out_of_bounds_positions() {
    let uri = "file:///virtual-redblue-lsp-workspace/empty.rbl";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri, ""),
        request(
            2,
            "textDocument/hover",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 0, "character": 0}
            }),
        ),
        request(
            3,
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
        ),
        request(
            4,
            "textDocument/semanticTokens/full",
            json!({"textDocument": {"uri": uri}}),
        ),
        request(
            5,
            "textDocument/hover",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 99, "character": 999}
            }),
        ),
        request(
            6,
            "textDocument/formatting",
            json!({"textDocument": {"uri": uri}, "options": {}}),
        ),
        request(7, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);
    assert!(response(&run.messages, 2)["result"].is_null());
    assert_eq!(response(&run.messages, 3)["result"], json!([]));
    assert_eq!(response(&run.messages, 4)["result"]["data"], json!([]));
    assert!(
        response(&run.messages, 5)["result"].is_null(),
        "an out-of-bounds position is answered with null, never a panic"
    );
    assert_eq!(response(&run.messages, 6)["result"], json!([]));
}

#[test]
fn edge_lsp_server_rename_skips_locally_bound_identifier_in_other_document() {
    let uri_a = "file:///virtual-redblue-lsp-workspace/rename_origin.rbl";
    let uri_b = "file:///virtual-redblue-lsp-workspace/rename_local.rbl";
    let uri_c = "file:///virtual-redblue-lsp-workspace/rename_remote.rbl";
    let uri_d = "file:///virtual-redblue-lsp-workspace/rename_unrelated.rbl";
    let source_a = "to total(value)\n    give back value\nend\nsay total(1)\n";
    let source_b = "set total to 5\nsay total\nimport rename_origin\n";
    let source_c = "say total(2)\nimport rename_origin\n";
    let source_d = "say total(2)\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri_a, source_a),
        open(uri_b, source_b),
        open(uri_c, source_c),
        open(uri_d, source_d),
        request(
            2,
            "textDocument/rename",
            json!({
                "textDocument": {"uri": uri_a},
                "position": {"line": 0, "character": 3},
                "newName": "sum"
            }),
        ),
        request(3, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);
    let changes = &response(&run.messages, 2)["result"]["changes"];
    assert_eq!(changes[uri_a].as_array().expect("origin edits").len(), 2);
    assert!(
        changes.get(uri_b).is_none(),
        "locally bound `total` in another document must not be edited: {changes}"
    );
    let remote = changes[uri_c]
        .as_array()
        .expect("caller in a file importing the origin module is edited");
    assert_eq!(remote.len(), 1);
    assert_eq!(remote[0]["newText"], "sum");
    assert!(
        changes.get(uri_d).is_none(),
        "an unrelated file that does not import the origin module must not be edited: {changes}"
    );
}

#[test]
fn edge_lsp_server_exit_without_shutdown_returns_nonzero() {
    let run = run_lsp(&[initialize(1), notification("exit", json!({}))]);
    assert_eq!(
        run.code,
        Some(1),
        "exit before shutdown must fail with a non-zero status: stderr:\n{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("shutdown"),
        "the server should log why it exited non-zero: {}",
        run.stderr
    );
}

#[test]
fn edge_lsp_server_rejects_out_of_range_incremental_change() {
    let uri = "file:///virtual-redblue-lsp-workspace/incremental_invalid.rbl";
    let source = "set value to 1\nsay value\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri, source),
        notification(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": 2},
                "contentChanges": [{
                    "range": {
                        "start": {"line": 99, "character": 0},
                        "end": {"line": 99, "character": 1}
                    },
                    "text": "corrupted"
                }]
            }),
        ),
        notification(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": 3},
                "contentChanges": [{
                    "range": {
                        "start": {"line": 1, "character": 4},
                        "end": {"line": 0, "character": 0}
                    },
                    "text": "bad"
                }]
            }),
        ),
        request(
            2,
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
        ),
        notification(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": 4},
                "contentChanges": [{"range": null, "text": source}]
            }),
        ),
        request(
            3,
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
        ),
        request(4, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);
    assert!(
        run.stderr.contains("didChange"),
        "rejected incremental changes must be logged: {}",
        run.stderr
    );
    let rejected = response(&run.messages, 2);
    assert_eq!(
        rejected["error"]["code"], -32602,
        "content requests must be rejected while desynchronized: {rejected}"
    );
    let message = rejected["error"]["message"].as_str().unwrap_or("");
    assert!(
        message.contains("desynchronized") && message.contains("textDocument/documentSymbol"),
        "the desync error must name the request: {rejected}"
    );
    let symbols = response(&run.messages, 3)["result"]
        .as_array()
        .expect("symbols array");
    let names: Vec<&str> = symbols
        .iter()
        .filter_map(|symbol| symbol["name"].as_str())
        .collect();
    assert_eq!(
        names,
        vec!["value"],
        "a full-text resync restores the unchanged document"
    );
    let log_messages = run
        .messages
        .iter()
        .filter(|message| {
            message.get("method").and_then(Value::as_str) == Some("window/logMessage")
        })
        .count();
    assert_eq!(
        log_messages, 2,
        "each rejected change must notify the client via window/logMessage"
    );
    let diagnostic_notifications: Vec<&Value> = run
        .messages
        .iter()
        .filter(|message| {
            message.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics")
        })
        .collect();
    assert_eq!(
        diagnostic_notifications.len(),
        4,
        "didOpen, each rejected change, and the resync publish diagnostics"
    );
    assert_eq!(diagnostic_notifications[0]["params"]["version"], 1);
    for rejected in &diagnostic_notifications[1..3] {
        assert!(
            rejected["params"].get("version").is_none(),
            "a rejected change must not tag diagnostics with the stale document version: {rejected}"
        );
        assert!(
            rejected["params"]["diagnostics"]
                .as_array()
                .expect("diagnostics after rejection")
                .iter()
                .any(|diag| diag["message"]
                    .as_str()
                    .unwrap_or("")
                    .contains("desynchronized")),
            "the document itself must report the desynchronized state: {rejected}"
        );
    }
    assert_eq!(
        diagnostic_notifications[3]["params"]["version"], 4,
        "the resync publishes the new version"
    );
}

#[test]
fn lsp_server_treats_null_change_range_as_full_document_replace() {
    let uri = "file:///virtual-redblue-lsp-workspace/null_range.rbl";
    let source = "set old to 1\nsay old\n";
    let replacement = "set fresh to 2\nsay fresh\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri, source),
        notification(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": 2},
                "contentChanges": [{"range": null, "text": replacement}]
            }),
        ),
        request(
            2,
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
        ),
        request(3, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);
    let symbols = response(&run.messages, 2)["result"]
        .as_array()
        .expect("symbols array");
    let names: Vec<&str> = symbols
        .iter()
        .filter_map(|symbol| symbol["name"].as_str())
        .collect();
    assert_eq!(
        names,
        vec!["fresh"],
        "range: null must replace the whole document"
    );
}

#[test]
fn edge_lsp_server_code_actions_target_the_diagnostic_occurrence() {
    let typo_uri = "file:///virtual-redblue-lsp-workspace/typo_single.rbl";
    let typo_source = "set total to 1\nsay totl\n";
    let var_uri = "file:///virtual-redblue-lsp-workspace/unused_duplicate.rbl";
    let var_source = "to x()\n    give back 1\nend\nset x to 2\nsay 1\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(typo_uri, typo_source),
        open(var_uri, var_source),
        request(
            2,
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": typo_uri},
                "range": {
                    "start": {"line": 1, "character": 0},
                    "end": {"line": 1, "character": 8}
                },
                "context": {"diagnostics": []}
            }),
        ),
        request(
            3,
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": var_uri},
                "range": {
                    "start": {"line": 3, "character": 0},
                    "end": {"line": 3, "character": 10}
                },
                "context": {"diagnostics": []}
            }),
        ),
        request(4, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);

    let typo_actions = response(&run.messages, 2)["result"]
        .as_array()
        .expect("typo actions");
    let typo_action = typo_actions
        .iter()
        .find(|action| {
            action["title"]
                .as_str()
                .unwrap_or("")
                .contains("Replace 'totl' with 'total'")
        })
        .unwrap_or_else(|| panic!("missing typo action: {typo_actions:?}"));
    let typo_edit = &typo_action["edit"]["changes"][typo_uri][0];
    assert_eq!(typo_edit["range"]["start"]["line"], 1);
    assert_eq!(typo_edit["range"]["start"]["character"], 4);
    assert_eq!(typo_edit["range"]["end"]["character"], 8);
    assert_eq!(typo_edit["newText"], "total");

    let var_actions = response(&run.messages, 3)["result"]
        .as_array()
        .expect("variable actions");
    let var_action = var_actions
        .iter()
        .find(|action| {
            action["title"]
                .as_str()
                .unwrap_or("")
                .contains("Prefix unused variable 'x'")
        })
        .unwrap_or_else(|| panic!("missing unused-variable action: {var_actions:?}"));
    let var_edit = &var_action["edit"]["changes"][var_uri][0];
    assert_eq!(var_edit["range"]["start"]["line"], 3);
    assert_eq!(var_edit["range"]["start"]["character"], 4);
    assert_eq!(var_edit["newText"], "_");
}

#[test]
fn edge_lsp_server_rejects_malformed_and_oversized_headers() {
    let (code, stderr, _) = run_lsp_raw(b"");
    assert_eq!(code, Some(0), "clean EOF must still exit 0: {stderr}");

    let oversized = vec![b'A'; 16 * 1024];
    let (code, stderr, _) = run_lsp_raw(&oversized);
    assert_ne!(
        code,
        Some(0),
        "oversized unterminated header must fail: {stderr}"
    );
    assert!(stderr.contains("header"), "{stderr}");

    let (code, stderr, _) = run_lsp_raw(b"NoColonHere\r\n\r\n");
    assert_ne!(code, Some(0), "header without colon must fail: {stderr}");
    assert!(stderr.contains("malformed"), "{stderr}");

    let (code, stderr, _) = run_lsp_raw(b"X-Other: value\r\n\r\n");
    assert_ne!(code, Some(0), "missing Content-Length must fail: {stderr}");
    assert!(stderr.contains("Content-Length"), "{stderr}");

    let (code, stderr, _) = run_lsp_raw(b"X-Other: value\r\n");
    assert_ne!(code, Some(0), "truncated headers must fail: {stderr}");
    assert!(stderr.contains("end of input"), "{stderr}");

    let (code, stderr, _) = run_lsp_raw(b"Content-Length: 33554433\r\n\r\n");
    assert_ne!(
        code,
        Some(0),
        "a body over the 32 MiB cap must be rejected before allocation: {stderr}"
    );
    assert!(stderr.contains("exceeds the server limit"), "{stderr}");
}

#[test]
fn edge_lsp_server_rejects_bad_hint_and_action_ranges_and_filters_actions() {
    let uri = "file:///virtual-redblue-lsp-workspace/ranges.rbl";
    let source = "import math\nset total to 1\nsay totl\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri, source),
        request(
            2,
            "textDocument/inlayHint",
            json!({
                "textDocument": {"uri": uri},
                "range": {
                    "start": {"line": 99, "character": 0},
                    "end": {"line": 99, "character": 1}
                }
            }),
        ),
        request(
            3,
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": {
                    "start": {"line": 99, "character": 0},
                    "end": {"line": 99, "character": 1}
                },
                "context": {"diagnostics": []}
            }),
        ),
        request(
            4,
            "textDocument/inlayHint",
            json!({
                "textDocument": {"uri": uri},
                "range": {
                    "start": {"line": 1, "character": 5},
                    "end": {"line": 0, "character": 0}
                }
            }),
        ),
        request(
            5,
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": {
                    "start": {"line": 0, "character": 0},
                    "end": {"line": 0, "character": 11}
                },
                "context": {"diagnostics": []}
            }),
        ),
        request(
            6,
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": {
                    "start": {"line": 2, "character": 0},
                    "end": {"line": 2, "character": 8}
                },
                "context": {"diagnostics": []}
            }),
        ),
        request(7, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);
    for id in [2, 3, 4] {
        let error = response(&run.messages, id);
        assert_eq!(
            error["error"]["code"], -32602,
            "request {id} should reject the range: {error}"
        );
    }
    let line_zero_actions = response(&run.messages, 5)["result"]
        .as_array()
        .expect("line zero code actions");
    assert_eq!(
        line_zero_actions.len(),
        1,
        "only actions in the requested range: {line_zero_actions:?}"
    );
    assert!(line_zero_actions[0]["title"]
        .as_str()
        .unwrap_or("")
        .contains("Remove unused import 'math'"));
    let line_two_actions = response(&run.messages, 6)["result"]
        .as_array()
        .expect("line two code actions");
    assert_eq!(
        line_two_actions.len(),
        1,
        "only actions in the requested range: {line_two_actions:?}"
    );
    assert!(line_two_actions[0]["title"]
        .as_str()
        .unwrap_or("")
        .contains("Replace 'totl' with 'total'"));
}

#[test]
fn lsp_server_definition_references_and_completion_match_advertised_shapes() {
    let uri = "file:///virtual-redblue-lsp-workspace/navigation.rbl";
    let source = "to greet(name)\n    give back name\nend\nsay greet(\"x\")\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri, source),
        request(
            2,
            "textDocument/definition",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 3, "character": 5}
            }),
        ),
        request(
            3,
            "textDocument/definition",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 2, "character": 0}
            }),
        ),
        request(
            4,
            "textDocument/references",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 0, "character": 4},
                "context": {"includeDeclaration": true}
            }),
        ),
        request(
            5,
            "textDocument/references",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 99, "character": 999},
                "context": {"includeDeclaration": true}
            }),
        ),
        request(
            6,
            "textDocument/completion",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 3, "character": 4}
            }),
        ),
        request(7, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);

    let definition = &response(&run.messages, 2)["result"];
    assert_eq!(definition["uri"], uri);
    assert_eq!(definition["range"]["start"]["line"], 0);
    assert_eq!(definition["range"]["start"]["character"], 3);
    assert_eq!(definition["range"]["end"]["line"], 0);
    assert_eq!(definition["range"]["end"]["character"], 8);
    assert!(
        response(&run.messages, 3)["result"].is_null(),
        "a position without a definition resolves to null"
    );

    let references = response(&run.messages, 4)["result"]
        .as_array()
        .expect("references array");
    assert_eq!(references.len(), 2, "declaration and call: {references:?}");
    assert_eq!(references[0]["uri"], uri);
    assert_eq!(references[0]["range"]["start"]["line"], 0);
    assert_eq!(references[0]["range"]["start"]["character"], 3);
    assert_eq!(references[1]["range"]["start"]["line"], 3);
    assert_eq!(references[1]["range"]["start"]["character"], 4);
    assert_eq!(
        response(&run.messages, 5)["result"],
        json!([]),
        "an out-of-range references position yields an empty list"
    );

    let completion = &response(&run.messages, 6)["result"];
    assert_eq!(completion["isIncomplete"], false);
    let items = completion["items"]
        .as_array()
        .expect("completion items array");
    assert!(
        items
            .iter()
            .any(|item| item["label"] == "greet" && item["kind"] == 1),
        "completion must offer the visible function: {items:?}"
    );
}

#[test]
fn edge_lsp_server_rejects_second_initialize_request() {
    let run = run_lsp(&[
        initialize(1),
        request(
            2,
            "initialize",
            json!({
                "processId": null,
                "rootUri": "file:///different-root",
                "capabilities": {}
            }),
        ),
        request(3, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);
    let second = response(&run.messages, 2);
    assert_eq!(second["error"]["code"], -32600, "{second}");
    assert!(
        second["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("already initialized"),
        "{second}"
    );
    assert!(response(&run.messages, 3)["result"].is_null());
}

#[test]
fn lsp_server_renames_callers_in_closed_workspace_files() {
    let dir = unique_temp_dir("rename_closed");
    let source_a = "to greet(name)\n    give back name\nend\nsay greet(\"x\")\n";
    let source_b = "say greet(\"closed\")\nimport origin\n";
    let origin_path = dir.join("origin.rbl");
    let caller_path = dir.join("caller.rbl");
    std::fs::write(&origin_path, source_a).expect("origin file writes");
    std::fs::write(&caller_path, source_b).expect("caller file writes");
    let root_uri = format!("file://{}", dir.display());
    let uri_a = format!("file://{}", origin_path.display());
    let uri_b = format!("file://{}", caller_path.display());
    let run = run_lsp(&[
        request(
            1,
            "initialize",
            json!({
                "processId": null,
                "rootUri": root_uri,
                "capabilities": {}
            }),
        ),
        notification("initialized", json!({})),
        open(&uri_a, source_a),
        request(
            2,
            "textDocument/rename",
            json!({
                "textDocument": {"uri": uri_a},
                "position": {"line": 0, "character": 3},
                "newName": "welcome"
            }),
        ),
        request(3, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);
    let changes = &response(&run.messages, 2)["result"]["changes"];
    let origin_edits = changes[&uri_a].as_array().expect("origin edits");
    assert_eq!(
        origin_edits.len(),
        2,
        "declaration and caller: {origin_edits:?}"
    );
    let closed_edits = changes[&uri_b]
        .as_array()
        .expect("closed workspace caller file is edited");
    assert_eq!(closed_edits.len(), 1);
    assert_eq!(closed_edits[0]["newText"], "welcome");
    assert_eq!(closed_edits[0]["range"]["start"]["line"], 0);
    assert_eq!(closed_edits[0]["range"]["start"]["character"], 4);
}

#[test]
fn lsp_server_call_hierarchy_distinguishes_same_named_methods() {
    let uri = "file:///virtual-redblue-lsp-workspace/call_scope.rbl";
    let source = "to alpha_leaf()\n    give back 1\nend\nto beta_leaf()\n    give back 2\nend\nobject Alpha\n    to can run()\n        give back alpha_leaf()\n    end\n    to can invoke()\n        give back run()\n    end\nend\nobject Beta\n    to can run()\n        give back beta_leaf()\n    end\n    to can invoke()\n        give back run()\n    end\nend\n";
    let alpha_run = json!({
        "name": "run",
        "kind": 6,
        "uri": uri,
        "range": {
            "start": {"line": 7, "character": 4},
            "end": {"line": 9, "character": 7}
        },
        "selectionRange": {
            "start": {"line": 7, "character": 11},
            "end": {"line": 7, "character": 14}
        },
        "data": {"uri": uri, "name": "run", "scope": "Alpha"}
    });
    let beta_run = json!({
        "name": "run",
        "kind": 6,
        "uri": uri,
        "range": {
            "start": {"line": 15, "character": 4},
            "end": {"line": 17, "character": 7}
        },
        "selectionRange": {
            "start": {"line": 15, "character": 11},
            "end": {"line": 15, "character": 14}
        },
        "data": {"uri": uri, "name": "run", "scope": "Beta"}
    });
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri, source),
        request(
            2,
            "textDocument/prepareCallHierarchy",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 15, "character": 12}
            }),
        ),
        request(3, "callHierarchy/incomingCalls", json!({"item": alpha_run})),
        request(4, "callHierarchy/outgoingCalls", json!({"item": beta_run})),
        request(5, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);

    let prepared = &response(&run.messages, 2)["result"][0];
    assert_eq!(prepared["name"], "run");
    assert_eq!(prepared["data"]["scope"], "Beta");

    let incoming = response(&run.messages, 3)["result"]
        .as_array()
        .expect("incoming calls");
    assert_eq!(
        incoming.len(),
        1,
        "only Alpha.invoke calls Alpha.run: {incoming:?}"
    );
    assert_eq!(incoming[0]["from"]["name"], "invoke");
    assert_eq!(incoming[0]["from"]["data"]["scope"], "Alpha");

    let outgoing = response(&run.messages, 4)["result"]
        .as_array()
        .expect("outgoing calls");
    assert_eq!(
        outgoing.len(),
        1,
        "Beta.run only calls beta_leaf: {outgoing:?}"
    );
    assert_eq!(outgoing[0]["to"]["name"], "beta_leaf");
}

#[test]
fn lsp_server_emits_exact_semantic_token_deltas_with_utf16_lengths() {
    let uri = "file:///virtual-redblue-lsp-workspace/semantic_exact.rbl";
    let source = "set x to 1\nsay \"😀\"\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri, source),
        request(
            2,
            "textDocument/semanticTokens/full",
            json!({"textDocument": {"uri": uri}}),
        ),
        request(3, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);
    let data: Vec<u64> = response(&run.messages, 2)["result"]["data"]
        .as_array()
        .expect("semantic tokens data")
        .iter()
        .map(|value| value.as_u64().expect("semantic token integer"))
        .collect();
    assert_eq!(
        data,
        vec![
            0, 0, 3, 0, 0, // keyword `set`
            0, 4, 1, 1, 0, // variable `x`
            0, 2, 2, 0, 0, // keyword `to`
            0, 3, 1, 7, 0, // number `1`
            1, 0, 3, 0, 0, // keyword `say` on line 1
            0, 4, 4, 6, 0, // string `"😀"` with UTF-16 length 4
        ]
    );
}

#[test]
fn lsp_server_accepts_cancel_notification_and_keeps_serving() {
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        notification("$/cancelRequest", json!({"id": 99})),
        request(2, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);
    assert!(response(&run.messages, 2)["result"].is_null());
}

#[test]
fn lsp_server_matches_documents_across_uri_encodings() {
    let encoded = "file:///virtual-redblue-lsp-workspace/caf%C3%A9.rbl";
    let decoded = "file:///virtual-redblue-lsp-workspace/café.rbl";
    let localhost = "file://localhost/virtual-redblue-lsp-workspace/café.rbl";
    let source = "set  value to 1\nsay value\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(encoded, source),
        request(
            2,
            "textDocument/hover",
            json!({
                "textDocument": {"uri": decoded},
                "position": {"line": 1, "character": 4}
            }),
        ),
        request(
            3,
            "textDocument/definition",
            json!({
                "textDocument": {"uri": localhost},
                "position": {"line": 1, "character": 4}
            }),
        ),
        request(
            4,
            "textDocument/rename",
            json!({
                "textDocument": {"uri": decoded},
                "position": {"line": 0, "character": 5},
                "newName": "total"
            }),
        ),
        request(
            5,
            "textDocument/semanticTokens/full",
            json!({"textDocument": {"uri": localhost}}),
        ),
        request(
            6,
            "textDocument/formatting",
            json!({"textDocument": {"uri": decoded}, "options": {"tabSize": 4, "insertSpaces": true}}),
        ),
        request(
            7,
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": localhost}}),
        ),
        request(8, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);

    let hover = response(&run.messages, 2);
    assert!(
        hover.get("error").is_none(),
        "hover through alternate encoding must succeed: {hover}"
    );
    assert!(
        hover["result"]["contents"]["value"]
            .as_str()
            .unwrap_or("")
            .contains("value"),
        "hover result: {hover}"
    );

    let definition = response(&run.messages, 3);
    assert_eq!(definition["result"]["uri"], encoded);
    assert_eq!(definition["result"]["range"]["start"]["line"], 0);
    assert_eq!(definition["result"]["range"]["start"]["character"], 5);

    let rename = response(&run.messages, 4);
    let edits = rename["result"]["changes"][encoded]
        .as_array()
        .expect("rename edits under the opened URI");
    assert_eq!(edits.len(), 2, "declaration and use renamed: {edits:?}");
    assert!(edits.iter().all(|edit| edit["newText"] == "total"));

    let semantic = response(&run.messages, 5);
    assert!(
        !semantic["result"]["data"]
            .as_array()
            .expect("semantic token data")
            .is_empty(),
        "semantic tokens through an alternate encoding must resolve the document"
    );
    assert!(
        !response(&run.messages, 6)["result"]
            .as_array()
            .expect("formatting edits")
            .is_empty(),
        "formatting through an alternate encoding must resolve the document"
    );
    let symbols = response(&run.messages, 7)["result"]
        .as_array()
        .expect("document symbols");
    assert!(
        symbols.iter().any(|symbol| symbol["name"] == "value"),
        "documentSymbol through an alternate encoding: {symbols:?}"
    );
}

#[test]
fn edge_lsp_server_rejects_out_of_line_character_and_requires_full_resync() {
    let uri = "file:///virtual-redblue-lsp-workspace/resync.rbl";
    let source = "set old_name to 1\nsay 2\n";
    let fresh = "set fresh to 2\nsay fresh\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri, source),
        notification(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": 2},
                "contentChanges": [{
                    "range": {
                        "start": {"line": 0, "character": 9999},
                        "end": {"line": 0, "character": 9999}
                    },
                    "text": "corrupted"
                }]
            }),
        ),
        notification(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": 3},
                "contentChanges": [{
                    "range": {
                        "start": {"line": 1, "character": 0},
                        "end": {"line": 1, "character": 4}
                    },
                    "text": "say"
                }]
            }),
        ),
        notification(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": 4},
                "contentChanges": [{"range": null, "text": fresh}]
            }),
        ),
        request(
            2,
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
        ),
        request(3, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);

    let logs: Vec<String> = run
        .messages
        .iter()
        .filter(|message| {
            message.get("method").and_then(Value::as_str) == Some("window/logMessage")
        })
        .filter_map(|message| message["params"]["message"].as_str().map(str::to_string))
        .collect();
    assert!(
        logs.iter().any(|message| message.contains("0:9999")),
        "character offset beyond line end must be logged: {logs:?}"
    );
    assert!(
        logs.iter()
            .any(|message| message.contains("desynchronized") && message.contains("full-text")),
        "an incremental change after rejection must require a full-text resync: {logs:?}"
    );

    let diagnostics: Vec<&Value> = run
        .messages
        .iter()
        .filter(|message| {
            message.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics")
                && message["params"]["uri"] == uri
        })
        .collect();
    assert_eq!(
        diagnostics.len(),
        4,
        "open, two rejected changes, and the resync each publish diagnostics"
    );
    assert_eq!(diagnostics[0]["params"]["version"], 1);
    assert!(
        diagnostics[1]["params"].get("version").is_none(),
        "rejected change must publish diagnostics without a stale version: {}",
        diagnostics[1]
    );
    assert!(
        diagnostics[2]["params"].get("version").is_none(),
        "desynchronized rejection must publish diagnostics without a stale version: {}",
        diagnostics[2]
    );
    assert_eq!(
        diagnostics[3]["params"]["version"], 4,
        "the full-text resync publishes the new document version"
    );
    let rejected_diagnostics = diagnostics[1]["params"]["diagnostics"]
        .as_array()
        .expect("diagnostics after rejection");
    assert!(
        rejected_diagnostics.iter().any(|diag| diag["message"]
            .as_str()
            .unwrap_or("")
            .contains("desynchronized")),
        "the rejected document must publish the desync diagnostic: {:?}",
        diagnostics[1]
    );
    assert!(
        !rejected_diagnostics.iter().any(|diag| diag["message"]
            .as_str()
            .unwrap_or("")
            .contains("Unused variable: 'old_name'")),
        "a desynchronized document must not republish diagnostics from stale text: {:?}",
        diagnostics[1]
    );
    assert_eq!(
        diagnostics[3]["params"]["diagnostics"],
        json!([]),
        "the full-text resync must publish diagnostics for the fresh document"
    );

    let symbols = response(&run.messages, 2)["result"]
        .as_array()
        .expect("symbols array");
    let names: Vec<&str> = symbols
        .iter()
        .filter_map(|symbol| symbol["name"].as_str())
        .collect();
    assert_eq!(
        names,
        vec!["fresh"],
        "the full-text resync must restore the expected document content"
    );
}

#[test]
fn edge_lsp_server_honours_code_action_only_filter_and_formatting_indentation() {
    let uri = "file:///virtual-redblue-lsp-workspace/options.rbl";
    let source = "to work()\n    set unused to 1\n    say 1\nend\n";
    let run = run_lsp(&[
        initialize(1),
        notification("initialized", json!({})),
        open(uri, source),
        request(
            2,
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": {
                    "start": {"line": 1, "character": 0},
                    "end": {"line": 1, "character": 19}
                },
                "context": {"diagnostics": [], "only": ["refactor"]}
            }),
        ),
        request(
            3,
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": {
                    "start": {"line": 1, "character": 0},
                    "end": {"line": 1, "character": 19}
                },
                "context": {"diagnostics": [], "only": ["quickfix"]}
            }),
        ),
        request(
            4,
            "textDocument/formatting",
            json!({
                "textDocument": {"uri": uri},
                "options": {"tabSize": 2, "insertSpaces": true}
            }),
        ),
        request(
            5,
            "textDocument/formatting",
            json!({
                "textDocument": {"uri": uri},
                "options": {"tabSize": 4, "insertSpaces": false}
            }),
        ),
        request(6, "shutdown", json!({})),
        notification("exit", json!({})),
    ]);
    assert_eq!(run.code, Some(0), "stderr:\n{}", run.stderr);

    let filtered = response(&run.messages, 2)["result"]
        .as_array()
        .expect("filtered actions");
    assert!(
        filtered.is_empty(),
        "only refactor must exclude quickfix actions: {filtered:?}"
    );
    let quickfixes = response(&run.messages, 3)["result"]
        .as_array()
        .expect("quickfix actions");
    assert!(
        quickfixes.iter().any(|action| action["kind"] == "quickfix"),
        "only quickfix must keep quickfix actions: {quickfixes:?}"
    );

    let two_spaces = response(&run.messages, 4)["result"][0]["newText"]
        .as_str()
        .unwrap_or("");
    assert!(
        two_spaces.contains("\n  set unused to 1\n"),
        "tabSize 2 with insertSpaces uses two spaces: {two_spaces:?}"
    );
    let tabs = response(&run.messages, 5)["result"][0]["newText"]
        .as_str()
        .unwrap_or("");
    assert!(
        tabs.contains("\n\tset unused to 1\n"),
        "insertSpaces false uses tab indentation: {tabs:?}"
    );
}
