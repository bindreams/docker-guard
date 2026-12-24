//! A JSON Schema of a policy file, read here before `jsonschema` compiles it, so that it admits no more than it reads
//! as.
//!
//! A schema is `true` (anything), `false`, or an object of supported keywords, at least one of which says which values
//! it admits: `type`, `const`, `enum`, `$ref`, `allOf` or `anyOf`. A kind that `type` admits has its contents stated
//! (`additionalProperties` for an object, `items` for an array), unless `const` or `enum` writes them out. A keyword
//! that restricts one kind stands beside a `type` that includes it, or beside `const` or `enum`. `properties` and
//! `required` stand beside `additionalProperties`, and `prefixItems` beside `items` and `minItems`. A `$defs` entry is
//! one that a `$ref` uses.
//!
//! `required` keeps its standard meaning, so a listed property may be absent.

use std::collections::{HashMap, HashSet};

use jsonschema::paths::Location;
use jsonschema::{Draft, PatternOptions, PatternSyntax, ValidationError, Validator};
use percent_encoding::percent_decode_str;
use regex_syntax::hir::Look;
use serde_json::Value;

use crate::request::go_fold;

/// The keywords that restrict one kind of value and pass every other, each with that kind.
const OF_ONE_KIND: [(&str, &str); 14] = [
    ("properties", "object"),
    ("required", "object"),
    ("additionalProperties", "object"),
    ("propertyNames", "object"),
    ("items", "array"),
    ("prefixItems", "array"),
    ("minItems", "array"),
    ("maxItems", "array"),
    ("uniqueItems", "array"),
    ("minLength", "string"),
    ("maxLength", "string"),
    ("pattern", "string"),
    ("minimum", "number"),
    ("maximum", "number"),
];

/// The keywords that say which values a schema object admits.
const ADMITTING: [&str; 6] = ["type", "const", "enum", "$ref", "allOf", "anyOf"];

/// Why a schema does not load. `at` is the JSON pointer of the schema object at fault.
#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    #[error("`#{at}`: not a schema, which is an object, `true` or `false`")]
    NotASchema { at: Location },
    #[error("`#{at}`: keyword `{keyword}` is not supported")]
    UnknownKeyword { at: Location, keyword: String },
    #[error("`#{at}`: `x-match` is not built")]
    NotBuilt { at: Location },
    #[error("`#{at}`: `not` is not supported: a policy lists what it allows, so use `anyOf`, `enum` or `properties`")]
    Not { at: Location },
    #[error("`#{at}`: `oneOf` is not supported: a policy lists what it allows, so use `anyOf`, `enum` or `properties`")]
    OneOf { at: Location },
    #[error("`#{at}`: an object is left open: state `additionalProperties`")]
    OpenObject { at: Location },
    #[error("`#{at}`: an array is left open: state `items`")]
    OpenArray { at: Location },
    #[error("`#{at}`: does not say which values it admits: state a `type`, or write `true` for anything")]
    ValuesUnsaid { at: Location },
    #[error(
        "`#{at}`: the items `prefixItems` lists may be absent: state `minItems: {listed}` to require them, or a smaller \
         number to let the last ones be absent"
    )]
    OptionalPrefix { at: Location, listed: usize },
    #[error("`#{at}`: this definition is not applied: no `$ref` in use points to it")]
    UnusedDef { at: Location },
    /// [`Schema::check`] would refuse every document that uses either.
    #[error("`#{at}`: {second:?} differs only in case from {first:?}, written elsewhere in the schema")]
    TwoSpellings {
        at: Location,
        first: String,
        second: String,
    },
    /// `items` says nothing about a string, so `{items: ...}` alone accepts any; `maximum` beside `type: string` never
    /// applies.
    #[error(
        "`#{at}`: `{keyword}` restricts one kind of value, `{kind}`: state a `type` that includes it, or `const` or `enum`"
    )]
    UntypedKeyword {
        at: Location,
        keyword: &'static str,
        kind: &'static str,
    },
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

