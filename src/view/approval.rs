use super::*;
use crate::interaction::Review;
use serde_json::Value;

struct Preview {
    action: &'static str,
    body: String,
}

fn field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| v.get(key)?.as_str().filter(|s| !s.trim().is_empty()))
}

// Identify operation data separately from the ACP envelope. The original
// payload remains untouched, including fields unknown to this client.
fn preview(title: &str, details: &str) -> Preview {
    let Ok(params) = serde_json::from_str::<Value>(details) else {
        return Preview {
            action: "请求权限",
            body: details.into(),
        };
    };
    let call = params.get("toolCall").unwrap_or(&params);
    let payload = call
        .get("rawInput")
        .filter(|v| !v.is_null())
        .or_else(|| call.get("input"));
    let raw = payload.unwrap_or(call);
    let decoded = raw
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let input = decoded.as_ref().unwrap_or(raw);
    let command = field(
        input,
        &[
            "command",
            "CommandLine",
            "commandLine",
            "command_line",
            "cmd",
            "script",
        ],
    )
    .or_else(|| field(call, &["command", "CommandLine"]));
    let name = field(call, &["name", "kind"]).unwrap_or_default();
    let full_title = field(call, &["title"]).unwrap_or(title);
    let path = field(
        input,
        &[
            "path",
            "filePath",
            "file_path",
            "TargetFile",
            "AbsolutePath",
            "grantRoot",
        ],
    )
    .or_else(|| field(&call["locations"][0], &["path"]));
    let cwd = field(
        input,
        &[
            "cwd",
            "Cwd",
            "workingDirectory",
            "working_directory",
            "WorkingDirectory",
        ],
    )
    .or_else(|| field(call, &["cwd", "Cwd"]));
    let reason = field(
        input,
        &[
            "reason",
            "explanation",
            "Description",
            "Justification",
            "justification",
        ],
    )
    .or_else(|| field(call, &["reason", "description"]));
    let (action, primary) =
        if command.is_some() || matches!(name, "run_command" | "execute" | "shell") {
            (
                "请求执行命令",
                command.or_else(|| input.as_str()).unwrap_or(full_title),
            )
        } else if title == "修改文件"
            || matches!(
                name,
                "edit" | "write" | "write_to_file" | "replace_file_content"
            )
        {
            ("请求修改文件", full_title)
        } else {
            ("请求权限", full_title)
        };
    let mut body = primary.to_owned();
    for (label, value) in [("路径", path), ("工作目录", cwd), ("原因", reason)] {
        if let Some(value) = value.filter(|v| *v != primary) {
            body.push_str(&format!("\n{label}  {value}"));
        }
    }
    if let Some(value) = field(input, &["url", "uri", "query", "pattern", "search"])
        && !body.contains(value)
    {
        body.push_str(&format!("\n目标  {value}"));
    }
    Preview { action, body }
}

impl Desk {
    pub(super) fn permission_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let a = self.agents.approval.as_ref().unwrap();
        let id = a.id;
        let original = matches!(a.review, Review::Original);
        let preview = preview(&a.title, &a.details);
        let mut row = h_flex()
            .gap_2()
            .when(a.details.starts_with('{'), |row| {
                row.child(
                    Button::new("approval-details")
                        .small()
                        .ghost()
                        .icon(if original {
                            I::ChevronUp
                        } else {
                            I::ChevronDown
                        })
                        .label(if original {
                            "返回摘要"
                        } else {
                            "原始请求"
                        })
                        .on_click(cx.listener(move |s: &mut Desk, _, _, cx| {
                            if let Some(current) = &mut s.agents.approval
                                && current.id == id
                            {
                                current.review = if original {
                                    Review::Summary
                                } else {
                                    Review::Original
                                };
                                cx.notify();
                            }
                        })),
                )
            })
            .child(div().flex_1());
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
            .child(
                h_flex()
                    .gap_2()
                    .child(icon(I::SquareTerminal, palette().accent, 16.))
                    .child(format!("{} {}", self.agent_name(), preview.action)),
            )
            .child(
                div()
                    .id(if original {
                        "review-original"
                    } else {
                        "review"
                    })
                    .test_support()
                    .w_full()
                    .max_h(px(128.))
                    .overflow_y_scroll()
                    .rounded_md()
                    .bg(rgb(palette().background))
                    .p_2()
                    .font_family(Theme::global(cx).mono_font_family.clone())
                    .text_size(px(13.))
                    .child(if original {
                        a.details.clone()
                    } else {
                        preview.body
                    }),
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

#[cfg(test)]
mod tests {
    use super::preview;
    #[test]
    fn acp_command_uses_full_payload_without_transport_fields() {
        let cmd = "Get-ChildItem -Recurse -File | Select-Object FullName, Length".repeat(4);
        let json = serde_json::json!({
            "sessionId":"private", "toolCall":{"toolCallId":"internal","name":"run_command",
                "title":"abbreviated", "rawInput":{"CommandLine":cmd, "Cwd":"D:\\repo", "Justification":"列出文件"}},
            "options":[{"kind":"allow_once"}]
        });
        let summary = preview("abbreviated", &json.to_string());
        assert_eq!(summary.action, "请求执行命令");
        assert_eq!(
            summary.body,
            format!("{cmd}\n工作目录  D:\\repo\n原因  列出文件")
        );
        assert_eq!(json["toolCall"]["toolCallId"], "internal");
    }
    #[test]
    fn codex_and_acp_fallbacks_preserve_the_review_target() {
        let p = preview(
            "执行命令",
            r#"{"command":"git status","cwd":"/src","reason":"检查改动","threadId":"hidden"}"#,
        );
        assert_eq!(p.body, "git status\n工作目录  /src\n原因  检查改动");
        let p = preview(
            "short",
            r#"{"toolCall":{"title":"full command","kind":"execute","toolCallId":"secret"}}"#,
        );
        assert_eq!(p.body, "full command");
        assert_eq!(
            preview("unknown", "请求无法完整显示，请拒绝。").body,
            "请求无法完整显示，请拒绝。"
        );
    }
}
