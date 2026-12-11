//! The format registry: one module per format, one entry in [`formats`].
//!
//! Adding a format means writing its module and appending one reference to the
//! `FORMATS` array; nothing else in the crate changes.

pub mod json;

use std::path::Path;

use crate::core::doc::{Doc, Node, NodeId, ScalarKind, TokKind};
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

/// Parser knobs; empty until a format needs one.
#[derive(Clone, Copy, Debug, Default)]
pub struct ParseOpts {}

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
        match doc.node(id) {
            Some(Node::Root { .. } | Node::Map { .. } | Node::Seq { .. } | Node::Pair { .. }) => {
                TokKind::Punct
            }
            Some(Node::Elem { .. }) => TokKind::Tag,
            Some(Node::Scalar { kind, .. }) => match kind {
                ScalarKind::Str => TokKind::Str,
                ScalarKind::Int | ScalarKind::Float => TokKind::Num,
                ScalarKind::Bool => TokKind::Bool,
                ScalarKind::Null => TokKind::Null,
                ScalarKind::Raw => TokKind::Raw,
            },
            Some(Node::Comment { .. }) => TokKind::Comment,
            Some(Node::Raw { kind, .. }) => *kind,
            None => TokKind::Raw,
        }
    }
}

static JSON: json::Json = json::Json;
static FORMATS: [&'static dyn Format; 1] = [&JSON];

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
    fn registry_knows_json_only() {
        assert_eq!(formats().len(), 1);
        assert_eq!(by_name("json").map(|format| format.name()), Some("json"));
        assert_eq!(by_name("JSON").map(|format| format.name()), Some("json"));
        assert!(by_name("yaml").is_none());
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
        assert!(detect(None, b"some words").is_none());
    }
}
