//! Output helpers shared by every format: style selection, JSON string
//! quoting and an indentation-aware writer on top of a sink.

pub mod ansi;
pub mod theme;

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

/// Decode a quoted JSON/jq string body (backslash escapes, `\u` including
/// surrogate pairs). Validated callers only; unreadable escapes become U+FFFD.
pub fn unescape(text: &str) -> String {
    let body = text
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(text);
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('b') => out.push('\u{0008}'),
            Some('f') => out.push('\u{000c}'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('u') => push_unicode(&mut out, &mut chars),
            Some(other) => out.push(other),
            None => break,
        }
    }
    out
}

fn push_unicode(out: &mut String, chars: &mut std::str::Chars<'_>) {
    let Some(mut code) = read_hex4(chars) else {
        out.push('\u{fffd}');
        return;
    };
    if (0xd800..0xdc00).contains(&code) {
        // A high surrogate is only valid as the first half of a pair.
        if chars.next() != Some('\\') || chars.next() != Some('u') {
            out.push('\u{fffd}');
            return;
        }
        let Some(low) = read_hex4(chars) else {
            out.push('\u{fffd}');
            return;
        };
        if (0xdc00..0xe000).contains(&low) {
            code = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
        } else {
            out.push('\u{fffd}');
            return;
        }
    }
    match char::from_u32(code) {
        Some(ch) => out.push(ch),
        None => out.push('\u{fffd}'),
    }
}

fn read_hex4(chars: &mut std::str::Chars<'_>) -> Option<u32> {
    let mut code = 0_u32;
    for _ in 0..4 {
        code = code * 16 + chars.next()?.to_digit(16)?;
    }
    Some(code)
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
