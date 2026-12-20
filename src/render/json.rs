//! The canonical node-to-JSON projection and JSON string escaping.
//!
//! Both the JSON format renderer and query result printing (`query::print`)
//! project nodes through [`render_node`], so an element, map, sequence, scalar
//! or raw token has one JSON shape everywhere. JSON string escaping and
//! unescaping also live here once for output, parsing and query literals.

use super::{RenderOpts, Writer};
use crate::core::doc::{Doc, Lit, Node, NodeId, ScalarKind, TokKind, format_float, scalar_text};
use crate::core::error::RenderError;
use crate::core::sink::Sink;
use crate::core::traverse::{Roles, raw_text};
use crate::formats::lexer::MAX_DEPTH;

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
        Node::Scalar { kind, lit, .. } => {
            if let Lit::Float(value) = lit
                && !value.is_finite()
            {
                return Err(RenderError::new(format!(
                    "non-finite float {} has no JSON representation",
                    format_float(*value)
                )));
            }
            let text = scalar_text(doc, id)?;
            // A string is quoted; every other kind is already a JSON literal,
            // and must not depend on a source span (an implicit YAML null has
            // none).
            if *kind == ScalarKind::Str {
                writer.tok(TokKind::Str, &quote_str(&text));
            } else {
                writer.tok(scalar_token(*kind), &text);
            }
            Ok(())
        }
        Node::Raw { span, .. } => {
            // The projection table: a raw token is a JSON string of its decoded
            // text.
            writer.tok(TokKind::Str, &quote_str(raw_text(doc, *span)));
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
                    &quote_str(&doc.leaf_text(*key).unwrap_or_default()),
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
            &quote_str(&doc.leaf_text(*key).unwrap_or_default()),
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

fn scalar_token(kind: ScalarKind) -> TokKind {
    match kind {
        ScalarKind::Str => TokKind::Str,
        ScalarKind::Int | ScalarKind::Float => TokKind::Num,
        ScalarKind::Bool => TokKind::Bool,
        ScalarKind::Null => TokKind::Null,
        ScalarKind::Raw => TokKind::Raw,
    }
}
