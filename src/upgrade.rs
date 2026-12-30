//! `rb upgrade` / `rb update`: atomic self-update from GitHub Releases, plus
//! the cached out-of-date notice older binaries print on an interactive start.
//!
//! The interesting edges are kept as pure functions so they can be tested
//! without a network or a writable installation directory: version parsing and
//! comparison, platform asset selection, cache/throttle state, download
//! validation and the staging paths a Windows self-replace needs.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::value::{Value, ValueKind};

/// The GitHub repository releases are published to.
pub const REPO: &str = "authorss81/redblue";

/// The GitHub API endpoint that names the newest release.
pub const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/authorss81/redblue/releases/latest";

/// The GitHub API endpoint that names one release by tag.
pub const RELEASES_API: &str = "https://api.github.com/repos/authorss81/redblue/releases";

/// How long a completed update check is trusted before another one is made.
pub const CACHE_TTL_SECS: u64 = 24 * 60 * 60;

/// Overrides the cache file location. The tests and CI use this to stay off
/// the real user cache.
pub const CACHE_ENV: &str = "RB_UPDATE_CACHE";

/// Setting this (to any non-empty value) disables the out-of-date notice.
pub const DISABLE_ENV: &str = "RB_NO_UPDATE_CHECK";

/// A `major.minor.patch` version. Deriving `Ord` orders the fields in
/// declaration order, which is exactly semantic-version precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Parses `v1.2.3` or `1.2.3`. Every part must be a decimal `u64`; a missing,
/// extra, non-numeric or out-of-range part is refused rather than guessed at.
pub fn parse_version(text: &str) -> Result<Version, String> {
    let trimmed = text.trim();
    let body = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if body.is_empty() {
        return Err(format!("version '{text}' is empty"));
    }

    let mut parts = body.split('.');
    let major = version_part(&mut parts, "major", text)?;
    let minor = version_part(&mut parts, "minor", text)?;
    let patch = version_part(&mut parts, "patch", text)?;
    if parts.next().is_some() {
        return Err(format!(
            "version '{text}' has more than three components (expected major.minor.patch)"
        ));
    }

    Ok(Version {
        major,
        minor,
        patch,
    })
}

fn version_part(
    parts: &mut std::str::Split<'_, char>,
    name: &str,
    text: &str,
) -> Result<u64, String> {
    let raw = parts
        .next()
        .ok_or_else(|| format!("version '{text}' is missing its {name} component"))?;
    if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!(
            "version '{text}' has a non-numeric {name} component '{raw}'"
        ));
    }
    raw.parse::<u64>()
        .map_err(|_| format!("version '{text}' has a {name} component out of range"))
}

/// The version this binary was built as.
pub fn current_version() -> Result<Version, String> {
    parse_version(env!("CARGO_PKG_VERSION"))
}

/// Whether `latest` is strictly newer than `current`.
pub fn is_newer(current: &Version, latest: &Version) -> bool {
    latest > current
}

/// The line an older binary prints on an interactive start, if there is a
/// newer release. The message names the command that fixes it.
pub fn notice(current: &Version, latest: &Version) -> Option<String> {
    if is_newer(current, latest) {
        Some(format!(
            "Your rb version is old; run `rb upgrade` to update to v{latest}"
        ))
    } else {
        None
    }
}

/// The release asset for an operating system and architecture. The release
/// workflow builds exactly two binaries: `rb` on x86_64 Linux and `rb.exe` on
/// x86_64 Windows. Every other combination is refused rather than mapped onto
/// an x86_64 Linux binary, which would overwrite a working `rb` with an
/// incompatible one on an aarch64 or macOS host.
pub fn asset_name_for(os: &str, arch: &str) -> Result<&'static str, String> {
    let os = os.to_ascii_lowercase();
    let arch = arch.to_ascii_lowercase();
    let x86_64 = matches!(arch.as_str(), "x86_64" | "amd64");
    match (os.as_str(), x86_64) {
        ("windows" | "win32", true) => Ok("rb.exe"),
        ("linux", true) => Ok("rb"),
        ("windows" | "win32" | "linux" | "macos" | "darwin", false) => Err(format!(
            "rb upgrade has no release asset for {os} on {arch}; the release \
             workflow publishes only x86_64 binaries"
        )),
        _ => Err(format!(
            "rb upgrade has no release asset for operating system '{os}'"
        )),
    }
}

/// The asset name for the platform this binary runs on.
pub fn current_asset() -> Result<&'static str, String> {
    asset_name_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// The checksum asset that accompanies a binary, when a release publishes one.
pub fn checksum_asset_name(asset: &str) -> String {
    format!("{asset}.sha256")
}

/// The temporary path the new binary is written to before it replaces the
/// running one. It appends to the full file name so `rb.exe` stages as
/// `rb.exe.new`, never as `rb.new`.
pub fn staging_path(executable: &Path) -> PathBuf {
    append_suffix(executable, ".new")
}

