//! The fields of a reply a policy keeps.

use std::collections::BTreeMap;

use serde_json::Value;

/// The parts of a JSON value to keep, as a rule's `reply: {keep: ...}` names them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeepTree {
    /// The value with everything under it.
    All,
    /// These fields of an object, each cut by its own tree.
    Fields(BTreeMap<String, KeepTree>),
}

impl KeepTree {
    /// `value` cut to what the tree names, or `None` to drop it. [`KeepTree::Fields`] cuts an object to those fields
    /// and an array element by element; it keeps nothing of any other value, having nothing to descend into.
    pub fn filter(&self, value: Value) -> Option<Value> {
        let fields = match self {
            KeepTree::All => return Some(value),
            KeepTree::Fields(fields) => fields,
        };
        match value {
            Value::Object(object) => Some(Value::Object(
                object
                    .into_iter()
                    .filter_map(|(name, value)| {
                        let kept = fields.get(&name)?.filter(value)?;
                        Some((name, kept))
                    })
                    .collect(),
            )),
            Value::Array(elements) => Some(Value::Array(
                elements
                    .into_iter()
                    .filter_map(|element| self.filter(element))
                    .collect(),
            )),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
        }
    }
}

#[cfg(test)]
#[path = "keep_tests.rs"]
mod keep_tests;
