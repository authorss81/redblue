//! Remote HTTPS/HTTP registry resolution, ETag caching, `--offline`/`--frozen`
//! modes, lockfile integrity verification, and lock+cache imports.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_rb")
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/remote-registry-test")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir should be creatable");
    dir
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent should be creatable");
    }
    fs::write(path, text).expect("fixture file should be writable");
}

#[derive(Debug, Clone)]
struct Request {
    method: String,
    path: String,
    if_none_match: Option<String>,
}

#[derive(Debug, Clone)]
struct Reply {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// When set, send `Content-Length: declared` but only `body` bytes, then
    /// close, to exercise a truncated download.
    declared_length: Option<usize>,
}

impl Reply {
    fn ok(body: impl Into<Vec<u8>>) -> Reply {
        Reply {
            status: 200,
            reason: "OK",
            headers: Vec::new(),
            body: body.into(),
            declared_length: None,
        }
    }

    fn with_etag(mut self, etag: &str) -> Reply {
        self.headers.push(("ETag".to_string(), etag.to_string()));
        self
    }

    fn status(status: u16, reason: &'static str) -> Reply {
        Reply {
            status,
            reason,
            headers: Vec::new(),
            body: Vec::new(),
            declared_length: None,
        }
    }
}

struct TestServer {
    url: String,
    requests: Arc<Mutex<Vec<Request>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TestServer {
    fn start<F>(handler: F) -> TestServer
    where
        F: Fn(&Request) -> Reply + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback listener");
        let addr = listener.local_addr().expect("listener address");
        listener
            .set_nonblocking(true)
            .expect("listener should become non-blocking");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(handler);
        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        if let Some(request) = read_request(&mut stream) {
                            thread_requests.lock().unwrap().push(request.clone());
                            let reply = handler(&request);
                            let _ = write_reply(&mut stream, &reply);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        TestServer {
            url: format!("http://{addr}"),
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).ok()? == 0 {
        return None;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut if_none_match = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("if-none-match") {
                if_none_match = Some(value.trim().to_string());
            }
        }
    }
    Some(Request {
        method,
        path,
        if_none_match,
    })
}

fn write_reply(stream: &mut TcpStream, reply: &Reply) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", reply.status, reply.reason);
    for (name, value) in &reply.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let length = reply.declared_length.unwrap_or(reply.body.len());
    head.push_str(&format!(
        "Content-Length: {length}\r\nConnection: close\r\n\r\n"
    ));
    stream.write_all(head.as_bytes())?;
    stream.write_all(&reply.body)?;
    stream.flush()
}

fn run_in(dir: &Path, extra_env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut command = Command::new(binary());
    command
        .args(args)
        .current_dir(dir)
        .env("RB_CACHE_DIR", dir.join("cache"))
        .env("RB_TRUSTED_KEYS", test_public_key_hex())
        .env_remove("RB_REGISTRY")
        .env_remove("REDBLUE_REGISTRY")
        .env_remove("RB_PKG_REGISTRY")
        .env_remove("REDBLUE_TRUSTED_KEYS")
        .env_remove("RB_TRUSTED_KEY")
        .env_remove("RB_PROVENANCE_KEYS");
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command.output().expect("rb should start")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

const FOO_SOURCE: &str = r#"module Foo
    to answer()
        give back 42
    end

    export all
end
"#;

const TEST_PUBLISHER: &str = "redblue-test-registry";

/// Installing a one-character typo from a remote registry must be refused by
/// probing the remote sparse index, not by reading the consumer's modules.
#[test]
fn edge_remote_typosquat_install_is_refused_against_the_remote_index() {
    let dir = scratch("remote-typosquat");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let server = TestServer::start(|request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index_json(
            "Foo",
            "1.0.0",
            "/Foo-1.0.0.rb",
            FOO_SOURCE.as_bytes(),
        )),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let typo = run_in(&dir, &[], &["install", "Fo", "--registry", &server.url]);
    assert!(
        !typo.status.success(),
        "a remote one-character typo must be refused"
    );
    let err = stderr(&typo);
    assert!(
        err.contains("typosquat") && err.contains("Fo") && err.contains("Foo"),
        "the remote refusal must name the typo and verified package, got:\n{err}"
    );
    assert!(
        !dir.join("redblue.lock").exists(),
        "a refused remote typo install must not write a lockfile"
    );
    assert!(
        !dir.join("modules").exists(),
        "a refused remote typo install must not hydrate modules"
    );
    let verified = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        verified.status.success(),
        "the exact remote package name must still install: {}",
        stderr(&verified)
    );
}

const TEST_SIGNING_SEED: [u8; 32] = [7u8; 32];
const ATTACKER_SIGNING_SEED: [u8; 32] = [9u8; 32];

fn signing_key_for(seed: [u8; 32]) -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&seed)
}

fn public_key_hex_for(key: &ed25519_dalek::SigningKey) -> String {
    hex::encode(key.verifying_key().to_bytes())
}

fn sign_payload_with(key: &ed25519_dalek::SigningKey, payload: &str) -> String {
    use ed25519_dalek::Signer;
    hex::encode(key.sign(payload.as_bytes()).to_bytes())
}

fn test_public_key_hex() -> String {
    public_key_hex_for(&signing_key_for(TEST_SIGNING_SEED))
}

fn manifest_payload(
    name: &str,
    version: &str,
    sha256: &str,
    url: &str,
    manifest: Option<&str>,
    manifest_url: Option<&str>,
    manifest_sha256: Option<&str>,
) -> String {
    let manifest_digest = manifest.map(|text| redblue::manifest::content_digest(text.as_bytes()));
    redblue::registry::provenance_payload(
        name,
        version,
        sha256,
        url,
        TEST_PUBLISHER,
        redblue::registry::ProvenanceManifest {
            sha256: manifest_sha256,
            digest: manifest_digest.as_deref(),
            url: manifest_url,
        },
    )
}

/// A valid Ed25519 provenance object for one index entry, JSON field included.
fn provenance_fields(name: &str, version: &str, url: &str, sha256: &str) -> String {
    provenance_fields_with_manifest(name, version, url, sha256, None, None, None)
}

