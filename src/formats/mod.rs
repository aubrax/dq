//! The format registry: one module per format, one `mod` line and one entry
//! in [`formats`].
//!
//! Adding a format means writing its module (its [`Format`] implementation,
//! its `render` projection and its option capabilities), adding the `mod` line
//! and appending one reference to the `FORMATS` array; nothing else in the
//! crate changes.
//!
//! # The `Format` seam
//!
//! A format exposes its identity (`name`, `aliases`, `extensions`), detection
//! (`sniff`), the option groups it accepts ([`Format::options`] returning
//! [`OptionSupport`]), parsing (`parse` with the shared [`Options`] /
//! [`ParseOpts`]) and rendering (`render`). `render` accepts a tree from any
//! source format: a native tree (`doc.fmt == self.name()`) renders directly,
//! and a foreign tree is projected into the target's own shape per the table
//! below, with the projection rules living in the format's own module.
//! `dq convert` parses with the source format and calls the target's `render`;
//! there is no target-name dispatch. Detection is a ranked candidate list
//! ([`detect_all`]): an extension match stays first, otherwise sniff matches
//! are ordered strongest first, and the CLI tries them until one parses.
//!
//! # Conversion projections (`dq convert --to`)
//!
//! Conversion reads the generic tree, so the rules below are about node kinds,
//! not about the source format. `Root` means the synthetic document node.
//!
//! | node | json | yaml | toml | xml | html | csv | ini |
//! |------|------|------|------|-----|------|-----|-----|
//! | `Root`, exactly one child | that child | that child | that child if a `Map` | children inside `--root`; an `Elem` projection directly | doctype + `html/head/body`; an `html` `Elem` projection replaces it | that child if a `Seq` | that child if a `Map` |
//! | `Root`, children are pairs | object | mapping | table | elements under `--root` | elements under `--root` | error | mapping |
//! | `Root`, other | array | sequence | error (not a table) | children under `--root` | as xml | error (not a sequence) | error (not a map) |
//! | `Map` | object, order and duplicate keys kept | mapping | table | one element per key | one element per key | error (unless a row) | section only one level deep |
//! | `Seq` | array | sequence | array; `Seq` of `Map` is an array of tables | repeated elements named after the parent key, `<item>` at the root | as xml | a row when the root is a `Seq` of `Seq` | error |
//! | `Pair` | member | entry | entry | key becomes the element name | as xml | field when inside a row `Map` | key/value entry |
//! | `Scalar` | literal by `Lit` | literal by `Lit` | literal by `Lit` | text content | text content | cell text | value |
//! | `Elem` | `{"tag":…,"attrs":{…},"children":[…]}` | same shape as JSON | error | renders as itself | renders as itself (void-aware) | error | error |
//! | `Raw` | decoded text as a JSON string | decoded text as a YAML string | date/time source only; other raw tokens error | decoded text as escaped text; verbatim only xml→xml | decoded text as escaped text; verbatim only html→html | decoded text as cell text | decoded text as value |
//! | `Comment` | dropped | kept between block items | error | kept | kept | error | kept |
//!
//! A target that genuinely cannot express a node returns a `RenderError`
//! (exit 2) naming the node kind and its `a.b[2]` key path.
//!
//! `Raw` text is emitted verbatim only when the source and target formats are
//! the same. Across formats the token's decoded text (CDATA markers removed;
//! HTML raw text and TOML date-times already hold text) is projected as escaped
//! text for the target, or the conversion returns a `RenderError` (exit 2) when
//! the target cannot represent it.
//!
//! Choices kept stable for goldens:
//!
//! * A root with exactly one child projects as that child, so `json` to `json`
//!   is the identity; a root with several children is an array.
//! * A `Map` with exactly the `tag`/`attrs`/`children` keys is recognised as
//!   the inverse of the `Elem` projection and rebuilt as an element. This is
//!   what makes JSON to XML/HTML and back stable. Such an element is emitted
//!   directly for XML (no extra `--root` wrapper); when its tag is `html` it
//!   replaces the synthesized HTML document element.
//! * XML otherwise wraps its content in `--root` (default `root`).
//! * HTML otherwise emits
//!   `<!doctype html><html><head></head><body>…</body></html>`, with a
//!   `--root` element wrapping the body content.
//! * An XML/HTML key is used as an element name only when it matches
//!   `[A-Za-z_][A-Za-z0-9._-]*`; otherwise it becomes `<entry name="key">`.
//!   Sequence items are named after the parent key, or `<item>` at the root.
//! * An HTML void element name (`br`, `img`, `meta`, …) with content becomes
//!   `<entry name="key">` instead, because a void element cannot hold it.
//! * An empty sequence emits one empty element so the key is not lost.

