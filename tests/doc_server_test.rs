//! `rb doc --serve` serves generated documentation over a local HTTP server.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use redblue::doc_server::{DocServer, MAX_BRIDGE_BYTES, MAX_CONNECTIONS, MAX_DEPTH, MAX_DOC_BYTES};

/// Serializes tests that bind a port. A shut-down server's port goes back to
/// the operating system, so a parallel test in this binary could otherwise be
/// handed the same ephemeral port before the test checks it is closed.
static SERVER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn server_lock() -> std::sync::MutexGuard<'static, ()> {
    match SERVER_LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// A scratch directory under `target/tmp`, unique per test and process.
fn scratch(name: &str) -> PathBuf {
    let directory =
        Path::new("target/tmp").join(format!("phase199_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("create the scratch directory");
    directory
}

/// Sends one request and returns `(status, headers, body)`.
fn request(address: SocketAddr, method: &str, path: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(address).expect("the server must accept connections");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set the read timeout");
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )
    .expect("write the request");
    stream.flush().expect("flush the request");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the response");
    let (head, body) = response
        .split_once("\r\n\r\n")
        .expect("the response must have a header block");
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .expect("the status line must name a status code");
    (status, head.to_string(), body.to_string())
}

#[test]
fn doc_server_serves_generated_html_and_shuts_down() {
    let _serial = server_lock();
    let root = scratch("serves");
    std::fs::write(
        root.join("hello.rb"),
        "/// Greets a person.\nto greet(name)\n    give back name\nend\n",
    )
    .expect("write a documented source file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();
    assert_ne!(address.port(), 0, "port 0 must bind a real ephemeral port");

    let (status, head, index) = request(address, "GET", "/");
    assert_eq!(status, 200, "the index must be served: {head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("content-type: text/html"),
        "the index must be HTML:\n{head}"
    );
    assert!(
        index.contains("hello.rb"),
        "the index must list the documented file:\n{index}"
    );

    let (status, head, page) = request(address, "GET", "/doc/hello.rb.html");
    assert_eq!(status, 200, "the doc page must be served: {head}");
    assert!(
        page.contains("to greet(name)"),
        "the page must render the declaration:\n{page}"
    );
    assert!(
        page.contains("Greets a person."),
        "the page must render the doc prose:\n{page}"
    );

    let (status, head, bridge) = request(address, "GET", "/playground.json");
    assert_eq!(status, 200, "the playground bridge must be served: {head}");
    assert!(
        head.to_ascii_lowercase().contains("application/json"),
        "the bridge must be JSON:\n{head}"
    );
    assert!(
        bridge.contains("\"runtime\":\"redblue\"") || bridge.contains("\"runtime\": \"redblue\""),
        "the bridge must name the Redblue runtime:\n{bridge}"
    );
    assert!(
        bridge.contains("give back name"),
        "the bridge must export example source:\n{bridge}"
    );

    server.shutdown().expect("shut the server down");
    assert!(
        TcpStream::connect_timeout(&address, Duration::from_millis(500)).is_err(),
        "a shut down server must stop accepting connections"
    );
}

#[test]
fn edge_doc_server_missing_root_is_a_named_io_error() {
    let missing = scratch("missing").join("not_a_directory");
    let error = DocServer::start(&missing, 0).expect_err("a missing root must be refused");

    assert_eq!(
        error.label(),
        "IoError",
        "a bad documentation root is an Io failure, got: {error}"
    );
    assert!(
        error.to_string().contains(&missing.display().to_string()),
        "the error must name the directory it refused:\n{error}"
    );
}

#[test]
fn edge_doc_server_empty_root_index_is_empty() {
    let _serial = server_lock();
    let root = scratch("empty");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, index) = request(address, "GET", "/");
    assert_eq!(status, 200, "an empty root must still serve an index");
    assert!(
        index.contains("No Redblue source files were found."),
        "an empty index must say so:\n{index}"
    );

    let (status, _, bridge) = request(address, "GET", "/playground.json");
    assert_eq!(status, 200, "an empty root must still export the bridge");
    assert!(
        bridge.contains("\"examples\":[]"),
        "an empty bridge must export no examples:\n{bridge}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_file_root_is_refused() {
    let root = scratch("file_root");
    let file = root.join("notes.rb");
    std::fs::write(&file, "constant A to 1\n").expect("write a file");

    let error = DocServer::start(&file, 0).expect_err("a file is not a doc root");
    assert_eq!(
        error.label(),
        "IoError",
        "a file root is an Io failure, got: {error}"
    );
    assert!(
        error.to_string().contains("not a directory"),
        "the error must explain that a directory is required:\n{error}"
    );
}

#[test]
fn edge_doc_server_unknown_and_traversal_routes_are_404() {
    let _serial = server_lock();
    let root = scratch("routes");
    std::fs::write(root.join("hello.rb"), "to greet()\n    give back 1\nend\n")
        .expect("write a source file");
    std::fs::write(
        Path::new("target/tmp").join("phase199_secret.rb"),
        "constant SECRET to 1\n",
    )
    .expect("write a file outside the doc root");
    let secret = Path::new("target/tmp").join("phase199_secret.rb");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    for path in [
        "/nope",
        "/doc/missing.rb.html",
        "/doc/../phase199_secret.rb.html",
        "/doc/./hello.rb.html",
    ] {
        let (status, _, _) = request(address, "GET", path);
        assert_eq!(status, 404, "`{path}` must be a 404 route");
    }

    let _ = std::fs::remove_file(&secret);
    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_rejects_non_get_requests() {
    let _serial = server_lock();
    let root = scratch("methods");
    std::fs::write(root.join("hello.rb"), "to greet()\n    give back 1\nend\n")
        .expect("write a source file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, head, _) = request(address, "POST", "/");
    assert_eq!(status, 405, "only GET and HEAD are served");
    assert!(
        head.to_ascii_lowercase().contains("allow: get, head"),
        "a 405 must advertise the methods it does allow:\n{head}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_malformed_source_is_a_500_page() {
    let _serial = server_lock();
    let root = scratch("malformed");
    std::fs::write(
        root.join("broken.rb"),
        "/// Broken.\nto broken()\n    give back 1\n",
    )
    .expect("write a malformed source file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, body) = request(address, "GET", "/doc/broken.rb.html");
    assert_eq!(status, 500, "malformed source must not crash the server");
    assert!(
        body.contains("Doc error") || body.contains("Expected 'end'"),
        "the failure page must explain the parse error:\n{body}"
    );

    let (status, _, _) = request(address, "GET", "/");
    assert_eq!(status, 200, "one broken file must not take the index down");

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_serves_unicode_prose_and_filenames() {
    let _serial = server_lock();
    let root = scratch("unicode");
    std::fs::write(
        root.join("café.rb"),
        "/// Grüsse — 你好 🎉\nto greet()\n    give back 1\nend\n",
    )
    .expect("write a unicode source file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, head, index) = request(address, "GET", "/");
    assert_eq!(status, 200, "the index must be served");
    assert!(
        head.to_ascii_lowercase().contains("charset=utf-8"),
        "HTML must declare UTF-8:\n{head}"
    );
    assert!(
        index.contains("caf%C3%A9.rb.html"),
        "the index link must percent-encode a non-ASCII name:\n{index}"
    );

    let (status, _, page) = request(address, "GET", "/doc/caf%C3%A9.rb.html");
    assert_eq!(status, 200, "the encoded unicode page must be served");
    assert!(
        page.contains("Grüsse — 你好 🎉"),
        "the page must keep the unicode prose intact:\n{page}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_head_requests_omit_the_body() {
    let _serial = server_lock();
    let root = scratch("head");
    std::fs::write(
        root.join("hello.rb"),
        "/// Greets a person.\nto greet(name)\n    give back name\nend\n",
    )
    .expect("write a documented source file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, get_body) = request(address, "GET", "/doc/hello.rb.html");
    assert_eq!(status, 200, "the GET page must be served");
    assert!(!get_body.is_empty(), "the GET page must have a body");

    let (status, head, body) = request(address, "HEAD", "/doc/hello.rb.html");
    assert_eq!(status, 200, "HEAD must be answered with the same status");
    assert!(
        body.is_empty(),
        "HEAD must suppress the response body, got: {body:?}"
    );
    let content_length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .expect("a HEAD response must still carry Content-Length");
    assert_eq!(
        content_length,
        get_body.len(),
        "HEAD Content-Length must match the GET body length"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_overlong_request_line_is_414() {
    let _serial = server_lock();
    let root = scratch("long_line");
    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let mut stream = TcpStream::connect(address).expect("connect to the doc server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set the read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .expect("set the write timeout");
    let request = format!(
        "GET /{} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        "a".repeat(9 * 1024)
    );
    let _ = stream.write_all(request.as_bytes());
    stream.flush().expect("flush the overlong request");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the 414 response");
    let status = response
        .lines()
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("the response must start with a status line");
    assert_eq!(
        status, 414,
        "an overlong request line must be 414:\n{response}"
    );
    assert!(
        response.contains("URI too long"),
        "the 414 page must explain the cap:\n{response}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_invalid_utf8_path_is_400() {
    let _serial = server_lock();
    let root = scratch("bad_utf8");
    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, body) = request(address, "GET", "/doc/%FF.rb.html");
    assert_eq!(status, 400, "an invalid UTF-8 path must be a 400");
    assert!(
        body.contains("not valid UTF-8"),
        "the 400 page must explain the encoding failure:\n{body}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_control_bytes_in_doc_path_are_404() {
    let _serial = server_lock();
    let root = scratch("control_paths");
    std::fs::write(root.join("hello.rb"), "constant H to 1\n")
        .expect("write a documented source file");
    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    for route in [
        "/doc/%00.rb.html",
        "/doc/hello%00.rb.html",
        "/doc/hello%0A.rb.html",
    ] {
        let (status, _, body) = request(address, "GET", route);
        assert_eq!(
            status, 404,
            "a control byte in {route} must be a 404, not a 500:\n{body}"
        );
        assert!(
            !body.contains("Doc error"),
            "a malformed path must not leak a filesystem error for {route}:\n{body}"
        );
    }
    assert_eq!(
        server.failed_requests(),
        0,
        "rejecting a malformed path is a clean 404, not a failed request"
    );

    let (status, _, _) = request(address, "GET", "/doc/hello.rb.html");
    assert_eq!(status, 200, "an ordinary doc route must still be served");

    server.shutdown().expect("shut the server down");
}

#[cfg(unix)]
#[test]
fn edge_doc_server_symlinks_outside_root_are_404() {
    let _serial = server_lock();
    let root = scratch("symlink_root");
    let outside = scratch("symlink_outside");
    let secret = outside.join("secret.rb");
    std::fs::write(&secret, "constant SECRET to 1\n").expect("write the outside source");
    std::os::unix::fs::symlink(&secret, root.join("leak.rb")).expect("link a file outside root");
    std::os::unix::fs::symlink(&outside, root.join("linked")).expect("link a dir outside root");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, _) = request(address, "GET", "/doc/leak.rb.html");
    assert_eq!(
        status, 404,
        "a symlink pointing outside root must not be read"
    );
    let (status, _, _) = request(address, "GET", "/doc/linked/secret.rb.html");
    assert_eq!(
        status, 404,
        "a symlinked directory outside root must not be read"
    );
    let (status, _, index) = request(address, "GET", "/");
    assert_eq!(status, 200, "the index must still be served");
    assert!(
        !index.contains("leak.rb") && !index.contains("secret.rb"),
        "symlinked files outside root must not be listed:\n{index}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_cli_doc_serve_missing_port_value_is_refused() {
    let output = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(["doc", "--serve", "--port"])
        .output()
        .expect("the rb binary must be runnable");

    assert!(
        !output.status.success(),
        "`rb doc --serve --port` without a value must exit non-zero"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--port") && stderr.contains("needs a port number"),
        "the failure must explain the missing port, got: {stderr}"
    );
}

#[test]
fn edge_cli_doc_serve_missing_root_value_is_refused() {
    let output = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(["doc", "--serve", "--root"])
        .output()
        .expect("the rb binary must be runnable");

    assert!(
        !output.status.success(),
        "`rb doc --serve --root` without a value must exit non-zero"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--root") && stderr.contains("needs a directory"),
        "the failure must explain the missing root, got: {stderr}"
    );
}

#[test]
fn edge_cli_doc_serve_bad_port_is_refused() {
    for value in ["abc", "70000", "-1"] {
        let output = Command::new(env!("CARGO_BIN_EXE_rb"))
            .args(["doc", "--serve", "--port", value])
            .output()
            .expect("the rb binary must be runnable");

        assert!(
            !output.status.success(),
            "`rb doc --serve --port {value}` must exit non-zero"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--port") && stderr.contains("not a port number"),
            "the failure must explain the bad port `{value}`, got: {stderr}"
        );
    }
}

#[test]
fn edge_cli_doc_serve_missing_root_is_a_named_io_error() {
    let missing = scratch("cli_missing").join("no_such_dir");
    let output = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(["doc", "--serve", "--root"])
        .arg(&missing)
        .output()
        .expect("the rb binary must be runnable");

    assert!(
        !output.status.success(),
        "`rb doc --serve` on a missing root must exit non-zero"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("IoError"),
        "the failure must be labelled as an Io error, got: {stderr}"
    );
    assert!(
        stderr.contains(&missing.display().to_string()),
        "the failure must name the missing root, got: {stderr}"
    );
}

#[test]
fn edge_cli_doc_serve_unknown_flag_is_refused() {
    let output = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(["doc", "--serve", "--verbose"])
        .output()
        .expect("the rb binary must be runnable");

    assert!(
        !output.status.success(),
        "`rb doc --serve --verbose` must exit non-zero"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--verbose"),
        "the failure must name the unknown flag, got: {stderr}"
    );
}

#[test]
fn edge_doc_server_escapes_html_in_doc_comments() {
    let _serial = server_lock();
    let root = scratch("escapes");
    std::fs::write(
        root.join("injection.rb"),
        concat!(
            "/// <script>alert(\"x\")</script> & \"quoted\" 'single' `code\n",
            "to greet()\n",
            "    give back 1\n",
            "end\n",
        ),
    )
    .expect("write a source file with markup in its doc comment");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, page) = request(address, "GET", "/doc/injection.rb.html");
    assert_eq!(status, 200, "the doc page must be served");
    assert!(
        page.contains("&lt;script&gt;"),
        "a doc comment must not emit a raw script tag:\n{page}"
    );
    assert!(
        page.contains("&amp;"),
        "an ampersand in prose must be escaped:\n{page}"
    );
    assert!(
        page.contains("&quot;") && page.contains("&#39;"),
        "quotes in prose must be escaped:\n{page}"
    );
    assert!(
        page.contains("<code>") && page.contains("</code>"),
        "an unmatched backtick must open and close one code span:\n{page}"
    );
    assert!(
        !page.contains("<script>"),
        "escaped prose must never contain a raw script tag:\n{page}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_serves_documented_file_in_subdirectory() {
    let _serial = server_lock();
    let root = scratch("nested");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).expect("create the nested directory");
    std::fs::write(
        sub.join("mod.rb"),
        "/// Nested prose.\nto nested()\n    give back 1\nend\n",
    )
    .expect("write a nested source file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, index) = request(address, "GET", "/");
    assert_eq!(status, 200, "the index must be served");
    assert!(
        index.contains("/doc/sub/mod.rb.html"),
        "the index must link a nested file with its relative path:\n{index}"
    );

    let (status, _, page) = request(address, "GET", "/doc/sub/mod.rb.html");
    assert_eq!(
        status, 200,
        "a documented file in a subdirectory must be served"
    );
    assert!(
        page.contains("Nested prose."),
        "the nested page must render its prose:\n{page}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_cli_doc_serve_serves_and_stops() {
    let _serial = server_lock();
    let root = scratch("cli_serves");
    std::fs::write(
        root.join("hello.rb"),
        "/// Greets a person.\nto greet(name)\n    give back name\nend\n",
    )
    .expect("write a documented source file");

    let mut child = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(["doc", "--serve", "--port", "0", "--root"])
        .arg(&root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the documentation server");

    let stdout = child.stdout.take().expect("the child must have stdout");
    let mut lines = BufReader::new(stdout).lines();
    let mut address = None;
    for _ in 0..10 {
        let line = lines
            .next()
            .expect("the server must announce its address")
            .expect("read the address line");
        if let Some(rest) = line.split("http://").nth(1) {
            let host = rest.split('/').next().unwrap_or("");
            if let Ok(parsed) = host.parse::<SocketAddr>() {
                address = Some(parsed);
                break;
            }
        }
    }
    let address = address.expect("the server must print its http address");

    let (status, _, body) = request(address, "GET", "/doc/hello.rb.html");
    assert_eq!(status, 200, "the CLI server must serve the page");
    assert!(
        body.contains("Greets a person."),
        "the CLI server must render the prose:\n{body}"
    );

    child.kill().expect("stop the documentation server");
    let status = child.wait().expect("reap the documentation server");
    assert!(
        !status.success(),
        "a killed server must not be reported as a clean exit"
    );
}

#[test]
fn edge_doc_server_file_cap_truncates() {
    let _serial = server_lock();
    let root = scratch("file_cap");
    for index in 0..513 {
        std::fs::write(root.join(format!("file{index:04}.rb")), "constant A to 1\n")
            .expect("write a documented source file");
    }

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, index_page) = request(address, "GET", "/");
    assert_eq!(status, 200, "the capped index must still be served");
    assert!(
        index_page.contains("512 documented files."),
        "the index must count the capped list, not all 513 files on disk:\n{}",
        &index_page[..index_page.len().min(400)]
    );
    assert_eq!(
        index_page.matches("<li>").count(),
        512,
        "the index must list exactly MAX_DOC_FILES entries"
    );
    assert!(
        !index_page.contains("file0512.rb"),
        "the file past the cap must not be listed:\n{index_page}"
    );

    let (status, _, bridge) = request(address, "GET", "/playground.json");
    assert_eq!(status, 200, "the capped bridge must still be served");
    assert_eq!(
        bridge.matches("\"name\":").count(),
        512,
        "the bridge must export exactly MAX_DOC_FILES examples"
    );
    assert!(
        !bridge.contains("file0512.rb"),
        "the bridge must stop at the same cap as the index:\n{}",
        &bridge[..bridge.len().min(400)]
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_silent_connection_does_not_block_other_requests() {
    let _serial = server_lock();
    let root = scratch("silent");
    std::fs::write(
        root.join("hello.rb"),
        "/// Greets a person.\nto greet(name)\n    give back name\nend\n",
    )
    .expect("write a documented source file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    // A client that connects and sends nothing. When requests shared the
    // accept thread this held the server (and `shutdown`) for the full
    // socket timeout.
    let silent = TcpStream::connect(address).expect("the server must accept the silent client");

    let started = std::time::Instant::now();
    let (status, _, body) = request(address, "GET", "/doc/hello.rb.html");
    let elapsed = started.elapsed();
    assert_eq!(
        status, 200,
        "a silent connection must not stop another request from being answered"
    );
    assert!(
        body.contains("Greets a person."),
        "the other request must be served in full:\n{body}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "a silent connection must not delay another request, took {elapsed:?}"
    );

    let started = std::time::Instant::now();
    server.shutdown().expect("shut the server down");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown must not wait for a silent connection, took {:?}",
        started.elapsed()
    );

    drop(silent);
}

#[test]
fn edge_doc_server_invalid_utf8_request_line_is_400() {
    let _serial = server_lock();
    let root = scratch("raw_utf8");
    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let mut stream = TcpStream::connect(address).expect("connect to the doc server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set the read timeout");
    // A raw invalid byte, not a percent escape: the percent path is covered by
    // `edge_doc_server_invalid_utf8_path_is_400`.
    stream
        .write_all(b"GET /\xFF HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .expect("write a request line that is not UTF-8");
    stream.flush().expect("flush the request");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the 400 response");
    assert!(
        response.starts_with("HTTP/1.1 400"),
        "a request line that is not UTF-8 must be answered, not dropped:\n{response}"
    );
    assert!(
        response.contains("UTF-8"),
        "the 400 must explain the encoding failure:\n{response}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_unreadable_example_is_a_500_bridge() {
    let _serial = server_lock();
    let root = scratch("unreadable");
    std::fs::write(root.join("binary.rb"), [0xFF, 0xFE, 0x00])
        .expect("write a file that is not valid UTF-8");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, index) = request(address, "GET", "/");
    assert_eq!(status, 200, "the index must still be served");
    assert!(
        index.contains("binary.rb"),
        "the index lists files by path, so it still lists this one:\n{index}"
    );

    let (status, _, body) = request(address, "GET", "/playground.json");
    assert_eq!(
        status, 500,
        "an example that cannot be read must not be silently omitted from the bridge"
    );
    assert!(
        body.contains("binary.rb"),
        "the bridge failure must name the file it could not read:\n{body}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_playground_page_has_no_broken_assets() {
    let _serial = server_lock();
    let root = scratch("playground_assets");
    std::fs::write(root.join("hello.rb"), "constant A to 1\n").expect("write a source file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, page) = request(address, "GET", "/playground");
    assert_eq!(status, 200, "the playground shell must be served");
    assert!(
        !page.contains("/wasm/"),
        "the shell must not reference an asset this server answers 404 for:\n{page}"
    );
    assert!(
        page.contains("/playground.json"),
        "the shell must load the bridge the server does serve:\n{page}"
    );

    let (status, _, bridge) = request(address, "GET", "/playground.json");
    assert_eq!(status, 200, "the bridge must be served");
    assert!(
        !bridge.contains("/wasm/"),
        "the bridge must not advertise an asset this server does not serve:\n{bridge}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_refuses_past_the_connection_cap_and_recovers() {
    let _serial = server_lock();
    let root = scratch("connection_cap");
    std::fs::write(
        root.join("hello.rb"),
        "/// Greets a person.\nto greet(name)\n    give back name\nend\n",
    )
    .expect("write a documented source file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    // MAX_CONNECTIONS clients that connect and never send a request line: each
    // one holds a request thread and its connection slot until its deadline.
    let mut stalled = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        stalled.push(TcpStream::connect(address).expect("the server must accept a stalled client"));
    }

    let mut extra = TcpStream::connect(address).expect("the server must accept the extra client");
    extra
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set the read timeout");
    let mut refusal = String::new();
    extra
        .read_to_string(&mut refusal)
        .expect("read the 503 refusal");
    assert!(
        refusal.starts_with("HTTP/1.1 503"),
        "a connection past MAX_CONNECTIONS ({MAX_CONNECTIONS}) must be refused with 503:\n{refusal}"
    );
    assert!(
        refusal.contains("Too many concurrent requests"),
        "the 503 must explain the connection cap:\n{refusal}"
    );
    assert_eq!(
        server.failed_requests(),
        0,
        "a refusal that was actually written is not a failed request"
    );
    assert_eq!(
        server.failure(),
        None,
        "refusing one connection must not stop the accept loop"
    );

    // Freeing the stalled slots must let the server answer normally again.
    drop(stalled);
    drop(extra);
    let mut served = None;
    for _ in 0..50 {
        let (status, head, body) = request(address, "GET", "/doc/hello.rb.html");
        if status == 200 {
            served = Some((head, body));
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let (head, body) =
        served.expect("the server must answer again once the stalled connections are gone");
    assert!(
        body.contains("Greets a person."),
        "the page must be served again: {head}"
    );

    server.shutdown().expect("shut the server down");
}

/// Closes `stream` with a TCP reset instead of a graceful FIN, so the server's
/// next write fails rather than buffering into a half-closed connection.
///
/// `TcpStream::set_linger` is still unstable, so `SO_LINGER` is set on the raw
/// descriptor with a zero timeout.
#[cfg(unix)]
fn reset_on_close(stream: TcpStream) {
    use std::os::unix::io::AsRawFd;

    let linger = libc::linger {
        l_onoff: 1,
        l_linger: 0,
    };
    // SAFETY: the descriptor belongs to `stream` for the whole call, and
    // `linger` is a correctly sized `libc::linger` for this platform.
    let result = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            (&linger as *const libc::linger).cast(),
            std::mem::size_of::<libc::linger>() as libc::socklen_t,
        )
    };
    assert_eq!(result, 0, "setting SO_LINGER on the client must succeed");
    drop(stream);
}

#[test]
fn edge_doc_server_counts_a_client_that_disconnects_mid_response() {
    let _serial = server_lock();
    let root = scratch("disconnect");
    // A page large enough that the answer cannot fit one buffered write, so a
    // client that goes away while it is being written is observable.
    let mut source = "/// filler\n".repeat(20_000);
    source.push_str("constant A to 1\n");
    std::fs::write(root.join("big.rb"), source).expect("write a large documented file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();
    assert_eq!(
        server.failed_requests(),
        0,
        "a fresh server must not report a failed request"
    );

    let mut stream = TcpStream::connect(address).expect("connect to the doc server");
    write!(
        stream,
        "GET /doc/big.rb.html HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )
    .expect("write the request");
    stream.flush().expect("flush the request");
    // Close with a reset rather than a graceful FIN, without reading the
    // answer, so the server's write of the page fails.
    #[cfg(unix)]
    reset_on_close(stream);
    #[cfg(not(unix))]
    drop(stream);

    let mut counted = false;
    for _ in 0..50 {
        if server.failed_requests() > 0 {
            counted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        counted,
        "a client that disconnects mid-response must bump failed_requests()"
    );
    assert_eq!(
        server.failure(),
        None,
        "a client going away is not a fatal accept-loop failure"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_oversize_document_is_a_500_not_an_unbounded_read() {
    let _serial = server_lock();
    let root = scratch("oversize");
    std::fs::write(root.join("small.rb"), "constant A to 1\n").expect("write a small source file");
    let mut large = "/// filler\n".to_string();
    large.push_str(&"#".repeat(MAX_DOC_BYTES as usize));
    large.push('\n');
    std::fs::write(root.join("large.rb"), large).expect("write an oversize source file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, body) = request(address, "GET", "/doc/large.rb.html");
    assert_eq!(
        status, 500,
        "a file past MAX_DOC_BYTES must be refused, not read in full:\n{body}"
    );
    assert!(
        body.contains("large.rb") && body.contains("limit"),
        "the 500 must name the file and the limit:\n{body}"
    );

    let (status, _, page) = request(address, "GET", "/doc/small.rb.html");
    assert_eq!(status, 200, "a small file must still be served");
    assert!(
        page.contains("API Reference"),
        "the small page must be generated:\n{page}"
    );

    let (status, _, body) = request(address, "GET", "/playground.json");
    assert_eq!(
        status, 500,
        "the bridge must refuse an oversize example, not build it:\n{body}"
    );
    assert!(
        body.contains("large.rb") && body.contains("limit"),
        "the bridge 500 must name the file and the limit:\n{body}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_bridge_budget_is_bounded() {
    let _serial = server_lock();
    let root = scratch("bridge_budget");
    // Every file is under MAX_DOC_BYTES, yet together they exceed
    // MAX_BRIDGE_BYTES, which the bridge must refuse as a whole.
    let filler = "x".repeat((MAX_DOC_BYTES as usize) - 1024);
    let count = (MAX_BRIDGE_BYTES / filler.len()) + 1;
    for index in 0..count {
        let mut source = "/// filler\n".to_string();
        source.push_str(&filler);
        source.push('\n');
        std::fs::write(root.join(format!("file{index:02}.rb")), source)
            .expect("write a documented file");
    }

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, index_page) = request(address, "GET", "/");
    assert_eq!(
        status, 200,
        "the index lists paths only, so it must still answer:\n{index_page}"
    );

    let (status, _, body) = request(address, "GET", "/playground.json");
    assert_eq!(
        status, 500,
        "a bridge past MAX_BRIDGE_BYTES must be refused, not assembled:\n{body}"
    );
    assert!(
        body.contains(&MAX_BRIDGE_BYTES.to_string()) && body.contains("bridge"),
        "the 500 must name the bridge budget:\n{body}"
    );

    server.shutdown().expect("shut the server down");
}

#[cfg(unix)]
#[test]
fn edge_doc_server_non_regular_files_are_not_served() {
    use std::os::unix::ffi::OsStrExt;

    let _serial = server_lock();
    let root = scratch("fifo_root");
    let fifo = root.join("pipe.rb");
    let fifo_path =
        std::ffi::CString::new(fifo.as_os_str().as_bytes()).expect("the FIFO path has no NUL");
    // SAFETY: `fifo_path` is a valid NUL-terminated path and `mkfifo` only
    // creates the named FIFO.
    let created = unsafe { libc::mkfifo(fifo_path.as_ptr(), 0o600 as libc::mode_t) };
    assert_eq!(
        created,
        0,
        "the fixture must create a FIFO: {}",
        std::io::Error::last_os_error()
    );

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, index) = request(address, "GET", "/");
    assert_eq!(status, 200, "the index must still be served");
    assert!(
        !index.contains("pipe.rb"),
        "a FIFO must not be listed as documentation:\n{index}"
    );

    let (status, _, _) = request(address, "GET", "/doc/pipe.rb.html");
    assert_eq!(
        status, 404,
        "a FIFO named like a source file must be a 404, not a blocked open"
    );

    let (status, _, bridge) = request(address, "GET", "/playground.json");
    assert_eq!(status, 200, "the bridge must skip non-regular files");
    assert!(
        !bridge.contains("pipe.rb"),
        "the bridge must not open a FIFO example:\n{bridge}"
    );

    server.shutdown().expect("shut the server down");
    std::fs::remove_file(&fifo).expect("remove the FIFO fixture");
}

#[test]
fn edge_doc_server_head_timeout_omits_the_body() {
    let _serial = server_lock();
    let root = scratch("head_timeout");
    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let mut stream = TcpStream::connect(address).expect("connect to the doc server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set the read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .expect("set the write timeout");
    // No newline and no headers: the read blocks until the per-request deadline
    // expires, after the method token has already arrived.
    stream
        .write_all(b"HEAD / HTTP/1.1")
        .expect("write a partial HEAD request line");
    stream.flush().expect("flush the partial HEAD request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the 408 response");
    let (head, body) = response
        .split_once("\r\n\r\n")
        .expect("the 408 must have a header block");
    assert!(
        head.starts_with("HTTP/1.1 408"),
        "a timed-out partial HEAD request must be a 408:\n{head}"
    );
    assert!(
        body.is_empty(),
        "a HEAD 408 must not carry a body, got: {body:?}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_head_failures_omit_the_body() {
    let _serial = server_lock();
    let root = scratch("head_failure");
    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    // An overlong request line: a GET gets a 414 page, a HEAD gets no body.
    let mut stream = TcpStream::connect(address).expect("connect to the doc server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set the read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .expect("set the write timeout");
    let overlong = format!(
        "HEAD /{} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        "a".repeat(9 * 1024)
    );
    let _ = stream.write_all(overlong.as_bytes());
    stream.flush().expect("flush the overlong request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the 414 response");
    let (head, body) = response
        .split_once("\r\n\r\n")
        .expect("the 414 must have a header block");
    assert!(
        head.starts_with("HTTP/1.1 414"),
        "a HEAD overlong line must still be 414:\n{head}"
    );
    assert!(
        body.is_empty(),
        "a HEAD 414 must not carry a body, got: {body:?}"
    );

    // An unreadable request line: the 400 answer must be body-less for HEAD.
    let mut stream = TcpStream::connect(address).expect("connect to the doc server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set the read timeout");
    stream
        .write_all(b"HEAD /\xFF HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .expect("write a request line that is not UTF-8");
    stream.flush().expect("flush the request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the 400 response");
    let (head, body) = response
        .split_once("\r\n\r\n")
        .expect("the 400 must have a header block");
    assert!(
        head.starts_with("HTTP/1.1 400"),
        "a HEAD unreadable line must still be 400:\n{head}"
    );
    assert!(
        body.is_empty(),
        "a HEAD 400 must not carry a body, got: {body:?}"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_depth_limit_is_reported_in_the_index() {
    let _serial = server_lock();
    let root = scratch("depth");
    let mut deep = root.clone();
    // MAX_DEPTH directory levels are walked; the next one is past the bound.
    for _ in 0..=MAX_DEPTH {
        deep = deep.join("level");
        std::fs::create_dir_all(&deep).expect("create a nested directory");
    }
    std::fs::write(deep.join("deep.rb"), "constant D to 1\n").expect("write the deep file");
    std::fs::write(root.join("shallow.rb"), "constant S to 1\n").expect("write the shallow file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, index_page) = request(address, "GET", "/");
    assert_eq!(status, 200, "the truncated index must still be served");
    assert!(
        index_page.contains("shallow.rb"),
        "a file inside the bound must be listed:\n{index_page}"
    );
    assert!(
        !index_page.contains("deep.rb"),
        "a file past MAX_DEPTH ({MAX_DEPTH}) must not be listed:\n{index_page}"
    );
    assert!(
        index_page.contains("truncated"),
        "the index must say the listing is truncated:\n{index_page}"
    );
    assert!(
        !index_page.contains("No Redblue source files were found."),
        "a truncated listing is not an empty tree:\n{index_page}"
    );

    server.shutdown().expect("shut the server down");
}

#[cfg(unix)]
#[test]
fn edge_doc_server_skips_a_filename_that_is_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let _serial = server_lock();
    let root = scratch("non_utf8_name");
    std::fs::write(root.join("good.rb"), "constant G to 1\n").expect("write a good source file");
    std::fs::write(
        root.join(OsStr::from_bytes(b"weird_\xFF.rb")),
        "constant W to 1\n",
    )
    .expect("write a file whose name is not UTF-8");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, index_page) = request(address, "GET", "/");
    assert_eq!(status, 200, "the index must still be served");
    assert!(
        index_page.contains("good.rb"),
        "a UTF-8 name must still be listed:\n{index_page}"
    );
    assert!(
        !index_page.contains('\u{FFFD}'),
        "a name that is not UTF-8 must not be listed with replacement characters:\n{index_page}"
    );
    assert!(
        !index_page.contains("weird_"),
        "a name that is not UTF-8 must not be linked:\n{index_page}"
    );

    // The lossy link the index used to emit must not resolve either.
    let (status, _, _) = request(address, "GET", "/doc/weird_%EF%BF%BD.rb.html");
    assert_eq!(
        status, 404,
        "a replacement-character route names no file this server serves"
    );

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_excluded_directories_are_not_served() {
    let _serial = server_lock();
    let root = scratch("excluded_routes");
    std::fs::create_dir_all(root.join("target")).expect("create a build-product directory");
    std::fs::write(root.join("target/deep.rb"), "constant D to 1\n")
        .expect("write a file inside the build-product directory");
    std::fs::write(root.join(".hidden.rb"), "constant H to 1\n")
        .expect("write a hidden source file");
    std::fs::write(root.join("listed.rb"), "constant L to 1\n")
        .expect("write a documented source file");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, index_page) = request(address, "GET", "/");
    assert_eq!(status, 200, "the index must still be served");
    assert!(
        index_page.contains("listed.rb"),
        "an ordinary file must be listed:\n{index_page}"
    );
    assert!(
        !index_page.contains("target/deep.rb") && !index_page.contains(".hidden.rb"),
        "excluded entries must not be listed:\n{index_page}"
    );

    for path in ["/doc/target/deep.rb.html", "/doc/.hidden.rb.html"] {
        let (status, _, _) = request(address, "GET", path);
        assert_eq!(
            status, 404,
            "a file the index never lists must not be served at {path}"
        );
    }

    server.shutdown().expect("shut the server down");
}

#[cfg(unix)]
#[test]
fn edge_doc_server_internal_symlinks_are_404() {
    let _serial = server_lock();
    let root = scratch("internal_symlinks");
    std::fs::write(root.join("real.rb"), "/// Real.\nconstant R to 1\n")
        .expect("write the real source file");
    std::fs::write(root.join(".hidden.rb"), "constant H to 1\n")
        .expect("write a hidden source file");
    std::fs::create_dir_all(root.join("target")).expect("create the excluded directory");
    std::fs::write(root.join("target/gen.rb"), "constant G to 1\n")
        .expect("write a file inside the excluded directory");
    std::fs::create_dir_all(root.join("sub")).expect("create the real subdirectory");
    std::fs::write(root.join("sub/mod.rb"), "constant M to 1\n")
        .expect("write a file in the real subdirectory");
    std::os::unix::fs::symlink("real.rb", root.join("alias.rb"))
        .expect("link a listed file from an unlisted name");
    std::os::unix::fs::symlink(".hidden.rb", root.join("hidden_alias.rb"))
        .expect("link an excluded hidden file");
    std::os::unix::fs::symlink("target/gen.rb", root.join("target_alias.rb"))
        .expect("link a file under an excluded directory");
    std::os::unix::fs::symlink("sub", root.join("linked")).expect("link a real directory");

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, index_page) = request(address, "GET", "/");
    assert_eq!(status, 200, "the index must still be served");
    assert!(
        index_page.contains("real.rb") && index_page.contains("sub/mod.rb"),
        "genuine files must be listed:\n{index_page}"
    );
    for name in ["alias.rb", "hidden_alias.rb", "target_alias.rb", "linked"] {
        assert!(
            !index_page.contains(name),
            "a symlink must not be listed as documentation: {name}\n{index_page}"
        );
    }

    let (status, _, _) = request(address, "GET", "/doc/real.rb.html");
    assert_eq!(status, 200, "the real file must still be served");

    for path in [
        "/doc/alias.rb.html",
        "/doc/hidden_alias.rb.html",
        "/doc/target_alias.rb.html",
        "/doc/linked/mod.rb.html",
    ] {
        let (status, _, _) = request(address, "GET", path);
        assert_eq!(
            status, 404,
            "a symlink route the index never lists must not be served at {path}"
        );
    }

    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_overlong_header_line_is_431() {
    let _serial = server_lock();
    let root = scratch("long_header");
    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let mut stream = TcpStream::connect(address).expect("connect to the doc server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set the read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .expect("set the write timeout");
    let raw_request = format!(
        "GET / HTTP/1.1\r\nHost: localhost\r\nX-Big: {}\r\nConnection: close\r\n\r\n",
        "a".repeat(9 * 1024)
    );
    let _ = stream.write_all(raw_request.as_bytes());
    stream.flush().expect("flush the overlong header");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the 431 response");
    assert!(
        response.starts_with("HTTP/1.1 431"),
        "an overlong header line must be refused with 431, not served:\n{response}"
    );

    let (status, _, _) = request(address, "GET", "/");
    assert_eq!(
        status, 200,
        "an overlong header must not stop the server from serving again"
    );
    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_too_many_headers_is_431() {
    let _serial = server_lock();
    let root = scratch("many_headers");
    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let mut stream = TcpStream::connect(address).expect("connect to the doc server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set the read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .expect("set the write timeout");
    let mut flood = String::from("GET / HTTP/1.1\r\n");
    for index in 0..=100 {
        flood.push_str(&format!("X-{index}: value\r\n"));
    }
    flood.push_str("Connection: close\r\n\r\n");
    stream
        .write_all(flood.as_bytes())
        .expect("write the header flood");
    stream.flush().expect("flush the header flood");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read the 431 response");
    assert!(
        response.starts_with("HTTP/1.1 431"),
        "more than 100 header lines must be refused with 431, not served:\n{response}"
    );

    let (status, _, _) = request(address, "GET", "/");
    assert_eq!(
        status, 200,
        "a header flood must not stop the server from serving again"
    );
    server.shutdown().expect("shut the server down");
}

#[test]
fn edge_doc_server_bridge_budget_counts_json_escapes() {
    let _serial = server_lock();
    let root = scratch("bridge_escapes");
    // Every 0x01 byte becomes a six-byte `\u0001` escape, so these sources are
    // well under MAX_BRIDGE_BYTES raw yet their escaped bridge is past it.
    let control = "\u{1}".repeat((MAX_DOC_BYTES as usize) / 2);
    let count = 3;
    for index in 0..count {
        std::fs::write(root.join(format!("file{index}.rb")), format!("{control}\n"))
            .expect("write a control-byte source file");
    }
    assert!(
        count * control.len() < MAX_BRIDGE_BYTES,
        "the raw sources must fit inside the bridge budget"
    );

    let mut server = DocServer::start(&root, 0).expect("start the documentation server");
    let address = server.address();

    let (status, _, index_page) = request(address, "GET", "/");
    assert_eq!(
        status, 200,
        "the index lists paths only, so it must still answer:\n{index_page}"
    );

    let (status, _, body) = request(address, "GET", "/playground.json");
    assert_eq!(
        status, 500,
        "a bridge whose escaped bytes pass MAX_BRIDGE_BYTES must be refused:\n{body}"
    );
    assert!(
        body.contains(&MAX_BRIDGE_BYTES.to_string()) && body.contains("bridge"),
        "the 500 must name the bridge budget:\n{body}"
    );

    server.shutdown().expect("shut the server down");
}