fn provenance_fields_with_manifest(
    name: &str,
    version: &str,
    url: &str,
    sha256: &str,
    manifest: Option<&str>,
    manifest_url: Option<&str>,
    manifest_sha256: Option<&str>,
) -> String {
    let key = signing_key_for(TEST_SIGNING_SEED);
    let payload = manifest_payload(
        name,
        version,
        sha256,
        url,
        manifest,
        manifest_url,
        manifest_sha256,
    );
    format!(
        "\"provenance\":{{\"publisher\":\"{TEST_PUBLISHER}\",\"algorithm\":\"ed25519\",\"public_key\":\"{}\",\"signature\":\"{}\"}}",
        public_key_hex_for(&key),
        sign_payload_with(&key, &payload)
    )
}

fn provenance_fields_signed_by(
    key: &ed25519_dalek::SigningKey,
    name: &str,
    version: &str,
    url: &str,
    sha256: &str,
) -> String {
    let payload = manifest_payload(name, version, sha256, url, None, None, None);
    format!(
        "\"provenance\":{{\"publisher\":\"{TEST_PUBLISHER}\",\"algorithm\":\"ed25519\",\"public_key\":\"{}\",\"signature\":\"{}\"}}",
        public_key_hex_for(key),
        sign_payload_with(key, &payload)
    )
}

/// The raw Ed25519 proof parts for one index entry, signed over its canonical
/// payload, for tests that place the fields directly on the entry.
fn provenance_parts(name: &str, version: &str, url: &str, sha256: &str) -> (String, String) {
    let key = signing_key_for(TEST_SIGNING_SEED);
    let payload = manifest_payload(name, version, sha256, url, None, None, None);
    (public_key_hex_for(&key), sign_payload_with(&key, &payload))
}

fn index_json(name: &str, version: &str, artifact_url: &str, body: &[u8]) -> String {
    let digest = redblue::manifest::content_digest(body);
    let proof = provenance_fields(name, version, artifact_url, &digest);
    format!(
        "{{\"name\":\"{name}\",\"versions\":[{{\"version\":\"{version}\",\"url\":\"{artifact_url}\",\"sha256\":\"{digest}\",{proof}}}]}}"
    )
}

fn files_under(path: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = fs::read_dir(path) else {
        return files;
    };
    for entry in entries.flatten() {
        let entry_path = entry.path();
        if entry_path.is_dir() {
            files.extend(files_under(&entry_path));
        } else if entry_path.is_file() {
            files.push(entry_path);
        }
    }
    files
}

fn cache_has_bytes(dir: &Path, needle: &[u8]) -> bool {
    files_under(&dir.join("cache"))
        .iter()
        .any(|path| fs::read(path).map(|bytes| bytes == needle).unwrap_or(false))
}

fn local_registry_module(registry: &Path, name: &str, version: &str, source: &str) {
    write(
        &registry
            .join("modules")
            .join(name)
            .join(version)
            .join(format!("{name}.rb")),
        source,
    );
}

#[test]
fn edge_etag_304_reuses_cached_index() {
    let dir = scratch("etag-304");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let server = TestServer::start(|request| match request.path.as_str() {
        "/index/fo/o/foo.json" => {
            let body = index_json("Foo", "1.0.0", "/Foo-1.0.0.rb", FOO_SOURCE.as_bytes());
            match request.if_none_match.as_deref() {
                Some("\"index-v1\"") => {
                    Reply::status(304, "Not Modified").with_etag("\"index-v1\"")
                }
                _ => Reply::ok(body).with_etag("\"index-v1\""),
            }
        }
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });

    let first = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        first.status.success(),
        "first remote install failed: {}\nstdout:\n{}",
        stderr(&first),
        stdout(&first)
    );
    assert!(
        dir.join("redblue.lock").is_file(),
        "install should write a lockfile"
    );
    assert!(
        dir.join("modules/Foo/1.0.0/Foo.rb").is_file(),
        "install should hydrate the project modules directory"
    );
    assert!(
        files_under(&dir.join("cache/http")).iter().any(|path| path
            .extension()
            .and_then(|ext| ext.to_str())
            == Some("etag")
            && fs::read_to_string(path).unwrap_or_default() == "\"index-v1\""),
        "the index ETag should be cached beside the response under the cache directory"
    );
    let index_requests: Vec<Request> = server
        .requests()
        .into_iter()
        .filter(|request| request.path == "/index/fo/o/foo.json")
        .collect();
    assert_eq!(
        index_requests.len(),
        1,
        "first install should fetch the index once"
    );
    assert_eq!(index_requests[0].method, "GET");
    assert_eq!(
        index_requests[0].if_none_match, None,
        "the first index request must not send If-None-Match"
    );

    let second = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        second.status.success(),
        "second remote install should reuse the cached index via 304: {}",
        stderr(&second)
    );
    let index_requests: Vec<Request> = server
        .requests()
        .into_iter()
        .filter(|request| request.path == "/index/fo/o/foo.json")
        .collect();
    assert_eq!(
        index_requests.len(),
        2,
        "second install should ask the index once more"
    );
    assert_eq!(
        index_requests[1].if_none_match.as_deref(),
        Some("\"index-v1\""),
        "second index request must carry the cached ETag"
    );
}

