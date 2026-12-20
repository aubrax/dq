//! TOML 1.0 parsing, rendering and sniffing (v1 subset).
//!
//! # Tree mapping
//!
//! TOML has no single top-level object, so the document root is a [`Node::Map`]
//! (`Doc::root`) whose children are the top-level pairs; the arena's synthetic
//! `Root` at index 0 stays empty. A table is a [`Node::Pair`] whose value is a
//! `Map`, an array of tables is a pair whose value is a `Seq` of `Map`s, and an
//! inline table is also a `Map`; arrays are `Seq`s. Scalars are `Str`, `Int`,
//! `Float` or `Bool`. Date-times (`YYYY-MM-DD`, local/offset date-time and
//! local time) are [`Node::Raw`] holding their source text, so they are
//! queried and re-emitted verbatim. `#` comments are [`Node::Comment`] nodes
//! in document position.
//!
//! Dotted keys (`a.b.c = 1`) expand into nested `Map`s while parsing. The
//! renderer may therefore emit nested `[a]` / `[a.b]` tables instead of the
//! original dotted line; the tree signature still round-trips. Inline tables
//! are detected from the source position of their first key (`{ … }`) and keep
//! their inline spelling when they had keys; an empty inline table `{}` cannot
//! be told from an empty table and renders as a table header.
//!
//! Comments inside an array are kept as `Seq` children so pretty output can
//! reproduce them. Minified output drops every comment: TOML has no inline
//! comment form, and a `#` would otherwise swallow the rest of the line.
//!
//! # Scope and rejections
//!
//! Supported: tables, array-of-tables, implicit and dotted keys, inline tables,
//! arrays (with trailing commas), single- and multi-line basic and literal
//! strings (including the line-ending backslash), integers in decimal/hex/octal/
//! binary with underscores, floats and the special floats `inf`/`nan`.
//!
//! Rejected with `line:col`: duplicate keys, redefined tables, `null`, invalid
//! escapes, mixing dotted keys with a table definition of the same key, and
//! unterminated strings, arrays, inline tables or table headers.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::core::doc::{Doc, Lit, Node, NodeId, ScalarKind, Span, TokKind};
use crate::core::error::{ParseError, RenderError};
use crate::core::sink::Sink;
use crate::formats::lexer::MAX_DEPTH;
use crate::formats::project::{self, Builder as ProjectBuilder};
use crate::formats::{Format, ParseOpts, Sniff};
use crate::render::{MAX_INDENT, RenderOpts, Style};

/// Arrays wider than this in pretty mode are broken one item per line.
const INLINE_WIDTH: usize = 80;

/// The TOML format.
#[derive(Clone, Copy, Debug, Default)]
pub struct Toml;

impl Format for Toml {
    fn name(&self) -> &'static str {
        "toml"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["toml"]
    }

    fn sniff(&self, head: &[u8]) -> Sniff {
        sniff_toml(head)
    }

    fn parse(&self, src: &str, _opts: &ParseOpts) -> Result<Doc, ParseError> {
        parse_toml(src)
    }

    fn render(&self, doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError> {
        if doc.fmt == "toml" {
            return render_document(doc, opts, sink);
        }
        let projected = project_toml(doc)?;
        render_document(&projected, opts, sink)
    }
}

/// Project a foreign tree into TOML's table shape.
fn project_toml(source: &Doc) -> Result<Doc, RenderError> {
    let mut builder = ProjectBuilder::new(source, "toml");
    let map = builder.project_toml_root(source)?;
    builder.out.root = map;
    Ok(builder.into_doc())
}

impl ProjectBuilder {
    fn project_toml_root(&mut self, src: &Doc) -> Result<NodeId, RenderError> {
        let mut path = Vec::new();
        match src.node(src.root) {
            Some(Node::Root { .. }) => {
                let values: Vec<NodeId> = src
                    .children(src.root)
                    .iter()
                    .copied()
                    .filter(|&id| !project::is_root_metadata(src, id))
                    .collect();
                let all_pairs = !values.is_empty()
                    && values
                        .iter()
                        .all(|&id| matches!(src.node(id), Some(Node::Pair { .. })));
                if all_pairs {
                    self.project_toml_map(src, src.root, &mut path)
                } else if values.len() == 1 {
                    match src.node(values[0]) {
                        Some(Node::Map { .. }) => self.project_toml_map(src, values[0], &mut path),
                        Some(Node::Elem { name, .. }) => Err(RenderError::new(format!(
                            "TOML cannot represent an element node '{}' at the document root",
                            project::key_text(src, *name)
                        ))),
                        _ => Err(RenderError::new(
                            "TOML document root must be a table (a map)",
                        )),
                    }
                } else if values.is_empty() {
                    Ok(self.map_of(Vec::new()))
                } else {
                    Err(RenderError::new(
                        "TOML document root must be a table (a map)",
                    ))
                }
            }
            Some(Node::Map { .. }) => self.project_toml_map(src, src.root, &mut path),
            Some(Node::Elem { name, .. }) => Err(RenderError::new(format!(
                "TOML cannot represent an element node '{}' at the document root",
                project::key_text(src, *name)
            ))),
            _ => Err(RenderError::new(
                "TOML document root must be a table (a map)",
            )),
        }
    }

    fn project_toml_map(
        &mut self,
        src: &Doc,
        map: NodeId,
        path: &mut Vec<String>,
    ) -> Result<NodeId, RenderError> {
        let mut children = Vec::new();
        for &child in src.children(map) {
            let Some(Node::Pair { key, value }) = src.node(child) else {
                return Err(RenderError::new(format!(
                    "TOML cannot represent a {} inside '{}'",
                    project::kind_name(src, child),
                    project::path_string(path)
                )));
            };
            let name = project::key_text(src, *key);
            path.push(name.clone());
            let value = self.project_toml_value(src, *value, path)?;
            path.pop();
            let key = self.synth(&name);
            children.push(self.pair(key, value));
        }
        Ok(self.map_of(children))
    }

    fn project_toml_value(
        &mut self,
        src: &Doc,
        id: NodeId,
        path: &mut Vec<String>,
    ) -> Result<NodeId, RenderError> {
        if self.depth >= MAX_DEPTH {
            return Err(project::nested_too_deeply());
        }
        self.depth += 1;
        let result = self.project_toml_value_inner(src, id, path);
        self.depth -= 1;
        result
    }

    fn project_toml_value_inner(
        &mut self,
        src: &Doc,
        id: NodeId,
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
                "TOML cannot represent a null value at '{at}'"
            ))),
            Node::Scalar { .. } => Ok(self.copy_leaf(src, id)),
            Node::Raw { span, .. } => {
                let text = project::raw_text(src, *span);
                if src.fmt == "toml" && is_toml_datetime(text) {
                    Ok(self.copy_leaf(src, id))
                } else {
                    Err(RenderError::new(format!(
                        "TOML cannot represent the raw value '{text}' at '{at}'"
                    )))
                }
            }
            Node::Map { .. } => self.project_toml_map(src, id, path),
            Node::Seq { .. } => {
                let mut children = Vec::new();
                for (index, &child) in src.children(id).iter().enumerate() {
                    path.push(format!("[{index}]"));
                    let value = self.project_toml_value(src, child, path)?;
                    path.pop();
                    children.push(value);
                }
                Ok(self.seq_of(children))
            }
            Node::Comment { .. } => Err(RenderError::new(format!(
                "TOML cannot represent a comment at '{at}'"
            ))),
            Node::Elem { name, .. } => Err(RenderError::new(format!(
                "TOML cannot represent an element node '{}' at '{at}'",
                project::key_text(src, *name)
            ))),
            Node::Pair { .. } => Err(RenderError::new(format!(
                "TOML cannot represent a bare pair at '{at}'"
            ))),
            Node::Root { .. } => Err(RenderError::new(
                "TOML cannot represent a nested document root",
            )),
        }
    }
}

/// A TOML date, time or date-time is the one untyped token TOML can re-emit.
fn is_toml_datetime(text: &str) -> bool {
    let bytes = text.as_bytes();
    let date = bytes.len() >= 10
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit);
    let time = bytes.len() >= 8
        && bytes[..2].iter().all(u8::is_ascii_digit)
        && bytes[2] == b':'
        && bytes[3..5].iter().all(u8::is_ascii_digit)
        && bytes[5] == b':'
        && bytes[6..8].iter().all(u8::is_ascii_digit);
    date || time
}

#[cfg(test)]
mod projection_tests {
    use super::*;

    #[test]
    fn recognises_toml_datetimes() {
        assert!(is_toml_datetime("1979-05-27"));
        assert!(is_toml_datetime("07:32:00"));
        assert!(is_toml_datetime("1979-05-27T07:32:00Z"));
        assert!(!is_toml_datetime("hello"));
        assert!(!is_toml_datetime("1"));
    }
}

