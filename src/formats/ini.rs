//! INI parsing, rendering and detection.
//!
//! # Tree mapping
//!
//! The document root stays the synthetic [`Node::Root`]. A top-level key is a
//! [`Node::Pair`] with scalar children directly under it; a `[section]` is a
//! pair whose key is the section name and whose value is a [`Node::Map`] of the
//! section's pairs. Full-line `#`/`;` comments are [`Node::Comment`] nodes in
//! document position, and a trailing comment on a key line or a section header
//! is kept as a comment beside the line it belongs to, so it can be written
//! back inline.
//!
//! Keys and values are always [`Node::Scalar`]s with
//! [`ScalarKind::Str`](crate::core::doc::ScalarKind). `key = value` and
//! `key: value` are both accepted; blank lines separate sections and are not
//! part of the tree. Optional quotes around a value are stripped (there are no
//! escapes), and a `#`/`;` that starts a value or follows whitespace starts a
//! trailing comment. There is no interpolation and no backslash continuation:
//! a value that ends in `\` is rejected with `line:col`.
//!
//! A duplicate key in the same section keeps the last value and records a
//! warning diagnostic naming the key and its line in
//! [`Doc::diagnostics`](crate::core::doc::Doc::diagnostics); the CLI prints it
//! to stderr once. A duplicate section header merges into the section that
//! already exists.
//!
//! # Rendering
//!
//! Sections prints in document order, then keys inside them as `key = value`
//! (pretty) or `key=value` (minify), with a blank line between sections only in
//! pretty mode. Comments are kept in both modes. A tree INI cannot express — a
//! nested map, a sequence, an element, or a top-level key placed after a
//! section — is a clear [`RenderError`].

use std::collections::HashMap;

use crate::core::doc::{
    Doc, Lit, Node, NodeId, ScalarKind, Span, TokKind, scalar_text as canonical_scalar,
};
use crate::core::error::{ParseError, RenderError, line_col};
use crate::core::sink::Sink;
use crate::formats::lexer::{MAX_DEPTH, split_lines};
use crate::formats::project::{self, Builder};
use crate::formats::{Format, Options, Sniff};
use crate::render::{RenderOpts, Style};

/// The INI format.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ini;

impl Format for Ini {
    fn name(&self) -> &'static str {
        "ini"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["ini", "cfg"]
    }

    fn sniff(&self, head: &[u8]) -> Sniff {
        sniff_ini(head)
    }

    fn parse(&self, src: &str, _opts: &Options) -> Result<Doc, ParseError> {
        parse_ini(src)
    }

    fn render(&self, doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError> {
        if doc.fmt == "ini" {
            return render_ini(doc, opts, sink);
        }
        let projected = project_ini(doc)?;
        render_ini(&projected, opts, sink)
    }
}

/// Project a foreign tree into INI's map-of-pairs shape.
fn project_ini(source: &Doc) -> Result<Doc, RenderError> {
    let mut builder = Builder::new(source, "ini");
    let Some(map) = root_map(source) else {
        return Err(RenderError::new("INI document root must be a map"));
    };
    let mut path = Vec::new();
    let map = builder.project_ini_map(source, map, true, &mut path)?;
    builder.out.root = map;
    Ok(builder.into_doc())
}

/// The node that acts as a map at the document root: a `Map`, or a `Root` whose
/// children are pairs (INI) or a single `Map` (JSON/YAML/TOML documents).
fn root_map(src: &Doc) -> Option<NodeId> {
    match src.node(src.root)? {
        Node::Map { .. } => Some(src.root),
        Node::Root { .. } => {
            let values: Vec<NodeId> = src
                .children(src.root)
                .iter()
                .copied()
                .filter(|&id| !project::is_root_metadata(src, id))
                .collect();
            if values.len() == 1 && matches!(src.node(values[0]), Some(Node::Map { .. })) {
                Some(values[0])
            } else if !values.is_empty()
                && values
                    .iter()
                    .all(|&id| matches!(src.node(id), Some(Node::Pair { .. })))
            {
                Some(src.root)
            } else {
                None
            }
        }
        _ => None,
    }
}

