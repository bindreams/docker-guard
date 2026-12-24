//! The `docker-guard` command.

use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use docker_guard::accept::Connections;
use docker_guard::docker::SocketDocker;
use docker_guard::health::{
    HealthAskError, HealthNameError, HealthReport, answer, health_ask, health_listen, socket_name,
};
use docker_guard::log::Log;
use docker_guard::policy::{LoadError, Policy};
use docker_guard::server::{self, Limits, ServeError};
use docker_guard::{stop_signal, with_causes};
use tokio::net::TcpListener;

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
    Read { file: PathBuf, source: io::Error },
    #[error("{}", file.display())]
    Load { file: PathBuf, source: Box<LoadError> },
    #[error("cannot handle signals")]
    Signals(#[source] io::Error),
    #[error("cannot start the runtime")]
    Runtime(#[source] io::Error),
    #[error("cannot listen on {address}")]
    Listen { address: SocketAddr, source: io::Error },
    #[error(transparent)]
    HealthName(HealthNameError),
    #[error("another proxy is running for this policy file, {}", file.display())]
    HealthInUse { file: PathBuf },
    #[error("cannot listen for the `health` command")]
    HealthListen(#[source] io::Error),
    #[error("cannot accept the `health` command's connections")]
    HealthAccept(#[source] io::Error),
    #[error(transparent)]
    Serve(ServeError),
}

fn main() -> ExitCode {
    let done = match Cli::try_parse() {
        Ok(Cli::Check { policy }) => load(&policy).map(drop),
        Ok(Cli::Serve { policy }) => serve(&policy),
        Ok(Cli::Health { policy }) => return health(&policy),
        Err(error) => {
            // Fails when nobody reads it.
            let _ = error.print();
            // Not clap's 2, which `health` exits with when no proxy runs.
            return if error.use_stderr() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("docker-guard: {}", with_causes(&error));
            ExitCode::FAILURE
        }
    }
}

/// Runs the proxy until a signal ends it.
fn serve(file: &Path) -> Result<(), CommandError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(CommandError::Runtime)?;
    runtime.block_on(async {
        // First: a signal that a container's first process has no handler for is lost.
        let stop = stop_signal().map_err(CommandError::Signals)?;
        tokio::select! {
            biased;
            () = stop => Ok(()),
            error = run(file) => Err(error),
        }
    })
}

/// Returns why the proxy cannot start or go on.
async fn run(file: &Path) -> CommandError {
    match start(file).await {
        Ok(proxy) => proxy.await,
        Err(error) => error,
    }
}

/// Binds the sockets and writes the `listening` line. The future serves.
async fn start(file: &Path) -> Result<impl Future<Output = CommandError>, CommandError> {
    let policy = load(file)?;
    let address = policy.listen.socket_addr();
    let cannot_listen = |source| CommandError::Listen { address, source };
    let listener = TcpListener::bind(address).await.map_err(cannot_listen)?;
    let bound = listener.local_addr().map_err(cannot_listen)?;
    let name = socket_name(file).map_err(CommandError::HealthName)?;
    let health_listener = health_listen(&name).map_err(|error| match error.kind() {
        io::ErrorKind::AddrInUse => CommandError::HealthInUse { file: file.to_owned() },
        _ => CommandError::HealthListen(error),
    })?;
    let log = Log::new(io::stdout());
    log.listening(bound)
        .map_err(|error| CommandError::Serve(ServeError::Log(error)))?;

    let docker = Arc::new(SocketDocker::new(policy.docker.path()));
    let open = Connections::default();
    let limits = Limits::default();
    let answering = answer(health_listener, open.clone(), Arc::clone(&docker), limits.own_call);
    let serving = server::serve(listener, open, Arc::new(policy), docker, limits, log);
    Ok(async {
        tokio::select! {
            error = serving => CommandError::Serve(error),
            error = answering => CommandError::HealthAccept(error),
        }
    })
}

/// Asks the running proxy, and prints one line.
fn health(file: &Path) -> ExitCode {
    let bound = Limits::default().health_ask;
    let answer = match socket_name(file) {
        Ok(name) => health_ask(&name, bound),
        Err(error) => return health_outcome(1, &with_causes(&error)),
    };
    match answer {
        Ok(report) => {
            let code = match report {
                HealthReport::Ok => 0,
                HealthReport::Failed(_) => 1,
            };
            health_outcome(code, &report.to_string())
        }
        Err(HealthAskError::NotRunning) => health_outcome(2, &format!("no proxy is running for {}", file.display())),
        Err(HealthAskError::NoAnswer) => {
            health_outcome(1, &format!("the proxy did not answer within {} s", bound.as_secs()))
        }
        Err(error) => health_outcome(1, &with_causes(&error)),
    }
}

fn health_outcome(code: u8, line: &str) -> ExitCode {
    // The exit code is the answer, whether or not somebody reads the line.
    let _ = writeln!(io::stdout(), "{line}");
    ExitCode::from(code)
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
