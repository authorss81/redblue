//! A remote HTTP(S) registry client behind [`crate::manifest::Registry`].
//!
//! The registry layout is the sparse index described in
//! `docs/FUTURE_ROADMAP_AND_DEFERRED.md`: an index file at
//! `index/<aa>/<bb>/<name>.json` (canonical lowercase name, first two and next
//! two characters as directory shards), optional capability manifests at
//! `capabilities/<concept_id>.json`, and download URLs recorded by each index
//! entry. An index document holds a `versions` array (or map) whose entries
//! carry `version`, `url` (also accepted: `download`/`download_url`) and
//! `sha256` (also accepted: `checksum`/`digest`). An optional inline `manifest`
//! or a `manifest_url` is accepted only together with `manifest_sha256`, whose
//! digest is part of the signed provenance payload and is verified before the
//! manifest is used or cached.
//!
//! Every response is cached under `<cache>/http/<sha256(url)>.body` with its
//! `ETag` in the sibling `.etag` file. A later request sends
//! `If-None-Match`; a `304 Not Modified` reuses the cached body. Nothing is
//! written to that cache until the body has been validated (valid JSON and
//! individual entry shapes for an index, the expected SHA-256 for an artifact),
//! so a truncated or tampered download leaves no partial cache entry behind.
//!
//! `--offline` makes every request read only the cache and fail with a named
//! cache-miss error. Artifacts also fall back to the content-addressed
//! `<cache>/<sha256>/<Name>.rb` layout written by `rb install`, so a project
//! whose lockfile and content cache are present installs and imports with no
//! network at all. When a lockfile pins a module's digest, the downloaded
//! artifact's computed module digest is checked against that lock entry before
//! anything is written to the cache.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;

use crate::error::{Error, Result, Span};
use crate::manifest::{self, content_digest, LockedModule, Registry, Version, MANIFEST_FILE};
use crate::value::{Value, ValueKind};

/// The largest index document the client will buffer.
pub const MAX_INDEX_BYTES: u64 = 4 * 1024 * 1024;

/// The largest package artifact the client will buffer.
pub const MAX_ARTIFACT_BYTES: u64 = 64 * 1024 * 1024;

/// One published version read from an index document.
#[derive(Debug, Clone)]
struct IndexEntry {
    /// The verified package spelling from the signed index document. A sparse
    /// index path is lowercase, so this preserves the published casing used in
    /// the provenance payload and canonical module path.
    name: String,
    version: Version,
    url: String,
    sha256: String,
    provenance: Provenance,
    manifest: Option<String>,
    manifest_url: Option<String>,
    manifest_sha256: Option<String>,
    path: Option<String>,
}

/// A signed registry provenance record carried by one index entry.
///
/// `publisher`, `public_key` and `signature` are the raw text the index gave;
/// verification decodes the key and signature and checks the Ed25519 signature
/// over [`provenance_payload`] before the entry is accepted.
#[derive(Debug, Clone)]
struct Provenance {
    publisher: String,
    public_key: String,
    signature: String,
}

/// The canonical bytes an index entry's provenance signature covers.
///
/// Exported so registry operators and tests sign exactly what verification
/// checks. Each field is on its own line after a version tag, so no field can
/// be confused with another by moving text across a separator. Manifest
/// metadata is part of the payload too: rewriting an inline manifest, its
/// digest, or the manifest URL after signing must invalidate the signature.
pub struct ProvenanceManifest<'a> {
    pub sha256: Option<&'a str>,
    pub digest: Option<&'a str>,
    pub url: Option<&'a str>,
}

pub fn provenance_payload(
    name: &str,
    version: &str,
    sha256: &str,
    url: &str,
    publisher: &str,
    manifest: ProvenanceManifest<'_>,
) -> String {
    fn optional(value: Option<&str>) -> String {
        match value {
            Some(value) => format!("value:{value}"),
            None => "none".to_string(),
        }
    }
    format!(
        "redblue-package-provenance-v2\nname={name}\nversion={version}\nsha256={sha256}\nurl={url}\npublisher={publisher}\nmanifest_sha256={}\nmanifest={}\nmanifest_url={}\n",
        optional(manifest.sha256),
        optional(manifest.digest),
        optional(manifest.url),
    )
}

/// The provenance fields a package discovery record may carry.
///
/// Discovery output reports whether an index entry is signed by a configured
/// trusted key without turning an untrusted package into a failed listing.
pub struct PackageProvenance<'a> {
    pub publisher: &'a str,
    pub public_key: &'a str,
    pub signature: &'a str,
    pub manifest: Option<&'a str>,
    pub manifest_sha256: Option<&'a str>,
    pub manifest_url: Option<&'a str>,
}

/// Verifies one discovery index entry against the configured trusted keys.
///
/// The same canonical payload and Ed25519 check used by installation are
/// reused, so a discovery listing can never call an entry verified that
/// `rb install` would refuse.
pub fn verify_package_provenance(
    name: &str,
    version: &Version,
    sha256: &str,
    url: &str,
    provenance: PackageProvenance<'_>,
    trusted: &TrustedKeys,
) -> Result<()> {
    let entry = IndexEntry {
        name: name.to_string(),
        version: *version,
        url: url.to_string(),
        sha256: sha256.to_string(),
        provenance: Provenance {
            publisher: provenance.publisher.to_string(),
            public_key: provenance.public_key.to_string(),
            signature: provenance.signature.to_string(),
        },
        manifest: provenance.manifest.map(str::to_string),
        manifest_url: provenance.manifest_url.map(str::to_string),
        manifest_sha256: provenance.manifest_sha256.map(str::to_string),
        path: None,
    };
    verify_provenance(name, version, &entry, &entry.provenance, trusted)
}

/// A configured trust anchor for signed registry provenance.
///
/// Verification never trusts the `public_key` embedded in an index entry by
/// itself: the entry's Ed25519 key must also be one of these pinned keys. The
/// trust set is configured locally (CLI flag, environment, or project trust
/// file), never fetched from the same registry index being verified.
#[derive(Debug, Clone, Default)]
pub struct TrustedKeys {
    keys: BTreeSet<[u8; 32]>,
}

impl TrustedKeys {
    /// An empty trust set. An empty set verifies nothing: every signed entry
    /// is refused until a trusted key is configured.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether no trusted key has been configured.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Adds one Ed25519 public key, accepting hex, base64, or PEM text.
    pub fn add_key(&mut self, public_key: &str) -> std::result::Result<(), String> {
        let bytes = decode_ed25519_public_key(public_key)?;
        self.keys.insert(bytes);
        Ok(())
    }