impl Builder {
    fn project_ini_map(
        &mut self,
        src: &Doc,
        map: NodeId,
        top: bool,
        path: &mut Vec<String>,
    ) -> Result<NodeId, RenderError> {
        let mut children = Vec::new();
        for &child in src.children(map) {
            match src.node(child) {
                Some(Node::Comment { .. }) => children.push(self.copy_leaf(src, child)),
                Some(Node::Pair { key, value }) => {
                    let name = project::key_text(src, *key);
                    path.push(name.clone());
                    let value = self.project_ini_value(src, *value, top, path)?;
                    path.pop();
                    let key = self.synth(&name);
                    children.push(self.pair(key, value));
                }
                _ => {
                    return Err(RenderError::new(format!(
                        "INI cannot express a {} at '{}'",
                        project::kind_name(src, child),
                        project::path_string(path)
                    )));
                }
            }
        }
        Ok(self.map_of(children))
    }

    fn project_ini_value(
        &mut self,
        src: &Doc,
        id: NodeId,
        top: bool,
        path: &mut Vec<String>,
    ) -> Result<NodeId, RenderError> {
        if self.depth >= MAX_DEPTH {
            return Err(project::nested_too_deeply());
        }
        self.depth += 1;
        let result = self.project_ini_value_inner(src, id, top, path);
        self.depth -= 1;
        result
    }

    fn project_ini_value_inner(
        &mut self,
        src: &Doc,
        id: NodeId,
        top: bool,
        path: &mut Vec<String>,
    ) -> Result<NodeId, RenderError> {
        let at = project::path_string(path);
        match src
            .node(id)
            .ok_or_else(|| RenderError::new("node is outside the document"))?
        {
            Node::Scalar {
                kind: ScalarKind::Null,
                ..
            } => Err(RenderError::new(format!(
                "INI cannot express a null value at '{at}'"
            ))),
            Node::Scalar { .. } => Ok(self.copy_leaf(src, id)),
            Node::Raw { span, .. } => {
                if src.fmt == "ini" {
                    Ok(self.copy_leaf(src, id))
                } else {
                    let text = project::raw_text(src, *span).to_string();
                    Ok(self.synth(&text))
                }
            }
            Node::Map { children } if top && !children.is_empty() => {
                self.project_ini_map(src, id, false, path)
            }
            Node::Map { .. } => Err(RenderError::new(format!(
                "INI cannot express a nested section at '{at}'"
            ))),
            Node::Seq { .. } => Err(RenderError::new(format!(
                "INI cannot express a sequence at '{at}'"
            ))),
            Node::Elem { .. } => Err(RenderError::new(format!(
                "INI cannot express an element node at '{at}'"
            ))),
            Node::Comment { .. } => Err(RenderError::new(format!(
                "INI cannot render a comment as a value at '{at}'"
            ))),
            Node::Pair { .. } | Node::Root { .. } => Err(RenderError::new(format!(
                "INI cannot render a {} as a value at '{at}'",
                project::kind_name(src, id)
            ))),
        }
    }
}

/// Low-confidence sniff: the first non-blank, non-comment line is a
/// `[section]` header.
fn sniff_ini(head: &[u8]) -> Sniff {
    let rest = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let lines: Vec<&[u8]> = rest.split(|&byte| byte == b'\n').map(trim_ascii).collect();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        index += 1;
        if line.is_empty() || matches!(line[0], b'#' | b';') {
            continue;
        }
        let header = line.first() == Some(&b'[')
            && line
                .iter()
                .position(|&byte| byte == b']')
                .is_some_and(|close| close > 1);
        if !header {
            return Sniff::NONE;
        }
        // A `[header]` followed by `key =`/`key:` lines is a strong INI
        // signal; a header alone is only weak.
        for &next in &lines[index..] {
            if next.is_empty() || matches!(next[0], b'#' | b';') {
                continue;
            }
            if entry_line(next) {
                return Sniff::LIKELY;
            }
        }
        return Sniff::WEAK;
    }
    Sniff::NONE
}

