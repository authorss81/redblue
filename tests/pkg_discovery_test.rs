//! Category/domain package discovery CLI: `rb search --category`,
//! `rb pkg list --kind` and `rb pkg info` over local and remote registries.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_rb")
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/tmp/pkg-discovery-test")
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

fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(binary())
        .args(args)
        .current_dir(dir)
        .env("RB_CACHE_DIR", dir.join("cache"))
        .env_remove("RB_REGISTRY")
        .env_remove("REDBLUE_REGISTRY")
        .env_remove("RB_PKG_REGISTRY")
        .env_remove("RB_TRUSTED_KEYS")
        .env_remove("REDBLUE_TRUSTED_KEYS")
        .env_remove("RB_TRUSTED_KEY")
        .env_remove("RB_PROVENANCE_KEYS")
        .output()
        .expect("rb should start")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn index_path(root: &Path, name: &str) -> PathBuf {
    let lower = name.to_ascii_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    let relative = if chars.len() >= 4 {
        format!(
            "index/{}/{}/{}.json",
            chars[..2].iter().collect::<String>(),
            chars[2..4].iter().collect::<String>(),
            lower
        )
    } else if chars.len() == 3 {
        format!(
            "index/{}/{}/{}.json",
            chars[..2].iter().collect::<String>(),
            chars[2..3].iter().collect::<String>(),
            lower
        )
    } else {
        format!("index/{lower}.json")
    };
    root.join(relative)
}

#[test]
fn edge_search_category_crypto_lists_matching_package_metadata() {
    let base = scratch("search-category");
    let registry = base.join("registry");
    write(
        &registry.join("taxonomy/crypto/primitives.json"),
        r#"{
            "domain": "crypto",
            "category": "primitives",
            "concepts": [
                {
                    "id": "crypto.primitives.fnv_crc32",
                    "canonical_name": "crypto_crc32",
                    "title": "IEEE CRC-32 Checksum & FNV-1a Hash Primitives"
                }
            ]
        }"#,
    );
    write(
        &registry.join("capabilities/crypto.primitives.fnv_crc32.json"),
        r#"{
            "concept_id": "crypto.primitives.fnv_crc32",
            "package": "crypto_crc32",
            "capabilities": ["crypto.primitives.fnv_crc32"]
        }"#,
    );
    write(
        &index_path(&registry, "crypto_crc32"),
        r#"{
            "name": "crypto_crc32",
            "description": "IEEE CRC-32 and FNV-1a primitives",
            "license": "MIT",
            "domain": "crypto",
            "verified": true,
            "versions": [
                {
                    "version": "1.0.0",
                    "url": "/crypto_crc32-1.0.0.rb",
                    "sha256": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                }
            ]
        }"#,
    );

    let output = run_in(
        &base,
        &[
            "search",
            "--category",
            "crypto",
            "--registry",
            registry.to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "rb search --category crypto failed:\nstdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );
    let out = stdout(&output);
    assert!(
        out.contains("crypto_crc32")
            && out.contains("1.0.0")
            && out.contains("MIT")
            && out.contains("IEEE CRC-32 and FNV-1a primitives")
            && out.contains("verified"),
        "category search must list name, version, license, summary and verified status:\n{out}"
    );
}

fn json_output(output: &Output) -> serde_json::Value {
    serde_json::from_str(&stdout(output)).expect("command should emit valid JSON")
}

#[test]
fn pkg_list_kind_lists_domain_packages_with_limit_and_deterministic_json() {
    let base = scratch("pkg-list-kind");
    let registry = base.join("registry");
    write(
        &registry.join("taxonomy/data/formats.json"),
        r#"{
            "domain": "data",
            "category": "formats",
            "concepts": [
                {
                    "id": "data.formats.json_parser",
                    "canonical_name": "data_json_parser",
                    "title": "JSON parser"
                },
                {
                    "id": "data.formats.yaml_parser",
                    "canonical_name": "data_yaml_parser",
                    "title": "YAML parser"
                }
            ]
        }"#,
    );
    write(
        &index_path(&registry, "data_json_parser"),
        r#"{
            "name": "data_json_parser",
            "description": "Deterministic JSON parser",
            "license": "MIT",
            "domain": "data",
            "verified": true,
            "versions": [
                {
                    "version": "2.0.0",
                    "url": "/data_json_parser-2.0.0.rb",
                    "sha256": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "dependencies": ["data_lexer"]
                }
            ]
        }"#,
    );
    write(
        &index_path(&registry, "data_yaml_parser"),
        r#"{
            "name": "data_yaml_parser",
            "description": "YAML subset parser",
            "license": "Apache-2.0",
            "domain": "data",
            "versions": [
                {
                    "version": "0.1.0",
                    "url": "/data_yaml_parser-0.1.0.rb",
                    "sha256": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                }
            ]
        }"#,
    );

    let registry_text = registry.to_str().unwrap();
    let all = run_in(
        &base,
        &[
            "pkg",
            "list",
            "--kind",
            "data",
            "--json",
            "--registry",
            registry_text,
        ],
    );
    assert!(
        all.status.success(),
        "rb pkg list --kind data --json failed:\nstdout:\n{}\nstderr:\n{}",
        stdout(&all),
        stderr(&all)
    );
    let first_json = json_output(&all);
    let items = first_json.as_array().expect("list JSON must be an array");
    assert_eq!(
        items.len(),
        2,
        "both data packages should be listed: {first_json}"
    );
    assert_eq!(items[0]["name"], "data_json_parser");
    assert_eq!(items[0]["version"], "2.0.0");
    assert_eq!(items[0]["license"], "MIT");
    assert_eq!(items[0]["domain"], "data");
    assert_eq!(items[0]["verified"], true);
    assert_eq!(items[0]["dependencies"][0], "data_lexer");
    assert_eq!(
        items[0]["sha256"],
        "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    );
    assert_eq!(items[1]["name"], "data_yaml_parser");
    assert_eq!(items[1]["verified"], false);

    let repeated = run_in(
        &base,
        &[
            "pkg",
            "list",
            "--kind=data",
            "--json",
            "--registry",
            registry_text,
        ],
    );
    assert!(repeated.status.success());
    assert_eq!(
        stdout(&all),
        stdout(&repeated),
        "repeated JSON discovery must be byte-for-byte deterministic"
    );

    let limited = run_in(
        &base,
        &[
            "pkg",
            "list",
            "--kind",
            "data",
            "--limit",
            "1",
            "--json",
            "--registry",
            registry_text,
        ],
    );
    assert!(
        limited.status.success(),
        "rb pkg list --limit 1 failed: {}",
        stderr(&limited)
    );
    let limited_json = json_output(&limited);
    assert_eq!(
        limited_json.as_array().map(Vec::len),
        Some(1),
        "limit must truncate the listing: {limited_json}"
    );
    assert_eq!(limited_json[0]["name"], "data_json_parser");

    let text = run_in(
        &base,
        &["pkg", "list", "--kind", "data", "--registry", registry_text],
    );
    assert!(text.status.success());
    let rendered = stdout(&text);
    assert!(
        rendered.contains("data_json_parser 2.0.0")
            && rendered.contains("data_yaml_parser 0.1.0")
            && rendered.contains("verified: yes")
            && rendered.contains("verified: no"),
        "text listing must include versions and verification status:\n{rendered}"
    );

    let filtered = run_in(
        &base,
        &[
            "search",
            "yaml",
            "--category",
            "data",
            "--json",
            "--registry",
            registry_text,
        ],
    );
    assert!(
        filtered.status.success(),
        "rb search yaml --category data failed: {}",
        stderr(&filtered)
    );
    let filtered_json = json_output(&filtered);
    assert_eq!(
        filtered_json.as_array().map(Vec::len),
        Some(1),
        "the positional query must filter the category listing: {filtered_json}"
    );
    assert_eq!(filtered_json[0]["name"], "data_yaml_parser");
}