    /// Adds every key in a JSON or line-oriented trust document.
    pub fn add_text(&mut self, text: &str) -> std::result::Result<(), String> {
        let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text).trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if trimmed.starts_with('[') || trimmed.starts_with('{') {
            let document = crate::runtime::parse_json_document(trimmed)
                .map_err(|message| format!("trusted key document is not valid JSON: {message}"))?;
            return self.add_json_value(&document);
        }
        // A PEM public key spans lines and contains no commas.
        let mut lines = trimmed.lines();
        while let Some(raw) = lines.next() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with("-----BEGIN") {
                let mut pem = String::from(line);
                pem.push('\n');
                let mut closed = false;
                for next in lines.by_ref() {
                    let next = next.trim();
                    pem.push_str(next);
                    pem.push('\n');
                    if next.starts_with("-----END") {
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return Err("trusted PEM public key has no '-----END' line".to_string());
                }
                self.add_key(&pem)?;
                continue;
            }
            // Plain key material, or `id = key` / `id: key` / comma-separated
            // entries. Try the whole line first so base64 padding is intact,
            // then whitespace/comma separated tokens.
            if self.add_key(line).is_ok() {
                continue;
            }
            let mut added = false;
            for token in line
                .split(|character: char| character.is_whitespace() || character == ',')
                .rev()
            {
                let token = token.trim_matches(|c| c == '"' || c == '\'');
                if token.is_empty() {
                    continue;
                }
                if self.add_key(token).is_ok() {
                    added = true;
                    break;
                }
            }
            if !added {
                return Err(format!(
                    "trusted key line '{line}' is not a valid Ed25519 public key"
                ));
            }
        }
        Ok(())
    }

    fn add_json_value(&mut self, value: &Value) -> std::result::Result<(), String> {
        match value.kind() {
            ValueKind::Text(text) => self.add_key(text.as_str()),
            ValueKind::List(items) => {
                for item in items.as_slice() {
                    self.add_json_value(item)?;
                }
                Ok(())
            }
            ValueKind::Record(fields) => {
                for key in [
                    "trusted_keys",
                    "trustedKeys",
                    "public_keys",
                    "publicKeys",
                    "keys",
                ] {
                    if let Some(nested) = fields.get(key) {
                        return self.add_json_value(nested);
                    }
                }
                for key in ["public_key", "publicKey", "key"] {
                    if let Some(text) = text_field(&fields, key) {
                        return self.add_key(&text);
                    }
                }
                for (_key, nested) in fields.iter() {
                    self.add_json_value(nested)?;
                }
                Ok(())
            }
            _ => Err("trusted key document holds a value that is not a key or list".to_string()),
        }
    }

    /// Reads a trust document from `path`.
    pub fn from_file(path: &Path) -> std::result::Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|error| {
            format!("cannot read trusted key file '{}': {error}", path.display())
        })?;
        let mut keys = Self::new();
        keys.add_text(&text)
            .map_err(|detail| format!("trusted key file '{}': {detail}", path.display()))?;
        if keys.is_empty() {
            return Err(format!(
                "trusted key file '{}' declares no public keys",
                path.display()
            ));
        }
        Ok(keys)
    }

    /// Whether `public_key` decodes to one of the configured trusted keys.
    pub fn contains_public_key(&self, public_key: &str) -> std::result::Result<bool, String> {
        let bytes = decode_ed25519_public_key(public_key)?;
        Ok(self.keys.contains(&bytes))
    }

    /// Adds every key from another trust set.
    pub fn merge(&mut self, other: TrustedKeys) {
        self.keys.extend(other.keys);
    }
}

#[derive(Debug, Clone)]
struct ModulePayload {
    bytes: Vec<u8>,
}

struct HttpBody {
    bytes: Vec<u8>,
    etag: Option<String>,
    fresh: bool,
}

/// A remote registry that fetches its sparse index over HTTP(S).
pub struct RemoteRegistry {
    base_url: String,
    cache: PathBuf,
    offline: bool,
    client: reqwest::blocking::Client,
    error: RefCell<Option<Error>>,
    indexes: RefCell<BTreeMap<String, Option<Vec<IndexEntry>>>>,
    downloads: RefCell<BTreeMap<(String, String), Option<ModulePayload>>>,
    manifests: RefCell<BTreeMap<String, Option<String>>>,
    locked: RefCell<BTreeMap<String, (Version, Option<String>)>>,
    trusted_keys: TrustedKeys,
}

