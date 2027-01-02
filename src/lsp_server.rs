//! The `rb lsp` JSON-RPC 2.0 language server over stdin/stdout.
//!
//! The editor-facing helpers live in [`crate::lsp`] and work on one source file
//! at a time using 1-based character positions. This module owns the transport
//! and the workspace state an editor needs: Content-Length framing, UTF-16
//! position translation, document synchronisation, and the LSP requests that
//! combine those helpers across opened documents.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::formatter;
use crate::lexer::{Lexer, Token, TokenKind, KEYWORDS};
use crate::lsp::{self, DefinitionKind, Diagnostic, Severity};
use crate::stdlib::{BUILTIN_NAMES, MODULES};

const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 8 * 1024;
const MAX_WORKSPACE_FILES: usize = 2000;
const MAX_WORKSPACE_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_WORKSPACE_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_WORKSPACE_SYMBOLS: usize = 500;
const MAX_SEMANTIC_DOCUMENT_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug)]
struct WorkspaceLimits {
    max_files: usize,
    max_file_bytes: u64,
    max_total_bytes: usize,
    max_symbols: usize,
}

impl WorkspaceLimits {
    const DEFAULT: Self = Self {
        max_files: MAX_WORKSPACE_FILES,
        max_file_bytes: MAX_WORKSPACE_FILE_BYTES,
        max_total_bytes: MAX_WORKSPACE_TOTAL_BYTES,
        max_symbols: MAX_WORKSPACE_SYMBOLS,
    };
}

/// The `tokenTypes` legend advertised by `initialize` and used by
/// `textDocument/semanticTokens/full`.
pub const SEMANTIC_TOKEN_TYPES: &[&str] = &[
    "keyword",
    "variable",
    "parameter",
    "function",
    "method",
    "property",
    "string",
    "number",
    "boolean",
    "comment",
    "operator",
    "module",
];

/// Reads one framed JSON message and parses it.
pub fn decode_message(body: &[u8]) -> Result<Value, String> {
    serde_json::from_slice(body).map_err(|error| format!("invalid JSON: {error}"))
}

/// Encodes one JSON message with a Content-Length header in UTF-8 bytes.
pub fn encode_message(message: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(message).expect("JSON values always serialize");
    let mut framed = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    framed.extend_from_slice(&body);
    framed
}

/// Runs the language server on the process's stdin and stdout.
pub fn run_stdio() -> Result<(), String> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    run(reader, &mut writer)
}

/// Runs the language server over arbitrary streams.
pub fn run<R: BufRead, W: Write>(mut reader: R, writer: &mut W) -> Result<(), String> {
    let mut server = Server::new();
    while let Some(body) = read_frame(&mut reader)? {
        let value = match decode_message(&body) {
            Ok(value) => value,
            Err(error) => {
                let response = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {"code": -32700, "message": error},
                });
                write_message(writer, &response)?;
                continue;
            }
        };
        let outcome = server.handle(value);
        for notification in outcome.notifications {
            write_message(writer, &notification)?;
        }
        if let Some(response) = outcome.response {
            write_message(writer, &response)?;
        }
        if outcome.exit {
            if !server.shutdown_received {
                return Err("client sent exit without a prior shutdown request".to_string());
            }
            break;
        }
    }
    Ok(())
}

fn read_frame<R: BufRead>(reader: &mut R) -> Result<Option<Vec<u8>>, String> {
    let mut content_length: Option<usize> = None;
    let mut header_budget = MAX_HEADER_BYTES;
    let mut saw_header_line = false;
    loop {
        let Some(line) = read_header_line(reader, &mut header_budget)? else {
            if !saw_header_line && content_length.is_none() {
                return Ok(None);
            }
            return Err("unexpected end of input while reading message headers".to_string());
        };
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if content_length.is_some() {
                break;
            }
            return Err("missing Content-Length header".to_string());
        }
        let Some((name, value)) = trimmed.split_once(':') else {
            return Err(format!("malformed message header: {trimmed}"));
        };
        saw_header_line = true;
        if name.trim().eq_ignore_ascii_case("Content-Length") {
            let length = value
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("invalid Content-Length: {}", value.trim()))?;
            if length > MAX_MESSAGE_BYTES {
                return Err(format!("Content-Length {length} exceeds the server limit"));
            }
            content_length = Some(length);
        }
    }
    let length = content_length.ok_or_else(|| "missing Content-Length header".to_string())?;
    let mut body = vec![0u8; length];
    reader
        .read_exact(&mut body)
        .map_err(|error| format!("failed to read message body: {error}"))?;
    Ok(Some(body))
}

fn read_header_line<R: BufRead>(
    reader: &mut R,
    budget: &mut usize,
) -> Result<Option<String>, String> {
    let mut bytes = Vec::new();
    loop {
        let (chunk_len, has_newline) = {
            let available = reader
                .fill_buf()
                .map_err(|error| format!("failed to read header: {error}"))?;
            if available.is_empty() {
                if bytes.is_empty() {
                    return Ok(None);
                }
                return String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|_| "message header is not valid UTF-8".to_string());
            }
            let (len, newline) = match available.iter().position(|byte| *byte == b'\n') {
                Some(index) => (index + 1, true),
                None => (available.len(), false),
            };
            if bytes.len() + len > *budget {
                return Err(format!(
                    "message header exceeds {MAX_HEADER_BYTES} byte limit"
                ));
            }
            bytes.extend_from_slice(&available[..len]);
            (len, newline)
        };
        reader.consume(chunk_len);
        *budget -= chunk_len;
        if has_newline {
            break;
        }
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| "message header is not valid UTF-8".to_string())
}

fn write_message<W: Write>(writer: &mut W, message: &Value) -> Result<(), String> {
    let framed = encode_message(message);
    writer
        .write_all(&framed)
        .and_then(|()| writer.flush())
        .map_err(|error| format!("failed to write message: {error}"))
}

struct HandleOutcome {
    response: Option<Value>,
    notifications: Vec<Value>,
    exit: bool,
}

#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Clone)]
struct Document {
    uri: String,
    text: String,
    version: i64,
    path: Option<PathBuf>,
    desynced: bool,
}

fn push_log_message(notifications: &mut Vec<Value>, kind: i64, message: String) {
    notifications.push(json!({
        "jsonrpc": "2.0",
        "method": "window/logMessage",
        "params": {"type": kind, "message": message}
    }));
}

#[derive(Clone, Debug)]
struct FunctionDecl {
    name: String,
    name_tok: usize,
    params: Vec<String>,
    start_byte: usize,
    end_byte: usize,
    name_start: usize,
    name_end: usize,
    is_method: bool,
    scope: Option<String>,
}

struct Server {
    docs: HashMap<String, Document>,
    root: PathBuf,
    initialized: bool,
    shutdown_received: bool,
    limits: WorkspaceLimits,
}

impl Server {
    fn new() -> Self {
        Self {
            docs: HashMap::new(),
            root: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            initialized: false,
            shutdown_received: false,
            limits: WorkspaceLimits::DEFAULT,
        }
    }

    fn handle(&mut self, message: Value) -> HandleOutcome {
        let id = message.get("id").cloned();
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_string);
        let params = message.get("params").cloned().unwrap_or(Value::Null);

        let Some(method) = method else {
            return self.error_outcome(id, RpcError::new(-32600, "JSON-RPC message has no method"));
        };

        if method == "exit" {
            return HandleOutcome {
                response: None,
                notifications: Vec::new(),
                exit: true,
            };
        }

        if !self.initialized && method != "initialize" {
            if id.is_some() {
                return self.error_outcome(
                    id,
                    RpcError::new(-32002, "language server has not been initialized"),
                );
            }
            return HandleOutcome {
                response: None,
                notifications: Vec::new(),
                exit: false,
            };
        }

        if self.shutdown_received && method != "shutdown" && method != "exit" {
            if id.is_some() {
                return self.error_outcome(
                    id,
                    RpcError::new(-32600, "language server is shutting down"),
                );
            }
            return HandleOutcome {
                response: None,
                notifications: Vec::new(),
                exit: false,
            };
        }

        let mut notifications = Vec::new();
        let result: Result<Option<Value>, RpcError> = match method.as_str() {
            "initialize" => self.on_initialize(params),
            "initialized" => Ok(None),
            "shutdown" => {
                self.shutdown_received = true;
                Ok(Some(Value::Null))
            }
            "textDocument/didOpen" => {
                self.on_did_open(params, &mut notifications);
                Ok(None)
            }
            "textDocument/didChange" => {
                self.on_did_change(params, &mut notifications);
                Ok(None)
            }
            "textDocument/didClose" => {
                self.on_did_close(params, &mut notifications);
                Ok(None)
            }
            "textDocument/didSave" => {
                self.on_did_save(params, &mut notifications);
                Ok(None)
            }
            "textDocument/hover" => self.on_hover(params),
            "textDocument/signatureHelp" => self.on_signature_help(params),
            "textDocument/documentSymbol" => self.on_document_symbol(params),
            "workspace/symbol" => self.on_workspace_symbol(params),
            "textDocument/definition" => self.on_definition(params),
            "textDocument/references" => self.on_references(params),
            "textDocument/completion" => self.on_completion(params),
            "textDocument/prepareRename" => self.on_prepare_rename(params),
            "textDocument/rename" => self.on_rename(params),
            "textDocument/inlayHint" => self.on_inlay_hint(params),
            "textDocument/semanticTokens/full" => self.on_semantic_tokens(params),
            "textDocument/codeAction" => self.on_code_action(params),
            "textDocument/formatting" => self.on_formatting(params),
            "textDocument/prepareCallHierarchy" => self.on_prepare_call_hierarchy(params),
            "callHierarchy/incomingCalls" => self.on_incoming_calls(params),
            "callHierarchy/outgoingCalls" => self.on_outgoing_calls(params),
            "$/cancelRequest" | "workspace/didChangeConfiguration" => Ok(None),
            _ => Err(RpcError::new(-32601, format!("method not found: {method}"))),
        };

