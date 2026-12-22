//! Desktop display data and one-shot answers. No SDK types cross this boundary.
use crate::agent::{AnswerPort, DecisionPort};
use std::collections::BTreeMap;
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Field {
    String(String),
    Integer(i64),
    Number(f64),
    Boolean(bool),
    StringArray(Vec<String>),
}

pub type Answers = BTreeMap<String, Field>;
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Form {
    pub message: String,
    pub fields: Vec<Question>,
    #[serde(skip)]
    pub reply: AnswerPort,
    pub id: uuid::Uuid,
}
#[derive(serde::Serialize, serde::Deserialize)]
pub enum Kind {
    Text,
    Boolean,
    Integer,
    Number,
    List,
}
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Question {
    pub id: String,
    pub label: String,
    pub required: bool,
    pub secret: bool,
    pub choices: Vec<(String, String)>,
    pub custom: bool,
    pub kind: Kind,
}
impl Question {
    pub fn value(&self, text: String) -> Result<Option<Field>, String> {
        if text.trim().is_empty() && !self.required {
            return Ok(None);
        }
        if text.trim().is_empty() || text.len() > 16384 {
            return Err("请填写必填项，单项最多 16 KiB".into());
        }
        if !self.custom && !self.choices.iter().any(|(_, v)| v == &text) {
            return Err("请选择列出的选项".into());
        }
        Ok(Some(match self.kind {
            Kind::Text => Field::String(text),
            Kind::Integer => Field::Integer(text.parse().map_err(|_| "请输入整数")?),
            Kind::Number => Field::Number(
                text.parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .ok_or("请输入有效数字")?,
            ),
            Kind::Boolean => Field::Boolean(text.parse().map_err(|_| "请选择是或否")?),
            Kind::List => {
                Field::StringArray(text.split(',').map(|s| s.trim().to_owned()).collect())
            }
        }))
    }
}

pub use turnforge::native::Setting as Choice;
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Model,
    Thinking,
    Mode,
    Other,
}
pub struct Group {
    pub role: Role,
    pub label: String,
    pub values: Vec<(String, Choice, bool)>,
}
#[derive(Default)]
pub struct Controls {
    pub groups: Vec<Group>,
    pub commands: Vec<(String, String)>,
}

#[derive(Default)]
pub(crate) enum Review {
    #[default]
    Summary,
    Original,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Approval {
    pub id: uuid::Uuid,
    pub title: String,
    pub details: String,
    #[serde(skip)]
    pub(crate) review: Review,
    pub allow: Option<bool>,
    pub deny: Option<bool>,
    #[serde(skip)]
    pub respond: DecisionPort,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Model {
    pub model: String,
    pub display_name: String,
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forms_validate_typed_inputs_before_replying() {
        let mut q = Question {
            id: "x".into(),
            label: "x".into(),
            required: false,
            secret: false,
            choices: vec![],
            custom: true,
            kind: Kind::Number,
        };
        assert_eq!(q.value("".into()).unwrap(), None);
        assert!(q.value("NaN".into()).is_err());
        assert_eq!(q.value("1.25".into()).unwrap(), Some(Field::Number(1.25)));
        q.kind = Kind::List;
        assert_eq!(
            q.value("a, b".into()).unwrap(),
            Some(Field::StringArray(vec!["a".into(), "b".into()]))
        );
        q.kind = Kind::Text;
        q.custom = false;
        q.choices.push(("显示名".into(), "id".into()));
        assert!(q.value("显示名".into()).is_err());
        assert_eq!(
            q.value("id".into()).unwrap(),
            Some(Field::String("id".into()))
        );
    }
}