pub mod convert;
pub mod csv;
pub mod html;
pub mod ini;
pub mod json;
pub mod lexer;
mod project;
pub mod toml;
pub mod xml;
pub mod yaml;

use std::path::Path;

use crate::core::doc::{Doc, NodeId, TokKind};
use crate::core::error::{ParseError, RenderError};
use crate::core::sink::Sink;
use crate::render::RenderOpts;

/// How strongly a format recognises the head of a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sniff {
    pub confidence: u8,
}

impl Sniff {
    pub const NONE: Sniff = Sniff { confidence: 0 };
    pub const WEAK: Sniff = Sniff { confidence: 1 };
    pub const LIKELY: Sniff = Sniff { confidence: 2 };

    pub fn is_match(self) -> bool {
        self.confidence > 0
    }
}

impl Default for Sniff {
    fn default() -> Self {
        Self::NONE
    }
}

/// Format knobs shared by parsing and rendering.
///
/// Most formats ignore both fields. CSV/TSV reads [`Options::delim`] as the
/// field separator on input and writes it on output (`None` means the format
/// default, a comma) and [`Options::no_header`] to treat the first row as data
/// instead of a header row and suppress the header when writing. The command
/// line exposes them as `--delim C` and `--no-header`; [`crate::render::RenderOpts`]
/// carries the same type for rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Field separator for CSV/TSV; `None` uses the format default.
    pub delim: Option<u8>,
    /// Treat the first CSV/TSV row as data instead of a header.
    pub no_header: bool,
}

/// The parser-option type named by the [`Format`] trait. Formats that need no
/// options keep the name they have always used.
pub type ParseOpts = Options;

/// Which command-line option groups a format understands, as a trait
/// capability instead of name checks in the CLI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OptionSupport {
    /// `--delim C` selects the field separator (CSV/TSV).
    pub delim: bool,
    /// `--no-header` suppresses or skips the header row (CSV/TSV).
    pub no_header: bool,
    /// `--root NAME` names the markup wrapper element (XML/HTML).
    pub root: bool,
}

/// One document format.
pub trait Format: Send + Sync {
    /// Canonical name, as accepted by `--from`.
    fn name(&self) -> &'static str;

    /// Other names `--from` accepts.
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }

    /// File extensions without the dot, lower case.
    fn extensions(&self) -> &'static [&'static str] {
        &[]
    }

    /// Guess from the first bytes of a document.
    fn sniff(&self, head: &[u8]) -> Sniff;

    /// Option groups this format accepts; none by default.
    fn options(&self) -> OptionSupport {
        OptionSupport::default()
    }

    fn parse(&self, src: &str, opts: &ParseOpts) -> Result<Doc, ParseError>;

    /// Render a document tree in this format. The tree may come from any
    /// source format; foreign trees are projected per the module table.
    fn render(&self, doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError>;

    /// Token class of a node, for colouring and diagnostics.
    fn tok(&self, doc: &Doc, id: NodeId) -> TokKind {
        TokKind::from_node(doc, id)
    }
}

static JSON: json::Json = json::Json;
static XML: xml::Xml = xml::Xml;
static HTML: html::Html = html::Html;
static TOML: toml::Toml = toml::Toml;
static YAML: yaml::Yaml = yaml::Yaml;
static CSV: csv::Csv = csv::Csv;
static INI: ini::Ini = ini::Ini;
static FORMATS: &[&'static dyn Format] = &[&JSON, &XML, &HTML, &TOML, &YAML, &CSV, &INI];

/// Every registered format.
pub fn formats() -> &'static [&'static dyn Format] {
    FORMATS
}

/// Look a format up by canonical name or alias.
pub fn by_name(name: &str) -> Option<&'static dyn Format> {
    let wanted = name.to_ascii_lowercase();
    FORMATS
        .iter()
        .copied()
        .find(|format| format.name() == wanted || format.aliases().contains(&wanted.as_str()))
}

fn by_extension(extension: &str) -> Option<&'static dyn Format> {
    let wanted = extension.to_ascii_lowercase();
    FORMATS
        .iter()
        .copied()
        .find(|format| format.extensions().contains(&wanted.as_str()))
}

