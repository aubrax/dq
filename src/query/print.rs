//! Printing query results: one JSON value per line, or raw strings with `-r`.

use crate::core::doc::{Doc, Node, NodeId, ScalarKind};
use crate::core::error::RenderError;
use crate::core::sink::Sink;
use crate::formats::json;
use crate::render::{RenderOpts, Style};

const MINIFIED: RenderOpts = RenderOpts {
    style: Style::Minify,
};

/// Write one result. Strings print unquoted in raw mode; everything else
/// prints as compact JSON.
pub fn write_result(
    doc: &Doc,
    id: NodeId,
    raw: bool,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
    if raw
        && let Some(Node::Scalar {
            kind: ScalarKind::Str,
            ..
        }) = doc.node(id)
    {
        sink.text(&doc.leaf_text(id).unwrap_or_default());
        return Ok(());
    }
    json::render_node(doc, id, &MINIFIED, sink)
}