impl RemoteRegistry {
    /// Opens a client rooted at `base_url` and caching responses under `cache`.
    ///
    /// `offline` forbids every network request: only cache reads are allowed.
    pub fn new(
        base_url: impl Into<String>,
        cache: impl Into<PathBuf>,
        offline: bool,
    ) -> Result<Self> {
        let base_url = base_url.into();
        let trimmed = base_url.trim_end_matches('/').to_string();
        if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
            return Err(Error::Runtime(
                format!("Registry URL '{base_url}' is not an https:// or http:// address"),
                Span::unknown(),
            ));
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(5))
            .no_proxy()
            .user_agent(format!("rb/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| {
                Error::Runtime(
                    format!("Cannot create the registry HTTP client: {error}"),
                    Span::unknown(),
                )
            })?;
        Ok(RemoteRegistry {
            base_url: trimmed,
            cache: cache.into(),
            offline,
            client,
            error: RefCell::new(None),
            indexes: RefCell::new(BTreeMap::new()),
            downloads: RefCell::new(BTreeMap::new()),
            manifests: RefCell::new(BTreeMap::new()),
            locked: RefCell::new(BTreeMap::new()),
            trusted_keys: TrustedKeys::new(),
        })
    }

    /// The registry root URL, without a trailing slash.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Whether this registry refuses all network requests.
    pub fn is_offline(&self) -> bool {
        self.offline
    }

    /// Remembers the lockfile entries so a downloaded artifact can be verified
    /// against the lock before it enters any cache.
    /// Installs the pinned Ed25519 keys trusted to sign registry entries.
    pub fn set_trusted_keys(&mut self, trusted_keys: TrustedKeys) {
        self.trusted_keys = trusted_keys;
    }

    pub fn set_locked_modules(&self, modules: &[LockedModule]) {
        let mut locked = self.locked.borrow_mut();
        locked.clear();
        for module in modules {
            locked.insert(module.name.clone(), (module.version, module.digest.clone()));
        }
    }

    fn record(&self, error: Error) {
        let mut slot = self.error.borrow_mut();
        if slot.is_none() {
            *slot = Some(error);
        }
    }

    /// Fetches `capabilities/<concept_id>.json` with ETag caching, returning
    /// `None` for a 404.
    pub fn capability(&self, concept_id: &str) -> Result<Option<String>> {
        if concept_id.is_empty()
            || !concept_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            return Err(Error::Runtime(
                format!(
                    "'{concept_id}' is not a capability id: an id holds letters, digits, '_' and '-'"
                ),
                Span::unknown(),
            ));
        }
        let url = join_url(&self.base_url, &format!("capabilities/{concept_id}.json"));
        let what = format!("capability '{concept_id}'");
        let Some(body) = self.http_get(&url, &what, MAX_INDEX_BYTES)? else {
            return Ok(None);
        };
        let text = String::from_utf8(body.bytes.clone()).map_err(|_| {
            Error::Runtime(
                format!("Registry capability '{concept_id}' is not valid UTF-8 text"),
                Span::unknown(),
            )
        })?;
        if body.fresh {
            self.store_http(&url, text.as_bytes(), body.etag.as_deref())?;
        }
        Ok(Some(text))
    }

    /// Fetches one registry-relative document with the shared ETag HTTP cache.
    ///
    /// A missing document is `None` both online (HTTP 404) and offline (no
    /// cached body), so discovery can probe candidate taxonomy files without
    /// turning an absent optional file into a fatal error. Paths are validated
    /// as registry-relative before any request or cache lookup.
    pub fn document_optional(&self, relative: &str) -> Result<Option<String>> {
        check_relative_document_path(relative)?;
        let url = join_url(&self.base_url, relative);
        let what = format!("registry document '{relative}'");
        if self.offline {
            let (body_path, _) = self.http_cache_paths(&url);
            if !body_path.is_file() {
                return Ok(None);
            }
        }
        let Some(body) = self.http_get(&url, &what, MAX_INDEX_BYTES)? else {
            return Ok(None);
        };
        let text = String::from_utf8(body.bytes.clone()).map_err(|_| {
            Error::Runtime(
                format!("Registry document '{relative}' at '{url}' is not valid UTF-8 text"),
                Span::unknown(),
            )
        })?;
        if body.fresh {
            self.store_http(&url, &body.bytes, body.etag.as_deref())?;
        }
        Ok(Some(text))
    }

    /// Package names near `target` in this remote registry, for the typosquat
    /// guard.
    ///
    /// A sparse index has no list-all endpoint, so when the exact `target`
    /// index is absent the guard probes the finite set of names one edit away
    /// (deletions, substitutions and insertions over the module-name
    /// alphabet). The target itself is checked first through the normal index
    /// cache, so a published exact name passes and no extra requests are made
    /// for it. When the exact lookup fails for any reason other than HTTP 404,
    /// or the client is offline, the guard returns no names and lets the normal
    /// resolution path report the failure.
    pub fn typosquat_known_names(&self, target: &str) -> Vec<String> {
        if self.entries_for(target).is_some() {
            return vec![target.to_string()];
        }
        let is_not_found = self
            .error
            .borrow()
            .as_ref()
            .is_some_and(|error| error.message().contains("(HTTP 404)"));
        if self.offline || !is_not_found {
            return Vec::new();
        }
        for candidate in edit_distance_one_names(target) {
            match self.fetch_index_document(&candidate) {
                Ok(Some((entries, declared))) if !entries.is_empty() => {
                    return vec![declared.unwrap_or(candidate)];
                }
                _ => continue,
            }
        }
        Vec::new()
    }

    fn index_url(&self, name: &str) -> String {
        join_url(&self.base_url, &index_relative_path(name))
    }

    fn entries_for(&self, name: &str) -> Option<Vec<IndexEntry>> {
        if let Some(cached) = self.indexes.borrow().get(name) {
            return cached.clone();
        }
        let outcome = match self.fetch_index(name) {
            Ok(entries) => entries,
            Err(error) => {
                self.record(error);
                None
            }
        };
        {
            let mut indexes = self.indexes.borrow_mut();
            indexes.insert(name.to_string(), outcome.clone());
            if let Some(entries) = &outcome {
                if let Some(first) = entries.first() {
                    if first.name != name {
                        indexes.insert(first.name.clone(), outcome.clone());
                    }
                }
            }
        }
        outcome
    }

    fn fetch_index(&self, name: &str) -> Result<Option<Vec<IndexEntry>>> {
        Ok(self.fetch_index_document(name)?.map(|(entries, _)| entries))
    }

    fn fetch_index_document(
        &self,
        name: &str,
    ) -> Result<Option<(Vec<IndexEntry>, Option<String>)>> {
        let url = self.index_url(name);
        let what = format!("index for module '{name}'");
        let Some(body) = self.http_get(&url, &what, MAX_INDEX_BYTES)? else {
            return Err(Error::Runtime(
                format!(
                    "Registry index for module '{name}' was not found at '{url}' (HTTP 404): \
                     no version of '{name}' is published by this registry"
                ),
                Span::unknown(),
            ));
        };
        let text = String::from_utf8(body.bytes.clone()).map_err(|_| {
            Error::Runtime(
                format!("Registry index for '{name}' at '{url}' is not valid UTF-8 text"),
                Span::unknown(),
            )
        })?;
        let declared_name = index_declared_name(&text);
        // A sparse index path is lowercase while the document keeps the
        // package's published casing. When a typosquat probe asks for the
        // lowercase candidate, verify the signed payload against the name the
        // document declares, provided it names the same module case-insensitively.
        let parse_name = match declared_name.as_deref() {
            Some(declared) if declared.eq_ignore_ascii_case(name) => declared,
            _ => name,
        };
        let entries = parse_index(parse_name, &text, &self.trusted_keys)?;
        if body.fresh {
            self.store_http(&url, &body.bytes, body.etag.as_deref())?;
        }
        Ok(Some((entries, declared_name)))
    }

    fn entry_for(&self, name: &str, version: &Version) -> Option<IndexEntry> {
        let entries = self.entries_for(name)?;
        entries.into_iter().find(|entry| entry.version == *version)
    }

    fn fetch_manifest_text(
        &self,
        name: &str,
        version: &Version,
        entry: &IndexEntry,
    ) -> Result<Option<String>> {
        if let Some(inline) = &entry.manifest {
            if let Some(expected) = &entry.manifest_sha256 {
                let actual = content_digest(inline.as_bytes());
                if actual != *expected {
                    return Err(Error::Runtime(
                        format!(
                            "Registry integrity check failed for the inline manifest of module \
                             '{name}' {version}: inline manifest sha256 is {actual}, index \
                             records {expected}"
                        ),
                        Span::unknown(),
                    ));
                }
            }
            return Ok(Some(inline.clone()));
        }
        let Some(manifest_url) = &entry.manifest_url else {
            return Ok(None);
        };
        let url = &join_url(&self.base_url, manifest_url);
        if let Some(cached) = self.manifests.borrow().get(url).cloned() {
            if let Some(text) = cached {
                if let Some(expected) = &entry.manifest_sha256 {
                    let actual = content_digest(text.as_bytes());
                    if actual != *expected {
                        return Err(Error::Runtime(
                            format!(
                                "Registry integrity check failed for the manifest of module \
                                 '{name}' {version}: cached sha256 is {actual}, index records \
                                 {expected}"
                            ),
                            Span::unknown(),
                        ));
                    }
                }
                return Ok(Some(text));
            }
            return Ok(None);
        }
        let what = format!("manifest for module '{name}' {version}");
        let outcome = match self.http_get(url, &what, MAX_INDEX_BYTES) {
            Ok(Some(body)) => {
                if let Some(expected) = &entry.manifest_sha256 {
                    let actual = content_digest(&body.bytes);
                    if actual != *expected {
                        Err(Error::Runtime(
                            format!(
                                "Registry integrity check failed for the manifest of module \
                                 '{name}' {version}: downloaded sha256 is {actual}, index records \
                                 {expected}"
                            ),
                            Span::unknown(),
                        ))
                    } else {
                        self.finish_manifest(name, version, url, body)
                    }
                } else {
                    self.finish_manifest(name, version, url, body)
                }
            }
            Ok(None) => Err(Error::Runtime(
                format!(
                    "Registry integrity check failed for module '{name}' {version}: the manifest \
                     at '{url}' was not found (HTTP 404)"
                ),
                Span::unknown(),
            )),
            Err(error) => Err(error),
        };
        let outcome = match outcome {
            Ok(text) => Some(text),
            Err(error) => {
                if self.offline {
                    match self.cached_manifest_for(name, version, entry) {
                        Ok(Some(text)) => {
                            self.manifests
                                .borrow_mut()
                                .insert(url.clone(), Some(text.clone()));
                            return Ok(Some(text));
                        }
                        Ok(None) => {}
                        Err(mismatch) => return Err(mismatch),
                    }
                }
                self.record(error);
                None
            }
        };
        self.manifests
            .borrow_mut()
            .insert(url.clone(), outcome.clone());
        Ok(outcome)
    }

    fn finish_manifest(
        &self,
        name: &str,
        version: &Version,
        url: &str,
        body: HttpBody,
    ) -> Result<String> {
        let text = String::from_utf8(body.bytes.clone()).map_err(|_| {
            Error::Runtime(
                format!("Registry manifest for '{name}' {version} at '{url}' is not valid UTF-8"),
                Span::unknown(),
            )
        })?;
        if body.fresh {
            self.store_http(url, &body.bytes, body.etag.as_deref())?;
        }
        Ok(text)
    }

    fn cached_manifest_for(
        &self,
        name: &str,
        version: &Version,
        entry: &IndexEntry,
    ) -> Result<Option<String>> {
        let Some((_, manifest)) = self.find_content_cache_artifact(name, &entry.sha256)? else {
            return Ok(None);
        };
        let Some(manifest) = manifest else {
            return Ok(None);
        };
        Ok(Some(verify_cached_manifest(
            name, version, entry, manifest,
        )?))
    }

    fn fetch_payload(&self, name: &str, version: &Version) -> Result<Option<ModulePayload>> {
        let Some(entry) = self.entry_for(name, version) else {
            return Ok(None);
        };
        let published_name = entry.name.as_str();
        verify_provenance(
            published_name,
            version,
            &entry,
            &entry.provenance,
            &self.trusted_keys,
        )?;
        let mut manifest_text = self.fetch_manifest_text(name, version, &entry)?;
        let artifact_url = join_url(&self.base_url, &entry.url);
        let what = format!("module '{name}' {version}");
        let fetched = self.http_get(&artifact_url, &what, MAX_ARTIFACT_BYTES);
        let body = match fetched {
            Ok(Some(body)) => body,
            Ok(None) => {
                return Err(Error::Runtime(
                    format!(
                        "Registry error: the artifact for module '{name}' {version} was not \
                         found at '{artifact_url}' (HTTP 404)"
                    ),
                    Span::unknown(),
                ))
            }
            Err(error) => {
                if self.offline {
                    if let Some((bytes, cached_manifest)) =
                        self.find_content_cache_artifact(name, &entry.sha256)?
                    {
                        if manifest_text.is_none() {
                            if let Some(manifest) = cached_manifest {
                                manifest_text =
                                    Some(verify_cached_manifest(name, version, &entry, manifest)?);
                            }
                        }
                        HttpBody {
                            bytes,
                            etag: None,
                            fresh: false,
                        }
                    } else {
                        return Err(error);
                    }
                } else {
                    return Err(error);
                }
            }
        };
        let actual = content_digest(&body.bytes);
        if actual != entry.sha256 {
            return Err(Error::Runtime(
                format!(
                    "Registry integrity check failed for module '{name}' {version}: the \
                     downloaded artifact hashes to {actual}, not the index checksum {}",
                    entry.sha256
                ),
                Span::unknown(),
            ));
        }
        let computed = manifest::module_digest(&body.bytes, manifest_text.as_deref());
        let locked_entry = self
            .locked
            .borrow()
            .get(name)
            .cloned()
            .or_else(|| self.locked.borrow().get(published_name).cloned());
        if let Some((locked_version, locked_digest)) = locked_entry {
            if locked_version == *version {
                if let Some(locked_digest) = locked_digest {
                    if computed != locked_digest {
                        return Err(Error::Runtime(
                            format!(
                                "Registry integrity check failed for module '{published_name}' \
                                 {version}: the downloaded artifact hashes to {computed}, but \
                                 redblue.lock records {locked_digest}. The artifact changed \
                                 under the lock; refusing it before it enters the cache"
                            ),
                            Span::unknown(),
                        ));
                    }
                }
            }
        }
        verify_provenance(
            published_name,
            version,
            &entry,
            &entry.provenance,
            &self.trusted_keys,
        )?;
        if body.fresh {
            self.store_http(&artifact_url, &body.bytes, body.etag.as_deref())?;
        }
        Ok(Some(ModulePayload { bytes: body.bytes }))
    }

    fn find_content_cache_artifact(
        &self,
        name: &str,
        expected_sha256: &str,
    ) -> Result<Option<(Vec<u8>, Option<String>)>> {
        let Some(entries) = fs::read_dir(&self.cache).ok() else {
            return Ok(None);
        };
        let mut directories: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .filter(|path| path.file_name().and_then(|n| n.to_str()) != Some("http"))
            .collect();
        directories.sort();
        for directory in directories {
            let module_path = directory.join(format!("{name}.rb"));
            let Ok(bytes) = fs::read(&module_path) else {
                continue;
            };
            if content_digest(&bytes) != expected_sha256 {
                continue;
            }
            let dir_name = directory
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            let manifest = fs::read_to_string(directory.join(MANIFEST_FILE)).ok();
            let computed = manifest::module_digest(&bytes, manifest.as_deref());
            let expected = format!("sha256:{dir_name}");
            if computed != expected {
                return Err(Error::Runtime(
                    format!(
                        "Registry integrity check failed for the cached manifest of module \
                         '{name}': content cache entry '{dir_name}' records module digest \
                         {expected}, but its bytes and manifest hash to {computed}; refusing \
                         the tampered cache entry"
                    ),
                    Span::unknown(),
                ));
            }
            return Ok(Some((bytes, manifest)));
        }
        Ok(None)
    }

    fn http_cache_paths(&self, url: &str) -> (PathBuf, PathBuf) {
        let key = content_digest(url.as_bytes());
        let hex = key.strip_prefix("sha256:").unwrap_or(&key);
        let directory = self.cache.join("http");
        (
            directory.join(format!("{hex}.body")),
            directory.join(format!("{hex}.etag")),
        )
    }

    fn store_http(&self, url: &str, bytes: &[u8], etag: Option<&str>) -> Result<()> {
        let (body_path, etag_path) = self.http_cache_paths(url);
        write_atomic(&body_path, bytes)?;
        match etag {
            Some(etag) => write_atomic(&etag_path, etag.as_bytes())?,
            None => match fs::remove_file(&etag_path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(Error::Io(format!(
                        "Cannot remove stale cache ETag '{}': {error}",
                        etag_path.display()
                    )))
                }
            },
        }
        Ok(())
    }

    fn http_get(&self, url: &str, what: &str, limit: u64) -> Result<Option<HttpBody>> {
        let (body_path, etag_path) = self.http_cache_paths(url);
        let cached_etag = fs::read_to_string(&etag_path).ok();
        if self.offline {
            let Ok(file) = fs::File::open(&body_path) else {
                return Err(Error::Runtime(
                    format!(
                        "Offline registry cache miss for {what} at '{url}': no cached response \
                         under '{}'; run the command online first to populate the cache",
                        self.cache.display()
                    ),
                    Span::unknown(),
                ));
            };
            let mut bytes = Vec::new();
            let mut limited = file.take(limit + 1);
            limited.read_to_end(&mut bytes).map_err(|error| {
                Error::Runtime(
                    format!(
                        "Truncated or unreadable cached response for {what} at '{url}': {error}"
                    ),
                    Span::unknown(),
                )
            })?;
            if bytes.len() as u64 > limit {
                return Err(Error::Runtime(
                    format!(
                        "Registry response for {what} at '{url}' exceeds the {limit}-byte limit"
                    ),
                    Span::unknown(),
                ));
            }
            return Ok(Some(HttpBody {
                bytes,
                etag: cached_etag,
                fresh: false,
            }));
        }
        let cached_body = fs::read(&body_path).ok();
        let mut request = self.client.get(url);
        if let (Some(etag), Some(_)) = (&cached_etag, &cached_body) {
            request = request.header("If-None-Match", etag);
        }
        let response = request.send().map_err(|error| {
            Error::Runtime(
                format!("Cannot reach registry for {what} at '{url}': {error}"),
                Span::unknown(),
            )
        })?;
        let status = response.status();
        if status.as_u16() == 304 {
            let Some(bytes) = cached_body else {
                return Err(Error::Runtime(
                    format!(
                        "Registry returned 304 Not Modified for {what} at '{url}', but the cache \
                         holds no response body"
                    ),
                    Span::unknown(),
                ));
            };
            let etag = response
                .headers()
                .get("ETag")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
                .or(cached_etag);
            return Ok(Some(HttpBody {
                bytes,
                etag,
                fresh: false,
            }));
        }
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(Error::Runtime(
                format!(
                    "Registry returned HTTP {} for {what} at '{url}'",
                    status.as_u16()
                ),
                Span::unknown(),
            ));
        }
        let declared = response.content_length();
        if let Some(length) = declared {
            if length > limit {
                return Err(Error::Runtime(
                    format!(
                        "Registry response for {what} at '{url}' is {length} bytes, larger than \
                         the {limit}-byte limit"
                    ),
                    Span::unknown(),
                ));
            }
        }
        let etag = response
            .headers()
            .get("ETag")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let mut bytes = Vec::new();
        response
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| {
                Error::Runtime(
                    format!("Truncated or unreadable download for {what} at '{url}': {error}"),
                    Span::unknown(),
                )
            })?;
        if bytes.len() as u64 > limit {
            return Err(Error::Runtime(
                format!("Registry response for {what} at '{url}' exceeds the {limit}-byte limit"),
                Span::unknown(),
            ));
        }
        if let Some(length) = declared {
            if bytes.len() as u64 != length {
                return Err(Error::Runtime(
                    format!(
                        "Truncated download for {what} at '{url}': expected {length} bytes, got {}",
                        bytes.len()
                    ),
                    Span::unknown(),
                ));
            }
        }
        Ok(Some(HttpBody {
            bytes,
            etag,
            fresh: true,
        }))
    }
}

