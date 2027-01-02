//! `rb build`: validate a build target and emit an artifact this build can
//! actually execute.
//!
//! Four output families are runnable:
//!
//! - `bytecode` emits the ordinary `.rbc` encoding, run with `rb vm`.
//! - the current host triple emits a self-contained native executable: a copy
//!   of this `rb` binary with the program's bytecode appended in a trailer, so
//!   `./program.rba` runs the program directly, with no `rb` on `PATH`.
//! - `wasm32-unknown-unknown` and `wasm32-wasip1` emit a standalone core
//!   WebAssembly module directly from the compiled bytecode, using
//!   [`crate::bytecode::wasm_emit`]. `wasm32-wasip2` names the Component Model
//!   preview-2 target and is refused until that component emitter exists.
//!
//! Aliases such as `wasm32` or `wasm32-wasi` are refused before the source is
//! read, naming the canonical target to use instead. A foreign host triple is
//! refused for the same reason: this build has no native code-generation
//! backend for another machine.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::bytecode;
use crate::bytecode::jit::{
    AotRelocation, AotRelocationKind, AotSymbol, JitError, NativeOutput, NativeProgram,
};
use crate::bytecode::wasm_emit::{self, WasmTarget};

/// The magic that marks a native executable carrying an appended program.
const EMBEDDED_MAGIC: &[u8; 8] = b"RBLDEXE1";

/// The smallest possible trailer: the magic, the metadata length and the
/// bytecode length, each with an empty payload.
const EMBEDDED_TRAILER_MIN: u64 = 8 + 4 + 8;

/// The most escaped source bytes a Host artifact may embed in its metadata
/// trailer. The trailer length field is a `u32`, and an explicit cap rejects an
/// oversized source with a clean error well before it can overflow that field
/// or balloon the executable. `--no-embed-source` builds without the field.
const MAX_EMBEDDED_SOURCE_BYTES: usize = 16 * 1024 * 1024;

/// Magic prefixing an AOT native payload inside a `RBLDEXE1` trailer.
const AOT_MAGIC: &[u8; 8] = b"RBAOT001";
/// Fixed size of an AOT payload header: magic, chunk length, code length,
/// relocation count and payload checksum.
const AOT_HEADER_LEN: usize = 8 + 4 + 4 + 4 + 8;
/// Encoded size of one AOT relocation: offset, kind tag and symbol/block id.
const AOT_RELOCATION_LEN: usize = 9;

/// The canonical host triples this build knows about.
const KNOWN_HOST_TRIPLES: [&str; 10] = [
    "x86_64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-gnu",
    "aarch64-unknown-linux-musl",
    "armv7-unknown-linux-gnueabihf",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
    "x86_64-pc-windows-gnu",
];

/// The target a build was asked to produce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildTarget {
    /// Portable Redblue bytecode (`.rbc`).
    Bytecode,
    /// A standalone WebAssembly module (`.wasm`).
    Wasm(WasmTarget),
    /// A native executable for the current host triple (`.rba`).
    Host(String),
}

impl BuildTarget {
    /// The canonical spelling written into artifact metadata.
    pub fn canonical(&self) -> &str {
        match self {
            BuildTarget::Bytecode => "bytecode",
            BuildTarget::Wasm(target) => target.triple(),
            BuildTarget::Host(triple) => triple,
        }
    }

    fn extension(&self) -> &'static str {
        match self {
            BuildTarget::Bytecode => "rbc",
            BuildTarget::Wasm(_) => "wasm",
            BuildTarget::Host(_) => "rba",
        }
    }

    fn format_label(&self) -> &'static str {
        match self {
            BuildTarget::Bytecode => "redblue-bytecode",
            BuildTarget::Wasm(_) => "webassembly-module",
            BuildTarget::Host(_) => "native-executable",
        }
    }
}

/// The triple of the host this binary is running on, in Rust's canonical
/// `arch-vendor-os-env` spelling for the common platforms.
///
/// The Linux spelling depends on the C library this `rb` was linked against: a
/// musl-hosted binary that reported `-gnu` would stamp an artifact with a triple
/// it cannot run on, and would refuse its own genuine triple as foreign.
pub fn host_triple() -> String {
    let env = if cfg!(target_os = "linux") {
        if cfg!(target_env = "musl") {
            "musl"
        } else if cfg!(target_abi = "eabihf") {
            "gnueabihf"
        } else {
            "gnu"
        }
    } else if cfg!(target_os = "windows") {
        if cfg!(target_env = "gnu") {
            "gnu"
        } else {
            "msvc"
        }
    } else {
        ""
    };
    host_triple_for(std::env::consts::OS, std::env::consts::ARCH, env)
}

fn host_triple_for(os: &str, arch: &str, env: &str) -> String {
    match os {
        "linux" => format!("{arch}-unknown-linux-{env}"),
        "macos" => format!("{arch}-apple-darwin"),
        "windows" => format!("{arch}-pc-windows-{env}"),
        other => format!("{arch}-unknown-{other}"),
    }
}

/// The canonical host triples this build accepts, always including the current
/// host first.
pub fn host_triples() -> Vec<String> {
    let host = host_triple();
    let mut triples = vec![host.clone()];
    for triple in KNOWN_HOST_TRIPLES {
        if triple != host {
            triples.push(triple.to_string());
        }
    }
    triples
}

fn valid_targets_message() -> String {
    let host = host_triple();
    format!(
        "bytecode, wasm32-unknown-unknown, wasm32-wasip1 and the host triple {host} (host aliases: host, native, linux-x64, linux-arm64, windows-x64, windows-arm64, macos-x64, macos-arm64)"
    )
}

fn not_producible_message(canonical: &str, host: &str) -> String {
    format!(
        "rb build cannot produce '{canonical}' on this {host} host: this build has no code-generation backend for a foreign host target, and writing an artifact no machine can execute would be worse than refusing. Supported targets: bytecode (.rbc, run with `rb vm`), wasm32-unknown-unknown, wasm32-wasip1 and {host} (.rba, a native executable)"
    )
}

fn wasm_refusal_message(requested: &str, host: &str) -> String {
    format!(
        "rb build cannot produce '{requested}': name the canonical WebAssembly target wasm32-unknown-unknown or wasm32-wasip1 (WASI preview 1). Supported targets: bytecode (.rbc, run with `rb vm`), wasm32-unknown-unknown, wasm32-wasip1 and {host} (.rba, a native executable)"
    )
}

fn wasip2_refusal_message(host: &str) -> String {
    format!(
        "rb build cannot produce 'wasm32-wasip2': this emitter writes core WebAssembly modules for WASI preview 1 (wasm32-wasip1), not WASI preview 2 Component Model components. Use --target wasm32-wasip1; supported targets: bytecode (.rbc), wasm32-unknown-unknown, wasm32-wasip1 and {host} (.rba)"
    )
}

fn unsupported_target_message(requested: &str) -> String {
    format!(
        "unsupported build target '{requested}'; valid targets: {}",
        valid_targets_message()
    )
}

/// Classifies a short platform alias as `(os, arch, canonical)`, where
/// `canonical` names the alias's conventional triple for refusal messages. The
/// alias itself is matched against the host by OS and architecture so a host
/// with a different C library (`musl`, `gnu`, `msvc`, ...) still accepts its
/// own platform alias.
fn host_alias(lowered: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match lowered {
        "linux-x64" | "linux-x86_64" => Some(("linux", "x86_64", "x86_64-unknown-linux-gnu")),
        "linux-arm64" | "linux-aarch64" => Some(("linux", "aarch64", "aarch64-unknown-linux-gnu")),
        "windows-x64" | "windows-x86_64" => Some(("windows", "x86_64", "x86_64-pc-windows-msvc")),
        "windows-arm64" | "windows-aarch64" => {
            Some(("windows", "aarch64", "aarch64-pc-windows-msvc"))
        }
        "macos-x64" | "darwin-x64" | "macos-x86_64" => {
            Some(("macos", "x86_64", "x86_64-apple-darwin"))
        }
        "macos-arm64" | "darwin-arm64" => Some(("macos", "aarch64", "aarch64-apple-darwin")),
        _ => None,
    }
}

fn host_os(host: &str) -> &'static str {
    if host.contains("-windows-") || host.ends_with("-windows") {
        "windows"
    } else if host.contains("-apple-darwin") {
        "macos"
    } else if host.contains("-linux-") || host.ends_with("-linux") {
        "linux"
    } else {
        ""
    }
}

fn host_matches_alias(os: &str, arch: &str, host: &str) -> bool {
    let host_arch = host.split('-').next().unwrap_or(host);
    host_arch == arch && host_os(host) == os
}

