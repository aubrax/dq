//! CSV (RFC 4180) and TSV parsing, rendering and detection.
//!
//! # Tree mapping
//!
//! With a header row (the default) the document root is a [`Node::Seq`] of
//! [`Node::Map`] rows: each header cell becomes the key of a `Pair` and the
//! matching cell of every data row its value. With `--no-header` the root is a
//! `Seq` of `Seq`s. Every field is a [`Node::Scalar`] with
//! [`ScalarKind::Str`](crate::core::doc::ScalarKind), including a field that
//! looks like a number: CSV has no types, so a query compares `"10"` as a
//! string (`== "10"` matches, `== 10` does not) and `-r` prints the field
//! unchanged.
//!
//! Fields are read with the given delimiter (`--delim`, a comma by default,
//! or a tab for a `.tsv` file), RFC 4180 quoting (`"` … `""` … `"`, with
//! delimiters, quotes, CR and LF allowed inside the quotes), and both LF and
//! CRLF record endings. A leading UTF-8 BOM is stripped and one trailing blank
//! line is ignored.
//!
//! # Rejections and rendering
//!
//! A row whose field count differs from the header (or, without a header, from
//! the first row) is rejected with `line:col` and names the row number and the
//! expected and actual field counts. A header row with a duplicate name is
//! rejected too.
//!
//! CSV has no pretty form, so `fmt` and `fmt --minify` produce the same bytes:
//! one LF-terminated line per row, a comma between fields. The header row is
//! written for a `Seq` of `Map`s. A field is quoted when it contains a comma, a
//! quote, CR or LF, and also when it is empty, so that an empty single-column
//! value is not mistaken for a blank line; `"` inside a quoted field is
//! doubled. A root that is not a `Seq`, or rows that mix maps and sequences,
//! are a clear [`RenderError`].

use std::collections::HashSet;

use crate::core::doc::{Doc, Lit, Node, NodeId, ScalarKind, Span, TokKind};
use crate::core::error::{ParseError, RenderError};
use crate::core::sink::Sink;
use crate::formats::{Format, OptionSupport, Options, Sniff, json};
use crate::render::RenderOpts;

/// The CSV/TSV format.
#[derive(Clone, Copy, Debug, Default)]
pub struct Csv;

impl Format for Csv {
    fn name(&self) -> &'static str {
        "csv"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["csv", "tsv"]
    }

    /// CSV is never sniffed: a comma is too common, and a `.tsv` file is
    /// recognised only by its extension. Use `--from csv` for stdin.
    fn sniff(&self, _head: &[u8]) -> Sniff {
        Sniff::NONE
    }

    fn options(&self) -> OptionSupport {
        OptionSupport {
            delim: true,
            no_header: true,
            root: false,
        }
    }

    fn parse(&self, src: &str, opts: &Options) -> Result<Doc, ParseError> {
        parse_csv(src, opts)
    }

    fn render(&self, doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError> {
        render_csv(doc, opts, sink)
    }
}

struct Field {
    span: Span,
    text: String,
    quoted: bool,
}

fn parse_csv(input: &str, opts: &Options) -> Result<Doc, ParseError> {
    let src = input.strip_prefix('\u{feff}').unwrap_or(input);
    let delim = opts.delim.unwrap_or(b',');
    let mut rows = parse_rows(src, delim)?;
    // One trailing blank line is a file artefact, not a row. A quoted empty
    // field (`""`) is a real value and is kept.
    while rows
        .last()
        .is_some_and(|row| row.len() == 1 && row[0].text.is_empty() && !row[0].quoted)
    {
        rows.pop();
    }

    let mut doc = Doc::new("csv");
    doc.src.push_str(src);
    let root = doc.push(Node::Seq {
        children: Vec::new(),
    });
    doc.root = root;
    let Some(head) = rows.first() else {
        return Ok(doc);
    };

    let width = head.len();
    if opts.no_header {
        for (index, row) in rows.iter().enumerate() {
            check_width(src, index, row, width)?;
            let cells: Vec<NodeId> = row.iter().map(|field| str_node(&mut doc, field)).collect();
            let seq = doc.push(Node::Seq { children: cells });
            doc.push_child(root, seq);
        }
    } else {
        let keys = header_keys(&mut doc, src, head)?;
        for (index, row) in rows.iter().enumerate().skip(1) {
            check_width(src, index, row, width)?;
            let mut pairs = Vec::with_capacity(width);
            for (&key, field) in keys.iter().zip(row) {
                let value = str_node(&mut doc, field);
                pairs.push(doc.push(Node::Pair { key, value }));
            }
            let map = doc.push(Node::Map { children: pairs });
            doc.push_child(root, map);
        }
    }
    Ok(doc)
}

