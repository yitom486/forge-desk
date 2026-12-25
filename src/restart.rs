//! Shared by developer reload and signed desktop updates.
use super::*;
use gpui_kit::component::WindowExt;

#[derive(Debug, PartialEq)]
pub(crate) struct Resume(pub(crate) Option<(PathBuf, String)>);

pub(crate) fn idle(cx: &mut App, from_preferences: bool) -> Option<Resume> {
    if cx.windows().len() != 1
        || cx.global::<view::Tasks>().any_running()
        || cx
            .try_global::<crate::background_host::BackgroundHost>()
            .is_some_and(crate::background_host::BackgroundHost::any_running)
    {
        return None;
    }
    let (handle, desk) = view::windows::<Desk>(cx).next()?;
    if handle.update(cx, |_, w, cx| w.has_active_dialog(cx)).ok()? {
        return None;
    }
    let s = desk.read(cx);
    let library = cx.global::<Library>();
    if s.job.is_some()
        || s.sessions.any_busy()
        || s.form.is_some()
        || s.agents.approval.is_some()
        || s.agents.panel.is_some()
        || (s.workspace_panel && !from_preferences)
        || s.find.is_some()
        || s.queue.editing
        || s.queue.steering
        || s.has_queued()
        || s.cancelling
        || s.data.pending
        || s.loading
        || s.restoring
        || s.picking
        || s.dock.any_running(cx)
        || s.loading_changes
        || s.changes.is_some()
        || s.confirm_commit.is_some()
        || !s.commit.read(cx).value().is_empty()
        || s.attachment.is_some()
        || s.rename.is_some()
        || s.backup.is_some()
        || !s.drafts.is_empty()
        || !s.question.is_empty()
        || s.reading.finish_after_drain.is_some()
        || !matches!(s.handoff, Handoff::Idle)
        || library.saving
        || library.error.is_some()
        || s.input.read(cx).is_composing()
    {
        return None;
    }
    let saved = s
        .workspace
        .as_ref()
        .and_then(|ws| {
            library
                .drafts
                .as_ref()
                .map(|d| d.get(&ws.root, &s.selected))
        })
        .unwrap_or_default();
    if s.input.read(cx).value().as_ref() != saved || s.draft_base != saved {
        return None;
    }
    Some(Resume(
        s.workspace
            .as_ref()
            .map(|ws| (ws.root.clone(), s.selected.clone())),
    ))
}
