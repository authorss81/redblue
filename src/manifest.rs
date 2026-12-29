//! `redblue.manifest` — what a program depends on — and `redblue.lock` — what
//! it resolved to.
//!
//! `import Foo` looks for `modules/Foo.rb` and nothing else. That is one file
//! under one name: there is no version anywhere in it, nothing for a program
//! to pin, and no way for two programs to depend on two versions of one module.
//! This module is the smallest thing that does pin them.
//!
//! The manifest is line-oriented English, like the rest of the language, and
//! lives beside the program that owns it:
//!
//! ```text
//! name report
//! version 1.0.0
//! dependency MathUtils =1.0.0
//! dependency SuiteKit *
//! ```
//!
//! - `name` and `version` say what the program itself is. Both are optional in a
//!   program manifest and *required* in a module's own manifest, where they are
//!   checked against the directory the module was found in.
//! - `language <low> to <high>` says which Redblue language versions the package
//!   runs on, both ends inclusive. A package's own `version` and the language
//!   version that runs it are independent numbers: a bug-fix release of a
//!   package is not a language change, and a language release is not a package
//!   change.
//! - `dependency <name> <requirement>` is one pin. The requirement is `*` for
//!   the highest published version, or `=x.y.z` for exactly one.
//!
//! A module version lives at `modules/<name>/<version>/<name>.rb`, with its own
//! `redblue.manifest` beside it. The resolver reads those manifests too, so a
//! module's own dependencies are resolved with the program's, and a module
//! pulled in two ways cannot quietly bring two versions of the same thing.
//!
//! # The lockfile
//!
//! A resolution writes `redblue.lock` beside the manifest the first time it
//! succeeds, and writes the same bytes on every later run — the resolution is a
//! `BTreeMap` keyed by module name, so the bytes do not depend on the order the
//! filesystem listed anything in. That is the property worth having: a lockfile
//! that changed bytes on every resolve would be a file nobody could read a
//! diff of.
//!
//! It is also *read*. A lockfile that is only written records what the last
//! resolve found, and a program whose manifest pins `*` would be handed a new
//! version the moment one is published, in silence, with nothing to notice. So a
//! lockfile that disagrees with the resolution is refused, by
//! `check_lockfile`, naming the module that moved.
//!
//! # Failing
//!
//! A pin nothing publishes, and a module needed at two versions, are both
//! `Runtime` errors naming the conflict. They are errors rather than warnings
//! because the alternative is importing something the program did not ask for:
//! a lockfile that cannot be honoured means the program is not the program that
//! was written.
//!
//! Those errors carry their position — the file and the line — in the message
//! rather than in a [`Span`], because a span is rendered as a caret against the
//! program being run and a manifest is a second file. See [`Manifest::parse`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::{Error, Result, Span};

/// The manifest file a program and its modules publish.
pub const MANIFEST_FILE: &str = "redblue.manifest";

/// The file a resolution writes.
pub const LOCKFILE: &str = "redblue.lock";

/// The project file recording a non-default package cache directory selected
/// with `rb --cache`, so runtime imports can find hydrated cache entries later.
pub const CACHE_FILE: &str = "redblue.cache";

/// The content address of `bytes`: the lockfile's integrity pin.
///
/// SHA-256 in the `sha256:<lowercase-hex>` form the rest of the toolchain
/// already uses for downloaded artifacts. The digest is what makes a lock a
/// statement about *contents* rather than about a name and a version: the same
/// path re-read after its bytes changed no longer matches the address that was
/// locked, so a tampered module is refused instead of run.
pub fn content_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// The content address of a module: its code and, when it publishes one, the
/// manifest that chooses the dependencies it brings.
///
/// A module's `redblue.manifest` is not a comment on its code. It selects the
/// dependency graph the module pulls in, so a lock that pinned only the `.rb`
/// file could be made to run a different set of modules by editing that
/// manifest while the code digest still verified. With a manifest present the
/// digest covers both files, each length-prefixed below a domain tag so neither
/// can be shifted into the other. Without a manifest the digest is the plain
/// address of the code, so a module that publishes no manifest keeps the address
/// its `.rb` bytes already had.
pub(crate) fn module_digest(contents: &[u8], manifest: Option<&str>) -> String {
    let Some(manifest) = manifest else {
        return content_digest(contents);
    };
    let mut hasher = Sha256::new();
    hasher.update(b"redblue module\0");
    hasher.update((contents.len() as u64).to_le_bytes());
    hasher.update(contents);
    hasher.update(b"\0manifest\0");
    hasher.update((manifest.len() as u64).to_le_bytes());
    hasher.update(manifest.as_bytes());
    format!("sha256:{}", hex::encode(hasher.finalize()))
}

/// How many dependencies one resolution will look at, counting a dependency
/// that has already been resolved.
///
/// Two limits live in that sentence. A dependency that is already resolved is
/// *skipped*, which is what stops `A → B → A` from running forever; what it
/// does not stop is a registry that keeps offering fresh names. Both are a
/// package manager describing a graph no human would write, and the answer to
/// either is a clean error rather than the process disappearing.
///
/// Public so that a test can build the graph that trips it rather than a smaller
/// one that does not: the number is the contract, and a test that writes 4096
/// hard-coded next to a constant that says 4096 is a test that rots quietly when
/// the constant moves.
pub const MAX_RESOLUTION_STEPS: usize = 4096;

/// How deep one module's chain of dependencies may go before it is refused, as
/// distinct from how many entries there are in total.
///
/// Counted per *chain*, not per module: the program's own pins are one step
/// deep, a pin of a module one step from the program is two, and so on. A
/// hundred-long chain of one dependency each is a hundred steps — inside
/// [`MAX_RESOLUTION_STEPS`] — and is refused here. Width is the other question
/// and [`MAX_RESOLUTION_STEPS`] is what answers it: a manifest listing a
/// thousand pins is wide, not deep, and a thousand pins is a manifest somebody
/// wrote on purpose rather than a graph that ran away.
///
/// Public for the same reason as [`MAX_RESOLUTION_STEPS`]: the test builds a
/// chain of exactly this length and one of exactly one more.
pub const MAX_RESOLUTION_DEPTH: usize = 64;

/// A `major.minor.patch` version.
///
/// The three components are compared one at a time, so `1.10.0` is above
/// `1.9.0`. Comparing the text would say the opposite, and the `*` requirement
/// picks the highest version there is: a manifest asking for any version of a
/// module would get 1.9.0 forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
}

impl Version {
    /// The version `text` names, or a clean error naming what it is.
    ///
    /// Exactly three components, each of them at least one digit. `1.0` and
    /// `1.0.0-beta` are refused rather than read as `1.0.0`: a version nobody
    /// can round-trip through [`std::fmt::Display`] is a version two manifests will
    /// disagree about. A leading zero is refused for the same reason: `01.0.0`
    /// would be read and displayed as `1.0.0`.
    pub fn parse(text: &str) -> Result<Version> {
        let refused = || {
            Error::Runtime(
                format!("'{text}' is not a version: a version is three numbers, as in 1.0.0"),
                Span::unknown(),
            )
        };
        let parts: Vec<&str> = text.split('.').collect();
        if parts.len() != 3 {
            return Err(refused());
        }
        let mut numbers = Vec::new();
        for part in parts {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(refused());
            }
            if part.len() > 1 && part.starts_with('0') {
                return Err(Error::Runtime(
                    format!(
                        "'{text}' is not a version: a component may not have a leading zero, \
                         as in 1.0.0"
                    ),
                    Span::unknown(),
                ));
            }
            numbers.push(part.parse::<u64>().map_err(|_| refused())?);
        }
        Ok(Version {
            major: numbers[0],
            minor: numbers[1],
            patch: numbers[2],
        })
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The version of the Redblue *language* this compiler implements.
///
/// This is deliberately not a package's version. A package's `version` says
/// what release of *that package* this is; this says which release of the
/// *language* can run it. They move for different reasons — fixing a package
/// bug changes the package version and not the language, and adding syntax
/// changes the language version and not every package — so a package that
/// needs a particular language declares [`Manifest::language`] rather than
/// encoding the language in its own version number.
///
/// Bump this when the language's semantics change, not when the compiler's
/// implementation or its packaging changes.
pub const LANGUAGE_VERSION: Version = Version {
    major: 0,
    minor: 2,
    patch: 0,
};

/// The range of Redblue language versions a package runs on, both ends
/// inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageRange {
    /// The oldest language version the package supports.
    pub low: Version,
    /// The newest language version the package supports.
    pub high: Version,
}

impl LanguageRange {
    /// Whether `version` is inside this range, counting both ends.
    pub fn supports(&self, version: &Version) -> bool {
        self.low <= *version && *version <= self.high
    }
}

impl std::fmt::Display for LanguageRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} to {}", self.low, self.high)
    }
}

/// A comparison operator in a range requirement such as `>=1.2.0 <2.0.0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComparatorOp {
    /// `<`
    Less,
    /// `<=`
    LessOrEqual,
    /// `>`
    Greater,
    /// `>=`
    GreaterOrEqual,
    /// `=`
    Equal,
}

impl std::fmt::Display for ComparatorOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ComparatorOp::Less => "<",
            ComparatorOp::LessOrEqual => "<=",
            ComparatorOp::Greater => ">",
            ComparatorOp::GreaterOrEqual => ">=",
            ComparatorOp::Equal => "=",
        })
    }
}

/// One `operator version` term in a comparator range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comparator {
    /// The comparison to perform.
    pub op: ComparatorOp,
    /// The version compared against.
    pub version: Version,
}

impl std::fmt::Display for Comparator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", self.op, self.version)
    }
}

/// What a manifest asks for of one module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requirement {
    /// `*` — the highest version that is published.
    Any,
    /// `=1.2.3` — exactly this version, or nothing.
    Exact(Version),
    /// `^1.2.3` — compatible with `1.2.3` without changing its leftmost
    /// non-zero component.
    Caret(Version),
    /// `~1.2.3` — at least `1.2.3` and below the next minor version.
    Tilde(Version),
    /// `>=1.2.0 <2.0.0` — every comparator must hold.
    Comparators(Vec<Comparator>),
}

impl Requirement {
    /// The requirement `text` names.
    pub fn parse(text: &str) -> Result<Requirement> {
        let trimmed = text.trim();
        if trimmed == "*" {
            return Ok(Requirement::Any);
        }
        if let Some(rest) = trimmed.strip_prefix('^') {
            if rest.is_empty() || rest.contains(char::is_whitespace) {
                return Err(not_a_requirement(text));
            }
            return Ok(Requirement::Caret(Version::parse(rest)?));
        }
        if let Some(rest) = trimmed.strip_prefix('~') {
            if rest.is_empty() || rest.contains(char::is_whitespace) {
                return Err(not_a_requirement(text));
            }
            return Ok(Requirement::Tilde(Version::parse(rest)?));
        }
        let tokens: Vec<&str> = trimmed
            .split(|character: char| character.is_whitespace() || character == ',')
            .filter(|part| !part.is_empty())
            .collect();
        if tokens.is_empty() {
            return Err(not_a_requirement(text));
        }
        if tokens.len() == 1 && tokens[0].starts_with('=') && !tokens[0].starts_with("==") {
            return Ok(Requirement::Exact(Version::parse(&tokens[0][1..])?));
        }
        let mut comparators = Vec::with_capacity(tokens.len());
        for token in tokens {
            let (op, version_text) = if let Some(rest) = token.strip_prefix(">=") {
                (ComparatorOp::GreaterOrEqual, rest)
            } else if let Some(rest) = token.strip_prefix("<=") {
                (ComparatorOp::LessOrEqual, rest)
            } else if let Some(rest) = token.strip_prefix('>') {
                (ComparatorOp::Greater, rest)
            } else if let Some(rest) = token.strip_prefix('<') {
                (ComparatorOp::Less, rest)
            } else if let Some(rest) = token.strip_prefix('=') {
                (ComparatorOp::Equal, rest)
            } else {
                return Err(not_a_requirement(text));
            };
            if version_text.is_empty()
                || version_text.starts_with('=')
                || version_text.starts_with('<')
                || version_text.starts_with('>')
                || version_text.starts_with('^')
                || version_text.starts_with('~')
            {
                return Err(not_a_requirement(text));
            }
            comparators.push(Comparator {
                op,
                version: Version::parse(version_text)?,
            });
        }
        Ok(Requirement::Comparators(comparators))
    }

    /// Whether `version` satisfies this requirement.
    pub fn matches(&self, version: &Version) -> bool {
        match self {
            Requirement::Any => true,
            Requirement::Exact(exact) => version == exact,
            Requirement::Caret(base) => {
                *version >= *base && caret_upper_bound(base).is_none_or(|upper| *version < upper)
            }
            Requirement::Tilde(base) => {
                *version >= *base && tilde_upper_bound(base).is_none_or(|upper| *version < upper)
            }
            Requirement::Comparators(comparators) => {
                comparators.iter().all(|comparator| match comparator.op {
                    ComparatorOp::Less => *version < comparator.version,
                    ComparatorOp::LessOrEqual => *version <= comparator.version,
                    ComparatorOp::Greater => *version > comparator.version,
                    ComparatorOp::GreaterOrEqual => *version >= comparator.version,
                    ComparatorOp::Equal => *version == comparator.version,
                })
            }
        }
    }

    /// How this requirement reads in an error message.
    pub fn describe(&self) -> String {
        self.to_string()
    }
}

impl std::fmt::Display for Requirement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Requirement::Any => f.write_str("*"),
            Requirement::Exact(version) => write!(f, "={version}"),
            Requirement::Caret(version) => write!(f, "^{version}"),
            Requirement::Tilde(version) => write!(f, "~{version}"),
            Requirement::Comparators(comparators) => {
                for (index, comparator) in comparators.iter().enumerate() {
                    if index > 0 {
                        f.write_str(" ")?;
                    }
                    write!(f, "{comparator}")?;
                }
                Ok(())
            }
        }
    }
}

fn not_a_requirement(text: &str) -> Error {
    Error::Runtime(
        format!(
            "'{text}' is not a requirement: write * for the newest version, =1.2.3 for \
             exactly one, or a range such as ^1.2.3, ~1.2.3 or >=1.2.0 <2.0.0"
        ),
        Span::unknown(),
    )
}

