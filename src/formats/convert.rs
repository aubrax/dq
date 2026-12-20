//! Project the generic tree into another format's output shape.
//!
//! The input [`Doc`] is format-neutral: conversion reads node kinds, never the
//! source format's spelling. The projection table lives in
//! [`crate::formats`]'s module documentation and is the contract this module
//! implements. Rendering reuses each target's own writer after the tree has
//! been projected into the shape that writer expects, so `convert` gets the
//! target's pretty/minified layout and token colours for free.

use crate::core::doc::{Doc, Lit, Node, NodeId, ScalarKind, Span, TokKind};
use crate::core::error::RenderError;
use crate::core::sink::Sink;
use crate::formats::Format;
use crate::formats::json;
use crate::formats::lexer::MAX_DEPTH;
use crate::render::{RenderOpts, Style};

/// Knobs for a conversion.
#[derive(Clone, Debug)]
pub struct ConvertOpts {
    pub style: Style,
    /// Element name of the markup wrapper (`--root`, default `root`).
    pub root: String,
    /// Output field separator for CSV (`--delim`); `None` means a comma.
    pub delim: Option<u8>,
    /// Suppress the CSV header row (`--no-header`).
    pub no_header: bool,
}

impl Default for ConvertOpts {
    fn default() -> Self {
        Self {
            style: Style::Pretty { indent: 2 },
            root: "root".to_string(),
            delim: None,
            no_header: false,
        }
    }
}

/// Render `source` as `target`.
pub fn convert(
    target: &'static dyn Format,
    source: &Doc,
    opts: &ConvertOpts,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
    match target.name() {
        "json" => render_json(target, source, opts, sink),
        "yaml" => render_yaml(target, source, opts, sink),
        "toml" => render_toml(target, source, opts, sink),
        "xml" => render_markup(target, source, opts, sink, false),
        "html" => render_markup(target, source, opts, sink, true),
        "csv" => render_csv(source, opts, sink),
        "ini" => render_ini(target, source, opts, sink),
        other => Err(RenderError::new(format!(
            "no conversion projection to '{other}'"
        ))),
    }
}

fn render_opts(opts: &ConvertOpts) -> RenderOpts {
    RenderOpts { style: opts.style }
}

// ---------------------------------------------------------------------------
// Shared tree builder
// ---------------------------------------------------------------------------

/// A second document tree whose nodes point into a copy of the source text, so
/// scalar source spans (and therefore canonical number spellings) stay valid.
struct Builder {
    out: Doc,
    html: bool,
    depth: usize,
}

impl Builder {
    fn new(src: &Doc, fmt: &'static str) -> Self {
        let mut out = Doc::new(fmt);
        out.src.push_str(&src.src);
        Self {
            out,
            html: false,
            depth: 0,
        }
    }

    fn new_markup(src: &Doc, fmt: &'static str, html: bool) -> Self {
        let mut builder = Self::new(src, fmt);
        builder.html = html;
        builder
    }

    fn into_doc(self) -> Doc {
        self.out
    }

    fn synth(&mut self, text: &str) -> NodeId {
        let start = self.out.src.len();
        self.out.src.push_str(text);
        let span = Span::new(start, self.out.src.len());
        self.out.push(Node::Scalar {
            kind: ScalarKind::Str,
            span,
            lit: Lit::Str(text.into()),
        })
    }

    fn copy_leaf(&mut self, src: &Doc, id: NodeId) -> NodeId {
        let node = src
            .node(id)
            .expect("copied node is inside the source document")
            .clone();
        self.out.push(node)
    }

    /// Keep a comment for a markup target. A markup comment is copied as-is;
    /// a comment from another format is wrapped in `<!--…-->` so it stays a
    /// comment in the target.
    fn markup_comment(&mut self, src: &Doc, id: NodeId) -> NodeId {
        let Some(Node::Comment { span }) = src.node(id) else {
            return self.copy_leaf(src, id);
        };
        let raw = src.slice(*span);
        if raw.starts_with("<!--") {
            return self.copy_leaf(src, id);
        }
        let text = format!("<!--{raw}-->");
        let start = self.out.src.len();
        self.out.src.push_str(&text);
        let end = self.out.src.len();
        self.out.push(Node::Comment {
            span: Span::new(start, end),
        })
    }