        let response = match (id, result) {
            (None, Ok(_)) => None,
            (None, Err(_)) => None,
            (Some(id), Ok(result)) => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result.unwrap_or(Value::Null),
            })),
            (Some(id), Err(error)) => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": error.code, "message": error.message},
            })),
        };
        HandleOutcome {
            response,
            notifications,
            exit: false,
        }
    }

    fn error_outcome(&self, id: Option<Value>, error: RpcError) -> HandleOutcome {
        let response = id.map(|id| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": error.code, "message": error.message},
            })
        });
        HandleOutcome {
            response,
            notifications: Vec::new(),
            exit: false,
        }
    }

    fn on_initialize(&mut self, params: Value) -> Result<Option<Value>, RpcError> {
        if self.initialized {
            return Err(RpcError::new(-32600, "server already initialized"));
        }
        if let Some(root) = root_from_initialize(&params) {
            self.root = root;
        }
        self.initialized = true;
        let capabilities = json!({
            "textDocumentSync": {
                "openClose": true,
                "change": 2,
                "save": {"includeText": false}
            },
            "hoverProvider": true,
            "signatureHelpProvider": {"triggerCharacters": ["(", ","]},
            "definitionProvider": true,
            "referencesProvider": true,
            "documentSymbolProvider": true,
            "workspaceSymbolProvider": true,
            "renameProvider": {"prepareProvider": true},
            "inlayHintProvider": true,
            "semanticTokensProvider": {
                "legend": {
                    "tokenTypes": SEMANTIC_TOKEN_TYPES,
                    "tokenModifiers": []
                },
                "full": true
            },
            "codeActionProvider": true,
            "documentFormattingProvider": true,
            "callHierarchyProvider": true,
            "completionProvider": {"triggerCharacters": ["."]}
        });
        Ok(Some(json!({
            "capabilities": capabilities,
            "serverInfo": {
                "name": "redblue-lsp",
                "version": env!("CARGO_PKG_VERSION")
            }
        })))
    }

    fn on_did_open(&mut self, params: Value, notifications: &mut Vec<Value>) {
        let Some(text_document) = params.get("textDocument") else {
            return;
        };
        let Some(uri) = text_document.get("uri").and_then(Value::as_str) else {
            return;
        };
        let Some(text) = text_document.get("text").and_then(Value::as_str) else {
            let message = format!("rejected didOpen for {uri}: textDocument.text must be a string");
            eprintln!("{message}");
            push_log_message(notifications, 1, message);
            return;
        };
        let Some(version) = text_document.get("version").and_then(Value::as_i64) else {
            let message =
                format!("rejected didOpen for {uri}: textDocument.version must be a number");
            eprintln!("{message}");
            push_log_message(notifications, 1, message);
            return;
        };
        let path = uri_to_path(uri);
        self.docs.insert(
            document_key(uri),
            Document {
                uri: uri.to_string(),
                text: text.to_string(),
                version,
                path,
                desynced: false,
            },
        );
        notifications.push(self.publish_diagnostics(uri));
    }

    fn on_did_change(&mut self, params: Value, notifications: &mut Vec<Value>) {
        let Some(uri) = params
            .get("textDocument")
            .and_then(|doc| doc.get("uri"))
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return;
        };
        let version = params
            .get("textDocument")
            .and_then(|doc| doc.get("version"))
            .and_then(Value::as_i64);
        let key = document_key(&uri);
        let Some(document) = self.docs.get(&key) else {
            return;
        };
        let desynced = document.desynced;
        let mut updated = document.text.clone();
        let changes = params.get("contentChanges").and_then(Value::as_array);
        if desynced {
            let is_full_replacement = changes
                .and_then(|changes| changes.first())
                .is_some_and(|change| matches!(change.get("range"), None | Some(Value::Null)));
            if !is_full_replacement {
                let message = format!(
                    "rejected didChange for {uri}: document is desynchronized; a full-text change is required"
                );
                eprintln!("{message}");
                push_log_message(notifications, 2, message);
                notifications.push(self.publish_diagnostics(&uri));
                return;
            }
        }
        let mut rejection: Option<String> = None;
        if let Some(changes) = changes {
            for change in changes {
                let Some(new_text) = change.get("text").and_then(Value::as_str) else {
                    rejection = Some("content change has no text".to_string());
                    break;
                };
                match change.get("range") {
                    None | Some(Value::Null) => updated = new_text.to_string(),
                    Some(range) => match range_to_byte_range(&updated, range) {
                        Ok((start, end)) => updated.replace_range(start..end, new_text),
                        Err(message) => {
                            rejection = Some(message);
                            break;
                        }
                    },
                }
            }
        }
        if let Some(message) = rejection {
            if let Some(document) = self.docs.get_mut(&key) {
                document.desynced = true;
            }
            eprintln!("rejecting didChange for {uri}: {message}");
            push_log_message(
                notifications,
                2,
                format!("rejected didChange for {uri}: {message}"),
            );
            notifications.push(self.publish_diagnostics(&uri));
            return;
        }
        if let Some(document) = self.docs.get_mut(&key) {
            document.text = updated;
            if let Some(version) = version {
                document.version = version;
            }
            document.desynced = false;
        }
        notifications.push(self.publish_diagnostics(&uri));
    }

    fn on_did_close(&mut self, params: Value, notifications: &mut Vec<Value>) {
        let Some(uri) = params
            .get("textDocument")
            .and_then(|doc| doc.get("uri"))
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return;
        };
        let key = document_key(&uri);
        let closed_uri = self
            .docs
            .remove(&key)
            .map(|document| document.uri)
            .unwrap_or(uri);
        notifications.push(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {"uri": closed_uri, "diagnostics": []}
        }));
    }

    fn on_did_save(&mut self, params: Value, notifications: &mut Vec<Value>) {
        let Some(uri) = params
            .get("textDocument")
            .and_then(|doc| doc.get("uri"))
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return;
        };
        notifications.push(self.publish_diagnostics(&uri));
    }

    fn publish_diagnostics(&self, uri: &str) -> Value {
        let document = self.document_by_uri(uri);
        let published_uri = document.map(|doc| doc.uri.as_str()).unwrap_or(uri);
        let diagnostics = match document {
            Some(document) => document_diagnostics(document),
            None => Vec::new(),
        };
        let mut params = json!({
            "uri": published_uri,
            "diagnostics": diagnostics,
        });
        if let Some(version) = document.map(|doc| doc.version) {
            params["version"] = json!(version);
        }
        json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": params
        })
    }

    fn document_by_uri(&self, uri: &str) -> Option<&Document> {
        self.docs.get(&document_key(uri))
    }

    /// Visits every workspace source once, with a hard total-bytes budget so a
    /// scan never pins the whole workspace in memory. Returns early when the
    /// visitor returns `false` or the byte budget is exhausted.
    fn scan_workspace_sources(&self, mut visit: impl FnMut(&str, &str) -> bool) {
        let mut open_docs: Vec<&Document> = self.docs.values().collect();
        open_docs.sort_by(|left, right| left.uri.cmp(&right.uri));
        let open_paths: HashSet<PathBuf> = open_docs
            .iter()
            .filter_map(|document| document.path.as_deref().map(path_key))
            .collect();
        let mut budget = self.limits.max_total_bytes;
        for document in open_docs {
            if document.text.len() > budget {
                return;
            }
            budget -= document.text.len();
            if !visit(&document.uri, &document.text) {
                return;
            }
        }
        for path in collect_workspace_files(&self.root, self.limits) {
            if budget == 0 {
                return;
            }
            if open_paths.contains(&path_key(&path)) {
                continue;
            }
            let Some(text) = self.read_workspace_file(&path) else {
                continue;
            };
            if text.len() > budget {
                return;
            }
            budget -= text.len();
            let uri = path_to_uri(&path);
            if !visit(&uri, &text) {
                return;
            }
        }
    }

    fn read_workspace_file(&self, path: &Path) -> Option<String> {
        if !path_within_root(&self.root, path) {
            return None;
        }
        read_regular_file_bounded(path, self.limits.max_file_bytes)
    }

    fn on_hover(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let (document, line0, char16) = self.doc_and_position(&params)?;
        let Some(byte) = utf16_col_to_byte(&document.text, line0, char16) else {
            return Ok(None);
        };
        let Some(token) = token_at_byte(&document.text, byte) else {
            return Ok(None);
        };
        let (start, end) = token_byte_range(&document.text, &token);
        let word = document.text[start..end].to_string();
        let (line1, col1) = source_position_of_byte(&document.text, byte);

        let mut contents: Option<String> = None;
        if let Ok(Some(definition)) = lsp::goto_definition(&document.text, line1, col1) {
            contents = Some(match definition.kind {
                DefinitionKind::Builtin => format!("**builtin** `{word}`\n\nRedblue built-in."),
                _ => definition_markdown(&document.text, &definition),
            });
        }
        if contents.is_none()
            && KEYWORDS
                .iter()
                .any(|(keyword, _)| *keyword == word.as_str())
        {
            contents = Some(format!("**keyword** `{word}`\n\nRedblue keyword."));
        }
        if contents.is_none() && is_builtin_name(&word) {
            contents = Some(format!("**builtin** `{word}`\n\nRedblue built-in."));
        }
        let Some(value) = contents else {
            return Ok(None);
        };
        Ok(Some(json!({
            "contents": {"kind": "markdown", "value": value},
            "range": range_json_bytes(&document.text, start, end)
        })))
    }

    fn on_definition(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let (document, line0, char16) = self.doc_and_position(&params)?;
        let Some((line1, col1)) = lsp_source_position(&document.text, line0, char16) else {
            return Ok(Some(Value::Null));
        };
        match lsp::goto_definition(&document.text, line1, col1) {
            Ok(Some(definition)) if definition.kind != DefinitionKind::Builtin => {
                let start = char_col_to_byte(&document.text, definition.line, definition.column);
                let end = char_col_to_byte_after(
                    &document.text,
                    definition.end_line,
                    definition.end_column,
                );
                Ok(Some(json!({
                    "uri": document.uri,
                    "range": range_json_bytes(&document.text, start, end)
                })))
            }
            Ok(_) => Ok(Some(Value::Null)),
            Err(error) => Err(RpcError::new(-32602, error)),
        }
    }

    fn on_references(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let (document, line0, char16) = self.doc_and_position(&params)?;
        let Some((line1, col1)) = lsp_source_position(&document.text, line0, char16) else {
            return Ok(Some(json!([])));
        };
        match lsp::find_references(&document.text, line1, col1) {
            Ok(locations) => {
                let mut entries = Vec::new();
                for location in locations {
                    let start = char_col_to_byte(&document.text, location.line, location.column);
                    let end = char_col_to_byte_after(
                        &document.text,
                        location.end_line,
                        location.end_column,
                    );
                    entries.push(json!({
                        "uri": document.uri,
                        "range": range_json_bytes(&document.text, start, end)
                    }));
                }
                Ok(Some(Value::Array(entries)))
            }
            Err(error) => Err(RpcError::new(-32602, error)),
        }
    }

    fn on_completion(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let (document, line0, char16) = self.doc_and_position(&params)?;
        let Some((line1, col1)) = lsp_source_position(&document.text, line0, char16) else {
            return Ok(Some(json!([])));
        };
        match lsp::completions(&document.text, line1, col1) {
            Ok(items) => {
                let items: Vec<Value> = items
                    .into_iter()
                    .map(|label| json!({"label": label, "kind": 1}))
                    .collect();
                Ok(Some(json!({
                    "isIncomplete": false,
                    "items": items
                })))
            }
            Err(error) => Err(RpcError::new(-32602, error)),
        }
    }

    fn on_signature_help(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let (document, line0, char16) = self.doc_and_position(&params)?;
        let Some(byte) = utf16_col_to_byte(&document.text, line0, char16) else {
            return Ok(Some(Value::Null));
        };
        let source = &document.text;
        let Ok(tokens) = Lexer::tokenize(source) else {
            return Ok(Some(Value::Null));
        };
        let open = innermost_open_paren_at(source, &tokens, byte);
        let Some(open) = open else {
            return Ok(Some(Value::Null));
        };
        let callee = call_name_before(&tokens, open);
        let Some(callee) = callee else {
            return Ok(Some(Value::Null));
        };
        let decls = function_declarations(source, &tokens);
        let Some(decl) = decls.iter().find(|decl| decl.name == callee) else {
            return Ok(Some(Value::Null));
        };
        let active = count_active_argument(source, &tokens, open, byte);
        let parameters: Vec<Value> = decl
            .params
            .iter()
            .map(|name| json!({"label": name}))
            .collect();
        let label = format!("{}({})", decl.name, decl.params.join(", "));
        let active_parameter = if decl.params.is_empty() {
            0
        } else {
            active.min(decl.params.len() - 1)
        };
        Ok(Some(json!({
            "signatures": [{
                "label": label,
                "parameters": parameters,
                "activeParameter": active_parameter
            }],
            "activeSignature": 0,
            "activeParameter": active_parameter
        })))
    }

    fn on_document_symbol(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let document = self.document_for_params(&params)?;
        Ok(Some(Value::Array(document_symbols(&document.text))))
    }

    fn on_workspace_symbol(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let query = params
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        let mut results = Vec::new();
        self.scan_workspace_sources(|uri, text| {
            let Ok(tokens) = Lexer::tokenize(text) else {
                return true;
            };
            for symbol in text_symbols(text, &tokens) {
                if results.len() >= self.limits.max_symbols {
                    return false;
                }
                if !query.is_empty() && !symbol.name.to_lowercase().contains(&query) {
                    continue;
                }
                results.push(json!({
                    "name": symbol.name,
                    "kind": symbol.kind,
                    "location": {
                        "uri": uri,
                        "range": range_json_bytes(text, symbol.name_start, symbol.name_end)
                    }
                }));
            }
            results.len() < self.limits.max_symbols
        });
        Ok(Some(Value::Array(results)))
    }

    fn on_prepare_rename(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let (document, line0, char16) = self.doc_and_position(&params)?;
        let Some(byte) = utf16_col_to_byte(&document.text, line0, char16) else {
            return Ok(Some(Value::Null));
        };
        let Some(token) = token_at_byte(&document.text, byte) else {
            return Ok(Some(Value::Null));
        };
        if !matches!(token.kind, TokenKind::Identifier(_)) {
            return Ok(Some(Value::Null));
        }
        let (start, end) = token_byte_range(&document.text, &token);
        let name = &document.text[start..end];
        if !is_renameable_name(name) {
            return Ok(Some(Value::Null));
        }
        let (line1, col1) = source_position_of_byte(&document.text, byte);
        match lsp::goto_definition(&document.text, line1, col1) {
            Ok(Some(definition)) if definition.kind != DefinitionKind::Builtin => {}
            _ => return Ok(Some(Value::Null)),
        }
        Ok(Some(range_json_bytes(&document.text, start, end)))
    }

    fn on_rename(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let (document, line0, char16) = self.doc_and_position(&params)?;
        let new_name = params
            .get("newName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !is_identifier(&new_name) || is_reserved_name(&new_name) {
            return Err(RpcError::new(
                -32602,
                format!("cannot rename to reserved or invalid name '{new_name}'"),
            ));
        }
        let Some(byte) = utf16_col_to_byte(&document.text, line0, char16) else {
            return Err(RpcError::new(-32602, "rename position is out of range"));
        };
        let Some(token) = token_at_byte(&document.text, byte) else {
            return Err(RpcError::new(-32602, "no symbol at rename position"));
        };
        if !matches!(token.kind, TokenKind::Identifier(_)) {
            return Err(RpcError::new(-32602, "cannot rename a keyword or literal"));
        }
        let (start, end) = token_byte_range(&document.text, &token);
        let old_name = document.text[start..end].to_string();
        if !is_renameable_name(&old_name) {
            return Err(RpcError::new(
                -32602,
                format!("cannot rename keyword or builtin '{old_name}'"),
            ));
        }
        let (line1, col1) = source_position_of_byte(&document.text, byte);
        let definition = lsp::goto_definition(&document.text, line1, col1)
            .map_err(|message| RpcError::new(-32602, message))?;
        let Some(definition) = definition else {
            return Err(RpcError::new(-32602, "no renameable symbol at position"));
        };
        if definition.kind == DefinitionKind::Builtin {
            return Err(RpcError::new(
                -32602,
                format!("cannot rename builtin '{old_name}'"),
            ));
        }
        let cross_file = matches!(
            definition.kind,
            DefinitionKind::Function
                | DefinitionKind::Constant
                | DefinitionKind::Object
                | DefinitionKind::Module
        );

        let mut changes: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let resolved_name = if is_identifier(&definition.name) {
            definition.name.as_str()
        } else {
            old_name.as_str()
        };

        let origin_locations = lsp::find_references(&document.text, line1, col1)
            .map_err(|message| RpcError::new(-32602, message))?;
        let mut origin_edits = Vec::new();
        if origin_locations.is_empty() {
            if is_identifier(&definition.name) {
                for (s, e) in cross_file_rename_ranges(&document.text, &definition.name) {
                    origin_edits.push(text_edit(&document.text, s, e, &new_name));
                }
            }
        } else {
            for location in origin_locations {
                let s = char_col_to_byte(&document.text, location.line, location.column);
                let e =
                    char_col_to_byte_after(&document.text, location.end_line, location.end_column);
                origin_edits.push(text_edit(&document.text, s, e, &new_name));
            }
        }
        dedupe_edits(&mut origin_edits);
        if !origin_edits.is_empty() {
            changes.insert(document.uri.clone(), origin_edits);
        }

        if cross_file {
            let origin_uri = document.uri.clone();
            let origin_path = document.path.as_deref().map(path_key);
            let mut additions: Vec<(String, Vec<Value>)> = Vec::new();
            self.scan_workspace_sources(|uri, text| {
                if uri == origin_uri.as_str() {
                    return true;
                }
                if let Some(key) = origin_path.as_ref() {
                    if uri_to_path(uri).as_deref().map(path_key).as_ref() == Some(key) {
                        return true;
                    }
                }
                let mut edits = Vec::new();
                for (s, e) in cross_file_rename_ranges(text, resolved_name) {
                    edits.push(text_edit(text, s, e, &new_name));
                }
                if !edits.is_empty() {
                    additions.push((uri.to_string(), edits));
                }
                true
            });
            for (uri, edits) in additions {
                changes.insert(uri, edits);
            }
        }

        if changes.is_empty() {
            return Err(RpcError::new(-32602, "symbol has no references to rename"));
        }
        Ok(Some(json!({"changes": changes})))
    }

    fn on_inlay_hint(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let document = self.document_for_params(&params)?;
        let (range_start, range_end) = requested_range(&document.text, &params)?;
        let hints = inlay_hints(&document.text);
        let filtered: Vec<Value> = hints
            .into_iter()
            .filter(|(byte, _, _)| *byte >= range_start && *byte <= range_end)
            .map(|(byte, label, kind)| {
                let (line, character) = byte_to_lsp_position(&document.text, byte);
                json!({
                    "position": {"line": line, "character": character},
                    "label": label,
                    "kind": kind,
                    "paddingRight": true
                })
            })
            .collect();
        Ok(Some(Value::Array(filtered)))
    }

    fn on_semantic_tokens(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let document = self.document_for_params(&params)?;
        let tokens = semantic_tokens(&document.text);
        let data: Vec<u32> = tokens.into_iter().flatten().collect();
        Ok(Some(json!({"data": data})))
    }

    fn on_code_action(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let document = self.document_for_params(&params)?;
        let source = &document.text;
        let (requested_start, requested_end) = requested_range(source, &params)?;
        let context_diagnostics = params
            .get("context")
            .and_then(|ctx| ctx.get("diagnostics"))
            .and_then(Value::as_array)
            .cloned();
        let diagnostics: Vec<(String, Option<(usize, usize)>)> = match context_diagnostics {
            Some(list) if !list.is_empty() => list
                .iter()
                .map(|diag| {
                    let message = diag
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let span = diag.get("range").and_then(|range| {
                        let start = range.get("start")?;
                        let end = range.get("end")?;
                        let sl = start.get("line")?.as_u64()? as usize;
                        let sc = start.get("character")?.as_u64()? as usize;
                        let el = end.get("line")?.as_u64()? as usize;
                        let ec = end.get("character")?.as_u64()? as usize;
                        Some((
                            utf16_col_to_byte(source, sl, sc)?,
                            utf16_col_to_byte(source, el, ec)?,
                        ))
                    });
                    (message, span)
                })
                .collect(),
            _ => document_diagnostics(document)
                .into_iter()
                .map(|diag| {
                    let message = diag
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let span = diag
                        .get("range")
                        .and_then(|range| range_to_byte_range(source, range).ok());
                    (message, span)
                })
                .collect(),
        };
        let mut actions = Vec::new();
        for (message, span) in diagnostics {
            if let Some(name) = quoted_after(&message, "Unused variable: '") {
                if let Some((start, end)) = span {
                    if !ranges_overlap(start, end, requested_start, requested_end) {
                        continue;
                    }
                    actions.push(json!({
                        "title": format!("Prefix unused variable '{name}' with '_'"),
                        "kind": "quickfix",
                        "diagnostics": [{
                            "range": range_json_bytes(source, start, start),
                            "message": message,
                            "severity": 2,
                            "source": "redblue"
                        }],
                        "edit": {
                            "changes": {
                                document.uri.clone(): [{
                                    "range": range_json_bytes(source, start, start),
                                    "newText": "_"
                                }]
                            }
                        }
                    }));
                }
            } else if let Some(name) = quoted_after(&message, "Unused import: '") {
                if let Some(line_index) = line_of_message(source, &name, &message) {
                    if let Some((start, end)) = line_with_newline_range(source, line_index) {
                        if !ranges_overlap(start, end, requested_start, requested_end) {
                            continue;
                        }
                        actions.push(json!({
                            "title": format!("Remove unused import '{name}'"),
                            "kind": "quickfix",
                            "diagnostics": [{
                                "range": range_json_bytes(source, start, end),
                                "message": message,
                                "severity": 2,
                                "source": "redblue"
                            }],
                            "edit": {
                                "changes": {
                                    document.uri.clone(): [{
                                        "range": range_json_bytes(source, start, end),
                                        "newText": ""
                                    }]
                                }
                            }
                        }));
                    }
                }
            } else if let Some((wrong, suggested)) = typo_suggestion(&message) {
                let target = span.or_else(|| find_word_range(source, &wrong));
                if let Some((start, end)) = target {
                    if !ranges_overlap(start, end, requested_start, requested_end) {
                        continue;
                    }
                    actions.push(json!({
                        "title": format!("Replace '{wrong}' with '{suggested}'"),
                        "kind": "quickfix",
                        "diagnostics": [{
                            "range": range_json_bytes(source, start, end),
                            "message": message,
                            "severity": 1,
                            "source": "redblue"
                        }],
                        "edit": {
                            "changes": {
                                document.uri.clone(): [{
                                    "range": range_json_bytes(source, start, end),
                                    "newText": suggested
                                }]
                            }
                        }
                    }));
                }
            }
        }
        Ok(Some(Value::Array(actions)))
    }

    fn on_formatting(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let document = self.document_for_params(&params)?;
        let formatted = match formatter::format(&document.text) {
            Ok(formatted) => formatted,
            Err(_) => return Ok(Some(json!([]))),
        };
        if formatted == document.text {
            return Ok(Some(json!([])));
        }
        let end = byte_to_lsp_position(&document.text, document.text.len());
        Ok(Some(json!([{
            "range": {
                "start": {"line": 0, "character": 0},
                "end": {"line": end.0, "character": end.1}
            },
            "newText": formatted
        }])))
    }

    fn on_prepare_call_hierarchy(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let (document, line0, char16) = self.doc_and_position(&params)?;
        let Some(byte) = utf16_col_to_byte(&document.text, line0, char16) else {
            return Ok(Some(json!([])));
        };
        let Ok(tokens) = Lexer::tokenize(&document.text) else {
            return Ok(Some(json!([])));
        };
        let decls = function_declarations(&document.text, &tokens);
        let item = decls
            .iter()
            .find(|decl| byte >= decl.name_start && byte <= decl.name_end)
            .or_else(|| {
                token_at_byte(&document.text, byte).and_then(|token| {
                    let (start, end) = token_byte_range(&document.text, &token);
                    let name = &document.text[start..end];
                    decls
                        .iter()
                        .find(|decl| decl.name == name && start <= byte && byte <= end)
                })
            })
            .or_else(|| {
                decls
                    .iter()
                    .filter(|decl| byte >= decl.start_byte && byte <= decl.end_byte)
                    .min_by_key(|decl| decl.end_byte - decl.start_byte)
            });
        match item {
            Some(decl) => Ok(Some(json!([call_hierarchy_item(document, decl)]))),
            None => Ok(Some(json!([]))),
        }
    }

    fn on_incoming_calls(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let item = params.get("item").cloned().unwrap_or(Value::Null);
        let Some(name) = item.get("name").and_then(Value::as_str).map(str::to_string) else {
            return Ok(Some(json!([])));
        };
        let target_scope = self.call_item_scope(&item);
        let mut by_caller: BTreeMap<(String, String, String), (Value, Vec<Value>)> =
            BTreeMap::new();
        self.scan_workspace_sources(|uri, text| {
            let Ok(tokens) = Lexer::tokenize(text) else {
                return true;
            };
            let map = ByteMap::new(text);
            let decls = function_declarations(text, &tokens);
            let name_def_tokens: HashSet<usize> = decls
                .iter()
                .filter(|decl| decl.name == name)
                .map(|decl| decl.name_tok)
                .collect();
            for (index, token) in tokens.iter().enumerate() {
                let TokenKind::Identifier(identifier) = &token.kind else {
                    continue;
                };
                if *identifier != name || name_def_tokens.contains(&index) {
                    continue;
                }
                let start = map.token_start(text, token);
                if !call_follows(&tokens, &map, index) {
                    continue;
                }
                if !call_site_matches_scope(&tokens, index, &decls, start, target_scope.as_deref())
                {
                    continue;
                }
                let Some(caller) = enclosing_function(&decls, start) else {
                    continue;
                };
                let caller_uri = uri.to_string();
                let item_json = call_hierarchy_item_from_parts(text, &caller_uri, caller, &map);
                let range = range_json_bytes(text, start, map.token_end(text, token));
                let key = (
                    caller_uri,
                    caller.name.clone(),
                    caller.scope.clone().unwrap_or_default(),
                );
                by_caller
                    .entry(key)
                    .or_insert_with(|| (item_json, Vec::new()))
                    .1
                    .push(range);
            }
            true
        });
        let result: Vec<Value> = by_caller
            .into_values()
            .map(|(item, ranges)| json!({"from": item, "fromRanges": ranges}))
            .collect();
        Ok(Some(Value::Array(result)))
    }

    fn call_item_scope(&self, item: &Value) -> Option<String> {
        let name = item.get("name").and_then(Value::as_str)?;
        let uri = item.get("uri").and_then(Value::as_str)?;
        let text = match self.document_by_uri(uri) {
            Some(document) => Some(document.text.clone()),
            None => uri_to_path(uri).and_then(|path| self.read_workspace_file(&path)),
        };
        if let Some(text) = text {
            if let Ok(tokens) = Lexer::tokenize(&text) {
                let decls = function_declarations(&text, &tokens);
                if let Some(index) = resolve_call_hierarchy_decl(&text, &decls, item) {
                    if decls[index].name == name {
                        return decls[index].scope.clone();
                    }
                }
            }
        }
        item.get("data")
            .and_then(|data| data.get("scope"))
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    fn on_outgoing_calls(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let item = params.get("item").cloned().unwrap_or(Value::Null);
        let Some(uri) = item.get("uri").and_then(Value::as_str).map(str::to_string) else {
            return Ok(Some(json!([])));
        };
        let text = match self.document_by_uri(&uri) {
            Some(document) => document.text.clone(),
            None => match uri_to_path(&uri).and_then(|path| self.read_workspace_file(&path)) {
                Some(text) => text,
                None => return Ok(Some(json!([]))),
            },
        };
        let Ok(tokens) = Lexer::tokenize(&text) else {
            return Ok(Some(json!([])));
        };
        let map = ByteMap::new(&text);
        let decls = function_declarations(&text, &tokens);
        let Some(caller_index) = resolve_call_hierarchy_decl(&text, &decls, &item) else {
            return Ok(Some(json!([])));
        };
        let caller = &decls[caller_index];
        let mut by_callee: BTreeMap<(String, Option<String>), (Value, Vec<Value>)> =
            BTreeMap::new();
        for (index, token) in tokens.iter().enumerate() {
            let TokenKind::Identifier(identifier) = &token.kind else {
                continue;
            };
            if index == caller.name_tok {
                continue;
            }
            let start = map.token_start(&text, token);
            if start < caller.start_byte || start > caller.end_byte {
                continue;
            }
            if !call_follows(&tokens, &map, index) {
                continue;
            }
            let Some(callee_index) =
                resolve_callee_decl(&tokens, &decls, index, identifier, caller.scope.as_deref())
            else {
                continue;
            };
            let callee = &decls[callee_index];
            let callee_item = call_hierarchy_item_from_parts(&text, &uri, callee, &map);
            let range = range_json_bytes(&text, start, map.token_end(&text, token));
            by_callee
                .entry((callee.name.clone(), callee.scope.clone()))
                .or_insert_with(|| (callee_item, Vec::new()))
                .1
                .push(range);
        }
        let result = by_callee
            .into_values()
            .map(|(to, ranges)| json!({"to": to, "fromRanges": ranges}))
            .collect();
        Ok(Some(Value::Array(result)))
    }

    fn document_for_params(&self, params: &Value) -> Result<&Document, RpcError> {
        let uri = params
            .get("textDocument")
            .and_then(|doc| doc.get("uri"))
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(-32602, "missing textDocument.uri"))?;
        self.document_by_uri(uri)
            .ok_or_else(|| RpcError::new(-32602, format!("document is not open: {uri}")))
    }

    fn doc_and_position(&self, params: &Value) -> Result<(&Document, usize, usize), RpcError> {
        let uri = params
            .get("textDocument")
            .and_then(|doc| doc.get("uri"))
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(-32602, "missing textDocument.uri"))?;
        let document = self
            .document_by_uri(uri)
            .ok_or_else(|| RpcError::new(-32602, format!("document is not open: {uri}")))?;
        let position = params
            .get("position")
            .ok_or_else(|| RpcError::new(-32602, "missing position"))?;
        let line = position
            .get("line")
            .and_then(Value::as_u64)
            .ok_or_else(|| RpcError::new(-32602, "missing position.line"))?
            as usize;
        let character = position
            .get("character")
            .and_then(Value::as_u64)
            .ok_or_else(|| RpcError::new(-32602, "missing position.character"))?
            as usize;
        Ok((document, line, character))
    }
}