impl Registry for RemoteRegistry {
    fn versions(&self, name: &str) -> Vec<Version> {
        let Some(entries) = self.entries_for(name) else {
            return Vec::new();
        };
        let mut versions: Vec<Version> = entries.into_iter().map(|entry| entry.version).collect();
        versions.sort();
        versions.dedup();
        versions
    }

    fn module_path(&self, name: &str, version: &Version) -> Option<String> {
        let entry = self.entry_for(name, version)?;
        let IndexEntry {
            name: published,
            path,
            ..
        } = entry;
        Some(path.unwrap_or_else(|| format!("modules/{published}/{version}/{published}.rb")))
    }

    fn module_manifest(&self, name: &str, version: &Version) -> Option<String> {
        let entry = self.entry_for(name, version)?;
        match self.fetch_manifest_text(name, version, &entry) {
            Ok(text) => text,
            Err(error) => {
                self.record(error);
                None
            }
        }
    }

    fn module_contents(&self, name: &str, version: &Version) -> Option<Vec<u8>> {
        let published_name = self
            .entry_for(name, version)
            .map(|entry| entry.name)
            .unwrap_or_else(|| name.to_string());
        let key = (published_name, version.to_string());
        if let Some(cached) = self.downloads.borrow().get(&key) {
            return cached.as_ref().map(|payload| payload.bytes.clone());
        }
        let payload = match self.fetch_payload(name, version) {
            Ok(payload) => payload,
            Err(error) => {
                self.record(error);
                None
            }
        };
        let result = payload.as_ref().map(|payload| payload.bytes.clone());
        self.downloads.borrow_mut().insert(key, payload);
        result
    }