fn caret_upper_bound(base: &Version) -> Option<Version> {
    if base.major > 0 {
        base.major.checked_add(1).map(|major| Version {
            major,
            minor: 0,
            patch: 0,
        })
    } else if base.minor > 0 {
        Some(match base.minor.checked_add(1) {
            Some(minor) => Version {
                major: 0,
                minor,
                patch: 0,
            },
            None => Version {
                major: 1,
                minor: 0,
                patch: 0,
            },
        })
    } else {
        Some(match base.patch.checked_add(1) {
            Some(patch) => Version {
                major: 0,
                minor: 0,
                patch,
            },
            None => Version {
                major: 0,
                minor: 1,
                patch: 0,
            },
        })
    }
}

fn tilde_upper_bound(base: &Version) -> Option<Version> {
    if let Some(minor) = base.minor.checked_add(1) {
        Some(Version {
            major: base.major,
            minor,
            patch: 0,
        })
    } else {
        base.major.checked_add(1).map(|major| Version {
            major,
            minor: 0,
            patch: 0,
        })
    }
}

/// One `dependency` or `dev-dependency` line.
#[derive(Debug, Clone)]
pub struct Dependency {
    /// The module named.
    pub name: String,
    /// What it is asked for.
    pub requirement: Requirement,
    /// The 1-based line it was written on, for the message when it conflicts.
    pub line: usize,
    /// Whether this dependency is enabled only by a selected feature.
    pub optional: bool,
}

/// The `[workspace]` section of a root manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Workspace {
    /// Member directories, relative to the workspace root.
    pub members: Vec<String>,
}

/// A parsed `redblue.manifest`.
///
/// `name` and `version` are `None` when the manifest does not state them: a
/// program manifest need not describe itself, and a manifest that names itself
/// twice is refused rather than taking the second.
#[derive(Debug, Clone, Default)]
pub struct Manifest {
    /// What the program calls itself.
    pub name: Option<String>,
    /// What version of itself it is.
    pub version: Option<Version>,
    /// The Redblue language versions it runs on, when it states them.
    ///
    /// Optional like `name` and `version`: a manifest written before the field
    /// existed keeps resolving, and the resolver only refuses a package that
    /// declared a range and is outside it.
    pub language: Option<LanguageRange>,
    /// What it depends on, in the order the manifest wrote it.
    pub dependencies: Vec<Dependency>,
    /// Dependencies used only while running `rb test`, never by `rb run`/`rb vm`.
    pub dev_dependencies: Vec<Dependency>,
    /// Feature name to the dependency names it enables.
    pub features: BTreeMap<String, Vec<String>>,
    /// The capabilities this package's code may exercise, when it declares
    /// them. `None` keeps the historical ambient-authority behaviour for
    /// packages written before capability declarations existed; `Some(names)`
    /// restricts every effectful operation the package performs to `names`.
    pub capabilities: Option<Vec<crate::capability::Capability>>,
    /// The workspace members when this manifest is a workspace root.
    pub workspace: Option<Workspace>,
}

impl Manifest {
    /// The manifest `text` holds.
    ///
    /// `label` names the file in every error, because a module's manifest is
    /// read by the resolver rather than by the user who wrote it, and "line 3
    /// is not a field" without saying which file line 3 is in names nothing.
    ///
    /// The label and the line are in the *message*, and every failure here is
    /// [`Span::unknown`]. That is not a gap in the reporting: a `Span` is a
    /// position in a source text, and it is rendered by drawing a caret against
    /// one — the program that was being analyzed or run. A manifest is a second
    /// file, so a manifest line carried as a span would render as
    /// `--> report.rb:3:1` over a line of `report.rb` that has nothing to do
    /// with it. The position the reader needs travels with the words instead.
    /// A caller that surfaces the failure against the *program* — the analyzer,
    /// which reports a conflict at the `import` that found it — therefore passes
    /// this message on as it is, label and line intact and no `RuntimeError:`
    /// prefix, so that one failure is reported once.
    ///
    /// A manifest is ordered: every top-level field (`name`, `version`,
    /// `language`, `dependency`, `dev-dependency`, `capabilities`, and a
    /// top-level `feature` line) must appear before the first `[workspace]`
    /// or `[features]` section.
    /// Section headers stay in effect to the end of the file, so a top-level
    /// field written after a section is refused rather than guessed at.
    pub fn parse(text: &str, label: &str) -> Result<Manifest> {
        // A byte-order mark is what a file saved by a Windows editor starts
        // with, and CRLF is how that same editor ends every line. Neither is
        // refused: both are a file that has been through a text editor, and a
        // manifest is a text file.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut manifest = Manifest::default();
        let mut section = Section::Top;
        let mut feature_lines: BTreeMap<String, usize> = BTreeMap::new();
        let mut features_section_seen = false;
        for (index, line) in text.lines().enumerate() {
            let number = index + 1;
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') {
                if line == "[workspace]" {
                    if manifest.workspace.is_some() {
                        return Err(Error::Runtime(
                            format!("{label} line {number}: '[workspace]' is declared twice"),
                            Span::unknown(),
                        ));
                    }
                    manifest.workspace = Some(Workspace::default());
                    section = Section::Workspace;
                    continue;
                }
                if line == "[features]" {
                    if features_section_seen {
                        return Err(Error::Runtime(
                            format!("{label} line {number}: '[features]' is declared twice"),
                            Span::unknown(),
                        ));
                    }
                    features_section_seen = true;
                    section = Section::Features;
                    continue;
                }
                return Err(Error::Runtime(
                    format!(
                        "{label} line {number}: '{line}' is not a section a manifest has; it \
                         holds '[workspace]' and '[features]' sections"
                    ),
                    Span::unknown(),
                ));
            }
            let fields: Vec<&str> = line.split_whitespace().collect();
            match section {
                Section::Workspace => {
                    if fields[0] == "members" || fields[0] == "member" {
                        let rest = line[fields[0].len()..].trim();
                        let members = parse_string_list(rest, label, number)?;
                        if members.is_empty() {
                            return Err(Error::Runtime(
                                format!(
                                    "{label} line {number}: '{line}' names no workspace member"
                                ),
                                Span::unknown(),
                            ));
                        }
                        if let Some(workspace) = &mut manifest.workspace {
                            workspace.members.extend(members);
                        }
                        continue;
                    }
                    return Err(Error::Runtime(
                        format!(
                            "{label} line {number}: '{}' is not a field a workspace section has; \
                             it holds 'members' and 'member' lines, and top-level fields must \
                             appear before any section",
                            fields[0]
                        ),
                        Span::unknown(),
                    ));
                }
                Section::Features => {
                    if fields[0] == "feature" {
                        let rest = line["feature".len()..].trim_start();
                        if rest.is_empty() {
                            return Err(Error::Runtime(
                                format!(
                                    "{label} line {number}: '{line}' is not a complete feature \
                                     line: it carries no feature name"
                                ),
                                Span::unknown(),
                            ));
                        }
                        if rest.starts_with('=') {
                            // `feature = ["dep"]` declares a feature literally
                            // named `feature`; only a non-`=` token after the
                            // keyword makes it a `feature name deps` line.
                            parse_feature_declaration(
                                line,
                                &mut manifest,
                                &mut feature_lines,
                                label,
                                number,
                            )?;
                        } else {
                            parse_feature_declaration(
                                rest,
                                &mut manifest,
                                &mut feature_lines,
                                label,
                                number,
                            )?;
                        }
                    } else if matches!(
                        fields[0],
                        "name" | "version" | "language" | "dependency" | "dev-dependency"
                    ) && {
                        let remainder = line[fields[0].len()..].trim_start();
                        let structured = remainder.starts_with('=') || remainder.starts_with('[');
                        let field_present = match fields[0] {
                            "name" => manifest.name.is_some(),
                            "version" => manifest.version.is_some(),
                            "language" => manifest.language.is_some(),
                            "dependency" => !manifest.dependencies.is_empty(),
                            "dev-dependency" => !manifest.dev_dependencies.is_empty(),
                            _ => false,
                        };
                        !structured
                            && (!field_present
                                || !parse_string_list(remainder, label, number).is_ok_and(
                                    |names| {
                                        !names.is_empty()
                                            && names.iter().all(|name| {
                                                check_module_name(name, label, number).is_ok()
                                            })
                                    },
                                ))
                    } {
                        return Err(Error::Runtime(
                            format!(
                                "{label} line {number}: '{}' is not a field a features section \
                                 has; inside [features] declare features as 'name = [\"dep\"]' \
                                 lines, and top-level fields must appear before any section",
                                fields[0]
                            ),
                            Span::unknown(),
                        ));
                    } else {
                        parse_feature_declaration(
                            line,
                            &mut manifest,
                            &mut feature_lines,
                            label,
                            number,
                        )?;
                    }
                    continue;
                }
                Section::Top => {}
            }
            if !matches!(
                fields[0],
                "name"
                    | "version"
                    | "language"
                    | "dependency"
                    | "dev-dependency"
                    | "capabilities"
                    | "capability"
                    | "feature"
            ) {
                return Err(Error::Runtime(
                    format!(
                        "{label} line {number}: '{}' is not a field a manifest has; it holds \
                         'name', 'version', 'language', 'dependency', 'dev-dependency', \
                         'capabilities' and 'feature' lines",
                        fields[0]
                    ),
                    Span::unknown(),
                ));
            }
            match fields[0] {
                "name" if fields.len() == 2 => {
                    if manifest.name.is_some() {
                        return Err(Error::Runtime(
                            format!("{label} line {number}: 'name' is declared twice"),
                            Span::unknown(),
                        ));
                    }
                    check_module_name(fields[1], label, number)?;
                    manifest.name = Some(fields[1].to_string());
                }
                "version" if fields.len() == 2 => {
                    if manifest.version.is_some() {
                        return Err(Error::Runtime(
                            format!("{label} line {number}: 'version' is declared twice"),
                            Span::unknown(),
                        ));
                    }
                    manifest.version = Some(Version::parse(fields[1]).map_err(|error| {
                        Error::Runtime(
                            format!("{label} line {number}: {}", error.message()),
                            Span::unknown(),
                        )
                    })?);
                }
                "language" => {
                    if manifest.language.is_some() {
                        return Err(Error::Runtime(
                            format!("{label} line {number}: 'language' is declared twice"),
                            Span::unknown(),
                        ));
                    }
                    manifest.language = Some(language_range_in(&fields, line, label, number)?);
                }
                "dependency" | "dev-dependency" => {
                    let dependency =
                        parse_dependency_line(fields[0], &fields, line, label, number)?;
                    if fields[0] == "dev-dependency" {
                        manifest.dev_dependencies.push(dependency);
                    } else {
                        manifest.dependencies.push(dependency);
                    }
                }
                "capabilities" | "capability" => {
                    let rest = line[fields[0].len()..]
                        .trim()
                        .strip_prefix(':')
                        .unwrap_or_else(|| line[fields[0].len()..].trim())
                        .trim();
                    let names = parse_string_list(rest, label, number)?;
                    if names.is_empty() {
                        return Err(Error::Runtime(
                            format!(
                                "{label} line {number}: '{line}' is not a complete \
                                 capabilities line: it carries no capability names"
                            ),
                            Span::unknown(),
                        ));
                    }
                    if manifest.capabilities.is_some() {
                        return Err(Error::Runtime(
                            format!(
                                "{label} line {number}: 'capabilities' is declared twice; \
                                 declare the package's capabilities once on a single line"
                            ),
                            Span::unknown(),
                        ));
                    }
                    if names.iter().any(|name| name == "none") {
                        if names.len() != 1 {
                            return Err(Error::Runtime(
                                format!(
                                    "{label} line {number}: capabilities 'none' is exclusive \
                                     and cannot be combined with other capability names"
                                ),
                                Span::unknown(),
                            ));
                        }
                        // `none` is the explicit zero-authority declaration.
                        manifest.capabilities = Some(Vec::new());
                        continue;
                    }
                    let mut declared = Vec::new();
                    for name in names {
                        let Some(capability) = crate::capability::Capability::from_name(&name)
                        else {
                            return Err(Error::Runtime(
                                format!(
                                    "{label} line {number}: unknown capability '{name}'; a \
                                     capability is one of {}",
                                    crate::capability::Capability::accepted_names()
                                ),
                                Span::unknown(),
                            ));
                        };
                        if !declared.contains(&capability) {
                            declared.push(capability);
                        }
                    }
                    manifest.capabilities = Some(declared);
                }
                "feature" => {
                    if fields.len() < 2 {
                        return Err(Error::Runtime(
                            format!(
                                "{label} line {number}: '{line}' is not a complete feature line: \
                                 it carries no feature name"
                            ),
                            Span::unknown(),
                        ));
                    }
                    let rest = line["feature".len()..].trim();
                    parse_feature_declaration(
                        rest,
                        &mut manifest,
                        &mut feature_lines,
                        label,
                        number,
                    )?;
                }
                _ if fields.len() < words_in_a_line(fields[0]) => {
                    // One of the fields above, reached with too few words: the
                    // guard arms did not claim it because the value it wants is
                    // the one that is not there.
                    return Err(Error::Runtime(
                        format!(
                            "{label} line {number}: '{line}' is not a complete {} line: it \
                             carries no value, where one is required",
                            fields[0]
                        ),
                        Span::unknown(),
                    ));
                }
                _ => {
                    // Too *many* words this time, which is a different mistake:
                    // everything the line needs is written and something else is
                    // written beside it. Saying it "carries no value" would be
                    // backwards — `name report notes` is missing nothing.
                    let wanted = words_in_a_line(fields[0]) - 1;
                    return Err(Error::Runtime(
                        format!(
                            "{label} line {number}: '{line}' carries {} values, where a {} line \
                             takes {wanted}",
                            fields.len() - 1,
                            fields[0]
                        ),
                        Span::unknown(),
                    ));
                }
            }
        }
        for (feature, dependencies) in &manifest.features {
            let line = feature_lines.get(feature).copied().unwrap_or(1);
            for dependency in dependencies {
                if !manifest
                    .dependencies
                    .iter()
                    .chain(manifest.dev_dependencies.iter())
                    .any(|candidate| candidate.name == *dependency)
                {
                    return Err(Error::Runtime(
                        format!(
                            "{label} line {line}: feature '{feature}' enables dependency \
                             '{dependency}', which the manifest does not declare"
                        ),
                        Span::unknown(),
                    ));
                }
            }
        }
        Ok(manifest)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Top,
    Workspace,
    Features,
}

