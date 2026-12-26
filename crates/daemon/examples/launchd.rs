//! Installs, removes and looks at the launchd agent of the daemon, for checks by a person.

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use jack_pilot::service::launchd::{Agent, Session, LABEL};

const LAUNCHCTL: &str = "/bin/launchctl";
const PLUTIL: &str = "/usr/bin/plutil";
/// For the daemon to answer after it was started.
const START_TIME: Duration = Duration::from_secs(30);

#[derive(Parser)]
#[command(about = "Runs the jack-pilot daemon as a launchd agent")]
struct Cli {
    /// The label of the agent. Needs --folder.
    #[arg(long, global = true, requires = "folder")]
    label: Option<String>,
    /// The folder of its plist. Needs --label.
    #[arg(long, global = true, requires = "label")]
    folder: Option<PathBuf>,
    /// The agent that people use: dev.jackpilot.daemon in ~/Library/LaunchAgents
    #[arg(long, global = true, conflicts_with_all = ["label", "folder"])]
    real: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write the plist and start the agent. `jack` is taken from the PATH of this command.
    Install {
        /// Start after logins that have no screen: launchd's Background session.
        #[arg(long)]
        background: bool,
        /// The jack-pilot program, outside of cargo's build folders.
        #[arg(long)]
        program: PathBuf,
        /// The state folder of the daemon.
        #[arg(long)]
        state: PathBuf,
    },
    /// Stop the agent and delete its plist.
    Remove,
    Start,
    /// Stop the agent. The next login starts it again.
    Stop,
    Status,
    /// Stop the daemon, put another program in the place of its program, and start it.
    ///
    /// If the new one does not answer, the old one comes back. A broken SSH connection does not stop this
    /// half way: SIGHUP is ignored.
    Replace {
        /// The new program.
        #[arg(long)]
        program: PathBuf,
    },
}

/// Not `println`, which panics when the terminal is gone.
fn say(line: &str) {
    let _ = writeln!(io::stdout(), "{line}");
}

fn run(cli: Cli) -> Result<()> {
    let (label, folder) = match (cli.label, cli.folder) {
        (Some(label), Some(folder)) => (label, std::path::absolute(folder)?),
        _ if cli.real => (LABEL.into(), Agent::real_folder()?),
        _ => bail!("name the agent with --label and --folder, or say --real"),
    };
    let agent = Agent::named(&label, folder.clone(), LAUNCHCTL.into(), PLUTIL.into());
    match cli.command {
        Command::Install {
            background,
            program,
            state,
        } => {
            let mut agent = agent;
            agent.program = std::path::absolute(program)?;
            agent.state = std::path::absolute(state)?;
            agent.path = std::env::var_os("PATH").unwrap_or_default();
            if background {
                agent.session = Session::Background;
            }
            agent.install()?;
            agent.check(START_TIME)?;
            say("installed, and the daemon answers");
        }
        Command::Remove => {
            agent.remove()?;
            say("removed");
        }
        Command::Start => {
            agent.start()?;
            say("started");
        }
        Command::Stop => {
            agent.stop()?;
            say("stopped");
        }
        Command::Status => say(&format!("{:?}", agent.status()?)),
        Command::Replace { program } => {
            // SAFETY: it only takes numbers, and ignoring runs no code of ours.
            unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
            let program = std::path::absolute(program)?;
            let agent = Agent::installed(&label, folder, LAUNCHCTL.into(), PLUTIL.into())?;
            agent.replace_program(&program)?;
            say("replaced, and the daemon answers");
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(io::stderr(), "error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