/// A `key = value` or `key: value` line, for sniffing.
fn entry_line(line: &[u8]) -> bool {
    let Some(separator) = line.iter().position(|&byte| matches!(byte, b'=' | b':')) else {
        return false;
    };
    let key = trim_ascii(&line[..separator]);
    !key.is_empty()
        && key
            .iter()
            .all(|&byte| !matches!(byte, b'[' | b']' | b'#' | b';'))
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while matches!(bytes.first(), Some(b' ' | b'\t' | b'\r')) {
        bytes = &bytes[1..];
    }
    while matches!(bytes.last(), Some(b' ' | b'\t' | b'\r')) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn parse_ini(input: &str) -> Result<Doc, ParseError> {
    let src = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut parser = Parser::new(src);
    for (index, line) in split_lines(src).into_iter().enumerate() {
        parser.line(line.start, line.end, index + 1)?;
    }
    Ok(parser.doc)
}

struct Parser<'a> {
    src: &'a str,
    doc: Doc,
    sections: HashMap<String, NodeId>,
    current: NodeId,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        let mut doc = Doc::new("ini");
        doc.src.push_str(src);
        let current = doc.root;
        Self {
            src,
            doc,
            sections: HashMap::new(),
            current,
        }
    }

    fn line(&mut self, offset: usize, end: usize, number: usize) -> Result<(), ParseError> {
        let bytes = self.src.as_bytes();
        let mut start = offset;
        while start < end && matches!(bytes[start], b' ' | b'\t') {
            start += 1;
        }
        let mut stop = end;
        while stop > start && matches!(bytes[stop - 1], b' ' | b'\t') {
            stop -= 1;
        }
        if start == stop {
            return Ok(());
        }
        match bytes[start] {
            b'#' | b';' => {
                self.comment(Span::new(start, stop));
                Ok(())
            }
            b'[' => self.section(start, stop),
            _ => self.entry(start, stop, number),
        }
    }

    fn comment(&mut self, span: Span) {
        let comment = self.doc.push(Node::Comment { span });
        let current = self.current;
        self.doc.push_child(current, comment);
    }

    fn section(&mut self, start: usize, stop: usize) -> Result<(), ParseError> {
        let bytes = self.src.as_bytes();
        let Some(close_rel) = self.src[start..stop].find(']') else {
            return Err(ParseError::new(
                self.src,
                Span::new(start, stop),
                "unterminated section header",
            ));
        };
        let close = start + close_rel;
        let raw = &self.src[start + 1..close];
        let name = raw.trim();
        if name.is_empty() {
            return Err(ParseError::new(
                self.src,
                Span::new(start, stop),
                "empty section name",
            ));
        }
        let name_offset = start + 1 + (raw.len() - raw.trim_start().len());
        let name_span = Span::new(name_offset, name_offset + name.len());
        let name = name.to_string();

        let mut rest = close + 1;
        while rest < stop && matches!(bytes[rest], b' ' | b'\t') {
            rest += 1;
        }
        let trailing = if rest == stop {
            None
        } else if matches!(bytes[rest], b'#' | b';') {
            Some(Span::new(rest, stop))
        } else {
            return Err(ParseError::new(
                self.src,
                Span::new(rest, rest + 1),
                "unexpected text after a section header",
            ));
        };

        let map = match self.sections.get(&name) {
            Some(&map) => map,
            None => {
                let key = self.doc.push(Node::Scalar {
                    kind: ScalarKind::Str,
                    span: name_span,
                    lit: Lit::Str(name.clone().into_boxed_str()),
                });
                let map = self.doc.push(Node::Map {
                    children: Vec::new(),
                });
                let pair = self.doc.push(Node::Pair { key, value: map });
                let root = self.doc.root;
                self.doc.push_child(root, pair);
                self.sections.insert(name, map);
                map
            }
        };
        if let Some(span) = trailing {
            let comment = self.doc.push(Node::Comment { span });
            self.doc.push_child(map, comment);
        }
        self.current = map;
        Ok(())
    }

    fn entry(&mut self, start: usize, stop: usize, number: usize) -> Result<(), ParseError> {
        let bytes = self.src.as_bytes();
        let Some(separator) = self.src[start..stop].find(['=', ':']) else {
            return Err(ParseError::new(
                self.src,
                Span::new(start, stop),
                "expected 'key = value' or 'key: value'",
            ));
        };
        let separator = start + separator;
        let raw_key = &self.src[start..separator];
        let key = raw_key.trim_end();
        if key.is_empty() {
            return Err(ParseError::new(
                self.src,
                Span::new(start, separator),
                "empty key",
            ));
        }
        let key_span = Span::new(start, start + key.len());
        let key = key.to_string();

        let mut value_start = separator + 1;
        while value_start < stop && matches!(bytes[value_start], b' ' | b'\t') {
            value_start += 1;
        }
        let (value_end, trailing) = scan_value(self.src, value_start, stop)?;
        let raw = self.src[value_start..value_end].trim_end();
        if raw.ends_with('\\') {
            let backslash = value_start + raw.len() - 1;
            return Err(ParseError::new(
                self.src,
                Span::new(backslash, backslash + 1),
                "line continuation is not supported",
            ));
        }
        let value_span = Span::new(value_start, value_start + raw.len());
        let text = unquote(raw).to_string();

        let value = self.doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: value_span,
            lit: Lit::Str(text.into_boxed_str()),
        });
        let existing = self.find_pair(self.current, &key);
        match existing {
            Some(pair) => {
                self.doc.diagnostics.push(format!(
                    "warning: duplicate key '{key}' on line {number}; the last value wins"
                ));
                if let Some(Node::Pair { value: slot, .. }) = self.doc.node_mut(pair) {
                    *slot = value;
                }
            }
            None => {
                let key_node = self.doc.push(Node::Scalar {
                    kind: ScalarKind::Str,
                    span: key_span,
                    lit: Lit::Str(key.into_boxed_str()),
                });
                let pair = self.doc.push(Node::Pair {
                    key: key_node,
                    value,
                });
                let current = self.current;
                self.doc.push_child(current, pair);
            }
        }
        if let Some(span) = trailing {
            self.comment(span);
        }
        Ok(())
    }

    fn find_pair(&self, container: NodeId, key: &str) -> Option<NodeId> {
        self.doc
            .children(container)
            .iter()
            .copied()
            .find(|&child| match self.doc.node(child) {
                Some(Node::Pair { key: node, .. }) => {
                    self.doc.leaf_text(*node).as_deref() == Some(key)
                }
                _ => false,
            })
    }
}

