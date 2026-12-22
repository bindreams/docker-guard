//! A request's query string.

use super::{DecodeMode, EscapeError, decode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum QueryError {
    #[error("`;` in the query")]
    Semicolon,
    #[error("cannot decode the query")]
    Escape(#[from] EscapeError),
}

/// The names and values of a query, decoded, in the order received. A name may repeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query(Vec<(String, String)>);

impl Query {
    /// Reads a query, without its `?`, as Go's `url.ParseQuery` does: Docker reads it that way.
    pub fn parse(raw: Option<&str>) -> Result<Query, QueryError> {
        let pairs = raw.unwrap_or_default().split('&').filter(|pair| !pair.is_empty());
        Ok(Query(pairs.map(read_pair).collect::<Result<_, _>>()?))
    }

    pub fn pairs(&self) -> &[(String, String)] {
        &self.0
    }
}

fn read_pair(raw: &str) -> Result<(String, String), QueryError> {
    if raw.contains(';') {
        return Err(QueryError::Semicolon);
    }
    let (name, value) = raw.split_once('=').unwrap_or((raw, ""));
    Ok((decode(name, DecodeMode::Query)?, decode(value, DecodeMode::Query)?))
}

#[cfg(test)]
#[path = "query_tests.rs"]
mod query_tests;