// ---------------------------------------------------------------------------
// Position geometry
// ---------------------------------------------------------------------------

/// Byte offsets of every line's content in a source string.
struct ByteMap {
    starts: Vec<usize>,
    ends: Vec<usize>,
}

impl ByteMap {
    fn new(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut starts = vec![0usize];
        let mut ends = Vec::new();
        let mut line_start = 0usize;
        for (index, byte) in bytes.iter().enumerate() {
            if *byte == b'\n' {
                let content_end = if index > line_start && bytes[index - 1] == b'\r' {
                    index - 1
                } else {
                    index
                };
                ends.push(content_end);
                line_start = index + 1;
                starts.push(line_start);
            }
        }
        let mut final_end = bytes.len();
        if final_end > line_start && bytes[final_end - 1] == b'\r' {
            final_end -= 1;
        }
        ends.push(final_end);
        Self { starts, ends }
    }

    fn bounds(&self, line0: usize) -> Option<(usize, usize)> {
        Some((*self.starts.get(line0)?, *self.ends.get(line0)?))
    }

    fn token_start(&self, text: &str, token: &Token) -> usize {
        self.char_col_byte(text, token.line, token.column)
    }

    fn token_end(&self, text: &str, token: &Token) -> usize {
        let start = self.char_col_byte(text, token.end_line, token.end_column);
        if start >= self.token_start(text, token) {
            start
        } else {
            self.token_start(text, token)
        }
    }

