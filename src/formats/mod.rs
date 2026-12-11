//! The format registry: one module per format, one entry in [`formats`].
//!
//! Adding a format means writing its module and appending one reference to the
//! `FORMATS` array; nothing else in the crate changes.

pub mod csv;
pub mod html;
pub mod ini;
pub mod json;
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

/// Parser knobs shared by every format.
///
/// Most formats ignore both fields. CSV/TSV reads [`Options::delim`] as the
/// field separator (`None` means the format default, a comma) and
/// [`Options::no_header`] to treat the first row as data instead of a header
/// row. The command line exposes them as `--delim C` and `--no-header`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Field separator for CSV/TSV; `None` uses the format default.
    pub delim: Option<u8>,
    /// Treat the first CSV/TSV row as data instead of a header.
    pub no_header: bool,
}

/// The parser-option type named by the [`Format`] trait. Formats that need no
/// options keep the name they have always used.
pub type ParseOpts = Options;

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

    fn parse(&self, src: &str, opts: &ParseOpts) -> Result<Doc, ParseError>;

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
static FORMATS: [&'static dyn Format; 7] = [&JSON, &XML, &HTML, &TOML, &YAML, &CSV, &INI];

/// Every registered format.
pub fn formats() -> &'static [&'static dyn Format] {
    &FORMATS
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

/// Pick a format from the file extension, falling back to content sniffing.
/// `None` means no format recognised the input.
pub fn detect(path: Option<&Path>, head: &[u8]) -> Option<&'static dyn Format> {
    if let Some(extension) = path.and_then(Path::extension).and_then(|ext| ext.to_str())
        && let Some(format) = by_extension(extension)
    {
        return Some(format);
    }
    let mut best: Option<(&'static dyn Format, u8)> = None;
    for &format in &FORMATS {
        let score = format.sniff(head).confidence;
        if score > 0 && best.is_none_or(|(_, previous)| score > previous) {
            best = Some((format, score));
        }
    }
    best.map(|(format, _)| format)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_knows_every_format() {
        assert_eq!(formats().len(), 7);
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
}