/// The path a Windows self-replace renames the running binary to before moving
/// the staged binary into place.
pub fn backup_path(executable: &Path) -> PathBuf {
    append_suffix(executable, ".old")
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Refuses an untrusted download before it can be installed.
///
/// An empty body is always refused: it is what a failed or rate-limited
/// download looks like, and writing it over `rb` would destroy the binary.
/// A missing checksum is refused as well. Installing a remote executable that
/// no digest vouches for is a supply-chain hole, so the updater fails closed
/// rather than treating "non-empty" as good enough. When a checksum is present,
/// a malformed or mismatched digest is refused too.
pub fn verify_download(bytes: &[u8], expected_sha256: Option<&str>) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("the downloaded rb binary is empty".to_string());
    }
    let expected = expected_sha256.ok_or_else(|| {
        "the release publishes no SHA-256 checksum; refusing to install an unverified binary"
            .to_string()
    })?;
    let expected = expected.split_whitespace().next().unwrap_or("");
    // GitHub writes the digest as `sha256:<hex>`; a conventional checksum file
    // writes the bare hex digest, optionally followed by the file name. Accept
    // both spellings of the same value.
    let expected = expected
        .strip_prefix("sha256:")
        .or_else(|| expected.strip_prefix("SHA256:"))
        .unwrap_or(expected)
        .to_ascii_lowercase();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("the published checksum is not a 64-character SHA-256 hex digest".to_string());
    }
    let actual = hex::encode(Sha256::digest(bytes));
    if actual != expected {
        return Err(format!(
            "checksum mismatch: expected {expected}, got {actual}"
        ));
    }
    Ok(())
}

/// The on-disk state that throttles update checks and remembers the last seen
/// release. It is deliberately tiny and line-oriented so a half-written cache
/// is simply rejected rather than trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCache {
    pub latest: Option<Version>,
    pub checked_at: u64,
    /// The newest release already announced, so the notice is printed once per
    /// release rather than on every command for the life of the cache entry.
    pub notified: Option<Version>,
}

impl UpdateCache {
    pub fn fresh(&self, now: u64, ttl: u64) -> bool {
        now.saturating_sub(self.checked_at) < ttl
    }

    /// Whether `latest` still needs to be announced.
    pub fn should_notify(&self, current: &Version, latest: &Version) -> bool {
        notice(current, latest).is_some() && self.notified != Some(*latest)
    }

    pub fn render(&self) -> String {
        format!(
            "latest={}\nchecked_at={}\nnotified={}\n",
            self.latest.map(|v| v.to_string()).unwrap_or_default(),
            self.checked_at,
            self.notified.map(|v| v.to_string()).unwrap_or_default()
        )
    }

    pub fn parse(text: &str) -> Result<UpdateCache, String> {
        let mut latest = None;
        let mut checked_at = None;
        let mut notified = None;
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "latest" if !value.trim().is_empty() => {
                    latest = Some(parse_version(value)?);
                }
                "checked_at" => {
                    checked_at =
                        Some(value.trim().parse::<u64>().map_err(|_| {
                            format!("cache has a non-numeric checked_at '{value}'")
                        })?);
                }
                "notified" if !value.trim().is_empty() => {
                    notified = Some(parse_version(value)?);
                }
                _ => {}
            }
        }
        let checked_at = checked_at.ok_or_else(|| "cache has no checked_at line".to_string())?;
        Ok(UpdateCache {
            latest,
            checked_at,
            notified,
        })
    }
}

/// Whether the interactive notice may run at all. Scripts and CI must never
/// see it, so a non-terminal stderr or a truthy `CI` disables it.
pub fn notice_allowed(is_ci: bool, is_terminal: bool) -> bool {
    !is_ci && is_terminal
}

/// Whether the `CI` environment variable is truthy.
pub fn ci_env_set() -> bool {
    match std::env::var("CI") {
        Ok(value) => {
            let value = value.trim();
            !value.is_empty()
                && !value.eq_ignore_ascii_case("false")
                && !value.eq_ignore_ascii_case("no")
                && value != "0"
        }
        Err(_) => false,
    }
}

/// The cache file location, honouring `RB_UPDATE_CACHE` before the usual XDG
/// and home locations.
///
/// When neither `HOME` nor `XDG_CACHE_HOME` names a per-user directory, caching
/// is refused rather than falling back to a shared, world-writable temporary
/// directory: writing there lets another local user redirect the cache through
/// a symlink or collide with this user's entry.
pub fn cache_path() -> Option<PathBuf> {
    if let Ok(path) = std::env::var(CACHE_ENV) {
        if !path.trim().is_empty() {
            return Some(PathBuf::from(path));
        }
    }
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(base.join("redblue").join("update-check"))
}

/// A release asset: its published name, the URL it downloads from, and the
/// `sha256:<hex>` digest GitHub computes for the uploaded bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub digest: Option<String>,
}

/// One GitHub release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: Version,
    pub assets: Vec<Asset>,
}

