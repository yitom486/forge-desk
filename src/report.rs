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

#[derive(Clone)]
pub struct Step {
    id: String,
    pub number: usize,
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
    pub peak_running: usize,
    pub incomplete: bool,
    pub verification_failed: bool,
}
const HISTORY: usize = 64;
const MAX_TRACKED: usize = 1024;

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
                state,
                files,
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
            }
        }
    }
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
