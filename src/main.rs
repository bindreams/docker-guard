//! The `docker-guard` command.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use docker_guard::policy::{LoadError, Policy};

#[derive(Parser)]
#[command(version, about)]
enum Cli {
    /// Run the proxy.
    Serve {
        /// The policy file.
        #[arg(long)]
        policy: PathBuf,
    },
    /// Load a policy file, and name the first fault in it.
    Check {
        /// The policy file.
        #[arg(long)]
        policy: PathBuf,
    },
    /// Ask the running proxy whether it and Docker answer.
    Health {
        /// The policy file the proxy was started with.
        #[arg(long)]
        policy: PathBuf,
    },
}

#[derive(Debug, thiserror::Error)]
enum CommandError {
    #[error("cannot read {}", file.display())]
    Read { file: PathBuf, source: std::io::Error },
    #[error("{}", file.display())]
    Load { file: PathBuf, source: Box<LoadError> },
    #[error("`{0}` is not implemented")]
    NotImplemented(&'static str),
}

fn main() -> ExitCode {
    let done = match Cli::parse() {
        Cli::Check { policy } => load(&policy).map(drop),
        Cli::Serve { .. } => Err(CommandError::NotImplemented("serve")),
        Cli::Health { .. } => Err(CommandError::NotImplemented("health")),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("docker-guard: {}", with_causes(&error));
            ExitCode::FAILURE
        }
    }
}

fn load(file: &Path) -> Result<Policy, CommandError> {
    let text = std::fs::read_to_string(file).map_err(|source| CommandError::Read {
        file: file.to_owned(),
        source,
    })?;
    Policy::parse(&text).map_err(|source| CommandError::Load {
        file: file.to_owned(),
        source: Box::new(source),
    })
}

/// An error's message and those beneath it, on one line.
fn with_causes(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        // Writing to a `String` cannot fail.
        let _ = write!(text, ": {error}");
        cause = error.source();
    }
    text
}
