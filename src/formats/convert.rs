//! Route a conversion to the target format's renderer.
//!
//! Each format's [`Format::render`] accepts a tree from any source format and
//! applies its own projection from the table in [`crate::formats`]; conversion
//! therefore parses with the source format and renders with the target, with
//! no target-name dispatch here.

use crate::core::doc::Doc;
use crate::core::error::RenderError;
use crate::core::sink::Sink;
use crate::formats::Format;
use crate::render::RenderOpts;

/// Render `source` as `target`.
pub fn convert(
    target: &'static dyn Format,
    source: &Doc,
    opts: &RenderOpts,
    sink: &mut dyn Sink,
) -> Result<(), RenderError> {
    target.render(source, opts, sink)
}