/// Parses one `dependency` or `dev-dependency` line into its fields.
fn parse_dependency_line(
    keyword: &str,
    fields: &[&str],
    line: &str,
    label: &str,
    number: usize,
) -> Result<Dependency> {
    if fields.len() < 3 {
        return Err(Error::Runtime(
            format!(
                "{label} line {number}: '{line}' is not a complete {keyword} line: it carries \
                 no value, where one is required"
            ),
            Span::unknown(),
        ));
    }
    check_module_name(fields[1], label, number)?;
    let mut requirement_fields = &fields[2..];
    let mut optional = false;
    if requirement_fields.last() == Some(&"optional") {
        optional = true;
        requirement_fields = &requirement_fields[..requirement_fields.len() - 1];
    }
    if requirement_fields.is_empty() {
        return Err(Error::Runtime(
            format!(
                "{label} line {number}: '{line}' is not a complete {keyword} line: it carries \
                 no value, where one is required"
            ),
            Span::unknown(),
        ));
    }
    if requirement_fields.len() > 1 && !looks_like_requirement(requirement_fields[0]) {
        return Err(Error::Runtime(
            format!(
                "{label} line {number}: '{line}' carries {} values, where a {keyword} line \
                 takes 2",
                fields.len() - 1
            ),
            Span::unknown(),
        ));
    }
    let requirement_text = requirement_fields.join(" ");
    let requirement = Requirement::parse(&requirement_text).map_err(|error| {
        Error::Runtime(
            format!("{label} line {number}: {}", error.message()),
            Span::unknown(),
        )
    })?;
    Ok(Dependency {
        name: fields[1].to_string(),
        requirement,
        line: number,
        optional,
    })
}

fn looks_like_requirement(token: &str) -> bool {
    matches!(
        token.as_bytes().first(),
        Some(b'*' | b'^' | b'~' | b'<' | b'>' | b'=')
    )
}

/// Parses one feature declaration, either `feature name deps...` or, inside
/// `[features]`, `name = ["dep", ...]`.
fn parse_feature_declaration(
    text: &str,
    manifest: &mut Manifest,
    feature_lines: &mut BTreeMap<String, usize>,
    label: &str,
    number: usize,
) -> Result<()> {
    let text = text.trim();
    let split = text
        .find(|character: char| character.is_whitespace() || character == '=')
        .unwrap_or(text.len());
    let name = text[..split].trim();
    let rest = text[split..].trim();
    check_feature_name(name, label, number)?;
    let dependency_list = rest.strip_prefix('=').map(str::trim).unwrap_or(rest);
    if dependency_list.is_empty() {
        return Err(Error::Runtime(
            format!(
                "{label} line {number}: feature '{name}' is not a complete declaration: it \
                 carries no dependency list; write '{name} = [\"dep\"]' or '{name} = []' for \
                 no dependencies"
            ),
            Span::unknown(),
        ));
    }
    if manifest.features.contains_key(name) {
        return Err(Error::Runtime(
            format!("{label} line {number}: feature '{name}' is declared twice"),
            Span::unknown(),
        ));
    }
    let dependencies = parse_string_list(rest, label, number)?;
    for dependency in &dependencies {
        check_module_name(dependency, label, number)?;
    }
    manifest.features.insert(name.to_string(), dependencies);
    feature_lines.insert(name.to_string(), number);
    Ok(())
}

fn check_feature_name(name: &str, label: &str, line: usize) -> Result<()> {
    let mut characters = name.chars();
    let valid_start = characters
        .next()
        .is_some_and(|character| character.is_ascii_alphabetic() || character == '_');
    let valid_rest = characters
        .all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '-');
    if valid_start && valid_rest {
        return Ok(());
    }
    Err(Error::Runtime(
        format!(
            "{label} line {line}: '{name}' is not a feature name: a feature name starts with a \
             letter or an underscore and holds only letters, digits, underscores and hyphens"
        ),
        Span::unknown(),
    ))
}

/// Parses a whitespace- or comma-separated list, optionally written as a
/// bracketed list with quoted entries such as `["a", "b"]`.
fn parse_string_list(text: &str, label: &str, line: usize) -> Result<Vec<String>> {
    let mut text = text.trim();
    if let Some(rest) = text.strip_prefix('=') {
        text = rest.trim();
    }
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let inner = if let Some(rest) = text.strip_prefix('[') {
        let Some(inner) = rest.strip_suffix(']') else {
            return Err(Error::Runtime(
                format!("{label} line {line}: list '{text}' is missing its closing ']'"),
                Span::unknown(),
            ));
        };
        inner
    } else {
        text
    };
    let mut values = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for character in inner.chars() {
        match quote {
            Some(open) if character == open => quote = None,
            Some(_) => current.push(character),
            None if character == '"' || character == '\'' => quote = Some(character),
            None if character == ',' || character.is_whitespace() => {
                if !current.is_empty() {
                    values.push(std::mem::take(&mut current));
                }
            }
            None => current.push(character),
        }
    }
    if quote.is_some() {
        return Err(Error::Runtime(
            format!("{label} line {line}: list '{text}' has an unterminated quote"),
            Span::unknown(),
        ));
    }
    if !current.is_empty() {
        values.push(current);
    }
    Ok(values)
}

/// The range a `language` line declares.
///
/// Shared by [`Manifest::parse`] and the partial read that recovers a range
/// from a manifest another line makes unparseable, so both refuse the same
/// malformed lines with the same words.
fn language_range_in(
    fields: &[&str],
    line: &str,
    label: &str,
    number: usize,
) -> Result<LanguageRange> {
    if fields.len() != 4 || fields[2] != "to" {
        return Err(Error::Runtime(
            format!(
                "{label} line {number}: '{line}' is not a language line: it takes two versions \
                 separated by 'to', as in 'language 0.2.0 to 0.4.0'"
            ),
            Span::unknown(),
        ));
    }
    let low = Version::parse(fields[1]).map_err(|error| {
        Error::Runtime(
            format!("{label} line {number}: {}", error.message()),
            Span::unknown(),
        )
    })?;
    let high = Version::parse(fields[3]).map_err(|error| {
        Error::Runtime(
            format!("{label} line {number}: {}", error.message()),
            Span::unknown(),
        )
    })?;
    if low > high {
        return Err(Error::Runtime(
            format!(
                "{label} line {number}: the language range {low} to {high} is empty: {low} is \
                 above {high}"
            ),
            Span::unknown(),
        ));
    }
    Ok(LanguageRange { low, high })
}

/// What the partial read recovered: the range the refusal needs, the
/// self-description that names it, and the self-description exactly as written
/// when it was malformed.
///
/// A malformed `name` or `version` line is kept as its raw token rather than
/// dropped, so an out-of-range refusal says that the package declared a
/// malformed value instead of claiming it declared none.
struct RecoveredManifest {
    manifest: Manifest,
    /// A `name` line was present but could not name a module, as written.
    malformed_name: Option<String>,
    /// A `version` line was present but was not a version, as written.
    malformed_version: Option<String>,
}

/// The language range and self-description a manifest holds, read without
/// requiring every other line to parse.
///
/// [`Manifest::parse`] refuses the whole file at the first wrong line, which is
/// right for resolution but wrong for the pre-analysis language check: a valid
/// out-of-range `language` line beside a typo in some other line must still
/// refuse the program for its language before the analyzer reports the typo.
/// This keeps only what the refusal needs — the range, and the name and version
/// it should name — and answers `None` when there is no usable language line,
/// leaving the full parse error to the analyzer at the import.
fn manifest_language_without_full_parse(text: &str, label: &str) -> Option<RecoveredManifest> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut language = None;
    let mut seen_language = false;
    let mut name = None;
    let mut version = None;
    let mut malformed_name = None;
    let mut malformed_version = None;
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            // Every top-level field must precede the first section, so anything
            // after a section header belongs to that section (a feature named
            // `language` is a feature, not the manifest's range) and is not
            // recovered as a top-level field.
            break;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        match fields[0] {
            "language" => {
                if seen_language {
                    return None;
                }
                seen_language = true;
                language = Some(language_range_in(&fields, line, label, number).ok()?);
            }
            "name" if name.is_none() && malformed_name.is_none() => {
                if fields.len() == 2 {
                    match check_module_name(fields[1], label, number) {
                        Ok(()) => name = Some(fields[1].to_string()),
                        Err(_) => malformed_name = Some(fields[1].to_string()),
                    }
                } else {
                    malformed_name = Some(fields[1..].join(" "));
                }
            }
            "version" if version.is_none() && malformed_version.is_none() => {
                if fields.len() == 2 {
                    match Version::parse(fields[1]) {
                        Ok(parsed) => version = Some(parsed),
                        Err(_) => malformed_version = Some(fields[1].to_string()),
                    }
                } else {
                    malformed_version = Some(fields[1..].join(" "));
                }
            }
            _ => {}
        }
    }
    Some(RecoveredManifest {
        manifest: Manifest {
            name,
            version,
            language: Some(language?),
            ..Manifest::default()
        },
        malformed_name,
        malformed_version,
    })
}

/// How many words a line of `field` is written in, counting the field itself.
///
/// `name` and `version` name one value; `dependency` names two. The count is
/// what tells a line that is *missing* its value from one that has an extra,
/// because the two reach the same place otherwise and the same sentence cannot
/// describe both.
fn words_in_a_line(field: &str) -> usize {
    match field {
        "dependency" | "dev-dependency" => 3,
        _ => 2,
    }
}

/// Whether `name` could be written in a Redblue program, and so could name a
/// module in an `import`.
///
/// A manifest naming `MathUtils-2` or `依赖` describes a module no `import` can
/// reach, so it is refused where it is written rather than at the import that
/// can never find it.
fn check_module_name(name: &str, label: &str, line: usize) -> Result<()> {
    if is_module_name(name) {
        return Ok(());
    }
    Err(Error::Runtime(
        format!(
            "{label} line {line}: '{name}' is not a module name: a module name starts with a \
             letter or an underscore and holds only letters, digits and underscores"
        ),
        Span::unknown(),
    ))
}

/// Whether `name` could be written as a module name.
///
/// The manifest and `rb new` both name things an `import` has to be able to
/// reach, so they ask this one question. Keeping the rule in one place is what
/// stops the two validators from drifting into disagreeing about a name.
pub(crate) fn is_module_name(name: &str) -> bool {
    let mut characters = name.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && characters.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Where module versions are published, as far as a resolution is concerned.
///
/// A trait rather than a directory so that resolution is testable as the thing
/// it is — which version of which module is where — and so that the files on
/// disk are one implementation of it rather than the shape of the algorithm.
pub trait Registry {
    /// Every version of `name` that is published.
    ///
    /// In whatever order the registry finds them in: [`resolve`] asks for the
    /// highest version itself rather than trusting that the last one offered is
    /// the highest, because a third-party [`Registry`] that returned `1.10.0`,
    /// `1.9.0` would have `*` resolve to `1.9.0` and say nothing about why.
    fn versions(&self, name: &str) -> Vec<Version>;

    /// The path the module `name` at `version` is at, or `None` when that
    /// version is not published.
    ///
    /// The path is relative to the root of the registry, so a lockfile written
    /// from it says `modules/MathUtils/1.0.0/MathUtils.rb` whether the registry
    /// was rooted at `.` or in a temporary directory.
    fn module_path(&self, name: &str, version: &Version) -> Option<String>;

    /// The manifest the module `name` at `version` publishes, if it publishes
    /// one.
    fn module_manifest(&self, name: &str, version: &Version) -> Option<String>;

    /// The bytes of the module file `name` at `version`, if this registry can
    /// read them.
    ///
    /// The default is `None`: an in-memory registry that only answers which
    /// version is where has no bytes to address, so its resolutions carry no
    /// digest. [`DirRegistry`] reads the file it names, which is what makes a
    /// lockfile written from disk content-addressed and a later resolve able to
    /// refuse a module whose contents moved. The address also covers the
    /// module's manifest when it publishes one, because that file chooses the
    /// dependencies the module brings.
    fn module_contents(&self, _name: &str, _version: &Version) -> Option<Vec<u8>> {
        None
    }

    /// Directory entries under `name` that are shaped like a version but are
    /// not one, so a resolve can name what it could not read instead of
    /// silently treating the module as unpublished.
    ///
    /// The default is empty: a registry that enumerates versions rather than
    /// reading a directory has no malformed entry to report. [`DirRegistry`]
    /// answers with a leading-zero directory such as `01.0.0`, which
    /// [`Version::parse`] refuses without normalizing.
    fn malformed_versions(&self, _name: &str) -> Vec<String> {
        Vec::new()
    }

    /// The first transport, cache or integrity failure this registry hit while
    /// answering a question.
    ///
    /// The trait's answers are `Vec`/`Option` because a directory simply has
    /// nothing to report: a missing file is an unpublished version. A remote
    /// registry can fail for a reason a directory cannot — an unreachable
    /// server, a malformed index, a cached response with the wrong checksum —
    /// and folding that into "unpublished" would tell the user the wrong thing.
    /// Recording it here lets [`resolve`] turn it into the named error instead.
    fn registry_error(&self) -> Option<Error> {
        None
    }
}

/// One module a resolution settled on.
#[derive(Debug, Clone)]
pub struct ResolvedModule {
    /// The module name the program imports.
    pub name: String,
    /// The version it resolved to.
    pub version: Version,
    /// The file that version is at, relative to the registry root.
    pub path: String,
    /// The content address of the module, when the registry could read its
    /// bytes: `sha256:<hex>`. It covers the module file and, when the module
    /// publishes one, its `redblue.manifest`, because that manifest chooses the
    /// dependency graph the module brings. What the lockfile pins and what a
    /// later resolve checks the module against.
    pub digest: Option<String>,
    /// What asked for it, for the message when two things asked for different
    /// versions of it.
    pub required_by: String,
    /// The manifest the module publishes, when it publishes one.
    ///
    /// Kept beside the pin so the module's own language range can be checked at
    /// the `import` that names it rather than while the whole graph is resolved.
    pub manifest: Option<Manifest>,
}

/// Everything one resolution settled, ordered by module name.
///
/// The order is the order of the `BTreeMap`, not the order the filesystem or
/// the manifest listed things in: [`Resolution::lockfile`] walks it to build
/// bytes, so anything else would make the lockfile's order depend on a
/// directory listing.
#[derive(Debug, Clone, Default)]
pub struct Resolution {
    modules: BTreeMap<String, ResolvedModule>,
}

impl Resolution {
    /// What `name` resolved to, or `None` when nothing depends on it.
    pub fn module(&self, name: &str) -> Option<&ResolvedModule> {
        self.modules.get(name)
    }

    /// Every resolved module, in name order.
    pub fn modules(&self) -> impl Iterator<Item = &ResolvedModule> {
        self.modules.values()
    }

    /// The lockfile this resolution is worth.
    ///
    /// The same resolution always writes the same bytes: no clock, no path
    /// outside the registry root, and module names in one order.
    pub fn lockfile(&self) -> String {
        let mut text = String::from(
            "# redblue.lock — what this program's dependencies resolved to.\n\
             # Written by rb. A re-resolve rewrites these bytes unchanged.\n",
        );
        for module in self.modules.values() {
            text.push_str(&format!(
                "module {} {} {}",
                module.name, module.version, module.path
            ));
            if let Some(digest) = &module.digest {
                text.push(' ');
                text.push_str(digest);
            }
            text.push('\n');
        }
        text
    }
}

/// One line of a lockfile: the module, the version it is held at, and the file
/// that version is at, relative to the root it was written under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedModule {
    /// The module the line names.
    pub name: String,
    /// The version it is held at.
    pub version: Version,
    /// The file that version is at, relative to the root.
    pub path: String,
    /// The content address the lock recorded, when the line carries one.
    ///
    /// A lockfile written before digests existed has four fields and no
    /// address; it still parses so an old file can be read and diagnosed rather
    /// than rejected as malformed. A resolve that can compute the module's own
    /// address refuses a line that omits it, because accepting the line would
    /// let deleting the digest disable the integrity check. A line with a
    /// digest is checked against the module's current bytes and its manifest.
    pub digest: Option<String>,
}