#[test]
fn pkg_info_reports_versions_dependencies_capabilities_and_checksum() {
    let base = scratch("pkg-info");
    let registry = base.join("registry");
    write(
        &registry.join("capabilities/data.formats.foo.json"),
        r#"{
            "concept_id": "data.formats.foo",
            "package": "Foo",
            "capabilities": ["data.formats.foo"]
        }"#,
    );
    write(
        &index_path(&registry, "Foo"),
        r#"{
            "name": "Foo",
            "description": "Foo package",
            "license": "MIT",
            "domain": "data",
            "concept_id": "data.formats.foo",
            "versions": [
                {
                    "version": "1.0.0",
                    "url": "/Foo-1.0.0.rb",
                    "sha256": "sha256:1111111111111111111111111111111111111111111111111111111111111111",
                    "dependencies": ["Bar"]
                },
                {
                    "version": "2.0.0",
                    "url": "/Foo-2.0.0.rb",
                    "sha256": "sha256:2222222222222222222222222222222222222222222222222222222222222222",
                    "dependencies": {
                        "Bar": "^1",
                        "Baz": "1.0.0"
                    },
                    "capabilities": ["data.formats.foo.v2"]
                }
            ]
        }"#,
    );
    let registry_text = registry.to_str().unwrap();
    let latest = run_in(&base, &["pkg", "info", "Foo", "--registry", registry_text]);
    assert!(
        latest.status.success(),
        "rb pkg info Foo failed:\nstdout:\n{}\nstderr:\n{}",
        stdout(&latest),
        stderr(&latest)
    );
    let out = stdout(&latest);
    assert!(
        out.contains("name: Foo")
            && out.contains("latest: 2.0.0")
            && out.contains("version: 2.0.0")
            && out.contains("versions: 1.0.0, 2.0.0")
            && out.contains("license: MIT")
            && out.contains("summary: Foo package")
            && out.contains("domain: data")
            && out.contains(
                "sha256: sha256:2222222222222222222222222222222222222222222222222222222222222222"
            )
            && out.contains("dependencies: Bar, Baz")
            && out.contains("capabilities: data.formats.foo, data.formats.foo.v2"),
        "info must report versions, metadata, dependencies, capabilities and checksum:\n{out}"
    );

    let pinned = run_in(
        &base,
        &[
            "pkg-info-placeholder",
            "--version",
            "1.0.0",
            "--registry",
            registry_text,
        ],
    );
    assert!(
        !pinned.status.success(),
        "an unknown top-level command must still be rejected"
    );

    let pinned = run_in(
        &base,
        &[
            "pkg",
            "info",
            "Foo",
            "--version",
            "1.0.0",
            "--json",
            "--registry",
            registry_text,
        ],
    );
    assert!(
        pinned.status.success(),
        "rb pkg info Foo --version 1.0.0 failed: {}",
        stderr(&pinned)
    );
    let json = json_output(&pinned);
    assert_eq!(json["name"], "Foo");
    assert_eq!(json["version"], "1.0.0");
    assert_eq!(json["latest"], "2.0.0");
    assert_eq!(json["versions"], serde_json::json!(["1.0.0", "2.0.0"]));
    assert_eq!(json["dependencies"], serde_json::json!(["Bar"]));
    assert_eq!(
        json["capabilities"],
        serde_json::json!(["data.formats.foo"])
    );
    assert_eq!(
        json["sha256"],
        "sha256:1111111111111111111111111111111111111111111111111111111111111111"
    );
    assert_eq!(json["license"], "MIT");
    assert_eq!(json["description"], "Foo package");
}