impl Release {
    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|asset| asset.name == name)
    }

    /// Parses the subset of the GitHub release JSON this needs with the
    /// language's own JSON reader, so nested objects such as each asset's
    /// `uploader` cannot truncate the asset list. The API's shape is stable,
    /// but a response without `tag_name` is refused rather than treated as
    /// "no release".
    pub fn parse(json: &str) -> Result<Release, String> {
        let document = crate::runtime::parse_json_document(json)?;
        let tag = text_field(&document, "tag_name")
            .ok_or_else(|| "the release response has no tag_name".to_string())?;
        let tag = parse_version(&tag)?;

        let mut assets = Vec::new();
        if let Some(ValueKind::List(items)) = record_field(&document, "assets").map(Value::kind) {
            for item in items.as_slice() {
                let (Some(name), Some(url)) = (
                    text_field(item, "name"),
                    text_field(item, "browser_download_url"),
                ) else {
                    continue;
                };
                assets.push(Asset {
                    name,
                    url,
                    digest: text_field(item, "digest").filter(|digest| !digest.trim().is_empty()),
                });
            }
        }

        Ok(Release { tag, assets })
    }
}

fn record_field<'a>(value: &'a Value, field: &str) -> Option<&'a Value> {
    match value.kind_ref() {
        Some(ValueKind::Record(fields)) => fields.get(field),
        _ => None,
    }
}

fn text_field(value: &Value, field: &str) -> Option<String> {
    match record_field(value, field)?.kind() {
        ValueKind::Text(text) => Some(text.as_str().to_string()),
        _ => None,
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(any(not(target_arch = "wasm32"), test))]
fn read_cache(path: &Path) -> Option<UpdateCache> {
    let text = fs::read_to_string(path).ok()?;
    UpdateCache::parse(&text).ok()
}

fn write_cache(path: &Path, cache: &UpdateCache) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create the update cache directory: {error}"))?;
    }
    fs::write(path, cache.render())
        .map_err(|error| format!("cannot write the update cache: {error}"))
}

/// Returns the cache to use for a notice, consulting the network only when the
/// on-disk cache is absent or stale. A failed check is written back with
/// `latest = None`, so an offline user waits out the TTL instead of paying the
/// connect timeout on every command.
#[cfg(not(target_arch = "wasm32"))]
fn cache_for_notice<F>(path: &Path, now: u64, fetch: F) -> UpdateCache
where
    F: FnOnce() -> Result<Release, String>,
{
    let previous = read_cache(path);
    if let Some(cache) = &previous {
        if cache.fresh(now, CACHE_TTL_SECS) {
            return cache.clone();
        }
    }
    match fetch() {
        Ok(release) => {
            // A TTL refresh of the same release must not forget that it was
            // already announced; only a genuinely different release resets
            // the notice throttle. Key off `notified` (not `latest`) so a
            // failed check in between — which clears `latest` but preserves
            // `notified` — cannot re-arm the notice for a version the user
            // has already seen.
            let notified = previous.as_ref().and_then(|cache| {
                if cache.notified == Some(release.tag) {
                    cache.notified
                } else {
                    None
                }
            });
            let cache = UpdateCache {
                latest: Some(release.tag),
                checked_at: now,
                notified,
            };
            let _ = write_cache(path, &cache);
            cache
        }
        Err(_) => {
            let cache = UpdateCache {
                latest: None,
                checked_at: now,
                notified: previous.as_ref().and_then(|cache| cache.notified),
            };
            let _ = write_cache(path, &cache);
            cache
        }
    }
}

/// Prints the out-of-date notice on an interactive, non-CI start. A cached
/// result is trusted for [`CACHE_TTL_SECS`]; only then is GitHub consulted,
/// with short timeouts, and any failure is silent so a network outage can
/// never break a command.
#[cfg(not(target_arch = "wasm32"))]
pub fn maybe_notify() {
    if std::env::var(DISABLE_ENV).is_ok_and(|value| !value.trim().is_empty()) {
        return;
    }
    use std::io::IsTerminal;
    if !notice_allowed(ci_env_set(), std::io::stderr().is_terminal()) {
        return;
    }

    let Ok(current) = current_version() else {
        return;
    };
    let Some(path) = cache_path() else {
        return;
    };
    let now = unix_now();
    let mut cache = cache_for_notice(&path, now, fetch_latest_quickly);
    let Some(latest) = cache.latest else {
        return;
    };

    if cache.should_notify(&current, &latest) {
        if let Some(message) = notice(&current, &latest) {
            eprintln!("{message}");
        }
        cache.notified = Some(latest);
        let _ = write_cache(&path, &cache);
    }
}

#[cfg(target_arch = "wasm32")]
pub fn maybe_notify() {}

/// The parsed `rb upgrade` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeAction {
    pub check: bool,
    pub version: Option<Version>,
    pub help: bool,
}

/// Parses `rb upgrade` / `rb update` arguments. Unknown flags are refused so a
/// typo cannot silently install something the caller did not ask for.
pub fn parse_upgrade_args(args: &[String]) -> Result<UpgradeAction, String> {
    let mut check = false;
    let mut version = None;
    let mut help = false;
    let mut index = 0;

    while index < args.len() {
        let argument = &args[index];
        match argument.as_str() {
            "--help" | "-h" => help = true,
            "--check" => check = true,
            "--version" => {
                index += 1;
                let value = args.get(index).ok_or_else(|| {
                    "--version needs a version, as in `rb upgrade --version v0.16.0`".to_string()
                })?;
                version = Some(parse_version(value)?);
            }
            other if other.starts_with("--version=") => {
                version = Some(parse_version(&other["--version=".len()..])?);
            }
            other => return Err(format!("rb upgrade does not take '{other}'")),
        }
        index += 1;
    }

    Ok(UpgradeAction {
        check,
        version,
        help,
    })
}

