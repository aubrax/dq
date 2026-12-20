//! Tolerant HTML v1: tags, attributes, text, comments, a bare doctype and the
//! rawtext elements.
//!
//! # Scope
//!
//! This is deliberately *not* an HTML5 tree-construction implementation. It
//! recovers the common document shape and nothing more:
//!
//! * elements and attributes, quoted or unquoted, with boolean attributes
//!   (`disabled`) stored as a pair whose value span is empty;
//! * void elements (`br`, `img`, `input`, `meta`, `link`, `hr`, …) never get a
//!   close tag and are stored with `self_closing = true`;
//! * `<!doctype html>` is kept verbatim as [`Node::Raw`]; comments become
//!   [`Node::Comment`]; other `<!…>` and `<?…?>` forms pass through as raw;
//! * `script`, `style`, `textarea`, `title` and `template` hold their bytes as
//!   one [`Node::Raw`] child, re-emitted byte-for-byte, so `a < b` survives;
//! * the five predefined entities and `&#N;` / `&#xH;` are decoded and
//!   re-encoded; an unknown named entity is left alone;
//! * unknown tag names pass through, and a `p` or `li` (or anything else still
//!   open) is auto-closed when an ancestor closes;
//! * whitespace-only text is dropped outside `pre`, which is what lets the
//!   pretty printer re-indent without changing the parsed tree;
//! * a leading UTF-8 BOM is stripped, and every NUL in the input is replaced
//!   with U+FFFD as HTML5 input-stream preprocessing requires.
//!
//! Truly unbalanced markup (an unterminated start tag or quoted value) and
//! nesting past the depth limit are fatal; stray close tags are ignored.

use crate::core::doc::{Doc, Lit, Node, NodeId, ScalarKind, Span, TokKind};
use crate::core::error::{ParseError, RenderError};
use crate::core::sink::Sink;
use crate::formats::lexer::MAX_DEPTH;
use crate::formats::project::{self, MarkupBuilder, MarkupRules};
use crate::formats::{Format, OptionSupport, ParseOpts, Sniff};
use crate::render::{RenderOpts, Writer};

/// The HTML format.
#[derive(Clone, Copy, Debug, Default)]
pub struct Html;

impl Format for Html {
    fn name(&self) -> &'static str {
        "html"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["html", "htm"]
    }

    fn sniff(&self, head: &[u8]) -> Sniff {
        sniff_html(head)
    }

    fn options(&self) -> OptionSupport {
        OptionSupport {
            delim: false,
            no_header: false,
            root: true,
        }
    }

    fn parse(&self, src: &str, _opts: &ParseOpts) -> Result<Doc, ParseError> {
        parse_html(src)
    }

    fn render(&self, doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError> {
        let mut writer = Writer::new(sink, opts);
        if doc.fmt == "html" {
            return render_root(doc, &mut writer);
        }
        let projected = project_html(doc, opts)?;
        render_root(&projected, &mut writer)
    }
}

struct HtmlRules;

fn is_html_void(text: &str) -> bool {
    is_void(&text.to_ascii_lowercase())
}

impl MarkupRules for HtmlRules {
    fn elem_name(&self, name: &str, has_content: bool) -> (String, Option<String>) {
        if is_html_void(name) && has_content {
            ("entry".to_string(), Some(name.to_string()))
        } else {
            (name.to_string(), None)
        }
    }

    fn key_element(&self, name: &str, has_content: bool) -> (String, Option<String>) {
        if has_content && is_html_void(name) {
            ("entry".to_string(), Some(name.to_string()))
        } else {
            project::element_name(name)
        }
    }

    fn projected_name(&self, name: &str, has_content: bool) -> (String, Option<String>) {
        if is_html_void(name) && has_content {
            ("entry".to_string(), Some(name.to_string()))
        } else {
            project::element_name(name)
        }
    }
}

