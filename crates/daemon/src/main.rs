use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "jack-pilot", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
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
        Command::Guard { git } => jack_pilot::jack::guard::run(&git),
    }
}