    fn char_col_byte(&self, text: &str, line1: usize, col1: usize) -> usize {
        let Some((start, end)) = self.bounds(line1.saturating_sub(1)) else {
            return text.len();
        };
        let target = col1.saturating_sub(1);
        for (count, (offset, _)) in text[start..end].char_indices().enumerate() {
            if count == target {
                return start + offset;
            }
        }
        end
    }

    fn line_of_byte(&self, byte: usize) -> usize {
        self.starts
            .partition_point(|start| *start <= byte)
            .saturating_sub(1)
    }

    fn lsp_position(&self, text: &str, byte: usize) -> (u32, u32) {
        let byte = byte.min(text.len());
        let line = self.line_of_byte(byte);
        let line_start = self.starts.get(line).copied().unwrap_or(0).min(byte);
        let character: usize = text[line_start..byte].chars().map(char::len_utf16).sum();
        (line as u32, character as u32)
    }
}

fn line_bounds(text: &str, line0: usize) -> Option<(usize, usize)> {
    ByteMap::new(text).bounds(line0)
}

fn byte_offset_of_char(text: &str, line1: usize, col1: usize) -> usize {
    ByteMap::new(text).char_col_byte(text, line1, col1)
}

fn char_col_to_byte(text: &str, line1: usize, col1: usize) -> usize {
    byte_offset_of_char(text, line1, col1)
}

fn char_col_to_byte_after(text: &str, line1: usize, end_col_inclusive: usize) -> usize {
    byte_offset_of_char(text, line1, end_col_inclusive.saturating_add(1))
}

fn utf16_col_to_byte(text: &str, line0: usize, utf16_col: usize) -> Option<usize> {
    let map = ByteMap::new(text);
    let (start, end) = map.bounds(line0)?;
    let mut units = 0usize;
    for (offset, ch) in text[start..end].char_indices() {
        if units == utf16_col {
            return Some(start + offset);
        }
        units += ch.len_utf16();
        if units > utf16_col {
            return Some(start + offset);
        }
    }
    if units == utf16_col {
        Some(end)
    } else {
        None
    }
}

fn range_to_byte_range(text: &str, range: &Value) -> Result<(usize, usize), String> {
    let start = range
        .get("start")
        .ok_or_else(|| "range is missing start".to_string())?;
    let end = range
        .get("end")
        .ok_or_else(|| "range is missing end".to_string())?;
    let start_line = start
        .get("line")
        .and_then(Value::as_u64)
        .ok_or_else(|| "range start is missing line".to_string())? as usize;
    let start_char = start
        .get("character")
        .and_then(Value::as_u64)
        .ok_or_else(|| "range start is missing character".to_string())?
        as usize;
    let end_line = end
        .get("line")
        .and_then(Value::as_u64)
        .ok_or_else(|| "range end is missing line".to_string())? as usize;
    let end_char = end
        .get("character")
        .and_then(Value::as_u64)
        .ok_or_else(|| "range end is missing character".to_string())? as usize;
    let start_byte = utf16_col_to_byte(text, start_line, start_char).ok_or_else(|| {
        format!("range start position {start_line}:{start_char} is out of bounds")
    })?;
    let end_byte = utf16_col_to_byte(text, end_line, end_char)
        .ok_or_else(|| format!("range end position {end_line}:{end_char} is out of bounds"))?;
    if start_byte > end_byte {
        return Err("range start is after range end".to_string());
    }
    Ok((start_byte, end_byte))
}

fn requested_range(text: &str, params: &Value) -> Result<(usize, usize), RpcError> {
    let range = params
        .get("range")
        .ok_or_else(|| RpcError::new(-32602, "missing range"))?;
    range_to_byte_range(text, range).map_err(|message| RpcError::new(-32602, message))
}

fn ranges_overlap(start: usize, end: usize, range_start: usize, range_end: usize) -> bool {
    let end = end.max(start);
    if start == end {
        start >= range_start && start <= range_end
    } else if range_start == range_end {
        range_start >= start && range_start < end
    } else {
        start < range_end && end > range_start
    }
}

fn byte_to_lsp_position(text: &str, byte: usize) -> (u32, u32) {
    let byte = byte.min(text.len());
    let prefix = &text[..byte];
    let line = prefix.bytes().filter(|b| *b == b'\n').count();
    let line_start = prefix.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let character: usize = text[line_start..byte].chars().map(char::len_utf16).sum();
    (line as u32, character as u32)
}

fn source_position_of_byte(text: &str, byte: usize) -> (usize, usize) {
    let byte = byte.min(text.len());
    let prefix = &text[..byte];
    let line = prefix.bytes().filter(|b| *b == b'\n').count() + 1;
    let line_start = prefix.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let column = text[line_start..byte].chars().count() + 1;
    (line, column)
}

fn lsp_source_position(text: &str, line0: usize, char16: usize) -> Option<(usize, usize)> {
    let byte = utf16_col_to_byte(text, line0, char16)?;
    let (start, _) = line_bounds(text, line0)?;
    let column = text[start..byte].chars().count() + 1;
    Some((line0 + 1, column))
}

fn range_json_bytes(text: &str, start: usize, end: usize) -> Value {
    let start = start.min(text.len());
    let end = end.max(start).min(text.len());
    let (sl, sc) = byte_to_lsp_position(text, start);
    let (el, ec) = byte_to_lsp_position(text, end);
    json!({
        "start": {"line": sl, "character": sc},
        "end": {"line": el, "character": ec}
    })
}

fn text_edit(text: &str, start: usize, end: usize, new_text: &str) -> Value {
    json!({
        "range": range_json_bytes(text, start, end),
        "newText": new_text
    })
}

// ---------------------------------------------------------------------------
// Token and symbol helpers
// ---------------------------------------------------------------------------

fn token_at_byte(text: &str, byte: usize) -> Option<Token> {
    let tokens = Lexer::tokenize(text).ok()?;
    let map = ByteMap::new(text);
    tokens.into_iter().find(|token| {
        if matches!(token.kind, TokenKind::Eof | TokenKind::Newline) {
            return false;
        }
        let start = map.token_start(text, token);
        let end = map.token_end(text, token);
        byte >= start && byte < end.max(start + 1)
    })
}

fn token_byte_range(text: &str, token: &Token) -> (usize, usize) {
    let map = ByteMap::new(text);
    (map.token_start(text, token), map.token_end(text, token))
}

