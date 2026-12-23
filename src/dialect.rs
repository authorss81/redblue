//! Keyword dialect projection: one AST, many surface languages.
//!
//! The parser reads exactly one grammar, because every dialect word is mapped
//! back to its canonical English keyword before the parser ever sees it. What
//! changes is only the spelling the formatter writes, which is why a program can
//! be projected into Spanish, French, Chinese, Japanese or Hindi and read back
//! into byte-identical bytecode.
//!
//! Two directions, one table:
//!
//! - [`project`] rewrites the keyword tokens of canonical text into `dialect`,
//!   leaving every string literal, number, comment and symbol byte-for-byte
//!   untouched.
//! - [`keyword`] is the reverse lookup the lexer uses, so
//!   [`crate::lexer::Lexer::tokenize_in`] reads dialect source as the canonical
//!   token kinds.
//!
//! Canonical English always wins in the lexer: a dialect may not re-spell a
//! word the language already treats as a keyword, and a dialect word is never
//! recognised in a canonical program.

use crate::formatter::{FormatStyle, Formatter};
use crate::lexer::{Lexer, Token, TokenKind, KEYWORDS};
use crate::parser::Parser;

/// The surface keyword language a program is written in or projected to.
///
/// The AST and the bytecode are the same for all of them; only the spelling of
/// keywords differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dialect {
    /// Canonical plain English — the language's own spelling.
    #[default]
    English,
    Spanish,
    French,
    Chinese,
    Japanese,
    Hindi,
}