impl SchemaError {
    /// The JSON pointer of the place in the schema that the error is about.
    pub(super) fn at(&self) -> &Location {
        use SchemaError::*;
        match self {
            NotASchema { at }
            | UnknownKeyword { at, .. }
            | NotBuilt { at }
            | Not { at }
            | OneOf { at }
            | OpenObject { at }
            | OpenArray { at }
            | ValuesUnsaid { at }
            | OptionalPrefix { at, .. }
            | UnusedDef { at }
            | TwoSpellings { at, .. }
            | UntypedKeyword { at, .. }
            | UnanchoredPattern { at, .. }
            | UnsupportedPattern { at, .. }
            | Ref { at, .. }
            | RefCycle { at, .. } => at,
            Validator(error) => error.instance_path(),
        }
    }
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
        let targets = walk.check_refs()?;
        walk.check_cycles()?;
        walk.check_definitions(&targets)?;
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
    /// Each `$defs` entry, an outer one before those inside it.
    definitions: Vec<Location>,
    /// Each `$ref`, with the pointer of the schema object that holds it.
    refs: Vec<(Location, String)>,
    /// From a schema object to those it applies to the very value it judges: through `allOf`, `anyOf` and `$ref`. All
    /// by pointer.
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
                        let place = at.join(keyword.as_str()).join(name.as_str());
                        if keyword == "properties" {
                            self.declare(&at, name)?;
                        } else {
                            self.definitions.push(place.clone());
                        }
                        self.schema(place, inner)?;
                    }
                }
                "additionalProperties" | "items" | "propertyNames" => {
                    self.schema(at.join(keyword.as_str()), value)?;
                }
                "prefixItems" => {
                    for (index, inner) in value.as_array().into_iter().flatten().enumerate() {
                        self.schema(at.join(keyword.as_str()).join(index), inner)?;
                    }
                }
                "allOf" | "anyOf" => {
                    for (index, inner) in value.as_array().into_iter().flatten().enumerate() {
                        let place = at.join(keyword.as_str()).join(index);
                        let targets = self.same_value.entry(at.as_str().to_owned()).or_default();
                        targets.push(place.as_str().to_owned());
                        self.schema(place, inner)?;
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
                "not" => return Err(SchemaError::Not { at }),
                "oneOf" => return Err(SchemaError::OneOf { at }),
                _ => {
                    let keyword = keyword.clone();
                    return Err(SchemaError::UnknownKeyword { at, keyword });
                }
            }
        }
        let has = |keyword| keywords.contains_key(keyword);
        // Whether `type` lets a value of `kind` through. An integer is of the number kind.
        let includes = |kind: &str| {
            let names = |one: &Value| *one == kind || (kind == "number" && *one == "integer");
            match keywords.get("type") {
                Some(Value::Array(kinds)) => kinds.iter().any(names),
                Some(one) => names(one),
                None => false,
            }
        };
        let written_out = has("const") || has("enum");
        let unapplied = OF_ONE_KIND
            .into_iter()
            .find(|&(keyword, kind)| has(keyword) && !includes(kind));
        if let Some((keyword, kind)) = unapplied.filter(|_| !written_out) {
            return Err(SchemaError::UntypedKeyword { at, keyword, kind });
        }
        if !ADMITTING.into_iter().any(has) {
            return Err(SchemaError::ValuesUnsaid { at });
        }
        // Whether `type` lets a value of `kind` through with its contents unsaid: `const` and `enum` write them out.
        let admits = |kind| includes(kind) && !written_out;
        if (has("properties") || has("required") || admits("object")) && !has("additionalProperties") {
            return Err(SchemaError::OpenObject { at });
        }
        if (has("prefixItems") || admits("array")) && !has("items") {
            return Err(SchemaError::OpenArray { at });
        }
        if has("prefixItems") && !has("minItems") {
            let listed = keywords["prefixItems"].as_array().map_or(0, Vec::len);
            return Err(SchemaError::OptionalPrefix { at, listed });
        }
        Ok(())
    }

    /// Refuses a `$ref` to a place that was not read as a schema: `jsonschema` would take it for one, unchecked.
    /// Returns the pointer of each `$ref`'s schema object with the pointer it points to.
    fn check_refs(&mut self) -> Result<Vec<(Location, String)>, SchemaError> {
        let mut found = Vec::new();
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
            targets.push(pointer.clone().into_owned());
            found.push((at.clone(), pointer.into_owned()));
        }
        Ok(found)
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

    /// Refuses a `$defs` entry that no `$ref` points to: it reads as a restriction and is none. A `$ref` into an entry
    /// applies only the part it points to, so it is no use of the entry. A `$ref` counts once no unused entry holds it. `refs` is what [`Walk::check_refs`] returns.
    fn check_definitions(&self, refs: &[(Location, String)]) -> Result<(), SchemaError> {
        let holds = |entry: &Location, pointer: &str| {
            let rest = pointer.strip_prefix(entry.as_str());
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let mut unused: Vec<&Location> = self.definitions.iter().collect();
        loop {
            let before = unused.len();
            for (at, target) in refs {
                if !unused.iter().any(|entry| holds(entry, at.as_str())) {
                    unused.retain(|entry| entry.as_str() != target);
                }
            }
            if unused.len() == before {
                break;
            }
        }
        // What only another unused entry points to is not the one to blame. In a cycle each is pointed to.
        let pointed_to = |entry: &Location| {
            refs.iter()
                .any(|(at, target)| entry.as_str() == target && !holds(entry, at.as_str()))
        };
        match unused.iter().find(|entry| !pointed_to(entry)).or(unused.first()) {
            Some(&entry) => Err(SchemaError::UnusedDef { at: entry.clone() }),
            None => Ok(()),
        }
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
