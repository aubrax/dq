//! Strict RFC 8259 JSON parsing, rendering and sniffing.
//!
//! The reader is its own lexer: it scans bytes directly, validates every
//! construct the RFC rejects (comments, trailing commas, NaN, lone surrogates,
//! trailing garbage) and records a span for every leaf. Duplicate object keys
//! and document order are preserved.

use std::borrow::Cow;

use crate::core::doc::{Doc, Lit, Node, NodeId, ScalarKind, Span, TokKind};
use crate::core::error::{ParseError, RenderError};
use crate::core::sink::Sink;
use crate::core::traverse::Roles;
use crate::formats::lexer::MAX_DEPTH;
use crate::formats::{Format, ParseOpts, Sniff};
use crate::render::{self, RenderOpts, Writer};

/// The JSON format.
#[derive(Clone, Copy, Debug, Default)]
pub struct Json;

impl Format for Json {
    fn name(&self) -> &'static str {
        "json"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["json"]
    }

    fn sniff(&self, head: &[u8]) -> Sniff {
        sniff_json(head)
    }

    fn parse(&self, src: &str, _opts: &ParseOpts) -> Result<Doc, ParseError> {
        parse_json(src)
    }

    fn render(&self, doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError> {
        render_node(doc, doc.root, opts, sink)
    }
}

fn sniff_json(head: &[u8]) -> Sniff {
    let rest = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    for &byte in rest {
        match byte {
            b' ' | b'\t' | b'\n' | b'\r' => {}
            // A container start is the strongest JSON signal.
            b'{' | b'[' => return Sniff::LIKELY,
            // Scalars are valid JSON, but text can start the same way.
            b'"' | b'-' | b'0'..=b'9' | b't' | b'f' | b'n' => return Sniff::WEAK,
            _ => return Sniff::NONE,
        }
    }
    Sniff::NONE
}

/// Render one node of a JSON document. `Format::render` renders the root;
/// queries print individual nodes with the same writer. Roles are derived from
/// the whole tree, so a key keeps its `Key` colour even when printed alone.
pub fn render_node(
    doc: &Doc,
    id: NodeId,
    opts: &RenderOpts,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
    let roles = doc.roles();
    let mut writer = Writer::new(sink, opts);
    write_node(doc, id, roles, &mut writer, 0)
}