/// Project a foreign tree into an HTML document element shape.
fn project_html(source: &Doc, opts: &RenderOpts) -> Result<Doc, RenderError> {
    let rules = HtmlRules;
    let mut builder = MarkupBuilder::new(source, "html", &rules);
    let values = match source.node(source.root) {
        Some(Node::Root { .. }) => {
            let children: Vec<NodeId> = source
                .children(source.root)
                .iter()
                .copied()
                .filter(|&id| !project::is_markup_metadata(source, id))
                .collect();
            let content: Vec<NodeId> = children
                .iter()
                .copied()
                .filter(|&id| !matches!(source.node(id), Some(Node::Comment { .. })))
                .collect();
            let all_pairs = !content.is_empty()
                && content
                    .iter()
                    .all(|&id| matches!(source.node(id), Some(Node::Pair { .. })));
            if all_pairs {
                vec![source.root]
            } else {
                children
            }
        }
        Some(_) => vec![source.root],
        None => Vec::new(),
    };
    let direct_elem =
        if values.len() == 1 && matches!(source.node(values[0]), Some(Node::Elem { .. })) {
            Some(values[0])
        } else {
            None
        };
    let root_elem = if values.len() == 1 && direct_elem.is_none() {
        project::elem_projection(source, values[0])
    } else {
        None
    };
    let root_tag = direct_elem
        .and_then(|id| match source.node(id) {
            Some(Node::Elem { name, .. }) => Some(project::key_text(source, *name)),
            _ => None,
        })
        .or_else(|| root_elem.as_ref().map(|projected| projected.name.clone()));
    let rebuild = if let Some(id) = direct_elem {
        Some(builder.markup_elem(source, id)?)
    } else if let Some(projected) = root_elem {
        Some(builder.build_projected_elem(source, projected)?)
    } else {
        None
    };
    let start = builder.builder.out.src.len();
    builder.builder.out.src.push_str("<!doctype html>");
    let end = builder.builder.out.src.len();
    let doctype = builder.builder.out.push(Node::Raw {
        kind: TokKind::Decl,
        span: Span::new(start, end),
    });
    let html_element = match &rebuild {
        Some(element)
            if root_tag
                .as_deref()
                .is_some_and(|tag| tag.eq_ignore_ascii_case("html")) =>
        {
            *element
        }
        Some(element) => {
            let head = builder.markup_element("head", None, Vec::new());
            let body = builder.markup_element("body", None, vec![*element]);
            builder.markup_element("html", None, vec![head, body])
        }
        None => {
            let mut content = Vec::new();
            for &child in &values {
                builder.markup_content(source, child, None, &mut content)?;
            }
            let wrapper = builder.markup_element(&opts.root, None, content);
            let head = builder.markup_element("head", None, Vec::new());
            let body = builder.markup_element("body", None, vec![wrapper]);
            builder.markup_element("html", None, vec![head, body])
        }
    };
    let root = builder.root();
    builder.push_child(root, doctype);
    builder.push_child(root, html_element);
    let projected = builder.into_doc();
    project::reject_nul(&projected, "HTML")?;
    Ok(projected)
}

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

const RAWTEXT: &[&str] = &["script", "style", "textarea", "title", "template"];

fn is_void(name: &str) -> bool {
    VOID.contains(&name)
}

fn is_rawtext(name: &str) -> bool {
    RAWTEXT.contains(&name)
}

fn sniff_html(head: &[u8]) -> Sniff {
    let rest = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let start = rest
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
        .unwrap_or(rest.len());
    let rest = &rest[start..];
    if starts_ci(rest, b"<!doctype") {
        return Sniff::LIKELY;
    }
    for tag in [b"html".as_slice(), b"head", b"body", b"div", b"p"] {
        if starts_open_tag_ci(rest, tag) {
            return Sniff::LIKELY;
        }
    }
    if rest.starts_with(b"<") && rest.get(1).is_some_and(|&byte| is_name_start(byte)) {
        return Sniff::WEAK;
    }
    Sniff::NONE
}

