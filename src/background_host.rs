//! Headless background host that keeps active turns running seamlessly when the
//! last ForgeDesk window closes, and hands them back intact whenever a window reopens.

use crate::{
    AgentPool, Desk, Library, checkpoint, open_desk, store,
    turn::drain_parked_progress,
    unread_kind_for_phase,
    view::{ParkedSession, SessionKey, Tasks},
};
use gpui_kit::{App, AppContext, BorrowAppContext, Global, TaskExt};
use std::{
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant},
};

const CHECKPOINT_INTERVAL: Duration = Duration::from_millis(400);

pub(crate) struct HeadlessSession {
    pub parked: ParkedSession,
    pub auto_approve: bool,
    pub db: PathBuf,
    pub last_checkpoint: Option<Instant>,
    pub last_checkpoint_len: usize,
}

#[derive(Default)]
pub(crate) struct BackgroundHost {
    sessions: HashMap<SessionKey, HeadlessSession>,
}

impl Global for BackgroundHost {}

impl BackgroundHost {
    pub(crate) fn any_running(&self) -> bool {
        !self.sessions.is_empty()
    }

    pub(crate) fn first_key(&self) -> Option<SessionKey> {
        self.sessions.keys().next().cloned()
    }

    pub(crate) fn insert(
        key: SessionKey,
        parked: ParkedSession,
        auto_approve: bool,
        db: PathBuf,
        cx: &mut App,
    ) {
        if cx.try_global::<Self>().is_none() {
            cx.set_global(Self::default());
        }
        cx.update_global::<Self, _>(|host, _| {
            host.sessions.insert(
                key,
                HeadlessSession {
                    parked,
                    auto_approve,
                    db,
                    last_checkpoint: None,
                    last_checkpoint_len: 0,
                },
            );
        });
    }

    pub(crate) fn take(key: &SessionKey, cx: &mut App) -> Option<ParkedSession> {
        cx.try_global::<Self>()?;
        let mut taken = None;
        cx.update_global::<Self, _>(|host, _| {
            taken = host.sessions.remove(key).map(|s| s.parked);
        });
        taken
    }

    /// Drain one incremental progress batch for a headlessly running session.
    /// Returns `true` if the session is owned by `BackgroundHost`.
    pub(crate) fn pump(key: &SessionKey, cx: &mut App) -> bool {
        if !cx
            .try_global::<Self>()
            .is_some_and(|host| host.sessions.contains_key(key))
        {
            return false;
        }
        let mut needs_window: Option<(PathBuf, SessionKey)> = None;
        let mut checkpoint_job: Option<(PathBuf, SessionKey, checkpoint::LiveCheckpoint)> = None;
        cx.update_global::<Self, _>(|host, cx| {
            let Some(entry) = host.sessions.get_mut(key) else {
                return;
            };
            let had_interaction =
                entry.parked.agent.approval.is_some() || entry.parked.form.is_some();
            let _ = drain_parked_progress(
                &mut entry.parked,
                &entry.db,
                key,
                false,
                entry.auto_approve,
                cx,
            );
            let now_interaction =
                entry.parked.agent.approval.is_some() || entry.parked.form.is_some();
            if !had_interaction && now_interaction && cx.windows().is_empty() {
                needs_window = Some((entry.db.clone(), key.clone()));
            }
            let cur_len = entry.parked.partial.len() + entry.parked.report.steps.len();
            let due = entry
                .last_checkpoint
                .is_none_or(|t| t.elapsed() >= CHECKPOINT_INTERVAL);
            if due && cur_len != entry.last_checkpoint_len && !entry.parked.report_id.is_empty() {
                entry.last_checkpoint = Some(Instant::now());
                entry.last_checkpoint_len = cur_len;
                checkpoint_job = Some((
                    entry.db.clone(),
                    key.clone(),
                    checkpoint::LiveCheckpoint {
                        request_id: entry.parked.report_id.clone(),
                        question: entry.parked.question.clone(),
                        partial: entry.parked.partial.clone(),
                        thought: entry.parked.reading.live_summary.clone(),
                        completed_tools: entry
                            .parked
                            .report
                            .steps
                            .iter()
                            .filter(|s| s.state == crate::report::State::Done)
                            .count()
                            + entry.parked.report.omitted,
                        updated_ms: store::now_ms(),
                    },
                ));
            }
        });
        if let Some((db, k, cp)) = checkpoint_job {
            cx.background_spawn(async move {
                checkpoint::save(&db, &k.0, &k.1, cp);
            })
            .detach();
        }
        if let Some((db, k)) = needs_window {
            open_desk(db, Some(k.0), Some(k.1), None, cx).detach_and_log_err(cx);
        }
        true
    }

    /// Settle a headlessly running turn once its event stream closes.
    pub(crate) fn finish(key: &SessionKey, serial: Option<usize>, cx: &mut App) -> bool {
        if !cx
            .try_global::<Self>()
            .is_some_and(|host| host.sessions.contains_key(key))
        {
            return false;
        }
        let mut entry = None;
        let mut still_running = false;
        cx.update_global::<Self, _>(|host, _| {
            entry = host.sessions.remove(key);
            still_running = !host.sessions.is_empty();
        });
        let Some(mut entry) = entry else {
            return false;
        };
        let _ = drain_parked_progress(
            &mut entry.parked,
            &entry.db,
            key,
            false,
            entry.auto_approve,
            cx,
        );
        let serial = entry.parked.task_serial.take().or(serial);
        let request_id = entry.parked.report_id.clone();
        let (phase, failed, completed) = if let Some(job) = entry.parked.job.take() {
            let phase = job.observer().snapshot();
            let result = job.finish();
            (phase, result.is_err(), result.is_ok())
        } else {
            (crate::agent::Phase::Completed, false, true)
        };
        if let Some(serial) = serial {
            Tasks::stop_tracking_task(serial, cx);
        }
        if completed && !request_id.is_empty() {
            let db = entry.db.clone();
            let k = key.clone();
            cx.background_spawn(async move {
                checkpoint::clear(&db, &k.0, &k.1, Some(&request_id));
            })
            .detach();
        }
        if let Some(kind) = unread_kind_for_phase(phase, failed)
            && !crate::view::windows::<Desk>(cx).any(|(_, view)| {
                let s = view.read(cx);
                s.workspace.as_ref().is_some_and(|ws| ws.root == key.0) && s.selected == key.1
            })
        {
            cx.update_global::<Library, _>(|lib, _| {
                lib.mark_unread(&key.0, &key.1, kind, &entry.db);
            });
        }
        if !still_running && cx.windows().is_empty() {
            if let Some(pool) = cx.try_global::<AgentPool>() {
                pool.0.shutdown_and_wait(Duration::from_millis(500));
            }
            cx.quit();
        }
        true
    }
}
