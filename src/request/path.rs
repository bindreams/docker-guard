//! A request's path: an optional API version and the segments after it.

use std::fmt;
use std::str::FromStr;

use super::{DecodeMode, EscapeError, decode};

/// A version of Docker's API, `<major>.<minor>`. Ordered as two numbers: 1.9 is older than 1.40.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ApiVersion {
    major: u32,
    minor: u32,
}

impl FromStr for ApiVersion {
    type Err = PathError;

    /// Reads `1.40`, without the `v` of a path. The only error is [`PathError::BadVersion`].
    fn from_str(text: &str) -> Result<ApiVersion, PathError> {
        let (major, minor) = text.split_once('.').ok_or(PathError::BadVersion)?;
        Ok(ApiVersion {
            major: version_number(major)?,
            minor: version_number(minor)?,
        })
    }
}

impl fmt::Display for ApiVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    #[error("the path does not start with `/`")]
    NotAbsolute,
    #[error("the path has no segment")]
    NoSegment,
    #[error("empty path segment")]
    EmptySegment,
    #[error("`.` or `..` as a path segment")]
    DotSegment,
    #[error("malformed API version")]
    BadVersion,
    #[error("cannot decode a path segment")]
    Escape(#[from] EscapeError),
}

/// The path of a request target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestPath {
    /// The `/v<major>.<minor>` prefix, if the path has one.
    pub version: Option<ApiVersion>,
    /// What follows the prefix, decoded. [`RequestPath::parse`] gives at least one segment, none empty, `.` or `..`.
    pub segments: Vec<String>,
}

impl RequestPath {
    /// Reads a path as received, without the query.
    pub fn parse(raw: &str) -> Result<RequestPath, PathError> {
        let relative = raw.strip_prefix('/').ok_or(PathError::NotAbsolute)?;
        if relative.is_empty() {
            return Err(PathError::NoSegment);
        }
        let mut segments = relative.split('/').map(segment).collect::<Result<Vec<_>, _>>()?;

        // Docker's router takes a first segment of this form for a version, whether or not it is one.
        let version = match segments[0].strip_prefix('v') {
            Some(rest) if !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.') => {
                Some(rest.parse()?)
            }
            _ => None,
        };
        if version.is_some() {
            segments.remove(0);
            if segments.is_empty() {
                return Err(PathError::NoSegment);
            }
        }

        Ok(RequestPath { version, segments })
    }
}

fn segment(raw: &str) -> Result<String, PathError> {
    match decode(raw, DecodeMode::PathSegment)?.as_str() {
        "" => Err(PathError::EmptySegment),
        "." | ".." => Err(PathError::DotSegment),
        segment => Ok(segment.to_owned()),
    }
}

fn version_number(digits: &str) -> Result<u32, PathError> {
    // `u32::from_str` alone would also take a `+` sign.
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(PathError::BadVersion);
    }
    digits.parse().map_err(|_| PathError::BadVersion)
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod path_tests;