#[test]
fn edge_empty_index_is_refused() {
    let dir = scratch("empty-index");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let server = TestServer::start(|request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(r#"{"name":"Foo","versions":[]}"#),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "an index with no versions must not resolve a package\nstdout:\n{}",
        stdout(&output)
    );
    let err = stderr(&output);
    assert!(
        err.contains("Foo") && (err.contains("not published") || err.contains("no version")),
        "an empty index should name the unpublished package, got:\n{err}"
    );
    assert!(!dir.join("redblue.lock").exists());
    assert!(!dir.join("modules").exists());
}

#[test]
fn edge_empty_index_body_is_a_named_json_error() {
    let dir = scratch("empty-index-body");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let server = TestServer::start(|request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(""),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(!output.status.success(), "an empty index body must fail");
    let err = stderr(&output);
    assert!(
        err.contains("Foo") && err.contains("JSON"),
        "an empty index body should be a named JSON error, got:\n{err}"
    );
    assert!(!cache_has_bytes(&dir, b""));
    assert!(!dir.join("redblue.lock").exists());
}

#[test]
fn edge_index_404_is_a_named_error() {
    let dir = scratch("index-404");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let server = TestServer::start(|_request| Reply::status(404, "Not Found"));
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(!output.status.success(), "a 404 index must fail");
    let err = stderr(&output);
    assert!(
        err.contains("Foo") && (err.contains("404") || err.contains("not found")),
        "a 404 index should be a named error naming the module, got:\n{err}"
    );
    assert!(!dir.join("redblue.lock").exists());
    assert!(!dir.join("modules").exists());
}

#[test]
fn edge_artifact_404_is_a_named_error() {
    let dir = scratch("artifact-404");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let server = TestServer::start(|request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index_json(
            "Foo",
            "1.0.0",
            "/missing.rb",
            FOO_SOURCE.as_bytes(),
        )),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(!output.status.success(), "a 404 artifact must fail");
    let err = stderr(&output);
    assert!(
        err.contains("Foo") && (err.contains("404") || err.contains("not found")),
        "a 404 artifact should be a named error naming the module, got:\n{err}"
    );
    assert!(!cache_has_bytes(&dir, FOO_SOURCE.as_bytes()));
    assert!(!dir.join("redblue.lock").exists());
}

#[test]
fn edge_truncated_download_is_refused_without_partial_cache_entry() {
    let dir = scratch("truncated");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let server = TestServer::start(|request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index_json(
            "Foo",
            "1.0.0",
            "/Foo-1.0.0.rb",
            FOO_SOURCE.as_bytes(),
        )),
        "/Foo-1.0.0.rb" => {
            let full = FOO_SOURCE.as_bytes();
            let mut reply = Reply::ok(full[..full.len() / 2].to_vec());
            reply.declared_length = Some(full.len());
            reply
        }
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(!output.status.success(), "a truncated artifact must fail");
    let err = stderr(&output);
    assert!(
        err.to_lowercase().contains("truncat") || err.contains("unreadable download"),
        "a truncated download should be a named error, got:\n{err}"
    );
    assert!(
        !cache_has_bytes(&dir, &FOO_SOURCE.as_bytes()[..FOO_SOURCE.len() / 2]),
        "a truncated download must not leave a cache entry"
    );
    assert!(!dir.join("redblue.lock").exists());
    assert!(!dir.join("modules").exists());
}

#[test]
fn edge_checksum_mismatch_is_refused_before_caching() {
    let dir = scratch("checksum-mismatch");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let wrong_digest = redblue::manifest::content_digest(b"some other artifact");
    let proof = provenance_fields("Foo", "1.0.0", "/Foo-1.0.0.rb", &wrong_digest);
    let wrong_index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{wrong_digest}\",{proof}}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(wrong_index.clone()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "a checksum mismatch must refuse the artifact"
    );
    let err = stderr(&output);
    assert!(
        err.contains("integrity") && err.contains("checksum"),
        "a checksum mismatch should be a named integrity error, got:\n{err}"
    );
    assert!(
        !cache_has_bytes(&dir, FOO_SOURCE.as_bytes()),
        "an artifact whose checksum mismatched must not enter the cache"
    );
    assert!(!dir.join("redblue.lock").exists());
    assert!(!dir.join("modules").exists());
}

#[test]
fn edge_offline_cache_miss_is_named_and_does_not_call_network() {
    let dir = scratch("offline-miss");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let server = TestServer::start(|_request| Reply::ok(FOO_SOURCE.as_bytes()));
    let output = run_in(
        &dir,
        &[],
        &["install", "Foo", "--registry", &server.url, "--offline"],
    );
    assert!(!output.status.success(), "offline cache miss must fail");
    let err = stderr(&output);
    assert!(
        err.contains("Offline") && err.contains("cache miss") && err.contains("Foo"),
        "an offline miss must be a named error, got:\n{err}"
    );
    assert!(
        server.requests().is_empty(),
        "--offline must not make any network request"
    );
    assert!(!dir.join("redblue.lock").exists());
}

#[test]
fn edge_offline_reuses_cached_index_and_artifact_without_network() {
    let dir = scratch("offline-hit");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let mut server = TestServer::start(|request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index_json(
            "Foo",
            "1.0.0",
            "/Foo-1.0.0.rb",
            FOO_SOURCE.as_bytes(),
        )),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let online = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        online.status.success(),
        "online install failed: {}",
        stderr(&online)
    );
    server.stop();
    let _ = fs::remove_dir_all(dir.join("modules"));
    let _ = fs::remove_file(dir.join("redblue.lock"));

    let offline = run_in(
        &dir,
        &[],
        &["install", "Foo", "--registry", &server.url, "--offline"],
    );
    assert!(
        offline.status.success(),
        "offline install should reuse cached index and artifact without network: {}",
        stderr(&offline)
    );
    assert!(dir.join("redblue.lock").is_file());
    assert!(dir.join("modules/Foo/1.0.0/Foo.rb").is_file());
}

#[test]
fn edge_frozen_refuses_lockfile_and_manifest_drift() {
    let dir = scratch("frozen-drift");
    let registry = dir.join("registry");
    local_registry_module(&registry, "Foo", "1.0.0", FOO_SOURCE);
    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Foo *\n",
    );
    let registry_text = registry.to_str().unwrap();
    let installed = run_in(&dir, &[], &["install", "Foo", "--registry", registry_text]);
    assert!(
        installed.status.success(),
        "initial install failed: {}",
        stderr(&installed)
    );
    let lock_before = fs::read(dir.join("redblue.lock")).unwrap();

    // Publishing a newer version makes update resolve a different lock, which
    // --frozen must refuse without touching the lockfile.
    local_registry_module(&registry, "Foo", "2.0.0", FOO_SOURCE);
    let updated = run_in(
        &dir,
        &[],
        &["update", "--registry", registry_text, "--frozen"],
    );
    assert!(!updated.status.success(), "--frozen must refuse lock drift");
    let err = stderr(&updated);
    assert!(
        err.contains("--frozen"),
        "frozen lock drift should name --frozen, got:\n{err}"
    );
    assert_eq!(
        fs::read(dir.join("redblue.lock")).unwrap(),
        lock_before,
        "a refused frozen update must not rewrite the lockfile"
    );

    // Editing the manifest so its pin disagrees with the lock is also drift.
    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Foo =2.0.0\n",
    );
    let drifted = run_in(
        &dir,
        &[],
        &["install", "Foo", "--registry", registry_text, "--frozen"],
    );
    assert!(
        !drifted.status.success(),
        "--frozen must refuse manifest/lock drift"
    );
    let err = stderr(&drifted);
    assert!(
        err.contains("--frozen"),
        "frozen manifest drift should name --frozen, got:\n{err}"
    );
    assert_eq!(
        fs::read(dir.join("redblue.lock")).unwrap(),
        lock_before,
        "a refused frozen install must not rewrite the lockfile"
    );
}

