//! Options: what they can be, and what `--option` says that they are.
use super::*;
use std::fmt::{self, Display, Formatter};

/// One that has `values` takes one of them. Without, it takes any text, or a list if its default is one.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub values: Option<Vec<String>>,
    pub default: Value,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged, expecting = "expected a string or a list of strings")]
pub enum Value {
    One(String),
    List(Vec<String>),
}

/// What separates the items of a list in `--option`.
const SEPARATORS: [char; 2] = [';', ','];

/// What `when.<option>` calls one without `values` that is not empty.
pub const SET: &str = "set";

impl Value {
    pub fn is_empty(&self) -> bool {
        match self {
            Value::One(text) => text.is_empty(),
            Value::List(items) => items.is_empty(),
        }
    }
}

impl Display for Value {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            Value::One(text) => f.write_str(text),
            Value::List(items) => f.write_str(&items.join(";")),
        }
    }
}

impl Choice {
    /// Whether it is `value`, or not empty if it is `set` and has no `values`.
    pub fn is(&self, now: &Value, value: &str) -> bool {
        match &self.values {
            Some(_) => matches!(now, Value::One(text) if text == value),
            None => !now.is_empty(),
        }
    }

    /// Its `values`, for whatever only an option with some can do. `name` is its own.
    pub fn values(&self, name: &str) -> Result<&[String]> {
        match &self.values {
            Some(values) => Ok(values),
            None => fail!("option `{name}` has no list of `values`"),
        }
    }

    /// Fails if `when.<name>.<value>` could never apply.
    pub fn check_when(&self, name: &str, value: &str) -> Result<()> {
        match &self.values {
            Some(_) => self.check(name, &Value::One(value.into())),
            None if value == SET => Ok(()),
            None => {
                fail!("option `{name}` has no `values`, so there is only `when.{name}.{SET}`, for if it is not empty")
            }
        }
    }

    /// Fails unless option `name`, which this is, can have this value.
    pub fn check(&self, name: &str, value: &Value) -> Result<()> {
        // They would be filled in again later.
        let braces = |text: &str| text.contains(['{', '}']);
        match (&self.values, &self.default, value) {
            (Some(values), _, Value::One(value)) if !values.contains(value) => {
                fail!("option `{name}` has no value `{value}` (it has {})", values.join(", "))
            }
            (Some(_), _, Value::List(_)) => fail!("option `{name}` takes one of its `values`, not a list"),
            (None, Value::One(_), Value::List(_)) => fail!("option `{name}` takes a text, not a list"),
            (None, Value::List(_), Value::One(_)) => fail!("option `{name}` takes a list, such as [\"a\", \"b\"]"),
            (None, _, Value::One(text)) if braces(text) => {
                fail!("option `{name}` cannot be `{text}`, since that has braces")
            }
            (None, _, Value::List(items)) => {
                match items.iter().find(|i| i.is_empty() || braces(i) || i.contains(SEPARATORS)) {
                    Some(item) if item.is_empty() => fail!("option `{name}` cannot have an empty item"),
                    Some(item) => {
                        fail!("option `{name}` cannot have the item `{item}`: no braces, `;` or `,` in those")
                    }
                    None => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    /// What `--option name=text` means.
    pub fn read(&self, name: &str, text: &str) -> Result<Value> {
        let value = match self.default {
            Value::One(_) => Value::One(text.into()),
            Value::List(_) => {
                Value::List(text.split(SEPARATORS).filter(|item| !item.is_empty()).map(String::from).collect())
            }
        };
        self.check(name, &value)?;
        Ok(value)
    }
}