#[test]
fn local_module_registry_is_discoverable_without_taxonomy_metadata() {
    let base = scratch("local-modules");
    let registry = base.join("registry");
    write(
        &registry.join("modules/data_kv/1.0.0/data_kv.rb"),
        "module data_kv\nend\n",
    );
    write(
        &registry.join("modules/web_only/1.0.0/web_only.rb"),
        "module web_only\nend\n",
    );
    let registry_text = registry.to_str().unwrap();
    let list = run_in(
        &base,
        &["pkg", "list", "--kind", "data", "--registry", registry_text],
    );
    assert!(
        list.status.success(),
        "local module discovery failed: {}",
        stderr(&list)
    );
    let out = stdout(&list);
    assert!(
        out.contains("data_kv 1.0.0") && !out.contains("web_only"),
        "local module discovery should include only the requested domain prefix:\n{out}"
    );

    let info = run_in(
        &base,
        &["pkg", "info", "data_kv", "--registry", registry_text],
    );
    assert!(
        info.status.success(),
        "info fallback for a local module failed: {}",
        stderr(&info)
    );
    assert!(
        stdout(&info).contains("name: data_kv")
            && stdout(&info).contains("versions: 1.0.0")
            && stdout(&info).contains("sha256: sha256:"),
        "local module info should include computed checksum:\n{}",
        stdout(&info)
    );
}

#[test]
fn edge_discovery_rejects_invalid_domains_shapes_and_versions() {
    let base = scratch("discovery-errors");
    let registry = base.join("registry");
    fs::create_dir_all(&registry).unwrap();
    write(
        &index_path(&registry, "Foo"),
        r#"{
            "name": "Foo",
            "versions": [
                {
                    "version": "1.0.0",
                    "url": "/Foo-1.0.0.rb",
                    "sha256": "sha256:3333333333333333333333333333333333333333333333333333333333333333"
                }
            ]
        }"#,
    );
    let registry_text = registry.to_str().unwrap();

    let bad_domain = run_in(
        &base,
        &["search", "--category", "bogus", "--registry", registry_text],
    );
    assert!(!bad_domain.status.success(), "an unknown domain must fail");
    let err = stderr(&bad_domain);
    assert!(
        err.contains("bogus")
            && err.contains("not a package domain")
            && err.contains("data")
            && err.contains("crypto"),
        "unknown domain error should name the domain and valid choices:\n{err}"
    );

    let missing_kind = run_in(&base, &["pkg", "list", "--registry", registry_text]);
    assert!(
        !missing_kind.status.success(),
        "pkg list without --kind must fail"
    );
    let err = stderr(&missing_kind);
    assert!(
        err.contains("rb pkg list needs --kind <domain>") && err.contains("crypto"),
        "missing kind error should explain the flag and domains:\n{err}"
    );

    let bad_limit = run_in(
        &base,
        &[
            "pkg",
            "list",
            "--kind",
            "data",
            "--limit",
            "two",
            "--registry",
            registry_text,
        ],
    );
    assert!(
        !bad_limit.status.success(),
        "a non-numeric --limit must fail"
    );
    assert!(
        stderr(&bad_limit).contains("--limit 'two' is not a non-negative number"),
        "bad limit error should name the value, got:\n{}",
        stderr(&bad_limit)
    );

    let missing_name = run_in(&base, &["pkg", "info", "--registry", registry_text]);
    assert!(
        !missing_name.status.success(),
        "pkg info without a name must fail"
    );
    assert!(
        stderr(&missing_name).contains("rb pkg info needs exactly one package name"),
        "missing info name error should state the shape, got:\n{}",
        stderr(&missing_name)
    );

    let missing_package = run_in(
        &base,
        &["pkg", "info", "Missing", "--registry", registry_text],
    );
    assert!(
        !missing_package.status.success(),
        "an unknown package must fail"
    );
    let err = stderr(&missing_package);
    assert!(
        err.contains("Missing") && err.contains("not found"),
        "missing package error should name the package:\n{err}"
    );

    let missing_version = run_in(
        &base,
        &[
            "pkg",
            "info",
            "Foo",
            "--version",
            "9.9.9",
            "--registry",
            registry_text,
        ],
    );
    assert!(
        !missing_version.status.success(),
        "an unknown version must fail"
    );
    let err = stderr(&missing_version);
    assert!(
        err.contains("Foo") && err.contains("9.9.9") && err.contains("1.0.0"),
        "unknown version error should name the package, requested version and available versions:\n{err}"
    );

    let bad_version = run_in(
        &base,
        &[
            "pkg",
            "info",
            "Foo",
            "--version",
            "not-a-version",
            "--registry",
            registry_text,
        ],
    );
    assert!(
        !bad_version.status.success(),
        "a malformed version must fail"
    );
    assert!(
        !stderr(&bad_version).contains("panicked"),
        "malformed version must be a clean error, got:\n{}",
        stderr(&bad_version)
    );
}

