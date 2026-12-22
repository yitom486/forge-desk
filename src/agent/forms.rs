//! Presentation limits and one-shot desktop answers. TurnForge owns request routing.
use super::Feed;
use crate::interaction::{Answers, Approval, Field, Form, Kind, Question};
use tokio::sync::oneshot;
use turnforge::native::{
    Decision, ElicitationMode, ElicitationPropertySchema as Property, ElicitationSchema,
    Interaction, codex,
    stdio::{self, FormAnswer},
};

#[derive(Default)]
pub enum DecisionPort {
    Local(oneshot::Sender<Decision>),
    #[default]
    Remote,
}
impl DecisionPort {
    pub fn is_closed(&self) -> bool {
        matches!(self,Self::Local(s) if s.is_closed())
    }
    pub fn send(self, answer: Option<bool>) -> Result<(), ()> {
        let Self::Local(sender) = self else {
            return Err(());
        };
        sender
            .send(match answer {
                Some(true) => Decision::AllowOnce,
                Some(false) => Decision::RejectOnce,
                None => Decision::Cancel,
            })
            .map_err(|_| ())
    }
}

#[derive(Default)]
pub enum AnswerPort {
    #[default]
    Remote,
    Questions(oneshot::Sender<codex::Answers>),
    Form(oneshot::Sender<FormAnswer>),
}
impl AnswerPort {
    pub fn is_closed(&self) -> bool {
        match self {
            Self::Remote => false,
            Self::Questions(s) => s.is_closed(),
            Self::Form(s) => s.is_closed(),
        }
    }
    pub fn send(self, answer: Option<Answers>) -> Result<(), ()> {
        match self {
            Self::Remote => Err(()),
            Self::Questions(s) => s
                .send(
                    answer
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|(id, field)| match field {
                            Field::String(v) => Some((id, vec![v])),
                            _ => None,
                        })
                        .collect(),
                )
                .map_err(|_| ()),
            Self::Form(s) => s
                .send(match answer {
                    Some(v) => FormAnswer::Submit(
                        v.into_iter()
                            .map(|(id, value)| (id, value.into()))
                            .collect(),
                    ),
                    None => FormAnswer::Decline,
                })
                .map_err(|_| ()),
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) enum Card {
    Approval(Approval),
    Form(Form),
}
impl Card {
    pub(crate) fn id(&self) -> uuid::Uuid {
        match self {
            Self::Approval(a) => a.id,
            Self::Form(f) => f.id,
        }
    }

    pub fn closed(&self) -> bool {
        match self {
            Self::Approval(a) => a.respond.is_closed(),
            Self::Form(f) => f.reply.is_closed(),
        }
    }
}
pub(super) fn present(feed: &Feed, request: Interaction) {
    let id = uuid::Uuid::new_v4();
    let (message, fields, reply) = match request {
        Interaction::Approval {
            title,
            details,
            can_allow,
            can_reject,
            reply,
        } => {
            feed.card(Card::Approval(Approval {
                id,
                title: match title.as_str() {
                    "" => "未命名工具".into(),
                    "commandExecution" => "执行命令".into(),
                    "fileChange" => "修改文件".into(),
                    _ => title,
                },
                allow: (can_allow && details.is_some()).then_some(true),
                deny: can_reject.then_some(false),
                details: details.unwrap_or_else(|| "请求无法完整显示，请拒绝。".into()),
                review: Default::default(),
                respond: DecisionPort::Local(reply),
            }));
            return;
        }
        Interaction::Questions(req, reply) => (
            "Codex 请求补充信息".into(),
            questions(req),
            AnswerPort::Questions(reply),
        ),
        Interaction::AcpForm(req, reply) => {
            let ElicitationMode::Form(f) = req.mode else {
                return;
            };
            (
                req.message,
                fields(f.requested_schema),
                AnswerPort::Form(reply),
            )
        }
        Interaction::McpForm(req, reply) | Interaction::OpenAiForm(req, reply) => (
            format!("MCP · {} · {}", req.server_name, req.message),
            fields(req.requested_schema),
            AnswerPort::Form(reply),
        ),
    };
    let Some(fields) = fields else { return };
    if fields.len() > 32
        || message.len() > 4096
        || fields.iter().any(|f| {
            f.label.len() > 4096
                || f.choices.len() > 128
                || f.choices.iter().any(|(s, _)| s.len() > 1024)
        })
    {
        feed.update(|p| p.status = "表单超出显示限制，已拒绝".into());
        let _ = reply.send(None);
        return;
    }
    feed.card(Card::Form(Form {
        id,
        message,
        fields,
        reply,
    }));
}

impl From<Field> for stdio::Field {
    fn from(value: Field) -> Self {
        match value {
            Field::String(s) => Self::String(s),
            Field::Integer(n) => Self::Integer(n),
            Field::Number(n) => Self::Number(n),
            Field::Boolean(b) => Self::Boolean(b),
            Field::StringArray(a) => Self::StringArray(a),
        }
    }
}
fn questions(req: codex::UserInput) -> Option<Vec<Question>> {
    let fields = req
        .questions
        .into_iter()
        .map(|q| {
            let choices = q
                .options
                .unwrap_or_default()
                .into_iter()
                .map(|c| (format!("{} · {}", c.label, c.description), c.label))
                .collect::<Vec<_>>();
            Question {
                id: q.id,
                label: format!("{} · {}", q.header, q.question),
                required: true,
                secret: q.is_secret,
                custom: q.is_other || choices.is_empty(),
                choices,
                kind: Kind::Text,
            }
        })
        .collect();
    Some(fields)
}

fn fields(schema: ElicitationSchema) -> Option<Vec<Question>> {
    let required = schema.required.unwrap_or_default();
    let mut fields = vec![];
    for (id, p) in schema.properties {
        let mut choices = vec![];
        let (kind, title, description) = match p {
            Property::String(s) => {
                choices.extend(
                    s.enum_values
                        .unwrap_or_default()
                        .into_iter()
                        .map(|v| (v.clone(), v)),
                );
                choices.extend(
                    s.one_of
                        .unwrap_or_default()
                        .into_iter()
                        .map(|v| (v.title, v.value)),
                );
                (Kind::Text, s.title, s.description)
            }
            Property::Boolean(b) => {
                choices = vec![("是".into(), "true".into()), ("否".into(), "false".into())];
                (Kind::Boolean, b.title, b.description)
            }
            Property::Number(n) => (Kind::Number, n.title, n.description),
            Property::Integer(n) => (Kind::Integer, n.title, n.description),
            Property::Array(a) => (Kind::List, a.title, a.description),
            _ => return None,
        };
        let mut label = title.unwrap_or_else(|| id.clone());
        if let Some(d) = description {
            label.push_str(&format!(" · {d}"))
        }
        label.push_str(match kind {
            Kind::Integer => "（整数）",
            Kind::Number => "（数字）",
            Kind::List => "（英文逗号分隔）",
            _ => "",
        });
        fields.push(Question {
            required: required.contains(&id),
            id,
            label,
            secret: false,
            kind,
            custom: choices.is_empty(),
            choices,
        });
    }
    Some(fields)
}