impl Dialect {
    /// Every variant paired with the `--to`/`--from` spelling that names it, in
    /// the order diagnostics and help text list them. [`Dialect::ACCEPTED`],
    /// [`Dialect::parse`], [`Dialect::name`] and [`Dialect::index`] all read
    /// this one table, so a new dialect is one row and not four edits.
    const NAMES: [(Dialect, &'static str); 6] = [
        (Dialect::English, "english"),
        (Dialect::Spanish, "spanish"),
        (Dialect::French, "french"),
        (Dialect::Chinese, "chinese"),
        (Dialect::Japanese, "japanese"),
        (Dialect::Hindi, "hindi"),
    ];

    /// Every `--to`/`--from` spelling [`Dialect::parse`] accepts, in the order
    /// diagnostics and help text list them.
    pub const ACCEPTED: [&'static str; 6] = accepted_names();

    /// The accepted spellings separated by `|`, for usage text.
    pub fn accepted_alternatives() -> String {
        Self::ACCEPTED.join("|")
    }

    /// The accepted spellings separated by `, `, for diagnostics.
    pub fn accepted_spellings() -> String {
        Self::ACCEPTED.join(", ")
    }

    /// Parses a `--to=`/`--from=` value, case-insensitively.
    pub fn parse(value: &str) -> Option<Self> {
        Self::NAMES
            .iter()
            .find(|(_, name)| name.eq_ignore_ascii_case(value))
            .map(|(dialect, _)| *dialect)
    }

    /// The canonical lowercase name printed in diagnostics and help.
    pub fn name(self) -> &'static str {
        Self::NAMES[self.index()].1
    }

    /// This dialect's position in [`Dialect::ACCEPTED`].
    fn index(self) -> usize {
        Self::NAMES
            .iter()
            .position(|(dialect, _)| *dialect == self)
            .expect("Dialect::NAMES must list every Dialect variant exactly once")
    }

    /// This dialect's column in [`DIALECT_WORDS`], or `None` for canonical
    /// English, which is spelled by [`KEYWORDS`] itself.
    fn column(self) -> Option<usize> {
        match self {
            Self::English => None,
            _ => Some(self.index() - 1),
        }
    }
}

/// The spelling column of [`Dialect::NAMES`], as the public table
/// [`Dialect::ACCEPTED`].
const fn accepted_names() -> [&'static str; 6] {
    let mut names = [""; 6];
    let mut index = 0;
    while index < Dialect::NAMES.len() {
        names[index] = Dialect::NAMES[index].1;
        index += 1;
    }
    names
}

/// Every keyword the dialect projection translates, with its spelling in each
/// non-English dialect, in [`Dialect`] order after English:
/// `[Spanish, French, Chinese, Japanese, Hindi]`.
///
/// A word belongs here only while it is in [`KEYWORDS`]: the projection is a
/// re-spelling of the language's own keywords, not a second vocabulary.
const DIALECT_WORDS: &[(&str, [&str; 5])] = &[
    ("set", ["establecer", "definir", "设置", "設定", "सेट"]),
    (
        "constant",
        ["constante", "constante", "常量", "定数", "नियत"],
    ),
    ("to", ["a", "a", "到", "へ", "को"]),
    ("is", ["es", "est", "是", "は", "है"]),
    ("if", ["si", "si", "如果", "もし", "अगर"]),
    ("then", ["entonces", "alors", "那么", "ならば", "तो"]),
    ("else", ["sino", "sinon", "否则", "そうでなければ", "वरना"]),
    ("end", ["fin", "fin", "结束", "終了", "समापन"]),
    ("unless", ["salvo", "sauf", "除非", "でない限り", "जबतकनही"]),
    ("for", ["para", "pour", "对于", "に対して", "केलिए"]),
    ("each", ["cada", "chaque", "每个", "各", "हर"]),
    ("in", ["en", "dans", "在", "で", "मे"]),
    ("from", ["desde", "depuis", "从", "から", "से"]),
    ("times", ["veces", "fois", "次", "回", "बार"]),
    ("while", ["mientras", "tantque", "当", "間", "जबकि"]),
    (
        "repeat",
        ["repetir", "repeter", "重复", "繰り返す", "दोहराओ"],
    ),
    ("until", ["hasta", "jusqua", "直到", "まで", "तक"]),
    ("break", ["romper", "casser", "中断", "中断", "तोडो"]),
    ("skip", ["saltar", "sauter", "跳过", "スキップ", "छोडो"]),
    ("return", ["devolver", "retourner", "返回", "戻す", "लौटाओ"]),
    ("give", ["dar", "donner", "给", "与える", "दो"]),
    ("back", ["atras", "arriere", "回", "返す", "वापस"]),
    (
        "might",
        ["podria", "pourrait", "可能", "かもしれない", "शायद"],
    ),
    ("fail", ["fallar", "echouer", "失败", "失敗", "असफल"]),
    ("say", ["decir", "dire", "说", "言う", "कहो"]),
    ("print", ["imprimir", "imprimer", "打印", "印刷", "छापो"]),
    ("try", ["intentar", "essayer", "尝试", "試す", "कोशिश"]),
    (
        "catch",
        ["capturar", "attraper", "捕获", "捕まえる", "पकडो"],
    ),
    (
        "finally",
        ["finalmente", "finalement", "最后", "最後", "आखिर"],
    ),
    ("and", ["y", "et", "和", "かつ", "और"]),
    ("or", ["o", "ou", "或", "または", "या"]),
    ("not", ["ni", "non", "不", "否定", "नही"]),
    ("mod", ["resto", "reste", "取模", "剰余", "मॉड"]),
    ("yes", ["verdadero", "vrai", "真", "真", "सच"]),
    ("no", ["falso", "faux", "假", "偽", "झूठ"]),
    ("nothing", ["nada", "rien", "无", "無", "खाली"]),
    ("module", ["modulo", "module", "模块", "モジュール", "माडुल"]),
    (
        "import",
        ["importar", "importer", "导入", "インポート", "लाओ"],
    ),
    (
        "export",
        ["exportar", "exporter", "导出", "エクスポート", "भेजो"],
    ),
    ("public", ["publico", "public", "公开", "公開", "सार्वजनिक"]),
    ("private", ["privado", "prive", "私有", "非公開", "निजी"]),
    ("as", ["como", "comme", "作为", "として", "रूपमे"]),
    ("test", ["prueba", "essai", "测试", "テスト", "परख"]),
    ("expect", ["esperar", "attendre", "期望", "期待", "आशा"]),
    ("object", ["objeto", "objet", "对象", "オブジェクト", "चीज"]),
    ("has", ["tiene", "possede", "拥有", "持つ", "रखता"]),
    ("can", ["puede", "peut", "能", "できる", "सकता"]),
    ("this", ["esto", "ceci", "这个", "これ", "यह"]),
    ("extends", ["extiende", "etend", "继承", "継承", "फैलाव"]),
];

/// The word `dialect` spells the canonical keyword `canonical` with.
///
/// `None` for canonical English (it spells itself), and for a word that is not
/// a keyword at all — a variable named `count` has no dialect spelling.
pub fn word(canonical: &str, dialect: Dialect) -> Option<&'static str> {
    let column = dialect.column()?;
    DIALECT_WORDS
        .iter()
        .find(|(word, _)| *word == canonical)
        .map(|(_, words)| words[column])
}

