use super::*;
impl Desk {
    pub(super) fn permission_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let a = self.agents.approval.as_ref().unwrap();
        let id = a.id;
        let mut row = h_flex().gap_2().child(div().flex_1());
        for approve in [false, true] {
            let callback = cx.listener(move |s: &mut Desk, _, _, cx| {
                if s.agents.approval.as_ref().is_some_and(|a| a.id == id)
                    && let Some(a) = s.agents.approval.take()
                {
                    if let Some(active) = s.data.background.clone() {
                        s.answer_background(
                            active,
                            id,
                            crate::worker::Answer::Permission(approve),
                            cx,
                        );
                    } else {
                        let _ = a.respond.send(if approve { a.allow } else { a.deny });
                    }
                    s.apply_progress(cx);
                    cx.notify();
                }
            });
            row = row.child(
                Button::new(if approve { "grant" } else { "deny" })
                    .small()
                    .outline()
                    .disabled(self.cancelling || (approve && a.allow.is_none()))
                    .label(if approve { "仅允许本次" } else { "拒绝" })
                    .on_click(callback),
            );
        }
        v_flex()
            .bg(rgb(palette().surface))
            .rounded_lg()
            .gap_2()
            .p_3()
            .child(div().text_color(rgb(palette().accent)).child(format!(
                "{} 请求权限 · {}",
                self.agent_name(),
                a.title
            )))
            .child(
                div()
                    .id("review")
                    .h(px(112.))
                    .overflow_y_scroll()
                    .text_size(px(12.))
                    .child(a.details.clone()),
            )
            .when(a.allow.is_none(), |el| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(palette().accent))
                        .child("没有可完整核对的唯一单次许可，仅可拒绝。"),
                )
            })
            .child(row)
    }
}
