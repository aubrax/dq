//! Strict XML 1.0 subset: elements, attributes, text, comments, CDATA,
//! processing instructions and a document prolog.
//!
//! # Scope
//!
//! Parsed constructs, all mapped onto the shared [`Node`] tree:
//!
//! * the prolog (`<?xml …?>`), other processing instructions and the HTML-like
//!   `<?…?>` forms are kept as [`Node::Raw`] with [`TokKind::Decl`];
//! * elements, self-closing elements and attributes with single or double
//!   quotes; namespace prefixes stay part of the literal qualified name;
//! * text, with the five predefined entities and `&#N;` / `&#xH;` decoded;
//! * comments and CDATA sections, the latter kept verbatim as [`Node::Raw`].
//!
//! Text and attribute values are decoded into the tree, so queries see the
//! decoded text, and the renderer re-encodes them exactly once on output.
//!
//! The document body is rejected with `line:col` for NUL characters,
//! DOCTYPE/DTD, unknown named entities, mismatched or unclosed tags, duplicate
//! attributes, `<` in an attribute value, and non-whitespace text outside the
//! root element.

use crate::core::doc::{Doc, Lit, Node, NodeId, ScalarKind, Span, TokKind};
use crate::core::error::{ParseError, RenderError};
use crate::core::sink::Sink;
use crate::formats::lexer::MAX_DEPTH;
use crate::formats::project::{self, MarkupBuilder, MarkupRules};
use crate::formats::{Format, OptionSupport, ParseOpts, Sniff};
use crate::render::{RenderOpts, Writer};

/// The XML format.
#[derive(Clone, Copy, Debug, Default)]
pub struct Xml;

impl Format for Xml {
    fn name(&self) -> &'static str {
        "xml"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["xml", "svg", "xhtml"]
    }

    fn sniff(&self, head: &[u8]) -> Sniff {
        sniff_xml(head)
    }

    fn options(&self) -> OptionSupport {
        OptionSupport {
            delim: false,
            no_header: false,
            root: true,
        }
    }

    fn parse(&self, src: &str, _opts: &ParseOpts) -> Result<Doc, ParseError> {
        parse_xml(src)
    }

    fn render(&self, doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError> {
        let mut writer = Writer::new(sink, opts);
        if doc.fmt == "xml" {
            return render_root(doc, &mut writer);
        }
        let projected = project_xml(doc, opts)?;
        render_root(&projected, &mut writer)
    }
}

struct XmlRules;

impl MarkupRules for XmlRules {
    fn elem_name(&self, name: &str, _has_content: bool) -> (String, Option<String>) {
        (name.to_string(), None)
    }

    fn key_element(&self, name: &str, _has_content: bool) -> (String, Option<String>) {
        project::element_name(name)
    }

    fn projected_name(&self, name: &str, _has_content: bool) -> (String, Option<String>) {
        project::element_name(name)
    }

    fn check_raw(&self, text: &str) -> Result<(), RenderError> {
        if text.chars().any(|ch| !is_xml_char(ch)) {
            Err(RenderError::new(
                "XML cannot represent a control character in a raw token",
            ))
        } else {
            Ok(())
        }
    }
}

fn is_xml_char(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r')
        || ('\u{20}'..='\u{D7FF}').contains(&ch)
        || ('\u{E000}'..='\u{FFFD}').contains(&ch)
        || ('\u{10000}'..='\u{10FFFF}').contains(&ch)
}

/// Project a foreign tree into XML's element shape.
fn project_xml(source: &Doc, opts: &RenderOpts) -> Result<Doc, RenderError> {
    let rules = XmlRules;
    let mut builder = MarkupBuilder::new(source, "xml", &rules);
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
    let rebuild = if let Some(id) = direct_elem {
        Some(builder.markup_elem(source, id)?)
    } else if let Some(projected) = root_elem {
        Some(builder.build_projected_elem(source, projected)?)
    } else {
        None
    };
    let element = match rebuild {
        Some(element) => element,
        None => {
            let mut content = Vec::new();
            for &child in &values {
                builder.markup_content(source, child, None, &mut content)?;
            }
            builder.markup_element(&opts.root, None, content)
        }
    };
    let root = builder.root();
    builder.push_child(root, element);
    let projected = builder.into_doc();
    project::reject_nul(&projected, "XML")?;
    Ok(projected)
}