fn is_known_host_triple(triple: &str) -> bool {
    KNOWN_HOST_TRIPLES.contains(&triple)
}

fn resolve_target_for(requested: &str, host: &str) -> Result<BuildTarget, String> {
    let lowered = requested.to_ascii_lowercase();
    match lowered.as_str() {
        "bytecode" => return Ok(BuildTarget::Bytecode),
        "wasm32-unknown-unknown" => {
            return Ok(BuildTarget::Wasm(WasmTarget::UnknownUnknown));
        }
        "wasm32-wasip1" => return Ok(BuildTarget::Wasm(WasmTarget::Wasip1)),
        "wasm32-wasip2" => return Err(wasip2_refusal_message(host)),
        "wasm32" | "wasm32-wasi" => {
            return Err(wasm_refusal_message(requested, host));
        }
        _ => {}
    }

    let canonical = match lowered.as_str() {
        "host" | "native" => host.to_string(),
        _ => match host_alias(&lowered) {
            Some((os, arch, _)) if host_matches_alias(os, arch, host) => host.to_string(),
            Some((_, _, triple)) => triple.to_string(),
            None => lowered.clone(),
        },
    };

    if canonical != host {
        return Err(if is_known_host_triple(&canonical) {
            not_producible_message(&canonical, host)
        } else {
            unsupported_target_message(requested)
        });
    }
    Ok(BuildTarget::Host(canonical))
}

/// Resolves a user-written target spelling to a target this build can produce.
///
/// `wasm32`, `wasm32-wasi` and `wasm32-wasip2` are recognised and refused with
/// an explanation; `host`, `native` and the short platform names map onto their
/// canonical host triples, and only the current host triple is producible.
pub fn resolve_target(requested: &str) -> Result<BuildTarget, String> {
    resolve_target_for(requested, &host_triple())
}

#[derive(Debug)]
struct BuildArgs {
    source: Option<String>,
    output: Option<String>,
    output_flag: Option<String>,
    target: Option<String>,
    target_flag: Option<String>,
    native: bool,
    embed_source: bool,
}

fn parse_build_args(rest: &[String]) -> Result<BuildArgs, String> {
    let mut parsed = BuildArgs {
        source: None,
        output: None,
        output_flag: None,
        target: None,
        target_flag: None,
        native: false,
        embed_source: true,
    };
    let mut index = 0;
    let mut options_done = false;

    while index < rest.len() {
        let argument = &rest[index];
        if !options_done && argument == "--" {
            options_done = true;
            index += 1;
            continue;
        }
        if !options_done && (argument == "-o" || argument == "--output") {
            if let Some(first) = &parsed.output_flag {
                return Err(format!(
                    "rb build was given conflicting output flags: {first} and {argument}"
                ));
            }
            index += 1;
            let value = rest
                .get(index)
                .ok_or_else(|| format!("{argument} needs an output file"))?;
            if value.is_empty() || value.starts_with('-') {
                return Err(format!("{argument} needs an output file"));
            }
            parsed.output = Some(value.clone());
            parsed.output_flag = Some(argument.clone());
            index += 1;
            continue;
        }
        if !options_done {
            if let Some(value) = argument.strip_prefix("--output=") {
                if let Some(first) = &parsed.output_flag {
                    return Err(format!(
                        "rb build was given conflicting output flags: {first} and --output"
                    ));
                }
                if value.is_empty() || value.starts_with('-') {
                    return Err("--output needs an output file".to_string());
                }
                parsed.output = Some(value.to_string());
                parsed.output_flag = Some("--output".to_string());
                index += 1;
                continue;
            }
            if argument == "--native" {
                if parsed.native {
                    return Err("rb build was given --native more than once".to_string());
                }
                parsed.native = true;
                index += 1;
                continue;
            }
            if argument == "--no-embed-source" {
                if !parsed.embed_source {
                    return Err("rb build was given --no-embed-source more than once".to_string());
                }
                parsed.embed_source = false;
                index += 1;
                continue;
            }
            if argument == "--target" {
                if let Some(first) = &parsed.target_flag {
                    return Err(format!(
                        "rb build was given conflicting target flags: {first} and --target"
                    ));
                }
                index += 1;
                let value = rest.get(index).ok_or_else(|| {
                    format!(
                        "--target needs a target triple; valid targets: {}",
                        valid_targets_message()
                    )
                })?;
                if value.is_empty() || value.starts_with('-') {
                    return Err(format!(
                        "--target needs a target triple; valid targets: {}",
                        valid_targets_message()
                    ));
                }
                parsed.target = Some(value.clone());
                parsed.target_flag = Some("--target".to_string());
                index += 1;
                continue;
            }
            if let Some(value) = argument.strip_prefix("--target=") {
                if let Some(first) = &parsed.target_flag {
                    return Err(format!(
                        "rb build was given conflicting target flags: {first} and --target"
                    ));
                }
                if value.is_empty() || value.starts_with('-') {
                    return Err(format!(
                        "--target needs a target triple; valid targets: {}",
                        valid_targets_message()
                    ));
                }
                parsed.target = Some(value.to_string());
                parsed.target_flag = Some("--target".to_string());
                index += 1;
                continue;
            }
            if argument.starts_with('-') && argument != "-" {
                return Err(format!("rb build does not take {argument}"));
            }
        }
        if parsed.source.is_some() {
            return Err(format!(
                "rb build takes one source file, and {argument} is a second"
            ));
        }
        parsed.source = Some(argument.clone());
        index += 1;
    }

    Ok(parsed)
}

fn default_output_path(source: &str, target: &BuildTarget) -> String {
    let path = Path::new(source);
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| source.to_string());
    let mut output = PathBuf::new();
    if let Some(parent) = path.parent() {
        output.push(parent);
    }
    output.push(format!("{stem}.{}", target.extension()));
    output.to_string_lossy().into_owned()
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    fnv1a64_parts(&[bytes])
}

fn fnv1a64_parts(parts: &[&[u8]]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in *part {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

fn escape_metadata_value(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn unescape_metadata_value(value: &str) -> Option<String> {
    let mut unescaped = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            unescaped.push(ch);
            continue;
        }
        match chars.next()? {
            '\\' => unescaped.push('\\'),
            'n' => unescaped.push('\n'),
            'r' => unescaped.push('\r'),
            _ => return None,
        }
    }
    Some(unescaped)
}

fn metadata_value(metadata: &str, field: &str) -> Option<String> {
    let prefix = format!("{field}: ");
    metadata
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .and_then(unescape_metadata_value)
}

fn artifact_metadata(
    format: &str,
    target: &str,
    source: &str,
    root: &str,
    bytecode_bytes: usize,
    digest: u64,
) -> String {
    format!(
        "target: {}\nsource: {}\nroot: {}\nformat: {}\nbytecode-bytes: {bytecode_bytes}\ndigest: fnv1a64:{digest:016x}\n",
        escape_metadata_value(target),
        escape_metadata_value(source),
        escape_metadata_value(root),
        escape_metadata_value(format)
    )
}

/// Encodes the build-time AOT payload: the verified bytecode, the machine code
/// emitted for it, and the relocations the loader must patch.
fn encode_aot_payload(
    chunk_payload: &[u8],
    machine_code: &[u8],
    relocations: &[AotRelocation],
) -> Result<Vec<u8>, String> {
    let chunk_len = u32::try_from(chunk_payload.len())
        .map_err(|_| "AOT payload bytecode is too large".to_string())?;
    let code_len = u32::try_from(machine_code.len())
        .map_err(|_| "AOT payload machine code is too large".to_string())?;
    let reloc_count = u32::try_from(relocations.len())
        .map_err(|_| "AOT payload has too many relocations".to_string())?;
    let total = AOT_HEADER_LEN
        .checked_add(chunk_payload.len())
        .and_then(|len| len.checked_add(machine_code.len()))
        .and_then(|len| len.checked_add(relocations.len().checked_mul(AOT_RELOCATION_LEN)?))
        .ok_or_else(|| "AOT payload is too large".to_string())?;
    let mut body = Vec::with_capacity(
        chunk_payload.len() + machine_code.len() + relocations.len() * AOT_RELOCATION_LEN,
    );
    body.extend_from_slice(chunk_payload);
    body.extend_from_slice(machine_code);
    for relocation in relocations {
        body.extend_from_slice(&relocation.offset.to_le_bytes());
        match relocation.kind {
            AotRelocationKind::Trampoline(symbol) => {
                body.push(0);
                body.extend_from_slice(&u32::from(symbol.tag()).to_le_bytes());
            }
            AotRelocationKind::LiveList(block) => {
                body.push(1);
                body.extend_from_slice(&block.to_le_bytes());
            }
        }
    }
    let chunk_len_bytes = chunk_len.to_le_bytes();
    let code_len_bytes = code_len.to_le_bytes();
    let reloc_count_bytes = reloc_count.to_le_bytes();
    let checksum = fnv1a64_parts(&[&chunk_len_bytes, &code_len_bytes, &reloc_count_bytes, &body]);
    let mut payload = Vec::with_capacity(total);
    payload.extend_from_slice(AOT_MAGIC);
    payload.extend_from_slice(&chunk_len_bytes);
    payload.extend_from_slice(&code_len_bytes);
    payload.extend_from_slice(&reloc_count_bytes);
    payload.extend_from_slice(&checksum.to_le_bytes());
    payload.extend_from_slice(&body);
    Ok(payload)
}

/// Decoded view of an AOT payload.
struct DecodedAotPayload<'a> {
    chunk: &'a [u8],
    machine_code: &'a [u8],
    relocations: Vec<AotRelocation>,
}