/// Format candidates in preference order. An extension match is returned as
/// the sole candidate, so a known extension stays authoritative. Otherwise
/// formats that sniff the head are ordered strongest confidence first, with
/// equal confidence kept in registration order (`json`, `xml`, `html`, `toml`,
/// `yaml`, `csv`, `ini`). Sniffing is only a ranking, not a verdict: a TOML or
/// INI `[table]` header is no longer JSON, and an ambiguous header such as
/// `[s]\na=hello` ranks TOML before INI so the CLI can try INI when TOML
/// fails to parse. `detect_all` returns only candidates with a positive sniff,
/// so an empty list means no format recognised the input.
pub fn detect_all(path: Option<&Path>, head: &[u8]) -> Vec<&'static dyn Format> {
    if let Some(extension) = path.and_then(Path::extension).and_then(|ext| ext.to_str())
        && let Some(format) = by_extension(extension)
    {
        return vec![format];
    }
    let mut scored: Vec<(&'static dyn Format, u8)> = FORMATS
        .iter()
        .copied()
        .filter_map(|format| {
            let score = format.sniff(head).confidence;
            (score > 0).then_some((format, score))
        })
        .collect();
    scored.sort_by(|left, right| right.1.cmp(&left.1));
    scored.into_iter().map(|(format, _)| format).collect()
}

