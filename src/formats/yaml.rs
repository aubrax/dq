//! YAML 1.2 parsing, rendering and sniffing (v1 subset).
//!
//! # Tree mapping
//!
//! The synthetic [`Node::Root`] holds one child per document in the stream.
//! A document is a `Map`, a `Seq` or a scalar. Block and flow mappings are
//! `Map`s of `Pair`s, sequences are `Seq`s. Plain scalars are typed with the
//! YAML 1.2 core schema (`Bool`, `Null`, `Int`, `Float`, otherwise `Str`);
//! quoted and block scalars are always `Str`, with their decoded text stored
//! in the scalar's [`crate::core::doc::Lit`]. Keys are `Str` scalars in `Pair`
//! position, so the
//! shared roles walk paints them as `Key`. `#` comments are `Comment` nodes
//! where they stand in a block container.
//!
//! # Scope and rejections
//!
//! Supported: block mappings and sequences nested by indentation, compact
//! `- key: value` items, flow mappings and sequences (including across lines),
//! plain/single/double quoted scalars, double-quote escapes, literal (`|`) and
//! folded (`>`) block scalars with `-`/`+` chomping and an explicit indentation
//! digit, comments, `---` document starts and multi-document streams.
//!
//! Rejected with `line:col`: anchors (`&`), aliases (`*`), tags (`!`), merge
//! keys (`<<`), `%` directives, complex `? ` keys, tabs used as indentation,
//! duplicate keys in one mapping, inconsistent indentation, unclosed flow
//! collections and multi-line quoted scalars (folding is not implemented in
//! v1; the error names the construct).

use std::collections::HashSet;
use std::fmt::Write as _;

use crate::core::doc::{Doc, Lit, Node, NodeId, ScalarKind, Span, TokKind};
use crate::core::error::{ParseError, RenderError};
use crate::core::sink::Sink;
use crate::formats::lexer::{MAX_DEPTH, split_lines};
use crate::formats::project::Builder;
use crate::formats::{Format, ParseOpts, Sniff};
use crate::render::{MAX_INDENT, RenderOpts, Style};

/// The YAML format.
#[derive(Clone, Copy, Debug, Default)]
pub struct Yaml;

impl Format for Yaml {
    fn name(&self) -> &'static str {
        "yaml"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["yml"]
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["yaml", "yml"]
    }

    fn sniff(&self, head: &[u8]) -> Sniff {
        sniff_yaml(head)
    }

    fn parse(&self, src: &str, _opts: &ParseOpts) -> Result<Doc, ParseError> {
        parse_yaml(src)
    }

    fn render(&self, doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError> {
        if doc.fmt == "yaml" {
            return render_document(doc, opts, sink);
        }
        let projected = project_yaml(doc)?;
        render_document(&projected, opts, sink)
    }
}

/// Project a foreign tree into YAML's document/comment shape.
fn project_yaml(source: &Doc) -> Result<Doc, RenderError> {
    let mut builder = Builder::new(source, "yaml");
    let root = builder.out.root;
    if matches!(source.node(source.root), Some(Node::Root { .. })) {
        let mut leading = Vec::new();
        let mut values = Vec::new();
        for &child in source.children(source.root) {
            match source.node(child) {
                Some(Node::Comment { .. }) => leading.push(builder.copy_leaf(source, child)),
                Some(Node::Raw {
                    kind: TokKind::Decl,
                    ..
                }) => {}
                _ => values.push(child),
            }
        }
        let all_pairs = !values.is_empty()
            && values
                .iter()
                .all(|&id| matches!(source.node(id), Some(Node::Pair { .. })));
        let value = if all_pairs {
            builder.project_map(source, source.root, true)?
        } else if values.len() == 1 {
            builder.project_value(source, values[0], true)?
        } else {
            let mut children = Vec::new();
            for id in values {
                children.push(builder.project_value(source, id, true)?);
            }
            builder.seq_of(children)
        };
        for node in leading {
            builder.out.push_child(root, node);
        }
        builder.out.push_child(root, value);
    } else {
        let value = builder.project_value(source, source.root, true)?;
        builder.out.push_child(root, value);
    }
    Ok(builder.into_doc())
}

