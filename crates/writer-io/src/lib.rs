//! Format I/O, export pipeline, and style contracts (scaffolded for M00-M02).

use writer_core::{ExportPlan, SheetSnapshot};

/// Neutral intermediate representation placeholder for future export backends (M03+).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportIr {
    pub plan: ExportPlan,
    pub plain_text_blocks: Vec<String>,
}

/// Build a minimal plain-text IR from snapshots according to an ExportPlan.
pub fn build_plain_text_ir(plan: ExportPlan, sheets: &[SheetSnapshot]) -> ExportIr {
    let mut blocks = Vec::new();
    for id in &plan.included_ids {
        if let Some(sheet) = sheets.iter().find(|s| &s.id == id) {
            blocks.push(sheet.text_string());
        }
    }
    ExportIr {
        plan,
        plain_text_blocks: blocks,
    }
}