fn sniff_xml(head: &[u8]) -> Sniff {
    let rest = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let start = rest
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
        .unwrap_or(rest.len());
    let rest = &rest[start..];
    if rest.starts_with(b"<?xml") {
        return Sniff::LIKELY;
    }
    if rest.starts_with(b"<") && rest.get(1).is_some_and(|&byte| is_name_start(byte)) {
        return Sniff::WEAK;
    }
    Sniff::NONE
}

/// Decode XML character data. `strict` turns an unknown entity or a bare `&`
/// into an error at `base + offset`; the lenient form keeps the text.
fn decode_entities(text: &str, base: usize, strict: bool) -> Result<String, (usize, String)> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    while let Some((offset, ch)) = chars.next() {
        if ch == '\r' {
            // XML 1.0 §2.11: CRLF and a lone CR normalise to LF.
            out.push('\n');
            if matches!(chars.peek(), Some(&(_, '\n'))) {
                chars.next();
            }
            continue;
        }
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
            if strict {
                return Err((base + offset, "unterminated entity reference".to_string()));
            }
            out.push('&');
            out.push_str(&entity);
            continue;
        }
        match entity_value(&entity) {
            Some(Some(ch)) => out.push(ch),
            Some(None) => {
                if strict {
                    return Err((
                        base + offset,
                        format!("invalid numeric entity '&{entity};'"),
                    ));
                }
                out.push('\u{fffd}');
            }
            None => {
                if strict {
                    return Err((base + offset, format!("unknown entity '&{entity};'")));
                }
                out.push('&');
                out.push_str(&entity);
                out.push(';');
            }
        }
    }
    Ok(out)
}

/// `Some(Some(ch))` for a valid reference, `Some(None)` for a malformed
/// numeric one, and `None` for an unknown named entity.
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

    /// Position on a name start; consumes an XML name and returns its span.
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

    fn find(&self, needle: &str, from: usize) -> Option<usize> {
        self.src[from..].find(needle).map(|offset| from + offset)
    }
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

fn parse_xml(input: &str) -> Result<Doc, ParseError> {
    let src = input.strip_prefix('\u{feff}').unwrap_or(input);
    if let Some(offset) = src.find('\0') {
        return Err(ParseError::new(
            src,
            Span::new(offset, offset + 1),
            "NUL character is not allowed in XML",
        ));
    }
    let mut parser = Parser::new(src);
    let mut doc = Doc::new("xml");
    doc.src.push_str(src);

    let mut children = Vec::new();
    let mut seen_root = false;

    // Before the root element: whitespace, the prolog, PIs and comments.
    loop {
        parser.skip_ws();
        if parser.peek().is_none() {
            break;
        }
        if parser.rest().starts_with("<!--") {
            let comment = parse_comment(&mut parser, &mut doc)?;
            children.push(comment);
        } else if parser.rest().starts_with("<?") {
            let pi = parse_pi(&mut parser, &mut doc)?;
            children.push(pi);
        } else if parser.rest().starts_with("<!DOCTYPE") {
            return Err(parser.err_here("DOCTYPE is not supported"));
        } else if parser.rest().starts_with("</") {
            return Err(parser.err_here("unexpected closing tag before the root element"));
        } else if parser.peek() == Some(b'<') {
            let element = parse_element(&mut parser, &mut doc, 0)?;
            children.push(element);
            seen_root = true;
            break;
        } else {
            let text_start = parser.pos;
            while parser.peek().is_some_and(|byte| byte != b'<') {
                parser.bump();
            }
            if !parser.src[text_start..parser.pos].trim().is_empty() {
                return Err(parser.err_at(text_start, "text before the root element"));
            }
        }
    }

    // After the root element: whitespace, PIs and comments only.
    loop {
        parser.skip_ws();
        if parser.peek().is_none() {
            break;
        }
        if parser.rest().starts_with("<!--") {
            let comment = parse_comment(&mut parser, &mut doc)?;
            children.push(comment);
        } else if parser.rest().starts_with("<?") {
            let pi = parse_pi(&mut parser, &mut doc)?;
            children.push(pi);
        } else if parser.rest().starts_with("<!DOCTYPE") {
            return Err(parser.err_here("DOCTYPE is not supported"));
        } else if parser.peek() == Some(b'<') {
            return Err(parser.err_here("more than one root element"));
        } else {
            let text_start = parser.pos;
            while parser.peek().is_some_and(|byte| byte != b'<') {
                parser.bump();
            }
            if !parser.src[text_start..parser.pos].trim().is_empty() {
                return Err(parser.err_at(text_start, "text after the root element"));
            }
        }
    }

    if !seen_root {
        return Err(parser.err_at(0, "missing root element"));
    }
    for child in children {
        doc.push_child(doc.root, child);
    }
    Ok(doc)
}

