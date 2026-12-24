//! A JSON document, read strictly: Docker decodes it with Go's `encoding/json`, which matches a key to a field
//! without regard to case and keeps the last of two.

use std::collections::HashMap;
use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use crate::with_causes;

/// How many arrays and objects may be inside one another, the outermost included.
const MAX_DEPTH: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum JsonError {
    #[error("not UTF-8")]
    NotUtf8,
    #[error("not valid JSON")]
    Syntax(#[source] serde_json::Error),
    #[error("keys {first:?} and {second:?} are equal when case is ignored")]
    EqualKeys { first: String, second: String },
    #[error("nested deeper than {MAX_DEPTH}")]
    TooDeep,
}

impl JsonError {
    /// For the log: holds nothing from the document.
    pub(crate) fn for_log(&self) -> String {
        match self {
            // The message quotes two of its keys.
            JsonError::EqualKeys { .. } => "two keys are equal when case is ignored".to_owned(),
            JsonError::NotUtf8 | JsonError::Syntax(_) | JsonError::TooDeep => with_causes(self),
        }
    }
}

/// Reads one document. Refuses an object with two keys that [`go_fold`] makes equal, and arrays and objects
/// nested more than 64 deep.
///
/// The key rule holds for every object, because nothing here knows which ones Docker reads into a map: it would keep
/// both of the labels `Team` and `team`, and this refuses them.
pub fn parse_json(bytes: &[u8]) -> Result<Value, JsonError> {
    let text = std::str::from_utf8(bytes).map_err(|_| JsonError::NotUtf8)?;
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let mut refusal = None;
    let seed = Strict {
        depth: 0,
        refusal: &mut refusal,
    };
    seed.deserialize(&mut deserializer)
        .and_then(|document| deserializer.end().map(|()| document))
        .map_err(|error| refusal.unwrap_or(JsonError::Syntax(error)))
}

/// Folds a key as Go does when it matches it to one of Docker's field names, which are ASCII: ASCII case, and the
/// two other characters Go folds into ASCII letters.
pub fn go_fold(key: &str) -> String {
    key.chars()
        .map(|c| match c {
            '\u{212a}' => 'k',
            '\u{17f}' => 's',
            c => c.to_ascii_lowercase(),
        })
        .collect()
}

/// Reads one value that `depth` arrays and objects enclose.
struct Strict<'a> {
    depth: usize,
    /// Why the document was refused, if not for its syntax: serde's own error carries only text.
    refusal: &'a mut Option<JsonError>,
}

impl Strict<'_> {
    fn refuse<E: Error>(&mut self, refusal: JsonError) -> E {
        let error = E::custom(&refusal);
        *self.refusal = Some(refusal);
        error
    }

    /// Refuses the array or object about to be read if it is one too many.
    fn enter<E: Error>(&mut self) -> Result<(), E> {
        if self.depth == MAX_DEPTH {
            return Err(self.refuse(JsonError::TooDeep));
        }
        Ok(())
    }

    /// The reader of a value inside the array or object this one reads.
    fn inner(&mut self) -> Strict<'_> {
        Strict {
            depth: self.depth + 1,
            refusal: self.refusal,
        }
    }
}

impl<'de> DeserializeSeed<'de> for Strict<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Strict<'_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        // serde_json reads `-0` as a float. Go holds it as an integer, and refuses `-0.0` for an integer field.
        if value == 0.0 && value.is_sign_negative() {
            return Ok(0.into());
        }
        Ok(value.into())
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut elements: A) -> Result<Value, A::Error> {
        self.enter()?;
        let mut array = Vec::new();
        while let Some(element) = elements.next_element_seed(self.inner())? {
            array.push(element);
        }
        Ok(Value::Array(array))
    }

    fn visit_map<A: MapAccess<'de>>(mut self, mut entries: A) -> Result<Value, A::Error> {
        self.enter()?;
        let mut spellings = HashMap::new();
        let mut object = Map::new();
        while let Some(key) = entries.next_key::<String>()? {
            if let Some(first) = spellings.insert(go_fold(&key), key.clone()) {
                return Err(self.refuse(JsonError::EqualKeys { first, second: key }));
            }
            let value = entries.next_value_seed(self.inner())?;
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    }
}

#[cfg(test)]
#[path = "body_tests.rs"]
mod body_tests;