fn write_node(
    doc: &Doc,
    id: NodeId,
    roles: &Roles,
    writer: &mut Writer<'_>,
    depth: usize,
) -> Result<(), RenderError> {
    if depth > MAX_DEPTH {
        return Err(RenderError::new(format!(
            "document nested too deeply (limit {MAX_DEPTH})"
        )));
    }
    let node = doc
        .node(id)
        .ok_or_else(|| RenderError::new("node is outside the document"))?;
    match node {
        Node::Root { children } => {
            // A root holding bare pairs (an INI document) is one mapping, so it
            // projects as an object. Otherwise render the values in order.
            if children
                .iter()
                .any(|&child| matches!(doc.node(child), Some(Node::Pair { .. })))
            {
                return write_members(
                    doc,
                    children,
                    roles,
                    writer,
                    "root child is not a pair",
                    depth,
                );
            }
            // `.` at the root is the document content: prolog, doctype and
            // comments are metadata, and a stream keeps one value per document.
            for (index, &child) in crate::core::traverse::content(doc, id).iter().enumerate() {
                if index > 0 {
                    // A stream keeps one JSON value per document, even minified.
                    writer.text("\n");
                }
                write_node(doc, child, roles, writer, depth)?;
            }
            Ok(())
        }
        Node::Seq { children } => {
            writer.tok(TokKind::Punct, "[");
            writer.enter();
            let mut first = true;
            for &child in children {
                // A comment is not a value: it emits nothing and adds no comma.
                if matches!(doc.node(child), Some(Node::Comment { .. })) {
                    continue;
                }
                if first {
                    first = false;
                } else {
                    writer.tok(TokKind::Punct, ",");
                }
                writer.nl();
                write_node(doc, child, roles, writer, depth + 1)?;
            }
            writer.leave();
            if !first {
                writer.nl();
            }
            writer.tok(TokKind::Punct, "]");
            Ok(())
        }
        Node::Map { children } => write_members(
            doc,
            children,
            roles,
            writer,
            "map child is not a pair",
            depth,
        ),
        Node::Scalar { kind, .. } => {
            let text = scalar_text(doc, id)?;
            // A string is quoted; every other kind is already a JSON literal,
            // and must not depend on a source span (an implicit YAML null has
            // none).
            if *kind == ScalarKind::Str {
                writer.tok(TokKind::Str, &render::quote_str(&text));
            } else {
                writer.tok(scalar_token(*kind), &text);
            }
            Ok(())
        }
        Node::Raw { span, .. } => {
            // The projection table: a raw token is a JSON string of its text.
            writer.tok(TokKind::Str, &render::quote_str(doc.slice(*span)));
            Ok(())
        }
        Node::Comment { .. } => Ok(()),
        Node::Pair { .. } => Err(RenderError::new("cannot render a bare pair")),
        Node::Elem {
            name,
            attrs,
            children,
            ..
        } => {
            // The tree-to-JSON projection: `{"tag":…,"attrs":{…},"children":[…]}`.
            // It is the contract query results use for element nodes and the
            // projection later formats (HTML, XML) will reuse.
            writer.tok(TokKind::Punct, "{");
            writer.enter();
            writer.nl();
            writer.tok(TokKind::Key, "\"tag\"");
            writer.tok(TokKind::Punct, ":");
            writer.space();
            write_node(doc, *name, roles, writer, depth + 1)?;
            writer.tok(TokKind::Punct, ",");
            writer.nl();
            writer.tok(TokKind::Key, "\"attrs\"");
            writer.tok(TokKind::Punct, ":");
            writer.space();
            writer.tok(TokKind::Punct, "{");
            writer.enter();
            let mut first = true;
            for &attribute in attrs {
                let Some(Node::Pair { key, value }) = doc.node(attribute) else {
                    return Err(RenderError::new("attribute is not a pair"));
                };
                if first {
                    first = false;
                } else {
                    writer.tok(TokKind::Punct, ",");
                }
                writer.nl();
                writer.tok(
                    roles.kind(*key).unwrap_or(TokKind::Str),
                    &render::quote_str(&doc.leaf_text(*key).unwrap_or_default()),
                );
                writer.tok(TokKind::Punct, ":");
                writer.space();
                write_node(doc, *value, roles, writer, depth + 1)?;
            }
            writer.leave();
            if !first {
                writer.nl();
            }
            writer.tok(TokKind::Punct, "}");
            writer.tok(TokKind::Punct, ",");
            writer.nl();
            writer.tok(TokKind::Key, "\"children\"");
            writer.tok(TokKind::Punct, ":");
            writer.space();
            writer.tok(TokKind::Punct, "[");
            writer.enter();
            let mut first = true;
            for &child in children {
                // Comments emit nothing and must not create a separator.
                if matches!(doc.node(child), Some(Node::Comment { .. })) {
                    continue;
                }
                if first {
                    first = false;
                } else {
                    writer.tok(TokKind::Punct, ",");
                }
                writer.nl();
                write_node(doc, child, roles, writer, depth + 1)?;
            }
            writer.leave();
            if !first {
                writer.nl();
            }
            writer.tok(TokKind::Punct, "]");
            writer.leave();
            writer.nl();
            writer.tok(TokKind::Punct, "}");
            Ok(())
        }
    }
}

/// Write a `Pair` children list as a JSON object, skipping comments. Any other
/// node kind is a structural error (`error` names the container).
fn write_members(
    doc: &Doc,
    children: &[NodeId],
    roles: &Roles,
    writer: &mut Writer<'_>,
    error: &'static str,
    depth: usize,
) -> Result<(), RenderError> {
    writer.tok(TokKind::Punct, "{");
    writer.enter();
    let mut first = true;
    for &child in children {
        let Some(Node::Pair { key, value }) = doc.node(child) else {
            if matches!(doc.node(child), Some(Node::Comment { .. })) {
                continue;
            }
            return Err(RenderError::new(error));
        };
        if first {
            first = false;
        } else {
            writer.tok(TokKind::Punct, ",");
        }
        writer.nl();
        writer.tok(
            roles.kind(*key).unwrap_or(TokKind::Str),
            &render::quote_str(&doc.leaf_text(*key).unwrap_or_default()),
        );
        writer.tok(TokKind::Punct, ":");
        writer.space();
        write_node(doc, *value, roles, writer, depth + 1)?;
    }
    writer.leave();
    if !first {
        writer.nl();
    }
    writer.tok(TokKind::Punct, "}");
    Ok(())
}