fn parse_element(
    parser: &mut Parser<'_>,
    doc: &mut Doc,
    depth: usize,
) -> Result<NodeId, ParseError> {
    if depth > MAX_DEPTH {
        return Err(parser.err_here(format!("document nests too deeply (limit {MAX_DEPTH})")));
    }
    let open = parser.pos;
    parser.bump(); // '<'
    let name_span = parser.parse_name("a tag name")?;
    let name_text = &parser.src[name_span.start as usize..name_span.end as usize];
    let name = doc.push(Node::Scalar {
        kind: ScalarKind::Str,
        span: name_span,
        lit: Lit::Str(name_text.into()),
    });

    let mut attrs = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    loop {
        parser.skip_ws();
        if parser.eat_str("/>") {
            return Ok(doc.push(Node::Elem {
                name,
                attrs,
                children: Vec::new(),
                self_closing: true,
            }));
        }
        if parser.eat(b'>') {
            break;
        }
        if parser.peek().is_none() {
            return Err(parser.err_at(open, format!("unterminated tag <{name_text}>")));
        }
        let key_span = parser.parse_name("an attribute name")?;
        let key_text = &parser.src[key_span.start as usize..key_span.end as usize];
        if seen.contains(&key_text) {
            return Err(parser.err_at(
                key_span.start as usize,
                format!("duplicate attribute '{key_text}'"),
            ));
        }
        seen.push(key_text);
        parser.skip_ws();
        if !parser.eat(b'=') {
            return Err(parser.err_here("expected '=' after the attribute name"));
        }
        parser.skip_ws();
        let quote = match parser.peek() {
            Some(byte @ (b'"' | b'\'')) => byte,
            _ => return Err(parser.err_here("attribute value must be single or double quoted")),
        };
        parser.bump();
        let value_start = parser.pos;
        loop {
            match parser.peek() {
                None => return Err(parser.err_at(value_start, "unterminated attribute value")),
                Some(byte) if byte == quote => break,
                Some(b'<') => {
                    return Err(parser.err_here("'<' is not allowed in an attribute value"));
                }
                Some(_) => parser.bump(),
            }
        }
        let value_end = parser.pos;
        parser.bump(); // closing quote
        let raw = &parser.src[value_start..value_end];
        let decoded = decode_entities(raw, value_start, true)
            .map_err(|(offset, msg)| parser.err_at(offset, msg))?;
        let key = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: key_span,
            lit: Lit::Str(key_text.into()),
        });
        let value = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::new(value_start, value_end),
            lit: Lit::Str(decoded.into_boxed_str()),
        });
        attrs.push(doc.push(Node::Pair { key, value }));
    }

    let preformatted = name_text == "pre";
    let mut children = Vec::new();
    loop {
        if parser.peek().is_none() {
            return Err(parser.err_at(open, format!("unclosed tag <{name_text}>")));
        }
        if parser.rest().starts_with("</") {
            let close = parser.pos;
            parser.pos += 2;
            let close_span = parser.parse_name("a closing tag name")?;
            let close_text = &parser.src[close_span.start as usize..close_span.end as usize];
            parser.skip_ws();
            if !parser.eat(b'>') {
                return Err(parser.err_here("expected '>' in the closing tag"));
            }
            if close_text != name_text {
                return Err(parser.err_at(
                    close,
                    format!("mismatched closing tag </{close_text}>, expected </{name_text}>"),
                ));
            }
            break;
        }
        if parser.rest().starts_with("<!--") {
            let child = parse_comment(parser, doc)?;
            children.push(child);
        } else if parser.rest().starts_with("<![CDATA[") {
            let child = parse_cdata(parser, doc)?;
            children.push(child);
        } else if parser.rest().starts_with("<!DOCTYPE") {
            return Err(parser.err_here("DOCTYPE is not supported"));
        } else if parser.rest().starts_with("<?") {
            let child = parse_pi(parser, doc)?;
            children.push(child);
        } else if parser.peek() == Some(b'<') {
            let child = parse_element(parser, doc, depth + 1)?;
            children.push(child);
        } else {
            let text_start = parser.pos;
            while parser.peek().is_some_and(|byte| byte != b'<') {
                parser.bump();
            }
            let raw = &parser.src[text_start..parser.pos];
            let decoded = decode_entities(raw, text_start, true)
                .map_err(|(offset, msg)| parser.err_at(offset, msg))?;
            if preformatted || !decoded.trim().is_empty() {
                children.push(doc.push(Node::Scalar {
                    kind: ScalarKind::Str,
                    span: Span::new(text_start, parser.pos),
                    lit: Lit::Str(decoded.into_boxed_str()),
                }));
            }
        }
    }

    Ok(doc.push(Node::Elem {
        name,
        attrs,
        children,
        self_closing: false,
    }))
}

