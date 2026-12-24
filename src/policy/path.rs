//! The path of a rule.

use std::str::FromStr;

use super::{LoadErrorKind, Matcher};
use crate::request::{RequestPath, encode};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    /// Compared with a decoded request segment as it is: `%` is a percent sign.
    Literal(String),
    /// `{name}`: exactly one segment, which `matcher` checks.
    One { name: String, matcher: Matcher },
    /// `{name...}`: one or more segments. `matcher` checks them as one string.
    Many { name: String, matcher: Matcher },
}

/// A rule's path, written without the API version. It has a segment a request can have at each place, at most one
/// [`Segment::Many`], and no two placeholders of one name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathTemplate(Vec<Segment>);

impl PathTemplate {
    pub fn segments(&self) -> &[Segment] {
        &self.0
    }
}

/// A [`PathTemplate`] as the file writes it: its placeholders have no matcher yet.
pub(super) struct WrittenPath(Vec<WrittenSegment>);

enum WrittenSegment {
    Literal(String),
    One(String),
    Many(String),
}

impl WrittenSegment {
    fn placeholder(&self) -> Option<&str> {
        match self {
            WrittenSegment::Literal(_) => None,
            WrittenSegment::One(name) | WrittenSegment::Many(name) => Some(name),
        }
    }
}

impl WrittenPath {
    /// Gives each placeholder the matcher `params` has under its name. Each entry must name a placeholder. An error
    /// comes with the name of the parameter at fault.
    pub(super) fn bind(self, mut params: Vec<(String, Matcher)>) -> Result<PathTemplate, (String, LoadErrorKind)> {
        for (name, matcher) in &params {
            let named = self.0.iter().find(|segment| segment.placeholder() == Some(name));
            let kind = match named {
                None => LoadErrorKind::UnusedParam,
                Some(WrittenSegment::Many(_)) if matches!(matcher, Matcher::Container(_)) => {
                    LoadErrorKind::ContainerOnMultiSegment
                }
                Some(_) => continue,
            };
            return Err((name.clone(), kind));
        }
        let mut matcher_of = |name: &str| {
            let index = params.iter().position(|(param, _)| param == name);
            let index = index.ok_or_else(|| (name.to_owned(), LoadErrorKind::Missing))?;
            Ok::<_, (String, LoadErrorKind)>(params.swap_remove(index).1)
        };
        let segments = self.0.into_iter().map(|segment| {
            Ok(match segment {
                WrittenSegment::Literal(text) => Segment::Literal(text),
                WrittenSegment::One(name) => Segment::One {
                    matcher: matcher_of(&name)?,
                    name,
                },
                WrittenSegment::Many(name) => Segment::Many {
                    matcher: matcher_of(&name)?,
                    name,
                },
            })
        });
        Ok(PathTemplate(segments.collect::<Result<_, (String, LoadErrorKind)>>()?))
    }
}

impl FromStr for WrittenPath {
    type Err = LoadErrorKind;

    fn from_str(text: &str) -> Result<WrittenPath, LoadErrorKind> {
        // What a request can have is for `RequestPath` to say: it reads the template as a client would send it.
        let as_sent = text.split('/').map(encode).collect::<Vec<_>>().join("/");
        if RequestPath::parse(&as_sent)
            .map_err(LoadErrorKind::Path)?
            .version
            .is_some()
        {
            return Err(LoadErrorKind::VersionPrefix);
        }

        let mut segments = Vec::new();
        let mut names = Vec::new();
        let mut many = false;
        for text in text.split('/').skip(1) {
            let segment = segment(text)?;
            if let Some(name) = segment.placeholder() {
                if names.iter().any(|seen| seen == name) {
                    return Err(LoadErrorKind::RepeatedPlaceholder { name: name.to_owned() });
                }
                names.push(name.to_owned());
            }
            if matches!(segment, WrittenSegment::Many(_)) && std::mem::replace(&mut many, true) {
                return Err(LoadErrorKind::SecondMultiSegment);
            }
            segments.push(segment);
        }
        Ok(WrittenPath(segments))
    }
}

fn segment(text: &str) -> Result<WrittenSegment, LoadErrorKind> {
    let braced = text.strip_prefix('{').and_then(|text| text.strip_suffix('}'));
    let name = braced.map(|inner| inner.strip_suffix("...").unwrap_or(inner));
    if name.unwrap_or(text).contains(['{', '}']) {
        return Err(LoadErrorKind::Braces);
    }
    let Some(name) = name else {
        return Ok(WrittenSegment::Literal(text.to_owned()));
    };
    if name.is_empty() {
        return Err(LoadErrorKind::UnnamedPlaceholder);
    }
    let many = braced != Some(name);
    let placeholder = if many {
        WrittenSegment::Many
    } else {
        WrittenSegment::One
    };
    Ok(placeholder(name.to_owned()))
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod path_tests;
