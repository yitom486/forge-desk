use std::collections::VecDeque;

#[derive(Clone, Debug, PartialEq, Eq)]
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

#[derive(Clone)]
pub struct Step {
    id: String,
    pub label: String,
    pub state: State,
    pub files: Option<usize>,
}

#[derive(Clone, Default)]
pub struct Report {
    pub model: String,
    pub usage: Option<(turnforge::UsageScope, turnforge::UsageSnapshot)>,
    pub context: Option<(u64, u64)>,
    pub steps: VecDeque<Step>,
    pub omitted: usize,
    pub verification_failed: bool,
}
impl Report {
    pub(crate) fn merge(&mut self, id: String, name: String, state: State, files: Option<usize>) {
        if let Some(step) = self.steps.iter_mut().find(|s| s.id == id) {
            if files.is_some() {
                step.files = files;
            }
            if step.state == State::Running && state != State::Running {
                step.state = state;
                if name != "调用工具" {
                    step.label = name;
                }
            }
        } else {
            if self.steps.len() == 64 {
                self.steps.pop_front();
                self.omitted += 1;
            }
            self.steps.push_back(Step {
                id,
                label: name,
                state,
                files,
            });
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
        for step in &mut self.steps {
            if step.state == State::Running {
                step.state = State::Unconfirmed;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Report, State};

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