#[test]
fn edge_malformed_taxonomy_index_and_checksum_are_named_errors() {
    let base = scratch("malformed-discovery");
    let registry = base.join("registry");
    write(&registry.join("taxonomy/web/http.json"), "{ not valid json");
    let registry_text = registry.to_str().unwrap();
    let malformed_taxonomy = run_in(
        &base,
        &["search", "--category", "web", "--registry", registry_text],
    );
    assert!(
        !malformed_taxonomy.status.success(),
        "a malformed taxonomy must fail discovery"
    );
    let err = stderr(&malformed_taxonomy);
    assert!(
        err.contains("taxonomy") && err.contains("JSON"),
        "malformed taxonomy should be a named JSON error:\n{err}"
    );

    let registry2 = base.join("registry2");
    write(&index_path(&registry2, "Foo"), "{ not valid json");
    let malformed_index = run_in(
        &base,
        &[
            "pkg",
            "info",
            "Foo",
            "--registry",
            registry2.to_str().unwrap(),
        ],
    );
    assert!(
        !malformed_index.status.success(),
        "a malformed index must fail info"
    );
    let err = stderr(&malformed_index);
    assert!(
        err.contains("Foo") && err.contains("JSON"),
        "malformed index should be a named JSON error:\n{err}"
    );

    let registry3 = base.join("registry3");
    write(
        &index_path(&registry3, "Foo"),
        r#"{
            "name": "Foo",
            "versions": [
                {
                    "version": "1.0.0",
                    "url": "/Foo-1.0.0.rb",
                    "sha256": "not-a-sha"
                }
            ]
        }"#,
    );
    let malformed_sha = run_in(
        &base,
        &[
            "pkg",
            "info",
            "Foo",
            "--registry",
            registry3.to_str().unwrap(),
        ],
    );
    assert!(
        !malformed_sha.status.success(),
        "a malformed checksum must fail info"
    );
    let err = stderr(&malformed_sha);
    assert!(
        err.contains("Foo") && err.contains("SHA-256"),
        "malformed checksum error should name the package and checksum field:\n{err}"
    );
}