/// A leading `---\n` is a strong signal; a bare `key:` first line is weak
/// because prose and other formats can resemble it.
fn sniff_yaml(head: &[u8]) -> Sniff {
    let rest = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    if rest.starts_with(b"---\n") || rest.starts_with(b"---\r\n") {
        return Sniff::LIKELY;
    }
    let first = rest
        .split(|&byte| byte == b'\n')
        .map(trim_ascii)
        .find(|line| !line.is_empty() && line[0] != b'#');
    let Some(line) = first else {
        return Sniff::NONE;
    };
    if line.starts_with(b"---") && line.get(3).is_none_or(|&b| b == b' ' || b == b'\t') {
        return Sniff::WEAK;
    }
    if matches!(line.first(), Some(b'{' | b'[' | b'<' | b'%')) {
        return Sniff::NONE;
    }
    if key_shaped(line) {
        return Sniff::WEAK;
    }
    Sniff::NONE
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

/// A plausible `key:` prefix: a bare word (allowing spaces) followed by a
/// colon and a space or end of line.
fn key_shaped(line: &[u8]) -> bool {
    let mut index = 0;
    while index < line.len() {
        if line[index] == b':'
            && (index + 1 == line.len() || matches!(line[index + 1], b' ' | b'\t'))
        {
            let key = trim_ascii(&line[..index]);
            return !key.is_empty() && !key.starts_with(b"- ") && !key.starts_with(b"#");
        }
        index += 1;
    }
    false
}

fn parse_yaml(input: &str) -> Result<Doc, ParseError> {
    let src = input.strip_prefix('\u{feff}').unwrap_or(input);
    if let Some(offset) = src.find('\0') {
        return Err(ParseError::new(
            src,
            Span::new(offset, offset + 1),
            "NUL character is not allowed in a scalar",
        ));
    }
    let lines = build_lines(src)?;
    let mut doc = Doc::new("yaml");
    doc.src = src.to_string();
    let mut parser = Parser {
        src,
        lines,
        index: 0,
        doc,
        depth: 0,
    };
    parser.parse_stream()?;
    Ok(parser.doc)
}

#[derive(Clone, Copy, Debug)]
struct Line {
    start: usize,
    end: usize,
    indent: usize,
    text_start: usize,
}

fn build_lines(src: &str) -> Result<Vec<Line>, ParseError> {
    let bytes = src.as_bytes();
    let mut lines = Vec::new();
    for raw in split_lines(src) {
        let start = raw.start;
        let end = raw.end;
        let mut position = start;
        while position < end && bytes[position] == b' ' {
            position += 1;
        }
        if position < end && bytes[position] == b'\t' {
            return Err(ParseError::new(
                src,
                Span::new(position, position + 1),
                "tabs cannot be used for indentation",
            ));
        }
        lines.push(Line {
            start,
            end,
            indent: position - start,
            text_start: position,
        });
    }
    Ok(lines)
}

struct Parser<'a> {
    src: &'a str,
    lines: Vec<Line>,
    index: usize,
    doc: Doc,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn line(&self) -> Option<Line> {
        self.lines.get(self.index).copied()
    }

    fn content(&self, line: Line) -> &'a str {
        &self.src[line.text_start..line.end]
    }

    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(start, end)
    }

    fn error(&self, offset: usize, message: impl Into<String>) -> ParseError {
        ParseError::new(self.src, Span::new(offset, offset), message)
    }

    fn skip_blank(&mut self) {
        while self.line().is_some_and(|line| line.text_start >= line.end) {
            self.index += 1;
        }
    }

    fn is_comment(&self, line: Line) -> bool {
        line.text_start < line.end && self.src.as_bytes()[line.text_start] == b'#'
    }

    /// Consume blanks and comment lines, returning the comments in order and
    /// leaving `index` on the next content line.
    fn peek_content(&mut self) -> (Option<Line>, Vec<Span>) {
        let mut comments = Vec::new();
        loop {
            self.skip_blank();
            let Some(line) = self.line() else {
                return (None, comments);
            };
            if self.is_comment(line) {
                comments.push(self.span(line.text_start, line.end));
                self.index += 1;
                continue;
            }
            return (Some(line), comments);
        }
    }

    fn attach_comments(&mut self, parent: NodeId, comments: &mut Vec<Span>) {
        for span in comments.drain(..) {
            let comment = self.doc.push(Node::Comment { span });
            self.doc.push_child(parent, comment);
        }
    }

    fn null_at(&mut self, offset: usize) -> NodeId {
        self.doc.push(Node::Scalar {
            kind: ScalarKind::Null,
            span: Span::new(offset, offset),
            lit: Lit::Null,
        })
    }

    fn parse_stream(&mut self) -> Result<(), ParseError> {
        let mut pending = Vec::new();
        let mut documents = 0_usize;
        let mut fresh = true;
        loop {
            self.skip_blank();
            let Some(line) = self.line() else {
                break;
            };
            let content = self.content(line);
            if content.starts_with('%') {
                return Err(self.error(line.text_start, "directives ('%') are not supported in v1"));
            }
            if let Some(marker) = document_marker(content) {
                let after = line.text_start + marker.len();
                let rest = &self.src[after..line.end];
                if !rest.trim().is_empty() && !rest.trim_start().starts_with('#') {
                    return Err(self.error(
                        after,
                        "content after a document marker is not supported in v1",
                    ));
                }
                if marker == "---" {
                    // A `---` with nothing before it simply begins the stream.
                    self.index += 1;
                    fresh = true;
                    continue;
                }
                self.index += 1;
                self.attach_comments(self.doc.root, &mut pending);
                continue;
            }
            if self.is_comment(line) {
                pending.push(self.span(line.text_start, line.end));
                self.index += 1;
                continue;
            }
            if line.indent != 0 {
                return Err(self.error(line.text_start, "unexpected indentation"));
            }
            if !fresh {
                return Err(self.error(line.text_start, "expected '---' between documents"));
            }
            let mut comments = std::mem::take(&mut pending);
            let (node, leftover) = self.parse_block(0, &mut comments)?;
            self.attach_comments(self.doc.root, &mut comments);
            self.attach_somewhere(node, leftover);
            self.doc.push_child(self.doc.root, node);
            documents += 1;
            fresh = false;
        }
        self.attach_comments(self.doc.root, &mut pending);
        if documents == 0 {
            let node = self.null_at(0);
            self.doc.push_child(self.doc.root, node);
        }
        Ok(())
    }

    /// Attach comments that immediately precede a scalar document or item to
    /// the container that can hold them.
    fn attach_somewhere(&mut self, node: NodeId, comments: Vec<Span>) {
        if comments.is_empty() {
            return;
        }
        let parent = if matches!(
            self.doc.node(node),
            Some(Node::Map { .. } | Node::Seq { .. })
        ) {
            node
        } else {
            self.doc.root
        };
        let mut comments = comments;
        self.attach_comments(parent, &mut comments);
    }

    /// Parse one node whose first token is at `indent`. Leading comments are
    /// attached to a container the node creates, or returned for a scalar.
    fn parse_block(
        &mut self,
        indent: usize,
        comments: &mut Vec<Span>,
    ) -> Result<(NodeId, Vec<Span>), ParseError> {
        if self.depth >= MAX_DEPTH {
            return Err(self.error(
                self.line().map_or(0, |line| line.text_start),
                format!("document nested too deeply (limit {MAX_DEPTH})"),
            ));
        }
        self.depth += 1;
        let result = self.parse_block_inner(indent, comments);
        self.depth -= 1;
        result
    }

    fn parse_block_inner(
        &mut self,
        indent: usize,
        comments: &mut Vec<Span>,
    ) -> Result<(NodeId, Vec<Span>), ParseError> {
        self.skip_blank();
        loop {
            let Some(line) = self.line() else {
                let leftover = std::mem::take(comments);
                return Ok((self.null_at(self.src.len()), leftover));
            };
            if !self.is_comment(line) {
                break;
            }
            if line.indent < indent {
                break;
            }
            comments.push(self.span(line.text_start, line.end));
            self.index += 1;
            self.skip_blank();
        }
        let Some(line) = self.line() else {
            let leftover = std::mem::take(comments);
            return Ok((self.null_at(self.src.len()), leftover));
        };
        if line.indent < indent || document_marker(self.content(line)).is_some() {
            let leftover = std::mem::take(comments);
            return Ok((self.null_at(line.text_start), leftover));
        }
        if line.indent > indent {
            return Err(self.error(line.text_start, "inconsistent indentation"));
        }
        let content = self.content(line);
        if is_dash(content) {
            let seq = self.doc.push(Node::Seq {
                children: Vec::new(),
            });
            self.attach_comments(seq, comments);
            self.parse_sequence_tail(seq, indent)?;
            return Ok((seq, Vec::new()));
        }
        if is_complex_key(content) {
            return Err(self.error(
                line.text_start,
                "complex mapping keys ('? ') are not supported in v1",
            ));
        }
        if looks_like_key(self.src, line.text_start, line.end) {
            let map = self.doc.push(Node::Map {
                children: Vec::new(),
            });
            self.attach_comments(map, comments);
            self.parse_mapping_tail(map, indent)?;
            return Ok((map, Vec::new()));
        }
        let node = self.parse_inline_value(line.text_start, indent)?;
        Ok((node, std::mem::take(comments)))
    }

    fn parse_sequence_tail(&mut self, seq: NodeId, indent: usize) -> Result<(), ParseError> {
        loop {
            self.skip_blank();
            let Some(line) = self.line() else {
                break;
            };
            let content = self.content(line);
            if line.indent < indent || document_marker(content).is_some() {
                break;
            }
            if self.is_comment(line) {
                let span = self.span(line.text_start, line.end);
                let comment = self.doc.push(Node::Comment { span });
                self.doc.push_child(seq, comment);
                self.index += 1;
                continue;
            }
            if line.indent > indent {
                return Err(self.error(line.text_start, "inconsistent indentation"));
            }
            if !is_dash(content) {
                return Err(self.error(line.text_start, "expected a sequence item ('- ')"));
            }
            self.parse_dash_item(seq, indent, line.text_start)?;
        }
        Ok(())
    }

    fn parse_dash_item(
        &mut self,
        seq: NodeId,
        indent: usize,
        dash: usize,
    ) -> Result<(), ParseError> {
        let line = self.line().expect("dash line");
        let mut position = dash + 1;
        while position < line.end && matches!(self.src.as_bytes()[position], b' ' | b'\t') {
            position += 1;
        }
        if position >= line.end || self.src[position..].starts_with('#') {
            self.index += 1;
            let (next, mut comments) = self.peek_content();
            let value = match next {
                Some(next) if next.indent > indent => {
                    let (node, leftover) = self.parse_block(next.indent, &mut comments)?;
                    self.attach_comments(seq, &mut comments);
                    self.attach_somewhere(node, leftover);
                    node
                }
                _ => {
                    self.attach_comments(seq, &mut comments);
                    self.null_at(position)
                }
            };
            self.doc.push_child(seq, value);
            return Ok(());
        }
        let value = self.parse_item_value(position, indent)?;
        self.doc.push_child(seq, value);
        Ok(())
    }

    /// The value on a `- ` line, which may be a compact nested sequence or
    /// mapping, a block scalar, a flow collection or a scalar.
    fn parse_item_value(&mut self, start: usize, indent: usize) -> Result<NodeId, ParseError> {
        if self.depth >= MAX_DEPTH {
            return Err(self.error(
                start,
                format!("document nested too deeply (limit {MAX_DEPTH})"),
            ));
        }
        self.depth += 1;
        let result = self.parse_item_value_inner(start, indent);
        self.depth -= 1;
        result
    }

    fn parse_item_value_inner(
        &mut self,
        start: usize,
        indent: usize,
    ) -> Result<NodeId, ParseError> {
        let line = self.line().expect("item line");
        let content = &self.src[start..line.end];
        if is_dash(content) {
            let nested_indent = start - line.start;
            let nested = self.doc.push(Node::Seq {
                children: Vec::new(),
            });
            self.parse_dash_item(nested, nested_indent, start)?;
            self.parse_sequence_tail(nested, nested_indent)?;
            return Ok(nested);
        }
        if looks_like_key(self.src, start, line.end) {
            let map_indent = start - line.start;
            let map = self.doc.push(Node::Map {
                children: Vec::new(),
            });
            self.parse_pair_at(map, start, map_indent)?;
            self.parse_mapping_tail(map, map_indent)?;
            return Ok(map);
        }
        self.parse_inline_value(start, indent)
    }

    fn parse_mapping_tail(&mut self, map: NodeId, indent: usize) -> Result<(), ParseError> {
        loop {
            self.skip_blank();
            let Some(line) = self.line() else {
                break;
            };
            let content = self.content(line);
            if line.indent < indent || document_marker(content).is_some() {
                break;
            }
            if self.is_comment(line) {
                let span = self.span(line.text_start, line.end);
                let comment = self.doc.push(Node::Comment { span });
                self.doc.push_child(map, comment);
                self.index += 1;
                continue;
            }
            if line.indent > indent {
                return Err(self.error(line.text_start, "inconsistent indentation"));
            }
            if is_dash(content) {
                return Err(self.error(
                    line.text_start,
                    "expected a mapping key, found a sequence item",
                ));
            }
            if is_complex_key(content) {
                return Err(self.error(
                    line.text_start,
                    "complex mapping keys ('? ') are not supported in v1",
                ));
            }
            self.parse_pair_at(map, line.text_start, indent)?;
        }
        Ok(())
    }

    fn parse_pair_at(
        &mut self,
        map: NodeId,
        key_start: usize,
        map_indent: usize,
    ) -> Result<(), ParseError> {
        let line = self.line().expect("pair line");
        let key = self.parse_key(key_start, line.end)?;
        if !key.quoted && key.text == "<<" {
            return Err(self.error(
                key.span.start as usize,
                "merge keys ('<<') are not supported in v1",
            ));
        }
        if self.map_has_key(map, &key.text) {
            return Err(self.error(
                key.span.start as usize,
                format!("duplicate key '{}'", key.text),
            ));
        }
        let key_node = self.doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: key.span,
            lit: Lit::Str(key.text.clone().into_boxed_str()),
        });
        let mut position = key.colon + 1;
        while position < line.end && matches!(self.src.as_bytes()[position], b' ' | b'\t') {
            position += 1;
        }
        let inline_done = position >= line.end || self.src[position..].starts_with('#');
        let (value, mut leftover) = if inline_done {
            self.index += 1;
            let (next, mut comments) = self.peek_content();
            match next {
                Some(next) if next.indent > map_indent => {
                    let (node, leftover) = self.parse_block(next.indent, &mut comments)?;
                    self.attach_comments(map, &mut comments);
                    (node, leftover)
                }
                _ => (self.null_at(position), comments),
            }
        } else {
            (self.parse_inline_value(position, map_indent)?, Vec::new())
        };
        let pair = self.doc.push(Node::Pair {
            key: key_node,
            value,
        });
        self.doc.push_child(map, pair);
        for span in leftover.drain(..) {
            let comment = self.doc.push(Node::Comment { span });
            self.doc.push_child(map, comment);
        }
        Ok(())
    }

    fn map_has_key(&self, map: NodeId, name: &str) -> bool {
        self.doc.children(map).iter().any(|&child| {
            matches!(
                self.doc.node(child),
                Some(Node::Pair { key, .. })
                    if self.doc.leaf_text(*key).is_some_and(|text| text == name)
            )
        })
    }

    fn parse_key(&self, start: usize, line_end: usize) -> Result<Key, ParseError> {
        if start >= line_end {
            return Err(self.error(start, "empty mapping key"));
        }
        let first = self.src[start..line_end].chars().next().unwrap_or(' ');
        if first == '"' || first == '\'' {
            let (text, end) = parse_quoted(self.src, start, line_end)?;
            let mut position = end;
            while position < line_end && matches!(self.src.as_bytes()[position], b' ' | b'\t') {
                position += 1;
            }
            if position >= line_end || self.src.as_bytes()[position] != b':' {
                return Err(self.error(position, "expected ':' after a quoted key"));
            }
            return Ok(Key {
                text: text.clone(),
                span: Span::new(start, end),
                colon: position,
                quoted: true,
            });
        }
        let bytes = self.src.as_bytes();
        let mut colon = None;
        let mut index = start;
        while index < line_end {
            let byte = bytes[index];
            if byte == b'#' && index > start && matches!(bytes[index - 1], b' ' | b'\t') {
                break;
            }
            if byte == b':' && (index + 1 >= line_end || matches!(bytes[index + 1], b' ' | b'\t')) {
                colon = Some(index);
                break;
            }
            index += 1;
        }
        let Some(colon) = colon else {
            return Err(self.error(start, "expected a mapping key followed by ':'"));
        };
        let mut end = colon;
        while end > start && matches!(bytes[end - 1], b' ' | b'\t') {
            end -= 1;
        }
        if end == start {
            return Err(self.error(start, "empty mapping key"));
        }
        let text = self.src[start..end].to_string();
        if matches!(text.chars().next(), Some('&' | '*' | '!')) {
            let message = match text.chars().next() {
                Some('&') => "anchors ('&') are not supported in v1",
                Some('*') => "aliases ('*') are not supported in v1",
                _ => "tags ('!') are not supported in v1",
            };
            return Err(self.error(start, message));
        }
        if text == "?" || text.starts_with("? ") {
            return Err(self.error(start, "complex mapping keys ('? ') are not supported in v1"));
        }
        Ok(Key {
            text: text.clone(),
            span: Span::new(start, end),
            colon,
            quoted: false,
        })
    }

    fn parse_inline_value(
        &mut self,
        start: usize,
        owner_indent: usize,
    ) -> Result<NodeId, ParseError> {
        let line = self.line().expect("value line");
        let mut position = start;
        while position < line.end && matches!(self.src.as_bytes()[position], b' ' | b'\t') {
            position += 1;
        }
        if position >= line.end || self.src[position..].starts_with('#') {
            self.index += 1;
            return Ok(self.null_at(position));
        }
        let first = self.src[position..line.end].chars().next().unwrap_or(' ');
        match first {
            '&' => Err(self.error(position, "anchors ('&') are not supported in v1")),
            '*' => Err(self.error(position, "aliases ('*') are not supported in v1")),
            '!' => Err(self.error(position, "tags ('!') are not supported in v1")),
            '%' => Err(self.error(position, "directives ('%') are not supported in v1")),
            '?' if is_complex_key(&self.src[position..line.end]) => Err(self.error(
                position,
                "complex mapping keys ('? ') are not supported in v1",
            )),
            '|' | '>' => self.parse_block_scalar(position, owner_indent),
            '{' | '[' => {
                let mut cursor = position;
                let node = parse_flow(&mut self.doc, self.src, &mut cursor, 0)?;
                self.advance_after(position, cursor)?;
                Ok(node)
            }
            '"' | '\'' => {
                let (text, end) = parse_quoted(self.src, position, line.end)?;
                self.check_trailing(end, line.end)?;
                let node = self.doc.push(Node::Scalar {
                    kind: ScalarKind::Str,
                    span: Span::new(position, end),
                    lit: Lit::Str(text.into_boxed_str()),
                });
                self.index += 1;
                Ok(node)
            }
            _ => {
                let mut end = line.end;
                if let Some(cut) = comment_start(&self.src[position..end]) {
                    end = position + cut;
                }
                while end > position && matches!(self.src.as_bytes()[end - 1], b' ' | b'\t') {
                    end -= 1;
                }
                let text = &self.src[position..end];
                if text.is_empty() {
                    self.index += 1;
                    return Ok(self.null_at(position));
                }
                let kind = resolve_plain(text);
                let lit = plain_lit(text).map_err(|msg| self.error(position, msg))?;
                let node = self.doc.push(Node::Scalar {
                    kind,
                    span: Span::new(position, end),
                    lit,
                });
                self.index += 1;
                Ok(node)
            }
        }
    }

    fn check_trailing(&self, position: usize, line_end: usize) -> Result<(), ParseError> {
        let rest = &self.src[position..line_end];
        let trimmed = rest.trim_start_matches([' ', '\t']);
        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            return Err(self.error(position, "unexpected text after a quoted scalar"));
        }
        Ok(())
    }

    /// Move `index` past the line that contains `end`, checking that only a
    /// comment follows the flow collection.
    fn advance_after(&mut self, start: usize, end: usize) -> Result<(), ParseError> {
        let mut index = self.index;
        while index < self.lines.len() && self.lines[index].end < end {
            index += 1;
        }
        if let Some(line) = self.lines.get(index) {
            if end < line.start {
                return Err(self.error(start, "unclosed flow collection"));
            }
            self.check_trailing(end, line.end)?;
            self.index = index + 1;
        } else {
            self.index = self.lines.len();
        }
        Ok(())
    }

    fn parse_block_scalar(
        &mut self,
        indicator: usize,
        owner_indent: usize,
    ) -> Result<NodeId, ParseError> {
        let line = self.line().expect("block scalar line");
        let style = self.src.as_bytes()[indicator];
        let mut position = indicator + 1;
        let mut chomp = Chomp::Clip;
        let mut explicit: Option<usize> = None;
        while position < line.end {
            match self.src.as_bytes()[position] {
                b'-' => {
                    chomp = Chomp::Strip;
                    position += 1;
                }
                b'+' => {
                    chomp = Chomp::Keep;
                    position += 1;
                }
                b'1'..=b'9' => {
                    explicit = Some((self.src.as_bytes()[position] - b'0') as usize);
                    position += 1;
                }
                b' ' | b'\t' | b'#' => break,
                _ => {
                    return Err(self.error(
                        position,
                        "invalid block scalar indicator (expected |, >, -, + or a digit)",
                    ));
                }
            }
        }
        let rest = self.src[position..line.end].trim();
        if !rest.is_empty() && !rest.starts_with('#') {
            return Err(self.error(position, "unexpected text after a block scalar indicator"));
        }
        let start_line = self.index;
        let base = if let Some(digit) = explicit {
            owner_indent + digit
        } else {
            let mut look = start_line + 1;
            let mut detected = None;
            while look < self.lines.len() {
                let candidate = self.lines[look];
                if candidate.text_start >= candidate.end {
                    look += 1;
                    continue;
                }
                if candidate.indent > owner_indent {
                    detected = Some(candidate.indent);
                }
                break;
            }
            detected.unwrap_or(owner_indent + 1)
        };
        let mut content = Vec::new();
        let mut last_end = (indicator + 1).min(self.src.len());
        let mut index = start_line + 1;
        while let Some(candidate) = self.lines.get(index).copied() {
            if candidate.text_start >= candidate.end {
                content.push(String::new());
                last_end = candidate.end;
                index += 1;
                continue;
            }
            if candidate.indent < base {
                break;
            }
            let stripped = candidate.start + base;
            content.push(self.src[stripped..candidate.end].to_string());
            last_end = candidate.end;
            index += 1;
        }
        self.index = index;
        let text = build_block_text(style, &content, chomp);
        Ok(self.doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::new(indicator, last_end.max(indicator + 1)),
            lit: Lit::Str(text.into_boxed_str()),
        }))
    }
}