fn read_aot_u32(bytes: &[u8], cursor: &mut usize) -> Option<u32> {
    let end = cursor.checked_add(4)?;
    let value = u32::from_le_bytes(bytes.get(*cursor..end)?.try_into().ok()?);
    *cursor = end;
    Some(value)
}

/// Decodes and validates an AOT payload. Every length and relocation offset is
/// bounds-checked so a corrupt artifact is reported, never indexed out of
/// bounds.
fn decode_aot_payload(bytes: &[u8]) -> Result<DecodedAotPayload<'_>, String> {
    let magic = bytes
        .get(0..8)
        .ok_or_else(|| "AOT payload is shorter than its magic".to_string())?;
    if magic != AOT_MAGIC {
        return Err("AOT payload magic is not RBAOT001".to_string());
    }
    let mut cursor = 8usize;
    let chunk_len = read_aot_u32(bytes, &mut cursor)
        .ok_or_else(|| "AOT payload has a truncated header".to_string())?
        as usize;
    let code_len = read_aot_u32(bytes, &mut cursor)
        .ok_or_else(|| "AOT payload has a truncated header".to_string())?
        as usize;
    let reloc_count = read_aot_u32(bytes, &mut cursor)
        .ok_or_else(|| "AOT payload has a truncated header".to_string())?
        as usize;
    let checksum_end = cursor
        .checked_add(8)
        .ok_or_else(|| "AOT payload checksum offset overflows".to_string())?;
    let checksum = u64::from_le_bytes(
        bytes
            .get(cursor..checksum_end)
            .ok_or_else(|| "AOT payload has a truncated checksum".to_string())?
            .try_into()
            .map_err(|_| "AOT payload has a truncated checksum".to_string())?,
    );
    cursor = checksum_end;
    let body = bytes
        .get(cursor..)
        .ok_or_else(|| "AOT payload is truncated".to_string())?;
    let expected = fnv1a64_parts(&[
        bytes
            .get(8..20)
            .ok_or_else(|| "AOT payload has a truncated header".to_string())?,
        body,
    ]);
    if expected != checksum {
        return Err(format!(
            "AOT payload checksum mismatch (expected {expected:016x}, found {checksum:016x})"
        ));
    }
    let chunk_end = cursor
        .checked_add(chunk_len)
        .ok_or_else(|| "AOT payload bytecode length overflows".to_string())?;
    let chunk = bytes
        .get(cursor..chunk_end)
        .ok_or_else(|| "AOT payload bytecode is truncated".to_string())?;
    cursor = chunk_end;
    let code_end = cursor
        .checked_add(code_len)
        .ok_or_else(|| "AOT payload machine-code length overflows".to_string())?;
    let machine_code = bytes
        .get(cursor..code_end)
        .ok_or_else(|| "AOT payload machine code is truncated".to_string())?;
    cursor = code_end;
    let relocation_bytes = reloc_count
        .checked_mul(AOT_RELOCATION_LEN)
        .ok_or_else(|| "AOT relocation table length overflows".to_string())?;
    let table_end = cursor
        .checked_add(relocation_bytes)
        .ok_or_else(|| "AOT relocation table length overflows".to_string())?;
    if table_end != bytes.len() {
        return Err("AOT payload has trailing or missing relocation bytes".to_string());
    }
    let mut relocations = Vec::with_capacity(reloc_count);
    for _ in 0..reloc_count {
        let offset = read_aot_u32(bytes, &mut cursor)
            .ok_or_else(|| "AOT relocation entry is truncated".to_string())?;
        let tag = *bytes
            .get(cursor)
            .ok_or_else(|| "AOT relocation entry is truncated".to_string())?;
        cursor = cursor
            .checked_add(1)
            .ok_or_else(|| "AOT relocation cursor overflow".to_string())?;
        let value = read_aot_u32(bytes, &mut cursor)
            .ok_or_else(|| "AOT relocation entry is truncated".to_string())?;
        let kind = match tag {
            0 => {
                let symbol = u8::try_from(value)
                    .ok()
                    .and_then(AotSymbol::from_tag)
                    .ok_or_else(|| format!("AOT relocation names unknown symbol {value}"))?;
                AotRelocationKind::Trampoline(symbol)
            }
            1 => AotRelocationKind::LiveList(value),
            other => {
                return Err(format!("AOT relocation has unknown kind tag {other}"));
            }
        };
        let end = (offset as usize)
            .checked_add(8)
            .ok_or_else(|| "AOT relocation offset overflows".to_string())?;
        if end > machine_code.len() {
            return Err(format!(
                "AOT relocation at offset {offset} is outside {} machine-code bytes",
                machine_code.len()
            ));
        }
        relocations.push(AotRelocation { offset, kind });
    }
    Ok(DecodedAotPayload {
        chunk,
        machine_code,
        relocations,
    })
}

fn embedded_trailer_lengths(metadata_len: usize, payload_len: usize) -> Result<(u32, u64), String> {
    let payload_len = u64::try_from(payload_len)
        .map_err(|_| "program payload is too large to embed in the artifact".to_string())?;
    let metadata_len = u32::try_from(metadata_len).map_err(|_| {
        "artifact metadata is too large to embed (program source exceeds the 4 GiB trailer limit)"
            .to_string()
    })?;
    Ok((metadata_len, payload_len))
}

fn validate_embedded_source_len(escaped_len: usize) -> Result<(), String> {
    if escaped_len > MAX_EMBEDDED_SOURCE_BYTES {
        return Err(format!(
            "program source is too large to embed in the artifact metadata ({escaped_len} escaped \
             bytes exceeds the {MAX_EMBEDDED_SOURCE_BYTES} byte limit); pass --no-embed-source to \
             build without embedded source diagnostics"
        ));
    }
    Ok(())
}

/// Appends the program trailer to an executable image.
///
/// The layout, read from the end of the file, is:
///
/// ```text
/// [ magic "RBLDEXE1" (8) ][ metadata len (u32 LE) ][ bytecode len (u64 LE) ][ metadata ][ bytecode ]
/// ```
fn append_embedded_trailer(base: &[u8], metadata: &str, payload: &[u8]) -> Result<Vec<u8>, String> {
    let (metadata_len, payload_len) = embedded_trailer_lengths(metadata.len(), payload.len())?;
    let mut artifact = Vec::with_capacity(base.len() + payload.len() + metadata.len() + 8 + 4 + 8);
    artifact.extend_from_slice(base);
    artifact.extend_from_slice(payload);
    artifact.extend_from_slice(metadata.as_bytes());
    artifact.extend_from_slice(&payload_len.to_le_bytes());
    artifact.extend_from_slice(&metadata_len.to_le_bytes());
    artifact.extend_from_slice(EMBEDDED_MAGIC);
    Ok(artifact)
}

/// The byte range of the appended program, if this image carries one.
fn embedded_payload_range(bytes: &[u8]) -> Option<std::ops::Range<usize>> {
    let total = bytes.len();
    if u64::try_from(total).ok()? < EMBEDDED_TRAILER_MIN {
        return None;
    }
    if bytes.get(total - 8..)? != EMBEDDED_MAGIC {
        return None;
    }
    let metadata_len = usize::try_from(u32::from_le_bytes(
        bytes.get(total - 12..total - 8)?.try_into().ok()?,
    ))
    .ok()?;
    let payload_len = usize::try_from(u64::from_le_bytes(
        bytes.get(total - 20..total - 12)?.try_into().ok()?,
    ))
    .ok()?;
    let metadata_start = total.checked_sub(20)?.checked_sub(metadata_len)?;
    let payload_start = metadata_start.checked_sub(payload_len)?;
    Some(payload_start..metadata_start)
}