/// First candidate from [`detect_all`]; `None` when no format recognised the
/// input. Callers that must try parse alternatives use [`detect_all`].
pub fn detect(path: Option<&Path>, head: &[u8]) -> Option<&'static dyn Format> {
    detect_all(path, head).into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_knows_every_format() {
        assert!(!formats().is_empty());
        assert_eq!(by_name("json").map(|format| format.name()), Some("json"));
        assert_eq!(by_name("JSON").map(|format| format.name()), Some("json"));
        assert_eq!(by_name("xml").map(|format| format.name()), Some("xml"));
        assert_eq!(by_name("HTML").map(|format| format.name()), Some("html"));
        assert_eq!(by_name("toml").map(|format| format.name()), Some("toml"));
        assert_eq!(by_name("yaml").map(|format| format.name()), Some("yaml"));
        assert_eq!(by_name("yml").map(|format| format.name()), Some("yaml"));
        assert_eq!(by_name("csv").map(|format| format.name()), Some("csv"));
        assert_eq!(by_name("ini").map(|format| format.name()), Some("ini"));
    }

    #[test]
    fn registry_identities_are_unique() {
        use std::collections::HashSet;

        let mut names = HashSet::new();
        let mut aliases = HashSet::new();
        let mut extensions = HashSet::new();
        for format in formats() {
            assert!(
                names.insert(format.name()),
                "duplicate format name '{}'",
                format.name()
            );
            for &alias in format.aliases() {
                assert!(aliases.insert(alias), "duplicate format alias '{alias}'");
            }
            for &extension in format.extensions() {
                assert!(
                    extensions.insert(extension),
                    "duplicate extension '.{extension}'"
                );
            }
        }
        for format in formats() {
            for &alias in format.aliases() {
                assert!(
                    !names.contains(alias),
                    "alias '{alias}' collides with a format name"
                );
            }
        }
    }

    #[test]
    fn every_format_parses_its_own_golden() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for format in formats() {
            let name = format.name();
            let path = root
                .join("tests/golden")
                .join(name)
                .join("input")
                .join(format!("sample.{name}"));
            let src = std::fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
            format
                .parse(&src, &ParseOpts::default())
                .unwrap_or_else(|err| panic!("{name} failed to parse {}: {err}", path.display()));
        }
    }

    #[test]
    fn option_support_is_opt_in() {
        let csv = by_name("csv").expect("csv").options();
        assert!(csv.delim && csv.no_header && !csv.root);
        for name in ["xml", "html"] {
            let support = by_name(name).expect(name).options();
            assert!(
                support.root && !support.delim && !support.no_header,
                "{name}"
            );
        }
        assert_eq!(
            by_name("json").expect("json").options(),
            OptionSupport::default()
        );
    }

    #[test]
    fn detect_prefers_extension_then_sniff() {
        assert_eq!(
            detect(Some(Path::new("doc.json")), b"not json").map(|format| format.name()),
            Some("json")
        );
        assert_eq!(
            detect(Some(Path::new("doc.unknown")), b"  \n{\"a\": 1}").map(|format| format.name()),
            Some("json")
        );
        assert_eq!(
            detect(Some(Path::new("doc.svg")), b"not xml").map(|format| format.name()),
            Some("xml")
        );
        assert_eq!(
            detect(Some(Path::new("doc.htm")), b"not html").map(|format| format.name()),
            Some("html")
        );
        assert_eq!(
            detect(Some(Path::new("doc.toml")), b"not toml").map(|format| format.name()),
            Some("toml")
        );
        assert_eq!(
            detect(Some(Path::new("doc.yaml")), b"not yaml").map(|format| format.name()),
            Some("yaml")
        );
        assert_eq!(
            detect(Some(Path::new("doc.yml")), b"not yaml").map(|format| format.name()),
            Some("yaml")
        );
        assert_eq!(
            detect(Some(Path::new("doc.csv")), b"not csv").map(|format| format.name()),
            Some("csv")
        );
        assert_eq!(
            detect(Some(Path::new("doc.tsv")), b"not csv").map(|format| format.name()),
            Some("csv")
        );
        assert_eq!(
            detect(Some(Path::new("doc.ini")), b"not ini").map(|format| format.name()),
            Some("ini")
        );
        assert_eq!(
            detect(Some(Path::new("doc.cfg")), b"not ini").map(|format| format.name()),
            Some("ini")
        );
        assert_eq!(
            detect(None, b"---\na: 1").map(|format| format.name()),
            Some("yaml")
        );
        assert_eq!(
            detect(None, b"host: localhost").map(|format| format.name()),
            Some("yaml")
        );
        assert_eq!(
            detect(None, b"# note\nname = 1").map(|format| format.name()),
            Some("toml")
        );
        assert_eq!(
            detect(None, b"<?xml version=\"1.0\"?>\n<root/>").map(|format| format.name()),
            Some("xml")
        );
        assert_eq!(
            detect(None, b"<!doctype html><html></html>").map(|format| format.name()),
            Some("html")
        );
        assert_eq!(
            detect(None, b"<div class=\"x\">").map(|format| format.name()),
            Some("html")
        );
        assert_eq!(
            detect(None, b"<custom-tag/>").map(|format| format.name()),
            Some("xml")
        );
        assert!(detect(None, b"some words").is_none());
    }

    #[test]
    fn detect_resolves_sniff_conflicts_deterministically() {
        let cases: &[(&[u8], &str)] = &[
            // JSON object vs. YAML flow mapping.
            (b"{\"a\": 1}\n", "json"),
            // JSON array vs. TOML/INI table header and YAML sequence.
            (b"[1, 2]\n", "json"),
            // TOML vs. INI: a header plus `key =` lines is a tie between
            // TOML and INI resolved by registration order.
            (b"[s]\na = 1\n", "toml"),
            // TOML/INI headers are not JSON; INI is the only positive sniff.
            (b"[table]\n", "ini"),
            (b"[t]\n", "ini"),
            // INI only: TOML does not accept `key:`.
            (b"[s]\na: 1\n", "ini"),
            // XML vs. HTML: both sniff `[`-less tags weakly, XML is first.
            (b"<root><a/></root>", "xml"),
            // HTML vs. XML: a known HTML root tag raises HTML to LIKELY.
            (b"<html><body>x</body></html>", "html"),
            // Shared JSON/YAML bracket skips; a YAML document stream marker
            // is a strong YAML signal and JSON rejects it.
            (b"---\na: 1\n---\nb: 2\n", "yaml"),
        ];
        for (head, expected) in cases {
            let got = detect(None, head).map(|format| format.name());
            assert_eq!(got, Some(*expected), "{:?}", String::from_utf8_lossy(head));
        }
    }

    #[test]
    fn detect_all_orders_candidates_and_keeps_extension_first() {
        let names = |path: Option<&Path>, head: &[u8]| -> Vec<&'static str> {
            detect_all(path, head)
                .into_iter()
                .map(|format| format.name())
                .collect()
        };
        assert_eq!(
            names(Some(Path::new("doc.json")), b"[s]\na = 1\n"),
            ["json"]
        );
        assert_eq!(
            names(Some(Path::new("doc.unknown")), b"{\"a\": 1}"),
            ["json"]
        );
        assert_eq!(names(None, b"[s]\na = 1\n"), ["toml", "ini"]);
        assert_eq!(names(None, b"[s]\na=hello\n"), ["toml", "ini"]);
        assert_eq!(names(None, b"[table]"), ["ini"]);
        assert_eq!(names(None, b"[t]"), ["ini"]);
        assert_eq!(names(None, b"[1]"), ["json", "ini"]);
        assert_eq!(names(None, b"[\"k\"]"), ["json", "ini"]);
        assert_eq!(names(None, b"[1, 2]"), ["json", "ini"]);
        assert!(names(None, b"some words").is_empty());
    }
}