#[derive(Clone, Copy, Debug)]
enum Chomp {
    Strip,
    Clip,
    Keep,
}

struct Key {
    text: String,
    span: Span,
    colon: usize,
    quoted: bool,
}

fn build_block_text(style: u8, lines: &[String], chomp: Chomp) -> String {
    let raw = if style == b'|' {
        let mut raw = String::new();
        for line in lines {
            raw.push_str(line);
            raw.push('\n');
        }
        raw
    } else {
        fold_lines(lines)
    };
    match chomp {
        Chomp::Keep => raw,
        Chomp::Strip => raw.trim_end_matches('\n').to_string(),
        Chomp::Clip => {
            let trimmed = raw.trim_end_matches('\n');
            if trimmed.is_empty() {
                String::new()
            } else {
                let mut out = trimmed.to_string();
                out.push('\n');
                out
            }
        }
    }
}

fn fold_lines(lines: &[String]) -> String {
    let mut out = String::new();
    let mut first = true;
    let mut blanks = 0_usize;
    let mut previous_more = false;
    for line in lines {
        if line.is_empty() {
            blanks += 1;
            continue;
        }
        let more = line.starts_with(' ');
        if first {
            for _ in 0..blanks {
                out.push('\n');
            }
            out.push_str(line);
            first = false;
        } else {
            if blanks > 0 {
                for _ in 0..blanks {
                    out.push('\n');
                }
            } else if more || previous_more {
                out.push('\n');
            } else {
                out.push(' ');
            }
            out.push_str(line);
        }
        blanks = 0;
        previous_more = more;
    }
    if first {
        for _ in 0..blanks {
            out.push('\n');
        }
    } else {
        out.push('\n');
        for _ in 0..blanks {
            out.push('\n');
        }
    }
    out
}