/// Sniff TOML: a bare `key = value` line is weak; a first non-blank line that
/// is a `[table]` header followed by `key = value` lines is likely. A header
/// alone is not enough, because JSON arrays start with `[` too.
fn sniff_toml(head: &[u8]) -> Sniff {
    let rest = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let lines: Vec<&[u8]> = rest.split(|&byte| byte == b'\n').map(trim_ascii).collect();
    let Some(first) = lines
        .iter()
        .position(|line| !line.is_empty() && line[0] != b'#')
    else {
        return Sniff::NONE;
    };
    if table_header(lines[first]) {
        for &line in &lines[first + 1..] {
            if line.is_empty() || line[0] == b'#' {
                continue;
            }
            if key_value(line) {
                return Sniff::LIKELY;
            }
        }
        return Sniff::NONE;
    }
    if key_value(lines[first]) {
        return Sniff::WEAK;
    }
    Sniff::NONE
}

fn key_value(line: &[u8]) -> bool {
    let Some(eq) = line.iter().position(|&byte| byte == b'=') else {
        return false;
    };
    plausible_key(trim_ascii(&line[..eq]))
}

fn table_header(line: &[u8]) -> bool {
    let mut rest = match line.strip_prefix(b"[") {
        Some(rest) => rest,
        None => return false,
    };
    if let Some(inner) = rest.strip_prefix(b"[") {
        rest = inner;
        let Some(close) = rest.iter().position(|&byte| byte == b']') else {
            return false;
        };
        if rest.get(close + 1) != Some(&b']') {
            return false;
        }
        let name = trim_ascii(&rest[..close]);
        return plausible_header_name(name);
    }
    let Some(close) = rest.iter().position(|&byte| byte == b']') else {
        return false;
    };
    let name = trim_ascii(&rest[..close]);
    let after = trim_ascii(&rest[close + 1..]);
    (after.is_empty() || after.first() == Some(&b'#')) && plausible_header_name(name)
}

fn plausible_header_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.iter().all(|&byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b' ' | b'"' | b'\'')
        })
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