#[test]
fn edge_remote_import_resolves_from_lock_and_cache_offline() {
    let dir = scratch("offline-import");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let mut server = TestServer::start(|request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index_json(
            "Foo",
            "1.0.0",
            "/Foo-1.0.0.rb",
            FOO_SOURCE.as_bytes(),
        )),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let installed = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        installed.status.success(),
        "remote install failed: {}",
        stderr(&installed)
    );
    let lock = fs::read_to_string(dir.join("redblue.lock")).unwrap();
    let digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let hex = digest.strip_prefix("sha256:").unwrap();
    assert!(
        dir.join("cache").join(hex).join("Foo.rb").is_file(),
        "content cache should hold the module under its digest"
    );
    write(&dir.join("main.rb"), "import Foo\nsay Foo.answer()\n");
    // The lock and content cache alone are enough: remove the hydrated project
    // copy so the import has to resolve from the lock and cache.
    fs::remove_dir_all(dir.join("modules")).expect("hydrated modules should be removable");
    server.stop();

    let run = run_in(&dir, &[], &["run", "main.rb"]);
    assert!(
        run.status.success(),
        "import should resolve from lock and cache with no network, lock:\n{lock}\nstderr:\n{}",
        stderr(&run)
    );
    assert_eq!(stdout(&run), "42\n");
}

#[test]
fn edge_runtime_import_honours_install_cache_option() {
    let dir = scratch("custom-cache-runtime");
    let registry = dir.join("registry");
    local_registry_module(&registry, "Foo", "1.0.0", FOO_SOURCE);
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let custom = dir.join("custom-cache");
    let registry_text = registry.to_str().unwrap();
    let custom_text = custom.to_str().unwrap();
    let installed = run_in(
        &dir,
        &[],
        &[
            "install",
            "Foo",
            "--registry",
            registry_text,
            "--cache",
            custom_text,
        ],
    );
    assert!(
        installed.status.success(),
        "install with --cache failed: {}",
        stderr(&installed)
    );
    assert!(
        dir.join("redblue.cache").is_file(),
        "install with --cache should persist the cache location for runtime imports"
    );
    fs::remove_dir_all(dir.join("modules")).expect("hydrated modules should be removable");
    write(&dir.join("main.rb"), "import Foo\nsay Foo.answer()\n");

    let run = Command::new(binary())
        .args(["run", "main.rb"])
        .current_dir(&dir)
        .env_remove("RB_CACHE_DIR")
        .env_remove("RB_PACKAGE_CACHE")
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .output()
        .expect("rb should start");
    assert!(
        run.status.success(),
        "runtime import should resolve from the --cache directory via the persisted pointer: {}",
        stderr(&run)
    );
    assert_eq!(stdout(&run), "42\n");
}

#[test]
fn edge_lock_checksum_mismatch_is_refused_without_caching_artifact() {
    let dir = scratch("lock-checksum-mismatch");
    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Foo =1.0.0\n",
    );
    let wrong_digest = redblue::manifest::content_digest(b"a different locked artifact");
    write(
        &dir.join("redblue.lock"),
        &format!(
            "# redblue.lock — what this program's dependencies resolved to.\n\
             # Written by rb. A re-resolve rewrites these bytes unchanged.\n\
             module Foo 1.0.0 modules/Foo/1.0.0/Foo.rb {wrong_digest}\n"
        ),
    );
    let server = TestServer::start(|request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index_json(
            "Foo",
            "1.0.0",
            "/Foo-1.0.0.rb",
            FOO_SOURCE.as_bytes(),
        )),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "a downloaded artifact whose checksum differs from redblue.lock must be refused"
    );
    let err = stderr(&output);
    assert!(
        err.contains("integrity") && err.contains("redblue.lock"),
        "a lock checksum mismatch should be a named integrity error, got:\n{err}"
    );
    assert!(
        !cache_has_bytes(&dir, FOO_SOURCE.as_bytes()),
        "the mismatched download must leave no cache entry behind"
    );
    assert!(!dir.join("modules/Foo/1.0.0/Foo.rb").exists());
}

const MODULE_MANIFEST: &str = "name Foo\nversion 1.0.0\n";

#[test]
fn edge_manifest_url_checksum_mismatch_is_refused_before_caching() {
    let dir = scratch("manifest-checksum-mismatch");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let artifact_digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let wrong_manifest_digest = redblue::manifest::content_digest(b"some other manifest");
    let proof = provenance_fields_with_manifest(
        "Foo",
        "1.0.0",
        "/Foo-1.0.0.rb",
        &artifact_digest,
        None,
        Some("/Foo.manifest"),
        Some(&wrong_manifest_digest),
    );
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{artifact_digest}\",\"manifest_url\":\"/Foo.manifest\",\"manifest_sha256\":\"{wrong_manifest_digest}\",{proof}}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo.manifest" => Reply::ok(MODULE_MANIFEST.as_bytes()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "a manifest whose checksum mismatches the index must be refused"
    );
    let err = stderr(&output);
    assert!(
        err.contains("integrity") && err.contains("manifest") && err.contains("Foo"),
        "a manifest checksum mismatch should be a named integrity error, got:\n{err}"
    );
    assert!(
        !cache_has_bytes(&dir, MODULE_MANIFEST.as_bytes()),
        "a manifest whose checksum mismatched must not enter the cache"
    );
    assert!(
        !cache_has_bytes(&dir, FOO_SOURCE.as_bytes()),
        "the artifact must not be fetched or cached after a rejected manifest"
    );
    assert!(
        !server
            .requests()
            .iter()
            .any(|request| request.path == "/Foo-1.0.0.rb"),
        "the artifact should not be requested when the manifest failed verification"
    );
    assert!(!dir.join("redblue.lock").exists());
    assert!(!dir.join("modules").exists());
}