#[test]
fn edge_discovery_rejects_flags_that_do_not_apply_to_the_command() {
    let base = scratch("discovery-flag-errors");
    let registry = base.join("registry");
    let manifest = "name app\nversion 0.1.0\n";
    write(&base.join("redblue.manifest"), manifest);
    write(
        &index_path(&registry, "Foo"),
        r#"{
            "name": "Foo",
            "domain": "data",
            "versions": [
                {
                    "version": "1.0.0",
                    "url": "/Foo-1.0.0.rb",
                    "sha256": "sha256:3333333333333333333333333333333333333333333333333333333333333333"
                },
                {
                    "version": "2.0.0",
                    "url": "/Foo-2.0.0.rb",
                    "sha256": "sha256:4444444444444444444444444444444444444444444444444444444444444444"
                }
            ]
        }"#,
    );
    let registry_text = registry.to_str().unwrap();
    let cases: &[(&[&str], &str)] = &[
        (
            &[
                "pkg",
                "add",
                "Foo",
                "--version",
                "1.2.0",
                "--registry",
                registry_text,
            ],
            "rb add does not take --version",
        ),
        (
            &[
                "pkg",
                "install",
                "Foo",
                "--limit",
                "5",
                "--registry",
                registry_text,
            ],
            "rb install does not take --limit",
        ),
        (
            &["pkg", "update", "--json", "--registry", registry_text],
            "rb update does not take --json",
        ),
        (
            &[
                "pkg",
                "remove",
                "Foo",
                "--category",
                "data",
                "--registry",
                registry_text,
            ],
            "rb remove does not take --category",
        ),
        (
            &[
                "search",
                "--category",
                "data",
                "--version",
                "2.0.0",
                "--registry",
                registry_text,
            ],
            "rb search does not take --version",
        ),
        (
            &[
                "pkg",
                "list",
                "--kind",
                "data",
                "--version",
                "2.0.0",
                "--registry",
                registry_text,
            ],
            "rb list does not take --version",
        ),
        (
            &[
                "pkg",
                "info",
                "Foo",
                "--category",
                "data",
                "--registry",
                registry_text,
            ],
            "rb info does not take --category",
        ),
    ];
    for (args, expected) in cases {
        let rendered_args = args.join(" ");
        let output = run_in(&base, args);
        assert!(
            !output.status.success(),
            "`rb {rendered_args}` must be rejected, stdout:\n{}",
            stdout(&output)
        );
        let err = stderr(&output);
        assert!(
            err.contains(expected),
            "`rb {rendered_args}` should report '{expected}', got:\n{err}"
        );
        assert!(
            !err.contains("Usage:"),
            "`rb {rendered_args}` must fail with a named error, got:\n{err}"
        );
    }
    assert_eq!(
        fs::read_to_string(base.join("redblue.manifest")).unwrap(),
        manifest,
        "rejected flags must leave redblue.manifest untouched"
    );
    assert!(
        !base.join("redblue.lock").exists(),
        "rejected flags must not create a lockfile"
    );
}

#[test]
fn edge_directory_discovery_skips_malformed_unrelated_index_entries() {
    let base = scratch("discovery-skip-unrelated");
    let registry = base.join("registry");
    write(
        &registry.join("taxonomy/data/formats.json"),
        r#"{
            "domain": "data",
            "category": "formats",
            "concepts": [
                {
                    "id": "data.formats.json_parser",
                    "canonical_name": "data_json_parser",
                    "title": "JSON parser"
                }
            ]
        }"#,
    );
    write(
        &index_path(&registry, "data_json_parser"),
        r#"{
            "name": "data_json_parser",
            "description": "Deterministic JSON parser",
            "license": "MIT",
            "domain": "data",
            "verified": true,
            "versions": [
                {
                    "version": "1.0.0",
                    "url": "/data_json_parser-1.0.0.rb",
                    "sha256": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                }
            ]
        }"#,
    );
    write(&index_path(&registry, "zz_broken"), "{ not valid json");
    write(
        &index_path(&registry, "zz_versionless"),
        r#"{
            "name": "zz_versionless",
            "domain": "web",
            "versions": [
                {
                    "url": "/zz_versionless-1.0.0.rb"
                }
            ]
        }"#,
    );
    let output = run_in(
        &base,
        &[
            "search",
            "--category",
            "data",
            "--registry",
            registry.to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "unrelated malformed index entries must not abort data discovery:\nstdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );
    let out = stdout(&output);
    assert!(
        out.contains("data_json_parser 1.0.0") && !out.contains("zz_broken"),
        "discovery should list only the valid requested-domain package:\n{out}"
    );
}

#[test]
fn edge_untrusted_and_tampered_provenance_are_distinguished() {
    let base = scratch("provenance-status");
    let (index, _digest) = signed_web_router_index();
    let registry = base.join("registry");
    write(&index_path(&registry, "web_router"), &index);
    let registry_text = registry.to_str().unwrap();

    let untrusted = run_in(
        &base,
        &[
            "pkg",
            "info",
            "web_router",
            "--json",
            "--registry",
            registry_text,
        ],
    );
    assert!(
        untrusted.status.success(),
        "untrusted info should still render safely: {}",
        stderr(&untrusted)
    );
    let untrusted_json = json_output(&untrusted);
    assert_eq!(untrusted_json["verified"], false);
    assert_eq!(
        untrusted_json["provenance"], "untrusted",
        "a key outside the trusted set must be reported as untrusted: {untrusted_json}"
    );

    let public_key = test_public_key_hex();
    let envs = [("RB_TRUSTED_KEYS", public_key.as_str())];
    let verified = run_in_env(
        &base,
        &[
            "pkg",
            "info",
            "web_router",
            "--json",
            "--registry",
            registry_text,
        ],
        &envs,
    );
    assert!(
        verified.status.success(),
        "verified info failed: {}",
        stderr(&verified)
    );
    let verified_json = json_output(&verified);
    assert_eq!(verified_json["verified"], true);
    assert_eq!(verified_json["provenance"], "verified");

    let tampered_registry = base.join("tampered-registry");
    let tampered_index = index.replace("/web_router-1.0.0.rbl", "/web_router-1.0.1.rbl");
    assert_ne!(
        tampered_index, index,
        "the signed url must be present for the tamper fixture"
    );
    write(
        &index_path(&tampered_registry, "web_router"),
        &tampered_index,
    );
    let tampered = run_in_env(
        &base,
        &[
            "pkg",
            "info",
            "web_router",
            "--json",
            "--registry",
            tampered_registry.to_str().unwrap(),
        ],
        &envs,
    );
    assert!(
        tampered.status.success(),
        "tampered info should render with an invalid provenance status: {}",
        stderr(&tampered)
    );
    let tampered_json = json_output(&tampered);
    assert_eq!(tampered_json["verified"], false);
    assert_eq!(
        tampered_json["provenance"], "invalid",
        "a signature over a mutated url must be reported as invalid: {tampered_json}"
    );
}

#[test]
fn edge_remote_discovery_without_taxonomy_is_a_named_error() {
    let base = scratch("remote-discovery-no-taxonomy");
    let server = TestServer::start(|_request| Reply::status(404, "Not Found"));
    let output = run_in(
        &base,
        &[
            "search",
            "--category",
            "web",
            "--registry",
            server.url.as_str(),
        ],
    );
    assert!(
        !output.status.success(),
        "an online registry without taxonomy must not report an empty catalogue, stdout:\n{}",
        stdout(&output)
    );
    let err = stderr(&output);
    assert!(
        err.contains("did not publish taxonomy") && err.contains("taxonomy") && err.contains("web"),
        "missing remote taxonomy should be a named error:\n{err}"
    );
}

#[test]
fn edge_taxonomy_path_infers_category_metadata() {
    let base = scratch("taxonomy-category-inference");
    let registry = base.join("registry");
    write(
        &registry.join("taxonomy/data/formats.json"),
        r#"{
            "domain": "data",
            "concepts": [
                {
                    "canonical_name": "data_inferred",
                    "title": "Package relying on path metadata"
                }
            ]
        }"#,
    );
    write(
        &index_path(&registry, "data_inferred"),
        r#"{
            "name": "data_inferred",
            "description": "Category comes from taxonomy path",
            "domain": "data",
            "versions": [
                {
                    "version": "1.0.0",
                    "url": "/data_inferred-1.0.0.rbl",
                    "sha256": "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
                }
            ]
        }"#,
    );
    let output = run_in(
        &base,
        &[
            "search",
            "--category",
            "data",
            "--json",
            "--registry",
            registry.to_str().unwrap(),
        ],
    );
    assert!(
        output.status.success(),
        "path-inferred taxonomy discovery failed: {}",
        stderr(&output)
    );
    let json = json_output(&output);
    let categories = json[0]["categories"]
        .as_array()
        .expect("categories should be a JSON array");
    assert!(
        categories.iter().any(|value| value == "formats"),
        "the taxonomy path category must reach discovery output: {json}"
    );
    assert!(
        categories.iter().any(|value| value == "data"),
        "the requested domain must remain a category: {json}"
    );
}