/// The metadata recorded in the appended trailer, if this image carries one.
fn embedded_metadata(bytes: &[u8]) -> Option<&str> {
    let range = embedded_payload_range(bytes)?;
    let metadata_end = bytes.len().checked_sub(20)?;
    std::str::from_utf8(bytes.get(range.end..metadata_end)?).ok()
}

/// The image without its appended program, so a build never nests trailers.
fn strip_embedded_trailer(bytes: &[u8]) -> &[u8] {
    match embedded_payload_range(bytes) {
        Some(range) => &bytes[..range.start],
        None => bytes,
    }
}

fn encode_host_artifact(metadata: &str, payload: &[u8]) -> Result<Vec<u8>, String> {
    let executable = std::env::current_exe().map_err(|error| {
        format!("rb build cannot locate the rb executable to package the program in: {error}")
    })?;
    let image = fs::read(&executable).map_err(|error| {
        format!(
            "rb build cannot read {} to package the program in: {error}",
            executable.display()
        )
    })?;
    append_embedded_trailer(strip_embedded_trailer(&image), metadata, payload)
}

#[cfg(unix)]
fn make_executable(path: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    let mut permissions = fs::metadata(path)
        .map_err(|error| format!("cannot inspect {path}: {error}"))?
        .permissions();
    // Add the execute bits instead of replacing the whole mode: `-o` may name a
    // file the caller already made deliberately restrictive (a `0o600` artifact
    // in a private directory), and building over it must not silently widen it
    // to world-readable `0o755`.
    permissions.set_mode(permissions.mode() | 0o111);
    fs::set_permissions(path, permissions)
        .map_err(|error| format!("cannot mark {path} executable: {error}"))
}

#[cfg(not(unix))]
fn make_executable(_path: &str) -> Result<(), String> {
    Ok(())
}

/// What build-time AOT emission decided for a program.
enum AotEmitDecision {
    /// Emitted non-empty native machine code to embed in the artifact.
    Emit(Box<NativeProgram>),
    /// The program is outside the native subset; fall back to the bytecode VM.
    Fallback,
}

/// Classifies the build-time emitter result.
///
/// Only unsupported-subset rejections are ordinary fallbacks. An invalid IR,
/// resource cap, or executable-memory failure is a backend failure and must be
/// reported to the caller rather than disguised as a working bytecode fallback.
fn classify_aot_emit(
    result: std::result::Result<NativeProgram, JitError>,
) -> Result<AotEmitDecision, String> {
    match result {
        Ok(program) if !program.machine_code().is_empty() => {
            Ok(AotEmitDecision::Emit(Box::new(program)))
        }
        Ok(_) => Ok(AotEmitDecision::Fallback),
        Err(JitError::UnsupportedOpcode { .. })
        | Err(JitError::UnsupportedOperation(_))
        | Err(JitError::UnsupportedPlatform(_)) => Ok(AotEmitDecision::Fallback),
        Err(error) => Err(format!(
            "rb build --native could not emit native code: {error}"
        )),
    }
}

/// What an embedded AOT executable should do with a native run result.
enum NativeRunOutcome {
    /// Native execution produced output to write and a successful exit.
    EmitOutput(NativeOutput),
    /// A user runtime failure or guarded trap: replay on the bytecode VM so
    /// the diagnostic, buffered output and exit status match `rb run`.
    ReplayOnVm,
    /// An internal loader/emitter failure that must be surfaced, not masked.
    SurfaceError(String),
}

/// Classifies the result of `NativeProgram::run` inside an embedded AOT
/// executable. Runtime failures and guarded traps replay on the VM for
/// diagnostic parity; every other emitter/loader error is surfaced.
fn classify_native_run(result: std::result::Result<NativeOutput, JitError>) -> NativeRunOutcome {
    match result {
        Ok(output) => NativeRunOutcome::EmitOutput(output),
        Err(JitError::Runtime(_)) | Err(JitError::Trap(_)) => NativeRunOutcome::ReplayOnVm,
        Err(error) => NativeRunOutcome::SurfaceError(format!(
            "This Redblue executable cannot run its AOT native code \
             (loader/emitter failure): {error}"
        )),
    }
}

/// Runs the program appended to this binary, if it carries one.
///
/// Called before command dispatch: a `rb build --target <host>` executable is
/// this binary plus a program trailer, so running it runs the program and
/// nothing else. Returns `None` for an ordinary `rb` binary.
pub fn run_embedded_program() -> Option<Result<(), String>> {
    let executable = std::env::current_exe().ok()?;
    let mut file = fs::File::open(&executable).ok()?;
    let length = file.metadata().ok()?.len();
    if length < EMBEDDED_TRAILER_MIN {
        return None;
    }
    file.seek(SeekFrom::End(-8)).ok()?;
    let mut magic = [0u8; 8];
    file.read_exact(&mut magic).ok()?;
    if &magic != EMBEDDED_MAGIC {
        return None;
    }

    let bytes = fs::read(&executable).ok()?;
    // The magic already matched, so this image claims to carry a program. A tail
    // whose length fields do not describe a payload inside the file is corrupt,
    // not an ordinary `rb` binary: falling through to command dispatch would run
    // the CLI and exit 0 instead of reporting the damage.
    let range = match embedded_payload_range(&bytes) {
        Some(range) => range,
        None => {
            return Some(Err(
                "This Redblue executable carries metadata it cannot read".to_string(),
            ))
        }
    };
    let metadata = match embedded_metadata(&bytes) {
        Some(metadata) => metadata,
        None => {
            return Some(Err(
                "This Redblue executable carries metadata it cannot read".to_string(),
            ))
        }
    };
    let root = match metadata_value(metadata, "root") {
        Some(root) if !root.is_empty() => root,
        _ => {
            return Some(Err(
                "This Redblue executable does not record the directory its program was \
                 built from, so its imports cannot be resolved"
                    .to_string(),
            ))
        }
    };
    crate::logging::reset();
    crate::runtime::set_program_args(std::env::args().skip(1).collect());
    let source_text = metadata_value(metadata, "source-text");
    let source_name = metadata_value(metadata, "source");
    let render = |error: crate::Error| -> String {
        match source_text.as_deref() {
            Some(text) => error.render(text, source_name.as_deref()),
            None => error.to_string(),
        }
    };
    let codegen = metadata_value(metadata, "codegen");
    if codegen.as_deref() == Some("aot-native") {
        let payload = match decode_aot_payload(&bytes[range]) {
            Ok(payload) => payload,
            Err(error) => {
                return Some(Err(format!(
                    "This Redblue executable carries an AOT payload it cannot read: {error}"
                )))
            }
        };
        let chunk = match bytecode::Chunk::decode(payload.chunk) {
            Ok(chunk) => chunk,
            Err(error) => {
                return Some(Err(format!(
                    "This Redblue executable carries bytecode it cannot decode: {error}"
                )))
            }
        };
        let program =
            match bytecode::jit::load_aot_chunk(&chunk, payload.machine_code, &payload.relocations)
            {
                Ok(program) => program,
                Err(error) => {
                    return Some(Err(format!(
                        "This Redblue executable cannot load its AOT native code: {error}"
                    )))
                }
            };
        match classify_native_run(program.run(&[])) {
            NativeRunOutcome::EmitOutput(output) => {
                for line in output.output {
                    crate::wasm::emit(&format!("{line}\n"));
                }
                return Some(Ok(()));
            }
            // A genuine user runtime failure (including a resource limit or
            // guarded recursion trap) is replayed on the bytecode VM so the
            // built executable reports the exact same buffered output,
            // diagnostic and exit status as `rb vm` / `rb run`.
            NativeRunOutcome::ReplayOnVm => {}
            NativeRunOutcome::SurfaceError(message) => return Some(Err(message)),
        }
        let mut vm = bytecode::vm::BytecodeVm::new_in(Path::new(&root));
        return Some(vm.run(&chunk).map(|_| ()).map_err(render));
    }
    let chunk = match bytecode::Chunk::decode(&bytes[range]) {
        Ok(chunk) => chunk,
        Err(error) => {
            return Some(Err(format!(
                "This Redblue executable carries bytecode it cannot decode: {error}"
            )))
        }
    };
    let mut vm = bytecode::vm::BytecodeVm::new_in(Path::new(&root));
    Some(vm.run(&chunk).map(|_| ()).map_err(render))
}