/// The canonical keyword and token kind `ident` names in `dialect`, if any.
///
/// This is the lexer's reverse lookup: `si` in Spanish is [`TokenKind::If`],
/// and the canonical word comes back with it so the parser, diagnostics and the
/// formatter all see the one keyword.
pub fn keyword(ident: &str, dialect: Dialect) -> Option<(&'static str, TokenKind)> {
    let column = dialect.column()?;
    let (canonical, _) = DIALECT_WORDS
        .iter()
        .find(|(_, words)| words[column] == ident)?;
    let kind = KEYWORDS
        .iter()
        .find(|(word, _)| word == canonical)
        .map(|(_, kind)| kind.clone())?;
    Some((canonical, kind))
}

/// Formats `source` written in `from` and projects the result into `to`.
///
/// The parse is dialect-aware, so `from` may name the dialect the source was
/// written in; the output is canonical formatting re-spelled in `to`. Both
/// directions go through the one AST, which is what makes the projection
/// lossless.
pub fn translate(
    source: &str,
    from: Dialect,
    to: Dialect,
    style: FormatStyle,
) -> Result<String, String> {
    let canonical = Formatter::with_style(style)
        .with_input_dialect(from)
        .format(source)?;
    project(&canonical, to)
}

/// Rewrites the keyword tokens of canonical `text` into `dialect`.
///
/// Only tokens the lexer read from the keyword table are replaced, and only at
/// the exact span they occupy, so text literals containing a translated word,
/// comments, numbers and every symbol are untouched. English is the identity
/// projection.
pub fn project(text: &str, dialect: Dialect) -> Result<String, String> {
    if dialect == Dialect::English {
        return Ok(text.to_string());
    }

    let tokens = Lexer::tokenize(text).map_err(|e| format!("Lexer error: {}", e))?;

    // A dialect word the program already uses as a name would read back as a
    // keyword, so that projection is not lossless: refuse it rather than
    // rewrite a variable into a keyword and change what the program means.
    for token in &tokens {
        if let TokenKind::Identifier(name) = &token.kind {
            if let Some((canonical, _)) = keyword(name, dialect) {
                return Err(format!(
                    "Cannot project to {}: the identifier '{}' at line {} column {} is the {} spelling of the keyword '{}'",
                    dialect.name(),
                    name,
                    token.line,
                    token.column,
                    dialect.name(),
                    canonical
                ));
            }
        }
    }

    let mut positions = SourceCursor::new(text);
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0usize;

    for token in &tokens {
        let Some(canonical) = token.word else {
            continue;
        };
        let Some(replacement) = word(canonical, dialect) else {
            return Err(format!(
                "Cannot project to {}: the keyword '{}' at line {} column {} has no spelling in the dialect table",
                dialect.name(),
                canonical,
                token.line,
                token.column
            ));
        };
        let start = positions.offset_at(token.line, token.column);
        let end = positions.offset_at(token.end_line, token.end_column);
        let (Some(start), Some(end)) = (start, end) else {
            return Err(format!(
                "Cannot project to {}: the keyword '{}' at line {} column {} has no position in the formatted text",
                dialect.name(),
                canonical,
                token.line,
                token.column
            ));
        };
        if end <= start || start < cursor {
            return Err(format!(
                "Cannot project to {}: the keyword '{}' at line {} column {} has an inconsistent span",
                dialect.name(),
                canonical,
                token.line,
                token.column
            ));
        }
        output.push_str(&text[cursor..start]);
        output.push_str(replacement);
        cursor = end;
    }

    output.push_str(&text[cursor..]);
    Ok(output)
}

