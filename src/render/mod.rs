//! Output helpers shared by every format: style selection, an
//! indentation-aware writer on top of a sink, and the shared JSON string
//! escaping/unescaping re-exported from [`json`].

pub mod ansi;
pub mod json;
pub mod theme;

pub use json::{escape_str, quote_str, unescape};

use crate::core::doc::TokKind;
use crate::core::sink::Sink;
use crate::formats::Options;

/// Largest indentation the CLI accepts and the writer emits, in spaces.
pub const MAX_INDENT: usize = 64;

/// How a document should be laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Pretty { indent: usize },
    Minify,
}

/// Rendering knobs handed to [`crate::formats::Format::render`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderOpts {
    pub style: Style,
    /// Format options shared with parsing (`--delim`, `--no-header`).
    pub options: Options,
    /// Wrapper element name for markup targets (`--root`).
    pub root: String,
}

impl Default for RenderOpts {
    fn default() -> Self {
        Self {
            style: Style::Pretty { indent: 2 },
            options: Options::default(),
            root: "root".to_string(),
        }
    }
}

/// Indentation-aware writer. Pretty mode emits newlines and indentation;
/// minified mode emits neither, so the format code can stay style-agnostic.
pub struct Writer<'a> {
    sink: &'a mut dyn Sink,
    pretty: bool,
    indent: usize,
    depth: usize,
}

impl<'a> Writer<'a> {
    pub fn new(sink: &'a mut dyn Sink, opts: &RenderOpts) -> Self {
        let (pretty, indent) = match opts.style {
            Style::Pretty { indent } => (true, indent.min(MAX_INDENT)),
            Style::Minify => (false, 0),
        };
        Self {
            sink,
            pretty,
            indent,
            depth: 0,
        }
    }

    pub fn text(&mut self, s: &str) {
        self.sink.text(s);
    }

    /// A classified token; plain sinks write it verbatim.
    pub fn tok(&mut self, kind: TokKind, s: &str) {
        self.sink.tok(kind, s);
    }

    /// Newline plus indentation at the current depth; nothing when minifying.
    pub fn nl(&mut self) {
        if self.pretty {
            self.sink.newline();
            let spaces = self.depth.checked_mul(self.indent).unwrap_or(0);
            self.sink.spaces(spaces);
        }
    }

    /// A single space in pretty mode, nothing when minifying.
    pub fn space(&mut self) {
        if self.pretty {
            self.sink.text(" ");
        }
    }

    pub fn enter(&mut self) {
        self.depth += 1;
    }

    pub fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::sink::PlainSink;

    #[test]
    fn huge_indent_is_clamped_without_overflow() {
        let mut sink = PlainSink::new();
        let opts = RenderOpts {
            style: Style::Pretty { indent: usize::MAX },
            ..Default::default()
        };
        {
            let mut writer = Writer::new(&mut sink, &opts);
            writer.enter();
            writer.nl();
        }
        assert_eq!(sink.into_string(), format!("\n{}", " ".repeat(MAX_INDENT)));
    }
}
