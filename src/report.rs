use std::collections::VecDeque;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Selection {
    pub model: String,
    pub effort: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Done,
    Failed,
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Tool {
    Read,
    Search,
    Edit,
    Test,
    Build,
    Command,
    Other,
}

#[derive(Clone)]
pub struct Step {
    id: String,
    pub number: usize,
    pub label: String,
    pub(crate) tool: Tool,
    pub state: State,
    pub files: Option<usize>,
    pub details: turnforge::ToolDetails,
}

#[derive(Clone, Default)]
pub struct Report {
    pub model: String,
    pub usage: Option<(turnforge::UsageScope, turnforge::UsageSnapshot)>,
    pub context: Option<(u64, u64)>,
    pub steps: VecDeque<Step>,
    pub omitted: usize,
    pub peak_running: usize,
    pub incomplete: bool,
    pub verification_failed: bool,
}
const HISTORY: usize = 64;
const MAX_TRACKED: usize = 1024;

impl Report {
    #[cfg(test)]
    pub(crate) fn merge(&mut self, id: String, name: String, state: State, files: Option<usize>) {
        self.merge_details(id, (Tool::Other, name), state, files, Default::default());
    }

    pub(crate) fn merge_details(
        &mut self,
        id: String,
        (tool, name): (Tool, String),
        state: State,
        files: Option<usize>,
        details: turnforge::ToolDetails,
    ) {
        if let Some(step) = self.steps.iter_mut().find(|s| s.id == id) {
            if files.is_some() {
                step.files = files;
            }
            if step.state == State::Running {
                step.state = state;
                if name != "调用工具"
                    && (step.details.operation.is_none() || details.operation.is_some())
                {
                    step.tool = tool;
                    step.label = name;
                }
                step.details.merge(&details);
            }
        } else {
            // Bound memory even if a peer never reports completion.
            if self.steps.len() >= MAX_TRACKED
                && self.steps.iter().all(|s| s.state == State::Running)
            {
                self.incomplete = true;
                return;
            }
            self.steps.push_back(Step {
                number: self.steps.len() + self.omitted + 1,
                id,
                label: name,
                tool,
                state,
                files,
                details,
            });
        }
        let active = self
            .steps
            .iter()
            .filter(|s| s.state == State::Running)
            .count();
        self.peak_running = self.peak_running.max(active);
        // Long-running calls keep their original numbers through history rollover.
        if self.steps.len() > active + HISTORY || self.steps.len() > MAX_TRACKED {
            let Some(i) = self.steps.iter().position(|s| s.state != State::Running) else {
                return;
            };
            self.steps.remove(i);
            self.omitted += 1;
        }
    }
    pub fn running_tools(&self) -> Option<(usize, &str)> {
        let mut running = self
            .steps
            .iter()
            .rev()
            .filter(|s| s.state == State::Running);
        let newest = running.next()?;
        Some((running.count() + 1, &newest.label))
    }
    pub fn finish(&mut self) {
        let excess = self.steps.len().saturating_sub(HISTORY);
        self.steps.drain(..excess);
        self.omitted += excess;
        for step in &mut self.steps {
            if step.state == State::Running {
                step.state = State::Unconfirmed;
                step.details.reason = Some(turnforge::ToolReason::MissingCompletion);
            }
        }
    }
}

pub(crate) fn operation_label(
    kind: turnforge::ToolKind,
    details: &turnforge::ToolDetails,
) -> (Tool, String) {
    use turnforge::ToolKind;
    let fallback = match kind {
        ToolKind::Read => (Tool::Read, "读取文件"),
        ToolKind::Search => (Tool::Search, "搜索"),
        ToolKind::Edit => (Tool::Edit, "修改文件"),
        ToolKind::Execute => (Tool::Command, "执行命令"),
        ToolKind::Mcp => (Tool::Other, "MCP 工具"),
        ToolKind::Other => (Tool::Other, "调用工具"),
    };
    let Some(cmd) = details.operation.as_deref() else {
        return (fallback.0, fallback.1.into());
    };
    let (tool, title) = match cmd {
        "read" => return (Tool::Read, "读取文件".into()),
        "listFiles" => return (Tool::Read, "列出目录".into()),
        "search" => return (Tool::Search, "搜索文件".into()),
        "multi" => return (Tool::Command, "执行多条命令".into()),
        "webSearch" => return (Tool::Search, "搜索资料".into()),
        "imageView" => return (Tool::Read, "查看图片".into()),
        "imageGeneration" => return (Tool::Other, "生成图片".into()),
        "sleep" => return (Tool::Other, "等待".into()),
        "ls" | "Get-ChildItem" => (Tool::Read, "列出目录"),
        "cat" | "head" | "tail" | "Get-Content" => (Tool::Read, "读取文件"),
        "rg" | "grep" | "find" | "Select-String" | "git grep" => (Tool::Search, "搜索"),
        "git status" => (Tool::Command, "检查工作区"),
        "git diff" => (Tool::Read, "查看差异"),
        "cargo test" | "go test" | "npm test" | "pnpm test" | "pytest" => (Tool::Test, "运行测试"),
        "cargo build" | "go build" => (Tool::Build, "构建项目"),
        "cargo check" | "cargo clippy" | "go vet" => (Tool::Build, "检查代码"),
        "apply_patch" => (Tool::Edit, "修改文件"),
        _ => fallback,
    };
    (tool, format!("{title} · {cmd}"))
}

#[cfg(test)]
mod tests {
    use super::{Report, State};

    #[test]
    fn parallel_calls_survive_history_rollover_and_out_of_order_completions() {
        let mut report = Report::default();
        for id in 0..128 {
            report.merge(id.to_string(), "读取".into(), State::Running, None);
        }
        for id in (1..128).rev() {
            report.merge(id.to_string(), "完成".into(), State::Done, None);
        }
        assert_eq!(report.peak_running, 128);
        assert_eq!(report.running_tools(), Some((1, "读取")));
        assert_eq!(report.steps[0].number, 1);
        assert_eq!(report.steps[1].number, 65);
        report.merge("0".into(), "完成".into(), State::Done, None);
        assert_eq!(report.running_tools(), None);
        assert_eq!(report.omitted + report.steps.len(), 128);
        assert_eq!(report.steps.len(), 64);
    }

    #[test]
    fn newest_running_tool_wins_over_later_completed_steps() {
        let mut report = Report::default();
        report.merge("1".into(), "搜索".into(), State::Running, None);
        report.merge("2".into(), "读取".into(), State::Running, None);
        report.merge("3".into(), "完成".into(), State::Done, None);
        assert_eq!(report.running_tools(), Some((2, "读取")));
        report.merge("2".into(), "读取".into(), State::Failed, None);
        assert_eq!(report.running_tools(), Some((1, "搜索")));
        report.finish();
        assert_eq!(report.running_tools(), None);
        assert_eq!(report.steps[0].state, State::Unconfirmed);
    }
}
