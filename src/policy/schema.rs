//! A JSON Schema of a policy file. `jsonschema` ignores a keyword it does not know and leaves an object open unless
//! told otherwise, so a typo or an omission would loosen a rule: the schema is read here before it is compiled.

use std::collections::{HashMap, HashSet};

use jsonschema::paths::Location;
use jsonschema::{Draft, PatternOptions, PatternSyntax, ValidationError, Validator};
use percent_encoding::percent_decode_str;
use regex_syntax::hir::Look;
use serde_json::Value;

use crate::request::go_fold;

/// The keywords that restrict one kind of value and pass every other.
const OF_ONE_KIND: [&str; 14] = [
    "properties",
    "required",
    "additionalProperties",
    "propertyNames",
    "items",
    "prefixItems",
    "minItems",
    "maxItems",
    "uniqueItems",
    "minLength",
    "maxLength",
    "pattern",
    "minimum",
    "maximum",
];

/// Why a schema does not load. `at` is the JSON pointer of the schema object at fault.
#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    #[error("`#{at}`: not a schema, which is an object, `true` or `false`")]
    NotASchema { at: Location },
    #[error("`#{at}`: keyword `{keyword}` is not supported")]
    UnknownKeyword { at: Location, keyword: String },
    #[error("`#{at}`: `x-match` is not built")]
    NotBuilt { at: Location },
    #[error("`#{at}`: an object is left open: state `additionalProperties`")]
    OpenObject { at: Location },
    #[error("`#{at}`: an array is left open: state `items`")]
    OpenArray { at: Location },
    /// [`Schema::check`] would refuse every document that uses either.
    #[error("`#{at}`: {second:?} differs only in case from {first:?}, written elsewhere in the schema")]
    TwoSpellings {
        at: Location,
        first: String,
        second: String,
    },
    /// `items` says nothing about a string, so `{items: ...}` alone accepts any.
    #[error("`#{at}`: `{keyword}` restricts one kind of value only: state `type`, `const` or `enum`")]
    UntypedKeyword { at: Location, keyword: &'static str },
    #[error("`#{at}`: pattern {pattern:?} is not anchored at both ends; write `^...$`")]
    UnanchoredPattern { at: Location, pattern: String },
    #[error("`#{at}`: unsupported pattern")]
    UnsupportedPattern {
        at: Location,
        source: Box<regex_syntax::Error>,
    },
    #[error("`#{at}`: `$ref` {reference:?} does not point to a schema inside this one")]
    Ref { at: Location, reference: String },
    /// `jsonschema` takes such a cycle as `true`.
    #[error("`#{at}`: `$ref` {reference:?} leads back here without stepping into the document")]
    RefCycle { at: Location, reference: String },
    /// What `jsonschema` refuses in a schema that passed the checks above.
    #[error("`#{}`: not a valid schema", .0.instance_path())]
    Validator(#[source] Box<ValidationError<'static>>),
}

/// Why a document does not satisfy a [`Schema`]. It holds none of the document's values.
#[derive(Debug, thiserror::Error)]
pub enum DocumentMiss {
    /// The JSON pointers of the refused place in the document and of the keyword in the schema that refused it. The
    /// validator's own error holds the refused value, so it is not kept.
    #[error("does not satisfy the schema at `#{schema}`")]
    Schema { document: Location, schema: Location },
    /// Go would read `key` as `declared`.
    #[error("key {key:?} differs only in case from {declared:?}")]
    CaseVariant { key: String, declared: String },
}

/// A compiled schema, in the subset of JSON Schema 2020-12 a policy may use. Two are equal when the documents they
/// were compiled from are.
#[derive(Clone, Debug)]
pub struct Schema {
    source: Value,
    validator: Validator,
    /// Every name under a `properties` or a `required`, by its [`go_fold`].
    declared: HashMap<String, String>,
}

impl PartialEq for Schema {
    fn eq(&self, other: &Schema) -> bool {
        self.source == other.source
    }
}

impl Eq for Schema {}

impl Schema {
    pub fn compile(schema: &Value) -> Result<Schema, SchemaError> {
        let mut walk = Walk::default();
        walk.schema(Location::new(), schema)?;
        let validator = jsonschema::options()
            .with_draft(Draft::Draft202012)
            .with_pattern_options(PatternOptions::regex().syntax(PatternSyntax::Engine))
            .build(schema)
            .map_err(|error| SchemaError::Validator(Box::new(error)))?;
        walk.check_refs()?;
        walk.check_cycles()?;
        Ok(Schema {
            source: schema.clone(),
            validator,
            declared: walk.declared,
        })
    }

    /// Refuses a document that does not satisfy the schema, or that has a key, at any depth, which differs only in
    /// case from a name the schema declares anywhere.
    pub fn check(&self, document: &Value) -> Result<(), DocumentMiss> {
        self.check_keys(document)?;
        self.validator.validate(document).map_err(|error| DocumentMiss::Schema {
            document: error.instance_path().clone(),
            schema: error.schema_path().clone(),
        })
    }

    fn check_keys(&self, value: &Value) -> Result<(), DocumentMiss> {
        match value {
            Value::Array(elements) => elements.iter().try_for_each(|element| self.check_keys(element)),
            Value::Object(entries) => entries.iter().try_for_each(|(key, value)| {
                if let Some(declared) = self.declared.get(&go_fold(key)).filter(|&declared| declared != key) {
                    return Err(DocumentMiss::CaseVariant {
                        key: key.clone(),
                        declared: declared.clone(),
                    });
                }
                self.check_keys(value)
            }),
            _ => Ok(()),
        }
    }
}

/// What reading a schema finds.
#[derive(Default)]
struct Walk {
    declared: HashMap<String, String>,
    /// The pointer of every place that was read as a schema.
    schemas: HashSet<String>,
    /// The pointer of each schema directly under a `propertyNames`: what it judges is always a string.
    keys: HashSet<String>,
    /// Each `$ref`, with the pointer of the schema object that holds it.
    refs: Vec<(Location, String)>,
    /// From a schema object to those it applies to the very value it judges: through `allOf`, `anyOf`, `oneOf`,
    /// `not` and `$ref`. All by pointer.
    same_value: HashMap<String, Vec<String>>,
}

impl Walk {
    /// Takes a name the schema object at `at` writes out, and refuses a second spelling of one.
    fn declare(&mut self, at: &Location, name: &str) -> Result<(), SchemaError> {
        let first = self.declared.entry(go_fold(name)).or_insert_with(|| name.to_owned());
        if first != name {
            return Err(SchemaError::TwoSpellings {
                at: at.clone(),
                first: first.clone(),
                second: name.to_owned(),
            });
        }
        Ok(())
    }

    /// Reads the schema at `at` and those inside it. A keyword whose value has the wrong kind is left to
    /// `jsonschema`, which refuses it.
    fn schema(&mut self, at: Location, schema: &Value) -> Result<(), SchemaError> {
        self.schemas.insert(at.as_str().to_owned());
        let keywords = match schema {
            Value::Bool(_) => return Ok(()),
            Value::Object(keywords) => keywords,
            _ => return Err(SchemaError::NotASchema { at }),
        };
        for (keyword, value) in keywords {
            match keyword.as_str() {
                "properties" | "$defs" => {
                    for (name, inner) in value.as_object().into_iter().flatten() {
                        if keyword == "properties" {
                            self.declare(&at, name)?;
                        }
                        self.schema(at.join(keyword.as_str()).join(name.as_str()), inner)?;
                    }
                }
                "additionalProperties" | "items" => {
                    self.schema(at.join(keyword.as_str()), value)?;
                }
                "propertyNames" => {
                    let inner_at = at.join(keyword.as_str());
                    self.keys.insert(inner_at.as_str().to_owned());
                    self.schema(inner_at, value)?;
                }
                "prefixItems" => {
                    for (index, inner) in value.as_array().into_iter().flatten().enumerate() {
                        self.schema(at.join(keyword.as_str()).join(index), inner)?;
                    }
                }
                "not" => self.schema_of_same_value(&at, at.join(keyword.as_str()), value)?,
                "allOf" | "anyOf" | "oneOf" => {
                    for (index, inner) in value.as_array().into_iter().flatten().enumerate() {
                        self.schema_of_same_value(&at, at.join(keyword.as_str()).join(index), inner)?;
                    }
                }
                "required" => {
                    for name in value.as_array().into_iter().flatten().filter_map(Value::as_str) {
                        self.declare(&at, name)?;
                    }
                }
                "pattern" => {
                    if let Some(pattern) = value.as_str() {
                        check_anchored(&at, pattern)?;
                    }
                }
                "$ref" => {
                    if let Some(reference) = value.as_str() {
                        if !reference.starts_with('#') {
                            let reference = reference.to_owned();
                            return Err(SchemaError::Ref { at, reference });
                        }
                        self.refs.push((at.clone(), reference.to_owned()));
                    }
                }
                "type" | "const" | "enum" | "minItems" | "maxItems" | "uniqueItems" | "minLength" | "maxLength"
                | "minimum" | "maximum" | "title" | "description" | "$comment" => {}
                "x-match" => return Err(SchemaError::NotBuilt { at }),
                _ => {
                    let keyword = keyword.clone();
                    return Err(SchemaError::UnknownKeyword { at, keyword });
                }
            }
        }
        let has = |keyword| keywords.contains_key(keyword);
        if !(has("type") || has("const") || has("enum") || self.keys.contains(at.as_str()))
            && let Some(keyword) = OF_ONE_KIND.into_iter().find(|&keyword| has(keyword))
        {
            return Err(SchemaError::UntypedKeyword { at, keyword });
        }
        // Whether `type` lets a value of `kind` through with its contents unsaid: `const` and `enum` write them out.
        let admits = |kind: &str| {
            let of_kind = match keywords.get("type") {
                Some(Value::Array(kinds)) => kinds.iter().any(|one| *one == kind),
                Some(one) => *one == kind,
                None => false,
            };
            of_kind && !has("const") && !has("enum")
        };
        if (has("properties") || has("required") || admits("object")) && !has("additionalProperties") {
            return Err(SchemaError::OpenObject { at });
        }
        if (has("prefixItems") || admits("array")) && !has("items") {
            return Err(SchemaError::OpenArray { at });
        }
        Ok(())
    }

    /// Reads the schema at `at`, which the one at `from` applies to the same value.
    fn schema_of_same_value(&mut self, from: &Location, at: Location, schema: &Value) -> Result<(), SchemaError> {
        let targets = self.same_value.entry(from.as_str().to_owned()).or_default();
        targets.push(at.as_str().to_owned());
        self.schema(at, schema)
    }

    /// Refuses a `$ref` to a place that was not read as a schema: `jsonschema` would take it for one, unchecked.
    fn check_refs(&mut self) -> Result<(), SchemaError> {
        for (at, reference) in &self.refs {
            // Read as `jsonschema` reads it: the fragment, percent-decoded, is a JSON pointer.
            let pointer = percent_decode_str(&reference[1..]).decode_utf8();
            let Some(pointer) = pointer.ok().filter(|pointer| self.schemas.contains(&**pointer)) else {
                return Err(SchemaError::Ref {
                    at: at.clone(),
                    reference: reference.clone(),
                });
            };
            let targets = self.same_value.entry(at.as_str().to_owned()).or_default();
            targets.push(pointer.into_owned());
        }
        Ok(())
    }

    /// Refuses a `$ref` cycle that never steps into the document: `jsonschema` takes it as `true`. Run after
    /// [`Walk::check_refs`].
    fn check_cycles(&self) -> Result<(), SchemaError> {
        // Each cycle holds a `$ref`, as the other edges only lead inward.
        for (at, reference) in &self.refs {
            if self.leads_back(at.as_str()) {
                return Err(SchemaError::RefCycle {
                    at: at.clone(),
                    reference: reference.clone(),
                });
            }
        }
        Ok(())
    }

    fn leads_back(&self, start: &str) -> bool {
        let mut seen = HashSet::new();
        let mut next = vec![start];
        while let Some(schema) = next.pop() {
            for target in self.same_value.get(schema).into_iter().flatten() {
                if target == start {
                    return true;
                }
                if seen.insert(target) {
                    next.push(target);
                }
            }
        }
        false
    }
}

/// Refuses a `pattern` the `regex` crate cannot read, and one that can match a part of a string: JSON Schema does not
/// anchor it.
fn check_anchored(at: &Location, pattern: &str) -> Result<(), SchemaError> {
    let parsed = regex_syntax::Parser::new()
        .parse(pattern)
        .map_err(|source| SchemaError::UnsupportedPattern {
            at: at.clone(),
            source: Box::new(source),
        })?;
    let properties = parsed.properties();
    if !(properties.look_set_prefix().contains(Look::Start) && properties.look_set_suffix().contains(Look::End)) {
        return Err(SchemaError::UnanchoredPattern {
            at: at.clone(),
            pattern: pattern.to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
#[path = "schema_tests.rs"]
mod schema_tests;
