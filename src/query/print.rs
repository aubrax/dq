//! Printing query results: one JSON value per line, or raw scalars with `-r`.
//!
//! # Result contract
//!
//! A result is projected to JSON through the same node writer that renders a
//! JSON document:
//!
//! * scalars become JSON literals (numbers keep their source text);
//! * a `Map` becomes an object, duplicate keys preserved in document order;
//! * a `Seq` becomes an array;
//! * an `Elem` becomes `{"tag":…,"attrs":{…},"children":[…]}`;
//! * a `Raw` token becomes a JSON string; a `Comment` emits nothing.
//!
//! # The document root
//!
//! `.` at the synthetic `Root` is the *document content*, not the root node:
//! prolog, doctype and comment children are metadata and are dropped. A single
//! content child (an element, map, seq or scalar) is one value; a stream of
//! several documents yields one value per document; a root holding bare pairs
//! (INI) is one mapping object. `[i]` indexes that same content list, so `[0]`
//! is the first document value (the root element, not `<?xml?>`). A document
//! with no content yields nothing (exit 3).
//!
//! The element projection is the bridge to HTML and XML: their query results
//! print as the JSON shape above until those formats get a native renderer.

use crate::core::doc::{Doc, Node, NodeId, scalar_text};
use crate::core::error::RenderError;
use crate::core::sink::Sink;
use crate::formats::json;
use crate::render::{RenderOpts, Style};

fn minified() -> RenderOpts {
    RenderOpts {
        style: Style::Minify,
        ..Default::default()
    }
}

/// Write one result. With `raw`, a scalar prints its decoded text with no
/// quotes or escaping; every other node still prints as compact JSON.
pub fn write_result(
    doc: &Doc,
    id: NodeId,
    raw: bool,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
    if raw && let Some(Node::Scalar { .. }) = doc.node(id) {
        // The same literal projection as JSON, minus the quotes: this keeps an
        // implicit null (empty source span) printing as `null`.
        sink.text(&scalar_text(doc, id)?);
        return Ok(());
    }
    json::render_node(doc, id, &minified(), sink)
}