/// The lockfile `text` holds.
///
/// A lockfile is read, not only written. Written alone it is a log of what the
/// last resolve found, and the world moves under it: publish a new version of a
/// module a manifest pins with `*`, and the next resolve quietly hands the
/// program different code from the one the file records, with nothing to notice.
/// Reading it back is what makes it a lock — see `check_lockfile`, which
/// refuses exactly that disagreement.
///
/// The errors are [`Error::Runtime`] naming the line, like [`Manifest::parse`]
///'s and for the same reason: a lockfile is a second file, so its position
/// travels in the message rather than as a [`Span`] drawn against the program.
pub fn parse_lockfile(text: &str) -> Result<Vec<LockedModule>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut locked = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields[0] != "module" {
            return Err(Error::Runtime(
                format!(
                    "{LOCKFILE} line {number}: '{}' is not a field a lockfile has; it holds \
                     'module' lines",
                    fields[0]
                ),
                Span::unknown(),
            ));
        }
        if fields.len() != 4 && fields.len() != 5 {
            return Err(Error::Runtime(
                format!(
                    "{LOCKFILE} line {number}: '{line}' is not a complete module line: it takes \
                     a name, a version, a path and optionally a content digest, and it carries {}",
                    fields.len().saturating_sub(1)
                ),
                Span::unknown(),
            ));
        }
        check_module_name(fields[1], LOCKFILE, number)?;
        let version = Version::parse(fields[2]).map_err(|error| {
            Error::Runtime(
                format!("{LOCKFILE} line {number}: {}", error.message()),
                Span::unknown(),
            )
        })?;
        check_locked_path(fields[3], fields[1], number)?;
        let digest = match fields.get(4) {
            Some(digest) => Some(check_locked_digest(digest, fields[1], number)?),
            None => None,
        };
        locked.push(LockedModule {
            name: fields[1].to_string(),
            version,
            path: fields[3].to_string(),
            digest,
        });
    }
    Ok(locked)
}

/// Refuses a lockfile path that leaves the root it is relative to.
///
/// The path is text a lockfile can carry from anywhere, so it is not trusted as
/// a filesystem path: a resolve reads a module by the path its registry
/// resolved, and a lockfile that records `../../etc/passwd` is a lockfile that
/// disagrees with the resolution. Rejecting it as a malformed line — before it
/// is ever joined to a root — keeps a tampered lock from reaching outside the
/// project.
fn check_locked_path(path: &str, name: &str, number: usize) -> Result<()> {
    if path.is_empty() {
        return Err(Error::Runtime(
            format!(
                "{LOCKFILE} line {number}: module '{name}' names no path; a lockfile line has to \
                 name the file the module is at"
            ),
            Span::unknown(),
        ));
    }
    let escapes = Path::new(path).components().any(|component| {
        matches!(
            component,
            std::path::Component::ParentDir
                | std::path::Component::Prefix(_)
                | std::path::Component::RootDir
        )
    });
    if Path::new(path).is_absolute() || escapes {
        return Err(Error::Runtime(
            format!(
                "{LOCKFILE} line {number}: module '{name}' has path '{path}', which escapes the \
                 registry root; a lockfile path is relative and stays inside it"
            ),
            Span::unknown(),
        ));
    }
    Ok(())
}

/// Refuses a content digest that is not a `sha256:<64 hex>` address.
///
/// The digest is compared against [`content_digest`]'s output, so a line that
/// does not even have that shape is a malformed lockfile rather than an
/// integrity mismatch to be diagnosed later.
fn check_locked_digest(digest: &str, name: &str, number: usize) -> Result<String> {
    let hex_part = digest.strip_prefix("sha256:").unwrap_or("");
    let lowercase_hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    if hex_part.len() != 64 || !hex_part.bytes().all(lowercase_hex) {
        return Err(Error::Runtime(
            format!(
                "{LOCKFILE} line {number}: module '{name}' has content digest '{digest}', which is \
                 not a sha256:<64 hexadecimal characters> address"
            ),
            Span::unknown(),
        ));
    }
    Ok(digest.to_string())
}

