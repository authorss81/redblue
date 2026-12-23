//! `rb upgrade` / `rb update` and the out-of-date notice.
//!
//! The updater's network and filesystem edges are exercised through the pure
//! helpers in `redblue::upgrade`; the two command surfaces are driven through
//! the real binary. Nothing here touches the network, so the suite is
//! deterministic and offline.

use std::path::Path;
use std::process::{Command, Output};

use redblue::upgrade::{
    asset_name_for, backup_path, checksum_asset_name, install_binary, is_newer, notice,
    notice_allowed, parse_upgrade_args, parse_version, staging_path, verify_download, Release,
    UpdateCache, Version, CACHE_TTL_SECS,
};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_rb")
}

fn run(args: &[&str]) -> Output {
    Command::new(binary())
        .args(args)
        .env_remove("RB_NO_UPDATE_CHECK")
        .env_remove("RB_UPDATE_CACHE")
        .output()
        .expect("the rb binary should start")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn version(major: u64, minor: u64, patch: u64) -> Version {
    Version {
        major,
        minor,
        patch,
    }
}

#[test]
fn upgrade_help_documents_check_and_version() {
    for command in ["upgrade", "update"] {
        let output = run(&[command, "--help"]);
        assert!(
            output.status.success(),
            "`rb {command} --help` should succeed, stderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let help = stdout_of(&output);
        assert!(
            help.contains("--check"),
            "`rb {command} --help` must document --check, got:\n{help}"
        );
        assert!(
            help.contains("--version"),
            "`rb {command} --help` must document --version, got:\n{help}"
        );
    }
}

#[test]
fn edge_version_parse_rejects_empty_and_malformed() {
    for bad in [
        "",
        "v",
        "V",
        "1",
        "1.2",
        "1.2.3.4",
        "1.x.3",
        "1..3",
        "1.2.",
        "-1.2.3",
        "1.2.3-beta",
        "  ",
        "18446744073709551616.0.0",
    ] {
        let parsed = parse_version(bad);
        assert!(
            parsed.is_err(),
            "parse_version({bad:?}) must fail, got {parsed:?}"
        );
    }
}

#[test]
fn edge_version_parsing_boundaries() {
    assert_eq!(parse_version("0.0.0").unwrap(), version(0, 0, 0));
    assert_eq!(parse_version("v1.2.3").unwrap(), version(1, 2, 3));
    assert_eq!(parse_version("V9.8.7").unwrap(), version(9, 8, 7));
    assert_eq!(parse_version(" 10.20.30 ").unwrap(), version(10, 20, 30));
    // Leading zeroes still name the same number rather than being refused.
    assert_eq!(parse_version("01.002.0003").unwrap(), version(1, 2, 3));
    // The largest u64 is accepted; one past it is not (see the reject test).
    let max = u64::MAX;
    assert_eq!(
        parse_version(&format!("{max}.{max}.{max}")).unwrap(),
        Version {
            major: max,
            minor: max,
            patch: max
        }
    );
}

#[test]
fn edge_version_comparison_is_lexicographic() {
    assert!(is_newer(&version(0, 9, 9), &version(0, 10, 0)));
    assert!(is_newer(&version(0, 15, 1), &version(0, 15, 2)));
    assert!(is_newer(&version(0, 999, 999), &version(1, 0, 0)));
    assert!(!is_newer(&version(1, 2, 3), &version(1, 2, 3)));
    assert!(!is_newer(&version(1, 2, 4), &version(1, 2, 3)));
}

#[test]
fn edge_asset_selection_by_platform() {
    // Only the combinations the release workflow actually builds are mapped.
    assert_eq!(asset_name_for("windows", "x86_64").unwrap(), "rb.exe");
    assert_eq!(asset_name_for("Windows", "AMD64").unwrap(), "rb.exe");
    assert_eq!(asset_name_for("linux", "x86_64").unwrap(), "rb");
    assert_eq!(checksum_asset_name("rb.exe"), "rb.exe.sha256");

    // Unsupported architectures must be refused, not silently mapped onto the
    // x86_64 Linux asset.
    assert!(asset_name_for("linux", "aarch64").is_err());
    assert!(asset_name_for("linux", "arm64").is_err());
    assert!(asset_name_for("windows", "aarch64").is_err());

    // The release workflow has no macOS leg at all.
    assert!(asset_name_for("macos", "aarch64").is_err());
    assert!(asset_name_for("macos", "x86_64").is_err());
    assert!(asset_name_for("darwin", "arm64").is_err());

    assert!(asset_name_for("plan9", "x86_64").is_err());
    assert!(asset_name_for("linux", "mips").is_err());
}

#[test]
fn edge_outdated_notice_only_for_older_versions() {
    let current = version(0, 15, 1);
    let message = notice(&current, &version(0, 16, 0)).expect("a newer version must be noticed");
    assert!(
        message.contains("Your rb version is old"),
        "the notice must say the version is old, got:\n{message}"
    );
    assert!(
        message.contains("run `rb upgrade`"),
        "the notice must name the command that fixes it, got:\n{message}"
    );
    assert!(
        message.contains("v0.16.0"),
        "the notice must name the new version, got:\n{message}"
    );

    assert!(notice(&current, &current).is_none());
    assert!(notice(&current, &version(0, 15, 0)).is_none());
}

#[test]
fn edge_notice_suppressed_in_ci_and_non_terminal() {
    assert!(notice_allowed(false, true));
    assert!(!notice_allowed(true, true));
    assert!(!notice_allowed(false, false));
    assert!(!notice_allowed(true, false));
}

#[test]
fn edge_cache_ttl_throttles_checks() {
    let cache = UpdateCache {
        latest: Some(version(0, 16, 0)),
        checked_at: 1_000,
        notified: None,
    };
    assert!(cache.fresh(1_000, CACHE_TTL_SECS));
    assert!(cache.fresh(1_000 + CACHE_TTL_SECS - 1, CACHE_TTL_SECS));
    assert!(!cache.fresh(1_000 + CACHE_TTL_SECS, CACHE_TTL_SECS));
    assert!(!cache.fresh(1_000 + CACHE_TTL_SECS + 5, CACHE_TTL_SECS));
    // A clock that moved backwards must not force a fresh network check.
    assert!(cache.fresh(900, CACHE_TTL_SECS));

    let rendered = cache.render();
    assert_eq!(UpdateCache::parse(&rendered).unwrap(), cache);

    let empty_latest = UpdateCache {
        latest: None,
        checked_at: 42,
        notified: Some(version(0, 15, 0)),
    };
    assert_eq!(
        UpdateCache::parse(&empty_latest.render()).unwrap(),
        empty_latest
    );
}

#[test]
fn edge_notice_is_throttled_after_the_first_print() {
    let current = version(0, 15, 1);
    let latest = version(0, 16, 0);
    let mut cache = UpdateCache {
        latest: Some(latest),
        checked_at: 1,
        notified: None,
    };
    assert!(
        cache.should_notify(&current, &latest),
        "a newer release must be announced once"
    );
    cache.notified = Some(latest);
    assert!(
        !cache.should_notify(&current, &latest),
        "the same release must not be announced again"
    );
    assert!(
        cache.should_notify(&current, &version(0, 17, 0)),
        "a still newer release must be announced again"
    );
    assert!(
        !cache.should_notify(&latest, &latest),
        "an up-to-date binary must never be told it is old"
    );
}

#[test]
fn edge_cache_parse_rejects_malformed_state() {
    assert!(UpdateCache::parse("").is_err());
    assert!(UpdateCache::parse("latest=0.16.0\n").is_err());
    assert!(UpdateCache::parse("checked_at=soon\n").is_err());
    assert!(UpdateCache::parse("latest=not-a-version\nchecked_at=1\n").is_err());
    assert!(UpdateCache::parse("checked_at=1\nnotified=nope\n").is_err());
}

#[test]
fn edge_windows_self_replace_staging_paths() {
    let windows = Path::new("C:\\tools\\rb.exe");
    assert!(
        staging_path(windows)
            .to_string_lossy()
            .ends_with("rb.exe.new"),
        "the staged Windows binary must keep the .exe suffix: {:?}",
        staging_path(windows)
    );
    assert!(
        backup_path(windows)
            .to_string_lossy()
            .ends_with("rb.exe.old"),
        "the Windows backup must keep the .exe suffix: {:?}",
        backup_path(windows)
    );

    let unix = Path::new("/usr/local/bin/rb");
    assert_eq!(
        staging_path(unix),
        Path::new("/usr/local/bin/rb.new").to_path_buf()
    );
    assert_eq!(
        backup_path(unix),
        Path::new("/usr/local/bin/rb.old").to_path_buf()
    );
}

#[test]
fn edge_install_replaces_the_destination_and_removes_staging() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/upgrade-install-success");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("fixture directory");

    let executable = root.join(if cfg!(windows) { "rb.exe" } else { "rb" });
    std::fs::write(&executable, b"old binary").expect("fixture binary");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))
            .expect("fixture permissions");
    }

    install_binary(&executable, b"new binary").expect("a writable binary must be replaced");

    assert_eq!(
        std::fs::read(&executable).expect("installed binary"),
        b"new binary"
    );
    assert!(
        !staging_path(&executable).exists(),
        "the staged file must be gone after the swap"
    );
    assert!(
        !backup_path(&executable).exists(),
        "the backup file must be gone after the swap"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&executable)
            .expect("installed metadata")
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(
            mode, 0o700,
            "the replacement must keep the running binary's mode"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn edge_install_rejects_a_staging_collision() {
    // A directory named like the staged file makes the write fail, which must
    // be reported rather than panicking.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/upgrade-install-rejects");
    let root = root.as_path();
    let _ = std::fs::remove_dir_all(root);
    std::fs::create_dir_all(staging_path(root)).expect("fixture directory");
    let result = install_binary(root, b"not a binary");
    assert!(
        result.is_err(),
        "install_binary must report a staging collision, got {result:?}"
    );
    let _ = std::fs::remove_dir_all(staging_path(root));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
#[cfg(unix)]
fn edge_install_rejects_a_read_only_directory() {
    use std::os::unix::fs::PermissionsExt;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/upgrade-install-readonly");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("fixture directory");
    let executable = root.join("rb");
    std::fs::write(&executable, b"old binary").expect("fixture binary");

    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o500))
        .expect("make the directory read-only");
    let result = install_binary(&executable, b"new binary");
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
        .expect("restore the directory permissions");

    assert!(
        result.is_err(),
        "install_binary must report an unwritable directory, got {result:?}"
    );
    assert_eq!(
        std::fs::read(&executable).expect("the original binary must survive"),
        b"old binary"
    );
    assert!(
        !staging_path(&executable).exists(),
        "a failed install must not leave a staged file behind"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn edge_download_rejects_empty_and_corrupt_bytes() {
    assert!(verify_download(&[], None).is_err());
    assert!(verify_download(&[], Some(&"a".repeat(64))).is_err());
    // Fail closed: a non-empty body with no published checksum is refused.
    assert!(verify_download(b"abc", None).is_err());

    // SHA-256 of "abc".
    let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(verify_download(b"abc", Some(digest)).is_ok());
    // A conventional `hash  filename` checksum file is accepted too.
    assert!(verify_download(b"abc", Some(&format!("{digest}  rb"))).is_ok());
    // GitHub's release JSON spells the same digest as `sha256:<hex>`.
    assert!(verify_download(b"abc", Some(&format!("sha256:{digest}"))).is_ok());

    assert!(verify_download(b"abd", Some(digest)).is_err());
    assert!(verify_download(b"abc", Some("not-a-digest")).is_err());
    assert!(verify_download(b"abc", Some(&"0".repeat(64))).is_err());
}

#[test]
fn edge_release_json_parsing_selects_assets() {
    let json = r#"{
        "tag_name": "v0.16.0",
        "assets": [
            {"name": "rb", "browser_download_url": "https://example.invalid/rb"},
            {"name": "rb.exe", "browser_download_url": "https://example.invalid/rb.exe"},
            {"name": "rb.sha256", "browser_download_url": "https://example.invalid/rb.sha256"}
        ]
    }"#;
    let release = Release::parse(json).expect("the sample release JSON should parse");
    assert_eq!(release.tag, version(0, 16, 0));
    assert_eq!(release.assets.len(), 3);
    assert_eq!(
        release.asset("rb").map(|asset| asset.url.as_str()),
        Some("https://example.invalid/rb")
    );
    assert_eq!(
        release.asset("rb.exe").map(|asset| asset.name.as_str()),
        Some("rb.exe")
    );
    assert!(release.asset("missing").is_none());
}

#[test]
fn edge_release_json_from_recorded_github_response_keeps_nested_assets() {
    // A recorded response from
    // https://api.github.com/repos/authorss81/redblue/releases/latest. Each
    // asset nests an `uploader` object before `browser_download_url`, which is
    // exactly the shape a brace-scanning parser truncates.
    let json = include_str!("fixtures/github_release_v0.15.1.json");
    let release = Release::parse(json).expect("the recorded GitHub response must parse");

    assert_eq!(release.tag, version(0, 15, 1));
    assert_eq!(
        release.assets.len(),
        2,
        "both published assets must survive the nested uploader objects, got {:?}",
        release.assets
    );

    let rb = release
        .asset("rb")
        .expect("the release publishes a Linux binary named rb");
    assert!(
        rb.url.contains("/download/v0.15.1/rb"),
        "the asset URL must be read past the nested uploader, got {}",
        rb.url
    );
    let digest = rb
        .digest
        .as_deref()
        .expect("GitHub publishes a digest for every asset");
    assert!(
        digest.starts_with("sha256:") && digest.len() == "sha256:".len() + 64,
        "the recorded digest must be a sha256:<hex> value, got {digest}"
    );

    let compiler = release
        .asset("compiler.rbc")
        .expect("the release publishes compiler.rbc");
    assert!(compiler.digest.is_some());
    assert!(release.asset("missing").is_none());
}

#[test]
fn edge_release_json_handles_a_string_ending_in_an_escaped_backslash() {
    // The `note` value ends with a literal backslash (`\\` in JSON). A
    // splitter that only looks at the previous character treats the closing
    // quote as escaped, stays "in string", and then drops every following
    // comma and brace.
    let json = r#"{
        "tag_name": "v0.16.0",
        "note": "ends with a backslash\\",
        "assets": [
            {"name": "rb", "browser_download_url": "https://example.invalid/rb"}
        ]
    }"#;
    let release =
        Release::parse(json).expect("a trailing escaped backslash must not stall parsing");
    assert_eq!(release.tag, version(0, 16, 0));
    assert_eq!(
        release.asset("rb").map(|asset| asset.url.as_str()),
        Some("https://example.invalid/rb")
    );
}