fn parse_comment(parser: &mut Parser<'_>, doc: &mut Doc) -> Result<NodeId, ParseError> {
    let start = parser.pos;
    let Some(end) = parser.find("-->", start + 4) else {
        return Err(parser.err_at(start, "unterminated comment"));
    };
    parser.pos = end + 3;
    Ok(doc.push(Node::Comment {
        span: Span::new(start, parser.pos),
    }))
}

fn parse_cdata(parser: &mut Parser<'_>, doc: &mut Doc) -> Result<NodeId, ParseError> {
    let start = parser.pos;
    let Some(end) = parser.find("]]>", start + 9) else {
        return Err(parser.err_at(start, "unterminated CDATA section"));
    };
    parser.pos = end + 3;
    Ok(doc.push(Node::Raw {
        kind: TokKind::Raw,
        span: Span::new(start, parser.pos),
    }))
}

fn parse_pi(parser: &mut Parser<'_>, doc: &mut Doc) -> Result<NodeId, ParseError> {
    let start = parser.pos;
    let Some(end) = parser.find("?>", start + 2) else {
        return Err(parser.err_at(start, "unterminated processing instruction"));
    };
    parser.pos = end + 2;
    Ok(doc.push(Node::Raw {
        kind: TokKind::Decl,
        span: Span::new(start, parser.pos),
    }))
}