/// Turns a recorded registry failure into the resolve error, if there is one.
fn check_registry_error(registry: &impl Registry) -> Result<()> {
    match registry.registry_error() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Settles every pin in `manifest`, and the pins of the modules it pulls in.
///
/// Each queued dependency carries the depth of the chain that reached it: the
/// program's own pins are one deep, and a module's pins are one deeper than
/// the module itself. That is what [`MAX_RESOLUTION_DEPTH`] is checked against,
/// so a dependency that arrives too deep is refused by the chain it is in
/// rather than by how wide the graph around it happens to be.
pub fn resolve(manifest: &Manifest, registry: &impl Registry) -> Result<Resolution> {
    resolve_with_options(manifest, registry, false, &[])
}

/// Resolves `manifest` with the named features enabled.
///
/// Every requested feature must be declared in the manifest; an undeclared one
/// is refused rather than silently ignored. Dependencies enabled by the selected
/// features are resolved beside the manifest's always-on dependencies.
pub fn resolve_with_features(
    manifest: &Manifest,
    registry: &impl Registry,
    features: &[String],
) -> Result<Resolution> {
    resolve_with_options(manifest, registry, false, features)
}

/// Resolves `manifest` for `rb test`, including its `dev-dependency` entries.
pub fn resolve_for_test(manifest: &Manifest, registry: &impl Registry) -> Result<Resolution> {
    resolve_with_options(manifest, registry, true, &[])
}

/// Resolves `manifest` for `rb test` with the named features enabled.
pub fn resolve_for_test_with_features(
    manifest: &Manifest,
    registry: &impl Registry,
    features: &[String],
) -> Result<Resolution> {
    resolve_with_options(manifest, registry, true, features)
}

/// Resolves `manifest` in production mode unless `include_dev` is true, with
/// `features` selected. This is the shared entry point behind [`resolve`],
/// [`resolve_for_test`] and [`resolve_with_features`].
pub fn resolve_with_options(
    manifest: &Manifest,
    registry: &impl Registry,
    include_dev: bool,
    features: &[String],
) -> Result<Resolution> {
    resolve_with_language_checks(manifest, registry, true, true, None, include_dev, features)
}

/// Every dependency of `manifest` that is active under `include_dev` and the
/// selected `features`.
///
/// An `optional` dependency is conditional: it is included only when one of the
/// selected features names it. A dependency not marked `optional` stays active
/// even when a feature names it, so declaring a feature never silently turns a
/// mandatory dependency off. Selecting a feature the manifest does not declare
/// is refused with the list of features that do exist.
fn active_dependencies(
    manifest: &Manifest,
    include_dev: bool,
    features: &[String],
) -> Result<Vec<Dependency>> {
    let dependency_origins = vec!["this program".to_string(); manifest.dependencies.len()];
    let dev_origins = vec!["this program".to_string(); manifest.dev_dependencies.len()];
    Ok(active_dependency_entries(
        manifest,
        include_dev,
        features,
        &dependency_origins,
        &dev_origins,
    )?
    .into_iter()
    .map(|(dependency, _)| dependency)
    .collect())
}

/// The active dependencies of `manifest`, paired with the origin label of
/// each declaration so a conflict can name the member and line that wrote it.
fn active_dependency_entries(
    manifest: &Manifest,
    include_dev: bool,
    features: &[String],
    dependency_origins: &[String],
    dev_dependency_origins: &[String],
) -> Result<Vec<(Dependency, String)>> {
    let mut enabled = BTreeSet::new();
    for feature in features {
        let Some(dependencies) = manifest.features.get(feature) else {
            let available: Vec<&str> = manifest.features.keys().map(String::as_str).collect();
            let available = if available.is_empty() {
                "this manifest declares no features".to_string()
            } else {
                format!("declared features: {}", available.join(", "))
            };
            return Err(Error::Runtime(
                format!("Unknown feature '{feature}': {available}"),
                Span::unknown(),
            ));
        };
        for dependency in dependencies {
            enabled.insert(dependency.as_str());
        }
    }
    let mut active = Vec::new();
    for (index, dependency) in manifest.dependencies.iter().enumerate() {
        if dependency.optional && !enabled.contains(dependency.name.as_str()) {
            continue;
        }
        let origin = dependency_origins
            .get(index)
            .map(String::as_str)
            .unwrap_or("this program");
        active.push((dependency.clone(), origin.to_string()));
    }
    if include_dev {
        for (index, dependency) in manifest.dev_dependencies.iter().enumerate() {
            if dependency.optional && !enabled.contains(dependency.name.as_str()) {
                continue;
            }
            let origin = dev_dependency_origins
                .get(index)
                .map(String::as_str)
                .unwrap_or("this program");
            active.push((dependency.clone(), origin.to_string()));
        }
    }
    Ok(active)
}

/// Resolves `manifest`, optionally enforcing the language ranges it and its
/// modules declare.
///
/// The public [`resolve`] always enforces both, and it enforces a module's
/// range while it resolves the graph. A host that calls the resolver directly
/// therefore gets that refusal before any program runs, where no `try` can
/// reach it; that is the API's eager check, not the path a running program
/// takes. A read-only pass that only wants the module paths an `import` binds —
/// the analyzer — calls this with both flags false, so the refusal is raised by
/// the runtime [`Pins`] at the import instead of before the program runs, where
/// a `try` can catch it. A program about to run checks its own range
/// immediately but leaves each module's range to the import that names it, so a
/// healthy first import is not refused for a later module's range.
///
/// `location` is the directory the program manifest was read from, when the
/// caller has one. It is named in a refusal for an unnamed program, where the
/// manifest itself is the only thing that says which package the range belongs
/// to.
fn resolve_with_language_checks(
    manifest: &Manifest,
    registry: &impl Registry,
    check_program_language: bool,
    check_module_language: bool,
    location: Option<&Path>,
    include_dev: bool,
    features: &[String],
) -> Result<Resolution> {
    if check_program_language {
        check_language_support(
            manifest,
            "this program",
            manifest.version.as_ref(),
            location,
        )?;
    }

    let pending: VecDeque<(Dependency, String, usize)> =
        active_dependencies(manifest, include_dev, features)?
            .into_iter()
            .map(|dependency| {
                let required_by = format!("this program line {}", dependency.line);
                (dependency, required_by, 1)
            })
            .collect();
    resolve_pending(registry, check_module_language, pending)
}

/// Resolves a prepared queue of dependencies, settling each module and pulling
/// in the dependencies its own manifest brings.
fn resolve_pending(
    registry: &impl Registry,
    check_module_language: bool,
    mut pending: VecDeque<(Dependency, String, usize)>,
) -> Result<Resolution> {
    let mut resolution = Resolution::default();
    let mut steps = 0usize;

    while let Some((dependency, required_by, depth)) = pending.pop_front() {
        steps += 1;
        if steps > MAX_RESOLUTION_STEPS {
            return Err(Error::Runtime(
                format!(
                    "Resolving these dependencies did not finish in {MAX_RESOLUTION_STEPS} \
                     steps: the dependency graph is larger than a package manager will walk"
                ),
                Span::unknown(),
            ));
        }
        if depth > MAX_RESOLUTION_DEPTH {
            return Err(Error::Runtime(
                format!(
                    "Dependency '{}' is {depth} steps from this program (required by {required_by}), \
                     and a resolution walks at most {MAX_RESOLUTION_DEPTH}: the chain of \
                     dependencies under it is longer than one a program meant",
                    dependency.name
                ),
                Span::unknown(),
            ));
        }

        let available = registry.versions(&dependency.name);
        check_registry_error(registry)?;
        let chosen = match &dependency.requirement {
            Requirement::Exact(version) => *version,
            // The maximum, not the last one offered. Both bundled registries
            // happen to sort, so `available.last()` agreed with this everywhere
            // it could be exercised — and would silently resolve `*` to the
            // wrong file for any registry that does not.
            Requirement::Any => match available.iter().max() {
                Some(version) => *version,
                None => {
                    let malformed = registry.malformed_versions(&dependency.name);
                    check_registry_error(registry)?;
                    if let Some(directory) = malformed.first() {
                        return Err(Error::Runtime(
                            format!(
                                "Module '{}' publishes a malformed version directory '{}': a \
                                 version is three dot-separated numbers, and a component may \
                                 not have a leading zero",
                                dependency.name, directory
                            ),
                            Span::unknown(),
                        ));
                    }
                    return Err(Error::Runtime(
                        unpublished(&dependency.name, None, &[]),
                        Span::unknown(),
                    ));
                }
            },
            requirement => {
                let matching = available
                    .iter()
                    .filter(|version| requirement.matches(version))
                    .max();
                match matching {
                    Some(version) => *version,
                    None => {
                        let malformed = registry.malformed_versions(&dependency.name);
                        check_registry_error(registry)?;
                        if let Some(directory) = malformed.first() {
                            return Err(Error::Runtime(
                                format!(
                                    "Module '{}' publishes a malformed version directory '{}': \
                                     a version is three dot-separated numbers, and a component \
                                     may not have a leading zero",
                                    dependency.name, directory
                                ),
                                Span::unknown(),
                            ));
                        }
                        if available.is_empty() {
                            return Err(Error::Runtime(
                                unpublished(&dependency.name, None, &[]),
                                Span::unknown(),
                            ));
                        }
                        let mut available_versions = available.to_vec();
                        available_versions.sort();
                        let versions: Vec<String> =
                            available_versions.iter().map(Version::to_string).collect();
                        return Err(Error::Runtime(
                            format!(
                                "Cannot resolve dependency '{}' at requirement {}: no published \
                                 version satisfies it. Available: {}",
                                dependency.name,
                                requirement.describe(),
                                versions.join(", ")
                            ),
                            Span::unknown(),
                        ));
                    }
                }
            }
        };

        // A module already settled is skipped, which is what ends a cycle. It
        // is skipped only when the version agrees: a graph that needs one
        // module at two versions has no answer, and answering it with whichever
        // request came first would give the program a module it did not ask for.
        if let Some(settled) = resolution.modules.get(&dependency.name) {
            if settled.version != chosen && !dependency.requirement.matches(&settled.version) {
                return Err(Error::Runtime(
                    format!(
                        "Module '{}' is required at two versions: {}, and {} (required by \
                         {}). One program cannot depend on two versions of one module",
                        dependency.name,
                        settled.required_by,
                        dependency.requirement.describe(),
                        required_by,
                    ),
                    Span::unknown(),
                ));
            }
            continue;
        }

        let module_path = registry.module_path(&dependency.name, &chosen);
        check_registry_error(registry)?;
        let Some(path) = module_path else {
            if available.is_empty() {
                let malformed = registry.malformed_versions(&dependency.name);
                check_registry_error(registry)?;
                if let Some(directory) = malformed.first() {
                    return Err(Error::Runtime(
                        format!(
                            "Module '{}' publishes a malformed version directory '{}': a \
                             version is three dot-separated numbers, and a component may \
                             not have a leading zero",
                            dependency.name, directory
                        ),
                        Span::unknown(),
                    ));
                }
            }
            return Err(Error::Runtime(
                unpublished(&dependency.name, Some(&chosen), &available),
                Span::unknown(),
            ));
        };

        // A module's own manifest chooses the dependency graph it brings, so
        // it is part of the module's content address: a lock that pinned only
        // the `.rb` file would let an edited manifest inject or re-point
        // dependencies while the code digest still verified. Read it once and
        // use the same text for the address and for the resolution.
        let module_manifest_text = registry.module_manifest(&dependency.name, &chosen);
        check_registry_error(registry)?;
        let module_bytes = registry.module_contents(&dependency.name, &chosen);
        check_registry_error(registry)?;
        let mut resolved = ResolvedModule {
            name: dependency.name.clone(),
            version: chosen,
            path,
            digest: module_bytes
                .as_deref()
                .map(|contents| module_digest(contents, module_manifest_text.as_deref())),
            required_by: format!(
                "{} (required by {})",
                dependency.requirement.describe(),
                required_by
            ),
            manifest: None,
        };

        // A module brings its own dependencies in with it, and they are
        // resolved by the same loop, so they are checked against everything
        // already settled rather than only against each other.
        if let Some(text) = module_manifest_text {
            let label = format!("{} {}", dependency.name, chosen);
            let module_manifest = Manifest::parse(&text, &label)?;
            if check_module_language {
                check_language_support(
                    &module_manifest,
                    &dependency.name,
                    module_manifest.version.as_ref().or(Some(&chosen)),
                    None,
                )?;
            }
            for dependency in active_dependencies(&module_manifest, false, &[])? {
                let required_by = format!("{label} line {}", dependency.line);
                pending.push_back((dependency, required_by, depth + 1));
            }
            resolved.manifest = Some(module_manifest);
        }

        resolution.modules.insert(dependency.name.clone(), resolved);
    }

    Ok(resolution)
}

/// Refuses the program in `root` before the analyzer walks it.
///
/// The refusal this adds is the program's language range: it must precede an
/// analyzer error, so an out-of-range program with an unknown variable is
/// refused for its language rather than for the variable. A manifest whose
/// other lines are malformed still carries its `language` line, so that line is
/// read on its own when the full parse fails; otherwise a typo elsewhere would
/// hide the refusal. A manifest that cannot be read at all has no line to
/// recover, so its read error is passed on rather than treated as a pass.
///
/// `report_unparseable` says what happens when the full parse fails and no
/// usable `language` line was recovered. A program with an `import` reports the
/// typo at that import, so its caller passes `false`. A zero-import program has
/// no import at which the analyzer walk would find the manifest, so its caller
/// passes `true` and the saved parse error is reported here rather than
/// silently accepted by an analyzer-only pass such as a linter or language
/// server.
pub(crate) fn check_program_language_before_analysis(
    root: &Path,
    report_unparseable: bool,
) -> Result<()> {
    check_program_language_in(root, report_unparseable)
}

/// The program-language check itself.
///
/// `report_unparseable` decides what a manifest that fails its full parse does
/// after the language question is answered. The analyzer wants the typo
/// reported at the `import` that found it, so it passes `false` for a program
/// with an import and leaves the file to the analyzer. A caller with no
/// analyzer behind it — the VM's pre-run check, or an analyzer whose program
/// has no import — passes `true`, because otherwise a zero-import program with
/// a malformed manifest would run or analyze with no one ever reporting the
/// file.
///
/// The language refusal always comes first: a recovered, out-of-range range
/// errors in `check_language_support` before the saved parse error is reached.
/// Only an in-range range (or no usable range at all) lets the parse error
/// surface.
fn check_program_language_in(root: &Path, report_unparseable: bool) -> Result<()> {
    let (manifest, malformed_name, malformed_version, parse_error) = match manifest_in(root) {
        Ok(manifest) => (manifest, None, None, None::<Error>),
        Err(error) => {
            let text = match fs::read_to_string(root.join(MANIFEST_FILE)) {
                Ok(text) => text,
                Err(_) => return Err(error),
            };
            match manifest_language_without_full_parse(&text, MANIFEST_FILE) {
                Some(partial) => (
                    Some(partial.manifest),
                    partial.malformed_name,
                    partial.malformed_version,
                    Some(error),
                ),
                None if report_unparseable => return Err(error),
                None => (None, None, None, None),
            }
        }
    };
    let Some(manifest) = manifest else {
        return Ok(());
    };
    check_language_support_with(
        &manifest,
        "this program",
        manifest.version.as_ref(),
        Some(root),
        malformed_name.as_deref(),
        malformed_version.as_deref(),
    )?;
    if report_unparseable {
        if let Some(error) = parse_error {
            return Err(error);
        }
    }
    Ok(())
}

/// Refuses `manifest` when the language version running it is outside the range
/// the package declared.
///
/// The package's own version is named beside the range and the running language
/// version, because "this package does not support this language" without the
/// two numbers is a sentence the reader cannot act on. A manifest that states no
/// range supports every language version: the field is opt-in so that packages
/// written before it keep resolving.
fn check_language_support(
    manifest: &Manifest,
    package: &str,
    version: Option<&Version>,
    location: Option<&Path>,
) -> Result<()> {
    check_language_support_with(manifest, package, version, location, None, None)
}

/// [`check_language_support`], with the raw text of a malformed `name` or
/// `version` line so the refusal can name it as malformed rather than absent.
fn check_language_support_with(
    manifest: &Manifest,
    package: &str,
    version: Option<&Version>,
    location: Option<&Path>,
    malformed_name: Option<&str>,
    malformed_version: Option<&str>,
) -> Result<()> {
    let Some(range) = &manifest.language else {
        return Ok(());
    };
    if range.supports(&LANGUAGE_VERSION) {
        return Ok(());
    }
    let named = match (
        manifest.name.as_deref(),
        version,
        malformed_name,
        malformed_version,
    ) {
        (Some(name), Some(version), _, _) => format!("'{name}' {version}"),
        (Some(name), None, _, Some(raw)) => format!("'{name}' (version '{raw}' is malformed)"),
        (Some(name), None, _, None) => format!("'{name}' (no version declared)"),
        (None, Some(version), Some(raw), _) => {
            format!("'{package}' {version} (name '{raw}' is malformed)")
        }
        (None, Some(version), None, _) => format!("'{package}' {version} (no name declared)"),
        (None, None, Some(raw_name), Some(raw_version)) => format!(
            "'{package}' (name '{raw_name}' is malformed, version '{raw_version}' is malformed)"
        ),
        (None, None, Some(raw_name), None) => {
            format!("'{package}' (name '{raw_name}' is malformed, no version declared)")
        }
        (None, None, None, Some(raw_version)) => {
            format!("'{package}' (no name declared, version '{raw_version}' is malformed)")
        }
        (None, None, None, None) => {
            format!("'{package}' (no name declared, no version declared)")
        }
    };
    let located = match location {
        Some(root) => format!(" in {}", root.join(MANIFEST_FILE).display()),
        None => String::new(),
    };
    Err(Error::Runtime(
        format!(
            "Package {named}{located} supports Redblue {range}, but this is Redblue \
             {LANGUAGE_VERSION}: the package cannot run on this language version"
        ),
        Span::unknown(),
    ))
}

/// The message for a pin nothing satisfies.
fn unpublished(name: &str, wanted: Option<&Version>, available: &[Version]) -> String {
    let wanted = match wanted {
        Some(version) => format!(" at {version}"),
        None => String::new(),
    };
    if available.is_empty() {
        return format!(
            "Cannot resolve dependency '{name}'{wanted}: no version of '{name}' is published"
        );
    }
    let mut sorted = available.to_vec();
    sorted.sort();
    let versions: Vec<String> = sorted.iter().map(Version::to_string).collect();
    format!(
        "Cannot resolve dependency '{name}'{wanted}: it is not published. Available: {}",
        versions.join(", ")
    )
}

/// The manifest `text` holds, read as the file the convention names it.
pub fn parse_manifest(text: &str) -> Result<Manifest> {
    Manifest::parse(text, MANIFEST_FILE)
}

/// The registry of the modules published under `root`.
///
/// A module version is `modules/<name>/<version>/<name>.rb`. The version
/// directories are read from disk rather than guessed, so `*` picks a version
/// that is really there.
pub struct DirRegistry {
    root: PathBuf,
}

impl DirRegistry {
    /// The modules published under `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        DirRegistry { root: root.into() }
    }

    /// Where the path a resolution names really is.
    pub fn full_path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    /// The directory the versions of `name` are published in.
    fn module_dir(&self, name: &str, version: &Version) -> PathBuf {
        self.root
            .join("modules")
            .join(name)
            .join(version.to_string())
    }
}

/// Whether `text` is three dot-separated decimal components with a leading
/// zero in one of them.
///
/// This is the version-shaped name [`Version::parse`] used to normalize and
/// now refuses. A directory holding one is a malformed version, not an
/// unrelated directory that happens to live under `modules/<name>/`.
fn has_leading_zero_component(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        && parts
            .iter()
            .any(|part| part.len() > 1 && part.starts_with('0'))
}

impl Registry for DirRegistry {
    fn versions(&self, name: &str) -> Vec<Version> {
        let Ok(entries) = fs::read_dir(self.root.join("modules").join(name)) else {
            return Vec::new();
        };
        let mut found: Vec<Version> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| Version::parse(&entry.file_name().to_string_lossy()).ok())
            // A directory named like a version that publishes no module file is
            // not a published version. The file is what an `import` opens, so
            // letting `*` choose one would resolve to a path that is not there.
            .filter(|version| self.module_path(name, version).is_some())
            .collect();
        found.sort();
        found
    }

    fn module_path(&self, name: &str, version: &Version) -> Option<String> {
        let relative = format!("modules/{name}/{version}/{name}.rb");
        self.full_path(&relative).is_file().then_some(relative)
    }

    fn module_manifest(&self, name: &str, version: &Version) -> Option<String> {
        fs::read_to_string(self.module_dir(name, version).join(MANIFEST_FILE)).ok()
    }

    fn module_contents(&self, name: &str, version: &Version) -> Option<Vec<u8>> {
        fs::read(self.module_dir(name, version).join(format!("{name}.rb"))).ok()
    }

    fn malformed_versions(&self, name: &str) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.root.join("modules").join(name)) else {
            return Vec::new();
        };
        let mut found: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|directory| has_leading_zero_component(directory))
            .collect();
        found.sort();
        found
    }
}

/// The package cache directory a project recorded with `rb --cache`, when it
/// has one. A relative recorded path is resolved against the project root.
pub(crate) fn project_cache_dir(root: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(root.join(CACHE_FILE)).ok()?;
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let path = PathBuf::from(text);
    Some(if path.is_absolute() {
        path
    } else {
        root.join(path)
    })
}

/// The package cache root the runtime consults when a locked module is no
/// longer present in the project's `modules/` directory.
fn package_cache_root(root: &Path) -> Option<PathBuf> {
    if let Some(path) = project_cache_dir(root) {
        return Some(path);
    }
    for key in ["RB_CACHE_DIR", "RB_PACKAGE_CACHE"] {
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() {
                return Some(PathBuf::from(value));
            }
        }
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".rb").join("cache"))
}

