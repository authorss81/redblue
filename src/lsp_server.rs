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
use std::path::{Component, Path, PathBuf};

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
const MAX_DOCUMENT_BYTES: usize = 1024 * 1024;
const MAX_OPEN_DOCUMENTS: usize = 256;
const MAX_SEMANTIC_DOCUMENT_BYTES: usize = MAX_DOCUMENT_BYTES;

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

impl Document {
    fn require_synchronized(&self, request: &str) -> Result<(), RpcError> {
        if self.desynced {
            return Err(RpcError::new(
                -32602,
                format!(
                    "{request}: document is desynchronized; reopen or resend full text ({})",
                    self.uri
                ),
            ));
        }
        Ok(())
    }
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
        let Some(object) = message.as_object() else {
            let reason = if message.is_array() {
                "JSON-RPC batch requests are not supported"
            } else {
                "JSON-RPC message must be an object"
            };
            return self.error_outcome(None, RpcError::new(-32600, reason));
        };
        let id = object.get("id").cloned();
        let method = object
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_string);
        let params = object.get("params").cloned().unwrap_or(Value::Null);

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
        HandleOutcome {
            response: Some(json!({
                "jsonrpc": "2.0",
                "id": id.unwrap_or(Value::Null),
                "error": {"code": error.code, "message": error.message},
            })),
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

    fn reject_did_open(
        &mut self,
        uri: Option<&str>,
        message: String,
        notifications: &mut Vec<Value>,
    ) {
        let existing = match uri {
            Some(uri) => {
                let key = document_key(uri);
                if let Some(document) = self.docs.get_mut(&key) {
                    document.desynced = true;
                    true
                } else {
                    false
                }
            }
            None => false,
        };
        let line = match uri {
            Some(uri) => format!("rejected didOpen for {uri}: {message}"),
            None => format!("rejected didOpen: {message}"),
        };
        eprintln!("{line}");
        push_log_message(notifications, 1, line);
        if let (true, Some(uri)) = (existing, uri) {
            notifications.push(self.publish_diagnostics_without_version(uri));
        }
    }

    fn on_did_open(&mut self, params: Value, notifications: &mut Vec<Value>) {
        let Some(text_document) = params
            .get("textDocument")
            .filter(|document| document.is_object())
        else {
            self.reject_did_open(
                None,
                "textDocument must be an object".to_string(),
                notifications,
            );
            return;
        };
        let Some(uri) = text_document.get("uri").and_then(Value::as_str) else {
            self.reject_did_open(
                None,
                "textDocument.uri must be a string".to_string(),
                notifications,
            );
            return;
        };
        let Some(text) = text_document.get("text").and_then(Value::as_str) else {
            self.reject_did_open(
                Some(uri),
                "textDocument.text must be a string".to_string(),
                notifications,
            );
            return;
        };
        let Some(version) = text_document.get("version").and_then(Value::as_i64) else {
            self.reject_did_open(
                Some(uri),
                "textDocument.version must be a number".to_string(),
                notifications,
            );
            return;
        };
        if text.len() > MAX_DOCUMENT_BYTES {
            self.reject_did_open(
                Some(uri),
                format!(
                    "document is {} bytes, exceeding the {MAX_DOCUMENT_BYTES} byte analysis limit",
                    text.len()
                ),
                notifications,
            );
            return;
        }
        let key = document_key(uri);
        if !self.docs.contains_key(&key) && self.docs.len() >= MAX_OPEN_DOCUMENTS {
            self.reject_did_open(
                Some(uri),
                format!("open document limit of {MAX_OPEN_DOCUMENTS} reached"),
                notifications,
            );
            return;
        }
        let path = uri_to_path(uri);
        self.docs.insert(
            key,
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

    fn reject_did_change(
        &mut self,
        key: &str,
        uri: &str,
        message: String,
        notifications: &mut Vec<Value>,
    ) {
        if let Some(document) = self.docs.get_mut(key) {
            document.desynced = true;
        }
        let line = format!("rejected didChange for {uri}: {message}");
        eprintln!("{line}");
        push_log_message(notifications, 2, line);
        notifications.push(self.publish_diagnostics_without_version(uri));
    }

    fn on_did_change(&mut self, params: Value, notifications: &mut Vec<Value>) {
        let Some(uri) = params
            .get("textDocument")
            .and_then(|doc| doc.get("uri"))
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            let line = "rejected didChange: textDocument.uri must be a string".to_string();
            eprintln!("{line}");
            push_log_message(notifications, 2, line);
            return;
        };
        let key = document_key(&uri);
        if !self.docs.contains_key(&key) {
            let line = format!("didChange for a document that is not open: {uri}");
            eprintln!("{line}");
            push_log_message(notifications, 2, line);
            return;
        }
        let Some(version) = params
            .get("textDocument")
            .and_then(|doc| doc.get("version"))
            .and_then(Value::as_i64)
        else {
            self.reject_did_change(
                &key,
                &uri,
                "textDocument.version must be a number".to_string(),
                notifications,
            );
            return;
        };
        let Some(document) = self.docs.get(&key) else {
            return;
        };
        let current_version = document.version;
        let desynced = document.desynced;
        let mut updated = document.text.clone();
        if version <= current_version {
            self.reject_did_change(
                &key,
                &uri,
                format!(
                    "textDocument.version {version} must be greater than current version {current_version}"
                ),
                notifications,
            );
            return;
        }
        let Some(changes) = params.get("contentChanges").and_then(Value::as_array) else {
            self.reject_did_change(
                &key,
                &uri,
                "contentChanges must be an array".to_string(),
                notifications,
            );
            return;
        };
        if desynced {
            let is_full_replacement = changes
                .first()
                .is_some_and(|change| matches!(change.get("range"), None | Some(Value::Null)));
            if !is_full_replacement {
                self.reject_did_change(
                    &key,
                    &uri,
                    "document is desynchronized; a full-text change is required".to_string(),
                    notifications,
                );
                return;
            }
        }
        let mut rejection: Option<String> = None;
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
        if rejection.is_none() && updated.len() > MAX_DOCUMENT_BYTES {
            rejection = Some(format!(
                "document is {} bytes, exceeding the {MAX_DOCUMENT_BYTES} byte analysis limit",
                updated.len()
            ));
        }
        if let Some(message) = rejection {
            self.reject_did_change(&key, &uri, message, notifications);
            return;
        }
        if let Some(document) = self.docs.get_mut(&key) {
            document.text = updated;
            document.version = version;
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
            let line = "rejected didClose: textDocument.uri must be a string".to_string();
            eprintln!("{line}");
            push_log_message(notifications, 2, line);
            return;
        };
        let key = document_key(&uri);
        let Some(document) = self.docs.remove(&key) else {
            let line = format!("didClose for a document that is not open: {uri}");
            eprintln!("{line}");
            push_log_message(notifications, 2, line);
            return;
        };
        notifications.push(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {"uri": document.uri, "diagnostics": []}
        }));
    }

    fn on_did_save(&mut self, params: Value, notifications: &mut Vec<Value>) {
        let Some(uri) = params
            .get("textDocument")
            .and_then(|doc| doc.get("uri"))
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            let line = "rejected didSave: textDocument.uri must be a string".to_string();
            eprintln!("{line}");
            push_log_message(notifications, 2, line);
            return;
        };
        if self.document_by_uri(&uri).is_none() {
            let line = format!("didSave for a document that is not open: {uri}");
            eprintln!("{line}");
            push_log_message(notifications, 2, line);
            return;
        }
        notifications.push(self.publish_diagnostics(&uri));
    }

    fn ensure_no_desynchronized_documents(&self, request: &str) -> Result<(), RpcError> {
        let mut desynced: Vec<&Document> = self.docs.values().filter(|doc| doc.desynced).collect();
        desynced.sort_by(|left, right| left.uri.cmp(&right.uri));
        if let Some(document) = desynced.first() {
            return Err(RpcError::new(
                -32602,
                format!(
                    "{request}: open document is desynchronized; reopen or resend full text ({})",
                    document.uri
                ),
            ));
        }
        Ok(())
    }

    fn publish_diagnostics(&self, uri: &str) -> Value {
        self.publish_diagnostics_with_version(uri, true)
    }

    fn publish_diagnostics_without_version(&self, uri: &str) -> Value {
        self.publish_diagnostics_with_version(uri, false)
    }

    fn publish_diagnostics_with_version(&self, uri: &str, include_version: bool) -> Value {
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
        if include_version {
            if let Some(version) = document.map(|doc| doc.version) {
                params["version"] = json!(version);
            }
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
        let open_paths: HashSet<PathBuf> = self
            .docs
            .values()
            .filter_map(|document| document.path.as_deref().map(path_key))
            .collect();
        let mut open_docs: Vec<&Document> = self
            .docs
            .values()
            .filter(|document| !document.desynced)
            .collect();
        open_docs.sort_by(|left, right| left.uri.cmp(&right.uri));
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
        let (document, line0, char16) = self.doc_and_position(&params, "textDocument/hover")?;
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
        let (document, line0, char16) =
            self.doc_and_position(&params, "textDocument/definition")?;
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
        let (document, line0, char16) =
            self.doc_and_position(&params, "textDocument/references")?;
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
        let (document, line0, char16) =
            self.doc_and_position(&params, "textDocument/completion")?;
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
        let (document, line0, char16) =
            self.doc_and_position(&params, "textDocument/signatureHelp")?;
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
        let document = self.document_for_params(&params, "textDocument/documentSymbol")?;
        Ok(Some(Value::Array(document_symbols(&document.text))))
    }

    fn on_workspace_symbol(&self, params: Value) -> Result<Option<Value>, RpcError> {
        self.ensure_no_desynchronized_documents("workspace/symbol")?;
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
        let (document, line0, char16) =
            self.doc_and_position(&params, "textDocument/prepareRename")?;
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
        self.ensure_no_desynchronized_documents("textDocument/rename")?;
        let (document, line0, char16) = self.doc_and_position(&params, "textDocument/rename")?;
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
            DefinitionKind::Function | DefinitionKind::Object | DefinitionKind::Module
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
        for location in origin_locations {
            let s = char_col_to_byte(&document.text, location.line, location.column);
            let e = char_col_to_byte_after(&document.text, location.end_line, location.end_column);
            origin_edits.push(text_edit(&document.text, s, e, &new_name));
        }
        dedupe_edits(&mut origin_edits);
        if !origin_edits.is_empty() {
            changes.insert(document.uri.clone(), origin_edits);
        }

        if cross_file {
            let origin_uri = document.uri.clone();
            let origin_path = document.path.as_deref().map(path_key);
            let origin_modules = origin_module_names(&document.uri, &document.text);
            let target_kind = definition.kind;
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
                for (s, e) in
                    cross_file_rename_ranges(text, resolved_name, target_kind, &origin_modules)
                {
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
        let document = self.document_for_params(&params, "textDocument/inlayHint")?;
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
        let document = self.document_for_params(&params, "textDocument/semanticTokens/full")?;
        let tokens = semantic_tokens(&document.text);
        let data: Vec<u32> = tokens.into_iter().flatten().collect();
        Ok(Some(json!({"data": data})))
    }

    fn on_code_action(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let document = self.document_for_params(&params, "textDocument/codeAction")?;
        let source = &document.text;
        let map = ByteMap::new(source);
        let (requested_start, requested_end) = requested_range(source, &params)?;
        let context = params.get("context");
        let context_diagnostics = context
            .and_then(|ctx| ctx.get("diagnostics"))
            .and_then(Value::as_array)
            .cloned();
        let requested_kinds: Option<Vec<String>> = context
            .and_then(|ctx| ctx.get("only"))
            .and_then(Value::as_array)
            .map(|kinds| {
                kinds
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            });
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
                            map.utf16_col_byte(source, sl, sc)?,
                            map.utf16_col_byte(source, el, ec)?,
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
                        .and_then(|range| range_to_byte_range_with_map(source, &map, range).ok());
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
                            "range": range_json_with_map(source, &map, start, start),
                            "message": message,
                            "severity": 2,
                            "source": "redblue"
                        }],
                        "edit": {
                            "changes": {
                                document.uri.clone(): [{
                                    "range": range_json_with_map(source, &map, start, start),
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
                                "range": range_json_with_map(source, &map, start, end),
                                "message": message,
                                "severity": 2,
                                "source": "redblue"
                            }],
                            "edit": {
                                "changes": {
                                    document.uri.clone(): [{
                                        "range": range_json_with_map(source, &map, start, end),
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
                            "range": range_json_with_map(source, &map, start, end),
                            "message": message,
                            "severity": 1,
                            "source": "redblue"
                        }],
                        "edit": {
                            "changes": {
                                document.uri.clone(): [{
                                    "range": range_json_with_map(source, &map, start, end),
                                    "newText": suggested
                                }]
                            }
                        }
                    }));
                }
            }
        }
        if let Some(only) = requested_kinds.as_deref() {
            actions.retain(|action| {
                let kind = action.get("kind").and_then(Value::as_str).unwrap_or("");
                only.iter()
                    .any(|requested| code_action_kind_matches(requested, kind))
            });
        }
        Ok(Some(Value::Array(actions)))
    }

    fn on_formatting(&self, params: Value) -> Result<Option<Value>, RpcError> {
        let document = self.document_for_params(&params, "textDocument/formatting")?;
        let options = params.get("options");
        let insert_spaces = options
            .and_then(|opts| opts.get("insertSpaces"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let tab_size = options
            .and_then(|opts| opts.get("tabSize"))
            .and_then(Value::as_u64)
            .map(|size| size.clamp(1, 64) as usize)
            .unwrap_or(4);
        let mut engine = formatter::Formatter::new();
        engine.set_indentation(insert_spaces, tab_size);
        let formatted = match engine.format(&document.text) {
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
        let (document, line0, char16) =
            self.doc_and_position(&params, "textDocument/prepareCallHierarchy")?;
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
        self.ensure_no_desynchronized_documents("callHierarchy/incomingCalls")?;
        let item = params.get("item").cloned().unwrap_or(Value::Null);
        if let Some(uri) = item.get("uri").and_then(Value::as_str) {
            if let Some(document) = self.document_by_uri(uri) {
                document.require_synchronized("callHierarchy/incomingCalls")?;
            }
        }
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
        self.ensure_no_desynchronized_documents("callHierarchy/outgoingCalls")?;
        let item = params.get("item").cloned().unwrap_or(Value::Null);
        let Some(uri) = item.get("uri").and_then(Value::as_str).map(str::to_string) else {
            return Ok(Some(json!([])));
        };
        let text = match self.document_by_uri(&uri) {
            Some(document) => {
                document.require_synchronized("callHierarchy/outgoingCalls")?;
                document.text.clone()
            }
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

    fn document_for_params(&self, params: &Value, request: &str) -> Result<&Document, RpcError> {
        let uri = params
            .get("textDocument")
            .and_then(|doc| doc.get("uri"))
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(-32602, "missing textDocument.uri"))?;
        let document = self
            .document_by_uri(uri)
            .ok_or_else(|| RpcError::new(-32602, format!("document is not open: {uri}")))?;
        document.require_synchronized(request)?;
        Ok(document)
    }

    fn doc_and_position(
        &self,
        params: &Value,
        request: &str,
    ) -> Result<(&Document, usize, usize), RpcError> {
        let uri = params
            .get("textDocument")
            .and_then(|doc| doc.get("uri"))
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(-32602, "missing textDocument.uri"))?;
        let document = self
            .document_by_uri(uri)
            .ok_or_else(|| RpcError::new(-32602, format!("document is not open: {uri}")))?;
        document.require_synchronized(request)?;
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

    fn utf16_col_byte(&self, text: &str, line0: usize, utf16_col: usize) -> Option<usize> {
        let (start, end) = self.bounds(line0)?;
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
    ByteMap::new(text).utf16_col_byte(text, line0, utf16_col)
}

fn range_to_byte_range(text: &str, range: &Value) -> Result<(usize, usize), String> {
    let map = ByteMap::new(text);
    range_to_byte_range_with_map(text, &map, range)
}

fn range_to_byte_range_with_map(
    text: &str,
    map: &ByteMap,
    range: &Value,
) -> Result<(usize, usize), String> {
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
    let start_byte = map
        .utf16_col_byte(text, start_line, start_char)
        .ok_or_else(|| {
            format!("range start position {start_line}:{start_char} is out of bounds")
        })?;
    let end_byte = map
        .utf16_col_byte(text, end_line, end_char)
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

fn origin_module_names(uri: &str, text: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    if let Some(path) = uri_to_path(uri) {
        if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
            if !stem.is_empty() {
                names.insert(stem.to_string());
            }
        }
    }
    if let Ok(tokens) = Lexer::tokenize(text) {
        for (index, token) in tokens.iter().enumerate() {
            if !matches!(token.kind, TokenKind::Module) {
                continue;
            }
            if let Some(next) = next_significant(&tokens, index + 1) {
                if let TokenKind::Identifier(name) = &tokens[next].kind {
                    names.insert(name.clone());
                }
            }
        }
    }
    names
}

fn import_statement_indices(tokens: &[Token]) -> HashSet<usize> {
    let mut indices = HashSet::new();
    let mut index = 0usize;
    while index < tokens.len() {
        if matches!(tokens[index].kind, TokenKind::Import) {
            while index < tokens.len()
                && !matches!(tokens[index].kind, TokenKind::Newline | TokenKind::Eof)
            {
                indices.insert(index);
                index += 1;
            }
        }
        index += 1;
    }
    indices
}

fn imported_origin_bindings(
    tokens: &[Token],
    origin_modules: &HashSet<String>,
) -> (bool, HashSet<String>) {
    let mut imports_origin = false;
    let mut aliases = HashSet::new();
    let mut index = 0usize;
    while index < tokens.len() {
        if !matches!(tokens[index].kind, TokenKind::Import) {
            index += 1;
            continue;
        }
        index += 1;
        while index < tokens.len() {
            match &tokens[index].kind {
                TokenKind::Newline | TokenKind::Eof => break,
                TokenKind::Comma => index += 1,
                TokenKind::Identifier(source) => {
                    let source = source.clone();
                    index += 1;
                    let mut alias = None;
                    if matches!(
                        tokens.get(index).map(|token| &token.kind),
                        Some(TokenKind::As | TokenKind::To)
                    ) {
                        index += 1;
                        if let Some(TokenKind::Identifier(name)) =
                            tokens.get(index).map(|token| &token.kind)
                        {
                            alias = Some(name.clone());
                            index += 1;
                        }
                    }
                    if origin_modules.contains(&source) {
                        imports_origin = true;
                        aliases.insert(source);
                        if let Some(alias) = alias {
                            aliases.insert(alias);
                        }
                    }
                }
                _ => index += 1,
            }
        }
    }
    (imports_origin, aliases)
}

fn file_declares_name(text: &str, tokens: &[Token], name: &str) -> bool {
    if function_declarations(text, tokens)
        .iter()
        .any(|decl| decl.name == name || decl.params.iter().any(|param| param == name))
    {
        return true;
    }
    for (index, token) in tokens.iter().enumerate() {
        let after = match token.kind {
            TokenKind::Set
            | TokenKind::Constant
            | TokenKind::Object
            | TokenKind::Module
            | TokenKind::Catch => Some(index + 1),
            TokenKind::For => {
                if matches!(
                    tokens.get(index + 1).map(|token| &token.kind),
                    Some(TokenKind::Each)
                ) {
                    Some(index + 2)
                } else {
                    Some(index + 1)
                }
            }
            _ => None,
        };
        let Some(after) = after else { continue };
        if let Some(position) = next_significant(tokens, after) {
            if let TokenKind::Identifier(identifier) = &tokens[position].kind {
                if identifier == name {
                    return true;
                }
            }
        }
    }
    false
}

fn is_import_binding_at(
    tokens: &[Token],
    index: usize,
    aliases: &HashSet<String>,
    kind: Option<Option<DefinitionKind>>,
) -> bool {
    let TokenKind::Identifier(name) = &tokens[index].kind else {
        return false;
    };
    if !aliases.contains(name) {
        return false;
    }
    matches!(kind, Some(Some(DefinitionKind::Import)))
}

fn cross_file_rename_ranges(
    text: &str,
    name: &str,
    target_kind: DefinitionKind,
    origin_modules: &HashSet<String>,
) -> Vec<(usize, usize)> {
    if origin_modules.is_empty() {
        return Vec::new();
    }
    let Ok(tokens) = Lexer::tokenize(text) else {
        return Vec::new();
    };
    let (imports_origin, aliases) = imported_origin_bindings(&tokens, origin_modules);
    if !imports_origin {
        return Vec::new();
    }
    let map = ByteMap::new(text);
    let import_tokens = import_statement_indices(&tokens);
    let declares_name = file_declares_name(text, &tokens, name);
    // Analyze the file at most once, on the first candidate occurrence, so a
    // large file cannot trigger a full front-end analysis per token.
    let mut definition_kinds: Option<Result<Vec<Option<DefinitionKind>>, String>> = None;
    let mut kind_at = |index: usize| -> Option<Option<DefinitionKind>> {
        match definition_kinds.get_or_insert_with(|| lsp::token_definition_kinds(text)) {
            Ok(kinds) => Some(kinds.get(index).copied().flatten()),
            Err(_) => None,
        }
    };
    let mut ranges = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let TokenKind::Identifier(identifier) = &token.kind else {
            continue;
        };
        if identifier != name || import_tokens.contains(&index) {
            continue;
        }
        let previous = previous_significant(&tokens, index);
        let preceded_by_dot = previous
            .map(|prev| matches!(tokens[prev].kind, TokenKind::Dot))
            .unwrap_or(false);
        if preceded_by_dot {
            let Some(dot) = previous else { continue };
            let Some(receiver) = previous_significant(&tokens, dot) else {
                continue;
            };
            if is_import_binding_at(&tokens, receiver, &aliases, kind_at(receiver)) {
                let start = map.token_start(text, token);
                let end = map.token_end(text, token);
                if start < end && end <= text.len() {
                    ranges.push((start, end));
                }
            }
            continue;
        }
        if declares_name {
            continue;
        }
        let allowed = match target_kind {
            DefinitionKind::Function => call_follows(&tokens, &map, index),
            DefinitionKind::Object | DefinitionKind::Module => {
                call_follows(&tokens, &map, index)
                    || next_significant(&tokens, index + 1)
                        .is_some_and(|next| matches!(tokens[next].kind, TokenKind::Dot))
            }
            _ => false,
        };
        if !allowed {
            continue;
        }
        let start = map.token_start(text, token);
        let end = map.token_end(text, token);
        if start >= end || end > text.len() {
            continue;
        }
        if matches!(kind_at(index), Some(None)) {
            ranges.push((start, end));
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
    let mut diagnostics = Vec::new();
    if document.desynced {
        diagnostics.push(json!({
            "range": {
                "start": {"line": 0, "character": 0},
                "end": {"line": 0, "character": 0}
            },
            "severity": 1,
            "source": "redblue",
            "message": "Document is desynchronized after a rejected change; reopen or resend full text to resynchronize."
        }));
        return diagnostics;
    }
    if document.text.len() > MAX_DOCUMENT_BYTES {
        return diagnostics;
    }
    let semantic = if let Some(path) = &document.path {
        let root = path.parent().unwrap_or_else(|| Path::new("."));
        lsp::diagnostics_in(&document.text, root)
    } else {
        lsp::diagnostics(&document.text)
    };
    // Build the line-index map once for the whole publish. Serializing each
    // diagnostic against a fresh map (or rescanning the document prefix per
    // endpoint) turns diagnostics on a large document into quadratic work.
    let map = ByteMap::new(&document.text);
    diagnostics.extend(
        semantic
            .iter()
            .map(|diagnostic| diagnostic_json(&document.text, &map, diagnostic)),
    );
    diagnostics
}

fn diagnostic_json(text: &str, map: &ByteMap, diagnostic: &Diagnostic) -> Value {
    let line0 = diagnostic.line.saturating_sub(1);
    let Some((line_start, line_end)) = map.bounds(line0) else {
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
    let mut start = map
        .char_col_byte(text, diagnostic.line, diagnostic.column.max(1))
        .max(line_start);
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
        "range": range_json_with_map(text, map, start, end),
        "severity": severity_number(diagnostic.severity),
        "source": "redblue",
        "message": diagnostic.message
    })
}

fn range_json_with_map(text: &str, map: &ByteMap, start: usize, end: usize) -> Value {
    let start = start.min(text.len());
    let end = end.max(start).min(text.len());
    let (sl, sc) = map.lsp_position(text, start);
    let (el, ec) = map.lsp_position(text, end);
    json!({
        "start": {"line": sl, "character": sc},
        "end": {"line": el, "character": ec}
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
    let after_dot = previous_significant(tokens, index)
        .map(|prev| matches!(tokens[prev].kind, TokenKind::Dot))
        .unwrap_or(false);
    if let Some(kind) = definition_kind {
        if !matches!(kind, DefinitionKind::Builtin) {
            if after_dot {
                return if call_follows(tokens, map, index) {
                    4
                } else {
                    5
                };
            }
            return match kind {
                DefinitionKind::Parameter => 2,
                DefinitionKind::Function => 3,
                DefinitionKind::Object | DefinitionKind::Module => 11,
                _ => 1,
            };
        }
    }
    if after_dot {
        return if call_follows(tokens, map, index) {
            4
        } else {
            5
        };
    }
    if is_builtin_name(name)
        || matches!(definition_kind, Some(DefinitionKind::Builtin))
        || call_follows(tokens, map, index)
    {
        return 3;
    }
    1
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

/// Whether a requested LSP `CodeActionKind` accepts `kind`.
///
/// Code action kinds are hierarchical with `.` separators: requesting
/// `"quickfix"` matches `"quickfix"` and `"quickfix.foo"`, but not
/// `"refactor"`.
fn code_action_kind_matches(requested: &str, kind: &str) -> bool {
    kind == requested
        || (kind.starts_with(requested) && kind.as_bytes().get(requested.len()) == Some(&b'.'))
}

/// Resolves `path` to a stable document key even before the file exists.
///
/// `fs::canonicalize` fails for a not-yet-saved document, so canonicalize the
/// nearest existing ancestor and append the missing components lexically
/// (collapsing `.` and `..`). Once the file appears, canonicalizing the whole
/// path yields the same key, so an open document is not lost.
fn path_key(path: &Path) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(path) {
        return canonical;
    }
    let components: Vec<Component<'_>> = path.components().collect();
    let mut root_end = 0;
    while root_end < components.len()
        && matches!(
            components[root_end],
            Component::Prefix(_) | Component::RootDir
        )
    {
        root_end += 1;
    }
    let root: PathBuf = components[..root_end].iter().collect();
    let rest = &components[root_end..];
    for depth in (0..=rest.len()).rev() {
        let mut probe = if root.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            root.clone()
        };
        for component in &rest[..depth] {
            probe.push(component.as_os_str());
        }
        let Ok(resolved) = fs::canonicalize(&probe) else {
            continue;
        };
        return append_missing_components(resolved, &rest[depth..]);
    }
    path.to_path_buf()
}

/// Appends lexically-resolved missing path components to a canonical base.
///
/// `RootDir` resets `resolved` to the root of its existing drive/volume while
/// preserving any Windows `Prefix` (e.g. `\\?\C:\`), and `Prefix` selects that
/// drive/volume without discarding the components that follow it.
fn append_missing_components(mut resolved: PathBuf, suffix: &[Component<'_>]) -> PathBuf {
    for component in suffix {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::RootDir => {
                let mut rooted = PathBuf::new();
                for leading in resolved.components() {
                    if let Component::Prefix(part) = leading {
                        rooted.push(part.as_os_str());
                    } else {
                        break;
                    }
                }
                rooted.push(std::path::MAIN_SEPARATOR_STR);
                resolved = rooted;
            }
            Component::Prefix(part) => {
                resolved = PathBuf::from(part.as_os_str());
            }
            Component::Normal(name) => resolved.push(name),
        }
    }
    resolved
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
        let origin_modules: HashSet<String> = ["origin".to_string()].into_iter().collect();
        let source = "import origin\nobject Box\n    has value\nend\n\nto helper()\n    set value to 1\n    give back value\nend\n\nto reader(box)\n    give back box.value\nend\n";
        assert!(
            cross_file_rename_ranges(source, "value", DefinitionKind::Function, &origin_modules)
                .is_empty(),
            "the rename fallback must skip dot-properties and locally bound names"
        );
        let orphan = "say orphan\n";
        assert!(
            cross_file_rename_ranges(orphan, "orphan", DefinitionKind::Function, &origin_modules)
                .is_empty(),
            "a file that does not import the origin module must not be rewritten"
        );
        let imported = "import origin\nsay orphan()\n";
        let ranges = cross_file_rename_ranges(
            imported,
            "orphan",
            DefinitionKind::Function,
            &origin_modules,
        );
        assert_eq!(ranges.len(), 1, "imported module caller: {ranges:?}");
        assert_eq!(&imported[ranges[0].0..ranges[0].1], "orphan");

        let bare = "import origin\nsay orphan\n";
        assert!(
            cross_file_rename_ranges(bare, "orphan", DefinitionKind::Function, &origin_modules)
                .is_empty(),
            "a non-call reference must not be renamed as a function caller"
        );

        let qualified = "import origin as O\nsay O.orphan(1)\n";
        let ranges = cross_file_rename_ranges(
            qualified,
            "orphan",
            DefinitionKind::Function,
            &origin_modules,
        );
        assert_eq!(ranges.len(), 1, "qualified imported member: {ranges:?}");
        assert_eq!(&qualified[ranges[0].0..ranges[0].1], "orphan");
    }

    #[test]
    fn edge_rename_rejects_reserved_or_invalid_new_name() {
        let root = temp_workspace("rename_invalid");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let uri = "file:///virtual-rename/invalid.rbl";
        let mut notifications = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": uri,
                    "version": 1,
                    "text": "to helper()\n    give back 1\nend\nsay helper()\n"
                }
            }),
            &mut notifications,
        );
        for new_name in ["end", "not valid", ""] {
            let error = server
                .on_rename(json!({
                    "textDocument": {"uri": uri},
                    "position": {"line": 0, "character": 3},
                    "newName": new_name
                }))
                .expect_err("reserved or invalid rename names must be refused");
            assert_eq!(error.code, -32602, "{error:?}");
            assert!(
                error.message.contains("cannot rename"),
                "unexpected error message: {error:?}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_semantic_tokens_classifies_shadowed_builtin_as_variable() {
        let source = "set round to 1\nsay round\nsay abs(-1)\n";
        let tokens = Lexer::tokenize(source).expect("source tokenizes");
        let kinds = lsp::token_definition_kinds(source).expect("source analyzes");
        let map = ByteMap::new(source);
        let mut round_indices = Vec::new();
        let mut abs_index = None;
        for (index, token) in tokens.iter().enumerate() {
            if let TokenKind::Identifier(name) = &token.kind {
                if name == "round" {
                    round_indices.push(index);
                } else if name == "abs" {
                    abs_index = Some(index);
                }
            }
        }
        assert_eq!(round_indices.len(), 2, "declaration and use of round");
        for index in round_indices {
            assert_eq!(
                classify_identifier(&tokens, &map, index, kinds.get(index).copied().flatten()),
                1,
                "a local variable shadowing a builtin must be classified as a variable"
            );
        }
        let abs_index = abs_index.expect("abs token");
        assert_eq!(
            classify_identifier(
                &tokens,
                &map,
                abs_index,
                kinds.get(abs_index).copied().flatten()
            ),
            3,
            "an unshadowed builtin call remains a function"
        );
    }

    #[test]
    fn edge_handle_responds_to_non_object_and_batch_messages() {
        let root = temp_workspace("jsonrpc_invalid");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        for message in [
            json!("hello"),
            json!(42),
            json!([{"jsonrpc": "2.0", "id": 1, "method": "shutdown"}]),
        ] {
            let outcome = server.handle(message.clone());
            let response = outcome
                .response
                .unwrap_or_else(|| panic!("missing response for {message}"));
            assert_eq!(response["id"], Value::Null, "{response}");
            assert_eq!(response["error"]["code"], -32600, "{response}");
        }
        let missing_method = server.handle(json!({"jsonrpc": "2.0"}));
        let response = missing_method.response.expect("invalid request response");
        assert_eq!(response["id"], Value::Null, "{response}");
        assert_eq!(response["error"]["code"], -32600, "{response}");

        let id_missing_method = server.handle(json!({"jsonrpc": "2.0", "id": 7}));
        let response = id_missing_method
            .response
            .expect("invalid request response");
        assert_eq!(response["id"], 7, "{response}");
        assert_eq!(response["error"]["code"], -32600, "{response}");
        let _ = fs::remove_dir_all(&root);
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

    #[test]
    fn edge_did_change_rejects_missing_or_non_array_content_changes() {
        let root = temp_workspace("did_change_malformed");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let uri = "file:///virtual-did-change/malformed.rbl";
        let mut opened = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": uri,
                    "version": 1,
                    "text": "set value to 1\nsay value\n"
                }
            }),
            &mut opened,
        );
        for change in [
            json!({"textDocument": {"uri": uri, "version": 2}}),
            json!({"textDocument": {"uri": uri, "version": 3}, "contentChanges": "nope"}),
            json!({"textDocument": {"uri": uri, "version": 4}, "contentChanges": null}),
        ] {
            let mut notifications = Vec::new();
            server.on_did_change(change, &mut notifications);
            assert!(
                notifications.iter().any(|message| {
                    message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                        && message["params"]["message"]
                            .as_str()
                            .unwrap_or("")
                            .contains("contentChanges")
                }),
                "malformed didChange must be logged: {notifications:?}"
            );
            let diagnostics = notifications
                .iter()
                .find(|message| {
                    message.get("method").and_then(Value::as_str)
                        == Some("textDocument/publishDiagnostics")
                })
                .expect("unchanged diagnostics are published without a version");
            assert!(
                diagnostics["params"].get("version").is_none(),
                "a rejected change must not claim the old document version: {diagnostics}"
            );
            let document = server.document_by_uri(uri).expect("document survives");
            assert_eq!(document.text, "set value to 1\nsay value\n");
            assert_eq!(document.version, 1, "version must not advance on rejection");
            assert!(document.desynced);
        }

        let mut resync = Vec::new();
        server.on_did_change(
            json!({
                "textDocument": {"uri": uri, "version": 5},
                "contentChanges": [{"range": null, "text": "say 2\n"}]
            }),
            &mut resync,
        );
        let document = server
            .document_by_uri(uri)
            .expect("document survives resync");
        assert_eq!(document.text, "say 2\n");
        assert_eq!(document.version, 5);
        assert!(!document.desynced);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_did_change_rejects_missing_or_non_integer_version() {
        let root = temp_workspace("did_change_version");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let uri = "file:///virtual-did-change/version.rbl";
        let mut opened = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": uri,
                    "version": 1,
                    "text": "set value to 1\nsay value\n"
                }
            }),
            &mut opened,
        );
        for change in [
            json!({
                "textDocument": {"uri": uri},
                "contentChanges": [{"range": null, "text": "say 2\n"}]
            }),
            json!({
                "textDocument": {"uri": uri, "version": "2"},
                "contentChanges": [{"range": null, "text": "say 2\n"}]
            }),
        ] {
            let mut notifications = Vec::new();
            server.on_did_change(change, &mut notifications);
            assert!(
                notifications.iter().any(|message| {
                    message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                        && message["params"]["message"]
                            .as_str()
                            .unwrap_or("")
                            .contains("version")
                }),
                "a didChange without an integer version must be logged: {notifications:?}"
            );
            let diagnostics = notifications
                .iter()
                .find(|message| {
                    message.get("method").and_then(Value::as_str)
                        == Some("textDocument/publishDiagnostics")
                })
                .expect("rejected version must publish diagnostics without a version");
            assert!(diagnostics["params"].get("version").is_none());
            let document = server.document_by_uri(uri).expect("document survives");
            assert_eq!(document.text, "set value to 1\nsay value\n");
            assert_eq!(document.version, 1);
            assert!(document.desynced);
        }

        let mut resync = Vec::new();
        server.on_did_change(
            json!({
                "textDocument": {"uri": uri, "version": 3},
                "contentChanges": [{"range": null, "text": "say 3\n"}]
            }),
            &mut resync,
        );
        let document = server
            .document_by_uri(uri)
            .expect("document survives resync");
        assert_eq!(document.text, "say 3\n");
        assert_eq!(document.version, 3);
        assert!(!document.desynced);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_did_open_rejection_marks_existing_document_desynced() {
        let root = temp_workspace("did_open_existing_reject");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let uri = "file:///virtual-did-open/existing-rejected.rbl";
        let mut opened = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": uri,
                    "version": 1,
                    "text": "say 1\n"
                }
            }),
            &mut opened,
        );
        let oversized = "say 1\n".repeat(MAX_DOCUMENT_BYTES / 6 + 2);
        assert!(oversized.len() > MAX_DOCUMENT_BYTES);
        let mut rejected = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": uri,
                    "version": 2,
                    "text": oversized
                }
            }),
            &mut rejected,
        );
        assert!(
            rejected.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("analysis limit")
            }),
            "oversized replacement didOpen must be logged: {rejected:?}"
        );
        let diagnostics = rejected
            .iter()
            .find(|message| {
                message.get("method").and_then(Value::as_str)
                    == Some("textDocument/publishDiagnostics")
            })
            .expect("a rejected replacement must publish unversioned diagnostics");
        assert!(diagnostics["params"].get("version").is_none());
        let existing = server.document_by_uri(uri).expect("document survives");
        assert_eq!(existing.text, "say 1\n");
        assert_eq!(existing.version, 1);
        assert!(existing.desynced);

        let mut incremental = Vec::new();
        server.on_did_change(
            json!({
                "textDocument": {"uri": uri, "version": 2},
                "contentChanges": [{
                    "range": {
                        "start": {"line": 0, "character": 4},
                        "end": {"line": 0, "character": 5}
                    },
                    "text": "2"
                }]
            }),
            &mut incremental,
        );
        assert!(
            incremental.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("desynchronized")
            }),
            "incremental changes after a rejected didOpen must be refused: {incremental:?}"
        );
        let existing = server.document_by_uri(uri).expect("document survives");
        assert_eq!(existing.text, "say 1\n");

        let mut resync = Vec::new();
        server.on_did_change(
            json!({
                "textDocument": {"uri": uri, "version": 3},
                "contentChanges": [{"range": null, "text": "say 2\n"}]
            }),
            &mut resync,
        );
        let existing = server
            .document_by_uri(uri)
            .expect("document survives resync");
        assert_eq!(existing.text, "say 2\n");
        assert_eq!(existing.version, 3);
        assert!(!existing.desynced);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_did_open_caps_document_size_and_open_document_count() {
        let root = temp_workspace("did_open_caps");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let oversized = "say 1\n".repeat(MAX_DOCUMENT_BYTES / 6 + 2);
        assert!(oversized.len() > MAX_DOCUMENT_BYTES);
        let oversized_uri = "file:///virtual-did-open/oversized.rbl";
        let mut oversized_notifications = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": oversized_uri,
                    "version": 1,
                    "text": oversized
                }
            }),
            &mut oversized_notifications,
        );
        assert!(
            oversized_notifications.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("analysis limit")
            }),
            "oversized didOpen must log the limit: {oversized_notifications:?}"
        );
        assert!(server.document_by_uri(oversized_uri).is_none());

        for index in 0..MAX_OPEN_DOCUMENTS {
            let uri = format!("file:///virtual-did-open/cap-{index}.rbl");
            server.docs.insert(
                document_key(&uri),
                Document {
                    uri,
                    text: "say 1\n".to_string(),
                    version: 1,
                    path: None,
                    desynced: false,
                },
            );
        }
        let extra_uri = "file:///virtual-did-open/extra.rbl";
        let mut extra_notifications = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": extra_uri,
                    "version": 1,
                    "text": "say 1\n"
                }
            }),
            &mut extra_notifications,
        );
        assert!(
            extra_notifications.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("open document limit")
            }),
            "the open document cap must be logged: {extra_notifications:?}"
        );
        assert!(server.document_by_uri(extra_uri).is_none());

        let existing_uri = "file:///virtual-did-open/cap-0.rbl";
        let mut replace_notifications = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": existing_uri,
                    "version": 2,
                    "text": "say 2\n"
                }
            }),
            &mut replace_notifications,
        );
        let existing = server
            .document_by_uri(existing_uri)
            .expect("replacing an existing document at the cap is allowed");
        assert_eq!(existing.text, "say 2\n");
        assert_eq!(existing.version, 2);

        let mut change_notifications = Vec::new();
        server.on_did_change(
            json!({
                "textDocument": {"uri": existing_uri, "version": 3},
                "contentChanges": [{"range": null, "text": oversized}]
            }),
            &mut change_notifications,
        );
        assert!(
            change_notifications.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("analysis limit")
            }),
            "oversized didChange growth must be logged: {change_notifications:?}"
        );
        let existing = server
            .document_by_uri(existing_uri)
            .expect("document survives");
        assert_eq!(existing.text, "say 2\n");
        assert_eq!(existing.version, 2);
        assert!(existing.desynced);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_deeply_nested_document_is_diagnosed_without_overflow() {
        let root = temp_workspace("deeply_nested");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let depth = 500;
        let source = format!("say {}1{}\n", "(".repeat(depth), ")".repeat(depth));
        let uri = format!("file://{}", root.join("nested.rbl").display());
        let mut notifications = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": uri.as_str(),
                    "version": 1,
                    "text": source.as_str()
                }
            }),
            &mut notifications,
        );
        let document = server
            .document_by_uri(&uri)
            .expect("the deeply nested document must open");
        let diagnostics = document_diagnostics(document);
        assert!(
            !diagnostics.is_empty(),
            "nesting beyond the parser depth guard must return a diagnostic, not overflow"
        );
        let published = notifications
            .iter()
            .find(|message| {
                message.get("method").and_then(Value::as_str)
                    == Some("textDocument/publishDiagnostics")
            })
            .expect("didOpen must publish diagnostics for the nested document");
        assert!(
            !published["params"]["diagnostics"]
                .as_array()
                .expect("diagnostics is an array")
                .is_empty(),
            "the server publish path must report the nested document diagnostic"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_did_open_rejects_missing_text_document_and_non_string_uri() {
        let root = temp_workspace("did_open_shapes");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let valid_uri = "file:///virtual-did-open/shapes-valid.rbl";
        let mut opened = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": valid_uri,
                    "version": 1,
                    "text": "say 1\n"
                }
            }),
            &mut opened,
        );
        let mut missing = Vec::new();
        server.on_did_open(json!({}), &mut missing);
        assert!(
            missing.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("textDocument must be an object")
            }),
            "a didOpen without textDocument must be logged: {missing:?}"
        );
        let mut wrong_type = Vec::new();
        server.on_did_open(json!({"textDocument": "nope"}), &mut wrong_type);
        assert!(
            wrong_type.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("textDocument must be an object")
            }),
            "a non-object textDocument must be logged: {wrong_type:?}"
        );
        let mut non_string_uri = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": 42,
                    "version": 1,
                    "text": "say 2\n"
                }
            }),
            &mut non_string_uri,
        );
        assert!(
            non_string_uri.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("textDocument.uri must be a string")
            }),
            "a non-string uri must be logged: {non_string_uri:?}"
        );
        assert_eq!(
            server.docs.len(),
            1,
            "malformed didOpen shapes must not insert documents"
        );
        let existing = server
            .document_by_uri(valid_uri)
            .expect("the earlier document survives");
        assert_eq!(existing.text, "say 1\n");
        assert!(!existing.desynced);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_did_change_rejects_non_increasing_version() {
        let root = temp_workspace("did_change_version_order");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let uri = "file:///virtual-did-change/version-order.rbl";
        let mut opened = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": uri,
                    "version": 5,
                    "text": "say 1\n"
                }
            }),
            &mut opened,
        );
        for stale_version in [5, 4] {
            let mut notifications = Vec::new();
            server.on_did_change(
                json!({
                    "textDocument": {"uri": uri, "version": stale_version},
                    "contentChanges": [{"range": null, "text": "say 2\n"}]
                }),
                &mut notifications,
            );
            assert!(
                notifications.iter().any(|message| {
                    message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                        && message["params"]["message"]
                            .as_str()
                            .unwrap_or("")
                            .contains("must be greater than current version")
                }),
                "a non-increasing version must be logged: {notifications:?}"
            );
            let diagnostics = notifications
                .iter()
                .find(|message| {
                    message.get("method").and_then(Value::as_str)
                        == Some("textDocument/publishDiagnostics")
                })
                .expect("rejected version must publish diagnostics");
            assert!(diagnostics["params"].get("version").is_none());
            let document = server.document_by_uri(uri).expect("document survives");
            assert_eq!(document.text, "say 1\n");
            assert_eq!(document.version, 5);
            assert!(document.desynced);
        }
        let mut resync = Vec::new();
        server.on_did_change(
            json!({
                "textDocument": {"uri": uri, "version": 6},
                "contentChanges": [{"range": null, "text": "say 3\n"}]
            }),
            &mut resync,
        );
        let document = server
            .document_by_uri(uri)
            .expect("document survives resync");
        assert_eq!(document.text, "say 3\n");
        assert_eq!(document.version, 6);
        assert!(!document.desynced);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_desynced_document_rejects_content_requests_until_resync() {
        let root = temp_workspace("desync_requests");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let uri = "file:///virtual-desync/requests.rbl";
        let initialize = server.handle(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        }));
        assert!(initialize.response.is_some());
        server.handle(json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        }));
        let opened = server.handle(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": uri,
                    "version": 1,
                    "text": "set value to 1\nsay value\n"
                }
            }
        }));
        assert!(opened.response.is_none());

        let rejected = server.handle(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": {"uri": uri, "version": 2},
                "contentChanges": [{
                    "range": {
                        "start": {"line": 99, "character": 0},
                        "end": {"line": 99, "character": 1}
                    },
                    "text": "corrupted"
                }]
            }
        }));
        let published = rejected
            .notifications
            .iter()
            .find(|message| {
                message.get("method").and_then(Value::as_str)
                    == Some("textDocument/publishDiagnostics")
            })
            .expect("rejected change publishes diagnostics");
        assert!(
            published["params"]["diagnostics"]
                .as_array()
                .expect("diagnostics array")
                .iter()
                .any(|diagnostic| diagnostic["message"]
                    .as_str()
                    .unwrap_or("")
                    .contains("desynchronized")),
            "the document itself must carry the desync diagnostic: {published}"
        );

        let requests = [
            (
                "textDocument/hover",
                json!({
                    "textDocument": {"uri": uri},
                    "position": {"line": 0, "character": 4}
                }),
            ),
            (
                "textDocument/formatting",
                json!({"textDocument": {"uri": uri}, "options": {"tabSize": 4, "insertSpaces": true}}),
            ),
            (
                "textDocument/documentSymbol",
                json!({"textDocument": {"uri": uri}}),
            ),
            (
                "textDocument/rename",
                json!({
                    "textDocument": {"uri": uri},
                    "position": {"line": 0, "character": 4},
                    "newName": "total"
                }),
            ),
            (
                "textDocument/codeAction",
                json!({
                    "textDocument": {"uri": uri},
                    "range": {
                        "start": {"line": 0, "character": 0},
                        "end": {"line": 0, "character": 9}
                    },
                    "context": {}
                }),
            ),
        ];
        for (index, (method, params)) in requests.into_iter().enumerate() {
            let outcome = server.handle(json!({
                "jsonrpc": "2.0",
                "id": 10 + index,
                "method": method,
                "params": params
            }));
            let response = outcome
                .response
                .unwrap_or_else(|| panic!("missing response for {method}"));
            assert_eq!(
                response["error"]["code"], -32602,
                "{method} must be rejected while desynchronized: {response}"
            );
            let message = response["error"]["message"].as_str().unwrap_or("");
            assert!(
                message.contains(method) && message.contains("desynchronized"),
                "the rejection must name the request and state: {response}"
            );
            assert!(
                response.get("result").is_none(),
                "no stale edits may be returned for {method}: {response}"
            );
        }

        let resync = server.handle(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": {"uri": uri, "version": 3},
                "contentChanges": [{"range": null, "text": "set total to 2\nsay total\n"}]
            }
        }));
        let published = resync
            .notifications
            .iter()
            .find(|message| {
                message.get("method").and_then(Value::as_str)
                    == Some("textDocument/publishDiagnostics")
            })
            .expect("resync publishes diagnostics");
        assert_eq!(published["params"]["version"], 3);
        let symbols = server.handle(json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "textDocument/documentSymbol",
            "params": {"textDocument": {"uri": uri}}
        }));
        let response = symbols
            .response
            .expect("documentSymbol response after resync");
        assert!(response.get("error").is_none(), "{response}");
        let names: Vec<&str> = response["result"]
            .as_array()
            .expect("symbols array")
            .iter()
            .filter_map(|symbol| symbol["name"].as_str())
            .collect();
        assert_eq!(names, vec!["total"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_did_change_logs_missing_uri_and_unknown_document() {
        let root = temp_workspace("did_change_unknown");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let uri = "file:///virtual-did-change/known.rbl";
        let mut opened = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": uri,
                    "version": 1,
                    "text": "say 1\n"
                }
            }),
            &mut opened,
        );

        let mut missing_uri = Vec::new();
        server.on_did_change(
            json!({
                "textDocument": {"version": 2},
                "contentChanges": [{"range": null, "text": "say 2\n"}]
            }),
            &mut missing_uri,
        );
        assert!(
            missing_uri.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("textDocument.uri must be a string")
            }),
            "a didChange without a uri must be logged: {missing_uri:?}"
        );

        let mut non_string_uri = Vec::new();
        server.on_did_change(
            json!({
                "textDocument": {"uri": 7, "version": 2},
                "contentChanges": [{"range": null, "text": "say 2\n"}]
            }),
            &mut non_string_uri,
        );
        assert!(
            non_string_uri.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("textDocument.uri must be a string")
            }),
            "a didChange with a non-string uri must be logged: {non_string_uri:?}"
        );

        let unknown_uri = "file:///virtual-did-change/unknown.rbl";
        let mut unknown = Vec::new();
        server.on_did_change(
            json!({
                "textDocument": {"uri": unknown_uri, "version": 2},
                "contentChanges": [{"range": null, "text": "say 2\n"}]
            }),
            &mut unknown,
        );
        assert!(
            unknown.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains(&format!(
                            "didChange for a document that is not open: {unknown_uri}"
                        ))
            }),
            "a didChange for an unknown uri must be logged: {unknown:?}"
        );
        assert!(
            unknown
                .iter()
                .all(|message| message.get("method").and_then(Value::as_str)
                    != Some("textDocument/publishDiagnostics")),
            "an unknown URI must not receive diagnostics: {unknown:?}"
        );

        let document = server
            .document_by_uri(uri)
            .expect("known document survives");
        assert_eq!(document.text, "say 1\n");
        assert_eq!(document.version, 1);
        assert!(!document.desynced);
        assert!(server.document_by_uri(unknown_uri).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_did_save_logs_unopened_document_and_republishes_open_document() {
        let root = temp_workspace("did_save");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let uri = "file:///virtual-did-save/open.rbl";
        let unopened_uri = "file:///virtual-did-save/closed.rbl";
        let mut opened = Vec::new();
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": uri,
                    "version": 4,
                    "text": "set value to 1\nsay value\n"
                }
            }),
            &mut opened,
        );

        let mut saved = Vec::new();
        server.on_did_save(json!({"textDocument": {"uri": uri}}), &mut saved);
        let published = saved
            .iter()
            .find(|message| {
                message.get("method").and_then(Value::as_str)
                    == Some("textDocument/publishDiagnostics")
            })
            .expect("didSave on an open document publishes diagnostics");
        assert_eq!(published["params"]["uri"], uri);
        assert_eq!(published["params"]["version"], 4);

        let mut unopened = Vec::new();
        server.on_did_save(
            json!({"textDocument": {"uri": unopened_uri}}),
            &mut unopened,
        );
        assert!(
            unopened.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains(&format!(
                            "didSave for a document that is not open: {unopened_uri}"
                        ))
            }),
            "didSave for an unopened document must be logged: {unopened:?}"
        );
        assert!(
            unopened
                .iter()
                .all(|message| message.get("method").and_then(Value::as_str)
                    != Some("textDocument/publishDiagnostics")),
            "didSave for an unopened document must not publish diagnostics: {unopened:?}"
        );

        let mut malformed = Vec::new();
        server.on_did_save(json!({"textDocument": {"uri": 9}}), &mut malformed);
        assert!(
            malformed.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("textDocument.uri must be a string")
            }),
            "malformed didSave must be logged: {malformed:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_workspace_scans_reject_when_any_open_document_is_desynchronized() {
        let root = temp_workspace("desync_scan");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let synced_uri = "file:///virtual-desync-scan/synced.rbl";
        let desynced_uri = "file:///virtual-desync-scan/desynced.rbl";
        for (uri, version, text) in [
            (
                synced_uri,
                1,
                "function work takes value\n    return value\nend\n",
            ),
            (
                desynced_uri,
                1,
                "function other takes value\n    return value\nend\n",
            ),
        ] {
            server.on_did_open(
                json!({
                    "textDocument": {
                        "uri": uri,
                        "version": version,
                        "text": text
                    }
                }),
                &mut Vec::new(),
            );
        }
        let mut rejected = Vec::new();
        server.on_did_change(
            json!({
                "textDocument": {"uri": desynced_uri, "version": 2},
                "contentChanges": [{
                    "range": {
                        "start": {"line": 99, "character": 0},
                        "end": {"line": 99, "character": 1}
                    },
                    "text": "x"
                }]
            }),
            &mut rejected,
        );
        let desynced = server
            .document_by_uri(desynced_uri)
            .expect("desynchronized document survives");
        let diagnostics = document_diagnostics(desynced);
        assert_eq!(
            diagnostics.len(),
            1,
            "a desynchronized document must publish only the desync marker, not stale analysis: {diagnostics:?}"
        );
        assert!(diagnostics[0]["message"]
            .as_str()
            .unwrap_or("")
            .contains("desynchronized"));

        let requests = [
            ("workspace/symbol", json!({"query": "work"})),
            (
                "textDocument/rename",
                json!({
                    "textDocument": {"uri": synced_uri},
                    "position": {"line": 0, "character": 9},
                    "newName": "task"
                }),
            ),
            (
                "callHierarchy/incomingCalls",
                json!({"item": {"name": "work", "uri": synced_uri, "kind": 12}}),
            ),
            (
                "callHierarchy/outgoingCalls",
                json!({"item": {"name": "work", "uri": synced_uri, "kind": 12}}),
            ),
        ];
        for (index, (method, params)) in requests.into_iter().enumerate() {
            let outcome = server.handle(json!({
                "jsonrpc": "2.0",
                "id": 100 + index,
                "method": method,
                "params": params
            }));
            let response = outcome
                .response
                .unwrap_or_else(|| panic!("missing response for {method}"));
            assert_eq!(
                response["error"]["code"], -32602,
                "{method} must fail while an open document is desynchronized: {response}"
            );
            let message = response["error"]["message"].as_str().unwrap_or("");
            assert!(
                message.contains(method) && message.contains("desynchronized"),
                "the rejection must name the request and state: {response}"
            );
            assert!(
                response.get("result").is_none(),
                "no partial workspace result may be returned for {method}: {response}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_path_key_is_stable_before_and_after_file_creation() {
        let root = temp_workspace("path_key_stable");
        let nested = root.join("nested");
        fs::create_dir_all(&nested).expect("nested directory");
        let future = nested.join("deeper").join("doc.rbl");
        let via_parent = nested
            .join("..")
            .join("nested")
            .join("deeper")
            .join("doc.rbl");
        assert!(
            fs::canonicalize(&future).is_err(),
            "the not-yet-created file must not canonicalize yet"
        );
        let before = path_key(&future);
        let before_via_parent = path_key(&via_parent);
        assert_eq!(
            before, before_via_parent,
            "lexical .. segments must resolve to the same key"
        );
        fs::create_dir_all(future.parent().expect("parent")).expect("future parent");
        fs::write(&future, "say 1\n").expect("write file");
        assert_eq!(
            before,
            path_key(&future),
            "the key must not change once the file exists"
        );
        assert_eq!(
            before,
            path_key(&via_parent),
            "the key with .. segments must stay stable after creation"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_path_key_root_component_in_missing_suffix_keeps_volume_root() {
        use std::ffi::OsStr;

        let base = temp_workspace("path_key_root_suffix");
        let canonical_base = fs::canonicalize(&base).expect("canonical workspace");
        let mut expected_root = PathBuf::new();
        for component in canonical_base.components() {
            match component {
                Component::Prefix(part) => expected_root.push(part.as_os_str()),
                Component::RootDir => {
                    expected_root.push(std::path::MAIN_SEPARATOR_STR);
                    break;
                }
                _ => break,
            }
        }
        let suffix = [
            Component::RootDir,
            Component::Normal(OsStr::new("rbl-newdir")),
            Component::Normal(OsStr::new("new.rbl")),
        ];
        let key = append_missing_components(canonical_base.clone(), &suffix);
        let expected = expected_root.join("rbl-newdir").join("new.rbl");
        assert_eq!(
            key, expected,
            "RootDir in the missing suffix must keep the canonical volume root"
        );
        assert!(
            key.starts_with(&expected_root),
            "the suffix walk must not drop the canonical prefix: {key:?}"
        );

        #[cfg(unix)]
        {
            let missing = Path::new("/rbl-path-key-missing-root-probe")
                .join(format!("pid-{}", std::process::id()))
                .join("newdir")
                .join("new.rbl");
            if !Path::new("/rbl-path-key-missing-root-probe").exists() {
                assert_eq!(
                    path_key(&missing),
                    missing,
                    "missing path under filesystem root must keep the root prefix"
                );
            }
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn edge_path_key_resolves_symlinked_ancestor_for_missing_file() {
        use std::os::unix::fs::symlink;

        let root = temp_workspace("path_key_symlink");
        let real = root.join("real");
        fs::create_dir_all(&real).expect("real directory");
        let link = root.join("link");
        symlink(&real, &link).expect("symlink");
        let missing = link.join("new-dir").join("doc.rbl");
        let before = path_key(&missing);
        let canonical_real = fs::canonicalize(&real).expect("canonical real dir");
        assert!(
            before.starts_with(&canonical_real),
            "symlinked ancestor must be canonicalized: {before:?}"
        );
        fs::create_dir_all(link.join("new-dir")).expect("new dir");
        fs::write(link.join("new-dir").join("doc.rbl"), "say 1\n").expect("write file");
        let after = path_key(&link.join("new-dir").join("doc.rbl"));
        assert_eq!(before, after, "key must stay stable across file creation");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_did_close_logs_malformed_and_unopened_without_publish() {
        let root = temp_workspace("did_close_edges");
        let mut server = server_with_root(root.clone(), WorkspaceLimits::DEFAULT);
        let mut malformed = Vec::new();
        server.on_did_close(json!({"textDocument": {"uri": 7}}), &mut malformed);
        assert!(
            malformed.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("rejected didClose: textDocument.uri must be a string")
            }),
            "malformed didClose must be logged: {malformed:?}"
        );
        assert!(
            malformed.iter().all(|message| {
                message.get("method").and_then(Value::as_str)
                    != Some("textDocument/publishDiagnostics")
            }),
            "malformed didClose must not publish diagnostics: {malformed:?}"
        );

        let unopened_uri = "file:///virtual-did-close/unopened.rbl";
        let mut unopened = Vec::new();
        server.on_did_close(
            json!({"textDocument": {"uri": unopened_uri}}),
            &mut unopened,
        );
        assert!(
            unopened.iter().any(|message| {
                message.get("method").and_then(Value::as_str) == Some("window/logMessage")
                    && message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains(&format!(
                            "didClose for a document that is not open: {unopened_uri}"
                        ))
            }),
            "didClose for an unopened document must be logged: {unopened:?}"
        );
        assert!(
            unopened.iter().all(|message| {
                message.get("method").and_then(Value::as_str)
                    != Some("textDocument/publishDiagnostics")
            }),
            "didClose for an unopened document must not publish diagnostics: {unopened:?}"
        );

        let open_uri = "file:///virtual-did-close/open.rbl";
        server.on_did_open(
            json!({
                "textDocument": {
                    "uri": open_uri,
                    "version": 1,
                    "text": "set unused to 1\n"
                }
            }),
            &mut Vec::new(),
        );
        let mut closed = Vec::new();
        server.on_did_close(json!({"textDocument": {"uri": open_uri}}), &mut closed);
        assert_eq!(closed.len(), 1, "closing an open document publishes once");
        assert_eq!(closed[0]["params"]["uri"], open_uri);
        assert_eq!(closed[0]["params"]["diagnostics"], json!([]));
        assert!(
            server.document_by_uri(open_uri).is_none(),
            "closed document must be removed"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
