//! The command line.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Parser, Subcommand};
use jack_pilot_proto::wire::{
    attention_kind, error_code, path, Attention, ControlEvent, ControlOp, ControlResult, Decision,
    SessionInfo,
};
use jack_pilot_proto::Fingerprint;
use serde_json::{json, Value};

use crate::answer::{How, STEPS};
use crate::client::Client;
use crate::control::Control;
use crate::failure::Failure;
use crate::folder::Folder;
use crate::screen::{printable, Screen};
use crate::{answer, chat, pair};

/// The daemon refuses a longer one.
const MAX_SESSION_ID: usize = 64;

#[derive(Parser)]
#[command(
    name = "jack-pilot-client",
    version,
    about = "Follows and steers the Jack sessions on a paired Mac, as the phone does",
    after_help = "Exit codes: 0 good, 1 failed or refused, 2 wrong command line, 3 machine offline, \
                  4 this device isn't paired, 5 wrong key, 6 already answered, so this changed nothing"
)]
struct Cli {
    #[command(flatten)]
    options: Options,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Options {
    /// Folder for the key of this device and what it has seen [default: ~/.jack-pilot-client]
    #[arg(long, global = true, value_name = "FOLDER")]
    dir: Option<PathBuf>,
    /// Print one JSON object per line, and nothing else
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Pair this device with the code that `jack-pilot pair` shows on the Mac.
    ///
    /// Leave the code out, or give `-`, to paste it or to send it through a pipe. On the command line
    /// other programs can see it.
    Pair {
        // A list, so that a code in the wrong place is not quoted in an error.
        #[arg(value_name = "CODE", hide_default_value = true, num_args = 0..)]
        code: Vec<String>,
        /// What the Mac calls this device [default: the name of this machine]
        #[arg(long)]
        name: Option<String>,
    },
    /// Stay connected, and show and confirm the tests that `jack-pilot setup` sends from the Mac.
    ///
    /// Meanwhile it also shows when a turn in any session has finished or ended with a problem, and when Jack
    /// asks something. It also names each device that is paired meanwhile, and at its start those that were
    /// paired after this one in the last 30 days. It ends when the connection does. Ctrl-C ends it at once.
    Listen,
    /// List the projects in which a session can start.
    Projects,
    /// List the sessions.
    Sessions,
    /// Start a session.
    Start {
        project: String,
        /// Meant to be shown on lock screens. Without it, the Mac picks one that says nothing
        #[arg(long)]
        name: Option<String>,
    },
    /// Start Jack again in a session that has ended.
    Resume { session: String },
    /// End a session. A command that still runs may go on.
    ///
    /// The README of Jack Pilot has the steps to end such a command: "End a command that still runs".
    Stop { session: String },
    /// Give a session another name.
    Rename { session: String, name: String },
    /// Follow a session. Each line of standard input is a prompt.
    ///
    /// It connects again by itself, and goes on after the last message that it has shown. When the
    /// input ends, it waits for the answers and ends too.
    ///
    /// When Jack asks, the next line is the answer: y or n for a permission, numbers for a question. What was
    /// typed before that is a prompt. Ctrl-C interrupts the turn. Answers and interrupts need a Jack with the
    /// option `--bridge-fd`, which no released Jack has. With every Jack, a second Ctrl-C within three seconds
    /// ends the chat, unless a line was typed in between.
    Chat { session: String },
    /// Allow what Jack asks in this request. It prints the whole request.
    /// This needs a Jack with the option `--bridge-fd`, which no released Jack has.
    Approve {
        session: String,
        /// As `chat` shows it. Each request has its own
        request: String,
    },
    /// Deny what Jack asks in this request. It prints the whole request.
    /// This needs a Jack with the option `--bridge-fd`, which no released Jack has.
    Deny { session: String, request: String },
    /// Answer the questions in this request. It prints the whole request.
    /// This needs a Jack with the option `--bridge-fd`, which no released Jack has.
    Answer {
        session: String,
        request: String,
        /// For each question the number of an option, or several as in 1,3 if the question allows it
        #[arg(required_unless_present = "decline", conflicts_with = "decline")]
        choices: Vec<String>,
        /// Answer none of them
        #[arg(long)]
        decline: bool,
    },
    /// Stop the turn that runs when this reaches Jack, if there is one.
    /// This needs a Jack with the option `--bridge-fd`, which no released Jack has.
    ///
    /// It waits for the end of that turn. If the turn goes on, it fails and says so. A request that was open by then
    /// is denied, unless somebody has answered it.
    ///
    /// That can be the turn of the next prompt already, also of one from another device. A command that has run
    /// for about 15 seconds by then may go on running, because Jack moves it to the background.
    Interrupt { session: String },
}

pub fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().collect();
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        // An error quotes what it does not understand, and that could be the code with its secret.
        Err(e) if e.use_stderr() && args.iter().any(is_code) => {
            let _ = writeln!(
                io::stderr(),
                "error: wrong command line. Use `jack-pilot-client pair` and paste the code then"
            );
            return ExitCode::from(2);
        }
        Err(e) => e.exit(),
    };
    let screen = Screen {
        json: cli.options.json,
    };
    match run(cli, screen) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let failure = e.downcast_ref::<Failure>();
            let code = failure.map_or("failed", Failure::code);
            // Somebody else was faster, and nothing went wrong.
            let (what, start) = match code {
                error_code::NOT_PENDING => ("already_answered", ""),
                _ => ("error", "error: "),
            };
            if screen.json {
                let json = json!({ "client": what, "code": code, "message": format!("{e:#}") });
                let _ = screen.show_json(&json);
            }
            // Not `eprintln`, which panics when nobody reads it any more.
            let _ = writeln!(io::stderr(), "{start}{e:#}");
            ExitCode::from(failure.map_or(1, Failure::exit_code))
        }
    }
}