fn starts_ci(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.len() >= prefix.len() && bytes[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// `<tag` followed by a boundary, case-insensitively.
fn starts_open_tag_ci(bytes: &[u8], tag: &[u8]) -> bool {
    if bytes.first() != Some(&b'<') || bytes.len() < tag.len() + 1 {
        return false;
    }
    if !bytes[1..1 + tag.len()].eq_ignore_ascii_case(tag) {
        return false;
    }
    match bytes.get(1 + tag.len()) {
        None => true,
        Some(&byte) => is_ws(byte) || matches!(byte, b'>' | b'/'),
    }
}

/// Decode the five predefined entities and numeric references. Unknown or
/// malformed references are kept literally, which is what a tolerant parser
/// should do.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    while let Some((_, ch)) = chars.next() {
        if ch != '&' {
            out.push(ch);
            continue;
        }
        let mut entity = String::new();
        let mut closed = false;
        while let Some(&(_, next)) = chars.peek() {
            chars.next();
            if next == ';' {
                closed = true;
                break;
            }
            entity.push(next);
            if entity.len() > 32 {
                break;
            }
        }
        if !closed {
            out.push('&');
            out.push_str(&entity);
            continue;
        }
        match entity_value(&entity) {
            Some(Some(ch)) => out.push(ch),
            Some(None) => out.push('\u{fffd}'),
            None => {
                out.push('&');
                out.push_str(&entity);
                out.push(';');
            }
        }
    }
    out
}

fn entity_value(entity: &str) -> Option<Option<char>> {
    match entity {
        "amp" => return Some(Some('&')),
        "lt" => return Some(Some('<')),
        "gt" => return Some(Some('>')),
        "quot" => return Some(Some('"')),
        "apos" => return Some(Some('\'')),
        _ => {}
    }
    let digits = entity.strip_prefix('#')?;
    let (radix, digits) = match digits.strip_prefix(['x', 'X']) {
        Some(hex) => (16, hex),
        None => (10, digits),
    };
    if digits.is_empty() {
        return Some(None);
    }
    let code = u32::from_str_radix(digits, radix).ok()?;
    if code == 0 {
        return Some(None);
    }
    Some(char::from_u32(code))
}

fn encode_text(text: &str) -> String {
    encode(text, false)
}

fn encode_attr(text: &str) -> String {
    encode(text, true)
}

fn encode(text: &str, attribute: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}

fn is_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

fn is_name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || matches!(byte, b'_' | b':') || byte >= 0x80
}

fn is_name_char(byte: u8) -> bool {
    is_name_start(byte) || byte.is_ascii_digit() || matches!(byte, b'-' | b'.')
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn bytes(&self) -> &'a [u8] {
        self.src.as_bytes()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes().get(self.pos).copied()
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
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

    fn eat_str(&mut self, text: &str) -> bool {
        if self.rest().starts_with(text) {
            self.pos += text.len();
            true
        } else {
            false
        }
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(is_ws) {
            self.pos += 1;
        }
    }

    fn err_at(&self, offset: usize, msg: impl Into<String>) -> ParseError {
        let start = offset.min(self.src.len());
        let end = (start + 1).min(self.src.len());
        ParseError::new(self.src, Span::new(start, end), msg)
    }

    fn err_here(&self, msg: impl Into<String>) -> ParseError {
        self.err_at(self.pos, msg)
    }

    fn parse_name(&mut self, what: &str) -> Result<Span, ParseError> {
        let start = self.pos;
        if !self.peek().is_some_and(is_name_start) {
            return Err(self.err_here(format!("expected {what}")));
        }
        while self.peek().is_some_and(is_name_char) {
            self.pos += 1;
        }
        Ok(Span::new(start, self.pos))
    }
}