#[test]
fn edge_cached_manifest_is_reverified_against_each_entry_pin() {
    let dir = scratch("manifest-cache-cross-entry-pin");
    write(
        &dir.join("redblue.manifest"),
        "name app\nversion 0.1.0\ndependency Foo =1.0.0\n",
    );
    let foo_manifest = "name Foo\nversion 1.0.0\ndependency Bar =1.0.0\n";
    let foo_manifest_digest = redblue::manifest::content_digest(foo_manifest.as_bytes());
    let wrong_bar_manifest_digest = redblue::manifest::content_digest(b"a different manifest");
    let artifact_digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let proof = provenance_fields_with_manifest(
        "Foo",
        "1.0.0",
        "/Foo-1.0.0.rb",
        &artifact_digest,
        None,
        Some("/shared.manifest"),
        Some(&foo_manifest_digest),
    );
    let foo_index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{artifact_digest}\",\"manifest_url\":\"/shared.manifest\",\"manifest_sha256\":\"{foo_manifest_digest}\",{proof}}}]}}"
    );
    let proof = provenance_fields_with_manifest(
        "Bar",
        "1.0.0",
        "/Bar-1.0.0.rb",
        &artifact_digest,
        None,
        Some("/shared.manifest"),
        Some(&wrong_bar_manifest_digest),
    );
    let bar_index = format!(
        "{{\"name\":\"Bar\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Bar-1.0.0.rb\",\"sha256\":\"{artifact_digest}\",\"manifest_url\":\"/shared.manifest\",\"manifest_sha256\":\"{wrong_bar_manifest_digest}\",{proof}}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(foo_index.clone()),
        "/index/ba/r/bar.json" => Reply::ok(bar_index.clone()),
        "/shared.manifest" => Reply::ok(foo_manifest.as_bytes()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        "/Bar-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "a second entry whose manifest_sha256 mismatches the cached shared manifest must be refused"
    );
    let err = stderr(&output);
    assert!(
        err.contains("integrity") && err.contains("manifest") && err.contains("Bar"),
        "the cached manifest must be re-verified for Bar, got:\n{err}"
    );
    assert!(
        !server
            .requests()
            .iter()
            .any(|request| request.path == "/Bar-1.0.0.rb"),
        "Bar's artifact should not be fetched after the cached manifest failed verification"
    );
    assert!(
        !dir.join("redblue.lock").exists(),
        "a refused dependency graph must not write a lockfile"
    );
    assert!(
        !dir.join("modules").exists(),
        "Bar's manifest must be rejected before hydration"
    );
}

#[test]
fn edge_offline_tampered_cached_manifest_is_refused() {
    let dir = scratch("offline-manifest-tamper");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let manifest_digest = redblue::manifest::content_digest(MODULE_MANIFEST.as_bytes());
    let artifact_digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let proof = provenance_fields_with_manifest(
        "Foo",
        "1.0.0",
        "/Foo-1.0.0.rb",
        &artifact_digest,
        None,
        Some("/Foo.manifest"),
        Some(&manifest_digest),
    );
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{artifact_digest}\",\"manifest_url\":\"/Foo.manifest\",\"manifest_sha256\":\"{manifest_digest}\",{proof}}}]}}"
    );
    let mut server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo.manifest" => Reply::ok(MODULE_MANIFEST.as_bytes()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let online = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        online.status.success(),
        "initial online install failed: {}",
        stderr(&online)
    );
    let lock = fs::read_to_string(dir.join("redblue.lock")).unwrap();
    let module_digest = lock
        .lines()
        .find(|line| line.starts_with("module Foo "))
        .and_then(|line| line.split_whitespace().last())
        .expect("online install should lock Foo with a digest");
    let module_hex = module_digest
        .strip_prefix("sha256:")
        .expect("locked digest should be sha256-prefixed");
    let cached_manifest = dir.join("cache").join(module_hex).join("redblue.manifest");
    assert_eq!(
        fs::read(&cached_manifest).unwrap(),
        MODULE_MANIFEST.as_bytes(),
        "online hydrate should cache the verified manifest"
    );

    let tampered = "name Foo\nversion 1.0.0\n\n";
    assert_ne!(
        redblue::manifest::content_digest(tampered.as_bytes()),
        manifest_digest
    );
    fs::write(&cached_manifest, tampered).unwrap();

    // Force the offline manifest fetch to fall back to the content cache.
    let manifest_url = format!("{}/Foo.manifest", server.url);
    let http_hex = redblue::manifest::content_digest(manifest_url.as_bytes());
    let http_hex = http_hex.strip_prefix("sha256:").unwrap();
    fs::remove_file(dir.join("cache/http").join(format!("{http_hex}.body")))
        .expect("cached HTTP manifest body should be removable");
    let _ = fs::remove_file(dir.join("cache/http").join(format!("{http_hex}.etag")));
    fs::remove_dir_all(dir.join("modules")).unwrap();
    fs::remove_file(dir.join("redblue.lock")).unwrap();
    server.stop();

    let offline = run_in(
        &dir,
        &[],
        &["install", "Foo", "--registry", &server.url, "--offline"],
    );
    assert!(
        !offline.status.success(),
        "an offline install must refuse a cached manifest that fails manifest_sha256"
    );
    let err = stderr(&offline);
    assert!(
        err.contains("integrity") && err.contains("manifest") && err.contains("Foo"),
        "a cached manifest checksum mismatch should be a named integrity error, got:\n{err}"
    );
    assert_eq!(
        fs::read(&cached_manifest).unwrap(),
        tampered.as_bytes(),
        "a refused offline install must leave the tampered cache manifest untouched"
    );
    assert!(!dir.join("redblue.lock").exists());
    assert!(!dir.join("modules").exists());
}

#[test]
fn edge_inline_manifest_is_accepted_and_hydrated() {
    let dir = scratch("inline-manifest");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let artifact_digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let manifest_digest = redblue::manifest::content_digest(MODULE_MANIFEST.as_bytes());
    let manifest_json = MODULE_MANIFEST.replace('\n', "\\n");
    let proof = provenance_fields_with_manifest(
        "Foo",
        "1.0.0",
        "/Foo-1.0.0.rb",
        &artifact_digest,
        Some(MODULE_MANIFEST),
        None,
        Some(&manifest_digest),
    );
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{artifact_digest}\",\"manifest\":\"{manifest_json}\",\"manifest_sha256\":\"{manifest_digest}\",{proof}}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        output.status.success(),
        "an index with an inline manifest should install: {}",
        stderr(&output)
    );
    assert_eq!(
        fs::read_to_string(dir.join("modules/Foo/1.0.0/redblue.manifest")).unwrap(),
        MODULE_MANIFEST,
        "the inline manifest should be hydrated beside the module"
    );
    assert!(dir.join("redblue.lock").is_file());
}

