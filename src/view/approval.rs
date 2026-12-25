use super::*;
use crate::{interaction::Review, session_settings::ApprovalMode};
use serde_json::Value;

struct Preview {
    action: &'static str,
    body: String,
    security_warning: Option<String>,
    auto_fallback_reason: Option<String>,
}

fn field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| v.get(key)?.as_str().filter(|s| !s.trim().is_empty()))
}

fn format_warning(value: &Value) -> Option<String> {
    if value.is_null() {
        return None;
    }
    if let Some(text) = value.as_str().filter(|s| !s.trim().is_empty()) {
        return Some(text.trim().chars().take(240).collect());
    }
    if let Some(obj) = value.as_object() {
        for key in [
            "text",
            "message",
            "warning",
            "reason",
            "title",
            "description",
        ] {
            if let Some(text) = obj
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                return Some(text.trim().chars().take(240).collect());
            }
        }
        if !obj.is_empty() {
            return Some(value.to_string().chars().take(240).collect());
        }
    }
    None
}

fn extract_security_warning(params: &Value) -> Option<String> {
    if let Some(w) = params.get("securityWarning").and_then(format_warning) {
        return Some(w);
    }
    params
        .get("options")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|opt| {
            opt.get("_meta")
                .and_then(|m| m.get("agy.security.warning"))
                .and_then(format_warning)
        })
}

fn is_question_payload(params: &Value) -> bool {
    let call = &params["toolCall"];
    params["kind"] == "question"
        || call["toolCallId"]
            .as_str()
            .is_some_and(|id| id.starts_with("interaction_"))
        || params["options"].as_array().is_some_and(|opts| {
            opts.iter()
                .any(|o| o["optionId"] == "__ask_question_skip__")
        })
        || call["rawInput"].get("questions").is_some()
        || call["rawInput"].get("question").is_some()
        || matches!(
            call["name"].as_str(),
            Some("AskUserQuestion" | "ask_user_question" | "ask_user" | "question")
        )
}

fn collect_nonempty_meta_keys(params: &Value) -> Vec<String> {
    let mut keys = Vec::new();
    let mut push_meta = |v: &Value| {
        if let Some(obj) = v.get("_meta").and_then(Value::as_object) {
            for k in obj.keys() {
                if !keys.contains(k) {
                    keys.push(k.clone());
                }
            }
        }
    };
    push_meta(params);
    if let Some(call) = params.get("toolCall") {
        push_meta(call);
    }
    if let Some(opts) = params.get("options").and_then(Value::as_array) {
        for opt in opts {
            push_meta(opt);
        }
    }
    keys
}

fn collect_unknown_extension_keys(params: &Value) -> Vec<String> {
    const ROOT_KNOWN: &[&str] = &[
        "sessionId",
        "toolCall",
        "options",
        "_meta",
        "kind",
        "nonAutoApprovable",
        "securityWarning",
    ];
    const CALL_KNOWN: &[&str] = &[
        "toolCallId",
        "kind",
        "status",
        "title",
        "name",
        "content",
        "locations",
        "rawInput",
        "rawOutput",
        "_meta",
        "sessionUpdate",
    ];
    let mut extra = Vec::new();
    if let Some(obj) = params.as_object() {
        for k in obj.keys() {
            if !ROOT_KNOWN.contains(&k.as_str()) {
                extra.push(k.clone());
            }
        }
    }
    if let Some(call) = params.get("toolCall").and_then(Value::as_object) {
        for (k, v) in call {
            if !CALL_KNOWN.contains(&k.as_str()) {
                extra.push(format!("toolCall.{k}"));
            } else if k == "sessionUpdate" && v != "tool_call" {
                extra.push(format!("toolCall.sessionUpdate={v}"));
            }
        }
    }
    extra
}

fn has_explicit_null_optional(params: &Value) -> bool {
    let has_null = |v: &Value| {
        v.as_object()
            .is_some_and(|obj| obj.values().any(Value::is_null))
    };
    has_null(params)
        || params.get("toolCall").is_some_and(has_null)
        || params
            .get("options")
            .and_then(Value::as_array)
            .is_some_and(|opts| opts.iter().any(has_null))
}

