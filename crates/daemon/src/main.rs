use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use jack_pilot::net::{greet, Entrance, Options};
use jack_pilot::state::State;
use tokio::signal::unix::{signal, SignalKind};

#[derive(Parser)]
#[command(name = "jack-pilot", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Let the paired devices connect, until it is told to stop.
    ///
    /// The Mac stays awake while Jack works. Closing the lid can still put it to sleep.
    Run {
        /// Folder for the settings, the paired devices and the audit log [default: ~/.jack-pilot]
        #[arg(long, value_name = "FOLDER")]
        state: Option<PathBuf>,
    },
    /// Jack runs this before every tool call; people never do.
    #[command(hide = true)]
    Guard {
        /// The git to ask about a repository.
        #[arg(long)]
        git: PathBuf,
    },
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Run { state } => match run(state) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e:#}");
                ExitCode::FAILURE
            }
        },
        Command::Guard { git } => jack_pilot::jack::guard::run(&git),
    }
}

fn run(dir: Option<PathBuf>) -> Result<()> {
    let dir = dir.map_or_else(State::default_dir, Ok)?;
    let state = State::open(&dir)?;
    let runtime = tokio::runtime::Runtime::new().context("cannot start the runtime")?;
    runtime.block_on(async {
        // Before anything is open, so that a signal never finds the daemon unprepared.
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;

        let entrance = Entrance::open(&state, Options::new(state.config(), greet)).await?;
        let listening = entrance.listening().borrow().clone();
        let addrs: Vec<_> = listening.iter().map(ToString::to_string).collect();
        let line = if addrs.is_empty() {
            "no address to listen on yet, still looking".into()
        } else {
            format!("listening on {}", addrs.join(", "))
        };
        // Not `println`, which panics when nobody reads it any more.
        let _ = writeln!(std::io::stdout(), "{line}");

        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        entrance.close().await;
        Ok(())
    })
}