    fn registry_error(&self) -> Option<Error> {
        self.error.borrow().clone()
    }
}

/// The package name an index document declares at its top level, when it has a
/// valid module-shaped `name` field.
fn index_declared_name(text: &str) -> Option<String> {
    let document = crate::runtime::parse_json_document(text).ok()?;
    let ValueKind::Record(fields) = document.kind() else {
        return None;
    };
    let name = text_field(&fields, "name")?;
    let trimmed = name.trim();
    crate::manifest::is_module_name(trimmed).then(|| trimmed.to_string())
}

/// Every valid module name one edit (Levenshtein distance 1) from `target`,
/// in deterministic order.
fn edit_distance_one_names(target: &str) -> Vec<String> {
    let canonical = target.to_ascii_lowercase();
    let chars: Vec<char> = canonical.chars().collect();
    let alphabet: Vec<char> = ('a'..='z')
        .chain('0'..='9')
        .chain(std::iter::once('_'))
        .collect();
    let mut candidates = std::collections::BTreeSet::new();
    // Deletions.
    for index in 0..chars.len() {
        let mut edited = chars.clone();
        edited.remove(index);
        let candidate: String = edited.into_iter().collect();
        if candidate != canonical && crate::manifest::is_module_name(&candidate) {
            candidates.insert(candidate);
        }
    }
    // Substitutions.
    for index in 0..chars.len() {
        for &letter in &alphabet {
            let mut edited = chars.clone();
            edited[index] = letter;
            let candidate: String = edited.into_iter().collect();
            if candidate != canonical && crate::manifest::is_module_name(&candidate) {
                candidates.insert(candidate);
            }
        }
    }
    // Insertions.
    for index in 0..=chars.len() {
        for &letter in &alphabet {
            let mut edited = chars.clone();
            edited.insert(index, letter);
            let candidate: String = edited.into_iter().collect();
            if candidate != canonical && crate::manifest::is_module_name(&candidate) {
                candidates.insert(candidate);
            }
        }
    }
    candidates.into_iter().collect()
}