#[test]
fn edge_inline_manifest_checksum_mismatch_is_refused_before_caching() {
    let dir = scratch("inline-manifest-checksum-mismatch");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let artifact_digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let wrong_manifest_digest = redblue::manifest::content_digest(b"some other manifest");
    let manifest_json = MODULE_MANIFEST.replace('\n', "\\n");
    let proof = provenance_fields_with_manifest(
        "Foo",
        "1.0.0",
        "/Foo-1.0.0.rb",
        &artifact_digest,
        Some(MODULE_MANIFEST),
        None,
        Some(&wrong_manifest_digest),
    );
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{artifact_digest}\",\"manifest\":\"{manifest_json}\",\"manifest_sha256\":\"{wrong_manifest_digest}\",{proof}}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "an inline manifest whose checksum mismatches the index must be refused"
    );
    let err = stderr(&output);
    assert!(
        err.contains("integrity") && err.contains("manifest") && err.contains("Foo"),
        "an inline manifest checksum mismatch should be a named integrity error, got:\n{err}"
    );
    assert!(
        !cache_has_bytes(&dir, MODULE_MANIFEST.as_bytes()),
        "an inline manifest whose checksum mismatched must not enter the cache"
    );
    assert!(
        !cache_has_bytes(&dir, FOO_SOURCE.as_bytes()),
        "the artifact must not be fetched or cached after a rejected inline manifest"
    );
    assert!(
        !server
            .requests()
            .iter()
            .any(|request| request.path == "/Foo-1.0.0.rb"),
        "the artifact should not be requested when the inline manifest failed verification"
    );
    assert!(!dir.join("redblue.lock").exists());
    assert!(!dir.join("modules").exists());
}

#[test]
fn edge_inline_manifest_without_digest_pin_is_refused_before_caching() {
    let dir = scratch("inline-manifest-no-pin");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let artifact_digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let manifest_json = MODULE_MANIFEST.replace('\n', "\\n");
    let proof = provenance_fields_with_manifest(
        "Foo",
        "1.0.0",
        "/Foo-1.0.0.rb",
        &artifact_digest,
        Some(MODULE_MANIFEST),
        None,
        None,
    );
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{artifact_digest}\",\"manifest\":\"{manifest_json}\",{proof}}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "an inline manifest without manifest_sha256 must be refused"
    );
    let err = stderr(&output);
    assert!(
        err.contains("inline manifest") && err.contains("manifest_sha256") && err.contains("Foo"),
        "an unpinned inline manifest should be a named refusal, got:\n{err}"
    );
    assert!(
        files_under(&dir.join("cache")).is_empty(),
        "refusing an unpinned inline manifest must leave no cache entry: {:?}",
        files_under(&dir.join("cache"))
    );
    assert!(
        !server
            .requests()
            .iter()
            .any(|request| request.path == "/Foo-1.0.0.rb"),
        "the artifact must not be fetched when the inline manifest has no digest pin"
    );
    assert!(!dir.join("redblue.lock").exists());
    assert!(!dir.join("modules").exists());
}

#[test]
fn edge_index_path_traversal_is_refused() {
    let dir = scratch("path-traversal");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let artifact_digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let proof = provenance_fields("Foo", "1.0.0", "/Foo-1.0.0.rb", &artifact_digest);
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{artifact_digest}\",\"path\":\"../escape.rb\",{proof}}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "an index path escaping the module tree must be refused"
    );
    let err = stderr(&output);
    assert!(
        err.contains("unsafe module path") && err.contains("../escape.rb"),
        "a traversing module path should be a named refusal, got:\n{err}"
    );
    assert!(!dir.join("redblue.lock").exists());
    assert!(!dir.join("modules").exists());
}

#[test]
fn edge_index_noncanonical_module_path_is_refused() {
    let artifact_digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let cases = [
        "redblue.manifest",
        "x.rb",
        "src/lexer.rs",
        ".git/config",
        "modules/Bar/1.0.0/Foo.rb",
    ];
    for (index, path) in cases.into_iter().enumerate() {
        let dir = scratch(&format!("noncanonical-path-{index}"));
        let manifest_text = "name app\nversion 0.1.0\n";
        write(&dir.join("redblue.manifest"), manifest_text);
        let proof = provenance_fields("Foo", "1.0.0", "/Foo-1.0.0.rb", &artifact_digest);
        let body = format!(
            "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{artifact_digest}\",\"path\":\"{path}\",{proof}}}]}}"
        );
        let server = TestServer::start(move |request| match request.path.as_str() {
            "/index/fo/o/foo.json" => Reply::ok(body.clone()),
            "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
            _ => Reply::status(404, "Not Found"),
        });
        let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
        assert!(
            !output.status.success(),
            "an index path that is not the canonical module path must be refused: {path}"
        );
        let err = stderr(&output);
        assert!(
            err.contains("unsafe module path") && err.contains(path),
            "a noncanonical path should be a named refusal, got:\n{err}"
        );
        assert_eq!(
            fs::read_to_string(dir.join("redblue.manifest")).unwrap(),
            manifest_text,
            "a refused path must not overwrite or remove the project manifest: {path}"
        );
        assert!(
            !dir.join("src/lexer.rs").exists() && !dir.join(".git/config").exists(),
            "a refused path must not write outside the canonical module destination: {path}"
        );
        assert!(!dir.join("redblue.lock").exists());
        assert!(!dir.join("modules").exists());
    }
}

