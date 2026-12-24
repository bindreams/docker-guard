//! What a rule asks of one string.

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
        // Valid on its own first: `a)|(.*` would otherwise close the group that anchors it.
        let parsed = regex_syntax::ast::parse::Parser::new()
            .parse_with_comments(written)
            .map_err(|error| regex::Error::Syntax(error.to_string()))?;
        // A `(?x)` comment that runs to the end would take in what follows it. A line break ends it, and is no part of
        // the pattern there.
        let comment = parsed.comments.last();
        let end = match comment.is_some_and(|comment| comment.span.end.offset == written.len()) {
            true => "\n",
            false => "",
        };
        let compiled = regex::RegexBuilder::new(&format!("^(?:{written}{end})$"))
            // The pattern passed the limit above, and the group nests it deeper.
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
