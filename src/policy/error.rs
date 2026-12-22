//! Why a policy file does not load.

use std::fmt;

use super::SchemaError;
use crate::request::PathError;

/// The first fault found in a policy file.
#[derive(Debug)]
pub struct LoadError {
    pub at: Place,
    pub kind: LoadErrorKind,
}

/// The place and what is wrong there. What is beneath that is the source.
impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.at, self.kind)
    }
}

impl std::error::Error for LoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.kind.source()
    }
}

/// Where in the file a [`LoadError`] is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// A key path, such as `allow[2].query.signal`. Empty: the top level.
    Key(String),
    /// A position in the text, for what the YAML reader refuses. It names none for some of it.
    Yaml { line: Option<usize>, column: Option<usize> },
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Place::Key(path) if path.is_empty() => f.write_str("top level"),
            Place::Key(path) => f.write_str(path),
            Place::Yaml {
                line: Some(line),
                column: Some(column),
            } => write!(f, "line {line} column {column}"),
            Place::Yaml { .. } => f.write_str("the file"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoadErrorKind {
    #[error("cannot read the YAML")]
    Yaml(#[source] yaml_serde::Error),
    #[error("expected a mapping")]
    NotAMapping,
    #[error("expected a list")]
    NotAList,
    #[error("expected a string")]
    NotAString,
    #[error("a number or a boolean where a string is expected: quote it")]
    Unquoted,
    #[error("expected `true` or `false`")]
    NotABool,
    #[error("a key is not a string: quote it")]
    NonStringKey,
    #[error("the merge key `<<` is not supported")]
    MergeKey,
    #[error("unknown key {key:?}")]
    UnknownKey { key: String },
    /// The place names what is missing.
    #[error("missing")]
    Missing,
    /// The place names the mapping that lacks it.
    #[error("`{key}` is missing")]
    Lacks { key: &'static str },
    #[error("{feature} is not built")]
    NotBuilt { feature: &'static str },
    #[error("not `tcp://<ip>:<port>`")]
    BadListenAddr,
    #[error("not `unix://<absolute path>`")]
    BadDockerAddr,
    #[error("not an API version, such as \"1.44\"")]
    Version(#[source] PathError),
    #[error("a rule is a mapping or a string `METHOD /path`")]
    NotARule,
    #[error("the short form of a rule is `METHOD /path`, with no placeholder")]
    BadShortRule,
    #[error("a method is written in capital letters, as `GET`")]
    BadMethod,
    #[error("no method")]
    NoMethod,
    #[error("the method is listed twice")]
    RepeatedMethod,
    #[error("no request can have this path")]
    Path(#[source] PathError),
    #[error("a path is written without the API version")]
    VersionPrefix,
    #[error("a placeholder is a whole segment, `{{name}}` or `{{name...}}`")]
    Braces,
    #[error("a placeholder without a name")]
    UnnamedPlaceholder,
    #[error("the placeholder {name:?} is used twice")]
    RepeatedPlaceholder { name: String },
    #[error("a path has at most one `{{name...}}`")]
    SecondMultiSegment,
    #[error("the path has no placeholder of this name")]
    UnusedParam,
    #[error(
        "a matcher is a string, or a mapping with one of `literal`, `regex`, `wildcard`, `json-schema`, `container`"
    )]
    NotAMatcher,
    #[error("invalid regex")]
    Regex(#[source] Box<regex::Error>),
    #[error("a label value takes `literal`, `regex` or `wildcard` only")]
    NotText,
    #[error("`container` names one object, and a `{{name...}}` value can hold several segments")]
    ContainerOnMultiSegment,
    #[error("`keep` takes `true` or a mapping")]
    NotAKeepValue,
    #[error("a number that JSON cannot hold")]
    NotFinite,
    #[error("a YAML tag is not supported")]
    Tagged,
    #[error("invalid schema")]
    Schema(#[source] SchemaError),
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod error_tests;