fn looks_like_tag(src: &str, pos: usize) -> bool {
    src.as_bytes()
        .get(pos + 1)
        .is_some_and(|&byte| byte.is_ascii_alphabetic() || matches!(byte, b'/' | b'!' | b'?'))
}

fn parse_html(input: &str) -> Result<Doc, ParseError> {
    let stripped = input.strip_prefix('\u{feff}').unwrap_or(input);
    let replaced;
    let src = if stripped.contains('\0') {
        replaced = stripped.replace('\0', "\u{fffd}");
        replaced.as_str()
    } else {
        stripped
    };
    let mut parser = Parser::new(src);
    let mut doc = Doc::new("html");
    doc.src.push_str(src);

    // The synthetic root is the sentinel; every open element sits above it.
    let mut stack: Vec<(NodeId, String)> = vec![(doc.root, String::new())];

    while parser.peek().is_some() {
        if parser.peek() == Some(b'<') && looks_like_tag(parser.src, parser.pos) {
            if parser.rest().starts_with("<!--") {
                let comment = parse_comment(&mut parser, &mut doc);
                append(&mut doc, &stack, comment);
            } else if starts_ci(parser.rest().as_bytes(), b"<!doctype") {
                let raw = parse_bang(&mut parser, &mut doc, TokKind::Decl);
                append(&mut doc, &stack, raw);
            } else if parser.rest().starts_with("<!") {
                let comment = parse_bang(&mut parser, &mut doc, TokKind::Comment);
                append(&mut doc, &stack, comment);
            } else if parser.rest().starts_with("<?") {
                let raw = parse_bang(&mut parser, &mut doc, TokKind::Decl);
                append(&mut doc, &stack, raw);
            } else if parser.rest().starts_with("</") {
                parse_close_tag(&mut parser, &mut stack)?;
            } else {
                parse_start_tag(&mut parser, &mut doc, &mut stack)?;
            }
        } else {
            parse_text(&mut parser, &mut doc, &stack);
        }
    }
    Ok(doc)
}

fn append(doc: &mut Doc, stack: &[(NodeId, String)], id: NodeId) {
    let parent = stack.last().map_or(doc.root, |(id, _)| *id);
    doc.push_child(parent, id);
}

fn parse_text(parser: &mut Parser<'_>, doc: &mut Doc, stack: &[(NodeId, String)]) {
    let start = parser.pos;
    while parser.peek().is_some() {
        if parser.peek() == Some(b'<') && looks_like_tag(parser.src, parser.pos) {
            break;
        }
        parser.bump();
    }
    let raw = &parser.src[start..parser.pos];
    let in_pre = stack.iter().any(|(_, name)| name == "pre");
    if in_pre || !raw.trim().is_empty() {
        let node = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::new(start, parser.pos),
            lit: Lit::Str(decode_entities(raw).into_boxed_str()),
        });
        append(doc, stack, node);
    }
}

fn parse_comment(parser: &mut Parser<'_>, doc: &mut Doc) -> NodeId {
    let start = parser.pos;
    let end = parser.src[start + 4..]
        .find("-->")
        .map_or(parser.src.len(), |offset| start + 4 + offset + 3);
    parser.pos = end;
    doc.push(Node::Comment {
        span: Span::new(start, end),
    })
}

/// `<!doctype …>`, a bogus `<!…>` or `<?…?>`: everything up to the first `>`.
fn parse_bang(parser: &mut Parser<'_>, doc: &mut Doc, kind: TokKind) -> NodeId {
    let start = parser.pos;
    let end = parser.src[start..]
        .find('>')
        .map_or(parser.src.len(), |offset| start + offset + 1);
    parser.pos = end;
    if kind == TokKind::Comment {
        doc.push(Node::Comment {
            span: Span::new(start, end),
        })
    } else {
        doc.push(Node::Raw {
            kind: TokKind::Decl,
            span: Span::new(start, end),
        })
    }
}