/// Whether `kind` opens a statement or declaration — the keywords whose
/// dialect spelling only appears in a program actually written in that dialect.
///
/// A keyword that is a complete expression on its own (`this`, `yes`, `no`,
/// `nothing`) is not evidence: `esto + 1` and `esto.nombre` are canonical
/// English programs naming a variable `esto`, and reading `esto` as the Spanish
/// `this` would rewrite the name into a self-reference. A lone `nada` is the
/// same shape for `nothing`.
fn opens_statement(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Set
            | TokenKind::Constant
            | TokenKind::If
            | TokenKind::Unless
            | TokenKind::For
            | TokenKind::While
            | TokenKind::Repeat
            | TokenKind::Return
            | TokenKind::Break
            | TokenKind::Skip
            | TokenKind::Say
            | TokenKind::Print
            | TokenKind::Try
            | TokenKind::Import
            | TokenKind::Export
            | TokenKind::Public
            | TokenKind::Private
            | TokenKind::Module
            | TokenKind::Object
            | TokenKind::Test
            | TokenKind::Expect
    )
}

/// A dialect candidate: its parsed keyword tokens and the evidence that the
/// source was written in it.
struct Candidate {
    keywords: usize,
    own_spellings: usize,
    dialect: Dialect,
    tokens: Vec<Token>,
}

impl Candidate {
    fn order(a: &Self, b: &Self) -> std::cmp::Ordering {
        b.keywords
            .cmp(&a.keywords)
            .then_with(|| b.own_spellings.cmp(&a.own_spellings))
            .then_with(|| a.dialect.index().cmp(&b.dialect.index()))
    }
}

/// The dialect `source` is written in, or `None` when no dialect parses it.
///
/// A candidate must contain at least one keyword spelled the dialect's own way
/// — canonical English keywords are valid in every dialect, so the French
/// program `module Foo ... fin` has a canonical `module` token and is still
/// French. A statement-opening keyword spelled differently from canonical is
/// strong evidence when it is not followed by `(`, which is how a canonical
/// English call such as `decir(1)` is kept English. Strong candidates are
/// tried before English because the statement grammar reads Spanish as a run
/// of bare identifiers, so English parsing alone cannot tell them apart.
///
/// Weak evidence (only non-opening spellings such as `fin`, or an opening
/// spelling followed by `(`) is accepted only when English does not parse.
/// That keeps canonical English names such as `nada`, `esto + 1` and
/// `decir(1)` untouched while still detecting a French module that ends in
/// `fin`. Among candidates the one recognising the most keywords wins, then
/// the one whose own spellings appear most often; ties go to the earlier
/// dialect in [`Dialect::ACCEPTED`], making the answer deterministic.
pub fn detect(source: &str) -> Option<Dialect> {
    let english = Lexer::tokenize_in(source, Dialect::English).ok();

    let mut strong: Vec<Candidate> = Vec::new();
    let mut weak: Vec<Candidate> = Vec::new();

    for dialect in [
        Dialect::Spanish,
        Dialect::French,
        Dialect::Chinese,
        Dialect::Japanese,
        Dialect::Hindi,
    ] {
        let Ok(tokens) = Lexer::tokenize_in(source, dialect) else {
            continue;
        };
        let mut positions = SourceCursor::new(source);
        let mut keywords = 0usize;
        let mut own_spellings = 0usize;
        let mut dialect_specific = false;
        let mut opens_distinctive = false;
        for (position, token) in tokens.iter().enumerate() {
            let Some(canonical) = token.word else {
                continue;
            };
            keywords += 1;
            let start = positions.offset_at(token.line, token.column);
            let end = positions.offset_at(token.end_line, token.end_column);
            let spelling = start
                .zip(end)
                .and_then(|(start, end)| source.get(start..end));
            if spelling == word(canonical, dialect) {
                own_spellings += 1;
            }
            if spelling == Some(canonical) {
                continue;
            }
            dialect_specific = true;
            if !opens_statement(&token.kind) {
                continue;
            }
            let followed_by_paren = matches!(
                tokens.get(position + 1).map(|next| &next.kind),
                Some(TokenKind::LeftParen)
            );
            if !followed_by_paren {
                opens_distinctive = true;
            }
        }
        if !dialect_specific {
            continue;
        }
        let candidate = Candidate {
            keywords,
            own_spellings,
            dialect,
            tokens,
        };
        if opens_distinctive {
            strong.push(candidate);
        } else {
            weak.push(candidate);
        }
    }

    strong.sort_by(Candidate::order);
    for candidate in strong {
        if Parser::new(candidate.tokens).parse().is_ok() {
            return Some(candidate.dialect);
        }
    }

    // Reuse the English lex already done above so English is not tokenized a
    // second time.
    if let Some(tokens) = english {
        if Parser::new(tokens).parse().is_ok() {
            return Some(Dialect::English);
        }
    }

    weak.sort_by(Candidate::order);
    for candidate in weak {
        if Parser::new(candidate.tokens).parse().is_ok() {
            return Some(candidate.dialect);
        }
    }
    None
}