#[test]
fn edge_discovery_rejects_oversized_taxonomy() {
    let base = scratch("oversized-taxonomy");
    let registry = base.join("registry");
    let mut concepts = Vec::new();
    for index in 0..129 {
        concepts.push(format!(
            r#"{{"canonical_name": "data_pkg_{index:03}", "title": "Package {index}"}}"#
        ));
    }
    write(
        &registry.join("taxonomy/data/formats.json"),
        &format!(
            r#"{{"domain": "data", "concepts": [{}]}}"#,
            concepts.join(",")
        ),
    );
    let output = run_in(
        &base,
        &[
            "search",
            "--category",
            "data",
            "--registry",
            registry.to_str().unwrap(),
        ],
    );
    assert!(
        !output.status.success(),
        "an oversized taxonomy must be refused instead of resolving every hint"
    );
    let err = stderr(&output);
    assert!(
        err.contains("discovery limit") && err.contains("concept hints"),
        "oversized taxonomy failure should be a named bounded-discovery error:\n{err}"
    );
}

#[test]
fn edge_remote_discovery_dedupes_capabilities_and_stops_at_limit() {
    let base = scratch("remote-limit-dedupe");
    let taxonomy = r#"{
        "domain": "data",
        "concepts": [
            {
                "id": "data.formats.shared",
                "canonical_name": "data_alpha"
            },
            {
                "id": "data.formats.shared",
                "canonical_name": "data_beta"
            }
        ]
    }"#;
    let capability = r#"{
        "concept_id": "data.formats.shared",
        "capabilities": ["data.formats.shared"]
    }"#;
    let alpha = r#"{
        "name": "data_alpha",
        "domain": "data",
        "versions": [
            {
                "version": "1.0.0",
                "url": "/data_alpha-1.0.0.rbl",
                "sha256": "sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
            }
        ]
    }"#;
    let beta = r#"{
        "name": "data_beta",
        "domain": "data",
        "versions": [
            {
                "version": "1.0.0",
                "url": "/data_beta-1.0.0.rbl",
                "sha256": "sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"
            }
        ]
    }"#;
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/taxonomy/data/formats.json" => Reply::ok(taxonomy),
        "/capabilities/data.formats.shared.json" => Reply::ok(capability),
        "/index/da/ta/data_alpha.json" => Reply::ok(alpha),
        "/index/da/ta/data_beta.json" => Reply::ok(beta),
        _ => Reply::status(404, "Not Found"),
    });
    let output = run_in(
        &base,
        &[
            "pkg",
            "list",
            "--kind",
            "data",
            "--limit",
            "1",
            "--json",
            "--registry",
            server.url.as_str(),
        ],
    );
    assert!(
        output.status.success(),
        "bounded remote discovery failed: {}",
        stderr(&output)
    );
    let json = json_output(&output);
    assert_eq!(json.as_array().map(Vec::len), Some(1), "{json}");
    assert_eq!(json[0]["name"], "data_alpha");
    let requests = server.requests();
    let capability_requests = requests
        .iter()
        .filter(|request| request.path == "/capabilities/data.formats.shared.json")
        .count();
    assert_eq!(
        capability_requests, 1,
        "duplicate concept ids must fetch the capability document once: {requests:?}"
    );
    assert!(
        requests
            .iter()
            .any(|request| request.path == "/index/da/ta/data_alpha.json"),
        "the first candidate index should be resolved: {requests:?}"
    );
    assert!(
        requests
            .iter()
            .all(|request| request.path != "/index/da/ta/data_beta.json"),
        "resolving must stop once --limit results are known: {requests:?}"
    );
}