/// One module found in the content-addressed cache and verified against its
/// content digest.
struct CachedModule {
    path: PathBuf,
    bytes: Vec<u8>,
    manifest: Option<String>,
}

/// Reads and verifies the module `name` at the content address `digest` under
/// `cache`. A missing, unreadable or tampered entry returns `None`: the cache
/// is only a local copy of a locked module, never a way around the lock.
fn cached_module_at(cache: &Path, digest: &str, name: &str) -> Option<CachedModule> {
    let hex = digest.strip_prefix("sha256:")?;
    let dir = cache.join(hex);
    let path = dir.join(format!("{name}.rb"));
    let bytes = fs::read(&path).ok()?;
    let manifest = match fs::read(dir.join(MANIFEST_FILE)) {
        Ok(raw) => Some(String::from_utf8(raw).ok()?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return None,
    };
    if module_digest(&bytes, manifest.as_deref()) != digest {
        return None;
    }
    Some(CachedModule {
        path,
        bytes,
        manifest,
    })
}

/// The verified cache path of a locked module, made absolute so a module
/// loader rooted in the project can still open it.
fn cached_module_path(root: &Path, digest: &str, name: &str) -> Option<String> {
    let cache = package_cache_root(root)?;
    let hit = cached_module_at(&cache, digest, name)?;
    let absolute = fs::canonicalize(&hit.path).unwrap_or(hit.path);
    Some(absolute.to_string_lossy().replace('\\', "/"))
}

fn locked_modules_in(root: &Path) -> Vec<LockedModule> {
    let Ok(text) = fs::read_to_string(root.join(LOCKFILE)) else {
        return Vec::new();
    };
    parse_lockfile(&text).unwrap_or_default()
}

/// The registry for modules under a project root that also answers from the
/// content-addressed cache when a module the lock pins is absent from the
/// project tree.
///
/// A project file always wins, so tampering with a hydrated module is still
/// refused by the lockfile check. Only a missing file falls back to the cache,
/// and only bytes whose content digest equals the locked digest are served.
struct ProjectRegistry {
    dir: DirRegistry,
    locked: Vec<LockedModule>,
    cache: Option<PathBuf>,
}

impl ProjectRegistry {
    fn new(root: &Path) -> Self {
        ProjectRegistry {
            dir: DirRegistry::new(root),
            locked: locked_modules_in(root),
            cache: package_cache_root(root),
        }
    }

    fn cache_hit(&self, name: &str, version: &Version) -> Option<CachedModule> {
        let cache = self.cache.as_deref()?;
        let locked = self
            .locked
            .iter()
            .find(|module| module.name == name && module.version == *version)?;
        let digest = locked.digest.as_deref()?;
        cached_module_at(cache, digest, name)
    }
}

impl Registry for ProjectRegistry {
    fn versions(&self, name: &str) -> Vec<Version> {
        let mut versions = self.dir.versions(name);
        if self.cache.is_some() {
            for locked in &self.locked {
                if locked.name == name && self.cache_hit(name, &locked.version).is_some() {
                    versions.push(locked.version);
                }
            }
        }
        versions.sort();
        versions.dedup();
        versions
    }

    fn module_path(&self, name: &str, version: &Version) -> Option<String> {
        if let Some(path) = self.dir.module_path(name, version) {
            return Some(path);
        }
        let locked = self
            .locked
            .iter()
            .find(|module| module.name == name && module.version == *version)?;
        self.cache_hit(name, version).map(|_| locked.path.clone())
    }

    fn module_manifest(&self, name: &str, version: &Version) -> Option<String> {
        if self.dir.module_path(name, version).is_some() {
            return self.dir.module_manifest(name, version);
        }
        self.cache_hit(name, version).and_then(|hit| hit.manifest)
    }

    fn module_contents(&self, name: &str, version: &Version) -> Option<Vec<u8>> {
        if self.dir.module_path(name, version).is_some() {
            return self.dir.module_contents(name, version);
        }
        self.cache_hit(name, version).map(|hit| hit.bytes)
    }

    fn malformed_versions(&self, name: &str) -> Vec<String> {
        self.dir.malformed_versions(name)
    }
}

/// Whether a manifest's raw text has a top-level `capabilities` or
/// `capability` declaration.
///
/// Used only when the full parse failed: any such declaration means the
/// manifest claimed authority limits, so the parse failure must fail closed
/// rather than letting the program run with the caller's ambient authority.
/// Top-level fields precede the first section, matching [`Manifest::parse`].
fn manifest_declares_capabilities(text: &str) -> bool {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            break;
        }
        let keyword = line.split_whitespace().next().unwrap_or("");
        if keyword == "capabilities" || keyword == "capability" {
            let after = &line[keyword.len()..];
            if after.is_empty() || after.starts_with(':') || after.starts_with(char::is_whitespace)
            {
                return true;
            }
        }
    }
    false
}

/// The manifest the program in `root` publishes, or `None` when it publishes
/// none.
///
/// A missing manifest is not an error: the pins are all optional, and every
/// program written before there was a manifest has to keep working. A manifest
/// that is there and cannot be read or parsed is an error, naming the file.
fn manifest_in(root: &Path) -> Result<Option<Manifest>> {
    let text = match fs::read_to_string(root.join(MANIFEST_FILE)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::Io(format!(
                "Cannot read '{}': {}",
                root.join(MANIFEST_FILE).display(),
                error
            )))
        }
    };
    parse_manifest(&text).map(Some)
}

/// Resolves what the program in `root` depends on, and writes its lockfile.
///
/// A `root` with no manifest resolves to nothing and writes nothing: that is
/// what every program written before there was a manifest must keep doing, and
/// a missing manifest is not an error because the pins are all optional.
///
/// This is the eager resolver API: it writes `redblue.lock` and validates every
/// module's language range while it resolves the graph, so an out-of-range
/// module is refused here, before any program runs, where the program's own
/// `try` cannot reach it. It is not the path a running program takes; that is
/// [`Pins::for_running`], which leaves each module's range to the `import` that
/// names it. A pass that only answers questions about the program wants
/// [`resolve_for_reading`] instead, which resolves the same pins, touches
/// nothing on disk, and leaves the language-range refusal to the runtime
/// `import`.
pub fn resolve_in(root: &Path) -> Result<Resolution> {
    resolve_in_with(root, true)
}

/// [`resolve_in`] for a program about to run, leaving each module's own range
/// to the `import` that names it.
///
/// The program's own range is still checked here, so a run cannot resolve past
/// an out-of-range program. A module's range is not: a healthy first import must
/// not be refused because a later module the program has not reached is out of
/// range. [`Pins::module`] checks the module the import actually names.
fn resolve_in_with(root: &Path, check_module_language: bool) -> Result<Resolution> {
    resolve_in_with_language(root, true, check_module_language)
}

/// [`resolve_in_with`], with the program's own range decided by the caller.
///
/// A session's pins write the lockfile and leave each module's range to its
/// `import`, just as a run does, but they do not own the working directory's
/// program range: the line came from a REPL or an editor buffer, not from a
/// file in that directory.
fn resolve_in_with_language(
    root: &Path,
    check_program_language: bool,
    check_module_language: bool,
) -> Result<Resolution> {
    resolve_in_with_mode(
        root,
        check_program_language,
        check_module_language,
        false,
        &[],
        LockfileBehavior::Write,
    )
}

/// What a resolve may do with `redblue.lock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockfileBehavior {
    /// Touch no lockfile at all.
    Ignore,
    /// Validate the production resolution against the existing lockfile without
    /// writing or replacing it. Test pins need this: they resolve dev-only
    /// dependencies beside production, but the lock records production only.
    CheckProduction,
    /// Validate the lockfile against the resolution and rewrite it if stale.
    Write,
}

fn resolve_in_with_mode(
    root: &Path,
    check_program_language: bool,
    check_module_language: bool,
    include_dev: bool,
    features: &[String],
    lockfile: LockfileBehavior,
) -> Result<Resolution> {
    let Some(manifest) = manifest_in(root)? else {
        return Ok(Resolution::default());
    };
    let registry = ProjectRegistry::new(root);
    let resolution = if manifest.workspace.is_some() {
        resolve_workspace_with_options(
            root,
            &manifest,
            &registry,
            check_program_language,
            check_module_language,
            include_dev,
            features,
        )?
    } else {
        resolve_with_language_checks(
            &manifest,
            &registry,
            check_program_language,
            check_module_language,
            Some(root),
            include_dev,
            features,
        )?
    };
    match lockfile {
        LockfileBehavior::Ignore => {}
        LockfileBehavior::CheckProduction => {
            let production = if include_dev {
                if manifest.workspace.is_some() {
                    resolve_workspace_with_options(
                        root,
                        &manifest,
                        &registry,
                        check_program_language,
                        check_module_language,
                        false,
                        features,
                    )?
                } else {
                    resolve_with_language_checks(
                        &manifest,
                        &registry,
                        check_program_language,
                        check_module_language,
                        Some(root),
                        false,
                        features,
                    )?
                }
            } else {
                resolution.clone()
            };
            check_lockfile(root, &production)?;
        }
        LockfileBehavior::Write => {
            check_lockfile(root, &resolution)?;
            write_lockfile(root, &resolution)?;
        }
    }
    Ok(resolution)
}

/// Resolves every member of the `[workspace]` in the manifest at `root`
/// against one deterministic lockfile at the workspace root.
pub fn resolve_workspace(root: &Path) -> Result<Resolution> {
    resolve_workspace_with_features(root, &[])
}

/// Resolves the workspace at `root` with `features` selected across its
/// members.
pub fn resolve_workspace_with_features(root: &Path, features: &[String]) -> Result<Resolution> {
    let Some(manifest) = manifest_in(root)? else {
        return Ok(Resolution::default());
    };
    if manifest.workspace.is_none() {
        return Err(Error::Runtime(
            format!(
                "'{}' has no [workspace] section; a workspace resolution needs a root manifest \
                 declaring one",
                root.join(MANIFEST_FILE).display()
            ),
            Span::unknown(),
        ));
    }
    resolve_in_with_mode(root, true, true, false, features, LockfileBehavior::Write)
}

/// Resolves a workspace root and its members with the chosen options.
fn resolve_workspace_with_options(
    root: &Path,
    manifest: &Manifest,
    registry: &impl Registry,
    check_program_language: bool,
    check_module_language: bool,
    include_dev: bool,
    features: &[String],
) -> Result<Resolution> {
    if check_program_language {
        check_language_support(
            manifest,
            "this program",
            manifest.version.as_ref(),
            Some(root),
        )?;
    }
    let members = workspace_member_manifests(root, manifest)?;
    let mut combined = manifest.clone();
    let mut dependency_origins = vec!["this program".to_string(); manifest.dependencies.len()];
    let mut dev_dependency_origins =
        vec!["this program".to_string(); manifest.dev_dependencies.len()];
    for (label, member_manifest, member_root) in members {
        if check_program_language {
            check_language_support(
                &member_manifest,
                &format!("workspace member '{label}'"),
                member_manifest.version.as_ref(),
                Some(&member_root),
            )?;
        }
        let origin = format!("workspace member '{label}'");
        let dependency_count = member_manifest.dependencies.len();
        combined.dependencies.extend(member_manifest.dependencies);
        dependency_origins.extend(std::iter::repeat_n(origin.clone(), dependency_count));
        let dev_dependency_count = member_manifest.dev_dependencies.len();
        combined
            .dev_dependencies
            .extend(member_manifest.dev_dependencies);
        dev_dependency_origins.extend(std::iter::repeat_n(origin, dev_dependency_count));
        for (name, dependencies) in member_manifest.features {
            combined
                .features
                .entry(name)
                .or_default()
                .extend(dependencies);
        }
    }
    let pending: VecDeque<(Dependency, String, usize)> = active_dependency_entries(
        &combined,
        include_dev,
        features,
        &dependency_origins,
        &dev_dependency_origins,
    )?
    .into_iter()
    .map(|(dependency, origin)| {
        let required_by = format!("{origin} line {}", dependency.line);
        (dependency, required_by, 1)
    })
    .collect();
    resolve_pending(registry, check_module_language, pending)
}

/// Reads and validates each workspace member's manifest.
fn workspace_member_manifests(
    root: &Path,
    manifest: &Manifest,
) -> Result<Vec<(String, Manifest, PathBuf)>> {
    let Some(workspace) = &manifest.workspace else {
        return Ok(Vec::new());
    };
    let canonical_root = fs::canonicalize(root).map_err(|error| {
        Error::Runtime(
            format!(
                "Workspace root '{}' cannot be resolved: {error}",
                root.display()
            ),
            Span::unknown(),
        )
    })?;
    let mut members = Vec::new();
    let mut seen = BTreeSet::new();
    for member in &workspace.members {
        let path = Path::new(member);
        let escapes_lexically = path.is_absolute()
            || path.components().any(|component| {
                matches!(
                    component,
                    std::path::Component::ParentDir
                        | std::path::Component::Prefix(_)
                        | std::path::Component::RootDir
                )
            });
        if escapes_lexically || member.trim().is_empty() {
            return Err(Error::Runtime(
                format!(
                    "Workspace member '{member}' escapes the workspace root '{}'; every member \
                     path must be relative and stay inside the workspace",
                    root.display()
                ),
                Span::unknown(),
            ));
        }
        let member_root = root.join(path);
        if !member_root.is_dir() {
            return Err(Error::Runtime(
                format!(
                    "Workspace member '{member}' is missing: '{}' is not a directory under the \
                     workspace root '{}'",
                    member_root.display(),
                    root.display()
                ),
                Span::unknown(),
            ));
        }
        let canonical_member = fs::canonicalize(&member_root).map_err(|error| {
            Error::Runtime(
                format!(
                    "Workspace member '{member}' escapes the workspace root '{}' or cannot be \
                     resolved under it: {error}",
                    root.display()
                ),
                Span::unknown(),
            )
        })?;
        if !canonical_member.starts_with(&canonical_root) {
            return Err(Error::Runtime(
                format!(
                    "Workspace member '{member}' escapes the workspace root '{}' through a \
                     symbolic link",
                    root.display()
                ),
                Span::unknown(),
            ));
        }
        if canonical_member == canonical_root {
            return Err(Error::Runtime(
                format!(
                    "Workspace member '{member}' is the workspace root '{}' itself; a member \
                     must be a separate directory inside the workspace",
                    root.display()
                ),
                Span::unknown(),
            ));
        }
        if !seen.insert(canonical_member) {
            continue;
        }
        let manifest_path = member_root.join(MANIFEST_FILE);
        let text = fs::read_to_string(&manifest_path).map_err(|error| {
            Error::Runtime(
                format!(
                    "Workspace member '{member}' has no readable {MANIFEST_FILE} at '{}': {error}",
                    manifest_path.display()
                ),
                Span::unknown(),
            )
        })?;
        let label = format!("{member}/{MANIFEST_FILE}");
        let parsed = Manifest::parse(&text, &label)?;
        members.push((member.clone(), parsed, member_root));
    }
    Ok(members)
}