fn parse_close_tag(
    parser: &mut Parser<'_>,
    stack: &mut Vec<(NodeId, String)>,
) -> Result<(), ParseError> {
    let start = parser.pos;
    parser.pos += 2;
    if parser.peek().is_none() {
        return Err(parser.err_at(start, "unterminated closing tag"));
    }
    let name_span = parser.parse_name("a closing tag name")?;
    let name = parser.src[name_span.start as usize..name_span.end as usize].to_ascii_lowercase();
    while parser.peek().is_some_and(|byte| byte != b'>') {
        parser.bump();
    }
    if !parser.eat(b'>') {
        return Err(parser.err_at(start, "unterminated closing tag"));
    }
    if let Some(index) = stack.iter().rposition(|(_, open)| open == &name)
        && index > 0
    {
        stack.truncate(index);
    }
    Ok(())
}

fn parse_start_tag(
    parser: &mut Parser<'_>,
    doc: &mut Doc,
    stack: &mut Vec<(NodeId, String)>,
) -> Result<(), ParseError> {
    let start = parser.pos;
    parser.bump(); // '<'
    let name_span = parser.parse_name("a tag name")?;
    let name_text = &parser.src[name_span.start as usize..name_span.end as usize];
    let lower = name_text.to_ascii_lowercase();
    let name = doc.push(Node::Scalar {
        kind: ScalarKind::Str,
        span: name_span,
        lit: Lit::Str(name_text.into()),
    });

    let mut attrs = Vec::new();
    let mut self_closing = false;
    loop {
        parser.skip_ws();
        if parser.eat_str("/>") {
            self_closing = true;
            break;
        }
        if parser.eat(b'>') {
            break;
        }
        if parser.peek().is_none() {
            return Err(parser.err_at(start, format!("unterminated tag <{name_text}")));
        }
        let key_start = parser.pos;
        while parser
            .peek()
            .is_some_and(|byte| !is_ws(byte) && !matches!(byte, b'=' | b'>' | b'/'))
        {
            parser.bump();
        }
        if parser.pos == key_start {
            return Err(parser.err_here("expected an attribute name"));
        }
        let key_span = Span::new(key_start, parser.pos);
        parser.skip_ws();
        let mut value_span = Span::new(parser.pos, parser.pos);
        if parser.eat(b'=') {
            parser.skip_ws();
            match parser.peek() {
                Some(quote @ (b'"' | b'\'')) => {
                    parser.bump();
                    let value_start = parser.pos;
                    while parser.peek() != Some(quote) {
                        if parser.peek().is_none() {
                            return Err(parser.err_at(value_start, "unterminated attribute value"));
                        }
                        parser.bump();
                    }
                    value_span = Span::new(value_start, parser.pos);
                    parser.bump();
                }
                Some(_) => {
                    let value_start = parser.pos;
                    while parser
                        .peek()
                        .is_some_and(|byte| !is_ws(byte) && byte != b'>')
                    {
                        parser.bump();
                    }
                    value_span = Span::new(value_start, parser.pos);
                }
                None => return Err(parser.err_here("expected an attribute value")),
            }
        }
        let decoded =
            decode_entities(&parser.src[value_span.start as usize..value_span.end as usize]);
        let key_text = &parser.src[key_span.start as usize..key_span.end as usize];
        let key = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: key_span,
            lit: Lit::Str(key_text.into()),
        });
        let value = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: value_span,
            lit: Lit::Str(decoded.into_boxed_str()),
        });
        attrs.push(doc.push(Node::Pair { key, value }));
    }

    let void = is_void(&lower);
    let element = doc.push(Node::Elem {
        name,
        attrs,
        children: Vec::new(),
        self_closing: self_closing || void,
    });
    append(doc, stack, element);
    if self_closing || void {
        return Ok(());
    }
    if is_rawtext(&lower) {
        if let Some(raw) = parse_rawtext(parser, doc, &lower) {
            doc.push_child(element, raw);
        }
        return Ok(());
    }
    if stack.len() > MAX_DEPTH {
        return Err(parser.err_at(
            start,
            format!("document nested too deeply (limit {MAX_DEPTH})"),
        ));
    }
    stack.push((element, lower));
    Ok(())
}