// --- Minimal loopback HTTP harness for remote discovery / ETag / offline ---

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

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
}

impl Reply {
    fn ok(body: impl Into<Vec<u8>>) -> Reply {
        Reply {
            status: 200,
            reason: "OK",
            headers: Vec::new(),
            body: body.into(),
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
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        reply.body.len()
    ));
    stream.write_all(head.as_bytes())?;
    stream.write_all(&reply.body)?;
    stream.flush()
}

const TEST_SIGNING_SEED: [u8; 32] = [7u8; 32];
const TEST_PUBLISHER: &str = "redblue-test-registry";

fn signing_key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&TEST_SIGNING_SEED)
}

fn test_public_key_hex() -> String {
    hex::encode(signing_key().verifying_key().to_bytes())
}

fn signed_web_router_index() -> (String, String) {
    let body = b"module web_router\nend\n";
    let digest = redblue::manifest::content_digest(body);
    let url = "/web_router-1.0.0.rbl";
    let payload = redblue::registry::provenance_payload(
        "web_router",
        "1.0.0",
        &digest,
        url,
        TEST_PUBLISHER,
        redblue::registry::ProvenanceManifest {
            sha256: None,
            digest: None,
            url: None,
        },
    );
    use ed25519_dalek::Signer;
    let key = signing_key();
    let signature = hex::encode(key.sign(payload.as_bytes()).to_bytes());
    let public_key = test_public_key_hex();
    let index = format!(
        r#"{{
            "name": "web_router",
            "description": "HTTP router for Redblue",
            "license": "MIT",
            "domain": "web",
            "concept_id": "web.http.router",
            "versions": [
                {{
                    "version": "1.0.0",
                    "url": "{url}",
                    "sha256": "{digest}",
                    "dependencies": ["web_request"],
                    "provenance": {{
                        "publisher": "{TEST_PUBLISHER}",
                        "algorithm": "ed25519",
                        "public_key": "{public_key}",
                        "signature": "{signature}"
                    }}
                }}
            ]
        }}"#
    );
    (index, digest)
}

fn run_in_env(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut command = Command::new(binary());
    command
        .args(args)
        .current_dir(dir)
        .env("RB_CACHE_DIR", dir.join("cache"))
        .env_remove("RB_REGISTRY")
        .env_remove("REDBLUE_REGISTRY")
        .env_remove("RB_PKG_REGISTRY")
        .env_remove("RB_TRUSTED_KEYS")
        .env_remove("REDBLUE_TRUSTED_KEYS")
        .env_remove("RB_TRUSTED_KEY")
        .env_remove("RB_PROVENANCE_KEYS");
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("rb should start")
}