fn has_sensitive_keyword(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    [
        "warn", "security", "danger", "risk", "confirm", "block", "deny",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Returns the human-readable action label when an ACP approval request that reached
/// the desktop reviewer is strictly safe to answer with `AllowOnce` automatically.
///
/// Safety invariants:
/// - Requires a unique `allow_once` option verified by TurnForge (`a.allow == Some(true)`).
/// - Requires full, parseable JSON details (never truncated > 16 KiB).
/// - Never auto-approves questions, elicitations, `nonAutoApprovable`, security warnings,
///   or any `_meta` / unknown extension key carrying warning/security/risk semantics.
/// - Never selects `allow_always`.
pub(crate) fn client_auto_approve_action(a: &crate::interaction::Approval) -> Option<&'static str> {
    if a.allow != Some(true) {
        return None;
    }
    let params = serde_json::from_str::<Value>(&a.details).ok()?;
    if extract_security_warning(&params).is_some()
        || params
            .get("nonAutoApprovable")
            .is_some_and(|v| !v.is_null() && v != false)
        || is_question_payload(&params)
        || params
            .get("kind")
            .is_some_and(|v| !v.is_null() && v != "permission")
    {
        return None;
    }
    if let Some(opts) = params.get("options").and_then(Value::as_array) {
        let allow_once = opts.iter().filter(|o| o["kind"] == "allow_once").count();
        if allow_once != 1 {
            return None;
        }
    }
    if collect_nonempty_meta_keys(&params)
        .iter()
        .any(|k| has_sensitive_keyword(k))
    {
        return None;
    }
    if collect_unknown_extension_keys(&params)
        .iter()
        .any(|k| has_sensitive_keyword(k))
    {
        return None;
    }
    Some(preview(&a.title, &a.details).action)
}

fn auto_fallback_reason(params: &Value, security_warning: Option<&str>) -> Option<String> {
    if let Some(warn) = security_warning {
        return Some(format!("智能体附带安全警告：{warn}"));
    }
    if params
        .get("nonAutoApprovable")
        .is_some_and(|v| !v.is_null() && v != false)
    {
        return Some("智能体标记为高风险/禁止自动审批".into());
    }
    if is_question_payload(params) {
        return Some("提问类交互不会自动通过".into());
    }
    if params
        .get("kind")
        .is_some_and(|v| !v.is_null() && v != "permission")
    {
        return Some(format!("非普通权限类型（kind={}）", params["kind"]));
    }
    if let Some(opts) = params.get("options").and_then(Value::as_array) {
        let allow_once = opts.iter().filter(|o| o["kind"] == "allow_once").count();
        if allow_once == 0 {
            return Some("智能体未提供单次许可选项（allow_once）".into());
        }
        if allow_once > 1 {
            return Some(format!(
                "存在 {allow_once} 个单次许可选项，无法自动唯一匹配"
            ));
        }
    }
    let meta_keys = collect_nonempty_meta_keys(params);
    if !meta_keys.is_empty() {
        return Some(format!(
            "包含额外元数据（_meta: {}），为安全起见转人工核对",
            meta_keys.into_iter().take(4).collect::<Vec<_>>().join(", ")
        ));
    }
    let extra = collect_unknown_extension_keys(params);
    if !extra.is_empty() {
        return Some(format!(
            "包含未识别扩展字段（{}），已转人工核对",
            extra.into_iter().take(4).collect::<Vec<_>>().join(", ")
        ));
    }
    if has_explicit_null_optional(params) {
        return Some("请求包含显式 null 可选字段，当前运行时已转人工核对".into());
    }
    None
}

// Identify operation data separately from the ACP envelope. The original
// payload remains untouched, including fields unknown to this client.
fn preview(title: &str, details: &str) -> Preview {
    let Ok(params) = serde_json::from_str::<Value>(details) else {
        return Preview {
            action: "请求权限",
            body: details.into(),
            security_warning: None,
            auto_fallback_reason: Some("请求详情超出显示上限或无法解析，必须人工核对".into()),
        };
    };
    let security_warning = extract_security_warning(&params);
    let fallback = auto_fallback_reason(&params, security_warning.as_deref());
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
    Preview {
        action,
        body,
        security_warning,
        auto_fallback_reason: fallback,
    }
}

impl Desk {
    fn respond_approval(
        &mut self,
        id: Uuid,
        approve: bool,
        enable_session_auto: bool,
        cx: &mut Context<Self>,
    ) {
        if self.agents.approval.as_ref().is_some_and(|a| a.id == id)
            && let Some(a) = self.agents.approval.take()
        {
            if enable_session_auto && approve && !self.native() {
                let mode = if self.settings_key(cx).is_some() {
                    ApprovalMode::Remember
                } else {
                    ApprovalMode::Temporary
                };
                self.set_approval_mode(mode, cx);
            }
            if let Some(active) = self.data.background.clone() {
                self.answer_background(active, id, crate::worker::Answer::Permission(approve), cx);
            } else {
                let _ = a.respond.send(if approve { a.allow } else { a.deny });
            }
            self.apply_progress(cx);
            cx.notify();
        }
    }

    pub(super) fn permission_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let a = self.agents.approval.as_ref().unwrap();
        let id = a.id;
        let original = matches!(a.review, Review::Original);
        let preview = preview(&a.title, &a.details);
        let auto_enabled = !self.native() && self.auto_once(cx);
        let can_enable_auto = !self.native() && !auto_enabled && a.allow.is_some();
        let mut row = h_flex()
            .flex_wrap()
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
                s.respond_approval(id, approve, false, cx);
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
        if can_enable_auto {
            row = row.child(
                Button::new("grant-and-auto")
                    .small()
                    .primary()
                    .disabled(self.cancelling)
                    .label("允许并开启本会话自动")
                    .tooltip(
                        "允许本次执行，并将本会话切换为“自动单次”（从下一轮或后续普通请求生效）",
                    )
                    .on_click(cx.listener(move |s: &mut Desk, _, _, cx| {
                        s.respond_approval(id, true, true, cx);
                    })),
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
            .when_some(preview.security_warning.as_ref(), |el, warning| {
                el.child(
                    div()
                        .rounded_md()
                        .bg(rgb(palette().background))
                        .border_1()
                        .border_color(rgb(palette().danger))
                        .px_2()
                        .py_1()
                        .text_size(px(12.))
                        .text_color(rgb(palette().danger))
                        .child(format!("安全警告 · {warning}")),
                )
            })
            .when(auto_enabled && preview.security_warning.is_none(), |el| {
                let note = preview
                    .auto_fallback_reason
                    .clone()
                    .unwrap_or_else(|| "当前请求未满足自动放行条件，已转人工核对".into());
                el.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(palette().accent))
                        .child(format!("已开启自动单次 · 未自动放行原因：{note}")),
                )
            })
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
        assert!(summary.security_warning.is_none());
        assert!(summary.auto_fallback_reason.is_none());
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

    #[test]
    fn surfaces_security_warning_and_auto_fallback_reasons() {
        let warned = serde_json::json!({
            "toolCall": {"toolCallId": "c1", "name": "run_command", "title": "rm -rf"},
            "options": [
                {"optionId": "allow", "kind": "allow_once", "_meta": {"agy.security.warning": {"text": "破坏性命令需人工确认"}}}
            ]
        });
        let p = preview("rm", &warned.to_string());
        assert_eq!(p.security_warning.as_deref(), Some("破坏性命令需人工确认"));
        assert!(
            p.auto_fallback_reason
                .as_deref()
                .is_some_and(|r| r.contains("破坏性命令"))
        );

        let meta_req = serde_json::json!({
            "toolCall": {"toolCallId": "c2", "name": "edit", "_meta": {"customFlag": true}},
            "options": [{"optionId": "allow", "kind": "allow_once"}]
        });
        let p = preview("edit", &meta_req.to_string());
        assert!(
            p.auto_fallback_reason
                .as_deref()
                .is_some_and(|r| r.contains("customFlag"))
        );

        let null_req = serde_json::json!({
            "toolCall": {"toolCallId": "c3", "name": "read", "rawOutput": null},
            "options": [{"optionId": "allow", "kind": "allow_once"}]
        });
        let p = preview("read", &null_req.to_string());
        assert!(
            p.auto_fallback_reason
                .as_deref()
                .is_some_and(|r| r.contains("null"))
        );
    }

    #[test]
    fn client_auto_approve_allows_safe_acp_quirks_and_blocks_risks() {
        use crate::interaction::Approval;
        use serde_json::Value;
        let mk = |details: Value, allow: Option<bool>| Approval {
            id: uuid::Uuid::new_v4(),
            title: "run_command".into(),
            details: details.to_string(),
            review: Default::default(),
            allow,
            deny: Some(false),
            respond: Default::default(),
        };

        // Harmless Antigravity quirks (explicit null optional fields, sessionUpdate, benign _meta)
        // are safely auto-approved when TurnForge confirmed a unique allow_once option.
        let benign = mk(
            serde_json::json!({
                "sessionId": "s1",
                "toolCall": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "c1",
                    "name": "run_command",
                    "title": "cargo test",
                    "rawInput": {"CommandLine": "cargo test"},
                    "rawOutput": null,
                    "_meta": {"traceId": "t-1"}
                },
                "options": [
                    {"optionId": "always", "kind": "allow_always"},
                    {"optionId": "once", "kind": "allow_once"},
                    {"optionId": "no", "kind": "reject_once"}
                ]
            }),
            Some(true),
        );
        assert_eq!(
            super::client_auto_approve_action(&benign),
            Some("请求执行命令")
        );

        // Any security warning, sensitive _meta, unknown warning field, nonAutoApprovable,
        // question payload, ambiguous allow_once, or truncated payload MUST require manual review.
        let blocked_cases = [
            mk(
                serde_json::json!({
                    "toolCall": {"toolCallId": "c2", "name": "run_command"},
                    "options": [{"optionId": "once", "kind": "allow_once", "_meta": {"agy.security.warning": {"text": "dangerous"}}}]
                }),
                Some(true),
            ),
            mk(
                serde_json::json!({
                    "securityWarning": "needs review",
                    "toolCall": {"toolCallId": "c3", "name": "run_command"},
                    "options": [{"optionId": "once", "kind": "allow_once"}]
                }),
                Some(true),
            ),
            mk(
                serde_json::json!({
                    "nonAutoApprovable": true,
                    "toolCall": {"toolCallId": "c4", "name": "run_command"},
                    "options": [{"optionId": "once", "kind": "allow_once"}]
                }),
                Some(true),
            ),
            mk(
                serde_json::json!({
                    "toolCall": {"toolCallId": "c5", "name": "run_command", "providerWarning": "check"},
                    "options": [{"optionId": "once", "kind": "allow_once"}]
                }),
                Some(true),
            ),
            mk(
                serde_json::json!({
                    "kind": "question",
                    "toolCall": {"toolCallId": "interaction_1", "name": "AskUserQuestion"},
                    "options": [{"optionId": "once", "kind": "allow_once"}]
                }),
                Some(true),
            ),
            mk(
                serde_json::json!({
                    "toolCall": {"toolCallId": "c6", "name": "run_command"},
                    "options": [
                        {"optionId": "once1", "kind": "allow_once"},
                        {"optionId": "once2", "kind": "allow_once"}
                    ]
                }),
                Some(true),
            ),
            mk(
                serde_json::json!({
                    "toolCall": {"toolCallId": "c7", "name": "run_command"},
                    "options": [{"optionId": "once", "kind": "allow_once"}]
                }),
                None,
            ),
        ];
        for (i, case) in blocked_cases.iter().enumerate() {
            assert!(
                super::client_auto_approve_action(case).is_none(),
                "blocked case {i} must not auto-approve"
            );
        }
    }
}
