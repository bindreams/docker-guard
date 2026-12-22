//! What a policy file says, and reading one from YAML.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use hyper::Method;

mod error;
mod keep;
mod loader;
mod matcher;
mod path;
mod schema;
mod yaml;

pub use error::{LoadError, LoadErrorKind, Place};
pub use keep::KeepTree;
pub use matcher::{ContainerMatcher, Matcher, Pattern, TextMatcher};
pub use path::{PathTemplate, Segment};
pub use schema::{DocumentMiss, Schema, SchemaError};

use crate::request::ApiVersion;

/// A policy file that loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub listen: ListenAddr,
    pub docker: DockerAddr,
    pub min_api_version: Option<ApiVersion>,
    /// Tried in this order; the first that matches is used.
    pub rules: Vec<Rule>,
}

/// One entry of `allow`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub methods: Vec<Method>,
    pub path: PathTemplate,
    /// One matcher for each placeholder of the path, in the file's order.
    pub params: Vec<(String, Matcher)>,
    /// In the file's order. A request may carry no other parameter.
    pub query: Vec<QueryParam>,
    /// `None`: a request with a body does not match.
    pub body: Option<BodyRule>,
    /// `None`: the reply is passed on unchanged.
    pub keep: Option<Arc<KeepTree>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryParam {
    pub name: String,
    pub matcher: Matcher,
    /// Whether a request without the parameter fails to match.
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BodyRule {
    pub schema: Schema,
    /// Whether a request without a body fails to match.
    pub required: bool,
}

/// Where the proxy listens: `tcp://<ip>:<port>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListenAddr(SocketAddr);

impl ListenAddr {
    pub fn socket_addr(self) -> SocketAddr {
        self.0
    }
}

impl FromStr for ListenAddr {
    type Err = LoadErrorKind;

    fn from_str(text: &str) -> Result<ListenAddr, LoadErrorKind> {
        if text.starts_with("unix://") {
            return Err(LoadErrorKind::NotBuilt {
                feature: "a unix-socket listener",
            });
        }
        let address = text.strip_prefix("tcp://").and_then(|address| address.parse().ok());
        address.map(ListenAddr).ok_or(LoadErrorKind::BadListenAddr)
    }
}

/// Docker's socket: `unix://<path>`, the path absolute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockerAddr(PathBuf);

impl DockerAddr {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Default for DockerAddr {
    fn default() -> DockerAddr {
        DockerAddr(PathBuf::from("/var/run/docker.sock"))
    }
}

impl FromStr for DockerAddr {
    type Err = LoadErrorKind;

    fn from_str(text: &str) -> Result<DockerAddr, LoadErrorKind> {
        // The leading `/` is looked for in the text: Windows does not call such a path absolute.
        let path = text.strip_prefix("unix://").filter(|path| path.starts_with('/'));
        let path = path.ok_or(LoadErrorKind::BadDockerAddr)?;
        Ok(DockerAddr(PathBuf::from(path)))
    }
}