fn document_marker(content: &str) -> Option<&'static str> {
    for marker in ["---", "..."] {
        if content.starts_with(marker)
            && content
                .get(marker.len()..)
                .is_none_or(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
        {
            return Some(marker);
        }
    }
    None
}

fn is_dash(content: &str) -> bool {
    content == "-" || content.starts_with("- ") || content.starts_with("-\t")
}

fn is_complex_key(content: &str) -> bool {
    content == "?" || content.starts_with("? ")
}

fn comment_start(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'#' && index > 0 && matches!(bytes[index - 1], b' ' | b'\t') {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// Whether `src[start..end]` begins a block mapping entry.
fn looks_like_key(src: &str, start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    let first = src[start..end].chars().next().unwrap_or(' ');
    if first == '"' || first == '\'' {
        if let Ok((_, after)) = parse_quoted(src, start, end) {
            let rest = &src[after..end];
            let trimmed = rest.trim_start_matches([' ', '\t']);
            return trimmed.starts_with(':');
        }
        return false;
    }
    if matches!(first, '{' | '[' | '|' | '>' | '&' | '*' | '!') {
        return false;
    }
    if is_dash(&src[start..end]) || is_complex_key(&src[start..end]) {
        return false;
    }
    let bytes = src.as_bytes();
    let mut index = start;
    while index < end {
        if bytes[index] == b'#' && index > start && matches!(bytes[index - 1], b' ' | b'\t') {
            return false;
        }
        if bytes[index] == b':' && (index + 1 >= end || matches!(bytes[index + 1], b' ' | b'\t')) {
            return true;
        }
        index += 1;
    }
    false
}

/// Parse a single-line quoted scalar starting at `start`; returns its decoded
/// text and the offset just past the closing quote.
fn parse_quoted(src: &str, start: usize, line_end: usize) -> Result<(String, usize), ParseError> {
    let quote = src.as_bytes()[start];
    let mut out = String::new();
    let mut index = start + 1;
    while index < line_end {
        let ch = src[index..line_end].chars().next().expect("char");
        if ch == quote as char {
            if quote == b'\'' && src.as_bytes().get(index + 1) == Some(&b'\'') {
                out.push('\'');
                index += 2;
                continue;
            }
            return Ok((out, index + 1));
        }
        if quote == b'"' && ch == '\\' {
            index += 1;
            decode_escape(src, &mut index, line_end, &mut out)?;
            continue;
        }
        out.push(ch);
        index += ch.len_utf8();
    }
    Err(ParseError::new(
        src,
        Span::new(start, start + 1),
        "multi-line quoted scalars are not supported in v1",
    ))
}

fn decode_escape(
    src: &str,
    index: &mut usize,
    line_end: usize,
    out: &mut String,
) -> Result<(), ParseError> {
    if *index >= line_end {
        return Err(ParseError::new(
            src,
            Span::new(*index, *index),
            "unterminated escape sequence",
        ));
    }
    let ch = src[*index..line_end].chars().next().expect("char");
    *index += ch.len_utf8();
    match ch {
        '0' => out.push('\0'),
        'a' => out.push('\u{7}'),
        'b' => out.push('\u{8}'),
        't' => out.push('\t'),
        'n' => out.push('\n'),
        'v' => out.push('\u{b}'),
        'f' => out.push('\u{c}'),
        'r' => out.push('\r'),
        'e' => out.push('\u{1b}'),
        ' ' => out.push(' '),
        '"' => out.push('"'),
        '/' => out.push('/'),
        '\\' => out.push('\\'),
        'N' => out.push('\u{85}'),
        '_' => out.push('\u{a0}'),
        'L' => out.push('\u{2028}'),
        'P' => out.push('\u{2029}'),
        'x' => push_hex(src, index, line_end, 2, out)?,
        'u' => push_hex(src, index, line_end, 4, out)?,
        'U' => push_hex(src, index, line_end, 8, out)?,
        other => {
            return Err(ParseError::new(
                src,
                Span::new(*index - other.len_utf8(), *index),
                format!("unknown escape '\\{other}'"),
            ));
        }
    }
    Ok(())
}

fn push_hex(
    src: &str,
    index: &mut usize,
    line_end: usize,
    digits: usize,
    out: &mut String,
) -> Result<(), ParseError> {
    let start = *index;
    let end = start + digits;
    if end > line_end {
        return Err(ParseError::new(
            src,
            Span::new(start, line_end),
            "incomplete hexadecimal escape",
        ));
    }
    let bytes = &src.as_bytes()[start..end];
    let text = String::from_utf8_lossy(bytes).into_owned();
    let mut value = 0_u32;
    for &byte in bytes {
        let Some(digit) = (byte as char).to_digit(16) else {
            return Err(ParseError::new(
                src,
                Span::new(start, end),
                format!("invalid hexadecimal escape '{text}'"),
            ));
        };
        value = value * 16 + digit;
    }
    let ch = char::from_u32(value).ok_or_else(|| {
        ParseError::new(
            src,
            Span::new(start, end),
            format!("escape is not a Unicode scalar value: {text}"),
        )
    })?;
    out.push(ch);
    *index = end;
    Ok(())
}

/// Resolve a plain scalar under the YAML 1.2 core schema.
fn resolve_plain(text: &str) -> ScalarKind {
    match text {
        "null" | "Null" | "NULL" | "~" => return ScalarKind::Null,
        "true" | "True" | "TRUE" => return ScalarKind::Bool,
        "false" | "False" | "FALSE" => return ScalarKind::Bool,
        _ => {}
    }
    match number_kind(text) {
        Some(kind) => kind,
        None => ScalarKind::Str,
    }
}

fn number_kind(text: &str) -> Option<ScalarKind> {
    let mut rest = text;
    if let Some(after) = rest.strip_prefix(['+', '-']) {
        rest = after;
    }
    if rest.is_empty() {
        return None;
    }
    if rest.eq_ignore_ascii_case(".inf") || rest.eq_ignore_ascii_case(".nan") {
        return Some(ScalarKind::Float);
    }
    if let Some(digits) = rest.strip_prefix("0x") {
        return digits_ok(digits, 16).then_some(ScalarKind::Int);
    }
    if let Some(digits) = rest.strip_prefix("0o") {
        return digits_ok(digits, 8).then_some(ScalarKind::Int);
    }
    if let Some(digits) = rest.strip_prefix("0b") {
        return digits_ok(digits, 2).then_some(ScalarKind::Int);
    }
    let mut mantissa = rest;
    let mut exponent = None;
    if let Some(position) = rest.find(['e', 'E']) {
        mantissa = &rest[..position];
        exponent = Some(&rest[position + 1..]);
    }
    let (integer, fraction) = match mantissa.find('.') {
        Some(position) => (&mantissa[..position], Some(&mantissa[position + 1..])),
        None => (mantissa, None),
    };
    let integer_ok = !integer.is_empty() && digits_ok(integer, 10);
    let fraction_ok = fraction.is_some_and(|part| !part.is_empty() && digits_ok(part, 10));
    let exponent_ok = exponent.is_none_or(|part| {
        let part = part.strip_prefix(['+', '-']).unwrap_or(part);
        !part.is_empty() && digits_ok(part, 10)
    });
    if !fraction_ok && fraction.is_some() {
        return None;
    }
    if !exponent_ok {
        return None;
    }
    if fraction.is_some() || exponent.is_some() {
        if !integer_ok && fraction.is_none() {
            return None;
        }
        Some(ScalarKind::Float)
    } else if integer_ok {
        Some(ScalarKind::Int)
    } else {
        None
    }
}

/// Resolve a plain scalar to its canonical value, matching [`resolve_plain`].
fn plain_lit(text: &str) -> Result<Lit, &'static str> {
    Ok(match resolve_plain(text) {
        ScalarKind::Str => Lit::Str(text.into()),
        ScalarKind::Null => Lit::Null,
        ScalarKind::Bool => Lit::Bool(text.eq_ignore_ascii_case("true")),
        ScalarKind::Int => Lit::Int(int_lit(text).ok_or("integer is out of range")?),
        ScalarKind::Float => Lit::Float(float_lit(text)),
        ScalarKind::Raw => Lit::Raw(text.into()),
    })
}

fn split_sign(text: &str) -> (bool, &str) {
    match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    }
}

/// Resolve a YAML core-schema integer (`0x`, `0o`, `0b`, underscores) to `i64`.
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