/// The help text for both spellings of the command.
pub fn help_text() -> String {
    [
        "Usage: rb upgrade [--check] [--version <tag>]",
        "       rb update  [--check] [--version <tag>]",
        "",
        "Update rb to the latest GitHub release (alias: rb update).",
        "",
        "Options:",
        "  --check           Report whether a newer release exists, without installing it",
        "  --version <tag>   Install a specific release, as in `rb upgrade --version v0.16.0`",
        "  --help, -h        Show this help",
    ]
    .join("\n")
}

/// The outcome of applying an already-fetched release. [`run`] turns this into
/// the line the user sees, so the install logic can be exercised locally with a
/// mocked release instead of the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateOutcome {
    UpToDate { current: Version },
    Available { current: Version, target: Version },
    Installed { current: Version, target: Version },
}

/// Decides what an `rb upgrade` invocation does with an already-fetched release:
/// report, refuse, or install. Split out from [`run`] so the success path can be
/// tested against a local release and a local binary.
fn apply_release<F>(
    action: &UpgradeAction,
    current: Version,
    release: &Release,
    executable: &Path,
    download: F,
) -> Result<UpdateOutcome, String>
where
    F: Fn(&str) -> Result<Vec<u8>, String>,
{
    // `--check` reports on any host; it must not demand that this platform
    // has a downloadable asset, only an install does.
    if action.check {
        return Ok(check_outcome(action, current, release));
    }
    let asset_name = current_asset()?;
    apply_release_for_asset(action, current, release, executable, asset_name, download)
}

fn check_outcome(action: &UpgradeAction, current: Version, release: &Release) -> UpdateOutcome {
    let target = release.tag;
    if action.version.is_some() || is_newer(&current, &target) {
        UpdateOutcome::Available { current, target }
    } else {
        UpdateOutcome::UpToDate { current }
    }
}

/// The host-independent body of [`apply_release`]. `asset_name` is passed in
/// so the local-release tests can name a supported asset on any host instead
/// of depending on the machine running the suite.
fn apply_release_for_asset<F>(
    action: &UpgradeAction,
    current: Version,
    release: &Release,
    executable: &Path,
    asset_name: &str,
    download: F,
) -> Result<UpdateOutcome, String>
where
    F: Fn(&str) -> Result<Vec<u8>, String>,
{
    let target = release.tag;
    let explicit = action.version.is_some();

    // The latest-release path keeps its "only newer" guard. An explicit
    // `--version` installs exactly the release the user named, including a
    // reinstall or a deliberate downgrade.
    if !explicit && !is_newer(&current, &target) {
        return Ok(UpdateOutcome::UpToDate { current });
    }

    let asset = release
        .asset(asset_name)
        .ok_or_else(|| format!("release v{target} does not publish a '{asset_name}' asset"))?;
    let checksum_name = checksum_asset_name(asset_name);

    // Resolve the expected digest before transferring the binary. GitHub
    // computes a `sha256:<hex>` digest for every uploaded asset and returns it
    // in the release JSON, so the current release workflow needs no separate
    // `.sha256` asset. A release that publishes neither is refused before a
    // byte of the binary is downloaded.
    let expected = match asset
        .digest
        .as_deref()
        .filter(|digest| !digest.trim().is_empty())
    {
        Some(digest) => digest.to_string(),
        None => {
            let checksum = release.asset(&checksum_name).ok_or_else(|| {
                format!(
                    "release v{target} publishes neither a digest nor a '{checksum_name}' \
                     checksum; refusing to install an unverified binary"
                )
            })?;
            String::from_utf8_lossy(&download(&checksum.url)?).into_owned()
        }
    };

    let bytes = download(&asset.url)?;
    verify_download(&bytes, Some(&expected))?;

    install_binary(executable, &bytes)?;
    Ok(UpdateOutcome::Installed { current, target })
}

/// Runs the updater. `check` only reports; otherwise the release's asset is
/// downloaded, validated, and atomically moved over the running binary.
pub fn run(args: &[String]) -> Result<(), String> {
    let action = parse_upgrade_args(args)?;
    if action.help {
        println!("{}", help_text());
        return Ok(());
    }

    let current = current_version()?;
    let release = fetch_release(action.version.as_ref())?;
    let executable = std::env::current_exe()
        .map_err(|error| format!("cannot find the running rb binary: {error}"))?;
    let outcome = apply_release(&action, current, &release, &executable, download)?;

    match outcome {
        UpdateOutcome::Installed { current, target } => {
            let cache = UpdateCache {
                latest: Some(target),
                checked_at: unix_now(),
                notified: Some(target),
            };
            if let Some(path) = cache_path() {
                let _ = write_cache(&path, &cache);
            }
            println!("Updated rb from v{current} to v{target}");
        }
        UpdateOutcome::UpToDate { current } => {
            println!("rb is up to date (v{current})");
        }
        UpdateOutcome::Available { current, target } => {
            println!("Release v{target} is available (current v{current})");
        }
    }
    Ok(())
}