fn parse_rawtext(parser: &mut Parser<'_>, doc: &mut Doc, name: &str) -> Option<NodeId> {
    let start = parser.pos;
    match find_raw_close(parser.src, start, name) {
        Some((close_start, after)) => {
            parser.pos = after;
            (close_start > start).then(|| {
                doc.push(Node::Raw {
                    kind: TokKind::Raw,
                    span: Span::new(start, close_start),
                })
            })
        }
        None => {
            parser.pos = parser.src.len();
            (parser.pos > start).then(|| {
                doc.push(Node::Raw {
                    kind: TokKind::Raw,
                    span: Span::new(start, parser.pos),
                })
            })
        }
    }
}

/// Find `</name` (case-insensitive) and the `>` that ends the closing tag.
fn find_raw_close(src: &str, from: usize, name: &str) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    let needle = name.as_bytes();
    let mut index = from;
    while index + 2 + needle.len() <= bytes.len() {
        if bytes[index] == b'<'
            && bytes[index + 1] == b'/'
            && bytes[index + 2..index + 2 + needle.len()].eq_ignore_ascii_case(needle)
        {
            let after = index + 2 + needle.len();
            let boundary = bytes
                .get(after)
                .is_none_or(|&byte| is_ws(byte) || matches!(byte, b'>' | b'/'));
            if boundary {
                let mut end = after;
                while end < bytes.len() && bytes[end] != b'>' {
                    end += 1;
                }
                let end = if end < bytes.len() {
                    end + 1
                } else {
                    bytes.len()
                };
                return Some((index, end));
            }
        }
        index += 1;
    }
    None
}

fn render_root(doc: &Doc, writer: &mut Writer<'_>) -> Result<(), RenderError> {
    for (index, &child) in doc.children(doc.root).iter().enumerate() {
        if index > 0 {
            writer.nl();
        }
        render_node(doc, child, writer, 1)?;
    }
    Ok(())
}

fn render_node(
    doc: &Doc,
    id: NodeId,
    writer: &mut Writer<'_>,
    depth: usize,
) -> Result<(), RenderError> {
    if depth > MAX_DEPTH {
        return Err(RenderError::new(format!(
            "document nested too deeply (limit {MAX_DEPTH})"
        )));
    }
    match doc
        .node(id)
        .ok_or_else(|| RenderError::new("node is outside the document"))?
    {
        Node::Root { .. } | Node::Map { .. } | Node::Seq { .. } => {
            for &child in doc.children(id) {
                render_node(doc, child, writer, depth)?;
            }
            Ok(())
        }
        Node::Elem {
            name,
            attrs,
            children,
            self_closing,
        } => {
            let name_text = doc.slice(scalar_span(doc, *name));
            let lower = name_text.to_ascii_lowercase();
            writer.tok(TokKind::Punct, "<");
            writer.tok(TokKind::Tag, name_text);
            for &attribute in attrs {
                let Some(Node::Pair { key, value }) = doc.node(attribute) else {
                    return Err(RenderError::new("attribute is not a pair"));
                };
                writer.tok(TokKind::Punct, " ");
                writer.tok(TokKind::Attr, doc.slice(scalar_span(doc, *key)));
                let raw = doc.slice(scalar_span(doc, *value));
                if !raw.is_empty() {
                    writer.tok(TokKind::Punct, "=");
                    let decoded = doc.leaf_text(*value).unwrap_or_default();
                    let encoded = encode_attr(&decoded);
                    writer.tok(TokKind::Str, &format!("\"{encoded}\""));
                }
            }
            if is_void(&lower) {
                writer.tok(TokKind::Punct, ">");
                return Ok(());
            }
            if *self_closing {
                writer.tok(TokKind::Punct, "/>");
                return Ok(());
            }
            writer.tok(TokKind::Punct, ">");
            render_children(doc, &lower, children, writer, depth)?;
            writer.tok(TokKind::Punct, "</");
            writer.tok(TokKind::Tag, name_text);
            writer.tok(TokKind::Punct, ">");
            Ok(())
        }
        Node::Scalar {
            kind: ScalarKind::Str,
            ..
        } => {
            let text = doc.leaf_text(id).unwrap_or_default();
            writer.tok(TokKind::Str, &encode_text(&text));
            Ok(())
        }
        Node::Scalar { span, .. } => {
            writer.tok(TokKind::Str, doc.slice(*span));
            Ok(())
        }
        Node::Comment { span } => {
            writer.tok(TokKind::Comment, doc.slice(*span));
            Ok(())
        }
        Node::Raw { kind, span } => {
            writer.tok(*kind, doc.slice(*span));
            Ok(())
        }
        Node::Pair { .. } => Err(RenderError::new("cannot render a bare pair")),
    }
}

