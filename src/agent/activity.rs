//! Only coarse activity crosses the task-list boundary. No paths or tool inputs.
use super::{Phase, Report};
use crate::report::Tool;
use turnforge::native::ConnectionState;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Activity {
    #[default]
    Waiting,
    Preparing,
    Sending,
    Reconnecting,
    Retrying(u32),
    Thinking,
    Replying,
    Progress,
    Compacting,
    CompactionFailed,
    Quota,
    Authentication,
    Finalizing,
    Tool(Tool),
}

impl Activity {
    pub(crate) fn opening(connection: Option<ConnectionState>) -> Self {
        match connection {
            Some(ConnectionState::Ready) => Self::Sending,
            Some(ConnectionState::Preparing) => Self::Preparing,
            Some(
                ConnectionState::Sleeping
                | ConnectionState::Disconnected
                | ConnectionState::SetupFailed,
            ) => Self::Reconnecting,
            _ => Self::Waiting,
        }
    }

    pub(super) fn from_report(report: &Report) -> Self {
        report
            .steps
            .iter()
            .rev()
            .find(|step| step.state == crate::report::State::Running)
            .map_or(Self::Waiting, |step| Self::Tool(step.tool))
    }

    fn step(self, event: Self) -> Self {
        match (self, event) {
            (Self::Finalizing, _) => self,
            (Self::Tool(_), Self::Thinking | Self::Replying | Self::Progress) => self,
            _ => event,
        }
    }

    pub(super) fn publish(tx: &tokio::sync::watch::Sender<Self>, event: Self) {
        let previous = *tx.borrow();
        if previous.step(event) == previous {
            return;
        }
        tx.send_if_modified(|current| {
            let next = current.step(event);
            let changed = next != *current;
            *current = next;
            changed
        });
    }

    pub(crate) fn label(self, phase: Phase) -> Option<&'static str> {
        Some(match (phase, self) {
            (Phase::Connecting, Self::Preparing) => "等待就绪",
            (Phase::Connecting, Self::Sending) => "发送中",
            (Phase::Connecting, Self::Reconnecting) => "重连中",
            (Phase::Executing, Self::Retrying(_)) => "重试中",
            (Phase::Executing, Self::Thinking) => "思考中",
            (Phase::Executing, Self::Progress) => "执行中",
            (Phase::Executing, Self::Compacting) => "压缩上下文中",
            (Phase::Executing, Self::CompactionFailed) => "上下文压缩失败",
            (Phase::Executing, Self::Quota) => "额度提醒",
            (Phase::Executing, Self::Authentication) => "登录提醒",
            (Phase::Executing, Self::Finalizing) => "收尾中",
            (Phase::Executing, Self::Replying) => "回复中",
            (Phase::Executing, Self::Tool(tool)) => match tool {
                Tool::Read => "读取中",
                Tool::Search => "搜索中",
                Tool::Edit => "修改中",
                Tool::Test => "测试中",
                Tool::Build => "构建检查",
                Tool::Command => "运行命令",
                Tool::Other => "调用工具",
            },
            (Phase::Executing, _) => "等待回复",
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use turnforge::native::{ToolEvent, ToolState};

    #[test]
    fn opening_and_interactions_take_precedence_over_activity() {
        assert_eq!(
            Activity::opening(Some(ConnectionState::Ready)).label(Phase::Connecting),
            Some("发送中")
        );
        for state in [
            ConnectionState::Disconnected,
            ConnectionState::Sleeping,
            ConnectionState::SetupFailed,
        ] {
            assert_eq!(
                Activity::opening(Some(state)).label(Phase::Connecting),
                Some("重连中")
            );
        }
        for phase in [
            Phase::WaitingForApproval,
            Phase::WaitingForInput,
            Phase::Stopping,
            Phase::Completed,
        ] {
            assert_eq!(Activity::Tool(Tool::Test).label(phase), None);
        }
    }

    #[test]
    fn retry_clears_on_live_data_and_yields_to_interactions() {
        let retry = Activity::Retrying(2);
        assert_eq!(retry.label(Phase::Executing), Some("重试中"));
        assert_eq!(retry.label(Phase::WaitingForApproval), None);
        assert_eq!(retry.step(Activity::Replying), Activity::Replying);
        for event in [
            retry,
            Activity::Thinking,
            Activity::Progress,
            Activity::Replying,
            Activity::Tool(Tool::Read),
            Activity::Compacting,
            Activity::Quota,
            Activity::Authentication,
        ] {
            assert_eq!(Activity::Finalizing.step(event), Activity::Finalizing);
        }
        assert_eq!(
            retry.step(Activity::Tool(Tool::Read)),
            Activity::Tool(Tool::Read)
        );
    }

    #[test]
    fn concurrent_tools_override_text_and_reveal_the_remaining_call() {
        let mut report = Report::default();
        let event = |id: &str, kind: &str, operation: Option<&str>, state| ToolEvent {
            id: id.into(),
            turn_id: None,
            kind: Some(kind.into()),
            server: None,
            name: None,
            state: Some(state),
            files: None,
            details: turnforge::ToolDetails {
                operation: operation.map(str::to_owned),
                ..Default::default()
            },
        };
        report.record(event("a", "Read", None, ToolState::Running));
        report.record(event(
            "b",
            "commandExecution",
            Some("cargo test"),
            ToolState::Running,
        ));
        let (tx, mut rx) = tokio::sync::watch::channel(Activity::Waiting);
        Activity::publish(&tx, Activity::from_report(&report));
        assert_eq!(*rx.borrow_and_update(), Activity::Tool(Tool::Test));
        Activity::publish(&tx, Activity::Replying);
        assert!(!rx.has_changed().unwrap());
        report.record(event("b", "commandExecution", None, ToolState::Failed));
        assert_eq!(Activity::from_report(&report), Activity::Tool(Tool::Read));
        assert_eq!(
            report.steps[1].details.operation.as_deref(),
            Some("cargo test")
        );
        report.finish();
        assert_eq!(
            report.steps[0].details.reason,
            Some(turnforge::ToolReason::MissingCompletion)
        );
        Activity::publish(&tx, Activity::from_report(&report));
        Activity::publish(&tx, Activity::Replying);
        assert_eq!(*rx.borrow_and_update(), Activity::Replying);
        Activity::publish(&tx, Activity::Replying);
        assert!(!rx.has_changed().unwrap());
    }
}