fn str_node(doc: &mut Doc, field: &Field) -> NodeId {
    doc.push(Node::Scalar {
        kind: ScalarKind::Str,
        span: field.span,
        lit: Lit::Str(field.text.clone().into_boxed_str()),
    })
}

fn header_keys(doc: &mut Doc, src: &str, header: &[Field]) -> Result<Vec<NodeId>, ParseError> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut keys = Vec::with_capacity(header.len());
    for field in header {
        if !seen.insert(&field.text) {
            return Err(ParseError::new(
                src,
                field.span,
                format!("duplicate header name '{}'", field.text),
            ));
        }
        keys.push(str_node(doc, field));
    }
    Ok(keys)
}

/// Compare a row against the expected width. `index` is zero-based, so the
/// reported row number counts the header as row 1.
fn check_width(src: &str, index: usize, row: &[Field], expected: usize) -> Result<(), ParseError> {
    if row.len() == expected {
        return Ok(());
    }
    let span = row.first().map_or(Span::EMPTY, |field| field.span);
    Err(ParseError::new(
        src,
        span,
        format!(
            "row {} has {} fields, expected {}",
            index + 1,
            row.len(),
            expected
        ),
    ))
}

fn parse_rows(src: &str, delim: u8) -> Result<Vec<Vec<Field>>, ParseError> {
    let bytes = src.as_bytes();
    let mut pos = 0;
    let mut rows = Vec::new();
    while pos < bytes.len() {
        let mut row = Vec::new();
        loop {
            row.push(parse_field(src, delim, &mut pos)?);
            match bytes.get(pos) {
                Some(&byte) if byte == delim => pos += 1,
                Some(b'\n') => {
                    pos += 1;
                    break;
                }
                Some(b'\r') => {
                    pos += 1;
                    if bytes.get(pos) == Some(&b'\n') {
                        pos += 1;
                    }
                    break;
                }
                Some(_) => {
                    return Err(ParseError::new(
                        src,
                        Span::new(pos, pos + 1),
                        "expected a delimiter or line ending",
                    ));
                }
                None => break,
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

/// Read one field starting at `pos`, advancing it past the closing quote or to
/// the next delimiter, CR, LF or end of input.
fn parse_field(src: &str, delim: u8, pos: &mut usize) -> Result<Field, ParseError> {
    let bytes = src.as_bytes();
    if bytes.get(*pos) != Some(&b'"') {
        let start = *pos;
        while let Some(&byte) = bytes.get(*pos) {
            if byte == delim || byte == b'\r' || byte == b'\n' {
                break;
            }
            *pos += 1;
        }
        return Ok(Field {
            span: Span::new(start, *pos),
            text: src[start..*pos].to_string(),
            quoted: false,
        });
    }

    let open = *pos;
    *pos += 1;
    let mut text = String::new();
    let mut segment = *pos;
    loop {
        let Some(found) = src[segment..].find('"') else {
            return Err(ParseError::new(
                src,
                Span::new(open, src.len()),
                "unterminated quoted field",
            ));
        };
        let quote = segment + found;
        text.push_str(&src[segment..quote]);
        if bytes.get(quote + 1) == Some(&b'"') {
            text.push('"');
            *pos = quote + 2;
            segment = *pos;
        } else {
            *pos = quote + 1;
            break;
        }
    }
    if let Some(&byte) = bytes.get(*pos)
        && byte != delim
        && byte != b'\r'
        && byte != b'\n'
    {
        return Err(ParseError::new(
            src,
            Span::new(*pos, *pos + 1),
            "expected a delimiter or line ending after a quoted field",
        ));
    }
    Ok(Field {
        span: Span::new(open, *pos),
        text,
        quoted: true,
    })
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn render_csv(doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError> {
    let Some(seq) = root_seq(doc) else {
        return Err(RenderError::new(
            "CSV document root must be a sequence of maps or sequences",
        ));
    };
    let rows = doc.children(seq);
    let Some(&first) = rows.first() else {
        return Ok(());
    };
    let delim = opts.options.delim.unwrap_or(b',');
    match doc.node(first) {
        Some(Node::Map { .. }) => render_map_rows(doc, rows, opts.options.no_header, delim, sink),
        Some(Node::Seq { .. }) => render_seq_rows(doc, rows, delim, sink),
        Some(_) => Err(RenderError::new(
            "CSV rows must be maps (with a header) or sequences (without one)",
        )),
        None => Err(RenderError::new("CSV row is outside the document")),
    }
}

fn root_seq(doc: &Doc) -> Option<NodeId> {
    match doc.node(doc.root)? {
        Node::Seq { .. } => Some(doc.root),
        Node::Root { .. } => {
            let values: Vec<NodeId> = doc
                .children(doc.root)
                .iter()
                .copied()
                .filter(|&id| {
                    !matches!(
                        doc.node(id),
                        Some(Node::Comment { .. })
                            | Some(Node::Raw {
                                kind: TokKind::Decl,
                                ..
                            })
                    )
                })
                .collect();
            (values.len() == 1 && matches!(doc.node(values[0]), Some(Node::Seq { .. })))
                .then_some(values[0])
        }
        _ => None,
    }
}

fn render_map_rows(
    doc: &Doc,
    rows: &[NodeId],
    no_header: bool,
    delim: u8,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
    let mut header: Vec<String> = Vec::new();
    for (index, &row) in rows.iter().enumerate() {
        if !matches!(doc.node(row), Some(Node::Map { .. })) {
            return Err(RenderError::new(format!(
                "CSV rows must not mix maps and sequences (row {} is not a map)",
                index + 1
            )));
        }
        for &pair in doc.children(row) {
            let Some(Node::Pair { key, .. }) = doc.node(pair) else {
                return Err(RenderError::new("CSV map row contains a non-pair"));
            };
            let name = key_text(doc, *key)?;
            if !header.contains(&name) {
                header.push(name);
            }
        }
    }
    if header.is_empty() {
        return Ok(());
    }
    if !no_header {
        write_row(sink, &header, TokKind::Key, delim);
        sink.text("\n");
    }
    for (index, &row) in rows.iter().enumerate() {
        let mut fields = Vec::with_capacity(header.len());
        for name in &header {
            let value = doc
                .children(row)
                .iter()
                .find_map(|&pair| match doc.node(pair) {
                    Some(Node::Pair { key, value })
                        if key_text(doc, *key).ok().as_deref() == Some(name.as_str()) =>
                    {
                        Some(*value)
                    }
                    _ => None,
                });
            match value {
                Some(value) => fields.push(cell_text(doc, value, index)?),
                None => fields.push(String::new()),
            }
        }
        write_row(sink, &fields, TokKind::Str, delim);
        if index + 1 < rows.len() {
            sink.text("\n");
        }
    }
    Ok(())
}

fn render_seq_rows(
    doc: &Doc,
    rows: &[NodeId],
    delim: u8,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
    for (index, &row) in rows.iter().enumerate() {
        let Some(Node::Seq { children: cells }) = doc.node(row) else {
            return Err(RenderError::new(format!(
                "CSV rows must not mix maps and sequences (row {} is not a sequence)",
                index + 1
            )));
        };
        let values: Vec<String> = cells
            .iter()
            .map(|&cell| cell_text(doc, cell, index))
            .collect::<Result<_, _>>()?;
        write_row(sink, &values, TokKind::Str, delim);
        if index + 1 < rows.len() {
            sink.text("\n");
        }
    }
    Ok(())
}

fn write_row(sink: &mut dyn Sink, fields: &[String], kind: TokKind, delim: u8) {
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            sink.tok(TokKind::Punct, &(delim as char).to_string());
        }
        sink.tok(kind, &quote_field(field, delim));
    }
}

/// Quote a field when it needs it: empty, or containing the output delimiter, a
/// quote, CR or LF. `"` is doubled inside the quoted text.
fn quote_field(text: &str, delim: u8) -> String {
    let needs_quotes = text.is_empty()
        || text
            .bytes()
            .any(|byte| byte == delim || byte == b'"' || byte == b'\r' || byte == b'\n');
    if !needs_quotes {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn raw_text(doc: &Doc, span: Span) -> &str {
    let text = doc.slice(span);
    text.strip_prefix("<![CDATA[")
        .and_then(|rest| rest.strip_suffix("]]>"))
        .unwrap_or(text)
}

fn key_text(doc: &Doc, id: NodeId) -> Result<String, RenderError> {
    match doc.node(id) {
        Some(Node::Scalar { .. }) => Ok(json::scalar_text(doc, id)?.into_owned()),
        Some(Node::Raw { span, .. }) => Ok(raw_text(doc, *span).to_string()),
        Some(_) => Err(RenderError::new("CSV header cell must be a scalar")),
        None => Err(RenderError::new("CSV header cell is outside the document")),
    }
}

fn cell_text(doc: &Doc, id: NodeId, row: usize) -> Result<String, RenderError> {
    match doc.node(id) {
        Some(Node::Scalar { .. }) => Ok(json::scalar_text(doc, id)?.into_owned()),
        Some(Node::Raw { span, .. }) => Ok(raw_text(doc, *span).to_string()),
        Some(Node::Map { .. }) => Err(RenderError::new(format!(
            "CSV cannot express a nested map inside row {}",
            row + 1
        ))),
        Some(Node::Seq { .. }) => Err(RenderError::new(format!(
            "CSV cannot express a nested sequence inside row {}",
            row + 1
        ))),
        Some(Node::Elem { .. }) => Err(RenderError::new(format!(
            "CSV cannot express an element node inside row {}",
            row + 1
        ))),
        Some(Node::Comment { .. }) => Err(RenderError::new(format!(
            "CSV cannot express a comment inside row {}",
            row + 1
        ))),
        Some(Node::Pair { .. } | Node::Root { .. }) => Err(RenderError::new(format!(
            "CSV cell must be a scalar (row {})",
            row + 1
        ))),
        None => Err(RenderError::new("CSV cell is outside the document")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::sink::PlainSink;

    fn parse(input: &str) -> Doc {
        Csv.parse(input, &Options::default())
            .unwrap_or_else(|err| panic!("{input:?}: {err}"))
    }

    fn parse_with(input: &str, opts: &Options) -> Result<Doc, ParseError> {
        Csv.parse(input, opts)
    }

    fn render(doc: &Doc) -> String {
        let mut sink = PlainSink::new();
        Csv.render(doc, &RenderOpts::default(), &mut sink)
            .expect("render");
        sink.into_string()
    }

    fn cell(doc: &Doc, map: NodeId, key: &str) -> String {
        doc.children(map)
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
    fn quoted_fields_keep_delimiters_quotes_and_newlines() {
        let doc = parse("a,b\r\n\"x, y\",\"he said \"\"hi\"\"\nok\"\r\n");
        let rows = doc.children(doc.root);
        assert_eq!(rows.len(), 1);
        assert_eq!(cell(&doc, rows[0], "a"), "x, y");
        assert_eq!(cell(&doc, rows[0], "b"), "he said \"hi\"\nok");
    }

    #[test]
    fn values_are_strings_even_when_they_look_numeric() {
        let doc = parse("n\n42\n");
        let rows = doc.children(doc.root);
        let value = doc
            .children(rows[0])
            .iter()
            .find_map(|&child| match doc.node(child) {
                Some(Node::Pair { value, .. }) => Some(*value),
                _ => None,
            })
            .expect("value");
        assert!(matches!(
            doc.node(value),
            Some(Node::Scalar {
                kind: ScalarKind::Str,
                ..
            })
        ));
    }

    #[test]
    fn no_header_yields_sequences() {
        let opts = Options {
            delim: None,
            no_header: true,
        };
        let doc = parse_with("1,2\n3,4\n", &opts).expect("parse");
        let rows = doc.children(doc.root);
        assert_eq!(rows.len(), 2);
        for &row in rows {
            assert!(matches!(doc.node(row), Some(Node::Seq { .. })));
        }
    }

    #[test]
    fn tab_delimiter_is_honoured() {
        let opts = Options {
            delim: Some(b'\t'),
            no_header: false,
        };
        let doc = parse_with("a\tb\n1\t2\n", &opts).expect("parse");
        assert_eq!(render(&doc), "a,b\n1,2");
    }

    #[test]
    fn ragged_rows_name_the_row_and_counts() {
        let err = parse_with("a,b\n1\n", &Options::default()).expect_err("ragged");
        assert_eq!(err.line, 2);
        assert!(err.msg.contains("row 2"), "{err}");
        assert!(err.msg.contains("1 fields"), "{err}");
        assert!(err.msg.contains("expected 2"), "{err}");
    }

    #[test]
    fn duplicate_header_names_are_rejected() {
        let err = parse_with("a,a\n1,2\n", &Options::default()).expect_err("duplicate");
        assert_eq!(err.line, 1);
        assert!(err.msg.contains("duplicate header name 'a'"), "{err}");
    }

    #[test]
    fn render_round_trips_through_parse() {
        let doc = parse("name,note\nada,\"x, y\"\nbob,\"\"\n");
        let once = render(&doc);
        let again = parse(&once);
        assert_eq!(render(&again), once);
        assert!(once.contains("bob,\"\""), "{once}");
    }

    #[test]
    fn non_sequence_root_and_mixed_rows_are_render_errors() {
        let mut doc = Doc::new("csv");
        doc.root = doc.push(Node::Map {
            children: Vec::new(),
        });
        let err = Csv
            .render(&doc, &RenderOpts::default(), &mut PlainSink::new())
            .expect_err("map root");
        assert!(err.msg.contains("sequence"), "{err}");

        let mut doc = Doc::new("csv");
        let root = doc.push(Node::Seq {
            children: Vec::new(),
        });
        doc.root = root;
        let key = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::EMPTY,
            lit: Lit::Str("a".into()),
        });
        let value = doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::EMPTY,
            lit: Lit::Str("1".into()),
        });
        let pair = doc.push(Node::Pair { key, value });
        let map = doc.push(Node::Map {
            children: vec![pair],
        });
        let seq = doc.push(Node::Seq {
            children: Vec::new(),
        });
        doc.push_child(root, map);
        doc.push_child(root, seq);
        let err = Csv
            .render(&doc, &RenderOpts::default(), &mut PlainSink::new())
            .expect_err("mixed rows");
        assert!(err.msg.contains("mix"), "{err}");
    }

    #[test]
    fn sniff_never_matches() {
        assert_eq!(Csv.sniff(b"a,b\n1,2\n"), Sniff::NONE);
        assert_eq!(Csv.sniff(b""), Sniff::NONE);
    }
}