#[test]
fn edge_mixed_case_package_installs_through_differently_cased_request() {
    let dir = scratch("mixed-case-request");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let server = TestServer::start(|request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index_json(
            "Foo",
            "1.0.0",
            "/Foo-1.0.0.rb",
            FOO_SOURCE.as_bytes(),
        )),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "foo", "--registry", &server.url]);
    assert!(
        output.status.success(),
        "a mixed-case package requested in lowercase must verify canonical provenance: {}",
        stderr(&output)
    );
    let lock = fs::read_to_string(dir.join("redblue.lock")).unwrap();
    assert!(
        lock.contains("module foo 1.0.0 modules/Foo/1.0.0/Foo.rb"),
        "the lock should record the canonical published module path, got:\n{lock}"
    );
    assert_eq!(
        fs::read(dir.join("modules/Foo/1.0.0/Foo.rb")).unwrap(),
        FOO_SOURCE.as_bytes()
    );
}

#[test]
fn edge_versions_object_index_is_resolved() {
    let dir = scratch("versions-object");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let artifact_digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let proof = provenance_fields("Foo", "1.0.0", "/Foo-1.0.0.rb", &artifact_digest);
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":{{\"1.0.0\":{{\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{artifact_digest}\",{proof}}}}}}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        output.status.success(),
        "a versions-object index should resolve: {}",
        stderr(&output)
    );
    let lock = fs::read_to_string(dir.join("redblue.lock")).unwrap();
    assert!(
        lock.contains("module Foo 1.0.0"),
        "the resolved lock should record Foo 1.0.0, got:\n{lock}"
    );
    assert_eq!(
        fs::read(dir.join("modules/Foo/1.0.0/Foo.rb")).unwrap(),
        FOO_SOURCE.as_bytes()
    );
}

#[test]
fn edge_oversize_artifact_is_refused_by_declared_length() {
    let dir = scratch("oversize-artifact");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let server = TestServer::start(|request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index_json(
            "Foo",
            "1.0.0",
            "/Foo-1.0.0.rb",
            FOO_SOURCE.as_bytes(),
        )),
        "/Foo-1.0.0.rb" => {
            let mut reply = Reply::ok(Vec::new());
            reply.declared_length = Some((redblue::registry::MAX_ARTIFACT_BYTES + 1) as usize);
            reply
        }
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "an artifact declaring more than MAX_ARTIFACT_BYTES must be refused"
    );
    let err = stderr(&output);
    assert!(
        err.contains("larger than") && err.contains("limit"),
        "an oversize artifact should be a named size-limit error, got:\n{err}"
    );
    assert!(!cache_has_bytes(&dir, FOO_SOURCE.as_bytes()));
    assert!(!dir.join("redblue.lock").exists());
    assert!(!dir.join("modules").exists());
}

#[test]
fn edge_oversize_index_is_refused_by_declared_length() {
    let dir = scratch("oversize-index");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let server = TestServer::start(|request| match request.path.as_str() {
        "/index/fo/o/foo.json" => {
            let mut reply = Reply::ok(Vec::new());
            reply.declared_length = Some((redblue::registry::MAX_INDEX_BYTES + 1) as usize);
            reply
        }
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "an index declaring more than MAX_INDEX_BYTES must be refused"
    );
    let err = stderr(&output);
    assert!(
        err.contains("larger than") && err.contains("limit") && err.contains("Foo"),
        "an oversize index should be a named size-limit error, got:\n{err}"
    );
    assert!(
        !dir.join("cache/http").exists(),
        "an oversized index must not leave a cache entry"
    );
    assert!(!dir.join("redblue.lock").exists());
}

#[test]
fn edge_capability_valid_and_invalid_ids() {
    let dir = scratch("capability");
    let server = TestServer::start(|request| match request.path.as_str() {
        "/capabilities/concept_one.json" => {
            Reply::ok(r#"{"id":"concept_one"}"#).with_etag("\"cap-v1\"")
        }
        _ => Reply::status(404, "Not Found"),
    });
    let registry =
        redblue::registry::RemoteRegistry::new(server.url.clone(), dir.join("cache"), false)
            .expect("remote registry client should be constructible");

    let Err(error) = registry.capability("../escape") else {
        panic!("a traversing capability id must be refused");
    };
    assert!(
        error.to_string().contains("not a capability id"),
        "a bad capability id should be a named error, got:\n{error}"
    );
    let Err(error) = registry.capability("") else {
        panic!("an empty capability id must be refused");
    };
    assert!(
        error.to_string().contains("not a capability id"),
        "an empty capability id should be a named error, got:\n{error}"
    );
    assert!(
        server.requests().is_empty(),
        "invalid capability ids must not reach the network"
    );

    let found = registry
        .capability("concept_one")
        .expect("a valid capability request should succeed");
    assert_eq!(found.as_deref(), Some(r#"{"id":"concept_one"}"#));
    let missing = registry
        .capability("missing")
        .expect("a 404 capability should be None, not an error");
    assert_eq!(missing, None);
    let paths: Vec<String> = server
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert!(
        paths.contains(&"/capabilities/concept_one.json".to_string())
            && paths.contains(&"/capabilities/missing.json".to_string()),
        "valid capability ids should map to capabilities/<id>.json, got: {paths:?}"
    );
}

#[test]
fn edge_unsigned_registry_entry_is_refused_before_caching() {
    let dir = scratch("unsigned-provenance");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{digest}\"}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "an unsigned registry entry must be refused"
    );
    let err = stderr(&output);
    let lower = err.to_ascii_lowercase();
    assert!(
        lower.contains("integrity")
            && lower.contains("provenance")
            && lower.contains("unsigned")
            && err.contains("Foo"),
        "an unsigned entry should name integrity, provenance, unsigned, and the package, got:\n{err}"
    );
    assert!(
        files_under(&dir.join("cache")).is_empty(),
        "refusing unsigned provenance must leave no cache entry: {:?}",
        files_under(&dir.join("cache"))
    );
    assert!(!dir.join("modules").exists());
    assert!(!dir.join("redblue.lock").exists());
    assert!(
        !server
            .requests()
            .iter()
            .any(|request| request.path == "/Foo-1.0.0.rb"),
        "the artifact must not be fetched for an unsigned index entry"
    );
}

#[test]
fn edge_invalid_provenance_signature_is_refused_before_caching() {
    let dir = scratch("invalid-provenance");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    // A valid signature over a different payload does not authorize this entry.
    let proof = provenance_fields("Bar", "1.0.0", "/Bar-1.0.0.rb", &digest);
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{digest}\",{proof}}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "an invalid provenance signature must be refused"
    );
    let err = stderr(&output);
    let lower = err.to_ascii_lowercase();
    assert!(
        lower.contains("integrity")
            && lower.contains("provenance")
            && (lower.contains("signature") || lower.contains("ed25519"))
            && err.contains("Foo"),
        "an invalid signature should name integrity, provenance, signature, and the package, got:\n{err}"
    );
    assert!(
        files_under(&dir.join("cache")).is_empty(),
        "refusing invalid provenance must leave no cache entry: {:?}",
        files_under(&dir.join("cache"))
    );
    assert!(!dir.join("modules").exists());
    assert!(!dir.join("redblue.lock").exists());
    assert!(
        !server
            .requests()
            .iter()
            .any(|request| request.path == "/Foo-1.0.0.rb"),
        "the artifact must not be fetched for an invalid signature"
    );
}

/// A top-level `type` field on an index entry is metadata, not a signature
/// algorithm; flattened provenance without an algorithm field must still verify.
#[test]
fn edge_index_entry_top_level_type_is_not_a_provenance_algorithm() {
    let dir = scratch("top-level-type");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let (public_key, signature) = provenance_parts("Foo", "1.0.0", "/Foo-1.0.0.rb", &digest);
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"type\":\"module\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{digest}\",\"publisher\":\"{TEST_PUBLISHER}\",\"public_key\":\"{public_key}\",\"signature\":\"{signature}\"}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        output.status.success(),
        "an entry with a top-level type field and valid flattened provenance must pass: {}",
        stderr(&output)
    );
}

#[test]
fn edge_untrusted_provenance_signing_key_is_refused_before_caching() {
    let dir = scratch("untrusted-provenance-key");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let attacker = signing_key_for(ATTACKER_SIGNING_SEED);
    let proof = provenance_fields_signed_by(&attacker, "Foo", "1.0.0", "/Foo-1.0.0.rb", &digest);
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{digest}\",{proof}}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "an entry signed by an untrusted key must be refused"
    );
    let err = stderr(&output);
    let lower = err.to_ascii_lowercase();
    assert!(
        lower.contains("integrity")
            && lower.contains("provenance")
            && lower.contains("trusted")
            && err.contains("Foo"),
        "an untrusted key should name integrity, provenance, trusted keys, and the package, \
         got:\n{err}"
    );
    assert!(
        files_under(&dir.join("cache")).is_empty(),
        "refusing an untrusted key must leave no cache entry: {:?}",
        files_under(&dir.join("cache"))
    );
    assert!(!dir.join("redblue.lock").exists());
    assert!(
        !server
            .requests()
            .iter()
            .any(|request| request.path == "/Foo-1.0.0.rb"),
        "the artifact must not be fetched for an untrusted signing key"
    );
}

