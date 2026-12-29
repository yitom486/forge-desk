//! Shared by developer reload and signed desktop updates.
use super::*;
use gpui_kit::component::WindowExt;

#[derive(Debug, PartialEq)]
pub(crate) struct Resume(pub(crate) Option<(PathBuf, String)>);

#[cfg(feature = "dev-reload")]
pub(crate) fn idle(cx: &mut App, from_preferences: bool) -> Option<Resume> {
    check(cx, from_preferences).ok()
}

/// A persisted receipt outlives the desktop. Keep the send lock in the ledger;
/// never turn an update into a retry, completion or abandonment.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Receipt {
    None,
    Preserved,
    Blocked(&'static str),
}

pub(crate) fn receipt(s: &Desk) -> Receipt {
    match s.pending_action {
        view::PendingAction::Idle => {}
        view::PendingAction::Resolving => return Receipt::Blocked("正在处理回执，请稍候"),
        _ => return Receipt::Blocked("请返回对话，完成或取消回执确认"),
    }
    saved_receipt(
        &s.data,
        &s.question,
        &s.report_id,
        &s.partial,
        s.recovered_checkpoint.as_ref(),
    )
}

pub(crate) fn saved_receipt(
    data: &Snapshot,
    question: &str,
    report_id: &str,
    partial: &str,
    checkpoint: Option<&checkpoint::LiveCheckpoint>,
) -> Receipt {
    if data.background.is_some() {
        return Receipt::Blocked("请等待当前会话的后台任务结束");
    }
    if !data.pending {
        return Receipt::None;
    }
    let Some(info) = &data.pending_info else {
        return Receipt::Blocked("无法确认会话状态，请返回对话刷新回执");
    };
    if !info.dispatched {
        return Receipt::Blocked("有未发送的请求，请返回对话核对回执");
    }
    if !question.is_empty() && report_id != info.request {
        return Receipt::Blocked("当前提问与回执不一致，请返回对话刷新回执");
    }
    if !partial.is_empty()
        && !checkpoint.is_some_and(|cp| {
            cp.request_id == info.request && report_id == info.request && cp.partial == partial
        })
    {
        return Receipt::Blocked("有未保存的回复，请返回对话核对回执");
    }
    Receipt::Preserved
}

/// The same checks run before installation and again just before restarting.
pub(crate) fn check(cx: &mut App, from_preferences: bool) -> Result<Resume, &'static str> {
    if cx.windows().len() != 1 {
        return Err("请只保留一个会话窗口");
    }
    if cx.global::<view::Tasks>().any_running()
        || cx
            .try_global::<crate::background_host::BackgroundHost>()
            .is_some_and(crate::background_host::BackgroundHost::any_running)
    {
        return Err("等待当前任务和后台任务结束");
    }
    let (handle, desk) = view::windows::<Desk>(cx).next().ok_or("等待会话窗口就绪")?;
    if handle
        .update(cx, |_, w, cx| w.has_active_dialog(cx))
        .unwrap_or(true)
    {
        return Err("请先关闭对话框");
    }
    let s = desk.read(cx);
    let library = cx.global::<Library>();
    if s.form.is_some() {
        return Err("请先回答或关闭当前提问");
    }
    if s.agents.approval.is_some() {
        return Err("请先处理当前审批");
    }
    match receipt(s) {
        Receipt::Blocked(reason) => return Err(reason),
        Receipt::Preserved if !from_preferences => return Err("请先核对回执"),
        Receipt::None if !s.question.is_empty() => return Err("等待会话任务结束"),
        _ => {}
    }
    if s.sessions.blocking_receipt().is_some() {
        return Err("其他会话有未确认的请求或未保存的回复，请先切回核对");
    }
    if s.job.is_some()
        || s.sessions.any_busy()
        || s.cancelling
        || s.reading.finish_after_drain.is_some()
        || !matches!(s.handoff, Handoff::Idle)
    {
        return Err("等待会话任务结束");
    }
    if s.queue.editing || s.queue.steering || s.has_queued() {
        return Err("请先完成排队编辑并处理剩余队列");
    }
    if s.dock.any_running(cx) {
        return Err("请先结束正在运行的终端任务");
    }
    if s.picking || s.attachment.is_some() {
        return Err("请先处理输入框中的附件");
    }
    if s.agents.panel.is_some()
        || (s.workspace_panel && !from_preferences)
        || s.find.is_some()
        || s.changes.is_some()
        || s.rename.is_some()
        || s.confirm_commit.is_some()
    {
        return Err("请先完成编辑并关闭其他面板");
    }
    if s.loading || s.restoring || s.loading_changes || s.backup.is_some() || library.saving {
        return Err("等待会话加载或保存完成");
    }
    if library.error.is_some()
        || !s.commit.read(cx).value().is_empty()
        || !s.drafts.is_empty()
        || s.input.read(cx).is_composing()
    {
        return Err("请先保存草稿和提交说明");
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
        return Err("请先保存当前输入框草稿");
    }
    Ok(Resume(
        s.workspace
            .as_ref()
            .map(|ws| (ws.root.clone(), s.selected.clone())),
    ))
}