fn next_significant(tokens: &[Token], from: usize) -> Option<usize> {
    let mut index = from;
    while index < tokens.len() {
        if !matches!(tokens[index].kind, TokenKind::Newline | TokenKind::Eof) {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn previous_significant(tokens: &[Token], from: usize) -> Option<usize> {
    if from == 0 {
        return None;
    }
    let mut index = from - 1;
    loop {
        if !matches!(tokens[index].kind, TokenKind::Newline | TokenKind::Eof) {
            return Some(index);
        }
        if index == 0 {
            return None;
        }
        index -= 1;
    }
}

fn to_opens_block(tokens: &[Token], index: usize) -> bool {
    if !matches!(tokens.get(index).map(|t| &t.kind), Some(TokenKind::To)) {
        return false;
    }
    let starts_statement = match index {
        0 => true,
        _ => matches!(
            tokens[index - 1].kind,
            TokenKind::Newline
                | TokenKind::Eof
                | TokenKind::Public
                | TokenKind::Private
                | TokenKind::Export
        ),
    };
    if !starts_statement {
        return false;
    }
    let Some(next) = next_significant(tokens, index + 1) else {
        return false;
    };
    match &tokens[next].kind {
        TokenKind::LeftParen => true,
        TokenKind::Can => next_significant(tokens, next + 1)
            .map(|name| matches!(tokens[name].kind, TokenKind::Identifier(_)))
            .unwrap_or(false),
        TokenKind::Identifier(_) => next_significant(tokens, next + 1)
            .map(|after| matches!(tokens[after].kind, TokenKind::LeftParen))
            .unwrap_or(false),
        _ => false,
    }
}

fn opens_block(tokens: &[Token], index: usize) -> bool {
    match tokens.get(index).map(|token| &token.kind) {
        Some(
            TokenKind::If
            | TokenKind::Unless
            | TokenKind::For
            | TokenKind::While
            | TokenKind::Repeat
            | TokenKind::Test
            | TokenKind::Object
            | TokenKind::Module
            | TokenKind::Try,
        ) => true,
        Some(TokenKind::To) => to_opens_block(tokens, index),
        _ => false,
    }
}

fn block_closers(tokens: &[Token]) -> HashMap<usize, usize> {
    let mut stack = Vec::new();
    let mut closers = HashMap::new();
    for (index, token) in tokens.iter().enumerate() {
        if opens_block(tokens, index) {
            stack.push(index);
        } else if matches!(token.kind, TokenKind::End) {
            if let Some(open) = stack.pop() {
                closers.insert(open, index);
            }
        }
    }
    closers
}

fn parse_params(tokens: &[Token], open: usize) -> (Vec<String>, usize) {
    let mut params = Vec::new();
    let mut depth = 0i32;
    let mut segment: Vec<usize> = Vec::new();
    let mut index = open;
    let mut close = open;
    while index < tokens.len() {
        match &tokens[index].kind {
            TokenKind::LeftParen => {
                depth += 1;
                if depth > 1 {
                    segment.push(index);
                }
            }
            TokenKind::RightParen => {
                depth -= 1;
                if depth == 0 {
                    if let Some(name) = first_identifier(tokens, &segment) {
                        params.push(name);
                    }
                    close = index;
                    break;
                }
                segment.push(index);
            }
            TokenKind::Comma if depth == 1 => {
                if let Some(name) = first_identifier(tokens, &segment) {
                    params.push(name);
                }
                segment.clear();
            }
            _ if depth >= 1 => segment.push(index),
            _ => {}
        }
        index += 1;
    }
    (params, close)
}

fn first_identifier(tokens: &[Token], indices: &[usize]) -> Option<String> {
    for &index in indices {
        if let TokenKind::Identifier(name) = &tokens[index].kind {
            return Some(name.clone());
        }
    }
    None
}

fn block_name(tokens: &[Token], open: usize) -> Option<String> {
    match tokens.get(open).map(|token| &token.kind)? {
        TokenKind::Object | TokenKind::Module => {
            let name_tok = next_significant(tokens, open + 1)?;
            match &tokens[name_tok].kind {
                TokenKind::Identifier(name) => Some(name.clone()),
                _ => None,
            }
        }
        _ => None,
    }
}

fn enclosing_scope_path(
    tokens: &[Token],
    closers: &HashMap<usize, usize>,
    index: usize,
) -> Option<String> {
    let mut scopes: Vec<(usize, String)> = closers
        .iter()
        .filter_map(|(&open, &close)| {
            if open < index && index < close {
                block_name(tokens, open).map(|name| (open, name))
            } else {
                None
            }
        })
        .collect();
    if scopes.is_empty() {
        return None;
    }
    scopes.sort_by_key(|(open, _)| *open);
    Some(
        scopes
            .into_iter()
            .map(|(_, name)| name)
            .collect::<Vec<_>>()
            .join("."),
    )
}

fn scope_leaf(scope: &str) -> &str {
    scope.rsplit('.').next().unwrap_or(scope)
}

fn function_declarations(text: &str, tokens: &[Token]) -> Vec<FunctionDecl> {
    let map = ByteMap::new(text);
    let closers = block_closers(tokens);
    let mut declarations = Vec::new();
    for index in 0..tokens.len() {
        if !matches!(tokens[index].kind, TokenKind::To) || !to_opens_block(tokens, index) {
            continue;
        }
        let mut cursor = next_significant(tokens, index + 1);
        let mut is_method = false;
        if let Some(pos) = cursor {
            if matches!(tokens[pos].kind, TokenKind::Can) {
                is_method = true;
                cursor = next_significant(tokens, pos + 1);
            }
        }
        let Some(name_tok) = cursor else {
            continue;
        };
        let TokenKind::Identifier(name) = &tokens[name_tok].kind else {
            continue;
        };
        let open = next_significant(tokens, name_tok + 1);
        let Some(open) = open else { continue };
        if !matches!(tokens[open].kind, TokenKind::LeftParen) {
            continue;
        }
        let (params, close) = parse_params(tokens, open);
        let end_tok = closers.get(&index).copied().unwrap_or(close);
        let start_byte = map.token_start(text, &tokens[index]);
        let name_start = map.token_start(text, &tokens[name_tok]);
        let name_end = map.token_end(text, &tokens[name_tok]);
        let end_byte = map.token_end(text, &tokens[end_tok]);
        let scope = enclosing_scope_path(tokens, &closers, index);
        declarations.push(FunctionDecl {
            name: name.clone(),
            name_tok,
            params,
            start_byte,
            end_byte: end_byte.max(name_end),
            name_start,
            name_end,
            is_method,
            scope,
        });
    }
    declarations
}

#[derive(Clone)]
struct TextSymbol {
    name: String,
    kind: u32,
    name_start: usize,
    name_end: usize,
    full_start: usize,
    full_end: usize,
}

fn text_symbols(text: &str, tokens: &[Token]) -> Vec<TextSymbol> {
    let map = ByteMap::new(text);
    let closers = block_closers(tokens);
    let mut symbols = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        match &token.kind {
            TokenKind::Constant => {
                if let Some(name) = next_significant(tokens, index + 1) {
                    if let TokenKind::Identifier(name_text) = &tokens[name].kind {
                        let start = map.token_start(text, &tokens[name]);
                        let end = map.token_end(text, &tokens[name]);
                        symbols.push(TextSymbol {
                            name: name_text.clone(),
                            kind: 14,
                            name_start: start,
                            name_end: end,
                            full_start: map.token_start(text, token),
                            full_end: map.line_end(text, token.line),
                        });
                    }
                }
            }
            TokenKind::Set => {
                if let Some(name) = next_significant(tokens, index + 1) {
                    if let TokenKind::Identifier(name_text) = &tokens[name].kind {
                        if !matches!(tokens.get(name + 1).map(|t| &t.kind), Some(TokenKind::Dot)) {
                            let start = map.token_start(text, &tokens[name]);
                            let end = map.token_end(text, &tokens[name]);
                            symbols.push(TextSymbol {
                                name: name_text.clone(),
                                kind: 13,
                                name_start: start,
                                name_end: end,
                                full_start: map.token_start(text, token),
                                full_end: map.line_end(text, token.line),
                            });
                        }
                    }
                }
            }
            TokenKind::Module => {
                if let Some(name) = next_significant(tokens, index + 1) {
                    if let TokenKind::Identifier(name_text) = &tokens[name].kind {
                        let start = map.token_start(text, &tokens[name]);
                        let end = map.token_end(text, &tokens[name]);
                        let block_end = closers
                            .get(&index)
                            .map(|close| map.token_end(text, &tokens[*close]))
                            .unwrap_or(end);
                        symbols.push(TextSymbol {
                            name: name_text.clone(),
                            kind: 2,
                            name_start: start,
                            name_end: end,
                            full_start: map.token_start(text, token),
                            full_end: block_end,
                        });
                    }
                }
            }
            TokenKind::Object => {
                if let Some(name) = next_significant(tokens, index + 1) {
                    if let TokenKind::Identifier(name_text) = &tokens[name].kind {
                        let start = map.token_start(text, &tokens[name]);
                        let end = map.token_end(text, &tokens[name]);
                        let block_end = closers
                            .get(&index)
                            .map(|close| map.token_end(text, &tokens[*close]))
                            .unwrap_or(end);
                        symbols.push(TextSymbol {
                            name: name_text.clone(),
                            kind: 5,
                            name_start: start,
                            name_end: end,
                            full_start: map.token_start(text, token),
                            full_end: block_end,
                        });
                    }
                }
            }
            TokenKind::Has => {
                if let Some(name) = next_significant(tokens, index + 1) {
                    if let TokenKind::Identifier(name_text) = &tokens[name].kind {
                        let start = map.token_start(text, &tokens[name]);
                        let end = map.token_end(text, &tokens[name]);
                        symbols.push(TextSymbol {
                            name: name_text.clone(),
                            kind: 8,
                            name_start: start,
                            name_end: end,
                            full_start: map.token_start(text, token),
                            full_end: map.line_end(text, token.line),
                        });
                    }
                }
            }
            TokenKind::Import => {
                let mut cursor = next_significant(tokens, index + 1);
                while let Some(name) = cursor {
                    if let TokenKind::Identifier(name_text) = &tokens[name].kind {
                        let start = map.token_start(text, &tokens[name]);
                        let end = map.token_end(text, &tokens[name]);
                        symbols.push(TextSymbol {
                            name: name_text.clone(),
                            kind: 2,
                            name_start: start,
                            name_end: end,
                            full_start: start,
                            full_end: end,
                        });
                        cursor = next_significant(tokens, name + 1);
                        if let Some(next) = cursor {
                            if matches!(tokens[next].kind, TokenKind::As) {
                                cursor = next_significant(tokens, next + 1);
                                continue;
                            }
                            if matches!(tokens[next].kind, TokenKind::Comma) {
                                cursor = next_significant(tokens, next + 1);
                                continue;
                            }
                        }
                        break;
                    }
                    break;
                }
            }
            TokenKind::To if to_opens_block(tokens, index) => {
                let mut cursor = next_significant(tokens, index + 1);
                let mut is_method = false;
                if let Some(pos) = cursor {
                    if matches!(tokens[pos].kind, TokenKind::Can) {
                        is_method = true;
                        cursor = next_significant(tokens, pos + 1);
                    }
                }
                if let Some(name) = cursor {
                    if let TokenKind::Identifier(name_text) = &tokens[name].kind {
                        if next_significant(tokens, name + 1)
                            .map(|open| matches!(tokens[open].kind, TokenKind::LeftParen))
                            .unwrap_or(false)
                        {
                            let start = map.token_start(text, &tokens[name]);
                            let end = map.token_end(text, &tokens[name]);
                            let block_end = closers
                                .get(&index)
                                .map(|close| map.token_end(text, &tokens[*close]))
                                .unwrap_or(end);
                            symbols.push(TextSymbol {
                                name: name_text.clone(),
                                kind: if is_method { 6 } else { 12 },
                                name_start: start,
                                name_end: end,
                                full_start: map.token_start(text, token),
                                full_end: block_end,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }
    symbols
}

impl ByteMap {
    fn line_end(&self, text: &str, line1: usize) -> usize {
        self.bounds(line1.saturating_sub(1))
            .map(|(_, end)| end)
            .unwrap_or(text.len())
    }
}

fn document_symbols(text: &str) -> Vec<Value> {
    let Ok(tokens) = Lexer::tokenize(text) else {
        return Vec::new();
    };
    text_symbols(text, &tokens)
        .into_iter()
        .map(|symbol| {
            json!({
                "name": symbol.name,
                "kind": symbol.kind,
                "range": range_json_bytes(text, symbol.full_start, symbol.full_end),
                "selectionRange": range_json_bytes(text, symbol.name_start, symbol.name_end)
            })
        })
        .collect()
}

fn definition_markdown(text: &str, definition: &lsp::Definition) -> String {
    let line_number = definition.line.saturating_sub(1);
    let declaration = line_bounds(text, line_number)
        .map(|(start, end)| text[start..end].trim().to_string())
        .unwrap_or_else(|| definition.name.clone());
    let mut docs = Vec::new();
    let mut cursor = line_number;
    while cursor > 0 {
        cursor -= 1;
        let Some((start, end)) = line_bounds(text, cursor) else {
            break;
        };
        let line = text[start..end].trim();
        if let Some(doc) = line.strip_prefix("///") {
            docs.push(doc.trim().to_string());
        } else {
            break;
        }
    }
    docs.reverse();
    let mut markdown = format!(
        "**{}** `{}`\n\n```redblue\n{}\n```",
        definition.kind.as_str(),
        definition.name,
        declaration
    );
    if !docs.is_empty() {
        markdown.push_str("\n\n");
        markdown.push_str(&docs.join("\n"));
    }
    markdown
}

fn is_builtin_name(name: &str) -> bool {
    BUILTIN_NAMES.contains(&name) || MODULES.contains(&name) || name == "PI" || name == "E"
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_alphanumeric() || c == '_')
}

fn is_reserved_name(name: &str) -> bool {
    KEYWORDS.iter().any(|(keyword, _)| *keyword == name) || is_builtin_name(name)
}

fn is_renameable_name(name: &str) -> bool {
    is_identifier(name) && !is_reserved_name(name)
}

fn cross_file_rename_ranges(text: &str, name: &str) -> Vec<(usize, usize)> {
    let Ok(tokens) = Lexer::tokenize(text) else {
        return Vec::new();
    };
    let map = ByteMap::new(text);
    let mut ranges = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let TokenKind::Identifier(identifier) = &token.kind else {
            continue;
        };
        if identifier != name {
            continue;
        }
        if previous_significant(&tokens, index)
            .map(|prev| matches!(tokens[prev].kind, TokenKind::Dot))
            .unwrap_or(false)
        {
            continue;
        }
        let start = map.token_start(text, token);
        let end = map.token_end(text, token);
        if start > end || end > text.len() {
            continue;
        }
        let (line1, col1) = source_position_of_byte(text, start);
        match lsp::goto_definition(text, line1, col1) {
            Ok(None) => ranges.push((start, end)),
            Ok(Some(_)) | Err(_) => continue,
        }
    }
    ranges
}

fn dedupe_edits(edits: &mut Vec<Value>) {
    edits.sort_by(|left, right| {
        let lp = left
            .pointer("/range/start/line")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rp = right
            .pointer("/range/start/line")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        lp.cmp(&rp).then_with(|| {
            let lc = left
                .pointer("/range/start/character")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let rc = right
                .pointer("/range/start/character")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            lc.cmp(&rc)
        })
    });
    edits.dedup_by(|left, right| {
        left.get("range") == right.get("range") && left.get("newText") == right.get("newText")
    });
}

// ---------------------------------------------------------------------------
// Diagnostics and code actions
// ---------------------------------------------------------------------------

fn document_diagnostics(document: &Document) -> Vec<Value> {
    let diagnostics = if let Some(path) = &document.path {
        let root = path.parent().unwrap_or_else(|| Path::new("."));
        lsp::diagnostics_in(&document.text, root)
    } else {
        lsp::diagnostics(&document.text)
    };
    diagnostics
        .iter()
        .map(|diagnostic| diagnostic_json(&document.text, diagnostic))
        .collect()
}

fn diagnostic_json(text: &str, diagnostic: &Diagnostic) -> Value {
    let line0 = diagnostic.line.saturating_sub(1);
    let Some((line_start, line_end)) = line_bounds(text, line0) else {
        return json!({
            "range": {
                "start": {"line": line0, "character": 0},
                "end": {"line": line0, "character": 0}
            },
            "severity": severity_number(diagnostic.severity),
            "source": "redblue",
            "message": diagnostic.message
        });
    };
    let mut start =
        char_col_to_byte(text, diagnostic.line, diagnostic.column.max(1)).max(line_start);
    if start > line_end {
        start = line_start;
    }
    let named = quoted_after(&diagnostic.message, "Unused variable: '")
        .or_else(|| quoted_after(&diagnostic.message, "Unused import: '"));
    if let Some(name) = named {
        if let Some(offset) = find_word_in_range(text, line_start, line_end, &name) {
            start = line_start + offset;
        }
    }
    let mut end = start;
    let slice = &text[start..line_end];
    for ch in slice.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            end += ch.len_utf8();
        } else {
            break;
        }
    }
    if end == start {
        if let Some(ch) = text[start..].chars().next() {
            end = start + ch.len_utf8();
        }
    }
    json!({
        "range": range_json_bytes(text, start, end),
        "severity": severity_number(diagnostic.severity),
        "source": "redblue",
        "message": diagnostic.message
    })
}

fn severity_number(severity: Severity) -> i64 {
    match severity {
        Severity::Error => 1,
        Severity::Warning => 2,
    }
}

fn quoted_after(message: &str, prefix: &str) -> Option<String> {
    let rest = message.strip_prefix(prefix).or_else(|| {
        message
            .find(prefix)
            .map(|index| &message[index + prefix.len()..])
    })?;
    let end = rest.find('\'')?;
    Some(rest[..end].to_string())
}

fn typo_suggestion(message: &str) -> Option<(String, String)> {
    let marker = "; did you mean '";
    let marker_index = message.find(marker)?;
    let before = &message[..marker_index];
    let wrong_start = before.find('\'')?;
    let wrong_end = before[wrong_start + 1..].find('\'')? + wrong_start + 1;
    let wrong = before[wrong_start + 1..wrong_end].to_string();
    let rest = &message[marker_index + marker.len()..];
    let suggested_end = rest.find('\'')?;
    let suggested = rest[..suggested_end].to_string();
    Some((wrong, suggested))
}

fn line_of_message(text: &str, name: &str, message: &str) -> Option<usize> {
    if let Ok(tokens) = Lexer::tokenize(text) {
        let map = ByteMap::new(text);
        for (index, token) in tokens.iter().enumerate() {
            if let TokenKind::Identifier(identifier) = &token.kind {
                if identifier == name {
                    if let Some(prev) = previous_significant(&tokens, index) {
                        if matches!(tokens[prev].kind, TokenKind::Import) {
                            return Some(map.line_of_token(text, token));
                        }
                    }
                }
            }
        }
    }
    for (line, content) in text.lines().enumerate() {
        if content.contains(name) && message.contains("Unused import") {
            return Some(line);
        }
    }
    None
}

impl ByteMap {
    fn line_of_token(&self, text: &str, token: &Token) -> usize {
        let byte = self.token_start(text, token);
        text[..byte.min(text.len())]
            .bytes()
            .filter(|b| *b == b'\n')
            .count()
    }
}

fn line_with_newline_range(text: &str, line0: usize) -> Option<(usize, usize)> {
    let (start, end) = line_bounds(text, line0)?;
    let next = if end < text.len() {
        if text[end..].starts_with("\r\n") {
            end + 2
        } else if text[end..].starts_with('\n') || text[end..].starts_with('\r') {
            end + 1
        } else {
            end
        }
    } else {
        end
    };
    Some((start, next.max(end)))
}

fn is_identifier_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn find_word_in_range(text: &str, start: usize, end: usize, word: &str) -> Option<usize> {
    if word.is_empty() || start > end || end > text.len() {
        return None;
    }
    let slice = &text[start..end];
    let mut from = 0usize;
    while let Some(offset) = slice[from..].find(word) {
        let absolute = from + offset;
        let before = slice[..absolute].chars().next_back();
        let after = slice[absolute + word.len()..].chars().next();
        let before_boundary = before.map(|ch| !is_identifier_char(ch)).unwrap_or(true);
        let after_boundary = after.map(|ch| !is_identifier_char(ch)).unwrap_or(true);
        if before_boundary && after_boundary {
            return Some(absolute);
        }
        from = absolute + word.len();
    }
    None
}

fn find_word_range(text: &str, word: &str) -> Option<(usize, usize)> {
    let Ok(tokens) = Lexer::tokenize(text) else {
        return None;
    };
    let map = ByteMap::new(text);
    for token in &tokens {
        if let TokenKind::Identifier(identifier) = &token.kind {
            if identifier == word {
                return Some((map.token_start(text, token), map.token_end(text, token)));
            }
        } else if token.word == Some(word) {
            return Some((map.token_start(text, token), map.token_end(text, token)));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Inlay hints, semantic tokens, call hierarchy
// ---------------------------------------------------------------------------

fn inlay_hints(text: &str) -> Vec<(usize, String, u32)> {
    let Ok(tokens) = Lexer::tokenize(text) else {
        return Vec::new();
    };
    let map = ByteMap::new(text);
    let decls = function_declarations(text, &tokens);
    let mut hints = Vec::new();

    // Parameter-name hints at call sites of functions declared in this file.
    for (index, token) in tokens.iter().enumerate() {
        let TokenKind::Identifier(name) = &token.kind else {
            continue;
        };
        let Some(decl) = decls.iter().find(|decl| decl.name == *name) else {
            continue;
        };
        if index == decl.name_tok {
            continue;
        }
        if previous_significant(&tokens, index)
            .map(|prev| matches!(tokens[prev].kind, TokenKind::To | TokenKind::Can))
            .unwrap_or(false)
        {
            continue;
        }
        if !call_follows(&tokens, &map, index) {
            continue;
        }
        let open = next_significant(&tokens, index + 1).unwrap_or(index + 1);
        let mut depth = 0i32;
        let mut argument = 0usize;
        let mut expecting_argument = true;
        for token in tokens.iter().skip(open + 1) {
            match &token.kind {
                TokenKind::LeftParen | TokenKind::LeftBracket | TokenKind::LeftBrace => {
                    depth += 1;
                    if depth == 1 && expecting_argument {
                        if let Some(param) = decl.params.get(argument) {
                            let at = map.token_start(text, token);
                            hints.push((at, format!("{param}: "), 2));
                        }
                        expecting_argument = false;
                    }
                }
                TokenKind::RightParen if depth == 0 => break,
                TokenKind::RightParen | TokenKind::RightBracket | TokenKind::RightBrace => {
                    depth -= 1;
                }
                TokenKind::Comma if depth == 0 => {
                    argument += 1;
                    expecting_argument = true;
                }
                TokenKind::Newline | TokenKind::Eof => {}
                _ if depth == 0 && expecting_argument => {
                    if let Some(param) = decl.params.get(argument) {
                        let at = map.token_start(text, token);
                        hints.push((at, format!("{param}: "), 2));
                    }
                    expecting_argument = false;
                }
                _ => {}
            }
        }
    }

    // Simple inferred type hints after `set`/`constant` declarations.
    for (index, token) in tokens.iter().enumerate() {
        let is_decl = matches!(token.kind, TokenKind::Set | TokenKind::Constant);
        if !is_decl {
            continue;
        }
        let Some(name) = next_significant(&tokens, index + 1) else {
            continue;
        };
        let TokenKind::Identifier(_) = &tokens[name].kind else {
            continue;
        };
        let mut cursor = next_significant(&tokens, name + 1);
        while let Some(pos) = cursor {
            if matches!(tokens[pos].kind, TokenKind::To) {
                if let Some(value) = next_significant(&tokens, pos + 1) {
                    let inferred = match &tokens[value].kind {
                        TokenKind::Number(_) => Some("number"),
                        TokenKind::Text(_) => Some("text"),
                        TokenKind::YesNo(_) => Some("yes/no"),
                        TokenKind::Nothing => Some("nothing"),
                        TokenKind::LeftBracket => Some("list"),
                        TokenKind::LeftBrace => Some("record"),
                        _ => None,
                    };
                    if let Some(inferred) = inferred {
                        let at = map.token_end(text, &tokens[name]);
                        hints.push((at, format!(": {inferred}"), 1));
                    }
                }
                break;
            }
            if matches!(
                tokens[pos].kind,
                TokenKind::Newline | TokenKind::Colon | TokenKind::Identifier(_)
            ) {
                cursor = next_significant(&tokens, pos + 1);
                continue;
            }
            break;
        }
    }

    hints.sort_by_key(|(byte, _, _)| *byte);
    hints
}

fn semantic_tokens(text: &str) -> Vec<[u32; 5]> {
    if text.len() > MAX_SEMANTIC_DOCUMENT_BYTES {
        return Vec::new();
    }
    let Ok(tokens) = Lexer::tokenize(text) else {
        return Vec::new();
    };
    let definition_kinds = lsp::token_definition_kinds(text).unwrap_or_default();
    let map = ByteMap::new(text);
    let mut entries: Vec<(usize, usize, u32)> = Vec::new();

    for (index, token) in tokens.iter().enumerate() {
        if matches!(token.kind, TokenKind::Newline | TokenKind::Eof) {
            continue;
        }
        let start = map.token_start(text, token);
        let end = map.token_end(text, token).max(start);
        if end <= start {
            continue;
        }
        let type_index = match &token.kind {
            TokenKind::Identifier(_) => classify_identifier(
                &tokens,
                &map,
                index,
                definition_kinds.get(index).copied().flatten(),
            ),
            TokenKind::Text(_) => 6,
            TokenKind::Number(_) => 7,
            TokenKind::YesNo(_) | TokenKind::Nothing => 8,
            TokenKind::LeftParen
            | TokenKind::RightParen
            | TokenKind::LeftBracket
            | TokenKind::RightBracket
            | TokenKind::LeftBrace
            | TokenKind::RightBrace
            | TokenKind::Comma
            | TokenKind::Dot
            | TokenKind::Colon
            | TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Mod
            | TokenKind::Equal
            | TokenKind::NotEqual
            | TokenKind::Less
            | TokenKind::LessEqual
            | TokenKind::Greater
            | TokenKind::GreaterEqual => 10,
            _ => 0,
        };
        add_semantic_span(&map, text, start, end, type_index, &mut entries);
    }

    // Comments are skipped by the lexer; scan them out of string literals.
    let bytes = text.as_bytes();
    let mut index = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if byte == b'"' {
            in_string = true;
            index += 1;
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
            let start = index;
            while index < bytes.len() && bytes[index] != b'\n' && bytes[index] != b'\r' {
                index += 1;
            }
            add_semantic_span(&map, text, start, index, 9, &mut entries);
            continue;
        }
        index += 1;
    }

    entries.sort_by_key(|(start, end, _)| (*start, *end));
    entries.dedup_by_key(|(start, _, _)| *start);

    let mut data = Vec::new();
    let mut previous_line = 0u32;
    let mut previous_start = 0u32;
    for (start, end, type_index) in entries {
        let (line, start_char) = map.lsp_position(text, start);
        let (_, end_char) = map.lsp_position(text, end);
        let length = end_char.saturating_sub(start_char).max(1);
        let delta_line = line - previous_line;
        let delta_start = if delta_line == 0 {
            start_char.saturating_sub(previous_start)
        } else {
            start_char
        };
        data.push([delta_line, delta_start, length, type_index, 0]);
        previous_line = line;
        previous_start = start_char;
    }
    data
}

fn classify_identifier(
    tokens: &[Token],
    map: &ByteMap,
    index: usize,
    definition_kind: Option<DefinitionKind>,
) -> u32 {
    let token = &tokens[index];
    let TokenKind::Identifier(name) = &token.kind else {
        return 1;
    };
    if KEYWORDS.iter().any(|(keyword, _)| *keyword == name) {
        return 0;
    }
    if is_builtin_name(name) {
        return 3;
    }
    if let Some(prev) = previous_significant(tokens, index) {
        if matches!(tokens[prev].kind, TokenKind::Dot) {
            return if call_follows(tokens, map, index) {
                4
            } else {
                5
            };
        }
    }
    if call_follows(tokens, map, index) {
        return 3;
    }
    match definition_kind {
        Some(DefinitionKind::Parameter) => 2,
        Some(DefinitionKind::Function) => 3,
        Some(DefinitionKind::Object | DefinitionKind::Module) => 11,
        Some(DefinitionKind::Builtin) => 3,
        _ => 1,
    }
}

fn add_semantic_span(
    map: &ByteMap,
    text: &str,
    start: usize,
    end: usize,
    type_index: u32,
    entries: &mut Vec<(usize, usize, u32)>,
) {
    if end <= start || end > text.len() {
        return;
    }
    let start_line = map.line_of_byte(start);
    let end_line = map.line_of_byte(end);
    if start_line == end_line {
        entries.push((start, end, type_index));
        return;
    }
    for line in start_line..=end_line {
        let Some((line_start, line_end)) = map.bounds(line) else {
            break;
        };
        let segment_start = start.max(line_start);
        let segment_end = end.min(line_end);
        if segment_end > segment_start {
            entries.push((segment_start, segment_end, type_index));
        }
    }
}

fn call_follows(tokens: &[Token], map: &ByteMap, index: usize) -> bool {
    let Some(open) = next_significant(tokens, index + 1) else {
        return false;
    };
    if !matches!(tokens[open].kind, TokenKind::LeftParen) {
        return false;
    }
    // No whitespace check beyond tokens: Redblue accepts `name(...)`.
    let _ = map;
    true
}

fn enclosing_function(decls: &[FunctionDecl], byte: usize) -> Option<&FunctionDecl> {
    decls
        .iter()
        .filter(|decl| byte >= decl.start_byte && byte <= decl.end_byte)
        .min_by_key(|decl| decl.end_byte - decl.start_byte)
}

fn resolve_call_hierarchy_decl(text: &str, decls: &[FunctionDecl], item: &Value) -> Option<usize> {
    let name = item.get("name").and_then(Value::as_str)?;
    let scope_filter = item
        .get("data")
        .and_then(|data| data.get("scope"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let selection_byte = item
        .get("selectionRange")
        .and_then(|range| range.get("start"))
        .and_then(|start| {
            let line = start.get("line")?.as_u64()? as usize;
            let character = start.get("character")?.as_u64()? as usize;
            utf16_col_to_byte(text, line, character)
        });
    if let Some(byte) = selection_byte {
        let matched = decls.iter().position(|decl| {
            decl.name == name
                && byte >= decl.name_start
                && byte <= decl.name_end
                && scope_filter
                    .as_deref()
                    .map(|scope| decl.scope.as_deref() == Some(scope))
                    .unwrap_or(true)
        });
        if matched.is_some() {
            return matched;
        }
    }
    if let Some(scope) = scope_filter.as_deref() {
        let matched = decls
            .iter()
            .position(|decl| decl.name == name && decl.scope.as_deref() == Some(scope));
        if matched.is_some() {
            return matched;
        }
    }
    decls.iter().position(|decl| decl.name == name)
}

fn receiver_identifier_before_dot(tokens: &[Token], index: usize) -> Option<String> {
    let dot = previous_significant(tokens, index)?;
    if !matches!(tokens[dot].kind, TokenKind::Dot) {
        return None;
    }
    let receiver = previous_significant(tokens, dot)?;
    match &tokens[receiver].kind {
        TokenKind::Identifier(name) => Some(name.clone()),
        TokenKind::This => Some("this".to_string()),
        _ => None,
    }
}

fn resolve_callee_decl(
    tokens: &[Token],
    decls: &[FunctionDecl],
    index: usize,
    name: &str,
    caller_scope: Option<&str>,
) -> Option<usize> {
    if let Some(receiver) = receiver_identifier_before_dot(tokens, index) {
        if receiver == "this" {
            if let Some(scope) = caller_scope {
                if let Some(position) = decls
                    .iter()
                    .position(|decl| decl.name == name && decl.scope.as_deref() == Some(scope))
                {
                    return Some(position);
                }
            }
        }
        if let Some(position) = decls.iter().position(|decl| {
            decl.name == name
                && decl
                    .scope
                    .as_deref()
                    .map(|scope| scope == receiver || scope_leaf(scope) == receiver)
                    .unwrap_or(false)
        }) {
            return Some(position);
        }
        return decls
            .iter()
            .position(|decl| decl.name == name && decl.scope.is_some());
    }
    if let Some(scope) = caller_scope {
        if let Some(position) = decls
            .iter()
            .position(|decl| decl.name == name && decl.scope.as_deref() == Some(scope))
        {
            return Some(position);
        }
    }
    if let Some(position) = decls
        .iter()
        .position(|decl| decl.name == name && decl.scope.is_none())
    {
        return Some(position);
    }
    decls.iter().position(|decl| decl.name == name)
}

fn call_site_matches_scope(
    tokens: &[Token],
    index: usize,
    decls: &[FunctionDecl],
    start: usize,
    target_scope: Option<&str>,
) -> bool {
    let receiver = receiver_identifier_before_dot(tokens, index);
    match target_scope {
        Some(scope) => {
            if let Some(receiver) = receiver {
                if receiver == "this" {
                    return enclosing_function(decls, start)
                        .and_then(|decl| decl.scope.as_deref())
                        .map(|caller_scope| caller_scope == scope)
                        .unwrap_or(false);
                }
                return scope == receiver || scope_leaf(scope) == receiver;
            }
            enclosing_function(decls, start)
                .and_then(|decl| decl.scope.as_deref())
                .map(|caller_scope| caller_scope == scope)
                .unwrap_or(false)
        }
        None => receiver.is_none(),
    }
}

fn call_hierarchy_item(document: &Document, decl: &FunctionDecl) -> Value {
    json!({
        "name": decl.name,
        "kind": if decl.is_method { 6 } else { 12 },
        "detail": "Redblue function",
        "uri": document.uri,
        "range": range_json_bytes(&document.text, decl.start_byte, decl.end_byte),
        "selectionRange": range_json_bytes(&document.text, decl.name_start, decl.name_end),
        "data": {
            "uri": document.uri,
            "name": decl.name,
            "scope": decl.scope
        }
    })
}

fn call_hierarchy_item_from_parts(
    text: &str,
    uri: &str,
    decl: &FunctionDecl,
    _map: &ByteMap,
) -> Value {
    json!({
        "name": decl.name,
        "kind": if decl.is_method { 6 } else { 12 },
        "detail": "Redblue function",
        "uri": uri,
        "range": range_json_bytes(text, decl.start_byte, decl.end_byte),
        "selectionRange": range_json_bytes(text, decl.name_start, decl.name_end),
        "data": {
            "uri": uri,
            "name": decl.name,
            "scope": decl.scope
        }
    })
}

fn innermost_open_paren_at(text: &str, tokens: &[Token], byte: usize) -> Option<usize> {
    let map = ByteMap::new(text);
    let mut stack = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let start = map.token_start(text, token);
        let end = map.token_end(text, token);
        if start > byte {
            break;
        }
        if matches!(token.kind, TokenKind::LeftParen) && start <= byte {
            stack.push(index);
        } else if matches!(token.kind, TokenKind::RightParen) && end <= byte {
            stack.pop();
        }
    }
    stack.last().copied()
}

fn call_name_before(tokens: &[Token], open: usize) -> Option<String> {
    let prev = previous_significant(tokens, open)?;
    match &tokens[prev].kind {
        TokenKind::Identifier(name) => Some(name.clone()),
        _ => None,
    }
}

fn count_active_argument(text: &str, tokens: &[Token], open: usize, byte: usize) -> usize {
    let map = ByteMap::new(text);
    let mut depth = 0i32;
    let mut commas = 0usize;
    for token in tokens.iter().skip(open + 1) {
        if map.token_start(text, token) > byte {
            break;
        }
        match token.kind {
            TokenKind::LeftParen | TokenKind::LeftBracket | TokenKind::LeftBrace => depth += 1,
            TokenKind::RightParen if depth == 0 => break,
            TokenKind::RightParen | TokenKind::RightBracket | TokenKind::RightBrace => {
                depth -= 1;
            }
            TokenKind::Comma if depth == 0 => commas += 1,
            _ => {}
        }
    }
    commas
}

// ---------------------------------------------------------------------------
// URIs and workspace scanning
// ---------------------------------------------------------------------------

fn root_from_initialize(params: &Value) -> Option<PathBuf> {
    if let Some(uri) = params.get("rootUri").and_then(Value::as_str) {
        if let Some(path) = uri_to_path(uri) {
            return Some(path);
        }
    }
    if let Some(path) = params.get("rootPath").and_then(Value::as_str) {
        return Some(PathBuf::from(path));
    }
    if let Some(folders) = params.get("workspaceFolders").and_then(Value::as_array) {
        for folder in folders {
            if let Some(uri) = folder.get("uri").and_then(Value::as_str) {
                if let Some(path) = uri_to_path(uri) {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                out.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn strip_windows_drive_root(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && (bytes.len() == 3 || bytes[3] == b'/' || bytes[3] == b'\\')
    {
        &path[1..]
    } else {
        path
    }
}

fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file:")?;
    let path = if let Some(after) = rest.strip_prefix("//") {
        let (authority, path) = match after.find('/') {
            Some(index) => (&after[..index], &after[index..]),
            None => (after, ""),
        };
        if authority.is_empty() || authority.eq_ignore_ascii_case("localhost") {
            path.to_string()
        } else {
            format!("//{authority}{path}")
        }
    } else {
        rest.to_string()
    };
    let decoded = percent_decode(&path);
    Some(PathBuf::from(
        strip_windows_drive_root(&decoded).to_string(),
    ))
}

fn path_to_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut encoded = String::new();
    for byte in text.as_bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'/'
                    | b':'
                    | b'@'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
            );
        if keep {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    if let Some(rest) = encoded.strip_prefix("//") {
        format!("file://{rest}")
    } else if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

fn path_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn document_key(uri: &str) -> String {
    match uri_to_path(uri) {
        Some(path) => format!("path:{}", path_key(&path).to_string_lossy()),
        None => format!("uri:{uri}"),
    }
}

fn path_within_root(root: &Path, path: &Path) -> bool {
    let Ok(root_canonical) = fs::canonicalize(root) else {
        return false;
    };
    let Ok(path_canonical) = fs::canonicalize(path) else {
        return false;
    };
    path_canonical.starts_with(&root_canonical)
}

fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > max_bytes {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.is_file() || opened.len() > max_bytes {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > max_bytes {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn collect_workspace_files(root: &Path, limits: WorkspaceLimits) -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect_workspace_dir(root, 0, limits, &mut files);
    files.truncate(limits.max_files);
    files
}

fn collect_workspace_dir(
    directory: &Path,
    depth: usize,
    limits: WorkspaceLimits,
    files: &mut Vec<PathBuf>,
) {
    if depth > 8 || files.len() >= limits.max_files {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        if files.len() >= limits.max_files {
            return;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name == "target" || name == "node_modules" {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_workspace_dir(&path, depth + 1, limits, files);
        } else if file_type.is_file()
            && matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("rbl" | "rb" | "redblue")
            )
            && entry
                .metadata()
                .map(|meta| meta.len() <= limits.max_file_bytes)
                .unwrap_or(false)
        {
            files.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_workspace(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("rb-lsp-unit-{tag}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp workspace is creatable");
        dir
    }

    fn server_with_root(root: PathBuf, limits: WorkspaceLimits) -> Server {
        Server {
            docs: HashMap::new(),
            root,
            initialized: true,
            shutdown_received: false,
            limits,
        }
    }

    #[test]
    fn edge_decode_rejects_malformed_json() {
        assert!(decode_message(b"{not json").is_err());
    }

    #[test]
    fn utf16_columns_count_astral_characters_as_two_units() {
        let text = "set s to \"😀x\"\nsay s\n";
        let after_emoji = text.find('x').unwrap();
        assert_eq!(byte_to_lsp_position(text, after_emoji), (0, 12));
        let (line, col) = lsp_source_position(text, 0, 12).unwrap();
        assert_eq!((line, col), (1, 12));
    }

    #[test]
    fn edge_workspace_scan_respects_file_count_byte_and_total_caps() {
        let root = temp_workspace("scan_caps");
        let count_dir = root.join("count");
        fs::create_dir_all(&count_dir).unwrap();
        for name in ["a.rbl", "b.rbl", "c.rbl"] {
            fs::write(count_dir.join(name), "say 1\n").unwrap();
        }
        let server = server_with_root(
            count_dir,
            WorkspaceLimits {
                max_files: 2,
                max_file_bytes: 1024,
                max_total_bytes: 1024,
                max_symbols: 10,
            },
        );
        let mut visited = Vec::new();
        server.scan_workspace_sources(|uri, _| {
            visited.push(uri.to_string());
            true
        });
        assert_eq!(visited.len(), 2, "file count cap: {visited:?}");

        let bytes_dir = root.join("bytes");
        fs::create_dir_all(&bytes_dir).unwrap();
        fs::write(bytes_dir.join("small.rbl"), "say 1\n").unwrap();
        fs::write(bytes_dir.join("large.rbl"), "say 1\nsay 2\n").unwrap();
        let server = server_with_root(
            bytes_dir,
            WorkspaceLimits {
                max_files: 10,
                max_file_bytes: 8,
                max_total_bytes: 1024,
                max_symbols: 10,
            },
        );
        let mut visited = Vec::new();
        server.scan_workspace_sources(|uri, _| {
            visited.push(uri.to_string());
            true
        });
        assert_eq!(visited.len(), 1, "per-file byte cap: {visited:?}");
        assert!(visited[0].ends_with("small.rbl"), "{visited:?}");

        let total_dir = root.join("total");
        fs::create_dir_all(&total_dir).unwrap();
        for name in ["a.rbl", "b.rbl", "c.rbl"] {
            fs::write(total_dir.join(name), "say 1\n").unwrap();
        }
        let server = server_with_root(
            total_dir,
            WorkspaceLimits {
                max_files: 10,
                max_file_bytes: 1024,
                max_total_bytes: 12,
                max_symbols: 10,
            },
        );
        let mut visited = Vec::new();
        server.scan_workspace_sources(|uri, _| {
            visited.push(uri.to_string());
            true
        });
        assert_eq!(visited.len(), 2, "total byte budget: {visited:?}");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_workspace_symbol_cap_limits_results() {
        let root = temp_workspace("symbol_cap");
        let mut server = server_with_root(
            root.clone(),
            WorkspaceLimits {
                max_files: 10,
                max_file_bytes: 1024,
                max_total_bytes: 1024,
                max_symbols: 2,
            },
        );
        let source = "to one()\n    give back 1\nend\nto two()\n    give back 2\nend\nto three()\n    give back 3\nend\n";
        let uri = "file:///virtual-symbol-cap/doc.rbl";
        server.docs.insert(
            document_key(uri),
            Document {
                uri: uri.to_string(),
                text: source.to_string(),
                version: 1,
                path: None,
                desynced: false,
            },
        );
        let result = server
            .on_workspace_symbol(json!({"query": ""}))
            .expect("workspace symbol succeeds")
            .expect("workspace symbol has a result");
        let symbols = result.as_array().expect("symbol array");
        assert_eq!(symbols.len(), 2, "symbol cap: {symbols:?}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn uri_round_trips_reserved_and_unicode_bytes() {
        let reserved = Path::new("/tmp/dir with space/[x] {y} #?.rbl");
        let encoded = path_to_uri(reserved);
        assert!(encoded.contains("%20"), "{encoded}");
        assert!(encoded.contains("%5B"), "{encoded}");
        assert!(encoded.contains("%5D"), "{encoded}");
        assert!(encoded.contains("%7B"), "{encoded}");
        assert!(encoded.contains("%23"), "{encoded}");
        assert!(encoded.contains("%3F"), "{encoded}");
        assert_eq!(uri_to_path(&encoded), Some(reserved.to_path_buf()));

        let unicode = Path::new("/tmp/café-😀.rbl");
        let encoded = path_to_uri(unicode);
        assert!(!encoded.contains('é'), "{encoded}");
        assert_eq!(uri_to_path(&encoded), Some(unicode.to_path_buf()));

        assert_eq!(
            uri_to_path("file://localhost/tmp/x.rbl"),
            Some(PathBuf::from("/tmp/x.rbl"))
        );
        assert_eq!(
            uri_to_path("file://server/share/x.rbl"),
            Some(PathBuf::from("//server/share/x.rbl"))
        );
        assert_eq!(
            uri_to_path("file:///C:/work/x.rbl"),
            Some(PathBuf::from("C:/work/x.rbl"))
        );
    }

    #[test]
    fn edge_scan_skips_open_document_with_different_uri_encoding() {
        let root = temp_workspace("open_encoding");
        let path = root.join("a.b.rbl");
        fs::write(&path, "set value to 1\n").unwrap();
        let encoded_uri = format!("file://{}/a%2Eb.rbl", root.display());
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        server.docs.insert(
            document_key(&encoded_uri),
            Document {
                uri: encoded_uri.clone(),
                text: "set value to 1\n".to_string(),
                version: 1,
                path: uri_to_path(&encoded_uri),
                desynced: false,
            },
        );
        let mut visited = Vec::new();
        server.scan_workspace_sources(|uri, _| {
            visited.push(uri.to_string());
            true
        });
        assert_eq!(
            visited,
            vec![encoded_uri],
            "an open document must not also be scanned from disk under another URI spelling"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_workspace_file_reads_reject_special_oversized_and_outside_files() {
        assert!(
            read_regular_file_bounded(Path::new("/dev/zero"), 1024).is_none(),
            "character devices must never be read by the workspace scanner"
        );
        let root = temp_workspace("bounded_read");
        let inside = root.join("inside.rbl");
        let outside_dir = temp_workspace("bounded_outside");
        let outside = outside_dir.join("outside.rbl");
        fs::write(&inside, "set x to 1\n").unwrap();
        fs::write(&outside, "set x to 1\n").unwrap();
        assert!(read_regular_file_bounded(&inside, 4).is_none());
        assert!(read_regular_file_bounded(&inside, 1024).is_some());
        assert!(read_regular_file_bounded(&root, 1024).is_none());

        let server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        assert!(server.read_workspace_file(&outside).is_none());
        let item = json!({
            "name": "caller",
            "uri": path_to_uri(&outside),
            "selectionRange": {
                "start": {"line": 0, "character": 0},
                "end": {"line": 0, "character": 6}
            }
        });
        let outgoing = server
            .on_outgoing_calls(json!({"item": item}))
            .expect("outgoing calls succeeds")
            .expect("outgoing calls has a result");
        assert_eq!(outgoing, json!([]));

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside_dir);
    }

    #[test]
    fn edge_utf16_col_rejects_columns_past_line_end() {
        let text = "set x to \"😀\"\nnext\n";
        let line = "set x to \"😀\"";
        let end_units: usize = line.chars().map(char::len_utf16).sum();
        assert_eq!(
            utf16_col_to_byte(text, 0, end_units),
            Some(line.len()),
            "the position exactly at end-of-line is valid"
        );
        assert!(
            utf16_col_to_byte(text, 0, end_units + 1).is_none(),
            "a column one unit past the line end must be rejected"
        );
        assert!(
            utf16_col_to_byte(text, 0, 9999).is_none(),
            "a far past end-of-line column must be rejected"
        );
        let range = json!({
            "start": {"line": 0, "character": 9999},
            "end": {"line": 0, "character": 9999}
        });
        assert!(
            range_to_byte_range(text, &range).is_err(),
            "range parsing must reject an out-of-range character offset"
        );
    }

    #[test]
    fn edge_rename_fallback_skips_property_and_shadowed_local() {
        let source = "object Box\n    has value\nend\n\nto helper()\n    set value to 1\n    give back value\nend\n\nto reader(box)\n    give back box.value\nend\n";
        assert!(
            cross_file_rename_ranges(source, "value").is_empty(),
            "the rename fallback must skip dot-properties and locally bound names"
        );
        let orphan = "say orphan\n";
        assert_eq!(
            cross_file_rename_ranges(orphan, "orphan"),
            vec![(4, 10)],
            "a genuinely unbound reference is still renameable"
        );
    }

    #[test]
    fn semantic_tokens_scales_to_generated_large_document() {
        let mut source = String::new();
        for index in 0..2000 {
            source.push_str(&format!("set value{index} to {index}\nsay value{index}\n"));
        }
        assert!(source.len() < MAX_SEMANTIC_DOCUMENT_BYTES);
        let tokens = semantic_tokens(&source);
        assert!(
            tokens.len() > 10_000,
            "the generated document should produce many semantic tokens: {}",
            tokens.len()
        );
    }

    #[test]
    fn edge_semantic_tokens_caps_oversized_document() {
        let source = "set x to 1\n".repeat(MAX_SEMANTIC_DOCUMENT_BYTES / 11 + 2);
        assert!(source.len() > MAX_SEMANTIC_DOCUMENT_BYTES);
        assert!(
            semantic_tokens(&source).is_empty(),
            "an oversized document must return an empty token list instead of hanging"
        );
    }

    #[test]
    fn edge_did_open_rejects_malformed_text_and_version() {
        let root = temp_workspace("did_open_malformed");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let valid_uri = "file:///virtual-did-open/valid.rbl";
        let mut valid_notifications = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": valid_uri,
                    "version": 1,
                    "text": "set value to 1\n"
                }
            }),
            &mut valid_notifications,
        );
        assert!(server.document_by_uri(valid_uri).is_some());

        let mut missing_text = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": valid_uri,
                    "version": 2
                }
            }),
            &mut missing_text,
        );
        assert!(
            missing_text.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
            }),
            "a didOpen without text must be logged: {missing_text:?}"
        );
        let unchanged = server
            .document_by_uri(valid_uri)
            .expect("the earlier document survives");
        assert_eq!(unchanged.text, "set value to 1\n");
        assert_eq!(unchanged.version, 1);

        let missing_version_uri = "file:///virtual-did-open/missing-version.rbl";
        let mut missing_version = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": missing_version_uri,
                    "text": "say 1\n"
                }
            }),
            &mut missing_version,
        );
        assert!(missing_version.iter().any(|message| {
            message.get("method").and_then(Value::as_str) == Some("window/logMessage")
        }));
        assert!(
            server.document_by_uri(missing_version_uri).is_none(),
            "a didOpen without a numeric version must not insert a document"
        );

        let bad_version_uri = "file:///virtual-did-open/bad-version.rbl";
        let mut bad_version = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": bad_version_uri,
                    "version": "one",
                    "text": "say 1\n"
                }
            }),
            &mut bad_version,
        );
        assert!(bad_version.iter().any(|message| {
            message.get("method").and_then(Value::as_str) == Some("window/logMessage")
        }));
        assert!(server.document_by_uri(bad_version_uri).is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