fn plausible_key(key: &[u8]) -> bool {
    if key.is_empty() {
        return false;
    }
    if matches!(key.first(), Some(b'"' | b'\'')) {
        return matches!(key.last(), Some(b'"' | b'\'')) && key.len() >= 2;
    }
    key.iter()
        .all(|&byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn parse_toml(input: &str) -> Result<Doc, ParseError> {
    let src = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut parser = Parser::new(src);
    let mut builder = Builder::new(src);

    loop {
        parser.skip_ws_nl();
        if parser.peek().is_none() {
            break;
        }
        match parser.peek() {
            Some(b'#') => {
                let span = parser.parse_comment();
                builder.attach_comment(span);
                parser.eat_newline();
            }
            Some(b'[') => {
                let header = parser.parse_header()?;
                builder.enter_table(&header, src)?;
                parser.finish_line(&mut builder)?;
            }
            _ => {
                let path = parser.parse_key_path()?;
                parser.skip_ws();
                if !parser.eat(b'=') {
                    return Err(parser.err_here("expected '=' after the key"));
                }
                parser.skip_ws();
                let value = parse_value(&mut parser, &mut builder, 0)?;
                builder.insert_keyval(&path, value, src)?;
                parser.finish_line(&mut builder)?;
            }
        }
    }
    Ok(builder.doc)
}

/// One key segment, with its decoded text and source span.
#[derive(Clone, Debug)]
struct Key {
    span: Span,
    text: String,
}

struct Header {
    path: Vec<Key>,
    array: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableState {
    /// Defined by a `[table]` or `[[table]]` header.
    Explicit,
    /// Created only as a parent while descending a header path.
    Implicit,
    /// Created as an intermediate by a dotted key.
    Dotted,
    /// Defined by an inline table value.
    Inline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Map,
    AotSeq,
    StaticSeq,
    Scalar,
    Other,
}

/// Builds the document while keeping the table bookkeeping the tree cannot
/// carry (which `Map`s were declared, and which `Seq`s are arrays of tables).
struct Builder {
    doc: Doc,
    state: HashMap<NodeId, TableState>,
    aot: HashSet<NodeId>,
    current: NodeId,
}

impl Builder {
    fn new(src: &str) -> Self {
        let mut doc = Doc::new("toml");
        doc.src.push_str(src);
        let root = doc.push(Node::Map {
            children: Vec::new(),
        });
        doc.root = root;
        let mut state = HashMap::new();
        state.insert(root, TableState::Explicit);
        Self {
            doc,
            state,
            aot: HashSet::new(),
            current: root,
        }
    }

    fn key_node(&mut self, key: &Key) -> NodeId {
        self.doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: key.span,
            lit: Lit::Str(key.text.clone().into_boxed_str()),
        })
    }

    fn attach_comment(&mut self, span: Span) {
        let comment = self.doc.push(Node::Comment { span });
        let current = self.current;
        self.doc.push_child(current, comment);
    }

    fn find_pair(&self, map: NodeId, name: &str) -> Option<(NodeId, NodeId)> {
        for &child in self.doc.children(map) {
            if let Some(Node::Pair { key, value }) = self.doc.node(child)
                && self.doc.leaf_text(*key).as_deref() == Some(name)
            {
                return Some((child, *value));
            }
        }
        None
    }

    fn shape(&self, id: NodeId) -> Shape {
        match self.doc.node(id) {
            Some(Node::Map { .. }) => Shape::Map,
            Some(Node::Seq { .. }) => {
                if self.aot.contains(&id) {
                    Shape::AotSeq
                } else {
                    Shape::StaticSeq
                }
            }
            Some(Node::Scalar { .. } | Node::Raw { .. }) => Shape::Scalar,
            _ => Shape::Other,
        }
    }

    fn last_aot_map(&self, seq: NodeId) -> Option<NodeId> {
        self.doc
            .children(seq)
            .iter()
            .rev()
            .copied()
            .find(|&child| matches!(self.doc.node(child), Some(Node::Map { .. })))
    }

    /// Insert a (possibly dotted) key/value pair into `map`.
    fn insert_keyval_at(
        &mut self,
        map: NodeId,
        path: &[Key],
        value: NodeId,
        src: &str,
    ) -> Result<(), ParseError> {
        let mut container = map;
        for (index, key) in path.iter().enumerate() {
            let last = index + 1 == path.len();
            match self.find_pair(container, &key.text) {
                None => {
                    let key_node = self.key_node(key);
                    if last {
                        let pair = self.doc.push(Node::Pair {
                            key: key_node,
                            value,
                        });
                        self.doc.push_child(container, pair);
                    } else {
                        let inner = self.doc.push(Node::Map {
                            children: Vec::new(),
                        });
                        self.state.insert(inner, TableState::Dotted);
                        let pair = self.doc.push(Node::Pair {
                            key: key_node,
                            value: inner,
                        });
                        self.doc.push_child(container, pair);
                        container = inner;
                    }
                }
                Some((_, existing)) => {
                    if last {
                        return Err(ParseError::new(
                            src,
                            key.span,
                            format!("duplicate key '{}'", key.text),
                        ));
                    }
                    match self.shape(existing) {
                        Shape::Map => {
                            let state = self
                                .state
                                .get(&existing)
                                .copied()
                                .unwrap_or(TableState::Explicit);
                            if state != TableState::Dotted {
                                return Err(ParseError::new(
                                    src,
                                    key.span,
                                    format!("cannot extend table '{}' with a dotted key", key.text),
                                ));
                            }
                            container = existing;
                        }
                        Shape::AotSeq => {
                            container = self.last_aot_map(existing).ok_or_else(|| {
                                ParseError::new(src, key.span, "array of tables has no element")
                            })?;
                        }
                        _ => {
                            return Err(ParseError::new(
                                src,
                                key.span,
                                format!("key '{}' already has a value", key.text),
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn insert_keyval(&mut self, path: &[Key], value: NodeId, src: &str) -> Result<(), ParseError> {
        let current = self.current;
        self.insert_keyval_at(current, path, value, src)
    }

    /// Descend (or create) the header path and make its last segment the
    /// current table.
    fn enter_table(&mut self, header: &Header, src: &str) -> Result<(), ParseError> {
        let mut container = self.doc.root;
        for (index, key) in header.path.iter().enumerate() {
            let last = index + 1 == header.path.len();
            match self.find_pair(container, &key.text) {
                None => {
                    let key_node = self.key_node(key);
                    if last {
                        if header.array {
                            let map = self.doc.push(Node::Map {
                                children: Vec::new(),
                            });
                            self.state.insert(map, TableState::Explicit);
                            let seq = self.doc.push(Node::Seq {
                                children: vec![map],
                            });
                            self.aot.insert(seq);
                            let pair = self.doc.push(Node::Pair {
                                key: key_node,
                                value: seq,
                            });
                            self.doc.push_child(container, pair);
                            self.current = map;
                        } else {
                            let map = self.doc.push(Node::Map {
                                children: Vec::new(),
                            });
                            self.state.insert(map, TableState::Explicit);
                            let pair = self.doc.push(Node::Pair {
                                key: key_node,
                                value: map,
                            });
                            self.doc.push_child(container, pair);
                            self.current = map;
                        }
                    } else {
                        let inner = self.doc.push(Node::Map {
                            children: Vec::new(),
                        });
                        self.state.insert(inner, TableState::Implicit);
                        let pair = self.doc.push(Node::Pair {
                            key: key_node,
                            value: inner,
                        });
                        self.doc.push_child(container, pair);
                        container = inner;
                    }
                }
                Some((_, existing)) => {
                    if last {
                        if header.array {
                            match self.shape(existing) {
                                Shape::AotSeq => {
                                    let map = self.doc.push(Node::Map {
                                        children: Vec::new(),
                                    });
                                    self.state.insert(map, TableState::Explicit);
                                    self.doc.push_child(existing, map);
                                    self.current = map;
                                }
                                Shape::StaticSeq => {
                                    return Err(ParseError::new(
                                        src,
                                        key.span,
                                        format!(
                                            "cannot redefine array '{}' as an array of tables",
                                            key.text
                                        ),
                                    ));
                                }
                                _ => {
                                    return Err(ParseError::new(
                                        src,
                                        key.span,
                                        format!(
                                            "cannot redefine '{}' as an array of tables",
                                            key.text
                                        ),
                                    ));
                                }
                            }
                        } else {
                            match self.shape(existing) {
                                Shape::Map => {
                                    let state = self
                                        .state
                                        .get(&existing)
                                        .copied()
                                        .unwrap_or(TableState::Explicit);
                                    match state {
                                        TableState::Explicit => {
                                            return Err(ParseError::new(
                                                src,
                                                key.span,
                                                format!(
                                                    "table '{}' is defined more than once",
                                                    key.text
                                                ),
                                            ));
                                        }
                                        TableState::Dotted => {
                                            return Err(ParseError::new(
                                                src,
                                                key.span,
                                                format!(
                                                    "table '{}' was already defined by a dotted key",
                                                    key.text
                                                ),
                                            ));
                                        }
                                        TableState::Inline => {
                                            return Err(ParseError::new(
                                                src,
                                                key.span,
                                                format!(
                                                    "inline table '{}' cannot be extended",
                                                    key.text
                                                ),
                                            ));
                                        }
                                        TableState::Implicit => {
                                            self.state.insert(existing, TableState::Explicit);
                                            self.current = existing;
                                        }
                                    }
                                }
                                Shape::AotSeq => {
                                    return Err(ParseError::new(
                                        src,
                                        key.span,
                                        format!(
                                            "cannot redefine array of tables '{}' as a table",
                                            key.text
                                        ),
                                    ));
                                }
                                _ => {
                                    return Err(ParseError::new(
                                        src,
                                        key.span,
                                        format!("key '{}' already has a value", key.text),
                                    ));
                                }
                            }
                        }
                    } else {
                        match self.shape(existing) {
                            Shape::Map => {
                                let state = self
                                    .state
                                    .get(&existing)
                                    .copied()
                                    .unwrap_or(TableState::Explicit);
                                if state == TableState::Inline {
                                    return Err(ParseError::new(
                                        src,
                                        key.span,
                                        format!("inline table '{}' cannot be extended", key.text),
                                    ));
                                }
                                if state == TableState::Dotted {
                                    return Err(ParseError::new(
                                        src,
                                        key.span,
                                        format!(
                                            "cannot mix dotted key and table definition of '{}'",
                                            key.text
                                        ),
                                    ));
                                }
                                container = existing;
                            }
                            Shape::AotSeq => {
                                container = self.last_aot_map(existing).ok_or_else(|| {
                                    ParseError::new(src, key.span, "array of tables has no element")
                                })?;
                            }
                            _ => {
                                return Err(ParseError::new(
                                    src,
                                    key.span,
                                    format!("key '{}' already has a value", key.text),
                                ));
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// A byte scanner over the source. Positions always fall on ASCII delimiters,
/// so every span it reports starts on a character boundary.
struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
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

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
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

    fn starts_with(&self, text: &str) -> bool {
        self.src[self.pos..].starts_with(text)
    }

    fn err_at(&self, offset: usize, msg: impl Into<String>) -> ParseError {
        let start = offset.min(self.bytes.len());
        let end = (start + 1).min(self.bytes.len());
        ParseError::new(self.src, Span::new(start, end), msg)
    }

    fn err_here(&self, msg: impl Into<String>) -> ParseError {
        self.err_at(self.pos, msg)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.bump();
        }
    }

    fn skip_ws_nl(&mut self) {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\n') => self.bump(),
                Some(b'\r') if self.peek_at(1) == Some(b'\n') => self.pos += 2,
                _ => break,
            }
        }
    }

    fn eat_newline(&mut self) -> bool {
        match self.peek() {
            Some(b'\n') => {
                self.bump();
                true
            }
            Some(b'\r') if self.peek_at(1) == Some(b'\n') => {
                self.pos += 2;
                true
            }
            _ => false,
        }
    }

    fn parse_comment(&mut self) -> Span {
        let start = self.pos;
        self.bump(); // '#'
        while let Some(byte) = self.peek() {
            if matches!(byte, b'\n' | b'\r') {
                break;
            }
            self.bump();
        }
        Span::new(start, self.pos)
    }

    /// Spaces, an optional comment, then a newline or end of input.
    fn finish_line(&mut self, builder: &mut Builder) -> Result<(), ParseError> {
        self.skip_ws();
        if self.peek() == Some(b'#') {
            let span = self.parse_comment();
            builder.attach_comment(span);
        }
        self.skip_ws();
        if self.peek().is_none() || self.eat_newline() {
            Ok(())
        } else {
            Err(self.err_here("expected a newline after the statement"))
        }
    }

    fn parse_header(&mut self) -> Result<Header, ParseError> {
        let open = self.pos;
        self.bump(); // '['
        let array = self.eat(b'[');
        self.skip_ws();
        let path = self.parse_key_path()?;
        self.skip_ws();
        if array {
            if self.starts_with("]]") {
                self.pos += 2;
            } else {
                return Err(self.err_at(open, "unterminated array-of-tables header"));
            }
        } else if !self.eat(b']') {
            return Err(self.err_at(open, "unterminated table header"));
        }
        Ok(Header { path, array })
    }

    fn parse_key_path(&mut self) -> Result<Vec<Key>, ParseError> {
        let mut path = Vec::new();
        loop {
            path.push(self.parse_key()?);
            let checkpoint = self.pos;
            self.skip_ws();
            if self.eat(b'.') {
                self.skip_ws();
                continue;
            }
            self.pos = checkpoint;
            break;
        }
        Ok(path)
    }

    fn parse_key(&mut self) -> Result<Key, ParseError> {
        match self.peek() {
            Some(b'"') => {
                if self.starts_with("\"\"\"") {
                    return Err(self.err_here("a multi-line string cannot be a key"));
                }
                let (span, text) = self.parse_basic_string()?;
                Ok(Key { span, text })
            }
            Some(b'\'') => {
                if self.starts_with("'''") {
                    return Err(self.err_here("a multi-line string cannot be a key"));
                }
                let (span, text) = self.parse_literal_string()?;
                Ok(Key { span, text })
            }
            Some(byte) if is_bare_key_byte(byte) => {
                let start = self.pos;
                while self.peek().is_some_and(is_bare_key_byte) {
                    self.bump();
                }
                Ok(Key {
                    span: Span::new(start, self.pos),
                    text: self.src[start..self.pos].to_string(),
                })
            }
            _ => Err(self.err_here("expected a key")),
        }
    }

    /// A single-line basic string, including the quotes in the span.
    fn parse_basic_string(&mut self) -> Result<(Span, String), ParseError> {
        let open = self.pos;
        self.bump(); // '"'
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(self.err_at(open, "unterminated string")),
                Some(b'"') => {
                    self.bump();
                    return Ok((Span::new(open, self.pos), out));
                }
                Some(b'\n' | b'\r') => return Err(self.err_at(open, "unterminated string")),
                Some(b'\\') => self.parse_escape(&mut out, false)?,
                Some(byte) if byte < 0x20 && byte != b'\t' => {
                    return Err(self.err_here("control character in string"));
                }
                Some(_) => {
                    let ch = self.peek_char().expect("position is on a character");
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    /// A single-line literal string, including the quotes in the span.
    fn parse_literal_string(&mut self) -> Result<(Span, String), ParseError> {
        let open = self.pos;
        self.bump(); // '\''
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(self.err_at(open, "unterminated string")),
                Some(b'\'') => {
                    self.bump();
                    return Ok((Span::new(open, self.pos), out));
                }
                Some(b'\n' | b'\r') => return Err(self.err_at(open, "unterminated string")),
                Some(byte) if byte < 0x20 && byte != b'\t' => {
                    return Err(self.err_here("control character in string"));
                }
                Some(_) => {
                    let ch = self.peek_char().expect("position is on a character");
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    /// A multi-line basic string (`"""…"""`), including the delimiters.
    fn parse_multiline_basic(&mut self) -> Result<(Span, String), ParseError> {
        let open = self.pos;
        self.pos += 3;
        self.trim_first_newline();
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(self.err_at(open, "unterminated multi-line string")),
                Some(b'"') => {
                    let count = self.quote_run(b'"');
                    if count >= 3 {
                        for _ in 0..(count - 3) {
                            out.push('"');
                        }
                        self.pos += count;
                        return Ok((Span::new(open, self.pos), out));
                    }
                    for _ in 0..count {
                        out.push('"');
                    }
                    self.pos += count;
                }
                Some(b'\\') => {
                    if self.is_line_ending_backslash() {
                        self.trim_line_ending_backslash();
                    } else {
                        self.parse_escape(&mut out, true)?;
                    }
                }
                Some(b'\r') if self.peek_at(1) == Some(b'\n') => {
                    out.push('\n');
                    self.pos += 2;
                }
                Some(b'\n') => {
                    out.push('\n');
                    self.bump();
                }
                Some(byte) if byte < 0x20 && byte != b'\t' => {
                    return Err(self.err_here("control character in string"));
                }
                Some(_) => {
                    let ch = self.peek_char().expect("position is on a character");
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    /// A multi-line literal string (`'''…'''`), including the delimiters.
    fn parse_multiline_literal(&mut self) -> Result<(Span, String), ParseError> {
        let open = self.pos;
        self.pos += 3;
        self.trim_first_newline();
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(self.err_at(open, "unterminated multi-line string")),
                Some(b'\'') => {
                    let count = self.quote_run(b'\'');
                    if count >= 3 {
                        for _ in 0..(count - 3) {
                            out.push('\'');
                        }
                        self.pos += count;
                        return Ok((Span::new(open, self.pos), out));
                    }
                    for _ in 0..count {
                        out.push('\'');
                    }
                    self.pos += count;
                }
                Some(b'\r') if self.peek_at(1) == Some(b'\n') => {
                    out.push('\n');
                    self.pos += 2;
                }
                Some(b'\n') => {
                    out.push('\n');
                    self.bump();
                }
                Some(byte) if byte < 0x20 && byte != b'\t' => {
                    return Err(self.err_here("control character in string"));
                }
                Some(_) => {
                    let ch = self.peek_char().expect("position is on a character");
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    fn trim_first_newline(&mut self) {
        if self.peek() == Some(b'\n') {
            self.bump();
        } else if self.peek() == Some(b'\r') && self.peek_at(1) == Some(b'\n') {
            self.pos += 2;
        }
    }

    fn quote_run(&self, quote: u8) -> usize {
        let mut count = 0;
        while self.peek_at(count) == Some(quote) {
            count += 1;
        }
        count
    }

    fn is_line_ending_backslash(&self) -> bool {
        let mut offset = 1;
        while matches!(self.peek_at(offset), Some(b' ' | b'\t')) {
            offset += 1;
        }
        match self.peek_at(offset) {
            Some(b'\n') => true,
            Some(b'\r') => self.peek_at(offset + 1) == Some(b'\n'),
            _ => false,
        }
    }

    fn trim_line_ending_backslash(&mut self) {
        self.bump(); // '\'
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\n') => self.bump(),
                Some(b'\r') if self.peek_at(1) == Some(b'\n') => self.pos += 2,
                _ => break,
            }
        }
    }

    /// Position is on the backslash. In a multi-line string, a backslash that
    /// ends its line has already been handled by the caller.
    fn parse_escape(&mut self, out: &mut String, multiline: bool) -> Result<(), ParseError> {
        let escape = self.pos;
        self.bump(); // '\'
        let simple = match self.peek() {
            Some(b'b') => Some('\u{0008}'),
            Some(b't') => Some('\t'),
            Some(b'n') => Some('\n'),
            Some(b'f') => Some('\u{000c}'),
            Some(b'r') => Some('\r'),
            Some(b'"') => Some('"'),
            Some(b'\\') => Some('\\'),
            _ => None,
        };
        if let Some(ch) = simple {
            out.push(ch);
            self.bump();
            return Ok(());
        }
        match self.peek() {
            Some(b'u') => {
                self.bump();
                self.parse_unicode_escape(out, 4, escape)?;
                Ok(())
            }
            Some(b'U') => {
                self.bump();
                self.parse_unicode_escape(out, 8, escape)?;
                Ok(())
            }
            Some(b'\n' | b'\r') if multiline => {
                // A line-ending backslash is handled before we get here.
                Err(self.err_at(escape, "invalid escape sequence"))
            }
            _ => Err(self.err_at(escape, "invalid escape sequence")),
        }
    }

    fn parse_unicode_escape(
        &mut self,
        out: &mut String,
        digits: usize,
        escape: usize,
    ) -> Result<(), ParseError> {
        let mut code = 0_u32;
        for _ in 0..digits {
            let Some(digit) = self.peek().and_then(|byte| (byte as char).to_digit(16)) else {
                return Err(self.err_at(escape, "invalid unicode escape"));
            };
            code = code * 16 + digit;
            self.bump();
        }
        match char::from_u32(code) {
            Some(ch) => {
                out.push(ch);
                Ok(())
            }
            None => Err(self.err_at(escape, "invalid unicode scalar value")),
        }
    }

    /// Read a bare value token: letters, digits and the punctuation numbers,
    /// date-times and special floats use. A date followed by a space and a
    /// time keeps the space.
    fn parse_bare_value(&mut self) -> Result<Span, ParseError> {
        let start = self.pos;
        while self.peek().is_some_and(is_word_byte) {
            self.bump();
        }
        let head = &self.src[start..self.pos];
        if is_date_shape(head.as_bytes())
            && self.peek() == Some(b' ')
            && self.peek_at(1).is_some_and(|byte| byte.is_ascii_digit())
        {
            self.bump(); // the date-time separator
            while self.peek().is_some_and(is_word_byte) {
                self.bump();
            }
        }
        if self.pos == start {
            return Err(self.err_here("expected a value"));
        }
        Ok(Span::new(start, self.pos))
    }
}

fn is_bare_key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'_' | b'.' | b':')
}

fn parse_value(
    parser: &mut Parser<'_>,
    builder: &mut Builder,
    depth: usize,
) -> Result<NodeId, ParseError> {
    if depth > MAX_DEPTH {
        return Err(parser.err_here(format!("document nests too deeply (limit {MAX_DEPTH})")));
    }
    match parser.peek() {
        Some(b'"') => {
            let (span, text) = if parser.starts_with("\"\"\"") {
                parser.parse_multiline_basic()?
            } else {
                parser.parse_basic_string()?
            };
            Ok(builder.doc.push(Node::Scalar {
                kind: ScalarKind::Str,
                span,
                lit: Lit::Str(text.into_boxed_str()),
            }))
        }
        Some(b'\'') => {
            let (span, text) = if parser.starts_with("'''") {
                parser.parse_multiline_literal()?
            } else {
                parser.parse_literal_string()?
            };
            Ok(builder.doc.push(Node::Scalar {
                kind: ScalarKind::Str,
                span,
                lit: Lit::Str(text.into_boxed_str()),
            }))
        }
        Some(b'[') => parse_array(parser, builder, depth),
        Some(b'{') => parse_inline_table(parser, builder, depth),
        Some(_) => parse_bare(parser, builder),
        None => Err(parser.err_here("expected a value")),
    }
}

fn parse_bare(parser: &mut Parser<'_>, builder: &mut Builder) -> Result<NodeId, ParseError> {
    let span = parser.parse_bare_value()?;
    let text = &parser.src[span.start as usize..span.end as usize];
    match text {
        "true" | "false" => Ok(builder.doc.push(Node::Scalar {
            kind: ScalarKind::Bool,
            span,
            lit: Lit::Bool(text == "true"),
        })),
        "null" => Err(parser.err_at(span.start as usize, "null is not a TOML value")),
        _ => {
            if datetime_shaped(text) {
                if let Err(msg) = validate_datetime(text) {
                    return Err(parser.err_at(span.start as usize, msg));
                }
                Ok(builder.doc.push(Node::Raw {
                    kind: TokKind::Raw,
                    span,
                }))
            } else {
                match number_kind(text) {
                    Ok(kind) => {
                        let lit = match kind {
                            ScalarKind::Int => match int_lit(text) {
                                Some(value) => Lit::Int(value),
                                None => {
                                    return Err(parser
                                        .err_at(span.start as usize, "integer is out of range"));
                                }
                            },
                            _ => Lit::Float(float_lit(text)),
                        };
                        Ok(builder.doc.push(Node::Scalar { kind, span, lit }))
                    }
                    Err(msg) => Err(parser.err_at(span.start as usize, msg)),
                }
            }
        }
    }
}

fn parse_array(
    parser: &mut Parser<'_>,
    builder: &mut Builder,
    depth: usize,
) -> Result<NodeId, ParseError> {
    let open = parser.pos;
    parser.bump(); // '['
    let mut children = Vec::new();
    loop {
        parser.skip_ws_nl();
        if parser.peek().is_none() {
            return Err(parser.err_at(open, "unterminated array"));
        }
        if parser.eat(b']') {
            break;
        }
        if parser.peek() == Some(b'#') {
            let span = parser.parse_comment();
            children.push(builder.doc.push(Node::Comment { span }));
            parser.eat_newline();
            continue;
        }
        let value = parse_value(parser, builder, depth + 1)?;
        children.push(value);
        parser.skip_ws_nl();
        if parser.eat(b',') {
            continue;
        }
        if parser.eat(b']') {
            break;
        }
        if parser.peek().is_none() {
            return Err(parser.err_at(open, "unterminated array"));
        }
        return Err(parser.err_here("expected ',' or ']' in array"));
    }
    Ok(builder.doc.push(Node::Seq { children }))
}

fn parse_inline_table(
    parser: &mut Parser<'_>,
    builder: &mut Builder,
    depth: usize,
) -> Result<NodeId, ParseError> {
    let open = parser.pos;
    parser.bump(); // '{'
    let map = builder.doc.push(Node::Map {
        children: Vec::new(),
    });
    builder.state.insert(map, TableState::Inline);
    parser.skip_ws();
    if parser.eat(b'}') {
        return Ok(map);
    }
    loop {
        if parser.peek().is_none() {
            return Err(parser.err_at(open, "unterminated inline table"));
        }
        if matches!(parser.peek(), Some(b'\n' | b'\r')) {
            return Err(parser.err_here("newline in inline table"));
        }
        let path = parser.parse_key_path()?;
        parser.skip_ws();
        if !parser.eat(b'=') {
            return Err(parser.err_here("expected '=' after the key"));
        }
        parser.skip_ws();
        let value = parse_value(parser, builder, depth + 1)?;
        builder.insert_keyval_at(map, &path, value, parser.src)?;
        parser.skip_ws();
        if matches!(parser.peek(), None | Some(b'\n' | b'\r')) {
            return Err(parser.err_at(open, "unterminated inline table"));
        }
        if parser.eat(b'}') {
            return Ok(map);
        }
        if parser.eat(b',') {
            parser.skip_ws();
            if parser.peek() == Some(b'}') {
                return Err(parser.err_here("trailing comma in inline table"));
            }
            continue;
        }
        return Err(parser.err_here("expected ',' or '}' in inline table"));
    }
}

fn is_date_shape(bytes: &[u8]) -> bool {
    bytes.len() >= 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

fn is_time_shape(bytes: &[u8]) -> bool {
    bytes.len() >= 8
        && bytes[0..2].iter().all(u8::is_ascii_digit)
        && bytes[2] == b':'
        && bytes[3..5].iter().all(u8::is_ascii_digit)
        && bytes[5] == b':'
        && bytes[6..8].iter().all(u8::is_ascii_digit)
}

fn datetime_shaped(text: &str) -> bool {
    let bytes = text.as_bytes();
    is_date_shape(bytes) || is_time_shape(bytes)
}

fn number_at(bytes: &[u8], at: usize) -> u32 {
    u32::from(bytes[at] - b'0') * 10 + u32::from(bytes[at + 1] - b'0')
}

fn validate_datetime(text: &str) -> Result<(), String> {
    let bytes = text.as_bytes();
    if is_date_shape(bytes) {
        let month = number_at(bytes, 5);
        let day = number_at(bytes, 8);
        if !(1..=12).contains(&month) {
            return Err("month is out of range".to_string());
        }
        if !(1..=31).contains(&day) {
            return Err("day is out of range".to_string());
        }
        if bytes.len() == 10 {
            return Ok(());
        }
        let separator = bytes[10];
        if !matches!(separator, b'T' | b't' | b' ') {
            return Err("invalid date-time separator".to_string());
        }
        validate_time(&text[11..], true)
    } else if is_time_shape(bytes) {
        validate_time(text, false)
    } else {
        Err("invalid date-time".to_string())
    }
}

fn validate_time(text: &str, offset_allowed: bool) -> Result<(), String> {
    let bytes = text.as_bytes();
    if !is_time_shape(bytes) {
        return Err("invalid time".to_string());
    }
    let hour = number_at(bytes, 0);
    let minute = number_at(bytes, 3);
    let second = number_at(bytes, 6);
    if hour > 23 {
        return Err("hour is out of range".to_string());
    }
    if minute > 59 {
        return Err("minute is out of range".to_string());
    }
    if second > 59 {
        return Err("second is out of range".to_string());
    }
    let mut index = 8;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == start {
            return Err("fractional second has no digits".to_string());
        }
    }
    if index == bytes.len() {
        return Ok(());
    }
    if !offset_allowed {
        return Err("a local time cannot have an offset".to_string());
    }
    match bytes.get(index) {
        Some(b'Z' | b'z') => {
            index += 1;
        }
        Some(b'+' | b'-') => {
            index += 1;
            if index + 5 > bytes.len()
                || !bytes[index..index + 2].iter().all(u8::is_ascii_digit)
                || bytes[index + 2] != b':'
                || !bytes[index + 3..index + 5].iter().all(u8::is_ascii_digit)
            {
                return Err("invalid offset".to_string());
            }
            let offset_hour = number_at(bytes, index);
            let offset_minute = number_at(bytes, index + 3);
            if offset_hour > 23 || offset_minute > 59 {
                return Err("offset is out of range".to_string());
            }
            index += 5;
        }
        _ => return Err("invalid offset".to_string()),
    }
    if index == bytes.len() {
        Ok(())
    } else {
        Err("trailing characters after the time".to_string())
    }
}

fn number_kind(text: &str) -> Result<ScalarKind, String> {
    let body = text
        .strip_prefix('+')
        .or_else(|| text.strip_prefix('-'))
        .unwrap_or(text);
    if body.is_empty() {
        return Err("invalid number".to_string());
    }
    if matches!(body, "inf" | "nan") {
        return Ok(ScalarKind::Float);
    }
    if let Some(rest) = body.strip_prefix("0x") {
        return if digits_ok(rest, 16) {
            Ok(ScalarKind::Int)
        } else {
            Err("invalid hexadecimal integer".to_string())
        };
    }
    if let Some(rest) = body.strip_prefix("0o") {
        return if digits_ok(rest, 8) {
            Ok(ScalarKind::Int)
        } else {
            Err("invalid octal integer".to_string())
        };
    }
    if let Some(rest) = body.strip_prefix("0b") {
        return if digits_ok(rest, 2) {
            Ok(ScalarKind::Int)
        } else {
            Err("invalid binary integer".to_string())
        };
    }

    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(index) => {
            let exponent = &body[index + 1..];
            if exponent.contains(['e', 'E']) {
                return Err("invalid float exponent".to_string());
            }
            (&body[..index], Some(exponent))
        }
        None => (body, None),
    };
    if let Some(exponent) = exponent {
        let digits = exponent
            .strip_prefix('+')
            .or_else(|| exponent.strip_prefix('-'))
            .unwrap_or(exponent);
        if !digits_ok(digits, 10) {
            return Err("invalid float exponent".to_string());
        }
    }
    let (integer, fraction) = match mantissa.find('.') {
        Some(index) => {
            let fraction = &mantissa[index + 1..];
            if fraction.contains('.') {
                return Err("invalid float".to_string());
            }
            (&mantissa[..index], Some(fraction))
        }
        None => (mantissa, None),
    };
    if !digits_ok(integer, 10) {
        return Err("invalid number".to_string());
    }
    let digit_count = integer.bytes().filter(u8::is_ascii_digit).count();
    if digit_count > 1 && integer.starts_with('0') {
        return Err("numbers may not have leading zeros".to_string());
    }
    if let Some(fraction) = fraction
        && !digits_ok(fraction, 10)
    {
        return Err("invalid float".to_string());
    }
    Ok(if fraction.is_some() || exponent.is_some() {
        ScalarKind::Float
    } else {
        ScalarKind::Int
    })
}

/// Resolve a TOML integer (decimal, `0x`, `0o`, `0b`, underscores) to `i64`.
fn int_lit(text: &str) -> Option<i64> {
    let (negative, body) = split_sign(text);
    let (radix, digits) = if let Some(rest) = body.strip_prefix("0x") {
        (16, rest)
    } else if let Some(rest) = body.strip_prefix("0o") {
        (8, rest)
    } else if let Some(rest) = body.strip_prefix("0b") {
        (2, rest)
    } else {
        (10, body)
    };
    let cleaned: String = digits.chars().filter(|&ch| ch != '_').collect();
    let magnitude = u64::from_str_radix(&cleaned, radix).ok()?;
    if negative {
        if magnitude == (i64::MAX as u64) + 1 {
            Some(i64::MIN)
        } else {
            i64::try_from(magnitude).ok().map(|value| -value)
        }
    } else {
        i64::try_from(magnitude).ok()
    }
}

/// Canonical TOML spelling of a float: `inf`, `-inf`, `nan`, or a decimal with
/// `.0` when it would otherwise read as an integer.
fn toml_float(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_string();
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

/// Resolve a TOML float, including `inf`/`nan` and underscores.
fn float_lit(text: &str) -> f64 {
    let (negative, body) = split_sign(text);
    if body.eq_ignore_ascii_case("inf") {
        return if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if body.eq_ignore_ascii_case("nan") {
        return f64::NAN;
    }
    let cleaned: String = text.chars().filter(|&ch| ch != '_').collect();
    cleaned.parse::<f64>().unwrap_or(f64::NAN)
}

fn split_sign(text: &str) -> (bool, &str) {
    match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    }
}

fn digits_ok(digits: &str, base: u32) -> bool {
    if digits.is_empty() {
        return false;
    }
    let bytes = digits.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'_' {
            let before = index.checked_sub(1).and_then(|i| bytes.get(i)).copied();
            let after = bytes.get(index + 1).copied();
            if before.is_none_or(|b| digit_value(b, base).is_none())
                || after.is_none_or(|b| digit_value(b, base).is_none())
            {
                return false;
            }
        } else if digit_value(byte, base).is_none() {
            return false;
        }
    }
    true
}

fn digit_value(byte: u8, base: u32) -> Option<u32> {
    let value = match byte {
        b'0'..=b'9' => u32::from(byte - b'0'),
        b'a'..=b'f' => u32::from(byte - b'a') + 10,
        b'A'..=b'F' => u32::from(byte - b'A') + 10,
        _ => return None,
    };
    (value < base).then_some(value)
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

struct Out<'a> {
    sink: &'a mut dyn Sink,
    pretty: bool,
    indent: usize,
    depth: usize,
    nest: usize,
    wrote: bool,
}

impl<'a> Out<'a> {
    fn new(sink: &'a mut dyn Sink, opts: &RenderOpts) -> Self {
        let (pretty, indent) = match opts.style {
            Style::Pretty { indent } => (true, indent.min(MAX_INDENT)),
            Style::Minify => (false, 0),
        };
        Self {
            sink,
            pretty,
            indent,
            depth: 0,
            nest: 0,
            wrote: false,
        }
    }

    fn text(&mut self, text: &str) {
        self.sink.text(text);
    }

    fn tok(&mut self, kind: TokKind, text: &str) {
        self.sink.tok(kind, text);
    }

    /// Begin a line, separating it from the previous one.
    fn begin(&mut self) {
        if self.wrote {
            self.sink.text("\n");
        }
        self.wrote = true;
        self.indent_now();
    }

    /// One empty line before a table section in pretty mode.
    fn section(&mut self) {
        if self.pretty && self.wrote {
            self.sink.text("\n");
        }
    }

    fn indent_now(&mut self) {
        if self.pretty {
            self.sink
                .spaces(self.depth.checked_mul(self.indent).unwrap_or(0));
        }
    }

    fn separator(&mut self) {
        self.text(if self.pretty { " = " } else { "=" });
    }
}

fn render_document(doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError> {
    let mut out = Out::new(sink, opts);
    let mut path = Vec::new();
    match doc.node(doc.root) {
        Some(Node::Root { children } | Node::Map { children }) => {
            render_body(doc, children, &mut path, &mut out)
        }
        _ => Err(RenderError::new("TOML document root must be a table")),
    }
}

fn render_body(
    doc: &Doc,
    children: &[NodeId],
    path: &mut Vec<String>,
    out: &mut Out<'_>,
) -> Result<(), RenderError> {
    if path.len() > MAX_DEPTH {
        return Err(RenderError::new(format!(
            "document nested too deeply (limit {MAX_DEPTH})"
        )));
    }
    let mut entries = Vec::new();
    let mut tables = Vec::new();
    for &child in children {
        match doc.node(child) {
            Some(Node::Comment { .. }) => entries.push(child),
            Some(Node::Pair { value, .. }) => {
                if is_table_value(doc, *value) {
                    tables.push(child);
                } else {
                    entries.push(child);
                }
            }
            _ => {
                return Err(RenderError::new(
                    "TOML table contains a node that is not a pair",
                ));
            }
        }
    }
    for &child in &entries {
        render_entry(doc, child, out)?;
    }
    for &child in &tables {
        render_table(doc, child, path, out)?;
    }
    Ok(())
}

fn render_entry(doc: &Doc, id: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    match doc.node(id) {
        Some(Node::Comment { span }) => {
            if !out.pretty {
                return Ok(());
            }
            out.begin();
            out.tok(TokKind::Comment, doc.slice(*span));
            Ok(())
        }
        Some(Node::Pair { key, value }) => {
            out.begin();
            write_key(doc, *key, out);
            out.separator();
            render_value(doc, *value, out)
        }
        _ => Err(RenderError::new("TOML entry is not a pair or comment")),
    }
}

fn render_table(
    doc: &Doc,
    id: NodeId,
    path: &mut Vec<String>,
    out: &mut Out<'_>,
) -> Result<(), RenderError> {
    let Some(Node::Pair { key, value }) = doc.node(id) else {
        return Err(RenderError::new("TOML table is not a pair"));
    };
    let name = doc.leaf_text(*key).unwrap_or_default().into_owned();
    path.push(name);
    match doc.node(*value) {
        Some(Node::Map { .. }) => {
            out.section();
            out.begin();
            write_path(out, path, false);
            render_map_body(doc, *value, path, out)?;
        }
        Some(Node::Seq { .. }) => {
            for &element in doc.children(*value) {
                if matches!(doc.node(element), Some(Node::Map { .. })) {
                    out.section();
                    out.begin();
                    write_path(out, path, true);
                    render_map_body(doc, element, path, out)?;
                }
            }
        }
        _ => return Err(RenderError::new("TOML table value is not a table")),
    }
    path.pop();
    Ok(())
}

fn render_map_body(
    doc: &Doc,
    map: NodeId,
    path: &mut Vec<String>,
    out: &mut Out<'_>,
) -> Result<(), RenderError> {
    let children = doc.children(map).to_vec();
    render_body(doc, &children, path, out)
}

fn is_table_value(doc: &Doc, value: NodeId) -> bool {
    match doc.node(value) {
        Some(Node::Map { .. }) => !is_inline_table(doc, value),
        Some(Node::Seq { children }) => {
            !children.is_empty()
                && children
                    .iter()
                    .all(|&child| matches!(doc.node(child), Some(Node::Map { .. })))
                && !children.iter().any(|&child| is_inline_table(doc, child))
        }
        _ => false,
    }
}

/// Inline tables and table headers both produce a `Map`; the only trace of the
/// source form left in the tree is the byte before the first key. `{` means an
/// inline table (possibly with spaces after the brace). An empty `{}` has no
/// first key and is treated as a table.
fn is_inline_table(doc: &Doc, map: NodeId) -> bool {
    let first_key = doc
        .children(map)
        .iter()
        .find_map(|&child| match doc.node(child) {
            Some(Node::Pair { key, .. }) => Some(*key),
            _ => None,
        });
    let Some(key) = first_key else {
        return false;
    };
    let mut start = doc.span(key).start as usize;
    let bytes = doc.src.as_bytes();
    while start > 0 && matches!(bytes[start - 1], b' ' | b'\t') {
        start -= 1;
    }
    start > 0 && bytes[start - 1] == b'{'
}

fn write_key(doc: &Doc, key: NodeId, out: &mut Out<'_>) {
    let text = doc.leaf_text(key).unwrap_or_default();
    out.tok(TokKind::Key, &quote_key(&text));
}

fn write_path(out: &mut Out<'_>, path: &[String], array: bool) {
    out.tok(TokKind::Punct, if array { "[[" } else { "[" });
    for (index, name) in path.iter().enumerate() {
        if index > 0 {
            out.tok(TokKind::Punct, ".");
        }
        out.tok(TokKind::Key, &quote_key(name));
    }
    out.tok(TokKind::Punct, if array { "]]" } else { "]" });
}

fn render_value(doc: &Doc, id: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    if out.nest >= MAX_DEPTH {
        return Err(RenderError::new(format!(
            "document nested too deeply (limit {MAX_DEPTH})"
        )));
    }
    out.nest += 1;
    let result = render_value_inner(doc, id, out);
    out.nest -= 1;
    result
}

fn render_value_inner(doc: &Doc, id: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    match doc.node(id) {
        Some(Node::Scalar {
            kind: ScalarKind::Str,
            ..
        }) => {
            let text = doc.leaf_text(id).unwrap_or_default();
            out.tok(TokKind::Str, &quote_string(&text));
            Ok(())
        }
        Some(Node::Scalar { kind, span, lit }) => {
            let token = match kind {
                ScalarKind::Int | ScalarKind::Float => TokKind::Num,
                ScalarKind::Bool => TokKind::Bool,
                ScalarKind::Null => {
                    return Err(RenderError::new("TOML has no null value"));
                }
                ScalarKind::Str => TokKind::Str,
                ScalarKind::Raw => TokKind::Raw,
            };
            let rendered = match kind {
                ScalarKind::Int | ScalarKind::Float => match lit {
                    Lit::Int(value) => value.to_string(),
                    Lit::Float(value) => toml_float(*value),
                    _ => doc.slice(*span).to_string(),
                },
                ScalarKind::Bool => match lit {
                    Lit::Bool(value) => (*value).to_string(),
                    _ => doc.slice(*span).to_string(),
                },
                _ => doc.slice(*span).to_string(),
            };
            out.tok(token, &rendered);
            Ok(())
        }
        Some(Node::Raw { kind, span }) => {
            out.tok(*kind, doc.slice(*span));
            Ok(())
        }
        Some(Node::Seq { .. }) => render_array(doc, id, out),
        Some(Node::Map { .. }) => render_inline_table(doc, id, out),
        Some(Node::Elem { .. }) => Err(RenderError::new(
            "TOML cannot express an XML/HTML element node",
        )),
        Some(Node::Comment { .. }) => Err(RenderError::new("cannot render a comment as a value")),
        Some(Node::Pair { .. }) => Err(RenderError::new("cannot render a bare pair as a value")),
        Some(Node::Root { .. }) => {
            Err(RenderError::new("cannot render a document root as a value"))
        }
        None => Err(RenderError::new("node is outside the document")),
    }
}

fn render_inline_table(doc: &Doc, map: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    let children = doc.children(map);
    out.tok(TokKind::Punct, "{");
    if children.is_empty() {
        out.tok(TokKind::Punct, "}");
        return Ok(());
    }
    if out.pretty {
        out.text(" ");
    }
    for (index, &child) in children.iter().enumerate() {
        let Some(Node::Pair { key, value }) = doc.node(child) else {
            return Err(RenderError::new(
                "cannot render a table with comments as an inline table",
            ));
        };
        if index > 0 {
            out.tok(TokKind::Punct, ",");
            if out.pretty {
                out.text(" ");
            }
        }
        write_key(doc, *key, out);
        out.separator();
        render_value(doc, *value, out)?;
    }
    if out.pretty {
        out.text(" ");
    }
    out.tok(TokKind::Punct, "}");
    Ok(())
}

fn render_array(doc: &Doc, seq: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    let children = doc.children(seq);
    let has_comments = children
        .iter()
        .any(|&child| matches!(doc.node(child), Some(Node::Comment { .. })));
    if !out.pretty || (!has_comments && inline_len(doc, seq)? <= INLINE_WIDTH) {
        return render_array_inline(doc, seq, out);
    }
    render_array_multiline(doc, children, out)
}

fn render_array_inline(doc: &Doc, seq: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    out.tok(TokKind::Punct, "[");
    let mut first = true;
    for &child in doc.children(seq) {
        if matches!(doc.node(child), Some(Node::Comment { .. })) {
            continue;
        }
        if !first {
            out.tok(TokKind::Punct, ",");
            if out.pretty {
                out.text(" ");
            }
        }
        first = false;
        render_value(doc, child, out)?;
    }
    out.tok(TokKind::Punct, "]");
    Ok(())
}

fn render_array_multiline(
    doc: &Doc,
    children: &[NodeId],
    out: &mut Out<'_>,
) -> Result<(), RenderError> {
    out.tok(TokKind::Punct, "[");
    out.depth += 1;
    for &child in children {
        out.text("\n");
        out.indent_now();
        if let Some(Node::Comment { span }) = doc.node(child) {
            out.tok(TokKind::Comment, doc.slice(*span));
        } else {
            render_value(doc, child, out)?;
            out.tok(TokKind::Punct, ",");
        }
    }
    out.depth -= 1;
    out.text("\n");
    out.indent_now();
    out.tok(TokKind::Punct, "]");
    Ok(())
}

fn inline_len(doc: &Doc, seq: NodeId) -> Result<usize, RenderError> {
    let mut sink = crate::core::sink::PlainSink::new();
    {
        let opts = RenderOpts {
            style: Style::Minify,
            ..Default::default()
        };
        let mut out = Out::new(&mut sink, &opts);
        render_array_inline(doc, seq, &mut out)?;
    }
    Ok(sink.as_str().chars().count())
}

fn quote_key(name: &str) -> String {
    let bare = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    if bare {
        name.to_string()
    } else {
        quote_string(name)
    }
}

/// Quote `text` as a single-line TOML basic string.
fn quote_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 || ch as u32 == 0x7f => {
                let value = ch as u32;
                let _ = write!(out, "\\u{value:04X}");
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::sink::PlainSink;
    use crate::render::RenderOpts;

    fn parse(input: &str) -> Doc {
        Toml.parse(input, &ParseOpts::default())
            .unwrap_or_else(|err| panic!("{input:?}: {err}"))
    }

    fn render(doc: &Doc, style: Style) -> String {
        let mut sink = PlainSink::new();
        Toml.render(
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
        signature_with(doc, true)
    }

    fn signature_with(doc: &Doc, comments: bool) -> String {
        fn walk(doc: &Doc, id: NodeId, out: &mut String, comments: bool) {
            if !comments && matches!(doc.node(id), Some(Node::Comment { .. })) {
                return;
            }
            match doc.node(id).expect("node exists") {
                Node::Root { children } => write_group(doc, "root", children, out, comments),
                Node::Map { children } => write_group(doc, "map", children, out, comments),
                Node::Seq { children } => write_group(doc, "seq", children, out, comments),
                Node::Pair { key, value } => {
                    out.push_str("pair(");
                    walk(doc, *key, out, comments);
                    out.push(',');
                    walk(doc, *value, out, comments);
                    out.push(')');
                }
                Node::Elem { .. } => out.push_str("elem"),
                Node::Scalar { kind, lit, .. } => {
                    let text = match lit {
                        Lit::Str(text) | Lit::Raw(text) => text.to_string(),
                        Lit::Int(value) => value.to_string(),
                        Lit::Float(value) => value.to_string(),
                        Lit::Bool(value) => value.to_string(),
                        Lit::Null => "null".to_string(),
                    };
                    let _ = write!(out, "{kind:?}({text:?})");
                }
                Node::Comment { .. } => out.push_str("comment"),
                Node::Raw { kind, .. } => {
                    let _ = write!(out, "raw({kind:?},{:?})", doc.slice(doc.span(id)));
                }
            }
        }

        fn write_group(
            doc: &Doc,
            name: &str,
            children: &[NodeId],
            out: &mut String,
            comments: bool,
        ) {
            out.push_str(name);
            out.push('(');
            let mut first = true;
            for &child in children {
                if !comments && matches!(doc.node(child), Some(Node::Comment { .. })) {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                walk(doc, child, out, comments);
            }
            out.push(')');
        }

        let mut out = String::new();
        walk(doc, doc.root, &mut out, comments);
        out
    }

    const SAMPLE: &str = r#"# top comment
title = "TOML example"
count = 42
ratio = 3.14
enabled = true
hex = 0xDEAD_BEEF
oct = 0o755
bin = 0b1101
big = 1_000_000
when = 1979-05-27T07:32:00Z
local_date = 1979-05-27
clock = 07:32:00
escaped = "tab:\there\nnewline"
mixed = [1, 2.5, "three",]
nested = { x = 1, y = "two" }
"quoted key" = "spaced"
multi = """
line one
line two \
    continued
"""
dotted.key.path = "deep"

[server] # section comment
host = "localhost"
port = 8080

[server.tls]
enabled = true

[[items]]
name = "alpha"

[[items]]
name = "beta"
"#;

    #[test]
    fn signature_round_trips_through_pretty_and_minified() {
        let doc = parse(SAMPLE);
        let canonical = signature(&doc);

        let pretty = render(&doc, Style::Pretty { indent: 2 });
        let from_pretty = parse(&pretty);
        assert_eq!(signature(&from_pretty), canonical);

        let minified = render(&from_pretty, Style::Minify);
        let from_minified = parse(&minified);
        assert_eq!(
            signature_with(&from_minified, false),
            signature_with(&doc, false),
            "minified output drops comments but keeps every value"
        );

        assert_eq!(render(&from_minified, Style::Minify), minified);
        assert!(pretty.contains("# top comment"));
        assert!(pretty.contains("# section comment"));
        assert!(pretty.contains("nested = { x = 1, y = \"two\" }"));
        assert!(!minified.contains('#'));
        assert!(!minified.contains('\n') || minified.contains("[server]"));
    }

    #[test]
    fn types_and_datetimes_map_onto_the_tree() {
        let doc = parse(SAMPLE);
        let root = doc.root;
        let value_of = |name: &str| {
            doc.children(root)
                .iter()
                .find_map(|&child| match doc.node(child) {
                    Some(Node::Pair { key, value })
                        if doc.leaf_text(*key).as_deref() == Some(name) =>
                    {
                        Some(*value)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {name}"))
        };
        for name in ["hex", "oct", "bin", "big", "count"] {
            assert!(matches!(
                doc.node(value_of(name)),
                Some(Node::Scalar {
                    kind: ScalarKind::Int,
                    ..
                })
            ));
        }
        assert!(matches!(
            doc.node(value_of("enabled")),
            Some(Node::Scalar {
                kind: ScalarKind::Bool,
                ..
            })
        ));
        assert!(matches!(
            doc.node(value_of("title")),
            Some(Node::Scalar {
                kind: ScalarKind::Str,
                ..
            })
        ));
        let minified = render(&doc, Style::Minify);
        for name in ["when", "local_date", "clock"] {
            assert!(matches!(
                doc.node(value_of(name)),
                Some(Node::Raw {
                    kind: TokKind::Raw,
                    ..
                })
            ));
            assert!(
                minified.contains(doc.slice(doc.span(value_of(name)))),
                "{name} is not re-emitted verbatim"
            );
        }
        // Strings are decoded in the tree.
        assert_eq!(
            doc.leaf_text(value_of("escaped")).as_deref(),
            Some("tab:\there\nnewline")
        );
    }

    #[test]
    fn special_floats_are_supported() {
        let doc = parse("a = inf\nb = -nan\nc = +inf\n");
        for child in doc.children(doc.root) {
            if let Some(Node::Pair { value, .. }) = doc.node(*child) {
                assert!(matches!(
                    doc.node(*value),
                    Some(Node::Scalar {
                        kind: ScalarKind::Float,
                        ..
                    })
                ));
            }
        }
        let minified = render(&doc, Style::Minify);
        assert_eq!(minified, "a=inf\nb=nan\nc=inf");
    }

    #[test]
    fn spans_are_in_bounds_and_ordered() {
        let doc = parse(SAMPLE);
        let mut leaves = Vec::new();
        crate::core::traverse::leaves(&doc, doc.root, &mut leaves);
        let mut previous_end = 0;
        for id in leaves {
            let span = doc.span(id);
            assert!(span.end as usize <= doc.src.len(), "{span:?} out of bounds");
            assert!(span.end > span.start, "{span:?} is empty or inverted");
            assert!(span.start >= previous_end, "{span:?} is out of order");
            previous_end = span.end;
        }
    }

    #[test]
    fn rejects_invalid_documents_with_line_and_column() {
        let cases: &[(&str, u32, u32, &str)] = &[
            ("a = 1\na = 2\n", 2, 1, "duplicate key"),
            ("[a]\nx = 1\n[a]\n", 3, 2, "defined more than once"),
            ("a = null\n", 1, 5, "null"),
            ("a = \"x\\q\"\n", 1, 7, "invalid escape"),
            ("a.b = 1\n[a]\n", 2, 2, "dotted"),
            ("[a]\nb.c = 1\n[a.b]\n", 3, 4, "dotted"),
            ("a = \"x\n", 1, 5, "unterminated string"),
            ("a = [1, 2\n", 1, 5, "unterminated array"),
            ("[a\n", 1, 1, "unterminated table header"),
            ("[[a]\n", 1, 1, "unterminated array-of-tables"),
            ("a = { x = 1\n", 1, 5, "unterminated inline table"),
            ("a = { x = 1, }\n", 1, 14, "trailing comma"),
            ("a = { x = 1, x = 2 }\n", 1, 14, "duplicate key"),
            ("a = { x = 1,\n y = 2 }\n", 1, 13, "newline"),
        ];
        for &(text, line, col, message) in cases {
            let err = Toml
                .parse(text, &ParseOpts::default())
                .expect_err("document should be rejected");
            assert_eq!((err.line, err.col), (line, col), "{text:?} -> {err}");
            assert!(
                err.msg.contains(message),
                "{text:?}: {:?} lacks {message:?}",
                err.msg
            );
        }
    }

    #[test]
    fn arrays_wrap_when_long_and_keep_comments() {
        let long = parse(
            "long = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, \
             21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40]\n",
        );
        let pretty = render(&long, Style::Pretty { indent: 2 });
        assert!(pretty.contains("[\n  1,"), "{pretty}");
        assert!(pretty.contains("\n  40,\n]"), "{pretty}");
        assert_eq!(signature(&parse(&pretty)), signature(&long));

        let commented = parse("a = [\n  1, # one\n  2,\n]\n");
        let pretty = render(&commented, Style::Pretty { indent: 2 });
        assert!(pretty.contains("# one"), "{pretty}");
        assert_eq!(signature(&parse(&pretty)), signature(&commented));
        let minified = render(&commented, Style::Minify);
        assert_eq!(minified, "a=[1,2]");
    }

    #[test]
    fn unrepresentable_values_are_render_errors() {
        let mut doc = Doc::new("toml");
        let root = doc.push(Node::Map {
            children: Vec::new(),
        });
        doc.root = root;
        let key = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::EMPTY,
            lit: Lit::Str("k".into()),
        });
        let null = doc.push(Node::Scalar {
            kind: ScalarKind::Null,
            span: Span::EMPTY,
            lit: Lit::Null,
        });
        let pair = doc.push(Node::Pair { key, value: null });
        doc.push_child(root, pair);
        let err = Toml
            .render(&doc, &RenderOpts::default(), &mut PlainSink::new())
            .expect_err("null has no TOML spelling");
        assert!(err.msg.contains("null"), "{err}");

        let mut doc = Doc::new("toml");
        let root = doc.push(Node::Map {
            children: Vec::new(),
        });
        doc.root = root;
        let key = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::EMPTY,
            lit: Lit::Str("k".into()),
        });
        let name = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::EMPTY,
            lit: Lit::Str("x".into()),
        });
        let elem = doc.push(Node::Elem {
            name,
            attrs: Vec::new(),
            children: Vec::new(),
            self_closing: true,
        });
        let pair = doc.push(Node::Pair { key, value: elem });
        doc.push_child(root, pair);
        let err = Toml
            .render(&doc, &RenderOpts::default(), &mut PlainSink::new())
            .expect_err("an element has no TOML spelling");
        assert!(err.msg.contains("element"), "{err}");
    }

    #[test]
    fn sniff_is_low_confidence_and_ignores_array_headers() {
        assert_eq!(Toml.sniff(b"[server]\n"), Sniff::NONE);
        assert_eq!(Toml.sniff(b"[server]\nhost = \"x\"\n"), Sniff::LIKELY);
        assert_eq!(Toml.sniff(b"[[server]]\nport = 1\n"), Sniff::LIKELY);
        assert_eq!(Toml.sniff(b"title = \"x\"\n"), Sniff::WEAK);
        assert_eq!(Toml.sniff(b"# c\nname = 1\n"), Sniff::WEAK);
        assert_eq!(Toml.sniff(b"{\"a\": 1}"), Sniff::NONE);
    }

    #[test]
    fn huge_indent_is_clamped_without_overflow() {
        let doc = parse("a = [\n  1, # c\n]\n");
        let huge = render(&doc, Style::Pretty { indent: usize::MAX });
        let clamped = render(&doc, Style::Pretty { indent: MAX_INDENT });
        assert_eq!(huge, clamped);
        assert!(
            clamped.contains(&format!("\n{}1,", " ".repeat(MAX_INDENT))),
            "{clamped:?}"
        );
    }
}