fn render_root(doc: &Doc, writer: &mut Writer<'_>) -> Result<(), RenderError> {
    for (index, &child) in doc.children(doc.root).iter().enumerate() {
        if index > 0 {
            writer.nl();
        }
        render_node(doc, child, writer, 0)?;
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
            "document nests too deeply (limit {MAX_DEPTH})"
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
            writer.tok(TokKind::Punct, "<");
            writer.tok(TokKind::Tag, name_text);
            for &attribute in attrs {
                let Some(Node::Pair { key, value }) = doc.node(attribute) else {
                    return Err(RenderError::new("attribute is not a pair"));
                };
                writer.tok(TokKind::Punct, " ");
                writer.tok(TokKind::Attr, doc.slice(scalar_span(doc, *key)));
                writer.tok(TokKind::Punct, "=");
                let decoded = doc.leaf_text(*value).unwrap_or_default();
                let encoded = encode_attr(&decoded);
                writer.tok(TokKind::Str, &format!("\"{encoded}\""));
            }
            if *self_closing {
                writer.tok(TokKind::Punct, "/>");
                return Ok(());
            }
            writer.tok(TokKind::Punct, ">");
            render_children(doc, name_text, children, writer, depth)?;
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
    let inline = name == "pre"
        || children.iter().any(|&child| {
            matches!(
                doc.node(child),
                Some(Node::Scalar { .. } | Node::Raw { .. })
            )
        });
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

    fn parse(input: &str) -> Doc {
        Xml.parse(input, &ParseOpts::default())
            .unwrap_or_else(|err| panic!("{input:?}: {err}"))
    }

    fn render(doc: &Doc, style: Style) -> String {
        let mut sink = PlainSink::new();
        Xml.render(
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

    const SAMPLE: &str = "<?xml version=\"1.0\"?>\n<!-- note -->\n<root id=\"r1\" xlink:href=\"a&amp;b\">\n  <item id=\"a\">caf&#233; &lt; tea</item>\n  <item id=\"b\"><![CDATA[x < y && z]]></item>\n  <empty/>\n</root>\n";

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

        assert!(pretty.contains("\n  <item"), "{pretty}");
        assert!(!minified.contains('\n'));
        assert!(minified.contains("<![CDATA[x < y && z]]>"));
        assert!(minified.contains("xlink:href=\"a&amp;b\""));
    }

    #[test]
    fn decodes_and_reencodes_entities() {
        let doc = parse("<a>&#65;&amp;&lt;&gt;&quot;&apos;</a>");
        assert_eq!(render(&doc, Style::Minify), "<a>A&amp;&lt;&gt;\"'</a>");
    }

    #[test]
    fn spans_are_in_bounds_and_ordered() {
        let doc = parse(SAMPLE);
        let mut spans = Vec::new();
        leaves(&doc, doc.root, &mut spans);
        assert!(spans.len() >= 8);
        let mut previous_end = 0;
        for span in spans {
            assert!(span.end as usize <= doc.src.len(), "{span:?} out of bounds");
            assert!(span.start >= previous_end, "{span:?} is out of order");
            assert!(span.end > span.start, "{span:?} is empty");
            previous_end = span.end;
        }
    }

    #[test]
    fn rejects_documents_with_line_and_column() {
        let cases: &[(&str, &str, u32, u32)] = &[
            ("<!DOCTYPE root><root/>", "DOCTYPE", 1, 1),
            ("<a>x &nbsp; y</a>", "unknown entity", 1, 6),
            ("<a></b>", "mismatched closing tag", 1, 4),
            ("<a>", "unclosed tag", 1, 1),
            ("<a x=\"1\" x=\"2\"/>", "duplicate attribute", 1, 10),
            ("<a x=\"1<2\"/>", "'<'", 1, 8),
            ("hello<root/>", "text before the root element", 1, 1),
            ("<root/>bye", "text after the root element", 1, 8),
            ("<root/><other/>", "more than one root element", 1, 8),
        ];
        for &(text, needle, line, col) in cases {
            let err = Xml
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
    fn strips_a_leading_bom() {
        let doc = parse("\u{feff}<r><a>1</a></r>");
        assert_eq!(render(&doc, Style::Minify), "<r><a>1</a></r>");
    }

    #[test]
    fn normalises_cr_and_crlf_in_text_and_attributes() {
        let doc = parse("<a x=\"1\r\n2\r3\">t\r\n4\r5</a>");
        assert_eq!(render(&doc, Style::Minify), "<a x=\"1\n2\n3\">t\n4\n5</a>");
    }
}
