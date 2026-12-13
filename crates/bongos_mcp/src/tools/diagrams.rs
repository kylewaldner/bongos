//! `read_diagram` and `annotate_diagram_node`, answered by a [`DiagramSource`].
//!
//! The diagrams belong to a surface this crate does not know. Whoever owns them registers a
//! [`DiagramSourceGlobal`] as a gpui global; with none registered the project has no diagrams.

use std::sync::Arc;

use bongos_mcp_model::{
    AnnotateDiagramNodeInput, AnnotationRecord, ReadDiagramInput, ReadDiagramOutput, parse_input,
};
use serde_json::{Value, json};

use super::{CallOutcome, ToolHost, WriteCall};

/// What `read_diagram` says when no source is registered.
pub const NO_DIAGRAMS_TEXT: &str = "no diagrams in this project";

/// The diagrams of the project, read and annotated by the surface that owns them.
pub trait DiagramSource: Send + Sync {
    /// The diagrams, or with `diagram` (an id or name) that diagram's nodes with annotations.
    fn read(&self, diagram: Option<&str>) -> Result<ReadDiagramOutput, String>;
    /// Attaches `text` to `node` of `diagram` and returns the annotation.
    fn annotate(&self, diagram: &str, node: &str, text: &str) -> Result<AnnotationRecord, String>;
}

/// The registered [`DiagramSource`], set with `cx.set_global`.
pub struct DiagramSourceGlobal(pub Arc<dyn DiagramSource>);

impl gpui::Global for DiagramSourceGlobal {}

fn source(cx: &gpui::App) -> Option<Arc<dyn DiagramSource>> {
    cx.try_global::<DiagramSourceGlobal>()
        .map(|global| global.0.clone())
}

fn done(result: Result<Value, String>) -> gpui::Task<CallOutcome> {
    gpui::Task::ready(CallOutcome::plain(result))
}

/// `read_diagram`: the diagrams, or one diagram's nodes. Without a source it answers normally,
/// with [`NO_DIAGRAMS_TEXT`].
pub fn read_diagram(
    _host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let result = parse_input::<ReadDiagramInput>(call.input).and_then(|input| match source(cx) {
        Some(source) => source
            .read(input.diagram.as_deref())
            .and_then(|output| serde_json::to_value(output).map_err(|error| error.to_string())),
        None => Ok(json!({ "diagrams": [], "nodes": [], "message": NO_DIAGRAMS_TEXT })),
    });
    done(result)
}

/// `annotate_diagram_node`: attaches a text annotation. Without a source it is an error and
/// nothing is written.
pub fn annotate_diagram_node(
    _host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let result = parse_input::<AnnotateDiagramNodeInput>(call.input).and_then(|input| {
        let source = source(cx).ok_or_else(|| NO_DIAGRAMS_TEXT.to_string())?;
        let annotation = source.annotate(&input.diagram, &input.node, &input.text)?;
        Ok(json!({ "annotation": serde_json::to_value(annotation).map_err(|error| error.to_string())? }))
    });
    done(result)
}