#[test]
fn edge_signed_manifest_url_tampering_breaks_provenance() {
    let dir = scratch("tampered-manifest-url-provenance");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let manifest_digest = redblue::manifest::content_digest(MODULE_MANIFEST.as_bytes());
    let proof = provenance_fields_with_manifest(
        "Foo",
        "1.0.0",
        "/Foo-1.0.0.rb",
        &digest,
        None,
        Some("/Foo.manifest"),
        Some(&manifest_digest),
    );
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{digest}\",\"manifest_url\":\"/Other.manifest\",\"manifest_sha256\":\"{manifest_digest}\",{proof}}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo.manifest" | "/Other.manifest" => Reply::ok(MODULE_MANIFEST.as_bytes()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "rewriting manifest_url after signing must be refused"
    );
    let err = stderr(&output);
    let lower = err.to_ascii_lowercase();
    assert!(
        lower.contains("integrity")
            && lower.contains("provenance")
            && (lower.contains("signature") || lower.contains("ed25519")),
        "a tampered manifest_url should fail provenance verification, got:\n{err}"
    );
    assert!(
        files_under(&dir.join("cache")).is_empty(),
        "a tampered manifest_url must leave no cache entry: {:?}",
        files_under(&dir.join("cache"))
    );
    assert!(
        !server.requests().iter().any(|request| {
            request.path == "/Foo-1.0.0.rb"
                || request.path == "/Foo.manifest"
                || request.path == "/Other.manifest"
        }),
        "neither artifact nor manifest should be fetched for a tampered manifest_url"
    );
}

#[test]
fn edge_signed_unpinned_manifest_url_is_refused_before_fetch() {
    let dir = scratch("signed-unpinned-manifest-url");
    write(&dir.join("redblue.manifest"), "name app\nversion 0.1.0\n");
    let digest = redblue::manifest::content_digest(FOO_SOURCE.as_bytes());
    let proof = provenance_fields_with_manifest(
        "Foo",
        "1.0.0",
        "/Foo-1.0.0.rb",
        &digest,
        None,
        Some("/Foo.manifest"),
        None,
    );
    let index = format!(
        "{{\"name\":\"Foo\",\"versions\":[{{\"version\":\"1.0.0\",\"url\":\"/Foo-1.0.0.rb\",\"sha256\":\"{digest}\",\"manifest_url\":\"/Foo.manifest\",{proof}}}]}}"
    );
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/index/fo/o/foo.json" => Reply::ok(index.clone()),
        "/Foo.manifest" => Reply::ok(MODULE_MANIFEST.as_bytes()),
        "/Foo-1.0.0.rb" => Reply::ok(FOO_SOURCE.as_bytes()),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(&dir, &[], &["install", "Foo", "--registry", &server.url]);
    assert!(
        !output.status.success(),
        "a manifest_url without a signed digest pin must be refused"
    );
    let err = stderr(&output);
    assert!(
        err.contains("manifest_url")
            && err.contains("manifest_sha256")
            && err.contains("refusing")
            && err.contains("Foo"),
        "an unpinned manifest_url should be refused with a named integrity reason, got:\n{err}"
    );
    assert!(
        files_under(&dir.join("cache")).is_empty(),
        "refusing an unpinned manifest_url must leave no cache entry: {:?}",
        files_under(&dir.join("cache"))
    );
    assert!(
        !server
            .requests()
            .iter()
            .any(|request| { request.path == "/Foo-1.0.0.rb" || request.path == "/Foo.manifest" }),
        "neither artifact nor manifest may be fetched for an unpinned manifest_url"
    );
    assert!(!dir.join("redblue.lock").exists());
    assert!(!dir.join("modules").exists());
}