/// Parses one sparse index document.
fn parse_index(name: &str, text: &str, trusted: &TrustedKeys) -> Result<Vec<IndexEntry>> {
    let document = crate::runtime::parse_json_document(text).map_err(|message| {
        Error::Runtime(
            format!("Registry index for '{name}' is not valid JSON: {message}"),
            Span::unknown(),
        )
    })?;
    match document.kind() {
        ValueKind::Record(fields) => {
            let versions = fields.get("versions").ok_or_else(|| {
                Error::Runtime(
                    format!("Registry index for '{name}' has no 'versions' field"),
                    Span::unknown(),
                )
            })?;
            parse_versions(name, versions, trusted)
        }
        ValueKind::List(items) => items
            .as_slice()
            .iter()
            .map(|item| parse_entry(name, None, item, trusted))
            .collect(),
        _ => Err(Error::Runtime(
            format!("Registry index for '{name}' must be a JSON object"),
            Span::unknown(),
        )),
    }
}

fn parse_versions(name: &str, versions: &Value, trusted: &TrustedKeys) -> Result<Vec<IndexEntry>> {
    match versions.kind() {
        ValueKind::List(items) => items
            .as_slice()
            .iter()
            .map(|item| parse_entry(name, None, item, trusted))
            .collect(),
        ValueKind::Record(map) => {
            let mut entries = Vec::new();
            for (version, item) in map.iter() {
                entries.push(parse_entry(name, Some(version), item, trusted)?);
            }
            Ok(entries)
        }
        _ => Err(Error::Runtime(
            format!(
                "Registry index for '{name}' has a 'versions' field that is not a JSON array or \
                 object"
            ),
            Span::unknown(),
        )),
    }
}

fn parse_entry(
    name: &str,
    default_version: Option<&str>,
    value: &Value,
    trusted: &TrustedKeys,
) -> Result<IndexEntry> {
    let ValueKind::Record(fields) = value.kind() else {
        return Err(Error::Runtime(
            format!("Registry index for '{name}' holds a version entry that is not a JSON object"),
            Span::unknown(),
        ));
    };
    let version_text = text_field(&fields, "version")
        .or_else(|| default_version.map(str::to_string))
        .ok_or_else(|| {
            Error::Runtime(
                format!("Registry index for '{name}' has a version entry without a 'version'"),
                Span::unknown(),
            )
        })?;
    let version = Version::parse(&version_text).map_err(|error| {
        Error::Runtime(
            format!(
                "Registry index for '{name}' has an invalid version '{version_text}': {}",
                error.message()
            ),
            Span::unknown(),
        )
    })?;
    let url = text_field(&fields, "url")
        .or_else(|| text_field(&fields, "download"))
        .or_else(|| text_field(&fields, "download_url"))
        .filter(|url| !url.trim().is_empty())
        .ok_or_else(|| {
            Error::Runtime(
                format!("Registry index for '{name}' version {version} has no download URL"),
                Span::unknown(),
            )
        })?;
    let digest_text = text_field(&fields, "sha256")
        .or_else(|| text_field(&fields, "checksum"))
        .or_else(|| text_field(&fields, "digest"))
        .ok_or_else(|| {
            Error::Runtime(
                format!("Registry index for '{name}' version {version} has no SHA-256 checksum"),
                Span::unknown(),
            )
        })?;
    let sha256 = normalize_sha256(name, &version, &digest_text)?;
    let manifest = text_field(&fields, "manifest").filter(|text| !text.trim().is_empty());
    let manifest_url = text_field(&fields, "manifest_url").filter(|text| !text.trim().is_empty());
    let manifest_sha256 = match text_field(&fields, "manifest_sha256") {
        Some(text) if !text.trim().is_empty() => Some(normalize_sha256(name, &version, &text)?),
        Some(_) => {
            return Err(Error::Runtime(
                format!(
                    "Registry index for '{name}' version {version} has an empty \
                     'manifest_sha256' field"
                ),
                Span::unknown(),
            ))
        }
        None => None,
    };
    if manifest.is_some() && manifest_sha256.is_none() {
        return Err(Error::Runtime(
            format!(
                "Registry index for '{name}' version {version} carries an inline manifest \
                 without manifest_sha256; refusing a manifest not pinned by a signed digest"
            ),
            Span::unknown(),
        ));
    }
    if manifest_url.is_some() && manifest_sha256.is_none() {
        return Err(Error::Runtime(
            format!(
                "Registry index for '{name}' version {version} carries a manifest_url without \
                 manifest_sha256; refusing a manifest not pinned by a signed digest"
            ),
            Span::unknown(),
        ));
    }
    if let (Some(inline), Some(expected)) = (&manifest, &manifest_sha256) {
        let actual = content_digest(inline.as_bytes());
        if actual != *expected {
            return Err(Error::Runtime(
                format!(
                    "Registry integrity check failed for the inline manifest of module '{name}' \
                     {version}: inline manifest sha256 is {actual}, index records {expected}"
                ),
                Span::unknown(),
            ));
        }
    }
    let provenance = parse_provenance(name, &version, &fields)?;
    let path = match text_field(&fields, "path") {
        Some(path) => Some(check_relative_path(name, &version, &path)?),
        None => None,
    };
    let entry = IndexEntry {
        name: name.to_string(),
        version,
        url,
        sha256,
        provenance,
        manifest,
        manifest_url,
        manifest_sha256,
        path,
    };
    verify_provenance(name, &entry.version, &entry, &entry.provenance, trusted)?;
    Ok(entry)
}