fn is_code(arg: &OsString) -> bool {
    arg.to_string_lossy().contains("jackpilot:")
}

fn run(cli: Cli, screen: Screen) -> Result<()> {
    let dir = cli.options.dir.map_or_else(Folder::default_dir, Ok)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the runtime")?;
    runtime.block_on(async {
        let op = match cli.command {
            Command::Pair { mut code, name } => {
                ensure!(code.len() < 2, "give one pairing code, in quotes");
                let code = code.pop().filter(|code| code != "-");
                return pair::run(screen, &dir, code, name).await;
            }
            Command::Chat { session } => {
                let session = session_id(session)?;
                return chat::run(screen, &Client::open(&dir)?, session).await;
            }
            Command::Approve { session, request } => {
                let how = How::Decision(Decision::Allow);
                return answer(screen, &dir, session, &request, how).await;
            }
            Command::Deny { session, request } => {
                let how = How::Decision(Decision::Deny);
                return answer(screen, &dir, session, &request, how).await;
            }
            Command::Answer {
                session,
                request,
                choices,
                decline,
            } => {
                let how = if decline {
                    How::Decline
                } else {
                    How::Choose(choices)
                };
                return answer(screen, &dir, session, &request, how).await;
            }
            Command::Interrupt { session } => {
                let session = session_id(session)?;
                return answer::interrupt(screen, &Client::open(&dir)?, &session).await;
            }
            Command::Listen => return listen(screen, &Client::open(&dir)?).await,
            Command::Projects => ControlOp::ListProjects,
            Command::Sessions => ControlOp::ListSessions,
            Command::Start { project, name } => ControlOp::StartSession { project, name },
            Command::Resume { session } => ControlOp::ResumeSession {
                session: session_id(session)?,
            },
            Command::Stop { session } => ControlOp::StopSession {
                session: session_id(session)?,
            },
            Command::Rename { session, name } => ControlOp::RenameSession {
                session: session_id(session)?,
                name,
            },
        };
        let client = Client::open(&dir)?;
        let mut control = Control::open(&client).await?;
        let (result, raw) = control.ask(op).await?;
        control.close().await;
        print(screen, &result, &raw)
    })
}

async fn answer(
    screen: Screen,
    dir: &Path,
    session: String,
    request: &str,
    how: How,
) -> Result<()> {
    let session = session_id(session)?;
    answer::run(screen, &Client::open(dir)?, &session, request, how).await
}

async fn listen(screen: Screen, client: &Client) -> Result<()> {
    let mut control = Control::open(client).await?;
    screen.note(
        &json!({ "client": "listening" }),
        "Connected. Waiting for a test from the Mac, or for news of a session or another device. Ctrl-C ends this.",
    )?;
    loop {
        let (event, raw) = control.next_event().await?;
        let (test, text) = match event {
            ControlEvent::TestMessage { id, text } => {
                (id, format!("Message: {}", printable(&text)))
            }
            // As something that would show up over whatever is on the screen.
            ControlEvent::TestNotification { id, text } => {
                (id, format!("*** Notification: {} ***", printable(&text)))
            }
            // Nobody waits for a confirmation of this one.
            ControlEvent::Attention(event) => {
                screen.show(&raw, &news(&event))?;
                continue;
            }
            ControlEvent::DevicePaired {
                fingerprint,
                name,
                ts,
            } => {
                screen.show(&raw, &paired(&fingerprint, &name, ts))?;
                continue;
            }
            ControlEvent::Addresses { .. } => continue,
        };
        screen.show(&raw, &text)?;
        // Only now, because the Mac takes it as proof that somebody could see the test.
        match control.ask(ControlOp::ConfirmTest { test }).await {
            Ok((_, raw)) => screen.show_json(&raw)?,
            Err(Failure::Refused { code, .. }) if code == error_code::NOT_PENDING => screen.note(
                &json!({ "client": "too_late" }),
                "The Mac was not waiting for this any more.",
            )?,
            Err(e) => return Err(e.into()),
        }
    }
}

