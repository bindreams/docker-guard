//! A policy file's text as a YAML value.

use std::collections::HashSet;
use std::fmt;

use serde::Deserialize;
use serde::de::value::{EnumAccessDeserializer, MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{DeserializeSeed, Deserializer, EnumAccess, Error, MapAccess, SeqAccess, VariantAccess, Visitor};
use yaml_serde::Value;

/// Reads the one document `text` holds, with or without a byte-order mark.
pub(super) fn read(text: &str) -> Result<Value, yaml_serde::Error> {
    // With the mark left in, the reader can report a second document.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // The reader reports two equal keys at the start of their mapping; this pass stops at the second key.
    Anything.deserialize(yaml_serde::Deserializer::from_str(text))?;
    yaml_serde::from_str(text)
}

/// Passes over any value, and fails at a key that one mapping holds twice.
struct Anything;

impl<'de> DeserializeSeed<'de> for Anything {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Anything {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("any YAML value")
    }

    /// An empty text.
    fn visit_none<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut elements: A) -> Result<(), A::Error> {
        while elements.next_element_seed(Anything)?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<(), A::Error> {
        let mut seen = HashSet::new();
        while entries.next_key_seed(Key(&mut seen))?.is_some() {
            entries.next_value_seed(Anything)?;
        }
        Ok(())
    }

    /// A tagged value.
    fn visit_enum<A: EnumAccess<'de>>(self, tagged: A) -> Result<(), A::Error> {
        let (_, value) = tagged.variant::<String>()?;
        value.newtype_variant_seed(Anything)
    }
}

/// A key of the mapping whose keys so far are these. The position of an error is that of the value whose visitor
/// returned it, so each visitor below does the comparison itself.
struct Key<'a>(&'a mut HashSet<Value>);

impl Key<'_> {
    fn add<E: Error>(self, key: Value) -> Result<(), E> {
        let message = match &key {
            Value::String(name) => format!("the key {name:?} is there twice"),
            _ => "a key is there twice".to_owned(),
        };
        if !self.0.insert(key) {
            return Err(E::custom(message));
        }
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for Key<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Key<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        Anything.expecting(formatter)
    }

    fn visit_unit<E: Error>(self) -> Result<(), E> {
        self.add(Value::Null)
    }

    fn visit_bool<E: Error>(self, key: bool) -> Result<(), E> {
        self.add(key.into())
    }

    fn visit_i64<E: Error>(self, key: i64) -> Result<(), E> {
        self.add(key.into())
    }

    fn visit_u64<E: Error>(self, key: u64) -> Result<(), E> {
        self.add(key.into())
    }

    fn visit_f64<E: Error>(self, key: f64) -> Result<(), E> {
        self.add(key.into())
    }

    fn visit_str<E: Error>(self, key: &str) -> Result<(), E> {
        self.add(key.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, elements: A) -> Result<(), A::Error> {
        let key = Value::deserialize(SeqAccessDeserializer::new(elements))?;
        self.add(key)
    }

    fn visit_map<A: MapAccess<'de>>(self, entries: A) -> Result<(), A::Error> {
        let key = Value::deserialize(MapAccessDeserializer::new(entries))?;
        self.add(key)
    }

    fn visit_enum<A: EnumAccess<'de>>(self, tagged: A) -> Result<(), A::Error> {
        let key = Value::deserialize(EnumAccessDeserializer::new(tagged))?;
        self.add(key)
    }
}
