//! What a rule asks of one string.

use regex_syntax::hir::{Hir, Look};

use super::Schema;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Matcher {
    /// Of the string as written.
    Text(TextMatcher),
    /// Of the container the string names.
    Container(ContainerMatcher),
    /// Of the string read as JSON.
    Document(Schema),
}

/// Covers the whole string. Two are equal when their kind and their written form are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextMatcher {
    Literal(String),
    Regex(Pattern),
    /// `*` is any run of characters, also none; every other character is itself.
    Wildcard(Pattern),
}

/// A pattern as the file writes it, compiled.
#[derive(Clone, Debug)]
pub struct Pattern {
    written: String,
    compiled: regex::Regex,
}

impl PartialEq for Pattern {
    fn eq(&self, other: &Pattern) -> bool {
        self.written == other.written
    }
}

impl Eq for Pattern {}

impl TextMatcher {
    /// `written` as a pattern that must match the whole string.
    pub(super) fn regex(written: &str) -> Result<TextMatcher, regex::Error> {
        // Parsed alone, as `regex` parses it, so `a)|(.*` is refused.
        let pattern = regex_syntax::parse(written).map_err(|error| regex::Error::Syntax(error.to_string()))?;
        // Anchored as a tree: text written around the pattern could become part of it, as of a `(?x)` comment.
        let anchored = Hir::concat(vec![Hir::look(Look::Start), pattern, Hir::look(Look::End)]);
        let compiled = regex::RegexBuilder::new(&anchored.to_string())
            // The pattern passed the limit above, and printing it nests it deeper.
            .nest_limit(u32::MAX)
            .build()?;
        Ok(TextMatcher::Regex(Pattern {
            written: written.to_owned(),
            compiled,
        }))
    }

    pub(super) fn wildcard(written: &str) -> Result<TextMatcher, regex::Error> {
        let parts: Vec<String> = written.split('*').map(regex::escape).collect();
        // `(?s)`: the run may hold a line break, which a label value can.
        let compiled = regex::Regex::new(&format!("(?s)^{}$", parts.join(".*")))?;
        Ok(TextMatcher::Wildcard(Pattern {
            written: written.to_owned(),
            compiled,
        }))
    }

    /// Whether the whole of `text` matches.
    pub fn matches(&self, text: &str) -> bool {
        match self {
            TextMatcher::Literal(literal) => literal == text,
            TextMatcher::Regex(pattern) | TextMatcher::Wildcard(pattern) => pattern.compiled.is_match(text),
        }
    }
}

/// The labels the container must have. A label that is absent never matches; no labels asks only that the container
/// exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerMatcher {
    pub labels: Vec<(String, TextMatcher)>,
}

#[cfg(test)]
#[path = "matcher_tests.rs"]
mod matcher_tests;