fn provenance_error(name: &str, version: &Version, detail: String) -> Error {
    Error::Runtime(
        format!(
            "Registry integrity check failed for the signed provenance of module '{name}' \
             {version}: {detail}"
        ),
        Span::unknown(),
    )
}

fn provenance_text(fields: &crate::value::Fields, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(text) = text_field(fields, key) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn parse_provenance(
    name: &str,
    version: &Version,
    fields: &crate::value::Fields,
) -> Result<Provenance> {
    let mut object = fields;
    if let Some(value) = fields.get("provenance") {
        match value.kind_ref() {
            Some(ValueKind::Record(inner)) => object = inner,
            _ => {
                return Err(provenance_error(
                    name,
                    version,
                    "the 'provenance' field must be a JSON object".to_string(),
                ))
            }
        }
    }
    let mut signature = provenance_text(object, &["signature", "sig", "value"]);
    let mut public_key = provenance_text(
        object,
        &[
            "public_key",
            "publicKey",
            "verification_key",
            "verificationKey",
            "key",
        ],
    );
    let mut publisher = provenance_text(
        object,
        &[
            "publisher",
            "signed_by",
            "signedBy",
            "signer",
            "key_id",
            "keyId",
        ],
    );
    let explicit_provenance = !std::ptr::eq(object, fields);
    let mut signature_record = None;
    if signature.is_none() {
        if let Some(value) = object.get("signature") {
            if let Some(ValueKind::Record(nested)) = value.kind_ref() {
                signature_record = Some(nested.clone());
                signature = provenance_text(nested, &["signature", "sig", "value"]);
                if public_key.is_none() {
                    public_key = provenance_text(
                        nested,
                        &["public_key", "publicKey", "key", "verification_key"],
                    );
                }
                if publisher.is_none() {
                    publisher =
                        provenance_text(nested, &["publisher", "signed_by", "signer", "key_id"]);
                }
            }
        }
    }
    if public_key.is_none() && !std::ptr::eq(object, fields) {
        public_key = provenance_text(fields, &["public_key", "publicKey", "key"]);
    }
    if publisher.is_none() {
        publisher = provenance_text(fields, &["publisher", "signed_by", "signer"]);
    }
    // `type` is only an algorithm spelling inside an explicit provenance or
    // signature object; a top-level index entry may carry `"type": "module"`.
    let algorithm = provenance_text(
        object,
        if explicit_provenance {
            &["algorithm", "alg", "type"]
        } else {
            &["algorithm", "alg"]
        },
    )
    .or_else(|| {
        signature_record.and_then(|nested| provenance_text(&nested, &["algorithm", "alg", "type"]))
    });
    if let Some(algorithm) = algorithm {
        let normalized = algorithm.to_ascii_lowercase();
        if normalized != "ed25519"
            && normalized != "ed-25519"
            && normalized != "ed25519-sha512"
            && normalized != "ed25519ph"
        {
            return Err(provenance_error(
                name,
                version,
                format!(
                    "unsupported provenance signature algorithm '{algorithm}'; expected ed25519"
                ),
            ));
        }
    }
    let Some(signature) = signature else {
        return Err(provenance_error(
            name,
            version,
            "the entry has no signed provenance (missing signature); refusing an unsigned package"
                .to_string(),
        ));
    };
    let Some(public_key) = public_key else {
        return Err(provenance_error(
            name,
            version,
            "the entry has no signed provenance (missing public_key for its signature); \
             refusing an unsigned package"
                .to_string(),
        ));
    };
    Ok(Provenance {
        publisher: publisher.unwrap_or_default(),
        public_key,
        signature,
    })
}

fn decode_fixed_bytes(
    text: &str,
    expected: usize,
    what: &str,
) -> std::result::Result<Vec<u8>, String> {
    let trimmed = text.trim();
    let stripped = trimmed
        .strip_prefix("ed25519:")
        .or_else(|| trimmed.strip_prefix("0x"))
        .unwrap_or(trimmed);
    if stripped.len() == expected * 2 {
        if let Ok(bytes) = hex::decode(stripped) {
            if bytes.len() == expected {
                return Ok(bytes);
            }
        }
    }
    for engine in [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::STANDARD_NO_PAD,
        base64::engine::general_purpose::URL_SAFE,
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ] {
        if let Ok(bytes) = engine.decode(stripped) {
            if bytes.len() == expected {
                return Ok(bytes);
            }
        }
    }
    Err(format!(
        "malformed {what}: expected {expected} bytes encoded as hex or base64"
    ))
}

fn decode_ed25519_public_key(public_key: &str) -> std::result::Result<[u8; 32], String> {
    let trimmed = public_key.trim();
    let raw = if trimmed.starts_with("-----BEGIN") {
        let mut body = String::new();
        let mut inside = false;
        for line in trimmed.lines() {
            let line = line.trim();
            if line.starts_with("-----BEGIN") {
                inside = true;
                continue;
            }
            if line.starts_with("-----END") {
                break;
            }
            if inside {
                body.push_str(line);
            }
        }
        let der = base64::engine::general_purpose::STANDARD
            .decode(body.as_bytes())
            .map_err(|error| format!("invalid PEM public key: {error}"))?;
        const ED25519_SPKI_PREFIX: [u8; 12] = [
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        if let Some(key) = der.strip_prefix(&ED25519_SPKI_PREFIX) {
            if key.len() == 32 {
                key.to_vec()
            } else {
                return Err("invalid PEM public key: expected a 32-byte Ed25519 key".to_string());
            }
        } else if der.len() == 32 {
            der
        } else {
            return Err(
                "invalid PEM public key: expected an Ed25519 SubjectPublicKeyInfo".to_string(),
            );
        }
    } else {
        decode_fixed_bytes(trimmed, 32, "public key")?
    };
    raw.try_into()
        .map_err(|_| "invalid Ed25519 public key: expected 32 bytes".to_string())
}

#[cfg(not(target_arch = "wasm32"))]
fn verify_ed25519_signature(
    public_key: &str,
    signature: &[u8],
    payload: &[u8],
) -> std::result::Result<(), String> {
    use ed25519_dalek::{Signature, VerifyingKey};

    let key_bytes = decode_ed25519_public_key(public_key)?;
    let key = VerifyingKey::from_bytes(&key_bytes)
        .map_err(|error| format!("invalid Ed25519 public key: {error}"))?;
    let signature_bytes: [u8; 64] = signature
        .try_into()
        .map_err(|_| "malformed signature: expected 64 bytes".to_string())?;
    let signature = Signature::from_bytes(&signature_bytes);
    match key.verify_strict(payload, &signature) {
        Ok(()) => Ok(()),
        Err(_) => Err("Ed25519 signature does not match the entry's canonical payload".to_string()),
    }
}

#[cfg(target_arch = "wasm32")]
fn verify_ed25519_signature(
    _public_key: &str,
    _signature: &[u8],
    _payload: &[u8],
) -> std::result::Result<(), String> {
    Err("Ed25519 provenance verification is unavailable on this target".to_string())
}

fn verify_provenance(
    name: &str,
    version: &Version,
    entry: &IndexEntry,
    provenance: &Provenance,
    trusted: &TrustedKeys,
) -> Result<()> {
    if trusted.is_empty() {
        return Err(provenance_error(
            name,
            version,
            "no trusted Ed25519 provenance key is configured; refusing a self-embedded \
             public_key (pass --trusted-key, set RB_TRUSTED_KEYS, or add redblue.trust)"
                .to_string(),
        ));
    }
    let trusted_key = trusted
        .contains_public_key(&provenance.public_key)
        .map_err(|detail| provenance_error(name, version, detail))?;
    if !trusted_key {
        let key_bytes = decode_ed25519_public_key(&provenance.public_key)
            .map_err(|detail| provenance_error(name, version, detail))?;
        let fingerprint = content_digest(&key_bytes);
        return Err(provenance_error(
            name,
            version,
            format!(
                "provenance public key {fingerprint} (publisher '{}') is not in the configured \
                 trusted key set; refusing an untrusted signing key",
                provenance.publisher
            ),
        ));
    }
    let signature = decode_fixed_bytes(&provenance.signature, 64, "signature")
        .map_err(|detail| provenance_error(name, version, detail))?;
    let inline_manifest_digest = entry
        .manifest
        .as_ref()
        .map(|manifest| content_digest(manifest.as_bytes()));
    let payload = provenance_payload(
        name,
        &version.to_string(),
        &entry.sha256,
        &entry.url,
        &provenance.publisher,
        ProvenanceManifest {
            sha256: entry.manifest_sha256.as_deref(),
            digest: inline_manifest_digest.as_deref(),
            url: entry.manifest_url.as_deref(),
        },
    );
    verify_ed25519_signature(&provenance.public_key, &signature, payload.as_bytes())
        .map_err(|detail| provenance_error(name, version, detail))
}

fn text_field(fields: &crate::value::Fields, key: &str) -> Option<String> {
    match fields.get(key)?.kind() {
        ValueKind::Text(text) => Some(text.as_str().to_string()),
        _ => None,
    }
}

fn normalize_sha256(name: &str, version: &Version, text: &str) -> Result<String> {
    let raw = text.strip_prefix("sha256:").unwrap_or(text);
    if raw.len() != 64 || !raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::Runtime(
            format!(
                "Registry index for '{name}' version {version} has malformed SHA-256 '{text}': \
                 expected 64 hexadecimal characters, optionally prefixed with 'sha256:'"
            ),
            Span::unknown(),
        ));
    }
    Ok(format!("sha256:{}", raw.to_ascii_lowercase()))
}