/// Writes `bytes` beside `executable`, then swaps it in.
///
/// On Unix a rename over the running binary is atomic and allowed. Windows
/// locks the image but permits renaming it, so the running file is moved to
/// [`backup_path`] first and the staged file takes its place.
pub fn install_binary(executable: &Path, bytes: &[u8]) -> Result<(), String> {
    let staged = staging_path(executable);
    if let Some(parent) = staged.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot prepare the update directory: {error}"))?;
    }
    write_staged_binary(&staged, executable, bytes)?;

    #[cfg(windows)]
    {
        let backup = backup_path(executable);
        let _ = fs::remove_file(&backup);
        if let Err(error) = fs::rename(executable, &backup) {
            let _ = fs::remove_file(&staged);
            return Err(format!("cannot move the running binary aside: {error}"));
        }
        if let Err(error) = fs::rename(&staged, executable) {
            let _ = fs::remove_file(&staged);
            let _ = fs::rename(&backup, executable);
            return Err(format!("cannot move the new binary into place: {error}"));
        }
        let _ = fs::remove_file(&backup);
        sync_parent_dir(executable);
        return Ok(());
    }

    #[cfg(not(windows))]
    {
        if let Err(error) = fs::rename(&staged, executable) {
            let _ = fs::remove_file(&staged);
            return Err(format!("cannot move the new binary into place: {error}"));
        }
        sync_parent_dir(executable);
        Ok(())
    }
}

/// Writes the replacement binary and flushes it to disk before it can be
/// renamed over the running one. Without the `sync_all`, a crash or power loss
/// between the write and the rename can leave the destination naming a
/// truncated but executable file.
fn write_staged_binary(staged: &Path, executable: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;

    let mut file = fs::File::create(staged)
        .map_err(|error| format!("cannot write the new binary: {error}"))?;
    file.write_all(bytes)
        .map_err(|error| format!("cannot write the new binary: {error}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Keep the running binary's mode (a restrictive 0o700, a setgid bit,
        // and so on) instead of forcing every replacement to 0o755.
        let mode = fs::metadata(executable)
            .map(|metadata| metadata.permissions().mode() & 0o7777)
            .unwrap_or(0o755);
        file.set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|error| format!("cannot make the new binary executable: {error}"))?;
    }
    #[cfg(not(unix))]
    let _ = executable;

    file.sync_all()
        .map_err(|error| format!("cannot flush the new binary: {error}"))
}

/// Flushes the directory entry created by the rename so the swap survives a
/// crash immediately after it returns. Best effort: the binary is already in
/// place, and a directory fsync is not available on every platform.
#[cfg(unix)]
fn sync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent() {
        if let Ok(directory) = fs::File::open(parent) {
            let _ = directory.sync_all();
        }
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_path: &Path) {}

