//! Localize summary events. Raw tool arguments and outputs stay in TurnForge.
use crate::report::{Report, State};
use turnforge::ToolKind;
use turnforge::native::{ToolEvent, ToolState};

fn label(info: &ToolEvent) -> (crate::report::Tool, String) {
    let kind = match info.kind.as_deref().unwrap_or_default() {
        "Execute" | "commandExecution" => ToolKind::Execute,
        "Edit" | "Delete" | "Move" | "fileChange" => ToolKind::Edit,
        "Read" => ToolKind::Read,
        "Search" => ToolKind::Search,
        "mcpToolCall" => ToolKind::Mcp,
        "collabAgentToolCall" => return (crate::report::Tool::Other, "协作任务".into()),
        _ if info.files.is_some() => ToolKind::Edit,
        _ => ToolKind::Other,
    };
    crate::report::operation_label(kind, &info.details)
}

impl Report {
    pub fn record(&mut self, event: ToolEvent) {
        if event.files.is_none()
            && event.state.is_none()
            && event.name.is_none()
            && event.kind.is_none()
        {
            return;
        }
        let name = label(&event);
        let state = match event.state {
            Some(ToolState::Completed) => State::Done,
            Some(ToolState::Failed) => State::Failed,
            Some(ToolState::Unconfirmed) => State::Unconfirmed,
            _ => State::Running,
        };
        self.merge_details(event.id, name, state, event.files, event.details);
    }
}