/// On one line.
fn news(event: &Attention) -> String {
    let what = match event.kind.as_str() {
        _ if event.handled => "the question is closed",
        attention_kind::DONE => "the turn has finished",
        attention_kind::PROBLEM => "the turn ended with a problem",
        attention_kind::QUESTION => "Jack asks something",
        _ => "something happened",
    };
    let [name, session] = [&event.name, &event.session].map(|text| printable(text));
    format!("{name}: {what}. Session {session}, message {}", event.seq)
}

/// On one line. It does not say that anybody approved it, because nobody here can know that.
fn paired(device: &Fingerprint, name: &str, ts: u64) -> String {
    format!(
        "Another device was paired with the Mac: \"{}\", key {}, on {}. If you don't know it, look on the Mac \
         with `jack-pilot devices` and remove it with `jack-pilot revoke`.",
        printable(name),
        device.short(),
        date(ts)
    )
}

/// Milliseconds since the Unix epoch, in the time zone of this machine.
fn date(ms: u64) -> String {
    let seconds = (ms / 1000) as libc::time_t;
    // SAFETY: the struct has numbers and a pointer, for which zero is valid.
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both places are valid during the call.
    if unsafe { libc::localtime_r(&seconds, &mut t) }.is_null() {
        return "?".into();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        i64::from(t.tm_year) + 1900,
        t.tm_mon + 1,
        t.tm_mday,
        t.tm_hour,
        t.tm_min
    )
}

/// It becomes a part of a path and the name of a file, so nothing else may be in it.
fn session_id(id: String) -> Result<String> {
    if path::session_id(&path::session(&id)).is_none() || id.len() > MAX_SESSION_ID {
        bail!("this is not the id of a session. See: jack-pilot-client sessions");
    }
    Ok(id)
}

fn print(screen: Screen, result: &ControlResult, raw: &Value) -> Result<()> {
    let text = match result {
        ControlResult::Projects { projects } if projects.is_empty() => "No projects.".into(),
        ControlResult::Projects { projects } => {
            let names: Vec<_> = projects.iter().map(|p| printable(p)).collect();
            names.join("\n")
        }
        ControlResult::Sessions { sessions } if sessions.is_empty() => "No sessions.".into(),
        ControlResult::Sessions { sessions } => table(sessions),
        ControlResult::Started { session } => about("Started", session),
        ControlResult::Resumed { session } => about("Resumed", session),
        ControlResult::Renamed { session } => about("Renamed", session),
        ControlResult::Stopped => format!("Stopped. A command that still runs may go on. {STEPS}"),
        _ => bail!("the daemon gave an answer that does not fit"),
    };
    screen.show(raw, &text)
}

fn about(what: &str, session: &SessionInfo) -> String {
    let [name, project, id] =
        [&session.name, &session.project, &session.session].map(|text| printable(text));
    format!("{what}: {name} in {project}\n{id}")
}

fn table(sessions: &[SessionInfo]) -> String {
    let title = ["SESSION", "NAME", "PROJECT", "STATE"].map(String::from);
    let mut rows = vec![title];
    rows.extend(sessions.iter().map(|s| {
        [
            printable(&s.session),
            printable(&s.name),
            printable(&s.project),
            if s.running { "running" } else { "ended" }.into(),
        ]
    }));
    let width = |column: usize| rows.iter().map(|r| r[column].chars().count()).max();
    let widths = [0, 1, 2, 3].map(|column| width(column).unwrap_or(0));
    let lines = rows.iter().map(|row| {
        let cells = row.iter().zip(widths);
        let cells: Vec<_> = cells.map(|(text, w)| format!("{text:<w$}")).collect();
        cells.join("  ").trim_end().to_string()
    });
    lines.collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_only_ids_get_into_a_path() {
        for good in ["00000000-0000-4000-8000-000000000001", "s_1"] {
            assert_eq!(session_id(good.into()).unwrap(), good);
        }
        let long = "x".repeat(65);
        for bad in ["", "..", "../daemon", "a/b", "a?b", "login fix", &long] {
            assert!(session_id(bad.into()).is_err(), "{bad}");
        }
    }

    #[test]
    fn client_the_command_line_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
