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

pub(super) fn usage(
    (scope, data): (turnforge::UsageScope, turnforge::UsageSnapshot),
) -> Option<String> {
    use turnforge::UsageScope;
    let label = match scope {
        UsageScope::Turn => "本轮",
        UsageScope::Session => "会话累计",
        UsageScope::LastCall => "最近调用",
        UsageScope::Snapshot => "用量快照",
    };
    let parts = [
        ("输入", data.input_tokens),
        ("输出", data.output_tokens),
        ("合计", data.total_tokens),
        ("推理", data.reasoning_tokens),
        ("缓存读", data.cached_read_tokens),
        ("缓存写", data.cached_write_tokens),
    ]
    .into_iter()
    .filter_map(|(label, n)| n.filter(|n| *n >= 0).map(|n| format!("{label} {n}")))
    .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| format!("{label} Token · {}", parts.join(" · ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use turnforge::{UsageScope, UsageSnapshot};
    #[test]
    fn token_ranges_do_not_invent_missing_counts_or_add_reasoning_twice() {
        let mut data = UsageSnapshot::default();
        assert!(usage((UsageScope::Turn, data)).is_none());
        data.reasoning_tokens = Some(5);
        data.total_tokens = Some(25);
        for (scope, range) in [
            (UsageScope::Turn, "本轮"),
            (UsageScope::Session, "会话累计"),
            (UsageScope::Snapshot, "用量快照"),
            (UsageScope::LastCall, "最近调用"),
        ] {
            assert_eq!(
                usage((scope, data)).unwrap(),
                format!("{range} Token · 合计 25 · 推理 5")
            );
        }
    }
}