/// The literal a scalar projects to, without string quoting: decoded text for
/// `Str`, canonical `true`/`false` for `Bool`, `null` for `Null`, and a value
/// derived from `lit` for numbers. A number keeps its source spelling only when
/// that spelling is already a JSON literal of the same value (`1e3`, `-0`);
/// otherwise it prints canonically (`0x1f` -> `31`, `1_000` -> `1000`).
pub fn scalar_text<'a>(doc: &'a Doc, id: NodeId) -> Result<Cow<'a, str>, RenderError> {
    let Some(Node::Scalar { span, lit, .. }) = doc.node(id) else {
        return Err(RenderError::new("expected a scalar node"));
    };
    Ok(match lit {
        Lit::Str(text) | Lit::Raw(text) => Cow::Borrowed(text),
        Lit::Bool(value) => Cow::Borrowed(if *value { "true" } else { "false" }),
        Lit::Null => Cow::Borrowed("null"),
        Lit::Int(value) => {
            let source = doc.slice(*span);
            if json_int(source) && source.parse::<i64>() == Ok(*value) {
                Cow::Borrowed(source)
            } else {
                Cow::Owned(value.to_string())
            }
        }
        Lit::Float(value) => {
            // JSON has no `inf`/`nan`; such a value is a render error, never
            // invalid output. YAML/TOML keep their native spelling.
            if !value.is_finite() {
                return Err(RenderError::new(format!(
                    "non-finite float {} has no JSON representation",
                    format_float(*value)
                )));
            }
            let source = doc.slice(*span);
            if json_number(source) && source.parse::<f64>().ok() == Some(*value) {
                Cow::Borrowed(source)
            } else {
                Cow::Owned(format_float(*value))
            }
        }
    })
}

/// Whether `text` is a JSON integer literal (`-?(0|[1-9][0-9]*)`).
fn json_int(text: &str) -> bool {
    let body = text.strip_prefix('-').unwrap_or(text);
    match body.as_bytes().first() {
        Some(b'0') => body.len() == 1,
        Some(b'1'..=b'9') => body.bytes().all(|byte| byte.is_ascii_digit()),
        _ => false,
    }
}

/// Whether `text` is a JSON number literal (RFC 8259 grammar).
fn json_number(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = usize::from(bytes.first() == Some(&b'-'));
    match bytes.get(index) {
        Some(b'0') => index += 1,
        Some(b'1'..=b'9') => {
            index += 1;
            while bytes.get(index).is_some_and(u8::is_ascii_digit) {
                index += 1;
            }
        }
        _ => return false,
    }
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        if !bytes.get(index).is_some_and(u8::is_ascii_digit) {
            return false;
        }
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        if !bytes.get(index).is_some_and(u8::is_ascii_digit) {
            return false;
        }
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
    }
    index == bytes.len()
}

/// A canonical `Float` spelling that parses back to the same value. A whole
/// value keeps a `.0` so it still reads as a float; `inf`/`NaN` use the spellings
/// Rust's float parser accepts.
fn format_float(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value == f64::INFINITY {
        return "inf".to_string();
    }
    if value == f64::NEG_INFINITY {
        return "-inf".to_string();
    }
    let mut text = value.to_string();
    if !text.contains(['.', 'e', 'E']) {
        text.push_str(".0");
    }
    text
}

fn scalar_token(kind: ScalarKind) -> TokKind {
    match kind {
        ScalarKind::Str => TokKind::Str,
        ScalarKind::Int | ScalarKind::Float => TokKind::Num,
        ScalarKind::Bool => TokKind::Bool,
        ScalarKind::Null => TokKind::Null,
        ScalarKind::Raw => TokKind::Raw,
    }
}

fn parse_json(input: &str) -> Result<Doc, ParseError> {
    let src = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut lexer = Lexer::new(src);
    let mut doc = Doc::new("json");
    doc.src.push_str(src);

    lexer.skip_ws();
    if lexer.peek().is_none() {
        return Err(lexer.err_here("empty document"));
    }
    let value = parse_value(&mut lexer, &mut doc, 0)?;
    lexer.skip_ws();
    if lexer.peek().is_some() {
        return Err(lexer.err_here("trailing characters after JSON value"));
    }
    doc.push_child(doc.root, value);
    Ok(doc)
}