/// Resolves what the program in `root` depends on, writing nothing, for a
/// program that is about to run.
///
/// The same answers as [`resolve_in`] — a pin nothing publishes is still an
/// error, a module needed at two versions is still a conflict, and a package
/// outside its declared language range is still refused — from reads only.
/// This is the runtime read-only path, and it checks a module's range while it
/// resolves: a host calling it directly gets that refusal before the program
/// runs, where no `try` can reach it. A pass that runs *before* the program
/// and only asks what its pins bind wants [`resolve_for_reading`] instead,
/// which is the same resolve without the module language-range refusal and
/// leaves that failure to the runtime import.
///
/// Writing nothing is what a caller that is only looking needs: without this,
/// `rb lint` in a directory holding a `redblue.manifest` left a `redblue.lock`
/// beside it, which is what `cargo check` does with a `Cargo.lock` and is still
/// a write a reader of `lint` did not ask for.
pub fn resolve_without_writing(root: &Path) -> Result<Resolution> {
    resolve_in_with_mode(root, true, true, false, &[], LockfileBehavior::Ignore)
}

/// Resolves what the program in `root` depends on for a pass that only asks
/// which names an `import` binds.
///
/// This is [`resolve_without_writing`] without the *module* language-range
/// refusal. The program's own range is still checked, because that refusal is
/// the program's and is uncatchable by design; deferring it as well would make
/// this public helper a silent pass for a linter or language server that uses
/// it without the analyzer's separate pre-check. A module's range is deferred:
/// the analyzer runs before the program, so a module refusal raised here would
/// be an `Analyzer` error no `try` can catch. Leaving it to the runtime [`Pins`]
/// keeps that failure at the `import` that loads the package, where the program
/// can catch it. A pin nothing publishes is still refused here, because the
/// analyzer has no names to bind for it either way.
pub fn resolve_for_reading(root: &Path) -> Result<Resolution> {
    resolve_in_with_mode(root, true, false, false, &[], LockfileBehavior::Ignore)
}

/// Refuses a lockfile that says something other than what this resolve found.
///
/// A lockfile nobody reads is a log. Reading it back is what makes it a lock: a
/// program whose `redblue.lock` holds `MathUtils 2.0.0` was run against
/// `2.0.0`, and a `MathUtils/3.0.0/` published since then — which is what a
/// `dependency MathUtils *` resolves to — must not be handed to it in silence.
/// The world moved under the lock, so the lock is refused rather than quietly
/// rewritten by the same resolve that noticed.
///
/// The way out is named in the message: delete `redblue.lock`. That is a
/// deliberate act, and it is the right one — a program that has not been run
/// since a module was published should not change under the reader's feet
/// because a directory was added somewhere else.
///
/// No lockfile, or one that cannot be read, is nothing to disagree with; only a
/// lockfile that is there and says something different is refused. A malformed
/// one *is* a disagreement with the grammar, and [`parse_lockfile`] says so.
pub(crate) fn check_lockfile(root: &Path, resolution: &Resolution) -> Result<()> {
    check_lockfile_with_mode(root, resolution, false)
}

/// Refuses a stale lock entry for a still-present module after a removal.
///
/// A removal deliberately drops locked modules the remaining manifest no
/// longer resolves — that is what makes a broken or unpublished dependency
/// removable. Every module the remaining manifest still resolves must match
/// its old lock entry just as [`check_lockfile`] demands.
pub(crate) fn check_lockfile_remaining(root: &Path, resolution: &Resolution) -> Result<()> {
    check_lockfile_with_mode(root, resolution, true)
}

fn check_lockfile_with_mode(
    root: &Path,
    resolution: &Resolution,
    allow_removed: bool,
) -> Result<()> {
    let path = root.join(LOCKFILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(Error::Io(format!(
                "Cannot read '{}': {}",
                path.display(),
                error
            )))
        }
    };

    let locked_modules = parse_lockfile(&text)?;
    for locked in &locked_modules {
        let Some(module) = resolution.module(&locked.name) else {
            if allow_removed {
                continue;
            }
            return Err(Error::Runtime(
                format!(
                    "Cannot honour '{LOCKFILE}': module '{}' disagrees with the resolution — \
                     it is locked at {} and this manifest does not resolve it at all. The world \
                     moved under the lock; delete '{LOCKFILE}' to resolve again against what is \
                     published now",
                    locked.name, locked.version
                ),
                Span::unknown(),
            ));
        };
        if module.version != locked.version {
            return Err(Error::Runtime(
                format!(
                    "Cannot honour '{LOCKFILE}': module '{}' disagrees with the resolution — \
                     it is locked at {} and this manifest resolves it to {}. The world moved \
                     under the lock; delete '{LOCKFILE}' to resolve again against what is \
                     published now",
                    locked.name, locked.version, module.version
                ),
                Span::unknown(),
            ));
        }
        if module.path != locked.path {
            return Err(Error::Runtime(
                format!(
                    "Cannot honour '{LOCKFILE}': module '{}' disagrees with the resolution — \
                     it is locked at path '{}' and this manifest resolves it to '{}'. A lock \
                     path cannot point somewhere the manifest does not; delete '{LOCKFILE}' to \
                     resolve again",
                    locked.name, locked.path, module.path
                ),
                Span::unknown(),
            ));
        }
        // A lock that carries an address must match the module's current bytes:
        // the version is the same and the path is the same, but the code is not.
        // A lock line that omits an address the resolve can compute is refused
        // rather than re-blessed, because otherwise deleting the digest would
        // disarm the very check this lock exists for. Only when neither side has
        // an address is there nothing to verify, which is a registry that cannot
        // read module bytes at all.
        match (&locked.digest, &module.digest) {
            (Some(locked_digest), Some(actual_digest)) => {
                if locked_digest != actual_digest {
                    return Err(Error::Runtime(
                        format!(
                            "Cannot honour '{LOCKFILE}': module '{}' failed its integrity check — \
                             the lock records {locked_digest}, but the module's contents now hash \
                             to {actual_digest}. The package was modified after it was locked; \
                             delete '{LOCKFILE}' to resolve again only after confirming the change",
                            locked.name
                        ),
                        Span::unknown(),
                    ));
                }
            }
            (Some(locked_digest), None) => {
                return Err(Error::Runtime(
                    format!(
                        "Cannot honour '{LOCKFILE}': cannot verify contents of module '{}' — the \
                         lock records {locked_digest}, but the module's contents could not be read \
                         to check it. Refusing to run unverified code; delete '{LOCKFILE}' to \
                         resolve again against what is readable now",
                        locked.name
                    ),
                    Span::unknown(),
                ));
            }
            (None, Some(actual_digest)) => {
                return Err(Error::Runtime(
                    format!(
                        "Cannot honour '{LOCKFILE}': module '{}' has no content digest in the lock, \
                         so its contents cannot be verified against the address this resolve \
                         computed ({actual_digest}). A lock line stripped of its digest is not a \
                         licence to run changed bytes; delete '{LOCKFILE}' to lock the current \
                         contents",
                        locked.name
                    ),
                    Span::unknown(),
                ));
            }
            (None, None) => {}
        }
    }

    // A lock is the whole graph, not a subset of it. Deleting a `module ...`
    // line makes its module look newly added, and the rewrite that follows this
    // check would re-bless the changed bytes, so an absent line is the same
    // disagreement as an absent digest field. A lockfile with no module lines
    // at all is treated as the documented escape: deleting the lock (or leaving
    // only its header) means re-resolve against what is published now.
    if !locked_modules.is_empty() {
        let locked_names: BTreeSet<&str> = locked_modules
            .iter()
            .map(|locked| locked.name.as_str())
            .collect();
        for module in resolution.modules() {
            if !locked_names.contains(module.name.as_str()) {
                return Err(Error::Runtime(
                    format!(
                        "Cannot honour '{LOCKFILE}': module '{}' disagrees with the resolution — \
                         this manifest resolves it at {} but the lock does not record it. A lock \
                         line cannot be removed to re-bless the graph it no longer names; delete \
                         '{LOCKFILE}' to resolve again",
                        module.name, module.version
                    ),
                    Span::unknown(),
                ));
            }
        }
    }
    Ok(())
}

/// Writes the lockfile for `resolution` under `root`, if it is not already
/// there with those bytes.
///
/// The comparison is what makes "written on first resolve" true without also
/// making every run a write: a resolve that produced the same resolution leaves
/// the file's timestamp alone, so `rb` running twice in a row does not touch a
/// checkout.
///
/// A resolution with nothing in it writes nothing at all. A program that
/// depends on no module has nothing to lock, and a lockfile holding only its
/// own comment is a file that exists for no reason. A lockfile already on disk
/// is left where it is rather than deleted: emptying a manifest is a reason to
/// re-resolve, not a reason for the tool to remove a file.
fn write_lockfile(root: &Path, resolution: &Resolution) -> Result<()> {
    if resolution.modules.is_empty() {
        return Ok(());
    }
    let path = root.join(LOCKFILE);
    let bytes = resolution.lockfile();
    if fs::read_to_string(&path).ok().as_deref() == Some(bytes.as_str()) {
        return Ok(());
    }
    fs::write(&path, bytes)
        .map_err(|error| Error::Io(format!("Cannot write '{}': {}", path.display(), error)))
}

/// One program's pins, resolved once and answered to every import it has.
///
/// A resolve is a manifest read and a scan of `modules/<name>/` for each module
/// it settles. A program imports what it imports — four `import Fixture` lines,
/// one import at the top of every function of a file — so asked per import that
/// is the same work done once per import to produce one answer. The cache that
/// used to hold the first answer was keyed on nothing at all, so it answered a
/// second program in the same process from the *first* program's manifest. This
/// is neither: one resolution, held by the thing that is running the program,
/// which is the only thing that knows which program it is.
///
/// Read on first question, not on construction: a VM built for a program with no
/// `import` resolves no dependencies and writes no lockfile, which is what every
/// program written before there was a manifest must keep doing. Its own manifest
/// is still read once for the language range, because that is a fact about
/// running the program rather than about an import.
#[derive(Debug)]
pub struct Pins {
    root: PathBuf,
    /// Whether resolving this one is what writes the lockfile. A program about to
    /// be run is the resolution the lockfile records; a pass that is only looking
    /// — the analyzer, a linter, a formatter — creates nothing.
    writing: bool,
    /// Whether loading these pins also checks the program manifest's own
    /// language range. A program about to run, and a pass that knows the
    /// program lives here, check it; a tree handed in from somewhere else only
    /// resolves its imports from this directory.
    check_program_language: bool,
    /// Whether `dev-dependency` entries participate in this resolution.
    include_dev: bool,
    /// Features selected for this resolution.
    features: Vec<String>,
    /// Whether a module's declared language range is checked at its `import`.
    enforce_module_language: bool,
    loaded: bool,
    /// Whether the program manifest's own language range has been checked
    /// without resolving the pins, which is what a program with no `import`
    /// asks for.
    language_checked: bool,
    resolution: Resolution,
    failure: Option<Error>,
}

impl Pins {
    /// The pins of the manifest in `root`, for a program that is about to be run.
    pub fn for_running(root: &Path) -> Pins {
        Pins::in_dir_with(root, true, true, false, Vec::new(), true)
    }

    /// The pins of a program about to run with the named features selected.
    pub fn for_running_with_features(root: &Path, features: &[String]) -> Pins {
        Pins::in_dir_with(root, true, true, false, features.to_vec(), true)
    }

    /// The pins of a test suite in `root`: `dev-dependency` entries are
    /// resolved, and the production resolution is validated against
    /// `redblue.lock`, but no lockfile is written for the test-only graph.
    pub fn for_test(root: &Path) -> Pins {
        Pins::in_dir_with(root, false, true, true, Vec::new(), true)
    }

    /// The pins of a test suite in `root` with the named features selected.
    pub fn for_test_with_features(root: &Path, features: &[String]) -> Pins {
        Pins::in_dir_with(root, false, true, true, features.to_vec(), true)
    }

    /// The pins of the manifest in `root`, for a pass that is only looking.
    ///
    /// The same dependency answers — a pin nothing publishes is still a failure,
    /// a module needed at two versions is still a conflict — from reads only. A
    /// program's own range is checked here as well, so no caller can silently
    /// skip it. A module's declared language range is deliberately left to
    /// [`Pins::for_running`]: a pass that runs before the program cannot raise a
    /// failure the program's own `try` could catch, so the runtime path is where
    /// an out-of-range module is refused.
    pub fn for_reading(root: &Path) -> Pins {
        Pins::in_dir_with(root, false, true, false, Vec::new(), false)
    }

    /// The read-only pins a test analyzer uses: dev-dependencies are visible,
    /// the production lockfile is validated, nothing is written, and module
    /// ranges stay deferred to the runtime.
    pub fn for_test_reading(root: &Path, features: &[String]) -> Pins {
        Pins::in_dir_with(root, false, true, true, features.to_vec(), false)
    }

    /// The read-only pins of a production pass that selects `features`.
    pub fn for_reading_with_features(root: &Path, features: &[String]) -> Pins {
        Pins::in_dir_with(root, false, true, false, features.to_vec(), false)
    }