#[test]
fn remote_discovery_caches_documents_with_etags_and_works_offline() {
    let base = scratch("remote-discovery");
    let (index, _digest) = signed_web_router_index();
    let taxonomy = r#"{
        "domain": "web",
        "category": "http",
        "concepts": [
            {
                "id": "web.http.router",
                "canonical_name": "web_router",
                "title": "HTTP Router"
            }
        ]
    }"#;
    let capability = r#"{
        "concept_id": "web.http.router",
        "package": "web_router",
        "capabilities": ["web.http.router"]
    }"#;
    let mut server = TestServer::start(move |request| match request.path.as_str() {
        "/taxonomy/web/http.json" => match request.if_none_match.as_deref() {
            Some("\"tax-v1\"") => Reply::status(304, "Not Modified").with_etag("\"tax-v1\""),
            _ => Reply::ok(taxonomy).with_etag("\"tax-v1\""),
        },
        "/capabilities/web.http.router.json" => match request.if_none_match.as_deref() {
            Some("\"cap-v1\"") => Reply::status(304, "Not Modified").with_etag("\"cap-v1\""),
            _ => Reply::ok(capability).with_etag("\"cap-v1\""),
        },
        "/index/we/b_/web_router.json" => match request.if_none_match.as_deref() {
            Some("\"idx-v1\"") => Reply::status(304, "Not Modified").with_etag("\"idx-v1\""),
            _ => Reply::ok(index.clone()).with_etag("\"idx-v1\""),
        },
        _ => Reply::status(404, "Not Found"),
    });
    let public_key = test_public_key_hex();
    let envs = [("RB_TRUSTED_KEYS", public_key.as_str())];
    let args = [
        "search",
        "--category",
        "web",
        "--registry",
        server.url.as_str(),
    ];

    let first = run_in_env(&base, &args, &envs);
    assert!(
        first.status.success(),
        "remote category discovery failed:\nstdout:\n{}\nstderr:\n{}",
        stdout(&first),
        stderr(&first)
    );
    let first_out = stdout(&first);
    assert!(
        first_out.contains("web_router 1.0.0")
            && first_out.contains("MIT")
            && first_out.contains("HTTP router for Redblue")
            && first_out.contains("verified: yes"),
        "remote discovery must list package metadata and provenance status:\n{first_out}"
    );
    let requests_after_first = server.requests();
    for path in [
        "/taxonomy/web/http.json",
        "/capabilities/web.http.router.json",
        "/index/we/b_/web_router.json",
    ] {
        assert!(
            requests_after_first
                .iter()
                .any(|request| request.path == path && request.method == "GET"),
            "remote discovery should fetch {path}: {requests_after_first:?}"
        );
    }

    let second = run_in_env(&base, &args, &envs);
    assert!(
        second.status.success(),
        "second remote discovery failed: {}",
        stderr(&second)
    );
    assert_eq!(stdout(&first), stdout(&second));
    let requests_after_second = server.requests();
    let taxonomy_request = requests_after_second
        .iter()
        .rev()
        .find(|request| request.path == "/taxonomy/web/http.json")
        .expect("a second taxonomy request should have been made");
    assert_eq!(
        taxonomy_request.if_none_match.as_deref(),
        Some("\"tax-v1\""),
        "a second online discovery must send the cached ETag"
    );

    let json_before_offline = run_in_env(
        &base,
        &[
            "pkg",
            "info",
            "web_router",
            "--json",
            "--registry",
            server.url.as_str(),
        ],
        &envs,
    );
    assert!(
        json_before_offline.status.success(),
        "remote info --json failed: {}",
        stderr(&json_before_offline)
    );
    let remote_json = json_output(&json_before_offline);
    assert_eq!(remote_json["name"], "web_router");
    assert_eq!(remote_json["verified"], true);
    assert_eq!(remote_json["provenance"], "verified");
    assert_eq!(remote_json["publisher"], TEST_PUBLISHER);
    assert_eq!(remote_json["capabilities"][0], "web.http.router");
    assert_eq!(remote_json["dependencies"][0], "web_request");

    server.stop();
    let offline = run_in_env(
        &base,
        &[
            "search",
            "--category",
            "web",
            "--registry",
            server.url.as_str(),
            "--offline",
        ],
        &envs,
    );
    assert!(
        offline.status.success(),
        "offline discovery from cache failed:\nstdout:\n{}\nstderr:\n{}",
        stdout(&offline),
        stderr(&offline)
    );
    assert_eq!(
        first_out,
        stdout(&offline),
        "offline discovery must return the cached online result"
    );

    let offline_info = run_in_env(
        &base,
        &[
            "pkg",
            "info",
            "web_router",
            "--json",
            "--registry",
            server.url.as_str(),
            "--offline",
        ],
        &envs,
    );
    assert!(
        offline_info.status.success(),
        "offline cached info failed: {}",
        stderr(&offline_info)
    );
    assert_eq!(
        stdout(&json_before_offline),
        stdout(&offline_info),
        "offline info must return the cached online result"
    );

    let fresh = scratch("remote-discovery-empty-cache");
    let miss = run_in_env(
        &fresh,
        &[
            "search",
            "--category",
            "web",
            "--registry",
            server.url.as_str(),
            "--offline",
        ],
        &envs,
    );
    assert!(
        !miss.status.success(),
        "offline discovery without a cached taxonomy must fail"
    );
    let err = stderr(&miss);
    assert!(
        err.contains("Offline registry cache miss") && err.contains("web"),
        "offline cache miss should be a named error:\n{err}"
    );

    let miss_info = run_in_env(
        &fresh,
        &[
            "pkg",
            "info",
            "web_router",
            "--registry",
            server.url.as_str(),
            "--offline",
        ],
        &envs,
    );
    assert!(
        !miss_info.status.success(),
        "offline info without a cached index must fail"
    );
    assert!(
        stderr(&miss_info).contains("Offline registry cache miss"),
        "offline info cache miss should be named:\n{}",
        stderr(&miss_info)
    );
}