fn parse_value(lexer: &mut Lexer<'_>, doc: &mut Doc, depth: usize) -> Result<NodeId, ParseError> {
    if depth > MAX_DEPTH {
        return Err(lexer.err_here(format!("document nests too deeply (limit {MAX_DEPTH})")));
    }
    match lexer.peek() {
        Some(b'{') => parse_object(lexer, doc, depth),
        Some(b'[') => parse_array(lexer, doc, depth),
        Some(b'"') => {
            let span = lexer.lex_string()?;
            let decoded = render::unescape(&lexer.src[span.start as usize..span.end as usize]);
            Ok(doc.push(Node::Scalar {
                kind: ScalarKind::Str,
                span,
                lit: Lit::Str(decoded.into_boxed_str()),
            }))
        }
        Some(b'-' | b'0'..=b'9') => parse_number(lexer, doc),
        Some(b't') => {
            let span = lexer.lex_literal("true")?;
            Ok(doc.push(Node::Scalar {
                kind: ScalarKind::Bool,
                span,
                lit: Lit::Bool(true),
            }))
        }
        Some(b'f') => {
            let span = lexer.lex_literal("false")?;
            Ok(doc.push(Node::Scalar {
                kind: ScalarKind::Bool,
                span,
                lit: Lit::Bool(false),
            }))
        }
        Some(b'n') => {
            let span = lexer.lex_literal("null")?;
            Ok(doc.push(Node::Scalar {
                kind: ScalarKind::Null,
                span,
                lit: Lit::Null,
            }))
        }
        _ => {
            let found = lexer
                .peek_char()
                .map_or_else(|| "end of input".to_string(), |c| format!("{c:?}"));
            Err(lexer.err_here(format!("unexpected {found} while expecting a value")))
        }
    }
}

fn parse_number(lexer: &mut Lexer<'_>, doc: &mut Doc) -> Result<NodeId, ParseError> {
    let span = lexer.lex_number()?;
    let text = &lexer.src[span.start as usize..span.end as usize];
    let kind = if text.contains(['.', 'e', 'E']) {
        ScalarKind::Float
    } else {
        ScalarKind::Int
    };
    let lit = match kind {
        ScalarKind::Int => match text.parse::<i64>() {
            Ok(value) => Lit::Int(value),
            Err(_) => {
                return Err(lexer.err_at(span.start as usize, "integer is out of range"));
            }
        },
        _ => Lit::Float(text.parse::<f64>().unwrap_or(f64::NAN)),
    };
    Ok(doc.push(Node::Scalar { kind, span, lit }))
}

fn parse_object(lexer: &mut Lexer<'_>, doc: &mut Doc, depth: usize) -> Result<NodeId, ParseError> {
    lexer.bump(); // '{'
    let map = doc.push(Node::Map {
        children: Vec::new(),
    });
    lexer.skip_ws();
    if lexer.eat(b'}') {
        return Ok(map);
    }
    loop {
        lexer.skip_ws();
        if lexer.peek() != Some(b'"') {
            return Err(lexer.err_here("expected a string key"));
        }
        let key = lexer.lex_string()?;
        let decoded = render::unescape(&lexer.src[key.start as usize..key.end as usize]);
        let key = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: key,
            lit: Lit::Str(decoded.into_boxed_str()),
        });
        lexer.skip_ws();
        if !lexer.eat(b':') {
            return Err(lexer.err_here("expected ':' after the key"));
        }
        lexer.skip_ws();
        let value = parse_value(lexer, doc, depth + 1)?;
        let pair = doc.push(Node::Pair { key, value });
        doc.push_child(map, pair);
        lexer.skip_ws();
        match lexer.peek() {
            Some(b',') => {
                lexer.bump();
                lexer.skip_ws();
                if lexer.peek() == Some(b'}') {
                    return Err(lexer.err_here("trailing comma in object"));
                }
            }
            Some(b'}') => {
                lexer.bump();
                return Ok(map);
            }
            _ => return Err(lexer.err_here("expected ',' or '}'")),
        }
    }
}