    /// The pins of the manifest in `root`, for a tree that came from somewhere
    /// other than `root`: an editor buffer, a REPL line, or a test body with no
    /// file of its own.
    ///
    /// Imports are still answered from `root`, as they always have been, but
    /// the manifest's own language range is not checked. That manifest may
    /// belong to an unrelated project, and a buffer must not be refused because
    /// of a range it never declared. A caller that knows where the program
    /// lives uses [`Pins::for_reading`] through
    /// [`crate::analyzer::analyze_in`], which checks that directory's range.
    pub(crate) fn for_analysis(root: &Path) -> Pins {
        Pins::in_dir_with(root, false, false, false, Vec::new(), false)
    }

    /// The pins of the manifest in `root`, for a program produced by a session
    /// that lives somewhere else: a REPL line or an editor buffer.
    ///
    /// A session still runs its imports — it writes the lockfile and checks a
    /// module's range at the `import` that names it — but the manifest in `root`
    /// may belong to an unrelated project, so its own language range is not the
    /// session's. That range belongs to a program found in the directory, which
    /// is [`Pins::for_running`].
    pub(crate) fn for_session(root: &Path) -> Pins {
        Pins::in_dir_with(root, true, false, false, Vec::new(), true)
    }

    /// The same mode as these pins, rooted somewhere else and not yet loaded.
    ///
    /// A fork of a VM inherits whether it is running a program found in its root
    /// or a session line, because the same manifest is read the same way.
    pub(crate) fn rebased(&self, root: &Path) -> Pins {
        Pins::in_dir_with(
            root,
            self.writing,
            self.check_program_language,
            self.include_dev,
            self.features.clone(),
            self.enforce_module_language,
        )
    }

    fn in_dir_with(
        root: &Path,
        writing: bool,
        check_program_language: bool,
        include_dev: bool,
        features: Vec<String>,
        enforce_module_language: bool,
    ) -> Pins {
        Pins {
            root: root.to_path_buf(),
            writing,
            check_program_language,
            include_dev,
            features,
            enforce_module_language,
            loaded: false,
            language_checked: false,
            resolution: Resolution::default(),
            failure: None,
        }
    }

    /// Reads the manifest and resolves its pins, remembering only a success.
    ///
    /// A failed load is retried on the next question, so pins handed to a long
    /// lived VM do not keep reporting a dependency the manifest or registry has
    /// since repaired. A successful load is answered from the cached resolution.
    fn load(&mut self) {
        if self.loaded && self.failure.is_none() {
            return;
        }
        self.loaded = true;
        self.failure = None;
        let lockfile = if self.writing {
            LockfileBehavior::Write
        } else if self.include_dev {
            LockfileBehavior::CheckProduction
        } else {
            LockfileBehavior::Ignore
        };
        let outcome = resolve_in_with_mode(
            &self.root,
            self.check_program_language,
            false,
            self.include_dev,
            &self.features,
            lockfile,
        );
        match outcome {
            Ok(resolution) => self.resolution = resolution,
            Err(error) => self.failure = Some(error),
        }
    }

    /// The directory these pins are the manifest of.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The package capability declaration of the program manifest in `root`,
    /// when that manifest declares one.
    ///
    /// Read directly rather than through `Pins::load` so asking what the
    /// program itself declared does not change what pins are resolved.
    ///
    /// A manifest that fails to parse and declares no capabilities keeps the
    /// historical behaviour: a zero-import program's parse error was already
    /// raised by `check_program_language_for`, while an import-bearing program
    /// reports it at the import so the program's own `try` can catch it. A
    /// manifest that fails to parse *and* carries a top-level capability
    /// declaration must not silently fall back to ambient authority, so its
    /// parse error is returned here and the program does not run. A manifest
    /// that cannot be read is likewise refused rather than treated as
    /// unrestricted.
    pub fn program_package(&mut self) -> Result<Option<crate::capability::PackageCapability>> {
        let manifest = match manifest_in(&self.root) {
            Ok(Some(manifest)) => manifest,
            Ok(None) => return Ok(None),
            Err(error) => {
                let text = match fs::read_to_string(self.root.join(MANIFEST_FILE)) {
                    Ok(text) => text,
                    Err(_) => return Err(error),
                };
                if manifest_declares_capabilities(&text) {
                    return Err(error);
                }
                return Ok(None);
            }
        };
        let Some(allowed) = manifest.capabilities else {
            return Ok(None);
        };
        Ok(Some(crate::capability::PackageCapability {
            package: manifest.name.unwrap_or_else(|| "this program".to_string()),
            allowed,
        }))
    }

    /// The package capability declaration for a `module name ... end`
    /// declaration, when `name` is also a manifest dependency whose resolved
    /// module publishes a manifest with a capability declaration.
    ///
    /// A declared module is not loaded from the registry, so an unrelated
    /// dependency graph must not be resolved just because the program wrote a
    /// module declaration. Only a name the program actually depends on can have
    /// a module manifest to consult.
    pub fn declared_module_package(
        &mut self,
        name: &str,
    ) -> Result<Option<crate::capability::PackageCapability>> {
        let manifest = match manifest_in(&self.root) {
            Ok(Some(manifest)) => manifest,
            _ => return Ok(None),
        };
        if !manifest
            .dependencies
            .iter()
            .any(|dependency| dependency.name == name)
        {
            return Ok(None);
        }
        self.module_package(name)
    }

    /// The package capability declaration of the module `name`, when the
    /// resolution brought a module manifest that declares one.
    pub fn module_package(
        &mut self,
        name: &str,
    ) -> Result<Option<crate::capability::PackageCapability>> {
        self.load();
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        let Some(manifest) = self
            .resolution
            .module(name)
            .and_then(|module| module.manifest.as_ref())
        else {
            return Ok(None);
        };
        let Some(allowed) = manifest.capabilities.clone() else {
            return Ok(None);
        };
        Ok(Some(crate::capability::PackageCapability {
            package: manifest.name.clone().unwrap_or_else(|| name.to_string()),
            allowed,
        }))
    }

    /// Why the manifest cannot be resolved, or `None` when it can — and `None`
    /// when there is no manifest at all, which is not a failure.
    ///
    /// A whole program is answerable from one manifest, so this asks about the
    /// manifest rather than about one module: a conflict between two modules is
    /// raised whichever module is asked about, which is what makes it usable by a
    /// walk that only wants to know whether to carry on.
    ///
    /// The *message*, with no `RuntimeError:` label in front of it. The caller is
    /// the analyzer, which reports this as an `Analyzer` error at the `import`
    /// that found it — handing it `Error::to_string` produced `AnalyzerError:
    /// RuntimeError: Cannot resolve …` for one failure, two labels and a name the
    /// user never typed. The manifest's own location stays in the message, where
    /// it belongs: the caret an `Error`'s span draws is drawn against the
    /// *program*, so a manifest line carried as a span would put `report.rb:3:1`
    /// under a line of the program that is not line 3 of the manifest. See
    /// [`Manifest::parse`].
    pub fn failure(&mut self) -> Option<String> {
        self.load();
        self.failure
            .as_ref()
            .map(|error| error.message().to_string())
    }

    /// Everything this program resolved to, or nothing when it could not be
    /// resolved — ask [`Pins::failure`] for why.
    pub fn resolution(&mut self) -> &Resolution {
        self.load();
        &self.resolution
    }

    /// The file the module `name` is pinned to, or `None` when nothing depends
    /// on it.
    ///
    /// `Err` is a manifest this program cannot be resolved from, and is passed
    /// on rather than swallowed: a pin nothing publishes must not turn into an
    /// import of whichever file happens to be at `modules/<name>.rb`.
    ///
    /// The module's own language range is checked here, when the import names
    /// it, rather than while the graph was resolved. That is what makes the
    /// refusal the import's own: a `try` around this import can catch it, and a
    /// healthy earlier import is unaffected by a later module's range.
    pub fn module(&mut self, name: &str) -> Result<Option<String>> {
        self.load();
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        let Some(module) = self.resolution.module(name) else {
            return Ok(None);
        };
        // A read-only pass runs before the program, where its own `try` cannot
        // catch a module refusal, so it binds names without enforcing a
        // module's range. The runtime pins check it here, at the import that
        // names the module.
        if self.enforce_module_language {
            if let Some(manifest) = &module.manifest {
                check_language_support(
                    manifest,
                    &module.name,
                    manifest.version.as_ref().or(Some(&module.version)),
                    None,
                )?;
            }
        }
        let project_file_exists = self.root.join(&module.path).is_file();
        if !project_file_exists {
            if let Some(digest) = module.digest.as_deref() {
                if let Some(cached) = cached_module_path(&self.root, digest, &module.name) {
                    return Ok(Some(cached));
                }
            }
        }
        Ok(Some(module.path.clone()))
    }

    /// Refuses the program's own manifest when its language range excludes this
    /// language version, without resolving its dependencies or writing a
    /// lockfile.
    ///
    /// The VM asks this before the first statement of every run, so an
    /// out-of-range program cannot execute any of its side effects first. A
    /// module's own range stays deferred to the `import` that loads it, where
    /// the program's `try` can catch that refusal.
    ///
    /// A successful check is the only thing that marks the question answered. A
    /// manifest that cannot be read is not a pass: the next call asks again, so
    /// a reused VM cannot turn a broken manifest into a silent success. A
    /// read-only load enforces the program's range too (see
    /// [`resolve_for_reading`]), but it does not mark this question answered:
    /// its failure is kept for [`Pins::failure`], and this check must still be
    /// able to answer after the manifest is repaired.
    ///
    /// This asks the strict question: a full-parse failure is reported here.
    /// A running program with an `import` uses `Pins::check_program_language_for`
    /// instead, so the parse error stays at the import that can surface it.
    /// Pins that do not own the program's range — `Pins::for_analysis` and
    /// `Pins::for_session` — answer `Ok`.
    pub fn check_program_language(&mut self) -> Result<()> {
        self.check_program_language_with(true)
    }

    /// [`Pins::check_program_language`] for a program that may have an `import`.
    ///
    /// An import-bearing program reports a malformed manifest at the import
    /// that found it, where a `try` can catch the refusal, so this does not
    /// report the saved full-parse error before the program runs. A
    /// zero-import program has no such import, so it reports the parse error
    /// here, exactly as [`Pins::check_program_language`] does.
    pub(crate) fn check_program_language_for(&mut self, program_has_import: bool) -> Result<()> {
        self.check_program_language_with(!program_has_import)
    }

    fn check_program_language_with(&mut self, report_unparseable: bool) -> Result<()> {
        if !self.check_program_language || self.language_checked {
            return Ok(());
        }
        check_program_language_in(&self.root, report_unparseable)?;
        self.language_checked = true;
        Ok(())
    }
}

/// The path the module `name` is pinned to by the manifest in the working
/// directory, or `None` when nothing depends on it.
///
/// One [`Pins`] against the working directory, asked once. A caller running a
/// whole program holds one [`Pins`] for it instead; this is for a caller with a
/// single question and no run of its own to hang them on.
///
/// This is the *resolving* path and it writes the lockfile, because it is called
/// by a loader — a program is about to be run, and running it is the resolution
/// that the lockfile records. A pass that only asks what the pins bind uses
/// [`resolve_for_reading`] instead, which creates nothing and leaves the
/// language-range refusal to the runtime import; see
/// [`crate::analyzer::analyze_in`], which reads once per program and hands its
/// pins to every import rather than resolving per import.
pub fn pinned_module_path(name: &str) -> Result<Option<String>> {
    pinned_module_path_in(Path::new("."), name)
}

/// The path the module `name` under `root` is pinned to, or `None` when nothing
/// depends on it.
///
/// `root` is its own parameter so that a caller holding a program from somewhere
/// other than the working directory resolves against the manifest that program
/// was found beside rather than against whichever directory the host happens to
/// be in.
pub fn pinned_module_path_in(root: &Path, name: &str) -> Result<Option<String>> {
    Pins::for_running(root).module(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A registry that knows where a module lives but cannot hand back its
    /// bytes: the fail-closed case for a lock that records a digest.
    struct NoBytes;

    impl Registry for NoBytes {
        fn versions(&self, _name: &str) -> Vec<Version> {
            vec![Version::parse("1.0.0").expect("a fixture version")]
        }

        fn module_path(&self, name: &str, version: &Version) -> Option<String> {
            Some(format!("modules/{name}/{version}/{name}.rb"))
        }

        fn module_manifest(&self, _name: &str, _version: &Version) -> Option<String> {
            None
        }
    }

    #[test]
    fn a_lock_digest_that_cannot_be_verified_is_refused() {
        let manifest = parse_manifest("name report\nversion 0.1.0\ndependency Fixture =1.0.0\n")
            .expect("the fixture manifest parses");
        let resolution = resolve(&manifest, &NoBytes).expect("the fixture resolves");
        assert!(
            resolution
                .module("Fixture")
                .expect("Fixture should resolve")
                .digest
                .is_none(),
            "this registry has no bytes to address"
        );

        let dir =
            std::env::temp_dir().join(format!("rb-manifest-unverifiable-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("the scratch directory is creatable");
        let recorded = format!("sha256:{}", "0".repeat(64));
        fs::write(
            dir.join(LOCKFILE),
            format!("module Fixture 1.0.0 modules/Fixture/1.0.0/Fixture.rb {recorded}\n"),
        )
        .expect("the lockfile is writable");

        let error = check_lockfile(&dir, &resolution)
            .expect_err("a lock digest with no readable bytes is not honoured");
        assert!(
            error.message().contains("could not be read"),
            "the refusal says the contents could not be read, got: {}",
            error.message()
        );
        assert!(
            error.message().contains("Fixture"),
            "the refusal names the module, got: {}",
            error.message()
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_lockfile_path_is_refused_as_missing_not_escaping() {
        let message = check_locked_path("", "Fixture", 1)
            .expect_err("an empty path names no file")
            .message()
            .to_string();
        assert!(
            message.contains("names no path"),
            "the empty path has its own diagnosis, got: {message}"
        );
        assert!(
            !message.contains("escapes the registry root"),
            "an empty path is not reported as escaping, got: {message}"
        );
    }
}