    fn pair(&mut self, key: NodeId, value: NodeId) -> NodeId {
        self.out.push(Node::Pair { key, value })
    }

    fn map_of(&mut self, children: Vec<NodeId>) -> NodeId {
        self.out.push(Node::Map { children })
    }

    fn seq_of(&mut self, children: Vec<NodeId>) -> NodeId {
        self.out.push(Node::Seq { children })
    }
}

/// The key text of a pair or element name, independent of its scalar kind.
fn key_text(src: &Doc, id: NodeId) -> String {
    src.leaf_text(id).unwrap_or_default().into_owned()
}

/// A comment or a document-level prolog/doctype is metadata, not a value.
fn is_root_metadata(src: &Doc, id: NodeId) -> bool {
    matches!(
        src.node(id),
        Some(Node::Comment { .. })
            | Some(Node::Raw {
                kind: TokKind::Decl,
                ..
            })
    )
}

/// Markup targets keep comments (see the projection table); only a prolog or
/// doctype declaration is metadata.
fn is_markup_metadata(src: &Doc, id: NodeId) -> bool {
    matches!(
        src.node(id),
        Some(Node::Raw {
            kind: TokKind::Decl,
            ..
        })
    )
}

/// The decoded text of a `Raw` token: XML CDATA markers are removed; other raw
/// tokens (HTML raw text, TOML date-times) already hold text.
fn raw_text(src: &Doc, span: Span) -> &str {
    let text = src.slice(span);
    text.strip_prefix("<![CDATA[")
        .and_then(|rest| rest.strip_suffix("]]>"))
        .unwrap_or(text)
}

fn is_xml_char(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r')
        || ('\u{20}'..='\u{D7FF}').contains(&ch)
        || ('\u{E000}'..='\u{FFFD}').contains(&ch)
        || ('\u{10000}'..='\u{10FFFF}').contains(&ch)
}