#[cfg(not(target_arch = "wasm32"))]
fn github_client(total_secs: u64) -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(total_secs))
        .connect_timeout(std::time::Duration::from_secs(total_secs.min(5)))
        .user_agent(format!("rb/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| format!("cannot create the GitHub client: {error}"))
}

/// How long a release-asset transfer may take in total. The metadata request
/// is a few kilobytes and deserves a short budget, but the binary is several
/// megabytes and must survive a throttled, mobile, or congested CI link. The
/// client keeps the 5-second connect timeout, so an unreachable host still
/// fails fast while a reachable one gets time to finish the body.
#[cfg(not(target_arch = "wasm32"))]
const DOWNLOAD_TIMEOUT_SECS: u64 = 15 * 60;

#[cfg(not(target_arch = "wasm32"))]
fn download_client() -> Result<reqwest::blocking::Client, String> {
    github_client(DOWNLOAD_TIMEOUT_SECS)
}

/// Fetches one release: the latest when `tag` is `None`, otherwise that tag.
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_release(tag: Option<&Version>) -> Result<Release, String> {
    fetch_release_timed(tag, 10)
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_release_timed(tag: Option<&Version>, total_secs: u64) -> Result<Release, String> {
    let url = match tag {
        Some(version) => format!("{RELEASES_API}/tags/v{version}"),
        None => LATEST_RELEASE_API.to_string(),
    };
    let response = github_client(total_secs)?
        .get(&url)
        .send()
        .map_err(|error| format!("cannot reach GitHub Releases: {error}"))?
        .error_for_status()
        .map_err(|error| format!("GitHub Releases returned an error: {error}"))?;
    let body = read_release_body(response)?;
    Release::parse(&body)
}

/// The largest GitHub Releases metadata response the updater will buffer.
/// A real release JSON is a few kilobytes; this leaves generous headroom for
/// release notes while refusing a hostile or broken endpoint that streams an
/// unbounded body.
#[cfg(not(target_arch = "wasm32"))]
const MAX_RELEASE_BODY_BYTES: usize = 1024 * 1024;

/// Reads a GitHub Releases response body, refusing one past the metadata cap.
#[cfg(not(target_arch = "wasm32"))]
fn read_release_body<R: std::io::Read>(reader: R) -> Result<String, String> {
    let body = crate::runtime::read_body_bounded(reader, MAX_RELEASE_BODY_BYTES)
        .map_err(|error| format!("cannot read the release response: {error}"))?;
    if body.len() > MAX_RELEASE_BODY_BYTES {
        return Err(format!(
            "the release response exceeds the {MAX_RELEASE_BODY_BYTES}-byte limit"
        ));
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// A notice check is allowed to be best-effort: it must not hold an
/// interactive command for the download-sized timeout.
#[cfg(not(target_arch = "wasm32"))]
fn fetch_latest_quickly() -> Result<Release, String> {
    fetch_release_timed(None, 2)
}

#[cfg(target_arch = "wasm32")]
pub fn fetch_release(_tag: Option<&Version>) -> Result<Release, String> {
    Err("rb upgrade is not available in the WebAssembly playground".to_string())
}

/// The largest release asset the updater will buffer. A real `rb` binary is a
/// few megabytes; this leaves generous headroom while refusing a release that
/// would otherwise be able to exhaust memory.
#[cfg(not(target_arch = "wasm32"))]
const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;

/// Reads a body, refusing one whose declared or actual size exceeds `limit`.
///
/// The declared length is checked first so an oversized `Content-Length` is
/// refused before any body is buffered. The actual length is checked as well
/// because a response can omit or lie about its length, and reading with a
/// `limit + 1` cap means an unbounded stream still stops at a known size.
#[cfg(not(target_arch = "wasm32"))]
fn read_capped<R: std::io::Read>(
    reader: R,
    declared: Option<u64>,
    limit: u64,
) -> Result<Vec<u8>, String> {
    use std::io::Read;

    if let Some(length) = declared {
        if length > limit {
            return Err(format!(
                "the release asset is {length} bytes, larger than the {limit}-byte limit"
            ));
        }
    }
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read the release asset: {error}"))?;
    if bytes.len() as u64 > limit {
        return Err(format!("the release asset exceeds the {limit}-byte limit"));
    }
    Ok(bytes)
}

/// Downloads an asset body, refusing one larger than the size limit.
#[cfg(not(target_arch = "wasm32"))]
pub fn download(url: &str) -> Result<Vec<u8>, String> {
    let response = download_client()?
        .get(url)
        .send()
        .map_err(|error| format!("cannot download the release asset: {error}"))?
        .error_for_status()
        .map_err(|error| format!("the release asset returned an error: {error}"))?;
    let declared = response.content_length();
    read_capped(response, declared, MAX_DOWNLOAD_BYTES)
}

#[cfg(target_arch = "wasm32")]
pub fn download(_url: &str) -> Result<Vec<u8>, String> {
    Err("rb upgrade is not available in the WebAssembly playground".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

    fn version(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
        }
    }

    fn unique_temp_dir(name: &str) -> PathBuf {
        let unique = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("upgrade-{name}-{}-{unique}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("fixture directory");
        root
    }

    fn host_executable(root: &Path) -> PathBuf {
        root.join(if cfg!(windows) { "rb.exe" } else { "rb" })
    }

    fn release_with_assets(
        target: Version,
        asset_name: &str,
        payload: &[u8],
    ) -> (Release, String, String) {
        let checksum_name = checksum_asset_name(asset_name);
        let digest = hex::encode(Sha256::digest(payload));
        let release = Release {
            tag: target,
            assets: vec![
                Asset {
                    name: asset_name.to_string(),
                    url: "https://example.invalid/rb".to_string(),
                    digest: None,
                },
                Asset {
                    name: checksum_name.clone(),
                    url: "https://example.invalid/rb.sha256".to_string(),
                    digest: None,
                },
            ],
        };
        (release, checksum_name, digest)
    }

    fn serve(
        checksum_name: &str,
        asset_name: &str,
        digest: &str,
        payload: &[u8],
    ) -> impl Fn(&str) -> Result<Vec<u8>, String> {
        let checksum_name = checksum_name.to_string();
        let asset_name = asset_name.to_string();
        let digest = digest.to_string();
        let payload = payload.to_vec();
        move |url: &str| {
            if url.ends_with(&checksum_name) {
                Ok(format!("{digest}  {asset_name}\n").into_bytes())
            } else {
                Ok(payload.clone())
            }
        }
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn edge_failed_update_check_is_negatively_cached() {
        let root = unique_temp_dir("negative-cache");
        let path = root.join("update-check");
        let now = 1_700_000_000;

        let failed = cache_for_notice(&path, now, || Err("offline".to_string()));
        assert_eq!(failed.latest, None);
        assert_eq!(failed.checked_at, now);
        assert_eq!(read_cache(&path), Some(failed));

        let fetched = std::cell::Cell::new(false);
        let again = cache_for_notice(&path, now + 5, || {
            fetched.set(true);
            Ok(Release {
                tag: version(9, 9, 9),
                assets: Vec::new(),
            })
        });
        assert!(
            !fetched.get(),
            "a fresh negative cache must suppress the next network check"
        );
        assert_eq!(again.latest, None);
        assert!(again.fresh(now + 5, CACHE_TTL_SECS));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn edge_successful_update_check_records_latest() {
        let root = unique_temp_dir("positive-cache");
        let path = root.join("update-check");
        let now = 42;
        let release = Release {
            tag: version(1, 2, 3),
            assets: Vec::new(),
        };

        let cache = cache_for_notice(&path, now, || Ok(release.clone()));
        assert_eq!(cache.latest, Some(version(1, 2, 3)));
        assert_eq!(cache.checked_at, now);
        assert_eq!(read_cache(&path), Some(cache));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn edge_read_capped_rejects_declared_and_actual_oversize() {
        let limit = 8;
        let body = b"0123456789";

        let declared = read_capped(std::io::Cursor::new(body), Some(9), limit);
        let declared = declared.expect_err("an oversized declared length must be refused");
        assert!(
            declared.contains("larger than"),
            "the declared-length refusal must name the limit, got: {declared}"
        );

        let actual = read_capped(std::io::Cursor::new(body), None, limit);
        let actual = actual.expect_err("an oversized body must be refused");
        assert!(
            actual.contains("exceeds"),
            "the actual-length refusal must name the limit, got: {actual}"
        );

        let at_limit = read_capped(std::io::Cursor::new(&body[..8]), Some(8), limit)
            .expect("a body exactly at the limit is allowed");
        assert_eq!(at_limit, b"01234567".to_vec());
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn edge_release_metadata_body_past_the_cap_is_refused() {
        let oversized = vec![b' '; MAX_RELEASE_BODY_BYTES + 1];
        let error = read_release_body(std::io::Cursor::new(oversized))
            .expect_err("a release response past the cap must be refused");
        assert!(
            error.contains("limit"),
            "the refusal must name the cap, got: {error}"
        );

        let at_limit = vec![b' '; MAX_RELEASE_BODY_BYTES];
        let body = read_release_body(std::io::Cursor::new(at_limit))
            .expect("a release response exactly at the cap is accepted");
        assert_eq!(body.len(), MAX_RELEASE_BODY_BYTES);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn edge_cache_refresh_preserves_the_notice_throttle() {
        let root = unique_temp_dir("refresh-notified");
        let path = root.join("update-check");
        let now = 1_700_000_000;
        let latest = version(0, 16, 0);
        let seeded = UpdateCache {
            latest: Some(latest),
            checked_at: now - CACHE_TTL_SECS,
            notified: Some(latest),
        };
        write_cache(&path, &seeded).expect("seed cache");

        let refreshed = cache_for_notice(&path, now, || {
            Ok(Release {
                tag: latest,
                assets: Vec::new(),
            })
        });
        assert_eq!(
            refreshed.notified,
            Some(latest),
            "a TTL refresh of the same release must not forget it was announced"
        );
        assert!(
            !refreshed.should_notify(&version(0, 15, 1), &latest),
            "the same release must not be announced again after a TTL refresh"
        );

        let newer = version(0, 17, 0);
        let next = cache_for_notice(&path, now + CACHE_TTL_SECS, || {
            Ok(Release {
                tag: newer,
                assets: Vec::new(),
            })
        });
        assert_eq!(
            next.notified, None,
            "a different release must clear the throttle so it is announced"
        );
        assert!(next.should_notify(&version(0, 15, 1), &newer));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn edge_failed_check_does_not_rearm_the_notice_throttle() {
        let root = unique_temp_dir("failed-check-notified");
        let path = root.join("update-check");
        let now = 1_700_000_000;
        let latest = version(0, 16, 0);

        let seeded = UpdateCache {
            latest: Some(latest),
            checked_at: now - CACHE_TTL_SECS,
            notified: Some(latest),
        };
        write_cache(&path, &seeded).expect("seed cache");

        let failed = cache_for_notice(&path, now, || Err("offline".to_string()));
        assert_eq!(
            failed.latest, None,
            "a failed check clears the cached latest version"
        );
        assert_eq!(
            failed.notified,
            Some(latest),
            "a failed check must preserve the notice throttle"
        );

        let recovered = cache_for_notice(&path, now + CACHE_TTL_SECS, || {
            Ok(Release {
                tag: latest,
                assets: Vec::new(),
            })
        });
        assert_eq!(
            recovered.notified,
            Some(latest),
            "recovering after a failed check must not forget the release was announced"
        );
        assert!(
            !recovered.should_notify(&version(0, 15, 1), &latest),
            "a version the user already saw must not be announced again after an offline window"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_apply_release_refuses_a_release_without_the_host_asset() {
        let release = Release {
            tag: version(9, 0, 0),
            assets: vec![Asset {
                name: "rb-some-other-platform".to_string(),
                url: "https://example.invalid/other".to_string(),
                digest: None,
            }],
        };
        let action = UpgradeAction {
            check: false,
            version: None,
            help: false,
        };

        let result = apply_release_for_asset(
            &action,
            version(1, 0, 0),
            &release,
            Path::new("unused"),
            "rb",
            |_| Err("no download expected for a release without the asset".to_string()),
        );

        let error = result.expect_err("a release without the host asset must be refused");
        assert!(
            error.contains("does not publish"),
            "the refusal must name the missing asset, got: {error}"
        );
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn edge_download_budget_is_not_the_metadata_budget() {
        let budget = std::hint::black_box(DOWNLOAD_TIMEOUT_SECS);
        assert!(
            budget > 10,
            "a multi-megabyte body must not share the 10-second metadata budget"
        );
    }

    #[test]
    fn edge_apply_release_installs_a_local_release() {
        let root = unique_temp_dir("apply-release");
        let executable = host_executable(&root);
        fs::write(&executable, b"old binary").expect("fixture binary");

        let payload = b"new binary from the mocked release";
        let asset_name = "rb";
        let (release, checksum_name, digest) =
            release_with_assets(version(99, 0, 0), asset_name, payload);
        let action = UpgradeAction {
            check: false,
            version: None,
            help: false,
        };

        let outcome = apply_release_for_asset(
            &action,
            version(1, 0, 0),
            &release,
            &executable,
            asset_name,
            serve(&checksum_name, asset_name, &digest, payload),
        )
        .expect("a local release with a valid checksum must install");

        assert_eq!(
            outcome,
            UpdateOutcome::Installed {
                current: version(1, 0, 0),
                target: version(99, 0, 0)
            }
        );
        assert_eq!(fs::read(&executable).unwrap(), payload);
        assert!(!staging_path(&executable).exists());
        assert!(!backup_path(&executable).exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_apply_release_refuses_a_release_without_a_checksum() {
        let asset_name = "rb";
        let release = Release {
            tag: version(9, 0, 0),
            assets: vec![Asset {
                name: asset_name.to_string(),
                url: "https://example.invalid/rb".to_string(),
                digest: None,
            }],
        };
        let action = UpgradeAction {
            check: false,
            version: None,
            help: false,
        };

        let result = apply_release_for_asset(
            &action,
            version(1, 0, 0),
            &release,
            Path::new("unused"),
            asset_name,
            |_| Ok(b"unverified binary".to_vec()),
        );

        let error = result.expect_err("a release without a checksum must be refused");
        assert!(
            error.contains("checksum"),
            "the refusal must name the missing checksum, got: {error}"
        );
    }

    #[test]
    fn edge_apply_release_installs_from_a_github_asset_digest() {
        let root = unique_temp_dir("apply-digest");
        let executable = host_executable(&root);
        fs::write(&executable, b"old binary").expect("fixture binary");

        let payload = b"new binary from the current release workflow";
        let asset_name = "rb";
        let digest = format!("sha256:{}", hex::encode(Sha256::digest(payload)));
        let release = Release {
            tag: version(99, 0, 0),
            assets: vec![Asset {
                name: asset_name.to_string(),
                url: "https://example.invalid/rb".to_string(),
                digest: Some(digest),
            }],
        };
        let action = UpgradeAction {
            check: false,
            version: None,
            help: false,
        };

        let outcome = apply_release_for_asset(
            &action,
            version(1, 0, 0),
            &release,
            &executable,
            asset_name,
            |_| Ok(payload.to_vec()),
        )
        .expect("the digest GitHub publishes must verify a release with no separate checksum");

        assert_eq!(
            outcome,
            UpdateOutcome::Installed {
                current: version(1, 0, 0),
                target: version(99, 0, 0)
            }
        );
        assert_eq!(fs::read(&executable).unwrap(), payload);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edge_explicit_version_installs_even_when_not_newer() {
        let root = unique_temp_dir("explicit-reinstall");
        let executable = host_executable(&root);
        fs::write(&executable, b"old binary").expect("fixture binary");

        let payload = b"pinned rebuild";
        let asset_name = "rb";
        let (release, checksum_name, digest) =
            release_with_assets(version(1, 0, 0), asset_name, payload);
        let action = UpgradeAction {
            check: false,
            version: Some(version(1, 0, 0)),
            help: false,
        };

        let outcome = apply_release_for_asset(
            &action,
            version(1, 0, 0),
            &release,
            &executable,
            asset_name,
            serve(&checksum_name, asset_name, &digest, payload),
        )
        .expect("an explicit --version must install even when it is not newer");

        assert_eq!(
            outcome,
            UpdateOutcome::Installed {
                current: version(1, 0, 0),
                target: version(1, 0, 0)
            }
        );
        assert_eq!(fs::read(&executable).unwrap(), payload);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn edge_check_with_explicit_version_reports_that_release() {
        let release = Release {
            tag: version(0, 9, 0),
            assets: Vec::new(),
        };
        let action = UpgradeAction {
            check: true,
            version: Some(version(0, 9, 0)),
            help: false,
        };

        let outcome = apply_release(
            &action,
            version(1, 0, 0),
            &release,
            Path::new("unused"),
            |_| Err("no download expected for --check".to_string()),
        )
        .expect("--check must not attempt a download");

        assert_eq!(
            outcome,
            UpdateOutcome::Available {
                current: version(1, 0, 0),
                target: version(0, 9, 0)
            }
        );
    }
}