/// Resolve a YAML float, including `.inf`/`.nan` and underscores.
fn float_lit(text: &str) -> f64 {
    let (negative, body) = split_sign(text);
    if body.eq_ignore_ascii_case(".inf") || body.eq_ignore_ascii_case("inf") {
        return if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if body.eq_ignore_ascii_case(".nan") || body.eq_ignore_ascii_case("nan") {
        return f64::NAN;
    }
    let mut cleaned: String = text.chars().filter(|&ch| ch != '_').collect();
    if cleaned.starts_with('.') {
        cleaned.insert(0, '0');
    } else if let Some(stripped) = cleaned.strip_prefix("-.") {
        cleaned = format!("-0.{stripped}");
    } else if let Some(stripped) = cleaned.strip_prefix("+.") {
        cleaned = format!("+0.{stripped}");
    }
    if cleaned.ends_with('.') {
        cleaned.push('0');
    }
    cleaned.parse::<f64>().unwrap_or(f64::NAN)
}

fn digits_ok(digits: &str, base: u32) -> bool {
    let mut seen = false;
    for ch in digits.chars() {
        if ch == '_' {
            continue;
        }
        if ch.to_digit(base).is_none() {
            return false;
        }
        seen = true;
    }
    seen
}

// ---------------------------------------------------------------------------
// Flow collections
// ---------------------------------------------------------------------------

fn parse_flow(
    doc: &mut Doc,
    src: &str,
    position: &mut usize,
    depth: usize,
) -> Result<NodeId, ParseError> {
    if depth >= MAX_DEPTH {
        return Err(ParseError::new(
            src,
            Span::new(*position, *position),
            format!("flow collection nested too deeply (limit {MAX_DEPTH})"),
        ));
    }
    skip_flow_space(src, position)?;
    let Some(byte) = src.as_bytes().get(*position).copied() else {
        return Err(ParseError::new(
            src,
            Span::new(*position, *position),
            "unclosed flow collection",
        ));
    };
    match byte {
        b'{' => parse_flow_map(doc, src, position, depth),
        b'[' => parse_flow_seq(doc, src, position, depth),
        b'"' | b'\'' => {
            let start = *position;
            let line_end = src[start..]
                .find('\n')
                .map_or(src.len(), |offset| start + offset);
            let (text, end) = parse_quoted(src, start, line_end)?;
            *position = end;
            Ok(doc.push(Node::Scalar {
                kind: ScalarKind::Str,
                span: Span::new(start, end),
                lit: Lit::Str(text.into_boxed_str()),
            }))
        }
        b'&' => Err(ParseError::new(
            src,
            Span::new(*position, *position + 1),
            "anchors ('&') are not supported in v1",
        )),
        b'*' => Err(ParseError::new(
            src,
            Span::new(*position, *position + 1),
            "aliases ('*') are not supported in v1",
        )),
        b'!' => Err(ParseError::new(
            src,
            Span::new(*position, *position + 1),
            "tags ('!') are not supported in v1",
        )),
        b'|' | b'>' => Err(ParseError::new(
            src,
            Span::new(*position, *position + 1),
            "block scalar indicators are not allowed inside flow collections",
        )),
        _ => {
            let (start, end) = flow_plain_span(src, *position, false);
            if start == end {
                return Err(ParseError::new(
                    src,
                    Span::new(*position, *position),
                    "expected a value in a flow collection",
                ));
            }
            *position = end;
            let text = &src[start..end];
            let lit =
                plain_lit(text).map_err(|msg| ParseError::new(src, Span::new(start, end), msg))?;
            Ok(doc.push(Node::Scalar {
                kind: resolve_plain(text),
                span: Span::new(start, end),
                lit,
            }))
        }
    }
}

fn parse_flow_map(
    doc: &mut Doc,
    src: &str,
    position: &mut usize,
    depth: usize,
) -> Result<NodeId, ParseError> {
    let open = *position;
    *position += 1;
    let mut children = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    loop {
        skip_flow_space(src, position)?;
        match src.as_bytes().get(*position).copied() {
            None => {
                return Err(ParseError::new(
                    src,
                    Span::new(open, open + 1),
                    "unclosed flow mapping ('{')",
                ));
            }
            Some(b'}') => {
                *position += 1;
                break;
            }
            _ => {}
        }
        let key_start = *position;
        let (key, key_text) = if matches!(src.as_bytes().get(key_start), Some(b'"' | b'\'')) {
            let line_end = src[key_start..]
                .find('\n')
                .map_or(src.len(), |offset| key_start + offset);
            let (text, end) = parse_quoted(src, key_start, line_end)?;
            *position = end;
            let node = doc.push(Node::Scalar {
                kind: ScalarKind::Str,
                span: Span::new(key_start, end),
                lit: Lit::Str(text.clone().into_boxed_str()),
            });
            (node, text)
        } else {
            let (start, end) = flow_plain_span(src, key_start, true);
            if start == end {
                return Err(ParseError::new(
                    src,
                    Span::new(key_start, key_start),
                    "expected a mapping key in a flow mapping",
                ));
            }
            let text = &src[start..end];
            if text == "<<" {
                return Err(ParseError::new(
                    src,
                    Span::new(start, end),
                    "merge keys ('<<') are not supported in v1",
                ));
            }
            *position = end;
            let node = doc.push(Node::Scalar {
                kind: ScalarKind::Str,
                span: Span::new(start, end),
                lit: Lit::Str(text.into()),
            });
            (node, text.to_string())
        };
        if !seen.insert(key_text.clone()) {
            return Err(ParseError::new(
                src,
                Span::new(key_start, key_start + 1),
                format!("duplicate key '{key_text}'"),
            ));
        }
        skip_flow_space(src, position)?;
        if src.as_bytes().get(*position) != Some(&b':') {
            return Err(ParseError::new(
                src,
                Span::new(*position, *position),
                "expected ':' after a flow mapping key",
            ));
        }
        *position += 1;
        skip_flow_space(src, position)?;
        let value = if matches!(src.as_bytes().get(*position), Some(b',' | b'}')) {
            let at = *position;
            doc.push(Node::Scalar {
                kind: ScalarKind::Null,
                span: Span::new(at, at),
                lit: Lit::Null,
            })
        } else {
            parse_flow(doc, src, position, depth + 1)?
        };
        let pair = doc.push(Node::Pair { key, value });
        children.push(pair);
        skip_flow_space(src, position)?;
        match src.as_bytes().get(*position).copied() {
            Some(b',') => {
                *position += 1;
            }
            Some(b'}') => {
                *position += 1;
                break;
            }
            Some(_) => {
                return Err(ParseError::new(
                    src,
                    Span::new(*position, *position),
                    "expected ',' or '}' in a flow mapping",
                ));
            }
            None => {
                return Err(ParseError::new(
                    src,
                    Span::new(open, open + 1),
                    "unclosed flow mapping ('{')",
                ));
            }
        }
    }
    Ok(doc.push(Node::Map { children }))
}

fn parse_flow_seq(
    doc: &mut Doc,
    src: &str,
    position: &mut usize,
    depth: usize,
) -> Result<NodeId, ParseError> {
    let open = *position;
    *position += 1;
    let mut children = Vec::new();
    loop {
        skip_flow_space(src, position)?;
        match src.as_bytes().get(*position).copied() {
            None => {
                return Err(ParseError::new(
                    src,
                    Span::new(open, open + 1),
                    "unclosed flow sequence ('[')",
                ));
            }
            Some(b']') => {
                *position += 1;
                break;
            }
            _ => {}
        }
        let value = parse_flow(doc, src, position, depth + 1)?;
        children.push(value);
        skip_flow_space(src, position)?;
        match src.as_bytes().get(*position).copied() {
            Some(b',') => {
                *position += 1;
            }
            Some(b']') => {
                *position += 1;
                break;
            }
            Some(_) => {
                return Err(ParseError::new(
                    src,
                    Span::new(*position, *position),
                    "expected ',' or ']' in a flow sequence",
                ));
            }
            None => {
                return Err(ParseError::new(
                    src,
                    Span::new(open, open + 1),
                    "unclosed flow sequence ('[')",
                ));
            }
        }
    }
    Ok(doc.push(Node::Seq { children }))
}

/// Whitespace and comments between flow tokens; newlines are ordinary
/// whitespace, which is what lets a flow collection span lines.
fn skip_flow_space(src: &str, position: &mut usize) -> Result<(), ParseError> {
    loop {
        let Some(byte) = src.as_bytes().get(*position).copied() else {
            return Ok(());
        };
        match byte {
            b' ' | b'\t' | b'\r' | b'\n' => *position += 1,
            b'#' => {
                return Err(ParseError::new(
                    src,
                    Span::new(*position, *position + 1),
                    "comments inside flow collections are not supported in v1",
                ));
            }
            _ => return Ok(()),
        }
    }
}

fn flow_plain_span(src: &str, start: usize, key: bool) -> (usize, usize) {
    let bytes = src.as_bytes();
    let mut end = start;
    while end < bytes.len() {
        let byte = bytes[end];
        if matches!(byte, b',' | b']' | b'}' | b'\n' | b'\r') {
            break;
        }
        if key && byte == b':' {
            let next = bytes.get(end + 1).copied();
            if next.is_none() || matches!(next, Some(b' ' | b'\t' | b'\n' | b',' | b']' | b'}')) {
                break;
            }
        }
        if byte == b'#' && end > start && matches!(bytes[end - 1], b' ' | b'\t') {
            break;
        }
        end += 1;
    }
    let mut trimmed_end = end;
    while trimmed_end > start && matches!(bytes[trimmed_end - 1], b' ' | b'\t') {
        trimmed_end -= 1;
    }
    let mut trimmed_start = start;
    while trimmed_start < trimmed_end && matches!(bytes[trimmed_start], b' ' | b'\t') {
        trimmed_start += 1;
    }
    (trimmed_start, trimmed_end)
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

struct Out<'a> {
    sink: &'a mut dyn Sink,
    pretty: bool,
    step: usize,
    depth: usize,
    nest: usize,
    wrote: bool,
}

impl<'a> Out<'a> {
    fn new(sink: &'a mut dyn Sink, opts: &RenderOpts) -> Self {
        let (pretty, step) = match opts.style {
            Style::Pretty { indent } => (true, indent.min(MAX_INDENT)),
            Style::Minify => (false, 0),
        };
        Self {
            sink,
            pretty,
            step,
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

    fn begin(&mut self) {
        if self.wrote {
            self.sink.text("\n");
        }
        self.wrote = true;
        self.sink
            .spaces(self.depth.checked_mul(self.step).unwrap_or(0));
    }

    fn blank_line(&mut self) {
        if self.wrote {
            self.sink.text("\n");
        }
        self.wrote = true;
    }
}

fn render_document(doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError> {
    let mut out = Out::new(sink, opts);
    let mut documents = 0_usize;
    for &child in doc.children(doc.root) {
        if matches!(doc.node(child), Some(Node::Comment { .. })) {
            if out.pretty {
                render_node(doc, child, &mut out)?;
            }
            continue;
        }
        if documents > 0 {
            out.begin();
            out.tok(TokKind::Punct, "---");
        }
        if out.pretty {
            render_node(doc, child, &mut out)?;
        } else {
            out.begin();
            render_flow_value(doc, child, &mut out)?;
        }
        documents += 1;
    }
    if documents == 0 {
        out.begin();
        out.tok(TokKind::Null, "null");
    }
    Ok(())
}

fn render_node(doc: &Doc, id: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    match doc.node(id) {
        Some(Node::Map { .. }) => render_map(doc, id, out),
        Some(Node::Seq { .. }) => render_seq(doc, id, out),
        Some(Node::Scalar { .. } | Node::Raw { .. }) => {
            out.begin();
            render_scalar(doc, id, out, false)
        }
        Some(Node::Comment { span }) => {
            out.begin();
            out.tok(TokKind::Comment, doc.slice(*span));
            Ok(())
        }
        Some(Node::Elem { .. }) => Err(RenderError::new(
            "YAML cannot express an XML/HTML element node",
        )),
        Some(Node::Pair { .. }) => Err(RenderError::new("cannot render a bare pair as a value")),
        Some(Node::Root { .. }) => Err(RenderError::new("cannot render a nested document root")),
        None => Err(RenderError::new("node is outside the document")),
    }
}

fn render_map(doc: &Doc, map: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    if out.nest >= MAX_DEPTH {
        return Err(RenderError::new(format!(
            "document nested too deeply (limit {MAX_DEPTH})"
        )));
    }
    out.nest += 1;
    let result = render_map_inner(doc, map, out);
    out.nest -= 1;
    result
}

fn render_map_inner(doc: &Doc, map: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    let children = doc.children(map);
    if children.is_empty() {
        out.begin();
        out.tok(TokKind::Punct, "{}");
        return Ok(());
    }
    for &child in children {
        match doc.node(child) {
            Some(Node::Comment { span }) => {
                out.begin();
                out.tok(TokKind::Comment, doc.slice(*span));
            }
            Some(Node::Pair { .. }) => {
                out.begin();
                render_pair(doc, child, out)?;
            }
            _ => {
                return Err(RenderError::new(
                    "YAML mapping child is not a pair or comment",
                ));
            }
        }
    }
    Ok(())
}

fn render_pair(doc: &Doc, pair: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    let Some(Node::Pair { key, value }) = doc.node(pair) else {
        return Err(RenderError::new("YAML entry is not a pair"));
    };
    let name = doc.leaf_text(*key).unwrap_or_default();
    out.tok(TokKind::Key, &quote(&name, false));
    out.tok(TokKind::Punct, ":");
    render_value_after_key(doc, *value, out)
}

fn render_value_after_key(doc: &Doc, id: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    match doc.node(id) {
        Some(Node::Map { children }) if !children.is_empty() => {
            out.depth += 1;
            render_map(doc, id, out)?;
            out.depth -= 1;
        }
        Some(Node::Seq { children }) if !children.is_empty() => {
            out.depth += 1;
            render_seq(doc, id, out)?;
            out.depth -= 1;
        }
        Some(Node::Map { .. }) => {
            out.text(" ");
            out.tok(TokKind::Punct, "{}");
        }
        Some(Node::Seq { .. }) => {
            out.text(" ");
            out.tok(TokKind::Punct, "[]");
        }
        _ => {
            out.text(" ");
            render_scalar(doc, id, out, true)?;
        }
    }
    Ok(())
}

fn render_seq(doc: &Doc, seq: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    if out.nest >= MAX_DEPTH {
        return Err(RenderError::new(format!(
            "document nested too deeply (limit {MAX_DEPTH})"
        )));
    }
    out.nest += 1;
    let result = render_seq_inner(doc, seq, out);
    out.nest -= 1;
    result
}

fn render_seq_inner(doc: &Doc, seq: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    let children = doc.children(seq);
    if children.is_empty() {
        out.begin();
        out.tok(TokKind::Punct, "[]");
        return Ok(());
    }
    for &child in children {
        match doc.node(child) {
            Some(Node::Comment { span }) => {
                out.begin();
                out.tok(TokKind::Comment, doc.slice(*span));
            }
            Some(Node::Pair { .. }) => return Err(RenderError::new("YAML sequence holds a pair")),
            _ => {
                out.begin();
                render_item(doc, child, out)?;
            }
        }
    }
    Ok(())
}

fn render_item(doc: &Doc, id: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    match doc.node(id) {
        Some(Node::Map { children }) if !children.is_empty() => {
            // Keep the common `- key: value` shape: the first pair rides on
            // the dash line and later entries line up under the key.
            let inline = matches!(doc.node(children[0]), Some(Node::Pair { .. }));
            out.tok(TokKind::Punct, "-");
            out.text(" ");
            out.depth += 1;
            if inline {
                for (index, &child) in children.iter().enumerate() {
                    match doc.node(child) {
                        Some(Node::Pair { .. }) => {
                            if index > 0 {
                                out.begin();
                            }
                            render_pair(doc, child, out)?;
                        }
                        Some(Node::Comment { span }) => {
                            out.begin();
                            out.tok(TokKind::Comment, doc.slice(*span));
                        }
                        _ => {
                            return Err(RenderError::new(
                                "YAML sequence mapping child is not a pair",
                            ));
                        }
                    }
                }
            } else {
                out.blank_line();
                render_map(doc, id, out)?;
            }
            out.depth -= 1;
        }
        Some(Node::Seq { children }) if !children.is_empty() => {
            out.tok(TokKind::Punct, "-");
            out.depth += 1;
            render_seq(doc, id, out)?;
            out.depth -= 1;
        }
        Some(Node::Map { .. }) => {
            out.tok(TokKind::Punct, "-");
            out.text(" ");
            out.tok(TokKind::Punct, "{}");
        }
        Some(Node::Seq { .. }) => {
            out.tok(TokKind::Punct, "-");
            out.text(" ");
            out.tok(TokKind::Punct, "[]");
        }
        Some(Node::Comment { span }) => {
            out.tok(TokKind::Comment, doc.slice(*span));
        }
        _ => {
            out.tok(TokKind::Punct, "-");
            out.text(" ");
            render_scalar(doc, id, out, true)?;
        }
    }
    Ok(())
}

fn render_scalar(
    doc: &Doc,
    id: NodeId,
    out: &mut Out<'_>,
    inline: bool,
) -> Result<(), RenderError> {
    match doc.node(id) {
        Some(Node::Scalar { kind, span, lit }) => {
            let text = doc.leaf_text(id).unwrap_or_default();
            match kind {
                ScalarKind::Str => {
                    let control = text
                        .chars()
                        .any(|ch| ch == '\r' || (ch < '\u{20}' && ch != '\n') || ch == '\u{7f}');
                    let block =
                        inline && (1..=9).contains(&out.step) && text.contains('\n') && !control;
                    if block {
                        render_block_scalar(&text, out);
                    } else {
                        out.tok(TokKind::Str, &quote(&text, false));
                    }
                }
                ScalarKind::Bool => {
                    let value = match lit {
                        Lit::Bool(value) => *value,
                        _ => text.eq_ignore_ascii_case("true"),
                    };
                    out.tok(TokKind::Bool, if value { "true" } else { "false" });
                }
                ScalarKind::Null => out.tok(TokKind::Null, "null"),
                ScalarKind::Int | ScalarKind::Float => {
                    let rendered = match lit {
                        Lit::Int(value) => value.to_string(),
                        Lit::Float(value) => yaml_float(*value),
                        _ => {
                            let source = doc.slice(*span);
                            if source.is_empty() {
                                return Err(RenderError::new("YAML scalar lost its source text"));
                            }
                            source.to_string()
                        }
                    };
                    out.tok(TokKind::Num, &rendered);
                }
                ScalarKind::Raw => out.tok(TokKind::Raw, doc.slice(*span)),
            }
            Ok(())
        }
        Some(Node::Raw { kind, span }) => {
            out.tok(*kind, doc.slice(*span));
            Ok(())
        }
        _ => Err(RenderError::new("expected a scalar value")),
    }
}

fn render_block_scalar(text: &str, out: &mut Out<'_>) {
    let trailing = text.len() - text.trim_end_matches('\n').len();
    let body = &text[..text.len() - trailing];
    let chomp = match trailing {
        0 => "-",
        1 => "",
        _ => "+",
    };
    let digit = char::from(b'0' + out.step as u8).to_string();
    out.tok(TokKind::Punct, "|");
    out.tok(TokKind::Punct, &digit);
    if !chomp.is_empty() {
        out.tok(TokKind::Punct, chomp);
    }
    let lines: Vec<&str> = if trailing == 0 {
        text.split('\n').collect()
    } else if body.is_empty() {
        vec![""; trailing]
    } else {
        let mut lines: Vec<&str> = body.split('\n').collect();
        lines.resize(lines.len() + trailing - 1, "");
        lines
    };
    out.depth += 1;
    for line in lines {
        if line.is_empty() {
            out.blank_line();
        } else {
            out.begin();
            out.tok(TokKind::Str, line);
        }
    }
    out.depth -= 1;
}

fn render_flow_value(doc: &Doc, id: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    let container = matches!(doc.node(id), Some(Node::Map { .. } | Node::Seq { .. }));
    if container {
        if out.nest >= MAX_DEPTH {
            return Err(RenderError::new(format!(
                "document nested too deeply (limit {MAX_DEPTH})"
            )));
        }
        out.nest += 1;
    }
    let result = render_flow_value_inner(doc, id, out);
    if container {
        out.nest -= 1;
    }
    result
}

fn render_flow_value_inner(doc: &Doc, id: NodeId, out: &mut Out<'_>) -> Result<(), RenderError> {
    match doc.node(id) {
        Some(Node::Map { children }) => {
            out.tok(TokKind::Punct, "{");
            let mut first = true;
            for &child in children {
                let Some(Node::Pair { key, value }) = doc.node(child) else {
                    if matches!(doc.node(child), Some(Node::Comment { .. })) {
                        continue;
                    }
                    return Err(RenderError::new("YAML mapping child is not a pair"));
                };
                if !first {
                    out.tok(TokKind::Punct, ",");
                    out.text(" ");
                }
                first = false;
                let name = doc.leaf_text(*key).unwrap_or_default();
                out.tok(TokKind::Key, &quote(&name, true));
                out.tok(TokKind::Punct, ":");
                out.text(" ");
                render_flow_value(doc, *value, out)?;
            }
            out.tok(TokKind::Punct, "}");
            Ok(())
        }
        Some(Node::Seq { children }) => {
            out.tok(TokKind::Punct, "[");
            let mut first = true;
            for &child in children {
                if matches!(doc.node(child), Some(Node::Comment { .. })) {
                    continue;
                }
                if !first {
                    out.tok(TokKind::Punct, ",");
                    out.text(" ");
                }
                first = false;
                render_flow_value(doc, child, out)?;
            }
            out.tok(TokKind::Punct, "]");
            Ok(())
        }
        Some(Node::Scalar { kind, span, lit }) => {
            let text = doc.leaf_text(id).unwrap_or_default();
            match kind {
                ScalarKind::Str => out.tok(TokKind::Str, &quote(&text, true)),
                ScalarKind::Bool => {
                    let value = match lit {
                        Lit::Bool(value) => *value,
                        _ => text.eq_ignore_ascii_case("true"),
                    };
                    out.tok(TokKind::Bool, if value { "true" } else { "false" });
                }
                ScalarKind::Null => out.tok(TokKind::Null, "null"),
                ScalarKind::Int | ScalarKind::Float => {
                    let rendered = match lit {
                        Lit::Int(value) => value.to_string(),
                        Lit::Float(value) => yaml_float(*value),
                        _ => {
                            let source = doc.slice(*span);
                            if source.is_empty() {
                                return Err(RenderError::new("YAML scalar lost its source text"));
                            }
                            source.to_string()
                        }
                    };
                    out.tok(TokKind::Num, &rendered);
                }
                ScalarKind::Raw => out.tok(TokKind::Raw, doc.slice(*span)),
            }
            Ok(())
        }
        Some(Node::Raw { kind, span }) => {
            out.tok(*kind, doc.slice(*span));
            Ok(())
        }
        Some(Node::Comment { .. }) => Ok(()),
        Some(Node::Elem { .. }) => Err(RenderError::new(
            "YAML cannot express an XML/HTML element node",
        )),
        Some(Node::Pair { .. }) => Err(RenderError::new("cannot render a bare pair as a value")),
        Some(Node::Root { .. }) => Err(RenderError::new("cannot render a nested document root")),
        None => Err(RenderError::new("node is outside the document")),
    }
}

/// Minimal quoting: a plain scalar may stay bare only when it round-trips to
/// the same `Str` and cannot be mistaken for structure.
fn needs_quote(text: &str, flow: bool) -> bool {
    if text.is_empty() {
        return true;
    }
    if text.starts_with([' ', '\t']) || text.ends_with([' ', '\t']) {
        return true;
    }
    if !matches!(resolve_plain(text), ScalarKind::Str) {
        return true;
    }
    let Some(first) = text.chars().next() else {
        return true;
    };
    if "-?:,[]{}#&*!|>'\"%@`".contains(first) {
        return true;
    }
    if text == "..." || text.starts_with("<<") {
        return true;
    }
    if text
        .chars()
        .any(|ch| (ch as u32) < 0x20 || ch as u32 == 0x7f)
    {
        return true;
    }
    if text.contains(": ") || text.contains(" #") {
        return true;
    }
    if flow
        && text
            .chars()
            .any(|ch| matches!(ch, ',' | '[' | ']' | '{' | '}' | ':' | '#'))
    {
        return true;
    }
    if !flow && text.ends_with(':') {
        return true;
    }
    false
}

/// Canonical YAML spelling of a float: `.inf`, `-.inf`, `.nan`, or a decimal
/// with `.0` when it would otherwise read as an integer.
fn yaml_float(value: f64) -> String {
    if value.is_nan() {
        return ".nan".to_string();
    }
    if value == f64::INFINITY {
        return ".inf".to_string();
    }
    if value == f64::NEG_INFINITY {
        return "-.inf".to_string();
    }
    let mut text = value.to_string();
    if !text.contains(['.', 'e', 'E']) {
        text.push_str(".0");
    }
    text
}

fn quote(text: &str, flow: bool) -> String {
    if !needs_quote(text, flow) {
        return text.to_string();
    }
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
                let _ = write!(out, "\\x{:02x}", ch as u32);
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
    use crate::core::traverse;
    use crate::formats::Format;

    fn parse_result(input: &str) -> Result<Doc, ParseError> {
        Yaml.parse(input, &ParseOpts::default())
    }

    fn parse(input: &str) -> Doc {
        parse_result(input).expect("parse")
    }

    fn render(doc: &Doc, style: Style) -> String {
        let mut sink = crate::core::sink::PlainSink::new();
        Yaml.render(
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
        signature_with(doc, false)
    }

    /// Minified output drops comments, so compare the values only.
    fn signature_without_comments(doc: &Doc) -> String {
        signature_with(doc, true)
    }

    fn signature_with(doc: &Doc, skip_comments: bool) -> String {
        fn walk(doc: &Doc, id: NodeId, out: &mut String, skip_comments: bool) {
            match doc.node(id) {
                Some(Node::Root { children } | Node::Map { children } | Node::Seq { children }) => {
                    let name = match doc.node(id) {
                        Some(Node::Root { .. }) => "root",
                        Some(Node::Seq { .. }) => "seq",
                        _ => "map",
                    };
                    let _ = write!(out, "{name}[");
                    for &child in children {
                        if skip_comments && matches!(doc.node(child), Some(Node::Comment { .. })) {
                            continue;
                        }
                        walk(doc, child, out, skip_comments);
                        out.push(',');
                    }
                    out.push(']');
                }
                Some(Node::Pair { key, value }) => {
                    out.push_str("pair(");
                    walk(doc, *key, out, skip_comments);
                    out.push('=');
                    walk(doc, *value, out, skip_comments);
                    out.push(')');
                }
                Some(Node::Scalar { kind, lit, .. }) => {
                    let text = match lit {
                        Lit::Str(text) | Lit::Raw(text) => text.to_string(),
                        Lit::Int(value) => value.to_string(),
                        Lit::Float(value) => value.to_string(),
                        Lit::Bool(value) => value.to_string(),
                        Lit::Null => "null".to_string(),
                    };
                    let _ = write!(out, "{kind:?}:{text:?}");
                }
                Some(Node::Comment { span }) => {
                    let _ = write!(out, "comment:{:?}", doc.slice(*span));
                }
                Some(Node::Elem { .. }) => out.push_str("elem"),
                Some(Node::Raw { span, .. }) => {
                    let _ = write!(out, "raw:{:?}", doc.slice(*span));
                }
                None => out.push_str("none"),
            }
        }
        let mut out = String::new();
        walk(doc, doc.root, &mut out, skip_comments);
        out
    }

    fn doc_with_value(text: &str) -> Doc {
        let mut doc = Doc::new("yaml");
        let root = doc.push(Node::Map {
            children: Vec::new(),
        });
        doc.push_child(doc.root, root);
        let key = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::EMPTY,
            lit: Lit::Str("a".into()),
        });
        let value = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::EMPTY,
            lit: Lit::Str(text.into()),
        });
        let pair = doc.push(Node::Pair { key, value });
        doc.push_child(root, pair);
        doc
    }

    fn sole(doc: &Doc) -> NodeId {
        let first = doc.children(doc.root)[0];
        traverse::each(doc, first)[0]
    }

    const RICH: &str = "\
# top comment
name: dq
version: 1.2
enabled: true
missing: null
hex: 0x1f
oct: 0o17
bin: 0b101
big: 1_000
ratio: 3.14
special: .inf
# middle comment
items:
  - alpha
  - 2
  - nested:
      key: deep
      flow: {a: 1, b: [1, 2], c: \"x\"}
quoted: \"tab:\\there\"
single: 'it''s'
literal: |
  line one
  line two
folded: >-
  folded
  text
keep: |+
  keep

strip: |-
  strip
# trailing comment
";

    #[test]
    fn signature_round_trips_pretty_and_minified() {
        let doc = parse(RICH);
        let pretty = render(&doc, Style::Pretty { indent: 2 });
        assert_eq!(signature(&parse(&pretty)), signature(&doc), "{pretty}");
        let minified = render(&doc, Style::Minify);
        assert_eq!(
            signature_without_comments(&parse(&minified)),
            signature_without_comments(&doc),
            "{minified}"
        );
    }

    #[test]
    fn multi_document_round_trips() {
        let doc = parse("---\na: 1\n---\n- x\n- y\n");
        assert_eq!(doc.children(doc.root).len(), 2);
        let text = render(&doc, Style::Pretty { indent: 2 });
        assert!(text.contains("---\n"), "{text}");
        let again = parse(&text);
        assert_eq!(signature(&again), signature(&doc), "{text}");
    }

    #[test]
    fn pretty_parses_back_to_the_same_tree() {
        let doc = parse(RICH);
        let pretty = render(&doc, Style::Pretty { indent: 2 });
        let again = parse(&pretty);
        assert_eq!(signature(&again), signature(&doc), "{pretty}");
    }

    #[test]
    fn block_scalars_decode_each_chomping_mode() {
        let doc = parse(RICH);
        let first = doc.children(doc.root)[0];
        let value = |name: &str| {
            traverse::pairs(&doc, first)
                .find(|(key, _)| doc.leaf_text(*key).as_deref() == Some(name))
                .map(|(_, value)| doc.leaf_text(value).unwrap_or_default().into_owned())
                .unwrap()
        };
        assert_eq!(value("literal"), "line one\nline two\n");
        assert_eq!(value("folded"), "folded text");
        assert_eq!(value("keep"), "keep\n\n");
        assert_eq!(value("strip"), "strip");
    }

    #[test]
    fn spans_are_in_bounds_and_on_char_boundaries() {
        for input in [RICH, "---\na: 1\n---\n[{b: [1, 2]}]\n"] {
            let doc = parse(input);
            let mut leaves = Vec::new();
            traverse::leaves(&doc, doc.root, &mut leaves);
            for id in leaves {
                let span = doc.span(id);
                assert!(span.start <= span.end, "{span:?}");
                assert!((span.end as usize) <= doc.src.len(), "{span:?}");
                assert!(doc.src.is_char_boundary(span.start as usize));
                assert!(doc.src.is_char_boundary(span.end as usize));
            }
        }
    }

    #[test]
    fn rejects_constructs_with_line_and_column() {
        let cases = [
            ("a: &anchor\n", "anchors", 1, 4),
            ("a: *alias\n", "aliases", 1, 4),
            ("a: !!str x\n", "tags", 1, 4),
            ("<<: {a: 1}\n", "merge keys", 1, 1),
            ("%YAML 1.2\n---\na: 1\n", "directives", 1, 1),
            ("? key\n: value\n", "complex mapping keys", 1, 1),
            ("a:\n\tb: 1\n", "tabs", 2, 1),
            ("a: 1\na: 2\n", "duplicate key", 2, 1),
            ("a: 1\n  b: 2\n", "inconsistent indentation", 2, 3),
            ("a: [1, 2\n", "unclosed flow sequence", 1, 4),
            ("a: {b: 1\n", "unclosed flow mapping", 1, 4),
            ("a: \"multi\nline\"\n", "multi-line quoted", 1, 4),
            ("a: {b: 1 # nope\n}\n", "comments inside flow", 1, 10),
        ];
        for (input, needle, line, col) in cases {
            let error = parse_result(input).unwrap_err();
            assert!(
                error.msg.contains(needle),
                "{input:?}: message {:?} lacks {needle:?}",
                error.msg
            );
            assert_eq!((error.line, error.col), (line, col), "{input:?}: {error}");
        }
    }

    #[test]
    fn plain_scalars_resolve_with_the_core_schema() {
        let cases = [
            ("true", ScalarKind::Bool),
            ("True", ScalarKind::Bool),
            ("FALSE", ScalarKind::Bool),
            ("null", ScalarKind::Null),
            ("~", ScalarKind::Null),
            ("0", ScalarKind::Int),
            ("-12", ScalarKind::Int),
            ("0x1f", ScalarKind::Int),
            ("0o17", ScalarKind::Int),
            ("0b101", ScalarKind::Int),
            ("1_000", ScalarKind::Int),
            ("1.0", ScalarKind::Float),
            (".5", ScalarKind::Float),
            ("1e3", ScalarKind::Float),
            (".inf", ScalarKind::Float),
            ("-.NaN", ScalarKind::Float),
            ("yes", ScalarKind::Str),
            ("on", ScalarKind::Str),
            ("12abc", ScalarKind::Str),
        ];
        for (text, expected) in cases {
            assert_eq!(resolve_plain(text), expected, "{text:?}");
        }
    }

    #[test]
    fn flow_collections_span_lines_and_nest() {
        let doc = parse("a: {b: [1,\n  2, {c: d}], e: \"x\"}\n");
        let map = doc.children(doc.root)[0];
        let (_, value) = traverse::pairs(&doc, map).next().unwrap();
        let Some(Node::Map { .. }) = doc.node(value) else {
            panic!("flow mapping did not parse");
        };
        let text = render(&doc, Style::Pretty { indent: 2 });
        assert_eq!(
            signature(&parse(&text)),
            signature(&doc),
            "pretty flow output:\n{text}"
        );
        let compact = render(&doc, Style::Minify);
        assert!(compact.starts_with('{'), "{compact}");
    }

    #[test]
    fn block_scalars_honour_explicit_indent_and_nested_sequences() {
        let doc = parse("a: |2\n  two\n  lines\nb:\n  - - 1\n    - 2\n");
        let map = doc.children(doc.root)[0];
        let mut values = traverse::pairs(&doc, map).map(|(_, value)| value);
        let text = values.next().unwrap();
        assert_eq!(
            doc.leaf_text(text).as_deref(),
            Some("two\nlines\n"),
            "explicit indentation indicator"
        );
        let nested = values.next().unwrap();
        assert!(matches!(doc.node(nested), Some(Node::Seq { .. })));
        let rendered = render(&doc, Style::Pretty { indent: 2 });
        assert_eq!(signature(&parse(&rendered)), signature(&doc), "{rendered}");
    }

    #[test]
    fn tricky_strings_round_trip_as_strings() {
        let cases = [
            "yes",
            "no",
            "on",
            "null",
            "~",
            "1.0",
            "0x1f",
            "- lead",
            "a: b",
            "a #b",
            "",
            "line\nline",
            "*alias",
            "@at",
            "True",
        ];
        for text in cases {
            let doc = doc_with_value(text);
            for style in [Style::Pretty { indent: 2 }, Style::Minify] {
                let rendered = render(&doc, style);
                let parsed = parse(&rendered);
                let value = sole(&parsed);
                assert!(
                    signature(&parsed).contains("Str"),
                    "{text:?} became a non-string: {rendered:?}"
                );
                let Some(Node::Scalar {
                    kind: ScalarKind::Str,
                    ..
                }) = parsed.node(value)
                else {
                    panic!("{text:?} did not stay a string: {rendered:?}");
                };
                assert_eq!(
                    parsed.leaf_text(value).as_deref(),
                    Some(text),
                    "{text:?} via {style:?} -> {rendered:?}"
                );
            }
        }
    }

    #[test]
    fn unrepresentable_nodes_are_render_errors() {
        let mut doc = Doc::new("yaml");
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
        doc.push_child(doc.root, elem);
        let mut sink = crate::core::sink::PlainSink::new();
        let error = Yaml
            .render(&doc, &RenderOpts::default(), &mut sink)
            .unwrap_err();
        assert!(error.msg.contains("element"), "{error}");
    }

    #[test]
    fn escaped_cr_in_a_quoted_scalar_stays_content() {
        let doc = parse("a: \"x\\ry\"\r\n");
        let map = doc.children(doc.root)[0];
        let pair = doc.children(map)[0];
        let Some(Node::Pair { value, .. }) = doc.node(pair) else {
            panic!("expected a pair");
        };
        assert_eq!(doc.leaf_text(*value).as_deref(), Some("x\ry"));
    }

    #[test]
    fn literal_nul_is_rejected_with_a_position() {
        let err = parse_result("a: x\0y\n").expect_err("NUL should be rejected");
        assert!(err.msg.contains("NUL"), "{err}");
        assert_eq!((err.line, err.col), (1, 5), "{err}");
    }

    #[test]
    fn huge_indent_is_clamped_without_overflow() {
        let doc = parse("a:\n  b: 1\n");
        let huge = render(&doc, Style::Pretty { indent: usize::MAX });
        let clamped = render(&doc, Style::Pretty { indent: MAX_INDENT });
        assert_eq!(huge, clamped);
        assert!(
            clamped.contains(&format!("\n{}b: 1", " ".repeat(MAX_INDENT))),
            "{clamped:?}"
        );
    }
}
