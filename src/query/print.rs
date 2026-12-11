//! Printing query results: one JSON value per line, or raw scalars with `-r`.
//!
//! # Result contract
//!
//! A result is projected to JSON through the same node writer that renders a
//! JSON document:
//!
//! * scalars become JSON literals (numbers keep their source text);
//! * a `Map` becomes an object, duplicate keys preserved in document order;
//! * a `Seq` or `Root` becomes an array;
//! * an `Elem` becomes `{"tag":…,"attrs":{…},"children":[…]}`.
//!
//! The element projection is the bridge to HTML and XML: their query results
//! print as the JSON shape above until those formats get a native renderer.

use crate::core::doc::{Doc, Node, NodeId};
use crate::core::error::RenderError;
use crate::core::sink::Sink;
use crate::formats::json;
use crate::render::{RenderOpts, Style};

const MINIFIED: RenderOpts = RenderOpts {
    style: Style::Minify,
};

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
        sink.text(&json::scalar_text(doc, id)?);
        return Ok(());
    }
    json::render_node(doc, id, &MINIFIED, sink)
}