fn parse_array(lexer: &mut Lexer<'_>, doc: &mut Doc, depth: usize) -> Result<NodeId, ParseError> {
    lexer.bump(); // '['
    let seq = doc.push(Node::Seq {
        children: Vec::new(),
    });
    lexer.skip_ws();
    if lexer.eat(b']') {
        return Ok(seq);
    }
    loop {
        lexer.skip_ws();
        let value = parse_value(lexer, doc, depth + 1)?;
        doc.push_child(seq, value);
        lexer.skip_ws();
        match lexer.peek() {
            Some(b',') => {
                lexer.bump();
                lexer.skip_ws();
                if lexer.peek() == Some(b']') {
                    return Err(lexer.err_here("trailing comma in array"));
                }
            }
            Some(b']') => {
                lexer.bump();
                return Ok(seq);
            }
            _ => return Err(lexer.err_here("expected ',' or ']'")),
        }
    }
}

/// A byte scanner over the document. Every position it reports back is the
/// start of a token, so error spans always fall on a character boundary.
struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) {
        self.pos += 1;
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn skip_ws(&mut self) {
        while self
            .peek()
            .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.pos += 1;
        }
    }

    fn err_at(&self, offset: usize, msg: impl Into<String>) -> ParseError {
        let start = offset.min(self.bytes.len());
        let end = (start + 1).min(self.bytes.len());
        ParseError::new(self.src, Span::new(start, end), msg)
    }

    fn err_here(&self, msg: impl Into<String>) -> ParseError {
        self.err_at(self.pos, msg)
    }

    fn lex_literal(&mut self, word: &str) -> Result<Span, ParseError> {
        if self.src[self.pos..].starts_with(word) {
            let span = Span::new(self.pos, self.pos + word.len());
            self.pos += word.len();
            Ok(span)
        } else {
            Err(self.err_here(format!("expected '{word}'")))
        }
    }

    fn lex_hex4(&mut self, escape: usize) -> Result<u32, ParseError> {
        let mut code = 0_u32;
        for _ in 0..4 {
            let Some(digit) = self.peek().and_then(|byte| (byte as char).to_digit(16)) else {
                return Err(self.err_at(escape, "invalid \\u escape"));
            };
            code = code * 16 + digit;
            self.bump();
        }
        Ok(code)
    }

    /// Position is on the opening backslash.
    fn lex_escape(&mut self) -> Result<(), ParseError> {
        let escape = self.pos;
        self.bump(); // '\'
        match self.peek() {
            Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {
                self.bump();
                Ok(())
            }
            Some(b'u') => {
                self.bump();
                let high = self.lex_hex4(escape)?;
                if (0xd800..=0xdbff).contains(&high) {
                    if !(self.eat(b'\\') && self.eat(b'u')) {
                        return Err(self.err_at(escape, "dangling high surrogate"));
                    }
                    let low = self.lex_hex4(escape)?;
                    if !(0xdc00..=0xdfff).contains(&low) {
                        return Err(self
                            .err_at(escape, "high surrogate is not followed by a low surrogate"));
                    }
                    Ok(())
                } else if (0xdc00..=0xdfff).contains(&high) {
                    Err(self.err_at(escape, "lone low surrogate"))
                } else {
                    Ok(())
                }
            }
            _ => Err(self.err_at(escape, "invalid escape sequence")),
        }
    }

    /// Position is on the opening quote; the span includes both quotes.
    fn lex_string(&mut self) -> Result<Span, ParseError> {
        let start = self.pos;
        self.bump(); // '"'
        loop {
            match self.peek() {
                None => return Err(self.err_at(start, "unterminated string")),
                Some(b'"') => {
                    self.bump();
                    return Ok(Span::new(start, self.pos));
                }
                Some(b'\\') => self.lex_escape()?,
                Some(byte) if byte < 0x20 => {
                    return Err(self.err_at(self.pos, "control character in string"));
                }
                Some(_) => self.bump(),
            }
        }
    }

    fn lex_number(&mut self) -> Result<Span, ParseError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.bump();
        }
        match self.peek() {
            Some(b'0') => {
                self.bump();
                if self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                    return Err(self.err_at(start, "numbers may not have leading zeros"));
                }
            }
            Some(b'1'..=b'9') => {
                while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                    self.bump();
                }
            }
            _ => return Err(self.err_here("expected a digit")),
        }
        if self.peek() == Some(b'.') {
            self.bump();
            if !self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                return Err(self.err_here("expected a digit after the decimal point"));
            }
            while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.bump();
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.bump();
            }
            if !self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                return Err(self.err_here("expected a digit in the exponent"));
            }
            while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                self.bump();
            }
        }
        Ok(Span::new(start, self.pos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::doc::Node;
    use crate::core::sink::PlainSink;
    use crate::core::traverse::pairs;
    use crate::render::{RenderOpts, Style};

    fn parse(input: &str) -> Doc {
        Json.parse(input, &ParseOpts::default())
            .unwrap_or_else(|err| panic!("{input:?}: {err}"))
    }

    fn render(doc: &Doc, style: Style) -> String {
        let mut sink = PlainSink::new();
        Json.render(
            doc,
            &RenderOpts {
                style,
                ..Default::default()
            },
            &mut sink,
        )
        .expect("render");
        sink.into_string()
    }

    fn signature(doc: &Doc) -> String {
        use std::fmt::Write as _;

        fn walk(doc: &Doc, id: NodeId, out: &mut String) {
            match doc.node(id).expect("node exists") {
                Node::Root { children } => write_group(doc, "root", children, out),
                Node::Map { children } => write_group(doc, "map", children, out),
                Node::Seq { children } => write_group(doc, "seq", children, out),
                Node::Pair { key, value } => {
                    out.push_str("pair(");
                    walk(doc, *key, out);
                    out.push(',');
                    walk(doc, *value, out);
                    out.push(')');
                }
                Node::Elem {
                    name,
                    attrs,
                    children,
                    self_closing,
                } => {
                    out.push_str(if *self_closing { "elem(self," } else { "elem(" });
                    walk(doc, *name, out);
                    for &attr in attrs {
                        out.push(',');
                        walk(doc, attr, out);
                    }
                    for &child in children {
                        out.push(',');
                        walk(doc, child, out);
                    }
                    out.push(')');
                }
                Node::Scalar { kind, .. } => {
                    let _ = write!(out, "{kind:?}({:?})", doc.leaf_text(id).unwrap_or_default());
                }
                Node::Comment { .. } => out.push_str("comment"),
                Node::Raw { kind, .. } => {
                    let _ = write!(out, "raw({kind:?})");
                }
            }
        }

        fn write_group(doc: &Doc, name: &str, children: &[NodeId], out: &mut String) {
            out.push_str(name);
            out.push('(');
            for (index, &child) in children.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                walk(doc, child, out);
            }
            out.push(')');
        }

        let mut out = String::new();
        walk(doc, doc.root, &mut out);
        out
    }

    #[test]
    fn round_trips_through_pretty_and_minified() {
        let source =
            r#"{"a":[1,2.5e3,true,false,null],"a":{"b":"c\u00e9\ud83d\ude00\n\"\\"},"z":-0}"#;
        let doc = parse(source);
        let canonical = signature(&doc);

        let pretty = render(&doc, Style::Pretty { indent: 2 });
        let from_pretty = parse(&pretty);
        assert_eq!(signature(&from_pretty), canonical);

        let minified = render(&from_pretty, Style::Minify);
        let from_minified = parse(&minified);
        assert_eq!(signature(&from_minified), canonical);

        assert_eq!(render(&from_minified, Style::Minify), minified);
        assert!(pretty.contains("\n  \"a\": ["));
        assert!(!minified.contains('\n'));
        assert_eq!(minified.matches("\"a\"").count(), 2);
    }

    #[test]
    fn preserves_duplicate_keys_in_document_order() {
        let doc = parse(r#"{"b":1,"a":2,"b":3}"#);
        let root = doc.children(doc.root)[0];
        let keys: Vec<String> = pairs(&doc, root)
            .map(|(key, _)| doc.leaf_text(key).unwrap().into_owned())
            .collect();
        assert_eq!(keys, ["b", "a", "b"]);
    }

    #[test]
    fn classifies_scalars() {
        let doc = parse(r#"[0,-1,2.5,1e3,1E-2,-0,true,false,null,"s"]"#);
        let kinds: Vec<ScalarKind> = doc
            .children(doc.root)
            .iter()
            .flat_map(|&seq| doc.children(seq).iter())
            .map(|&id| match doc.node(id) {
                Some(Node::Scalar { kind, .. }) => *kind,
                other => panic!("not a scalar: {other:?}"),
            })
            .collect();
        use ScalarKind::{Bool, Float, Int, Null, Str};
        assert_eq!(
            kinds,
            [Int, Int, Float, Float, Float, Int, Bool, Bool, Null, Str]
        );
    }

    #[test]
    fn strips_a_utf8_bom() {
        let doc = parse("\u{feff}{\"a\":1}");
        assert_eq!(doc.src, "{\"a\":1}");
        assert_eq!(render(&doc, Style::Minify), "{\"a\":1}");
    }

    #[test]
    fn spans_are_in_bounds_and_ordered() {
        let doc = parse("{\n  \"k\": [1, 22, {\"x\": null}],\n  \"s\": \"hi\"\n}\n");

        fn leaves(doc: &Doc, id: NodeId, out: &mut Vec<Span>) {
            match doc.node(id).expect("node exists") {
                Node::Scalar { span, .. } | Node::Comment { span } | Node::Raw { span, .. } => {
                    out.push(*span);
                }
                Node::Pair { key, value } => {
                    leaves(doc, *key, out);
                    leaves(doc, *value, out);
                }
                Node::Root { children } | Node::Map { children } | Node::Seq { children } => {
                    for &child in children {
                        leaves(doc, child, out);
                    }
                }
                Node::Elem {
                    name,
                    attrs,
                    children,
                    ..
                } => {
                    leaves(doc, *name, out);
                    for &attr in attrs {
                        leaves(doc, attr, out);
                    }
                    for &child in children {
                        leaves(doc, child, out);
                    }
                }
            }
        }

        let mut spans = Vec::new();
        leaves(&doc, doc.root, &mut spans);
        assert_eq!(spans.len(), 7, "{spans:?}");

        let mut previous_end = 0;
        for span in &spans {
            assert!(span.end as usize <= doc.src.len(), "{span:?} out of bounds");
            assert!(span.start >= previous_end, "{span:?} is out of order");
            assert!(span.end >= span.start, "{span:?} is inverted");
            assert!(!span.is_empty(), "{span:?} is empty");
            previous_end = span.end;
        }
    }

    #[test]
    fn rejects_invalid_documents_with_line_and_column() {
        let cases: &[(&str, u32, u32)] = &[
            (r#"{"a": 1,}"#, 1, 9),
            (r#"{"a": 1 /*x*/}"#, 1, 9),
            (r#"[NaN]"#, 1, 2),
            (r#""\uD800""#, 1, 2),
            (r#""\uDC00""#, 1, 2),
            (r#"{"a":1} x"#, 1, 9),
            ("01", 1, 1),
            ("{\n  \"a\": 1,\n}", 3, 1),
        ];
        for &(text, line, col) in cases {
            let err = Json
                .parse(text, &ParseOpts::default())
                .expect_err("document should be rejected");
            assert_eq!((err.line, err.col), (line, col), "{text:?} -> {err}");
            assert!(err.to_string().starts_with(&format!("{line}:{col}: ")));
        }
    }

    #[test]
    fn rejects_a_document_that_is_only_whitespace() {
        let err = Json
            .parse(" \n\t", &ParseOpts::default())
            .expect_err("empty document");
        assert_eq!(err.msg, "empty document");
    }

    #[test]
    fn scalar_kinds_project_from_lit_without_a_source_span() {
        let mut doc = Doc::new("json");
        doc.src = "True 42".to_string();
        let scalar = |doc: &mut Doc, kind, start, end, lit| {
            doc.push(Node::Scalar {
                kind,
                span: Span::new(start, end),
                lit,
            })
        };
        let null = scalar(&mut doc, ScalarKind::Null, 0, 0, Lit::Null);
        let boolean = scalar(&mut doc, ScalarKind::Bool, 0, 4, Lit::Bool(true));
        let number = scalar(&mut doc, ScalarKind::Int, 5, 7, Lit::Int(42));
        let string = scalar(&mut doc, ScalarKind::Str, 0, 0, Lit::Str("a string".into()));

        let project = |id| {
            let mut sink = PlainSink::new();
            render_node(
                &doc,
                id,
                &RenderOpts {
                    style: Style::Minify,
                    ..Default::default()
                },
                &mut sink,
            )
            .expect("project scalar");
            sink.into_string()
        };
        assert_eq!(project(null), "null");
        assert_eq!(project(boolean), "true");
        assert_eq!(project(number), "42");
        assert_eq!(project(string), "\"a string\"");

        // A canonical value prints even when its source span is empty.
        let empty_number = scalar(&mut doc, ScalarKind::Float, 0, 0, Lit::Float(0.0));
        let mut sink = PlainSink::new();
        render_node(
            &doc,
            empty_number,
            &RenderOpts {
                style: Style::Minify,
                ..Default::default()
            },
            &mut sink,
        )
        .expect("lit projects without a span");
        assert_eq!(sink.into_string(), "0.0");
    }
}