fn render_children(
    doc: &Doc,
    name: &str,
    children: &[NodeId],
    writer: &mut Writer<'_>,
    depth: usize,
) -> Result<(), RenderError> {
    let inline = is_rawtext(name)
        || name == "pre"
        || children
            .iter()
            .any(|&child| matches!(doc.node(child), Some(Node::Scalar { .. })));
    if inline || children.is_empty() {
        for &child in children {
            render_node(doc, child, writer, depth + 1)?;
        }
        return Ok(());
    }
    writer.enter();
    for &child in children {
        writer.nl();
        render_node(doc, child, writer, depth + 1)?;
    }
    writer.leave();
    writer.nl();
    Ok(())
}

fn scalar_span(doc: &Doc, id: NodeId) -> Span {
    match doc.node(id) {
        Some(Node::Scalar { span, .. }) => *span,
        _ => Span::EMPTY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::doc::Node;
    use crate::core::sink::PlainSink;
    use crate::render::{RenderOpts, Style};

    const SAMPLE: &str = "<!doctype html>\n<html lang=\"en\">\n  <head><title>a &amp; b</title></head>\n  <body>\n    <!-- hi -->\n    <p id=p1>one &lt; two<br>next</p>\n    <img src=\"a.png\" alt=\"a &amp; b\">\n    <input disabled>\n    <script>if (a < b) {}</script>\n    <pre>x  y</pre>\n  </body>\n</html>\n";

    fn parse(input: &str) -> Doc {
        Html.parse(input, &ParseOpts::default())
            .unwrap_or_else(|err| panic!("{input:?}: {err}"))
    }

    fn render(doc: &Doc, style: Style) -> String {
        let mut sink = PlainSink::new();
        Html.render(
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
                Node::Root { children } => group(doc, "root", children, out),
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
                Node::Pair { key, value } => {
                    out.push_str("pair(");
                    walk(doc, *key, out);
                    out.push(',');
                    walk(doc, *value, out);
                    out.push(')');
                }
                Node::Scalar { kind, .. } => {
                    let decoded = doc.leaf_text(id).unwrap_or_default();
                    let _ = write!(out, "{kind:?}({decoded:?})");
                }
                Node::Comment { span } => {
                    let _ = write!(out, "comment({:?})", doc.slice(*span));
                }
                Node::Raw { kind, span } => {
                    let _ = write!(out, "raw({kind:?},{:?})", doc.slice(*span));
                }
                Node::Map { children } | Node::Seq { children } => {
                    let tag = if matches!(doc.node(id), Some(Node::Map { .. })) {
                        "map"
                    } else {
                        "seq"
                    };
                    group(doc, tag, children, out);
                }
            }
        }

        fn group(doc: &Doc, name: &str, children: &[NodeId], out: &mut String) {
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

    fn leaves(doc: &Doc, id: NodeId, out: &mut Vec<Span>) {
        match doc.node(id).expect("node exists") {
            Node::Scalar { span, .. } | Node::Comment { span } | Node::Raw { span, .. } => {
                out.push(*span);
            }
            Node::Pair { key, value } => {
                leaves(doc, *key, out);
                leaves(doc, *value, out);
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
            Node::Root { children } | Node::Map { children } | Node::Seq { children } => {
                for &child in children {
                    leaves(doc, child, out);
                }
            }
        }
    }

    #[test]
    fn round_trips_through_pretty_and_minified() {
        let doc = parse(SAMPLE);
        let canonical = signature(&doc);

        let pretty = render(&doc, Style::Pretty { indent: 2 });
        let from_pretty = parse(&pretty);
        assert_eq!(signature(&from_pretty), canonical);

        let minified = render(&from_pretty, Style::Minify);
        let from_minified = parse(&minified);
        assert_eq!(signature(&from_minified), canonical);
        assert_eq!(render(&from_minified, Style::Minify), minified);

        assert!(pretty.contains("\n  <body>"), "{pretty}");
        assert!(minified.contains("<script>if (a < b) {}</script>"));
        assert!(minified.contains("<pre>x  y</pre>"));
        assert!(minified.contains("<br>"));
        assert!(minified.contains("<input disabled>"));
        assert!(!minified.contains("</br>"));
    }

    #[test]
    fn rawtext_is_emitted_byte_for_byte() {
        let source = "<script>if (a < b) { x = \"</b>\"; }</script>";
        let doc = parse(source);
        let minified = render(&doc, Style::Minify);
        assert_eq!(minified, source);
        assert_eq!(render(&parse(&minified), Style::Minify), source);
    }

    #[test]
    fn closes_open_elements_when_an_ancestor_closes() {
        let doc = parse("<div><p>one</div><span>two</span>");
        let top = doc.children(doc.root);
        assert_eq!(top.len(), 2, "{top:?}");
        let div = top[0];
        assert_eq!(doc.children(div).len(), 1);
        let paragraph = doc.children(div)[0];
        assert_eq!(doc.children(paragraph).len(), 1);

        let list = parse("<ul><li>a</ul><p>after");
        assert_eq!(list.children(list.root).len(), 2);
        let ul = list.children(list.root)[0];
        assert_eq!(list.children(ul).len(), 1);
    }

    #[test]
    fn spans_are_in_bounds_and_ordered() {
        let doc = parse(SAMPLE);
        let mut spans = Vec::new();
        leaves(&doc, doc.root, &mut spans);
        assert!(spans.len() >= 10);
        let mut previous_end = 0;
        for span in spans {
            assert!(span.end as usize <= doc.src.len(), "{span:?} out of bounds");
            assert!(span.start >= previous_end, "{span:?} is out of order");
            assert!(span.end >= span.start, "{span:?} is inverted");
            previous_end = span.end;
        }
    }

    #[test]
    fn rejects_unbalanced_markup_with_line_and_column() {
        let cases: &[(&str, &str, u32, u32)] = &[
            ("<div", "unterminated tag", 1, 1),
            ("<div a=\"x>", "unterminated attribute value", 1, 9),
            ("</", "unterminated closing tag", 1, 1),
        ];
        for &(text, needle, line, col) in cases {
            let err = Html
                .parse(text, &ParseOpts::default())
                .expect_err("document should be rejected");
            assert!(
                err.msg.contains(needle),
                "{text:?} -> {err:?} lacks {needle:?}"
            );
            assert_eq!((err.line, err.col), (line, col), "{text:?} -> {err}");
        }
    }

    #[test]
    fn strips_a_leading_bom_and_replaces_nul() {
        let doc = parse("\u{feff}<p>a\0b</p>");
        assert_eq!(render(&doc, Style::Minify), "<p>a\u{fffd}b</p>");
    }
}