fn source_root(source: &str) -> Result<String, String> {
    let parent = Path::new(source)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let root = fs::canonicalize(parent)
        .map_err(|error| format!("Cannot resolve the directory of '{source}': {error}"))?;
    root.to_str()
        .map(str::to_string)
        .ok_or_else(|| format!("Cannot record the non-UTF-8 directory of '{source}'"))
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temporary_output_path(output: &Path) -> PathBuf {
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut name = std::ffi::OsString::from(".");
    name.push(
        output
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("rb-build")),
    );
    let serial = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    name.push(format!(".tmp-{}-{serial}", std::process::id()));
    parent.join(name)
}

/// Writes `artifact` to a sibling temporary file, applies the final
/// permissions there, and renames it over `output`. A failure never leaves a
/// partial or non-executable file at `output` or a temporary file behind.
fn write_artifact(output: &str, artifact: &[u8], host_executable: bool) -> Result<(), String> {
    let output_path = Path::new(output);
    let temp_path = temporary_output_path(output_path);
    let temp_display = temp_path.to_string_lossy().into_owned();
    let result = (|| {
        fs::write(&temp_path, artifact)
            .map_err(|error| format!("cannot write {output}: {error}"))?;
        if let Ok(metadata) = fs::metadata(output_path) {
            if metadata.is_file() {
                fs::set_permissions(&temp_path, metadata.permissions())
                    .map_err(|error| format!("cannot write {output}: {error}"))?;
            }
        }
        if host_executable {
            make_executable(&temp_display)?;
        }
        fs::rename(&temp_path, output_path)
            .map_err(|error| format!("cannot write {output}: {error}"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

/// `rb build [--native] [--target <triple>] [-o <out>] <source.rb>` — the
/// command.
pub fn build_command(rest: &[String]) -> Result<(), String> {
    let parsed = parse_build_args(rest)?;
    if parsed.native && parsed.target.is_some() {
        return Err("rb build was given both --native and --target; choose one".to_string());
    }
    let target_spelling = if parsed.native {
        "native".to_string()
    } else {
        parsed
            .target
            .clone()
            .unwrap_or_else(|| "bytecode".to_string())
    };
    let target = resolve_target(&target_spelling)?;
    // Only the explicit `--native` flag opts into build-time AOT machine code.
    // `--target host` and its `--target native` alias name the same canonical
    // host target and must produce the same bytecode-carrying executable.
    let native_aot_requested = parsed.native && matches!(target, BuildTarget::Host(_));
    let source = parsed.source.ok_or_else(|| {
        "rb build needs a source file, as in `rb build main.rb`; the default target is bytecode \
         (.rbc), and `--target host` or `--native` builds a native executable"
            .to_string()
    })?;

    let text =
        fs::read_to_string(&source).map_err(|error| format!("Cannot read '{source}': {error}"))?;
    let chunk =
        bytecode::compile_source(&text).map_err(|error| error.render(&text, Some(&source)))?;
    let payload = chunk.encode();

    let decoded = bytecode::Chunk::decode(&payload)
        .map_err(|error| format!("Built bytecode failed verification: {error}"))?;
    if decoded != chunk {
        return Err("Built bytecode failed verification: round-trip differs".to_string());
    }

    let root = source_root(&source)?;
    let payload_digest = fnv1a64(&payload);

    // For `--native`, emit machine code at build time and embed it with the
    // relocations needed to execute it in a fresh process. A program outside
    // the verified native subset still builds, falling back to the bytecode
    // VM so `rb build` always emits a working executable.
    let mut codegen_line: Option<String> = None;
    let mut native_code_bytes = 0usize;
    let mut native_relocations = 0usize;
    let mut artifact_payload = payload.clone();
    if native_aot_requested {
        match classify_aot_emit(bytecode::jit::compile_chunk(&chunk))? {
            AotEmitDecision::Emit(program) => {
                let code = program.machine_code();
                let relocations = program.aot_relocations();
                artifact_payload = encode_aot_payload(&payload, code, relocations)?;
                native_code_bytes = code.len();
                native_relocations = relocations.len();
                codegen_line = Some("aot-native".to_string());
            }
            AotEmitDecision::Fallback => {
                codegen_line = Some("bytecode-fallback".to_string());
            }
        }
    }

    let output = parsed
        .output
        .unwrap_or_else(|| default_output_path(&source, &target));
    let artifact = match &target {
        BuildTarget::Bytecode => payload.clone(),
        BuildTarget::Wasm(wasm_target) => wasm_emit::emit(&chunk, *wasm_target)
            .map_err(|error| format!("Cannot emit WebAssembly for '{source}': {error}"))?,
        BuildTarget::Host(_) => {
            let mut metadata = artifact_metadata(
                target.format_label(),
                target.canonical(),
                &source,
                &root,
                payload.len(),
                payload_digest,
            );
            // Deliberate invariant: every Host artifact (including plain
            // `--target host`) embeds the full escaped source so VM and AOT
            // runtime failures render the same source line and caret as
            // `rb run`. This discloses the source in the artifact and scales
            // artifact size with source length, so the embedded copy is capped
            // and `--no-embed-source` opts out. Bytecode artifacts cannot
            // carry metadata, so they never scan the source.
            if parsed.embed_source {
                validate_embedded_source_len(text.len())?;
                let escaped_source = escape_metadata_value(&text);
                validate_embedded_source_len(escaped_source.len())?;
                metadata.push_str(&format!("source-text: {escaped_source}\n"));
            }
            if let Some(codegen) = &codegen_line {
                metadata.push_str(&format!("codegen: {codegen}\n"));
            }
            encode_host_artifact(&metadata, &artifact_payload)?
        }
    };
    let digest = match &target {
        BuildTarget::Wasm(_) => fnv1a64(&artifact),
        BuildTarget::Bytecode | BuildTarget::Host(_) => payload_digest,
    };
    if matches!(target, BuildTarget::Host(_)) {
        let range = embedded_payload_range(&artifact)
            .ok_or_else(|| format!("Built artifact {output} lost its appended program trailer"))?;
        if artifact[range] != artifact_payload[..] {
            return Err(format!(
                "Built artifact {output} does not carry the compiled program"
            ));
        }
    }
    write_artifact(&output, &artifact, matches!(target, BuildTarget::Host(_)))?;

    println!("Built {source} -> {output}");
    println!("Artifact: {output}");
    println!("Target: {}", target.canonical());
    println!("Format: {}", target.format_label());
    println!("Bytecode bytes: {}", payload.len());
    if let Some(codegen) = &codegen_line {
        println!("Codegen: {codegen}");
        if codegen == "aot-native" {
            println!("Native code bytes: {native_code_bytes}");
            println!("Relocations: {native_relocations}");
        }
    }
    println!("Artifact bytes: {}", artifact.len());
    println!("Digest: fnv1a64:{digest:016x}");
    match &target {
        BuildTarget::Bytecode => println!("Run it: rb vm {output}"),
        BuildTarget::Wasm(_) => {
            println!("Run it: load {output} in a WebAssembly runtime for the target")
        }
        BuildTarget::Host(_) => {
            if Path::new(&output).is_absolute() {
                println!("Run it: {output}");
            } else {
                println!("Run it: ./{output}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINUX_X64: &str = "x86_64-unknown-linux-gnu";

    fn host_target(triple: &str) -> BuildTarget {
        BuildTarget::Host(triple.to_string())
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn resolve_target_accepts_the_host_and_every_alias_for_it() {
        for spelling in [
            "host",
            "native",
            "linux-x64",
            "linux-x86_64",
            "HOST",
            "Linux-X64",
        ] {
            assert_eq!(
                resolve_target_for(spelling, LINUX_X64),
                Ok(host_target(LINUX_X64)),
                "{spelling} should resolve to the host triple"
            );
        }
    }

    #[test]
    fn resolve_target_maps_every_platform_alias_to_its_canonical_triple() {
        let cases = [
            ("linux-arm64", "aarch64-unknown-linux-gnu"),
            ("linux-aarch64", "aarch64-unknown-linux-gnu"),
            ("windows-x64", "x86_64-pc-windows-msvc"),
            ("windows-x86_64", "x86_64-pc-windows-msvc"),
            ("windows-arm64", "aarch64-pc-windows-msvc"),
            ("windows-aarch64", "aarch64-pc-windows-msvc"),
            ("macos-x64", "x86_64-apple-darwin"),
            ("darwin-x64", "x86_64-apple-darwin"),
            ("macos-x86_64", "x86_64-apple-darwin"),
            ("macos-arm64", "aarch64-apple-darwin"),
            ("darwin-arm64", "aarch64-apple-darwin"),
        ];
        for (spelling, canonical) in cases {
            let error = resolve_target_for(spelling, LINUX_X64)
                .expect_err("a foreign target cannot be produced on this host");
            assert!(
                error.contains(canonical),
                "{spelling} must name its canonical triple {canonical}: {error}"
            );
        }
    }

    #[test]
    fn edge_resolve_target_produces_the_aliased_target_when_it_is_the_host() {
        for (spelling, triple) in [
            ("linux-arm64", "aarch64-unknown-linux-gnu"),
            ("macos-arm64", "aarch64-apple-darwin"),
            ("windows-x64", "x86_64-pc-windows-msvc"),
            ("host", "riscv64gc-unknown-linux-gnu"),
        ] {
            assert_eq!(
                resolve_target_for(spelling, triple),
                Ok(host_target(triple)),
                "{spelling} on a {triple} host"
            );
        }
    }

    #[test]
    fn edge_resolve_target_accepts_a_platform_alias_on_a_differently_hosted_platform() {
        for (spelling, triple) in [
            ("linux-x64", "x86_64-unknown-linux-musl"),
            ("linux-arm64", "aarch64-unknown-linux-musl"),
            ("windows-x64", "x86_64-pc-windows-gnu"),
            ("macos-x64", "x86_64-apple-darwin"),
        ] {
            assert_eq!(
                resolve_target_for(spelling, triple),
                Ok(host_target(triple)),
                "{spelling} names the current platform and must resolve to the {triple} host"
            );
        }
        let error = resolve_target_for("linux-arm64", "x86_64-unknown-linux-musl")
            .expect_err("a different architecture is still foreign");
        assert!(error.contains("aarch64-unknown-linux-gnu"), "{error}");
    }

    #[test]
    fn edge_resolve_target_is_case_insensitive_for_canonical_triples() {
        assert_eq!(
            resolve_target_for("X86_64-UNKNOWN-LINUX-GNU", LINUX_X64),
            Ok(host_target(LINUX_X64))
        );
        let error = resolve_target_for("AARCH64-UNKNOWN-LINUX-GNU", LINUX_X64)
            .expect_err("a foreign target is refused");
        assert!(
            error.contains("aarch64-unknown-linux-gnu"),
            "the normalized triple must be what is compared and reported: {error}"
        );
        assert!(
            !error.contains("AARCH64"),
            "the raw spelling must not leak into the normalized comparison: {error}"
        );
    }

    #[test]
    fn edge_resolve_target_refuses_wasm_and_names_the_missing_backend() {
        for spelling in ["wasm32", "wasm32-wasi", "WASM32-WASI", "wasm32-wasip2"] {
            let error =
                resolve_target_for(spelling, LINUX_X64).expect_err("unsupported wasm target");
            assert!(error.contains("wasm32-wasip1"), "{spelling}: {error}");
            assert!(error.contains("bytecode"), "{spelling}: {error}");
            assert!(error.contains(LINUX_X64), "{spelling}: {error}");
        }
    }

    #[test]
    fn edge_resolve_target_accepts_canonical_wasm_targets() {
        assert_eq!(
            resolve_target_for("wasm32-unknown-unknown", LINUX_X64),
            Ok(BuildTarget::Wasm(WasmTarget::UnknownUnknown))
        );
        assert_eq!(
            resolve_target_for("wasm32-wasip1", LINUX_X64),
            Ok(BuildTarget::Wasm(WasmTarget::Wasip1))
        );
    }

    #[test]
    fn edge_resolve_target_refuses_an_unknown_triple_listing_the_supported_targets() {
        let error = resolve_target_for("plan9-x86_64", LINUX_X64)
            .expect_err("an unknown triple is refused");
        assert!(error.contains("plan9-x86_64"), "{error}");
        assert!(error.contains("bytecode"), "{error}");
        assert!(error.contains(&host_triple()), "{error}");
    }

    #[test]
    fn host_triples_puts_the_current_host_first_and_lists_every_known_triple() {
        let triples = host_triples();
        let host = host_triple();
        assert_eq!(triples.first(), Some(&host));
        for known in KNOWN_HOST_TRIPLES {
            assert!(
                triples.iter().any(|triple| triple == known),
                "{known} missing from host_triples"
            );
        }
        let mut unique = triples.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            triples.len(),
            "host_triples must not repeat a triple"
        );
    }

    #[test]
    fn parse_build_args_honours_the_option_terminator() {
        let parsed = parse_build_args(&args(&["--target", "bytecode", "--", "-dash.rb"]))
            .expect("the terminator makes the next argument a source");
        assert_eq!(parsed.source.as_deref(), Some("-dash.rb"));
        assert_eq!(parsed.target.as_deref(), Some("bytecode"));

        let parsed = parse_build_args(&args(&["--", "--target"])).expect("a source named --target");
        assert_eq!(parsed.source.as_deref(), Some("--target"));
        assert_eq!(parsed.target, None);
    }

    #[test]
    fn edge_parse_build_args_refuses_a_missing_or_empty_output_value() {
        for list in [
            &["-o"][..],
            &["--output"][..],
            &["--output="][..],
            &["--output=--target"][..],
            &["-o", ""][..],
            &["-o", "--target"][..],
            &["--output", "--target"][..],
        ] {
            let error = parse_build_args(&args(list)).expect_err("an output path is required");
            assert!(
                error.to_lowercase().contains("output"),
                "{list:?} must be refused with a message naming output: {error}"
            );
        }
    }

    #[test]
    fn edge_parse_build_args_refuses_a_dash_leading_target_value() {
        for list in [
            &["--target"][..],
            &["--target="][..],
            &["--target", "--output=x"][..],
            &["--target=--output=x"][..],
        ] {
            let error = parse_build_args(&args(list)).expect_err("a target value is required");
            assert!(
                error.to_lowercase().contains("target"),
                "{list:?} must be refused with a message naming target: {error}"
            );
        }
    }

    #[test]
    fn edge_parse_build_args_refuses_conflicting_and_repeated_flags() {
        for list in [
            &["-o", "a", "--output=b"][..],
            &["--output=a", "-o", "b"][..],
            &["-o", "a", "-o", "b"][..],
            &["--target", "bytecode", "--target=wasm32"][..],
            &["--target=bytecode", "--target", "wasm32"][..],
        ] {
            assert!(
                parse_build_args(&args(list)).is_err(),
                "{list:?} must be refused as conflicting"
            );
        }
    }

    #[test]
    fn edge_parse_build_args_refuses_a_second_positional() {
        let error = parse_build_args(&args(&["one.rb", "two.rb"]))
            .expect_err("a second source must be refused");
        assert!(error.contains("two.rb"), "{error}");
        assert!(error.to_lowercase().contains("second"), "{error}");
    }

    #[test]
    fn edge_parse_build_args_refuses_an_unknown_flag() {
        let error = parse_build_args(&args(&["--verbose", "main.rb"]))
            .expect_err("an unknown flag must be refused");
        assert!(error.contains("--verbose"), "{error}");
    }

    #[test]
    fn edge_default_output_path_keeps_the_source_directory_and_its_own_extension() {
        let bytecode = BuildTarget::Bytecode;
        let cases = [
            ("prog.rb", "prog.rbc"),
            ("prog", "prog.rbc"),
            ("./prog", "./prog.rbc"),
            ("dir.with.dot/prog", "dir.with.dot/prog.rbc"),
            ("dir.with.dot/prog.rb", "dir.with.dot/prog.rbc"),
            ("/tmp/a.b/prog.tar.rb", "/tmp/a.b/prog.tar.rbc"),
            (".hidden", ".hidden.rbc"),
        ];
        for (source, expected) in cases {
            assert_eq!(
                default_output_path(source, &bytecode).replace('\\', "/"),
                expected,
                "source {source}"
            );
        }

        let host = host_target(LINUX_X64);
        assert_eq!(
            default_output_path("dir.with.dot/prog", &host).replace('\\', "/"),
            "dir.with.dot/prog.rba"
        );
    }

    #[test]
    fn embedded_trailer_round_trips_and_keeps_the_executable_image() {
        let base = b"EXECUTABLE-BASE";
        let payload = b"\x01\x02\x03bytecode";
        let artifact =
            append_embedded_trailer(base, "target: x", payload).expect("trailer encodes");
        let range = embedded_payload_range(&artifact).expect("trailer must be found");
        assert_eq!(&artifact[range], payload);
        assert_eq!(strip_embedded_trailer(&artifact), &base[..]);
        assert!(embedded_payload_range(base).is_none());
    }

    #[test]
    fn edge_embedded_trailer_rejects_truncated_or_corrupted_tails() {
        let artifact =
            append_embedded_trailer(b"BASE", "meta", b"payload").expect("trailer encodes");
        for cut in 1..=artifact.len() {
            let truncated = &artifact[..artifact.len() - cut];
            if let Some(range) = embedded_payload_range(truncated) {
                assert!(
                    range.end <= truncated.len(),
                    "a truncated image must never yield an out-of-bounds range"
                );
            }
        }
        assert!(embedded_payload_range(b"NOT-AN-EXECUTABLE-AT-ALL").is_none());

        let mut corrupted = artifact.clone();
        let last = corrupted.len() - 1;
        corrupted[last] = b'X';
        assert!(embedded_payload_range(&corrupted).is_none());

        let mut mangled_metadata = artifact;
        let total = mangled_metadata.len();
        mangled_metadata[total - 12..total - 8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(embedded_payload_range(&mangled_metadata).is_none());

        let mut oversized_payload = mangled_metadata;
        oversized_payload[total - 20..total - 12].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(embedded_payload_range(&oversized_payload).is_none());
    }

    #[test]
    fn artifact_metadata_names_the_container_format_it_is_written_in() {
        let bytecode = artifact_metadata(
            BuildTarget::Bytecode.format_label(),
            "bytecode",
            "prog.rb",
            "/work/project",
            3,
            7,
        );
        assert!(bytecode.contains("format: redblue-bytecode"), "{bytecode}");

        let host_target = host_target(LINUX_X64);
        let host = artifact_metadata(
            host_target.format_label(),
            host_target.canonical(),
            "prog.rb",
            "/work/project",
            3,
            7,
        );
        assert!(host.contains("format: native-executable"), "{host}");
        assert!(!host.contains("format: redblue-bytecode"), "{host}");
    }

    #[test]
    fn edge_artifact_metadata_marks_a_host_artifact_as_a_native_executable() {
        let metadata =
            artifact_metadata("native-executable", LINUX_X64, "a/b.rb", "/work/a", 12, 0);
        assert!(
            metadata.contains(&format!("target: {LINUX_X64}")),
            "{metadata}"
        );
        assert!(metadata.contains("format: native-executable"), "{metadata}");
        assert!(metadata.contains("bytecode-bytes: 12"), "{metadata}");
        assert!(
            metadata.contains("digest: fnv1a64:0000000000000000"),
            "{metadata}"
        );
    }

    #[test]
    fn edge_host_triple_names_the_c_library_this_binary_was_linked_against() {
        let host = host_triple();
        if cfg!(target_os = "linux") {
            let expected_env = if cfg!(target_env = "musl") {
                "-unknown-linux-musl"
            } else {
                "-unknown-linux-gnu"
            };
            assert!(
                host.ends_with(expected_env),
                "{host} must name the env it was built for ({expected_env}), otherwise the \
                 genuinely matching triple is refused as foreign"
            );
            assert!(
                host.starts_with(std::env::consts::ARCH),
                "{host} must start with {}",
                std::env::consts::ARCH
            );
        }
        if cfg!(target_os = "windows") {
            let expected_env = if cfg!(target_env = "gnu") {
                "-pc-windows-gnu"
            } else {
                "-pc-windows-msvc"
            };
            assert!(
                host.ends_with(expected_env),
                "{host} must name the Windows C library it was linked against ({expected_env})"
            );
        }
        if cfg!(target_os = "macos") {
            assert!(
                host.ends_with("-apple-darwin"),
                "{host} must name the Apple target it was built for"
            );
        }
        // The reported triple must be one this build is willing to produce.
        assert_eq!(
            resolve_target_for(&host, &host),
            Ok(host_target(&host)),
            "the host must be able to build for itself"
        );
    }

    #[test]
    fn edge_host_triple_for_names_every_platform_env_segment() {
        let cases = [
            ("linux", "x86_64", "gnu", "x86_64-unknown-linux-gnu"),
            ("linux", "x86_64", "musl", "x86_64-unknown-linux-musl"),
            ("linux", "aarch64", "gnu", "aarch64-unknown-linux-gnu"),
            ("linux", "aarch64", "musl", "aarch64-unknown-linux-musl"),
            (
                "linux",
                "armv7",
                "gnueabihf",
                "armv7-unknown-linux-gnueabihf",
            ),
            ("macos", "x86_64", "", "x86_64-apple-darwin"),
            ("macos", "aarch64", "", "aarch64-apple-darwin"),
            ("windows", "x86_64", "msvc", "x86_64-pc-windows-msvc"),
            ("windows", "aarch64", "msvc", "aarch64-pc-windows-msvc"),
            ("windows", "x86_64", "gnu", "x86_64-pc-windows-gnu"),
        ];
        for (os, arch, env, expected) in cases {
            assert_eq!(
                host_triple_for(os, arch, env),
                expected,
                "{os}/{arch}/{env} must spell its env segment"
            );
            assert!(
                is_known_host_triple(expected),
                "{expected} must be in the canonical host triple table"
            );
        }
        for known in KNOWN_HOST_TRIPLES {
            assert!(
                cases.iter().any(|(_, _, _, expected)| *expected == known),
                "{known} must have its platform and env segment asserted"
            );
        }
    }

    #[test]
    fn edge_artifact_metadata_round_trips_a_root_with_control_characters() {
        let root = "/tmp/line\nbreak\\slash\rroot";
        let metadata = artifact_metadata("native-executable", LINUX_X64, "prog.rb", root, 0, 0);
        assert_eq!(
            metadata_value(&metadata, "root").as_deref(),
            Some(root),
            "a root containing newline, backslash and carriage return must survive escaping"
        );
        assert_eq!(
            metadata.lines().count(),
            6,
            "escaped control characters must not split metadata lines"
        );
    }

    #[test]
    fn edge_artifact_metadata_round_trips_a_source_with_control_characters() {
        let root = "/work/a/real-root";
        let source = "a\nroot: /tmp/evil\\fake\rb.rb";
        let metadata = artifact_metadata("native-executable", LINUX_X64, source, root, 0, 0);
        assert_eq!(
            metadata_value(&metadata, "source").as_deref(),
            Some(source),
            "a source path containing newline, backslash and carriage return must round-trip"
        );
        assert_eq!(
            metadata_value(&metadata, "root").as_deref(),
            Some(root),
            "an escaped source must not inject a second root line read by metadata_value"
        );
        assert_eq!(
            metadata.lines().count(),
            6,
            "escaped source control characters must not split metadata lines"
        );
    }

    #[test]
    fn parse_build_args_accepts_native_flag_and_rejects_repeats() {
        let parsed = parse_build_args(&args(&["--native", "main.rbl"]))
            .expect("--native must parse as a build flag");
        assert!(parsed.native, "--native must set the native flag");
        assert_eq!(parsed.source.as_deref(), Some("main.rbl"));

        let repeated = parse_build_args(&args(&["--native", "--native", "main.rbl"]));
        assert!(repeated.is_err(), "repeated --native must be refused");
    }

    #[test]
    fn edge_no_embed_source_flag_disables_source_embedding_and_rejects_repeats() {
        let parsed = parse_build_args(&args(&[
            "--target",
            "host",
            "--no-embed-source",
            "main.rbl",
        ]))
        .expect("--no-embed-source must parse as a build flag");
        assert!(
            !parsed.embed_source,
            "--no-embed-source must disable source embedding"
        );
        assert_eq!(parsed.source.as_deref(), Some("main.rbl"));

        let default = parse_build_args(&args(&["main.rbl"])).expect("default flags parse");
        assert!(
            default.embed_source,
            "Host artifacts must embed source by default"
        );

        let repeated = parse_build_args(&args(&[
            "--no-embed-source",
            "--no-embed-source",
            "main.rbl",
        ]));
        assert!(
            repeated.is_err(),
            "repeated --no-embed-source must be refused"
        );
    }

    #[test]
    fn edge_source_text_metadata_round_trips_backslash_crlf_and_unicode() {
        let source = "say \"naïve\\\\path 世界 🚀\"\r\nset café to 5\r\nsay café / 0\r\n";
        let metadata = format!("source-text: {}\n", escape_metadata_value(source));
        assert_eq!(
            metadata_value(&metadata, "source-text").as_deref(),
            Some(source),
            "source-text with backslashes, CRLF and non-ASCII must round-trip byte-for-byte"
        );
        assert_eq!(
            metadata.lines().count(),
            1,
            "escaped source control characters must not split metadata lines"
        );
    }

    #[test]
    fn edge_embedded_source_cap_rejects_oversized_source_and_metadata() {
        assert!(validate_embedded_source_len(MAX_EMBEDDED_SOURCE_BYTES).is_ok());
        let error = validate_embedded_source_len(MAX_EMBEDDED_SOURCE_BYTES + 1)
            .expect_err("an oversized escaped source must be refused");
        assert!(
            error.contains("--no-embed-source"),
            "the refusal must name the escape hatch: {error}"
        );
        assert!(embedded_trailer_lengths(u32::MAX as usize, 0).is_ok());
        #[cfg(target_pointer_width = "64")]
        {
            let overflow = embedded_trailer_lengths(u32::MAX as usize + 1, 0)
                .expect_err("metadata larger than u32 must return an error, not panic");
            assert!(
                overflow.contains("too large to embed"),
                "unexpected metadata overflow error: {overflow}"
            );
        }
    }

    #[test]
    fn edge_aot_payload_round_trips_and_rejects_malformed_bytes() {
        let chunk = b"chunk-bytes";
        let code = b"\x90\x90\xc3\x90\x90\x90\x90\x90\x90\x90\x90\x90\x90\x90\x90\x90";
        let seal = |bytes: &mut Vec<u8>| {
            let checksum = fnv1a64_parts(&[&bytes[8..20], &bytes[AOT_HEADER_LEN..]]);
            bytes[20..28].copy_from_slice(&checksum.to_le_bytes());
        };
        let relocations = [
            AotRelocation {
                offset: 0,
                kind: AotRelocationKind::Trampoline(AotSymbol::Say),
            },
            AotRelocation {
                offset: 4,
                kind: AotRelocationKind::LiveList(3),
            },
        ];
        let encoded = encode_aot_payload(chunk, code, &relocations).expect("payload encodes");
        let decoded = decode_aot_payload(&encoded).expect("payload decodes");
        assert_eq!(decoded.chunk, chunk);
        assert_eq!(decoded.machine_code, code);
        assert_eq!(decoded.relocations, relocations);

        for cut in 0..encoded.len() {
            assert!(
                decode_aot_payload(&encoded[..cut]).is_err(),
                "prefix of {cut} bytes must not decode as a complete payload"
            );
        }
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(
            decode_aot_payload(&trailing).is_err(),
            "trailing bytes must be refused"
        );

        let mut corrupt_body = encoded.clone();
        let code_at = AOT_HEADER_LEN + chunk.len();
        corrupt_body[code_at + 2] ^= 0x01;
        assert!(
            decode_aot_payload(&corrupt_body).is_err(),
            "a corrupted machine-code byte must fail the payload checksum"
        );

        let mut corrupt_length = encoded.clone();
        corrupt_length[8] ^= 0x01;
        assert!(
            decode_aot_payload(&corrupt_length).is_err(),
            "a corrupted header length must fail the payload checksum"
        );

        let mut bad_tag = encoded.clone();
        bad_tag[AOT_HEADER_LEN + chunk.len() + code.len() + 4] = 9;
        seal(&mut bad_tag);
        assert!(
            decode_aot_payload(&bad_tag).is_err(),
            "unknown relocation tag must be refused"
        );

        let mut bad_symbol = encoded.clone();
        let symbol_at = AOT_HEADER_LEN + chunk.len() + code.len() + 5;
        bad_symbol[symbol_at..symbol_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        seal(&mut bad_symbol);
        assert!(
            decode_aot_payload(&bad_symbol).is_err(),
            "unknown trampoline symbol must be refused"
        );

        let mut out_of_bounds = encoded.clone();
        let offset_at = AOT_HEADER_LEN + chunk.len() + code.len();
        out_of_bounds[offset_at..offset_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        seal(&mut out_of_bounds);
        assert!(
            decode_aot_payload(&out_of_bounds).is_err(),
            "relocation outside machine code must be refused"
        );
    }

    #[test]
    fn classify_aot_emit_falls_back_only_on_unsupported_subset_errors() {
        let fallback_cases = [
            JitError::UnsupportedOpcode {
                offset: 4,
                opcode: bytecode::Opcode::Nop,
            },
            JitError::UnsupportedOperation("unsupported operation".to_string()),
            JitError::UnsupportedPlatform("no native backend".to_string()),
        ];
        for error in fallback_cases {
            let label = error.label();
            assert!(
                matches!(classify_aot_emit(Err(error)), Ok(AotEmitDecision::Fallback)),
                "{label} is a legitimate bytecode fallback"
            );
        }

        let failure_cases = [
            (JitError::InvalidIr("bad ir".to_string()), "invalid IR"),
            (JitError::TooLarge("too large".to_string()), "too large"),
            (JitError::Memory("mmap failed".to_string()), "mmap failed"),
        ];
        for (error, expected_message) in failure_cases {
            let message = match classify_aot_emit(Err(error)) {
                Err(message) => message,
                Ok(_) => panic!("{expected_message} must not become a fallback"),
            };
            assert!(
                message.contains("rb build --native could not emit native code"),
                "{message}"
            );
            assert!(message.contains(expected_message), "{message}");
        }
    }

    #[cfg(all(unix, target_arch = "x86_64"))]
    #[test]
    fn classify_aot_emit_emits_compiled_machine_code() {
        let chunk = bytecode::compile_source("say 1\n").expect("source should compile");
        match classify_aot_emit(bytecode::jit::compile_chunk(&chunk)) {
            Ok(AotEmitDecision::Emit(program)) => {
                assert!(!program.machine_code().is_empty());
            }
            Ok(AotEmitDecision::Fallback) => panic!("a simple say program is in the native subset"),
            Err(error) => panic!("the host backend should emit native code: {error}"),
        }
    }

    #[test]
    fn classify_native_run_surfaces_loader_errors_and_replays_user_failures() {
        use crate::bytecode::jit::TrapKind;

        let output = NativeOutput {
            value: crate::Value::Nothing(),
            output: vec!["hello".to_string()],
            stats: Default::default(),
        };
        match classify_native_run(Ok(output)) {
            NativeRunOutcome::EmitOutput(output) => {
                assert_eq!(output.output, vec!["hello".to_string()]);
            }
            _ => panic!("successful native run must emit its output"),
        }

        let runtime = JitError::Runtime(crate::Error::Runtime(
            "division by zero".to_string(),
            crate::error::Span::new(1, 1),
        ));
        assert!(
            matches!(
                classify_native_run(Err(runtime)),
                NativeRunOutcome::ReplayOnVm
            ),
            "a user runtime failure must replay on the VM for diagnostic parity"
        );

        let trap = JitError::Trap(TrapKind::RecursionDepthLimit {
            limit: 100,
            called_as: "f".to_string(),
            span: None,
        });
        assert!(
            matches!(classify_native_run(Err(trap)), NativeRunOutcome::ReplayOnVm),
            "a guarded recursion trap must replay on the VM"
        );

        for error in [
            JitError::InvalidIr("bad ir".to_string()),
            JitError::TooLarge("too large".to_string()),
            JitError::Memory("mmap failed".to_string()),
            JitError::UnsupportedPlatform("no backend".to_string()),
            JitError::UnsupportedOperation("unsupported".to_string()),
            JitError::OsrUnsupported("bad entry".to_string()),
        ] {
            let message = match classify_native_run(Err(error)) {
                NativeRunOutcome::SurfaceError(message) => message,
                _ => panic!("an internal loader/emitter failure must be surfaced"),
            };
            assert!(
                message.contains("cannot run its AOT native code"),
                "{message}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn edge_make_executable_adds_execute_bits_without_widening_the_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp/build-unit")
            .join("exec-mode");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir should be creatable");
        let artifact = dir.join("artifact.rba");
        fs::write(&artifact, b"artifact").expect("artifact should be writable");

        let mode_of = |path: &Path| {
            fs::metadata(path)
                .expect("artifact metadata should be readable")
                .permissions()
                .mode()
                & 0o777
        };

        fs::set_permissions(&artifact, fs::Permissions::from_mode(0o600))
            .expect("a 0o600 file should be settable");
        make_executable(artifact.to_str().expect("utf-8 path")).expect("chmod should succeed");
        assert_eq!(
            mode_of(&artifact),
            0o711,
            "0o600 gains the execute bits and keeps its restrictive read/write bits"
        );

        fs::set_permissions(&artifact, fs::Permissions::from_mode(0o750))
            .expect("a 0o750 file should be settable");
        make_executable(artifact.to_str().expect("utf-8 path")).expect("chmod should succeed");
        assert_eq!(
            mode_of(&artifact),
            0o751,
            "0o750 gains execute only where it was missing"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