/// Cut a trailing comment from a value; quotes only count when they wrap the
/// whole value. Returns the end of the value and the comment span.
fn scan_value(src: &str, start: usize, end: usize) -> Result<(usize, Option<Span>), ParseError> {
    let bytes = src.as_bytes();
    let quoted = start < end && matches!(bytes[start], b'"' | b'\'');
    let scan_from = if quoted {
        let quote = bytes[start];
        let Some(close_rel) = src[start + 1..end].find(char::from(quote)) else {
            return Err(ParseError::new(
                src,
                Span::new(start, start + 1),
                "unterminated quoted value",
            ));
        };
        start + 1 + close_rel + 1
    } else {
        start
    };
    let mut index = scan_from;
    while index < end {
        let marker = matches!(bytes[index], b'#' | b';');
        let boundary = index == start || matches!(bytes[index - 1], b' ' | b'\t');
        if marker && boundary {
            return Ok((index, Some(Span::new(index, end))));
        }
        index += 1;
    }
    Ok((end, None))
}

fn unquote(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    if raw.len() >= 2 && matches!(bytes[0], b'"' | b'\'') && bytes[raw.len() - 1] == bytes[0] {
        &raw[1..raw.len() - 1]
    } else {
        raw
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

struct Out<'a> {
    sink: &'a mut dyn Sink,
    pretty: bool,
    wrote_line: bool,
}

impl<'a> Out<'a> {
    fn break_line(&mut self, blank: bool) {
        if self.wrote_line {
            self.sink.text("\n");
            if blank {
                self.sink.text("\n");
            }
        }
        self.wrote_line = true;
    }

    fn text(&mut self, text: &str) {
        self.sink.text(text);
    }

    fn tok(&mut self, kind: TokKind, text: &str) {
        self.sink.tok(kind, text);
    }
}

fn render_ini(doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError> {
    let children = match doc.node(doc.root) {
        Some(Node::Root { children } | Node::Map { children }) => children,
        _ => {
            return Err(RenderError::new(
                "INI document root must be a root or a map",
            ));
        }
    };
    let mut out = Out {
        sink,
        pretty: matches!(opts.style, Style::Pretty { .. }),
        wrote_line: false,
    };
    render_body(doc, children, &mut out, true)
}

fn render_body(
    doc: &Doc,
    children: &[NodeId],
    out: &mut Out<'_>,
    top: bool,
) -> Result<(), RenderError> {
    let mut seen_section = false;
    let mut previous: Option<NodeId> = None;
    for &child in children {
        match doc.node(child) {
            Some(Node::Comment { span }) => {
                let inline = previous.is_some_and(|prev| is_inline_after(doc, prev, child));
                if inline {
                    out.text(" ");
                } else {
                    out.break_line(false);
                }
                out.tok(TokKind::Comment, doc.slice(*span));
            }
            Some(Node::Pair { key, value }) => match doc.node(*value) {
                Some(Node::Map { children: inner }) if top => {
                    seen_section = true;
                    out.break_line(out.pretty);
                    let name = section_name(doc, *key)?;
                    out.tok(TokKind::Punct, "[");
                    out.tok(TokKind::Key, &name);
                    out.tok(TokKind::Punct, "]");
                    let skip = write_header_comment(doc, *key, inner, out);
                    render_body(doc, &inner[skip..], out, false)?;
                }
                Some(Node::Map { .. }) => {
                    return Err(RenderError::new("INI cannot express a nested section"));
                }
                Some(Node::Seq { .. }) => {
                    return Err(RenderError::new("INI cannot express a nested sequence"));
                }
                Some(Node::Elem { .. }) => {
                    return Err(RenderError::new("INI cannot express an element node"));
                }
                Some(Node::Comment { .. }) => {
                    return Err(RenderError::new("INI cannot render a comment as a value"));
                }
                Some(Node::Pair { .. } | Node::Root { .. }) => {
                    return Err(RenderError::new("INI cannot render this node as a value"));
                }
                Some(Node::Scalar { .. } | Node::Raw { .. }) => {
                    if top && seen_section {
                        return Err(RenderError::new(
                            "INI cannot express a top-level key after a section",
                        ));
                    }
                    out.break_line(false);
                    let name = key_name(doc, *key)?;
                    out.tok(TokKind::Key, &name);
                    let text = value_text(doc, *value)?;
                    if text.is_empty() {
                        out.tok(TokKind::Punct, if out.pretty { " =" } else { "=" });
                    } else {
                        out.tok(TokKind::Punct, if out.pretty { " = " } else { "=" });
                        out.tok(TokKind::Str, &quote_value(&text)?);
                    }
                }
                None => return Err(RenderError::new("INI value is outside the document")),
            },
            Some(_) => {
                return Err(RenderError::new(
                    "INI container holds something that is not a key or comment",
                ));
            }
            None => return Err(RenderError::new("INI node is outside the document")),
        }
        previous = Some(child);
    }
    Ok(())
}

/// Write a comment that shared the header line, and report how many leading
/// children to skip. The parser attaches such a comment as the section map's
/// first child.
fn write_header_comment(doc: &Doc, key: NodeId, inner: &[NodeId], out: &mut Out<'_>) -> usize {
    let Some(&first) = inner.first() else {
        return 0;
    };
    if let Some(Node::Comment { span }) = doc.node(first) {
        let header_line = line_col(&doc.src, doc.span(key).start as usize).0;
        if line_col(&doc.src, span.start as usize).0 == header_line {
            out.text(" ");
            out.tok(TokKind::Comment, doc.slice(*span));
            return 1;
        }
    }
    0
}

fn is_inline_after(doc: &Doc, previous: NodeId, comment: NodeId) -> bool {
    let span = doc.span(previous);
    let Some(Node::Comment { span: comment_span }) = doc.node(comment) else {
        return false;
    };
    comment_span.start >= span.end
        && line_col(&doc.src, comment_span.start as usize).0
            == line_col(&doc.src, span.end as usize).0
}

fn section_name(doc: &Doc, key: NodeId) -> Result<String, RenderError> {
    let name = scalar_text(doc, key)?;
    if name.is_empty() || name.contains(['[', ']', '\n', '\r']) {
        return Err(RenderError::new(
            "INI section names cannot be empty or contain brackets or newlines",
        ));
    }
    Ok(name)
}

fn key_name(doc: &Doc, key: NodeId) -> Result<String, RenderError> {
    let name = scalar_text(doc, key)?;
    if name.is_empty() || name.contains(['=', ':', '\n', '\r']) {
        return Err(RenderError::new(
            "INI keys cannot be empty or contain '=' or ':'",
        ));
    }
    Ok(name)
}

fn value_text(doc: &Doc, id: NodeId) -> Result<String, RenderError> {
    scalar_text(doc, id)
}

fn scalar_text(doc: &Doc, id: NodeId) -> Result<String, RenderError> {
    match doc.node(id) {
        Some(Node::Scalar { .. }) => Ok(canonical_scalar(doc, id)?.into_owned()),
        Some(Node::Raw { span, .. }) => Ok(doc.slice(*span).to_string()),
        Some(_) => Err(RenderError::new("INI keys and values must be scalars")),
        None => Err(RenderError::new("INI node is outside the document")),
    }
}

/// Quote a value the parser would otherwise trim, split or read as a comment.
fn quote_value(text: &str) -> Result<String, RenderError> {
    if text.contains(['\n', '\r']) {
        return Err(RenderError::new("INI values must stay on one line"));
    }
    let needs = text.is_empty()
        || text.trim() != text
        || text.ends_with('\\')
        || text.starts_with(['"', '\''])
        || has_comment_marker(text);
    if !needs {
        return Ok(text.to_string());
    }
    if !text.contains('"') {
        Ok(format!("\"{text}\""))
    } else if !text.contains('\'') {
        Ok(format!("'{text}'"))
    } else {
        Err(RenderError::new(
            "INI cannot quote a value containing both ' and \"",
        ))
    }
}

fn has_comment_marker(text: &str) -> bool {
    let mut previous_is_space = true;
    for ch in text.chars() {
        if matches!(ch, '#' | ';') && previous_is_space {
            return true;
        }
        previous_is_space = ch.is_whitespace();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::sink::PlainSink;

    fn parse(input: &str) -> Doc {
        Ini.parse(input, &Options::default())
            .unwrap_or_else(|err| panic!("{input:?}: {err}"))
    }

    fn render(doc: &Doc, style: Style) -> String {
        let mut sink = PlainSink::new();
        Ini.render(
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

    fn value(doc: &Doc, section: Option<&str>, key: &str) -> String {
        let container = match section {
            Some(name) => doc
                .children(doc.root)
                .iter()
                .find_map(|&child| match doc.node(child) {
                    Some(Node::Pair { key: k, value })
                        if doc.leaf_text(*k).as_deref() == Some(name) =>
                    {
                        Some(*value)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing section {name}")),
            None => doc.root,
        };
        doc.children(container)
            .iter()
            .find_map(|&child| match doc.node(child) {
                Some(Node::Pair { key: k, value }) if doc.leaf_text(*k).as_deref() == Some(key) => {
                    Some(doc.leaf_text(*value).unwrap_or_default().into_owned())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing {key}"))
    }

    #[test]
    fn reads_sections_both_separators_and_comments() {
        let doc =
            parse("# top\nname = dq\n\n[server] ; web\nhost: localhost  # loop\nport = 8080\n");
        assert_eq!(value(&doc, None, "name"), "dq");
        assert_eq!(value(&doc, Some("server"), "host"), "localhost");
        assert_eq!(value(&doc, Some("server"), "port"), "8080");
        let pretty = render(&doc, Style::Pretty { indent: 2 });
        assert!(pretty.contains("# top"), "{pretty}");
        assert!(pretty.contains("; web"), "{pretty}");
        assert!(pretty.contains("# loop"), "{pretty}");
        assert!(pretty.contains("[server] ; web"), "{pretty}");
    }

    #[test]
    fn duplicates_last_win_and_sections_merge() {
        let doc = parse("[a]\nx = 1\nx = 2\n[a]\ny = 3\n");
        assert_eq!(doc.diagnostics.len(), 1);
        assert!(
            doc.diagnostics[0].contains("duplicate key 'x' on line 3"),
            "{:?}",
            doc.diagnostics
        );
        assert_eq!(value(&doc, Some("a"), "x"), "2");
        assert_eq!(value(&doc, Some("a"), "y"), "3");
        // One section pair, not two.
        let sections = doc
            .children(doc.root)
            .iter()
            .filter(|&&child| {
                matches!(doc.node(child), Some(Node::Pair { value, .. }) if matches!(doc.node(*value), Some(Node::Map { .. })))
            })
            .count();
        assert_eq!(sections, 1);
    }

    #[test]
    fn rejects_continuation_with_a_position() {
        let err = Ini
            .parse("a = 1\nb = x\\\n", &Options::default())
            .expect_err("continuation");
        assert_eq!((err.line, err.col), (2, 6), "{err}");
        assert!(err.msg.contains("continuation"), "{err}");
    }

    #[test]
    fn quoted_values_lose_their_quotes() {
        let doc = parse("a = \"x ; y\"\nb = 'plain'\n");
        assert_eq!(value(&doc, None, "a"), "x ; y");
        assert_eq!(value(&doc, None, "b"), "plain");
    }

    #[test]
    fn renders_pretty_minify_and_round_trips() {
        let doc = parse("# c\na = 1\n[x]\nk = v\nq = \"a ; b\"\n");
        let pretty = render(&doc, Style::Pretty { indent: 2 });
        assert_eq!(pretty, "# c\na = 1\n\n[x]\nk = v\nq = \"a ; b\"");
        let minified = render(&doc, Style::Minify);
        assert_eq!(minified, "# c\na=1\n[x]\nk=v\nq=\"a ; b\"");
        let again = parse(&pretty);
        assert_eq!(render(&again, Style::Pretty { indent: 2 }), pretty);
        assert_eq!(render(&again, Style::Minify), minified);
    }

    #[test]
    fn unrepresentable_trees_are_render_errors() {
        let mut doc = Doc::new("ini");
        let root = doc.root;
        let key = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::EMPTY,
            lit: Lit::Str("k".into()),
        });
        let seq = doc.push(Node::Seq {
            children: Vec::new(),
        });
        let pair = doc.push(Node::Pair { key, value: seq });
        doc.push_child(root, pair);
        let err = Ini
            .render(&doc, &RenderOpts::default(), &mut PlainSink::new())
            .expect_err("sequence");
        assert!(err.msg.contains("sequence"), "{err}");
    }

    #[test]
    fn sniff_finds_a_header_line() {
        assert_eq!(Ini.sniff(b"[server]\nhost = x\n"), Sniff::LIKELY);
        assert_eq!(Ini.sniff(b"[server]\nhost: x\n"), Sniff::LIKELY);
        assert_eq!(Ini.sniff(b"# c\n\n; d\n[server]\n"), Sniff::WEAK);
        assert_eq!(Ini.sniff(b"key = value\n"), Sniff::NONE);
        assert_eq!(Ini.sniff(b"[]\n"), Sniff::NONE);
        assert_eq!(Ini.sniff(b""), Sniff::NONE);
    }
}
