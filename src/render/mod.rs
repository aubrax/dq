//! Output helpers shared by every format: style selection, JSON string
//! quoting and an indentation-aware writer on top of a sink.

pub mod ansi;
pub mod theme;

use crate::core::doc::TokKind;
use crate::core::sink::Sink;

/// How a document should be laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Pretty { indent: usize },
    Minify,
}

/// Rendering knobs handed to [`crate::formats::Format::render`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderOpts {
    pub style: Style,
}

impl Default for RenderOpts {
    fn default() -> Self {
        Self {
            style: Style::Pretty { indent: 2 },
        }
    }
}

/// Escape `s` as the body of a JSON string (no surrounding quotes).
pub fn escape_str(s: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let value = c as u32;
                out.push_str("\\u00");
                out.push(HEX[(value >> 4) as usize] as char);
                out.push(HEX[(value & 0xf) as usize] as char);
            }
            c => out.push(c),
        }
    }
}

/// Quote `s` as a JSON string, escaping it.
pub fn quote_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    escape_str(s, &mut out);
    out.push('"');
    out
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
            Style::Pretty { indent } => (true, indent),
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
            self.sink.spaces(self.depth * self.indent);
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