/// A forward-only cursor turning the 1-based `(line, column)` positions the
/// lexer reports into byte offsets in one linear pass.
///
/// Tokens arrive in source order, so each lookup moves forward from the
/// previous one and every character of `text` is consumed at most once. The
/// column arithmetic mirrors `Lexer::advance` exactly, including the lone `\r`
/// that ends a line and the `\r` of a CRLF pair that does not.
struct SourceCursor<'a> {
    text: &'a str,
    offset: usize,
    line: usize,
    column: usize,
}

impl<'a> SourceCursor<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            offset: 0,
            line: 1,
            column: 1,
        }
    }

    /// The byte offset of the character at 1-based `(line, column)`, or `None`
    /// when that position does not exist in `text`.
    fn offset_at(&mut self, line: usize, column: usize) -> Option<usize> {
        if line == 0 || column == 0 {
            return None;
        }
        if (line, column) < (self.line, self.column) {
            self.offset = 0;
            self.line = 1;
            self.column = 1;
        }
        while (self.line, self.column) != (line, column) {
            if self.line > line || (self.line == line && self.column > column) {
                return None;
            }
            let c = self.text.get(self.offset..)?.chars().next()?;
            let next_offset = self.offset + c.len_utf8();
            let next = self
                .text
                .get(next_offset..)
                .and_then(|rest| rest.chars().next());
            if c == '\n' || (c == '\r' && next != Some('\n')) {
                self.line += 1;
                self.column = 1;
            } else {
                self.column += 1;
            }
            self.offset = next_offset;
        }
        Some(self.offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NON_ENGLISH: [Dialect; 5] = [
        Dialect::Spanish,
        Dialect::French,
        Dialect::Chinese,
        Dialect::Japanese,
        Dialect::Hindi,
    ];

    #[test]
    fn edge_every_keyword_has_a_spelling_in_every_dialect() {
        // `project` fails on a keyword token it cannot re-spell, so a keyword
        // added to `KEYWORDS` without a matching `DIALECT_WORDS` row must fail
        // here rather than silently stop the projection from being lossless.
        for dialect in NON_ENGLISH {
            for (canonical, _) in KEYWORDS {
                assert!(
                    word(canonical, dialect).is_some(),
                    "'{canonical}' has no {} spelling in DIALECT_WORDS",
                    dialect.name()
                );
            }
        }
    }

    #[test]
    fn edge_every_dialect_is_named_once_and_parses_back_to_itself() {
        assert_eq!(Dialect::NAMES.len(), Dialect::ACCEPTED.len());
        for (position, (dialect, name)) in Dialect::NAMES.iter().enumerate() {
            assert_eq!(Dialect::ACCEPTED[position], *name);
            assert_eq!(Dialect::parse(name), Some(*dialect));
            assert_eq!(dialect.name(), *name);
            assert_eq!(dialect.index(), position);
            assert_eq!(
                Dialect::NAMES.iter().filter(|(d, _)| d == dialect).count(),
                1,
                "'{name}' is listed more than once"
            );
        }
    }
}