/// `a.b[2]` style path for error messages.
fn path_string(path: &[String]) -> String {
    let mut out = String::new();
    for segment in path {
        if segment.starts_with('[') {
            out.push_str(segment);
        } else {
            if !out.is_empty() {
                out.push('.');
            }
            out.push_str(segment);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------

fn render_json(
    target: &'static dyn Format,
    source: &Doc,
    opts: &ConvertOpts,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
    let mut builder = Builder::new(source, "json");
    let value = builder.project_value(source, source.root, false)?;
    let root = builder.out.root;
    builder.out.push_child(root, value);
    target.render(&builder.into_doc(), &render_opts(opts), sink)
}

// ---------------------------------------------------------------------------
// YAML
// ---------------------------------------------------------------------------

fn render_yaml(
    target: &'static dyn Format,
    source: &Doc,
    opts: &ConvertOpts,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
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
    target.render(&builder.into_doc(), &render_opts(opts), sink)
}

/// JSON and YAML share one shape; only comment handling differs.
fn nested_too_deeply() -> RenderError {
    RenderError::new(format!("document nested too deeply (limit {MAX_DEPTH})"))
}

impl Builder {
    fn project_value(
        &mut self,
        src: &Doc,
        id: NodeId,
        keep_comments: bool,
    ) -> Result<NodeId, RenderError> {
        if self.depth >= MAX_DEPTH {
            return Err(nested_too_deeply());
        }
        self.depth += 1;
        let result = self.project_value_inner(src, id, keep_comments);
        self.depth -= 1;
        result
    }

    fn project_value_inner(
        &mut self,
        src: &Doc,
        id: NodeId,
        keep_comments: bool,
    ) -> Result<NodeId, RenderError> {
        match src
            .node(id)
            .ok_or_else(|| RenderError::new("node is outside the document"))?
        {
            Node::Root { .. } => self.project_root(src, keep_comments),
            Node::Map { .. } => self.project_map(src, id, keep_comments),
            Node::Seq { .. } => self.project_seq(src, id, keep_comments),
            Node::Scalar { .. } => Ok(self.copy_leaf(src, id)),
            Node::Raw { span, .. } => {
                let text = raw_text(src, *span).to_string();
                Ok(self.synth(&text))
            }
            Node::Elem { .. } => self.project_elem(src, id, keep_comments),
            Node::Comment { .. } if keep_comments => Ok(self.copy_leaf(src, id)),
            Node::Comment { .. } => Err(RenderError::new("cannot project a comment as a value")),
            Node::Pair { .. } => Err(RenderError::new("cannot project a bare pair")),
        }
    }

    fn project_root(&mut self, src: &Doc, keep_comments: bool) -> Result<NodeId, RenderError> {
        let mut values = Vec::new();
        for &child in src.children(src.root) {
            if !is_root_metadata(src, child) {
                values.push(child);
            }
        }
        let all_pairs = !values.is_empty()
            && values
                .iter()
                .all(|&id| matches!(src.node(id), Some(Node::Pair { .. })));
        if all_pairs {
            return self.project_map(src, src.root, keep_comments);
        }
        if values.len() == 1 {
            return self.project_value(src, values[0], keep_comments);
        }
        let mut children = Vec::new();
        for id in values {
            children.push(self.project_value(src, id, keep_comments)?);
        }
        Ok(self.seq_of(children))
    }

    fn project_map(
        &mut self,
        src: &Doc,
        map: NodeId,
        keep_comments: bool,
    ) -> Result<NodeId, RenderError> {
        let mut children = Vec::new();
        for &child in src.children(map) {
            match src.node(child) {
                Some(Node::Pair { key, value }) => {
                    let name = key_text(src, *key);
                    let key = self.synth(&name);
                    let value = self.project_value(src, *value, keep_comments)?;
                    children.push(self.pair(key, value));
                }
                Some(Node::Comment { .. }) if keep_comments => {
                    children.push(self.copy_leaf(src, child));
                }
                Some(Node::Comment { .. }) => {}
                _ => return Err(RenderError::new("map contains a node that is not a pair")),
            }
        }
        Ok(self.map_of(children))
    }

    fn project_seq(
        &mut self,
        src: &Doc,
        seq: NodeId,
        keep_comments: bool,
    ) -> Result<NodeId, RenderError> {
        let mut children = Vec::new();
        for &child in src.children(seq) {
            match src.node(child) {
                Some(Node::Comment { .. }) if keep_comments => {
                    children.push(self.copy_leaf(src, child));
                }
                Some(Node::Comment { .. }) => {}
                _ => children.push(self.project_value(src, child, keep_comments)?),
            }
        }
        Ok(self.seq_of(children))
    }

    /// `Elem` projects to `{"tag":…,"attrs":{…},"children":[…]}` for both
    /// JSON-shaped targets.
    fn project_elem(
        &mut self,
        src: &Doc,
        id: NodeId,
        keep_comments: bool,
    ) -> Result<NodeId, RenderError> {
        let Some(Node::Elem {
            name,
            attrs,
            children,
            ..
        }) = src.node(id)
        else {
            return Err(RenderError::new("expected an element node"));
        };
        let name = *name;
        let attrs = attrs.clone();
        let children = children.clone();

        let tag_key = self.synth("tag");
        let tag_value = self.synth(&key_text(src, name));
        let tag = self.pair(tag_key, tag_value);

        let attrs_key = self.synth("attrs");
        let mut attr_pairs = Vec::new();
        for attr in attrs {
            if let Some(Node::Pair { key, value }) = src.node(attr) {
                let name = key_text(src, *key);
                let key = self.synth(&name);
                let value = self.project_value(src, *value, keep_comments)?;
                attr_pairs.push(self.pair(key, value));
            }
        }
        let attrs_value = self.map_of(attr_pairs);
        let attrs = self.pair(attrs_key, attrs_value);

        let children_key = self.synth("children");
        let mut child_nodes = Vec::new();
        for child in children {
            match src.node(child) {
                Some(Node::Comment { .. }) if keep_comments => {
                    child_nodes.push(self.copy_leaf(src, child));
                }
                Some(Node::Comment { .. }) => {}
                _ => child_nodes.push(self.project_value(src, child, keep_comments)?),
            }
        }
        let children_value = self.seq_of(child_nodes);
        let child_pair = self.pair(children_key, children_value);

        Ok(self.map_of(vec![tag, attrs, child_pair]))
    }
}

// ---------------------------------------------------------------------------
// TOML
// ---------------------------------------------------------------------------

fn render_toml(
    target: &'static dyn Format,
    source: &Doc,
    opts: &ConvertOpts,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
    let mut builder = Builder::new(source, "toml");
    let map = builder.project_toml_root(source)?;
    builder.out.root = map;
    target.render(&builder.into_doc(), &render_opts(opts), sink)
}

impl Builder {
    fn project_toml_root(&mut self, src: &Doc) -> Result<NodeId, RenderError> {
        let mut path = Vec::new();
        match src.node(src.root) {
            Some(Node::Root { .. }) => {
                let values: Vec<NodeId> = src
                    .children(src.root)
                    .iter()
                    .copied()
                    .filter(|&id| !is_root_metadata(src, id))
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
                            key_text(src, *name)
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
                key_text(src, *name)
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
                    kind_name(src, child),
                    path_string(path)
                )));
            };
            let name = key_text(src, *key);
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
            return Err(nested_too_deeply());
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
        let at = path_string(path);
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
                let text = raw_text(src, *span);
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
                key_text(src, *name)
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

// ---------------------------------------------------------------------------
// INI
// ---------------------------------------------------------------------------

fn render_ini(
    target: &'static dyn Format,
    source: &Doc,
    opts: &ConvertOpts,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
    let mut builder = Builder::new(source, "ini");
    let Some(map) = root_map(source) else {
        return Err(RenderError::new("INI document root must be a map"));
    };
    let mut path = Vec::new();
    let map = builder.project_ini_map(source, map, true, &mut path)?;
    builder.out.root = map;
    target.render(&builder.into_doc(), &render_opts(opts), sink)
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
                .filter(|&id| !is_root_metadata(src, id))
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
                    let name = key_text(src, *key);
                    path.push(name.clone());
                    let value = self.project_ini_value(src, *value, top, path)?;
                    path.pop();
                    let key = self.synth(&name);
                    children.push(self.pair(key, value));
                }
                _ => {
                    return Err(RenderError::new(format!(
                        "INI cannot express a {} at '{}'",
                        kind_name(src, child),
                        path_string(path)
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
            return Err(nested_too_deeply());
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
        let at = path_string(path);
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
                    let text = raw_text(src, *span).to_string();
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
                kind_name(src, id)
            ))),
        }
    }
}

// ---------------------------------------------------------------------------
// CSV
// ---------------------------------------------------------------------------

fn render_csv(source: &Doc, opts: &ConvertOpts, sink: &mut dyn Sink) -> Result<(), RenderError> {
    let Some(seq) = root_seq(source) else {
        return Err(RenderError::new(
            "CSV document root must be a sequence of maps or sequences",
        ));
    };
    let rows = source.children(seq);
    let Some(&first) = rows.first() else {
        return Ok(());
    };
    let delim = opts.delim.unwrap_or(b',');
    match source.node(first) {
        Some(Node::Map { .. }) => render_csv_maps(source, rows, opts, delim, sink),
        Some(Node::Seq { .. }) => render_csv_seqs(source, rows, delim, sink),
        _ => Err(RenderError::new(
            "CSV document root must be a sequence of maps or sequences",
        )),
    }
}

fn root_seq(src: &Doc) -> Option<NodeId> {
    match src.node(src.root)? {
        Node::Seq { .. } => Some(src.root),
        Node::Root { .. } => {
            let values: Vec<NodeId> = src
                .children(src.root)
                .iter()
                .copied()
                .filter(|&id| !is_root_metadata(src, id))
                .collect();
            (values.len() == 1 && matches!(src.node(values[0]), Some(Node::Seq { .. })))
                .then_some(values[0])
        }
        _ => None,
    }
}

fn render_csv_maps(
    src: &Doc,
    rows: &[NodeId],
    opts: &ConvertOpts,
    delim: u8,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
    let mut header: Vec<String> = Vec::new();
    for (index, &row) in rows.iter().enumerate() {
        let Some(Node::Map { .. }) = src.node(row) else {
            return Err(RenderError::new(format!(
                "CSV row {} is not a map",
                index + 1
            )));
        };
        for &pair in src.children(row) {
            let Some(Node::Pair { key, .. }) = src.node(pair) else {
                return Err(RenderError::new(format!(
                    "CSV row {} contains a non-pair",
                    index + 1
                )));
            };
            let name = key_text(src, *key);
            if !header.contains(&name) {
                header.push(name);
            }
        }
    }
    if header.is_empty() {
        return Ok(());
    }
    if !opts.no_header {
        write_csv_row(sink, &header, TokKind::Key, delim);
        sink.text("\n");
    }
    for (index, &row) in rows.iter().enumerate() {
        let mut fields = Vec::with_capacity(header.len());
        for name in &header {
            let value = src
                .children(row)
                .iter()
                .find_map(|&pair| match src.node(pair) {
                    Some(Node::Pair { key, value }) if key_text(src, *key) == *name => Some(*value),
                    _ => None,
                });
            match value {
                Some(value) => fields.push(csv_cell(src, value, index)?),
                None => fields.push(String::new()),
            }
        }
        write_csv_row(sink, &fields, TokKind::Str, delim);
        if index + 1 < rows.len() {
            sink.text("\n");
        }
    }
    Ok(())
}

fn render_csv_seqs(
    src: &Doc,
    rows: &[NodeId],
    delim: u8,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
    for (index, &row) in rows.iter().enumerate() {
        let Some(Node::Seq { .. }) = src.node(row) else {
            return Err(RenderError::new(format!(
                "CSV row {} is not a sequence (rows must not mix maps and sequences)",
                index + 1
            )));
        };
        let mut fields = Vec::new();
        for &cell in src.children(row) {
            fields.push(csv_cell(src, cell, index)?);
        }
        write_csv_row(sink, &fields, TokKind::Str, delim);
        if index + 1 < rows.len() {
            sink.text("\n");
        }
    }
    Ok(())
}

fn csv_cell(src: &Doc, id: NodeId, row: usize) -> Result<String, RenderError> {
    match src.node(id) {
        Some(Node::Scalar { .. }) => Ok(json::scalar_text(src, id)?.into_owned()),
        Some(Node::Raw { span, .. }) => Ok(raw_text(src, *span).to_string()),
        Some(_) => Err(RenderError::new(format!(
            "CSV cannot express a {} inside row {}",
            kind_name(src, id),
            row + 1
        ))),
        None => Err(RenderError::new("CSV cell is outside the document")),
    }
}

fn write_csv_row(sink: &mut dyn Sink, fields: &[String], kind: TokKind, delim: u8) {
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            sink.tok(TokKind::Punct, &(delim as char).to_string());
        }
        sink.tok(kind, &csv_quote(field, delim));
    }
}