/// Verifies a cached module manifest against the index checksum when the
/// index records one. The content cache is untrusted like the HTTP cache.
fn verify_cached_manifest(
    name: &str,
    version: &Version,
    entry: &IndexEntry,
    manifest: String,
) -> Result<String> {
    if let Some(expected) = &entry.manifest_sha256 {
        let actual = content_digest(manifest.as_bytes());
        if actual != *expected {
            return Err(Error::Runtime(
                format!(
                    "Registry integrity check failed for the cached manifest of module '{name}' \
                     {version}: cached manifest hashes to {actual}, index records {expected}"
                ),
                Span::unknown(),
            ));
        }
    }
    Ok(manifest)
}

fn check_relative_path(name: &str, version: &Version, path: &str) -> Result<String> {
    let candidate = Path::new(path);
    let escapes = candidate.components().any(|component| {
        matches!(
            component,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    });
    let expected = format!("modules/{name}/{version}/{name}.rb");
    if path.is_empty() || candidate.is_absolute() || escapes || path != expected {
        return Err(Error::Runtime(
            format!(
                "Registry index for '{name}' version {version} has unsafe module path '{path}': \
                 a module must publish at '{expected}'"
            ),
            Span::unknown(),
        ));
    }
    Ok(expected)
}

/// The sparse index path for `name`: `index/<aa>/<bb>/<name>.json`.
pub fn index_relative_path(name: &str) -> String {
    let canonical = name.to_ascii_lowercase();
    let chars: Vec<char> = canonical.chars().collect();
    if chars.len() >= 4 {
        let first: String = chars[..2].iter().collect();
        let second: String = chars[2..4].iter().collect();
        format!("index/{first}/{second}/{canonical}.json")
    } else if chars.len() == 3 {
        let first: String = chars[..2].iter().collect();
        let third: String = chars[2..3].iter().collect();
        format!("index/{first}/{third}/{canonical}.json")
    } else {
        format!("index/{canonical}.json")
    }
}

fn check_relative_document_path(relative: &str) -> Result<()> {
    if relative.is_empty()
        || relative.starts_with('/')
        || relative.contains('\\')
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(Error::Runtime(
            format!("Registry document path '{relative}' is not a safe relative path"),
            Span::unknown(),
        ));
    }
    if relative.contains("://") {
        return Err(Error::Runtime(
            format!("Registry document path '{relative}' must be relative to the registry root"),
            Span::unknown(),
        ));
    }
    Ok(())
}

fn join_url(base: &str, relative: &str) -> String {
    if relative.starts_with("http://") || relative.starts_with("https://") {
        return relative.to_string();
    }
    let base = base.trim_end_matches('/');
    if let Some(rest) = relative.strip_prefix('/') {
        let origin = match base.find("://") {
            Some(index) => {
                let after_scheme = &base[index + 3..];
                match after_scheme.find('/') {
                    Some(slash) => &base[..index + 3 + slash],
                    None => base,
                }
            }
            None => base,
        };
        return format!("{origin}/{rest}");
    }
    format!("{base}/{relative}")
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().ok_or_else(|| {
        Error::Io(format!(
            "Cache path '{}' has no parent directory",
            path.display()
        ))
    })?;
    fs::create_dir_all(parent).map_err(|error| {
        Error::Io(format!(
            "Cannot create cache directory '{}': {error}",
            parent.display()
        ))
    })?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("cache");
    let temp = parent.join(format!(
        "{name}.tmp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&temp, bytes).map_err(|error| {
        Error::Io(format!(
            "Cannot write cache file '{}': {error}",
            temp.display()
        ))
    })?;
    match fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        Err(first) => {
            if cfg!(windows) && path.exists() {
                let _ = fs::remove_file(path);
                if fs::rename(&temp, path).is_ok() {
                    return Ok(());
                }
            }
            let _ = fs::remove_file(&temp);
            Err(Error::Io(format!(
                "Cannot move cache file '{}' into place at '{}': {first}",
                temp.display(),
                path.display()
            )))
        }
    }
}
