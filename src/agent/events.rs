//! Localize summary events. Raw tool arguments and outputs stay in TurnForge.
use crate::report::{Report, State};
use turnforge::native::{ToolEvent, ToolState};
fn label(info: &ToolEvent) -> String {
    if info.files.is_some() {
        return "修改文件".into();
    }
    match info.kind.as_deref().unwrap_or_default() {
        "commandExecution" => "运行命令".into(),
        "fileChange" => "修改文件".into(),
        "webSearch" => "搜索资料".into(),
        "imageView" => "查看图片".into(),
        "imageGeneration" => "生成图片".into(),
        "collabAgentToolCall" => "协作任务".into(),
        "sleep" => "等待".into(),
        _ => {
            let parts = [info.server.as_deref(), info.name.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            if parts.is_empty() {
                return info
                    .kind
                    .as_deref()
                    .unwrap_or("调用工具")
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(80)
                    .collect();
            }
            parts
                .join(" / ")
                .chars()
                .filter(|c| !c.is_control())
                .take(80)
                .collect()
        }
    }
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
        self.merge(event.id, name, state, event.files);
    }
}
