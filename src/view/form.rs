use super::*;
use crate::interaction::{Answers, Form};
use gpui_kit::component::input::{Input, InputState};

pub(crate) struct FormView {
    form: Form,
    inputs: Vec<Entity<InputState>>,
    error: Option<String>,
}
impl FormView {
    pub(crate) fn id(&self) -> Uuid {
        self.form.id
    }
    pub(crate) fn closed(&self) -> bool {
        self.form.reply.is_closed()
    }
    pub(crate) fn new(form: Form) -> Self {
        Self {
            form,
            inputs: vec![],
            error: None,
        }
    }
    fn answers(&self, cx: &App) -> Result<Answers, String> {
        let mut values = Answers::new();
        for (f, i) in self.form.fields.iter().zip(&self.inputs) {
            if let Some(v) = f
                .value(i.read(cx).value().to_string())
                .map_err(|e| format!("{} · {e}", f.label))?
            {
                values.insert(f.id.clone(), v);
            }
        }
        Ok(values)
    }
}
impl Desk {
    pub(super) fn form_view(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.agent_name();
        let view = self.form.as_mut().unwrap();
        if view.inputs.is_empty() {
            view.inputs = view
                .form
                .fields
                .iter()
                .map(|f| cx.new(|cx| InputState::new(w, cx).masked(f.secret)))
                .collect();
        }
        let id = view.form.id;
        let mut rows = v_flex()
            .id("questions")
            .overflow_y_scroll()
            .min_h_0()
            .flex_1()
            .gap_3();
        rows = rows.child(div().flex_shrink_0().child(view.form.message.clone()));
        let mut n = 0usize;
        for (ix, (f, i)) in view.form.fields.iter().zip(&view.inputs).enumerate() {
            let mut options = h_flex().gap_1().flex_wrap();
            for (label, value) in &f.choices {
                n += 1;
                let field = i.clone();
                let value = value.clone();
                options = options.child(
                    Button::new(("answer", n))
                        .small()
                        .outline()
                        .label(label.clone())
                        .on_click(move |_, w, cx| {
                            field.update(cx, |i, cx| i.set_value(value.clone(), w, cx))
                        }),
                );
            }
            rows = rows.child(
                v_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(rgb(palette().muted))
                                    .child(format!("{:02}", ix + 1)),
                            )
                            .child(div().flex_1().min_w_0().child(f.label.clone()))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgb(if f.required {
                                        palette().accent
                                    } else {
                                        palette().muted
                                    }))
                                    .child(if f.required { "必填" } else { "选填" }),
                            ),
                    )
                    .when(!f.choices.is_empty(), |el| el.child(options))
                    .child(Input::new(i).aria_label(f.label.clone())),
            );
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .p_5()
            .w_full()
            .max_w(px(790.))
            .child(div().text_color(rgb(palette().accent)).child(format!(
                "{name} 请求输入 · 答案将发送给当前智能体，请勿填写凭据。"
            )))
            .child(rows.child(div().h(px(4.))))
            .when_some(view.error.clone(), |el, e| {
                el.child(div().text_color(rgb(palette().accent)).child(e))
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("cancel-job")
                            .danger()
                            .label("停止任务")
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.cancel_turn(cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("decline-form")
                            .outline()
                            .label("拒绝填写")
                            .on_click(cx.listener(move |s, _, _, cx| s.answer(id, false, cx))),
                    )
                    .child(
                        Button::new("submit-form")
                            .label("提交答案")
                            .disabled(self.cancelling)
                            .on_click(cx.listener(move |s, _, _, cx| s.answer(id, true, cx))),
                    ),
            )
    }
    fn answer(&mut self, id: Uuid, accept: bool, cx: &mut Context<Self>) {
        let Some(view) = &mut self.form else { return };
        if view.form.id != id {
            return;
        }
        let response = if accept {
            match view.answers(cx) {
                Ok(v) => Some(v),
                Err(e) => {
                    view.error = Some(e);
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        if let Some(view) = self.form.take() {
            if let Some(active) = self.data.background.clone() {
                self.answer_background(active, id, crate::worker::Answer::Form(response), cx);
            } else {
                let _ = view.form.reply.send(response);
            }
        }
        self.apply_progress(cx);
        cx.notify()
    }
}