fn csv_quote(text: &str, delim: u8) -> String {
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

// ---------------------------------------------------------------------------
// XML and HTML
// ---------------------------------------------------------------------------

/// A `{"tag":…,"attrs":{…},"children":[…]}` map, the JSON projection of an
/// element. Markup targets recognise it and rebuild the element, which makes
/// JSON↔XML/HTML round trips stable.
struct ProjectedElem {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<NodeId>,
}

fn elem_projection(src: &Doc, id: NodeId) -> Option<ProjectedElem> {
    let Some(Node::Map { children }) = src.node(id) else {
        return None;
    };
    let mut tag = None;
    let mut attrs = None;
    let mut kids = None;
    for &child in children {
        let Some(Node::Pair { key, value }) = src.node(child) else {
            return None;
        };
        match key_text(src, *key).as_str() {
            "tag" => tag = Some(*value),
            "attrs" => attrs = Some(*value),
            "children" => kids = Some(*value),
            _ => return None,
        }
    }
    let (Some(tag), Some(attrs), Some(kids)) = (tag, attrs, kids) else {
        return None;
    };
    let name = match src.node(tag) {
        Some(Node::Scalar { .. } | Node::Raw { .. }) => key_text(src, tag),
        _ => return None,
    };
    let mut attr_pairs = Vec::new();
    match src.node(attrs) {
        Some(Node::Map { children }) => {
            for &pair in children {
                let Some(Node::Pair { key, value }) = src.node(pair) else {
                    return None;
                };
                attr_pairs.push((key_text(src, *key), key_text(src, *value)));
            }
        }
        _ => return None,
    }
    let Some(Node::Seq { children }) = src.node(kids) else {
        return None;
    };
    Some(ProjectedElem {
        name,
        attrs: attr_pairs,
        children: children.clone(),
    })
}

fn render_markup(
    target: &'static dyn Format,
    source: &Doc,
    opts: &ConvertOpts,
    sink: &mut dyn Sink,
    html: bool,
) -> Result<(), RenderError> {
    let mut builder = Builder::new_markup(source, if html { "html" } else { "xml" }, html);
    let values = match source.node(source.root) {
        Some(Node::Root { .. }) => {
            let children: Vec<NodeId> = source
                .children(source.root)
                .iter()
                .copied()
                .filter(|&id| !is_markup_metadata(source, id))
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
        elem_projection(source, values[0])
    } else {
        None
    };
    let root_tag = direct_elem
        .and_then(|id| match source.node(id) {
            Some(Node::Elem { name, .. }) => Some(key_text(source, *name)),
            _ => None,
        })
        .or_else(|| root_elem.as_ref().map(|projected| projected.name.clone()));
    let root = builder.out.root;
    let rebuild = if let Some(id) = direct_elem {
        Some(builder.markup_elem(source, id)?)
    } else if let Some(projected) = root_elem {
        Some(builder.build_projected_elem(source, projected)?)
    } else {
        None
    };
    if html {
        let start = builder.out.src.len();
        builder.out.src.push_str("<!doctype html>");
        let end = builder.out.src.len();
        let doctype = builder.out.push(Node::Raw {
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
        builder.out.push_child(root, doctype);
        builder.out.push_child(root, html_element);
    } else {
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
        builder.out.push_child(root, element);
    }
    target.render(&builder.into_doc(), &render_opts(opts), sink)
}

impl Builder {
    /// Append the children that `id` contributes inside an element.
    fn markup_content(
        &mut self,
        src: &Doc,
        id: NodeId,
        parent: Option<&str>,
        out: &mut Vec<NodeId>,
    ) -> Result<(), RenderError> {
        if self.depth >= MAX_DEPTH {
            return Err(nested_too_deeply());
        }
        self.depth += 1;
        let result = self.markup_content_inner(src, id, parent, out);
        self.depth -= 1;
        result
    }

    fn markup_content_inner(
        &mut self,
        src: &Doc,
        id: NodeId,
        parent: Option<&str>,
        out: &mut Vec<NodeId>,
    ) -> Result<(), RenderError> {
        match src
            .node(id)
            .ok_or_else(|| RenderError::new("node is outside the document"))?
        {
            Node::Root { .. } => {
                let children: Vec<NodeId> = src
                    .children(src.root)
                    .iter()
                    .copied()
                    .filter(|&id| !is_markup_metadata(src, id))
                    .collect();
                let content: Vec<NodeId> = children
                    .iter()
                    .copied()
                    .filter(|&id| !matches!(src.node(id), Some(Node::Comment { .. })))
                    .collect();
                let all_pairs = !content.is_empty()
                    && content
                        .iter()
                        .all(|&id| matches!(src.node(id), Some(Node::Pair { .. })));
                if all_pairs {
                    for &child in &children {
                        match src.node(child) {
                            Some(Node::Pair { key, value }) => {
                                self.markup_pair(src, *key, *value, out)?;
                            }
                            Some(Node::Comment { .. }) => {
                                out.push(self.markup_comment(src, child));
                            }
                            _ => {}
                        }
                    }
                } else {
                    for child in children {
                        self.markup_content(src, child, None, out)?;
                    }
                }
            }
            Node::Map { .. } => {
                if let Some(projected) = elem_projection(src, id) {
                    out.push(self.build_projected_elem(src, projected)?);
                    return Ok(());
                }
                for &child in src.children(id) {
                    match src.node(child) {
                        Some(Node::Pair { key, value }) => {
                            self.markup_pair(src, *key, *value, out)?;
                        }
                        Some(Node::Comment { .. }) => {
                            out.push(self.markup_comment(src, child));
                        }
                        _ => {}
                    }
                }
            }
            Node::Seq { .. } => {
                self.markup_seq(src, id, parent.unwrap_or("item"), None, out)?;
            }
            Node::Scalar { .. } => out.push(self.copy_leaf(src, id)),
            Node::Raw { span, .. } => {
                if src.fmt == self.out.fmt {
                    out.push(self.copy_leaf(src, id));
                } else {
                    let text = raw_text(src, *span);
                    if self.out.fmt == "xml" && text.chars().any(|ch| !is_xml_char(ch)) {
                        return Err(RenderError::new(
                            "XML cannot represent a control character in a raw token",
                        ));
                    }
                    let node = self.synth(text);
                    out.push(node);
                }
            }
            Node::Comment { .. } => {
                let node = self.markup_comment(src, id);
                out.push(node);
            }
            Node::Elem { .. } => out.push(self.markup_elem(src, id)?),
            Node::Pair { .. } => return Err(RenderError::new("cannot render a bare pair")),
        }
        Ok(())
    }

    fn markup_pair(
        &mut self,
        src: &Doc,
        key: NodeId,
        value: NodeId,
        out: &mut Vec<NodeId>,
    ) -> Result<(), RenderError> {
        if matches!(src.node(value), Some(Node::Elem { .. })) {
            out.push(self.markup_elem(src, value)?);
            return Ok(());
        }
        if let Some(projected) = elem_projection(src, value) {
            out.push(self.build_projected_elem(src, projected)?);
            return Ok(());
        }
        let text = key_text(src, key);
        let (name, name_attr) = self.key_element(src, &text, value);
        if matches!(src.node(value), Some(Node::Seq { .. })) {
            self.markup_seq(src, value, &name, name_attr.as_deref(), out)?;
            return Ok(());
        }
        let mut content = Vec::new();
        self.markup_content(src, value, Some(&name), &mut content)?;
        out.push(self.markup_element(&name, name_attr.as_deref(), content));
        Ok(())
    }

    fn markup_seq(
        &mut self,
        src: &Doc,
        seq: NodeId,
        name: &str,
        name_attr: Option<&str>,
        out: &mut Vec<NodeId>,
    ) -> Result<(), RenderError> {
        let children = src.children(seq).to_vec();
        if children.is_empty() {
            out.push(self.markup_element(name, name_attr, Vec::new()));
            return Ok(());
        }
        for child in children {
            if matches!(src.node(child), Some(Node::Comment { .. })) {
                let node = self.markup_comment(src, child);
                out.push(node);
                continue;
            }
            if matches!(src.node(child), Some(Node::Elem { .. })) {
                out.push(self.markup_elem(src, child)?);
                continue;
            }
            if let Some(projected) = elem_projection(src, child) {
                out.push(self.build_projected_elem(src, projected)?);
                continue;
            }
            let mut content = Vec::new();
            self.markup_content(src, child, Some(name), &mut content)?;
            out.push(self.markup_element(name, name_attr, content));
        }
        Ok(())
    }

    /// Copy an XML/HTML element, projecting its children through the same rules.
    fn markup_elem(&mut self, src: &Doc, id: NodeId) -> Result<NodeId, RenderError> {
        let Some(Node::Elem {
            name,
            attrs,
            children,
            self_closing,
        }) = src.node(id)
        else {
            return Err(RenderError::new("expected an element node"));
        };
        let parent_name = key_text(src, *name);
        let self_closing = *self_closing;
        let mut content = Vec::new();
        for child in children.clone() {
            self.markup_content(src, child, Some(&parent_name), &mut content)?;
        }
        let (name_text, name_attr) =
            if self.html && is_html_void(&parent_name) && !content.is_empty() {
                ("entry".to_string(), Some(parent_name.clone()))
            } else {
                (parent_name.clone(), None)
            };
        let name_id = self.synth(&name_text);
        let mut attr_ids = Vec::new();
        if let Some(value) = name_attr {
            let key = self.synth("name");
            let value = self.synth(&value);
            attr_ids.push(self.pair(key, value));
        }
        for attr in attrs.clone() {
            let Some(Node::Pair { key, value }) = src.node(attr) else {
                continue;
            };
            let key_id = self.copy_leaf(src, *key);
            let value_id = match src.node(*value) {
                Some(Node::Scalar { .. }) => self.copy_leaf(src, *value),
                _ => {
                    let text = src.leaf_text(*value).unwrap_or_default().into_owned();
                    self.synth(&text)
                }
            };
            attr_ids.push(self.pair(key_id, value_id));
        }
        Ok(self.out.push(Node::Elem {
            name: name_id,
            attrs: attr_ids,
            children: content,
            self_closing,
        }))
    }

    /// Rebuild an element from its JSON projection.
    fn build_projected_elem(
        &mut self,
        src: &Doc,
        projected: ProjectedElem,
    ) -> Result<NodeId, RenderError> {
        let ProjectedElem {
            name,
            attrs,
            children,
        } = projected;
        let (name, name_attr) = if self.html && is_html_void(&name) && !children.is_empty() {
            ("entry".to_string(), Some(name))
        } else if valid_element_name(&name) {
            (name, None)
        } else {
            ("entry".to_string(), Some(name))
        };
        let name_id = self.synth(&name);
        let mut attr_ids = Vec::new();
        if let Some(value) = name_attr {
            let key = self.synth("name");
            let value = self.synth(&value);
            attr_ids.push(self.pair(key, value));
        }
        for (key, value) in attrs {
            let key = self.synth(&key);
            let value = self.synth(&value);
            attr_ids.push(self.pair(key, value));
        }
        let mut content = Vec::new();
        for child in children {
            self.markup_content(src, child, Some(&name), &mut content)?;
        }
        Ok(self.out.push(Node::Elem {
            name: name_id,
            attrs: attr_ids,
            children: content,
            self_closing: false,
        }))
    }

    /// The element name for a map key. HTML void elements cannot hold content,
    /// so a key such as `meta` or `link` with a value becomes a generic
    /// `<entry name="…">`; an empty sequence still renders as the void element.
    fn key_element(&self, src: &Doc, text: &str, value: NodeId) -> (String, Option<String>) {
        let has_content = match src.node(value) {
            Some(Node::Map { children } | Node::Seq { children }) => !children.is_empty(),
            Some(Node::Scalar { .. } | Node::Raw { .. }) => true,
            _ => false,
        };
        if self.html && has_content && is_html_void(text) {
            return ("entry".to_string(), Some(text.to_string()));
        }
        element_name(text)
    }

    /// A synthesized element. Empty elements keep an explicit end tag, which
    /// makes `<root></root>` stable across XML and HTML.
    fn markup_element(
        &mut self,
        name: &str,
        name_attr: Option<&str>,
        children: Vec<NodeId>,
    ) -> NodeId {
        let name_id = self.synth(name);
        let mut attrs = Vec::new();
        if let Some(value) = name_attr {
            let key = self.synth("name");
            let value = self.synth(value);
            attrs.push(self.pair(key, value));
        }
        self.out.push(Node::Elem {
            name: name_id,
            attrs,
            children,
            self_closing: false,
        })
    }
}

/// XML/HTML element name rule used for map keys: a name is usable when it
/// matches `[A-Za-z_][A-Za-z0-9._-]*`. Anything else becomes `<entry
/// name="…">`, which round-trips the original key.
fn element_name(text: &str) -> (String, Option<String>) {
    if valid_element_name(text) {
        (text.to_string(), None)
    } else {
        ("entry".to_string(), Some(text.to_string()))
    }
}

fn is_html_void(text: &str) -> bool {
    matches!(
        text.to_ascii_lowercase().as_str(),
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn valid_element_name(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
}

/// A human name for a node kind, for error messages.
fn kind_name(src: &Doc, id: NodeId) -> &'static str {
    match src.node(id) {
        Some(Node::Root { .. }) => "document root",
        Some(Node::Map { .. }) => "map",
        Some(Node::Seq { .. }) => "sequence",
        Some(Node::Pair { .. }) => "pair",
        Some(Node::Elem { .. }) => "element",
        Some(Node::Scalar { .. }) => "scalar",
        Some(Node::Comment { .. }) => "comment",
        Some(Node::Raw { .. }) => "raw token",
        None => "missing node",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_names_round_trip_only_when_valid() {
        assert_eq!(element_name("name"), ("name".into(), None));
        assert_eq!(element_name("a-b.c_1"), ("a-b.c_1".into(), None));
        assert_eq!(
            element_name("2 fast"),
            ("entry".into(), Some("2 fast".into()))
        );
        assert_eq!(element_name(""), ("entry".into(), Some(String::new())));
    }

    #[test]
    fn recognises_toml_datetimes() {
        assert!(is_toml_datetime("1979-05-27"));
        assert!(is_toml_datetime("07:32:00"));
        assert!(is_toml_datetime("1979-05-27T07:32:00Z"));
        assert!(!is_toml_datetime("hello"));
        assert!(!is_toml_datetime("1"));
    }

    #[test]
    fn paths_read_like_jq() {
        let path = vec![
            "a".to_string(),
            "b".to_string(),
            "[2]".to_string(),
            "c".to_string(),
        ];
        assert_eq!(path_string(&path), "a.b[2].c");
    }
}
