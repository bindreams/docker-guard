//! The path of a rule.

use std::str::FromStr;

use super::LoadErrorKind;
use crate::request::{RequestPath, encode};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    /// Compared with a decoded request segment as it is: `%` is a percent sign.
    Literal(String),
    /// `{name}`: exactly one segment.
    One(String),
    /// `{name...}`: one or more segments.
    Many(String),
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

impl FromStr for PathTemplate {
    type Err = LoadErrorKind;

    fn from_str(text: &str) -> Result<PathTemplate, LoadErrorKind> {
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
            if let Segment::One(name) | Segment::Many(name) = &segment {
                if names.contains(name) {
                    return Err(LoadErrorKind::RepeatedPlaceholder { name: name.clone() });
                }
                names.push(name.clone());
            }
            if matches!(segment, Segment::Many(_)) && std::mem::replace(&mut many, true) {
                return Err(LoadErrorKind::SecondMultiSegment);
            }
            segments.push(segment);
        }
        Ok(PathTemplate(segments))
    }
}

fn segment(text: &str) -> Result<Segment, LoadErrorKind> {
    let braced = text.strip_prefix('{').and_then(|text| text.strip_suffix('}'));
    let name = braced.map(|inner| inner.strip_suffix("...").unwrap_or(inner));
    if name.unwrap_or(text).contains(['{', '}']) {
        return Err(LoadErrorKind::Braces);
    }
    let Some(name) = name else {
        return Ok(Segment::Literal(text.to_owned()));
    };
    if name.is_empty() {
        return Err(LoadErrorKind::UnnamedPlaceholder);
    }
    let many = braced != Some(name);
    Ok(if many { Segment::Many } else { Segment::One }(name.to_owned()))
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod path_tests;