#[test]
fn edge_release_json_rejects_deep_nesting() {
    // An untrusted response must not recurse until the stack overflows.
    let deep = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
    let error = Release::parse(&deep).expect_err("deeply nested JSON must be refused");
    assert!(
        error.contains("nesting"),
        "the refusal must name the nesting limit, got: {error}"
    );

    let nested_objects = format!(
        "{}{}",
        "{\"a\":".repeat(10_000),
        "1".to_string() + &"}".repeat(10_000)
    );
    assert!(
        Release::parse(&nested_objects).is_err(),
        "deeply nested objects must be refused"
    );
}

#[test]
fn edge_release_json_rejects_missing_or_bad_tag() {
    assert!(Release::parse("").is_err());
    assert!(Release::parse("{}").is_err());
    assert!(Release::parse(r#"{"tag_name": "not-a-version", "assets": []}"#).is_err());
}

#[test]
fn edge_upgrade_args_parse_check_and_version() {
    let check = parse_upgrade_args(&["--check".to_string()]).expect("--check parses");
    assert!(check.check);
    assert_eq!(check.version, None);
    assert!(!check.help);

    let pinned = parse_upgrade_args(&[
        "--version".to_string(),
        "v0.16.0".to_string(),
        "--check".to_string(),
    ])
    .expect("--version with a tag parses");
    assert!(pinned.check);
    assert_eq!(pinned.version, Some(version(0, 16, 0)));

    let inline =
        parse_upgrade_args(&["--version=v0.17.0".to_string()]).expect("--version=tag parses");
    assert_eq!(inline.version, Some(version(0, 17, 0)));

    let help = parse_upgrade_args(&["--help".to_string()]).expect("--help parses");
    assert!(help.help);
}

#[test]
fn edge_upgrade_args_reject_unknown_or_incomplete_flags() {
    assert!(parse_upgrade_args(&["--bogus".to_string()]).is_err());
    assert!(parse_upgrade_args(&["--version".to_string()]).is_err());
    assert!(parse_upgrade_args(&["--version".to_string(), "nope".to_string()]).is_err());
}

#[test]
fn edge_upgrade_cli_rejects_unknown_flag_without_network() {
    for command in ["upgrade", "update"] {
        let output = run(&[command, "--bogus"]);
        assert!(
            !output.status.success(),
            "`rb {command} --bogus` must fail, stdout:\n{}",
            stdout_of(&output)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("does not take"),
            "`rb {command} --bogus` must explain the unknown flag, stderr:\n{stderr}"
        );
    }
}

#[test]
fn edge_update_alias_rejects_unknown_flag_with_upgrade_parser() {
    let output = run(&["update", "--bogus"]);
    assert!(
        !output.status.success(),
        "`rb update --bogus` must fail, stdout:\n{}",
        stdout_of(&output)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("rb upgrade does not take '--bogus'"),
        "`rb update --bogus` must reach the self-updater's argument parser, stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("No Redblue project found"),
        "an unknown flag must not be mistaken for a package command, stderr:\n{stderr}"
    );
}

#[test]
fn edge_update_alias_refuses_bare_separator_and_missing_flag_value() {
    for malformed in [
        &["update", "--"][..],
        &["update", "--registry"][..],
        &["update", "--cache"][..],
        &["update", "--registry", "--check"][..],
        &["update", "--cache", "--help"][..],
    ] {
        let output = run(malformed);
        assert!(
            !output.status.success(),
            "`rb {}` must fail rather than run a package command, stdout:\n{}",
            malformed.join(" "),
            stdout_of(&output)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        let expected = format!("rb upgrade does not take '{}'", malformed[1]);
        assert!(
            stderr.contains(&expected),
            "`rb {}` must reach the self-updater's argument parser with '{expected}', \
             stderr:\n{stderr}",
            malformed.join(" ")
        );
    }
}

#[test]
fn edge_update_alias_rejects_bare_positional_with_upgrade_parser() {
    for args in [&["update", "Foo"][..], &["update", "Foo", "--check"][..]] {
        let output = run(args);
        assert!(
            !output.status.success(),
            "`rb {}` must fail rather than run a package command, stdout:\n{}",
            args.join(" "),
            stdout_of(&output)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("rb upgrade does not take 'Foo'"),
            "`rb {}` must stay on the self-updater path and name the positional, \
             stderr:\n{stderr}",
            args.join(" ")
        );
        assert!(
            !stderr.contains("takes no package names"),
            "a bare positional must not select the package updater, stderr:\n{stderr}"
        );
    }
}
