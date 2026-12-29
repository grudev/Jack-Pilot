//! The command line.

use std::ffi::{c_char, c_int, CStr, CString, OsStr, OsString};
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Parser, Subcommand};
use jack_pilot_proto::Fingerprint;
use qrcode::render::unicode::Dense1x2;
use qrcode::{EcLevel, QrCode};
use tokio::signal::unix::{signal, SignalKind};

use crate::admin::{self, printable, Admin, Listed, Pairing, Reply, Request, Socket};
use crate::control::{self, Tests};
use crate::doctor;
use crate::jack::{guard, launch};
use crate::model::{self, ForJack, Model};
use crate::net::{Entrance, Options};
use crate::own_log;
use crate::pair;
use crate::push::Push;
use crate::session::{Manager, Settings, Times};
use crate::setup::{self, Place};
use crate::state::State;

/// More parents than any real process has.
const MAX_ANCESTORS: usize = 1000;

/// Why only a person may run a command, as the beginning of a sentence.
const CHANGES_TRUST: &str = "this command changes which devices are trusted";
const CHANGES_THE_MAC: &str = "this command changes settings of this Mac";

#[derive(Parser)]
#[command(
    name = "jack-pilot",
    version,
    about = "Lets paired devices follow and steer the Jack sessions on this Mac"
)]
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
        #[command(flatten)]
        state: StateDir,
    },
    /// List the paired devices, and whether they are connected now.
    Devices {
        #[command(flatten)]
        state: StateDir,
    },
    /// Stop trusting a device and close its connections at once.
    ///
    /// It also works while the daemon is not running. It only runs in a terminal, and not from Jack.
    Revoke {
        /// Its name or its fingerprint, as `jack-pilot devices` shows them
        // A fingerprint can begin with a dash.
        #[arg(value_name = "NAME OR FINGERPRINT", allow_hyphen_values = true)]
        device: String,
        #[command(flatten)]
        state: StateDir,
    },
    /// Pair a phone: show a code for it, and ask before it is trusted.
    ///
    /// The code works once, for 5 minutes. This needs the running daemon, and only runs in a terminal,
    /// also over SSH, and not from Jack. The other paired devices are told of the new one.
    Pair {
        #[command(flatten)]
        state: StateDir,
    },
    /// Set up this Mac step by step: each one is explained, and nothing changes without a yes.
    ///
    /// It can be stopped at any time with Ctrl-C and run again: it goes on where it stopped. It only runs in
    /// a terminal, and not from Jack.
    Setup {
        /// Take back what the setup has changed, the newest first
        #[arg(long)]
        undo: bool,
        /// Keep the change to SSH that the setup has just made: only in a new SSH session from another device
        #[arg(long, conflicts_with = "undo")]
        confirm_ssh: bool,
        #[command(flatten)]
        state: StateDir,
    },
    /// Report every step of the setup, what needs attention and what to do next. It changes nothing.
    ///
    /// If a push server is set up, it gets one message to a random topic, to try the server and the token.
    Doctor {
        /// For programs
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        state: StateDir,
    },
    /// Jack runs this before every tool call; people never do.
    #[command(hide = true)]
    Guard {
        /// The git to ask about a repository.
        #[arg(long)]
        git: PathBuf,
        /// The state folder of the daemon, which the file tools must not reach. A session from before an
        /// update calls this without it, and has to get a refusal that says so.
        #[arg(long)]
        state: Option<PathBuf>,
    },
}

#[derive(Args)]
struct StateDir {
    /// Folder for the settings, the paired devices and the audit log [default: ~/.jack-pilot]
    #[arg(long = "state", value_name = "FOLDER")]
    dir: Option<PathBuf>,
}

impl StateDir {
    fn dir(self) -> Result<PathBuf> {
        self.dir.map_or_else(State::default_dir, Ok)
    }
}

pub fn main() -> ExitCode {
    carry_out(Cli::parse(), None, guard::Limits::default()).into()
}

/// [`main`] for a program of the tests' own, whose guard and starts may wait longer for git on a busy Mac. Nothing
/// that is installed calls this. `args` begins with the path of that program, which its sessions get as their guard.
/// Returns the exit code.
#[doc(hidden)]
pub fn main_with_limits(args: Vec<OsString>, limits: guard::Limits) -> u8 {
    launch::wait_for_git_before_a_start(limits.before_a_start);
    let program = args.first().map(PathBuf::from);
    carry_out(Cli::parse_from(args), program, limits)
}

/// `program` is the one that the sessions get as their guard. Without it, that is this program.
fn carry_out(cli: Cli, program: Option<PathBuf>, limits: guard::Limits) -> u8 {
    let result = match cli.command {
        Command::Run { state } => state.dir().and_then(|dir| run(&dir, program)),
        Command::Devices { state } => state.dir().and_then(|dir| devices(&dir)),
        Command::Revoke { device, state } => revoke(state, device),
        Command::Pair { state } => pair(state),
        Command::Setup {
            undo,
            confirm_ssh,
            state,
        } => setup(state, undo, confirm_ssh),
        Command::Doctor { json, state } => state.dir().and_then(|dir| doctor(dir, json)),
        Command::Guard { git, state } => return guard::run(&git, state.as_deref(), limits),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            // Not `eprintln`, which panics when nobody reads it any more.
            let _ = writeln!(io::stderr(), "error: {e:#}");
            1
        }
    }
}

fn run(dir: &Path, guard: Option<PathBuf>) -> Result<()> {
    // Before anything is written. Also before the start can fail: launchd starts a daemon that failed
    // again and again, and each one adds to the log.
    own_log::watch(dir, own_log::Limits::default(), own_log::EVERY);
    let state = open_to_run(dir)?;
    let model = model_for_jack(model::load(dir));
    let settings = Settings {
        jack: find_jack().unwrap_or_else(|| {
            // Not the end: the devices can still be managed, and old sessions read.
            let _ = writeln!(
                io::stderr(),
                "error: there is no program `jack` in the PATH of this daemon, so no session can start. \
                 Install Jack, or start the daemon with the folder of `jack` in PATH"
            );
            "jack".into()
        }),
        guard: guard
            .map_or_else(std::env::current_exe, Ok)
            .and_then(std::path::absolute)
            .context("cannot find the path of this program")?,
        times: Times::default(),
    };
    let runtime = tokio::runtime::Runtime::new().context("cannot start the runtime")?;
    let ended = runtime.block_on(async {
        // Before anything is open, so that a signal never finds the daemon unprepared.
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;

        // First, because without it no device could be cut off.
        let socket = Socket::bind(&state)?;
        let manager = Manager::open_with(settings, model, &state)?;
        // Before the first event, which can be a turn that got lost when the last daemon was killed.
        let push = Push::open(&state);
        // Before a phone can take one of the names.
        manager.recover();
        let events = state.events();
        events.begin();
        manager.clean_logs(state.config());
        let tests = Tests::default();
        let for_devices = tests.clone();
        let handler = move |connection| {
            let (manager, tests) = (manager.clone(), for_devices.clone());
            control::handle(connection, manager, tests, push.clone())
        };
        let entrance = Entrance::open(&state, Options::new(state.config(), handler)).await?;
        let (live, listening) = (entrance.live(), entrance.listening());
        let admin = Admin::open(socket, &state, live, listening, tests)?;
        let listening = entrance.listening().borrow().clone();
        let addrs: Vec<_> = listening.iter().map(ToString::to_string).collect();
        let line = if addrs.is_empty() {
            "no address to listen on yet, still looking".into()
        } else {
            format!("listening on {}", addrs.join(", "))
        };
        say(&line);

        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        // First, because whoever ends the daemon may be ending the Jacks too.
        events.end();
        admin.close().await;
        entrance.close().await;
        Ok(())
    });
    // Not by dropping it, which would wait for a start of Jack that hangs.
    runtime.shutdown_timeout(Duration::from_secs(1));
    ended
}

/// It succeeds whenever the report was written, whatever is in it.
fn doctor(dir: PathBuf, json: bool) -> Result<()> {
    let report = doctor::report(&mut doctor::Setup::real(dir)?);
    let text = if json { report.json()? } else { report.text() };
    writeln!(io::stdout(), "{}", text.trim_end()).context("cannot write the report")
}

/// What Jack gets from `model.json` beside the environment of this daemon. A file that can't be used is not the
/// end: the devices can still be managed, and old sessions read. Only names are written, never a value.
fn model_for_jack(kept: Result<Option<Model>>) -> ForJack {
    let say = |line: &str| drop(writeln!(io::stderr(), "{line}"));
    let env: Vec<_> = std::env::vars_os().collect();
    let model = match kept {
        Ok(kept) => kept.unwrap_or_default().beside(&env),
        Err(e) => {
            let model = ForJack::without_file(&env);
            say(&if model.needs_file {
                format!(
                    "error: the model settings can't be used, so no session can start or be resumed until \
                     the file is corrected and the daemon started again: {e:#}"
                )
            } else {
                format!(
                    "warning: the model settings can't be used, and sessions get only what is in the \
                     environment of this daemon: {e:#}"
                )
            });
            return model;
        }
    };
    if model.kept_key_left_out {
        say("warning: the key in model.json is not used, because JACK_BASE_URL in the environment of this \
             daemon is not the one in that file");
    }
    if model.own_key_left_out {
        say("warning: JACK_API_KEY in the environment of this daemon is not used, because the address of the \
             model comes from model.json");
    }
    let missing = model.missing(&env);
    if !missing.is_empty() {
        say(&format!(
            "error: missing or empty in the environment of this daemon, and not in model.json either: {}. \
             Jack can't reach a model without them. Set all model settings in the terminal and run \
             `jack-pilot setup` there, which can keep them for the daemon",
            missing.join(" and ")
        ));
    }
    model
}

/// The first `jack` in `PATH`. A relative entry does not count: it would mean another folder for each
/// place from which the daemon is started.
fn find_jack() -> Option<PathBuf> {
    find_jack_in(&std::env::var_os("PATH")?)
}

/// [`find_jack`] with a `PATH` of the caller's choice.
pub(crate) fn find_jack_in(path: &OsStr) -> Option<PathBuf> {
    let programs = std::env::split_paths(path).map(|dir| dir.join("jack"));
    let mut programs = programs.filter(|program| program.is_absolute());
    programs.find(|program| {
        let meta = std::fs::metadata(program);
        meta.is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// `devices` and `revoke` lock the folder for a moment if no daemon runs. That must not stop a start.
fn open_to_run(dir: &Path) -> Result<State> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(state) = admin::try_open(dir)? {
            return Ok(state);
        }
        ensure!(
            Instant::now() < deadline,
            "another daemon already uses {}",
            dir.display()
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// Not `println`, which panics when nobody reads it any more.
fn say(line: &str) {
    let _ = writeln!(io::stdout(), "{line}");
}

fn devices(dir: &Path) -> Result<()> {
    match admin::ask(dir, &Request::Devices)? {
        Reply::Devices { devices } if devices.is_empty() => say("No device is paired."),
        Reply::Devices { devices } => say(&table(&devices)),
        Reply::Failed { reason } => bail!(reason),
        _ => bail!("the daemon gave an answer that does not fit"),
    }
    Ok(())
}

fn revoke(state: StateDir, wanted: String) -> Result<()> {
    check_person(CHANGES_TRUST)?;
    let shown = printable(&wanted);
    let request = Request::Revoke { device: wanted };
    match admin::ask(&state.dir()?, &request)? {
        Reply::Revoked { device, closed } => {
            let connections = match closed {
                0 => "It was not connected.".into(),
                1 => "Its connection is closed.".into(),
                n => format!("Its {n} connections are closed."),
            };
            let (name, key) = (printable(&device.name), device.fingerprint.short());
            say(&format!("Revoked {name} ({key}). {connections}"));
            Ok(())
        }
        Reply::Ambiguous { devices } => {
            let mut lines = String::new();
            for device in &devices {
                let (name, key) = (printable(&device.name), device.fingerprint);
                let paired = date(device.paired_at);
                lines += &format!("\n  {name}  {}  paired {paired}  {key}", key.short());
            }
            bail!(
                "nothing was revoked, because {} devices match \"{shown}\":{lines}\n\
                 Name one by its fingerprint. The long form at the end is always clear.",
                devices.len()
            )
        }
        Reply::Unknown => {
            bail!("no paired device matches \"{shown}\". See: jack-pilot devices")
        }
        Reply::Failed { reason } => bail!(reason),
        _ => bail!("the daemon gave an answer that does not fit"),
    }
}

fn pair(state: StateDir) -> Result<()> {
    check_person(CHANGES_TRUST)?;
    // Or the port would stay open to the end of its time.
    end_with_the_terminal();
    let named = state.dir.is_some();
    let dir = state.dir()?;
    if pair_here(&dir)?.is_none() {
        let option = if named { " with the same --state" } else { "" };
        bail!(
            "no daemon is running for {}, and only a running one can pair a phone. Start it in another \
             terminal window with `jack-pilot run`{option}, and then run this again",
            dir.display()
        );
    }
    Ok(())
}

/// One pairing in this terminal, for whoever has checked that a person sits at it. Returns the device, which can
/// have been paired before. `None` if no daemon runs.
///
/// Ctrl-C and closing the window just end this process. The daemon notices it, refuses and closes the port.
pub(crate) fn pair_here(dir: &Path) -> Result<Option<Fingerprint>> {
    let Some(mut pairing) = Pairing::open(dir)? else {
        return Ok(None);
    };
    // Whether the cursor is still behind the question.
    let mid_line = Arc::new(AtomicBool::new(false));
    loop {
        let reply = pairing.next();
        if mid_line.swap(false, Ordering::SeqCst) {
            say("");
        }
        match reply? {
            Reply::PairingOpen { code, fingerprint } => show_code(&code, &fingerprint)?,
            Reply::MayPair { name, fingerprint } => {
                let answer = pairing.answerer()?;
                ask_person(&name, &fingerprint)?;
                mid_line.store(true, Ordering::SeqCst);
                let mid_line = mid_line.clone();
                // In a thread of its own, because the question can end without an answer.
                thread::spawn(move || {
                    let mut line = String::new();
                    let read = io::stdin().read_line(&mut line);
                    mid_line.store(!line.ends_with('\n'), Ordering::SeqCst);
                    answer(read.is_ok() && is_yes(&line));
                });
            }
            Reply::Paired {
                name,
                fingerprint,
                told,
            } => {
                let (name, key) = (printable(&name), fingerprint.short());
                say(&format!("Paired {name} ({key})."));
                if !told {
                    say(
                        "It went away before it could hear that. It is paired all the same and can \
                         connect. If you do not want that, remove it with `jack-pilot revoke`.",
                    );
                }
                return Ok(Some(fingerprint));
            }
            Reply::AlreadyPaired { name, fingerprint } => {
                let (name, key) = (printable(&name), fingerprint.short());
                say(&format!(
                    "This device is already paired, as {name} ({key}). Nothing was changed."
                ));
                return Ok(Some(fingerprint));
            }
            Reply::NotPaired { reason } => bail!("no device was added: {reason}"),
            Reply::Failed { reason } => bail!(reason),
            _ => bail!("the daemon gave an answer that does not fit"),
        }
    }
}

/// The only place that makes a real [`Place`].
fn setup(state: StateDir, undo: bool, confirm_ssh: bool) -> Result<()> {
    // Before anything is read or written.
    check_person(CHANGES_THE_MAC)?;
    end_with_the_terminal();
    let mut place = Place::real(&state.dir()?)?;
    if confirm_ssh {
        return setup::confirm_ssh(&mut place);
    }
    let mut steps = setup::steps();
    if undo {
        setup::undo(&mut place, &mut steps)
    } else {
        setup::run(&mut place, &mut steps)
    }
}

/// Ctrl-C and closing the window end this process. Whoever started it may have both ignored, as `nohup` does
/// and a shell for its background jobs.
fn end_with_the_terminal() {
    for end in [libc::SIGINT, libc::SIGHUP] {
        // SAFETY: it only takes numbers, and the default action runs no code of ours.
        unsafe { libc::signal(end, libc::SIG_DFL) };
    }
}

/// The code goes to this terminal and nowhere else. The picture comes last, so that it is on the screen
/// as a whole.
fn show_code(code: &str, mac: &Fingerprint) -> Result<()> {
    say(&format!(
        "Scan the code below with the Jack Pilot app, or paste this text into it:\n\n{code}\n\n\
         The fingerprint of this Mac is {}. The app must show the same one.\n\
         The code works once, for {} minutes. Show it to nobody. Ctrl-C ends the pairing.\n",
        mac.short(),
        pair::LIFETIME.as_secs() / 60
    ));
    // On a screen nothing gets dirty or torn, so the smallest picture is the best one.
    let picture = QrCode::with_error_correction_level(code, EcLevel::L)
        .map_err(anyhow::Error::msg)?
        .render::<Dense1x2>()
        .build();
    let columns = picture.lines().map(|l| l.chars().count()).max();
    // With the line below it and the one of the cursor.
    let needed = (columns.unwrap_or(0), picture.lines().count() + 2);
    match terminal_size() {
        Some(size) if size.0 < needed.0 || size.1 < needed.1 => say(&format!(
            "This terminal window is too small for a picture of the code: it has {} columns and {} \
             lines, and the picture needs {} and {}. Paste the text, or make the window larger and \
             start again.",
            size.0, size.1, needed.0, needed.1
        )),
        _ => {
            // Fixed black on white: with the colours of a dark terminal, many scanners cannot read it.
            for line in picture.lines() {
                say(&format!("\x1b[38;5;16;48;5;231m{line}\x1b[0m"));
            }
        }
    }
    say("Waiting for the phone ...");
    Ok(())
}

/// Columns and lines. `None` if the terminal does not tell.
fn terminal_size() -> Option<(usize, usize)> {
    // SAFETY: the struct has only numbers, for which zero is valid.
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: the place is valid during the call.
    let result = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) };
    let known = result == 0 && size.ws_col > 0 && size.ws_row > 0;
    known.then_some((size.ws_col.into(), size.ws_row.into()))
}

fn ask_person(name: &str, key: &Fingerprint) -> Result<()> {
    let mut out = io::stdout();
    let (name, key) = (quoted(name), key.short());
    write!(
        out,
        "{name} wants to pair. Its key {key}. Allow this phone? "
    )?;
    out.flush()?;
    drop_what_was_typed()?;
    write!(out, "[y/N] ")?;
    out.flush()?;
    Ok(())
}

/// What was typed before anybody could read a question is not an answer to it.
pub(crate) fn drop_what_was_typed() -> Result<()> {
    // SAFETY: it only takes numbers.
    let dropped = unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
    ensure!(dropped == 0, "cannot ask in this terminal");
    Ok(())
}

/// Asks in this terminal and reads one line, of which the terminal shows nothing. Empty at the end of the input.
pub(crate) fn ask_unseen(question: &str) -> Result<String> {
    extern "C" {
        fn readpassphrase(
            question: *const c_char,
            line: *mut c_char,
            size: usize,
            flags: c_int,
        ) -> *mut c_char;
    }
    /// `RPP_REQUIRE_TTY`
    const ONLY_A_TERMINAL: c_int = 2;
    // The terminal takes no longer line.
    let mut line = [0_u8; 1024];
    let question = CString::new(question)?;
    // This function of the system, because it lets the terminal show again what is typed also if Ctrl-C ends this
    // process. And it drops what was typed before the question.
    // SAFETY: the question ends with a zero byte, and the line has the size that is given.
    let read = unsafe {
        readpassphrase(
            question.as_ptr(),
            line.as_mut_ptr().cast(),
            line.len(),
            ONLY_A_TERMINAL,
        )
    };
    ensure!(!read.is_null(), "cannot ask in this terminal");
    let line = CStr::from_bytes_until_nul(&line).context("cannot read from this terminal")?;
    // What is longer is cut off.
    ensure!(
        line.count_bytes() < 1000,
        "this is too long for what was asked"
    );
    // The error of the standard library would say where the mistake is.
    let line = line.to_str().ok();
    Ok(line.context("what was typed is not UTF-8")?.into())
}

/// Only this one letter. `Y` and `yes` are a no, like everything else: whoever meant it can start again,
/// and whoever did not has lost nothing.
pub(crate) fn is_yes(line: &str) -> bool {
    line.strip_suffix('\n') == Some("y")
}

/// A name that a device chose, short enough to leave the rest of the line on the screen, and without a
/// quotation mark that could end it early.
pub(crate) fn quoted(name: &str) -> String {
    const LONGEST: usize = 40;
    let name = printable(name.trim()).replace('"', "\\\"");
    let mut short: String = name.chars().take(LONGEST).collect();
    if short.len() < name.len() {
        short.push('…');
    }
    format!("\"{short}\"")
}

fn table(devices: &[Listed]) -> String {
    let title = ["NAME", "FINGERPRINT", "PAIRED", "LAST SEEN", "CONNECTED"];
    let mut rows = vec![title.map(String::from)];
    rows.extend(devices.iter().map(|d| {
        [
            printable(&d.name),
            d.fingerprint.short(),
            date(d.paired_at),
            d.last_seen.map_or("never".into(), date),
            if d.connected { "yes" } else { "no" }.into(),
        ]
    }));
    let width = |column: usize| rows.iter().map(|r| r[column].chars().count()).max();
    let widths = [0, 1, 2, 3, 4].map(|column| width(column).unwrap_or(0));
    let lines = rows.iter().map(|row| {
        let cells = row.iter().zip(widths);
        let cells: Vec<_> = cells.map(|(text, w)| format!("{text:<w$}")).collect();
        cells.join("  ").trim_end().to_string()
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// Milliseconds since the Unix epoch, in the time zone of this Mac.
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

/// For every command that changes which devices are trusted or how this Mac is set up: only a person may run
/// it. `why` is the beginning of the sentence that refuses.
///
/// This is a safety net against a Jack that runs such a command by itself, and not a full defence.
/// Jack's tools run as the same user. So they can also open a terminal of their own and leave their
/// parents behind, talk to the socket directly or change the files.
fn check_person(why: &str) -> Result<()> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "{why}, so it only runs in a terminal, without a pipe or a file for its input or output"
    );
    // SAFETY: getppid takes no arguments, touches no memory and cannot fail.
    refuse_below_jack(unsafe { libc::getppid() }, why)
}

/// Also refuses if it cannot tell.
fn refuse_below_jack(parent: i32, why: &str) -> Result<()> {
    let jack = is_below_jack(parent).with_context(|| {
        format!("{why}, and it cannot tell what started it. Try again in a new terminal window")
    })?;
    ensure!(
        !jack,
        "{why}, so it does not run from Jack. Use a terminal window of your own"
    );
    Ok(())
}

/// Whether any parent, up to the first process of the system, is a program called `jack`.
///
/// Both names of a program count: the one it was started by and the one its file has now. Neither shows
/// that it was started through a symlink with another name.
fn is_below_jack(parent: i32) -> Result<bool> {
    let mut pid = parent;
    for _ in 0..MAX_ANCESTORS {
        if pid <= 1 {
            return Ok(false);
        }
        let (parent, name) = parent_and_name(pid)?;
        let file = file_name(pid)?;
        if [name, file].iter().any(|n| n.eq_ignore_ascii_case("jack")) {
            return Ok(true);
        }
        pid = parent;
    }
    bail!("the list of parent processes has no end")
}

pub(crate) fn parent_and_name(pid: i32) -> Result<(i32, String)> {
    // SAFETY: the struct has only numbers, for which zero is valid.
    let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
    let size = size_of_val(&info) as i32;
    let buffer = (&raw mut info).cast();
    // The short form, because the long one is refused for a process of another user, and the `login`
    // between a terminal window and its shell is one.
    // SAFETY: the buffer is valid for `size` bytes.
    let filled = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO, 0, buffer, size) };
    if filled != size {
        return Err(io::Error::last_os_error()).with_context(|| format!("no process {pid}"));
    }
    let name = text(&info.pbsi_comm);
    let parent = i32::try_from(info.pbsi_ppid).context("a process number is out of range")?;
    Ok((parent, name))
}

fn file_name(pid: i32) -> Result<String> {
    let program = program_of(pid)?;
    let name = program.file_name().unwrap_or_default();
    Ok(name.to_string_lossy().into_owned())
}

/// The full path of the program that a process runs.
pub(crate) fn program_of(pid: i32) -> Result<PathBuf> {
    let mut path: [c_char; libc::PROC_PIDPATHINFO_MAXSIZE as usize] =
        [0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is valid for its whole size.
    let length =
        unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), size_of_val(&path) as u32) };
    if length <= 0 {
        let error = io::Error::last_os_error();
        return Err(error).with_context(|| format!("the program of process {pid} is not known"));
    }
    Ok(text(&path).into())
}

/// When a process started, by the clock of that moment. This also works for a process of another user, for
/// which `proc_pidinfo` refuses it.
pub(crate) fn started(pid: i32) -> Result<SystemTime> {
    // `struct kinfo_proc` of macOS on 64 bits, which `libc` does not have. It begins with the time: the
    // seconds in 8 bytes and the microseconds in 4.
    const SIZE: usize = 648;
    const PID_AT: usize = 40;
    let mut info = [0u8; SIZE];
    let mut size = SIZE;
    let mut name = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    // SAFETY: both buffers are valid for the sizes that are given, and nothing is written to the system.
    let result = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            name.len() as u32,
            info.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        let error = io::Error::last_os_error();
        return Err(error).with_context(|| format!("the start of process {pid} is not known"));
    }
    let number = |at: usize| i32::from_ne_bytes([0, 1, 2, 3].map(|i| info[at + i]));
    // No such process gives a size of zero. Another layout would have another number here.
    ensure!(
        size == SIZE && number(PID_AT) == pid,
        "the start of process {pid} is not known"
    );
    let seconds = i64::from_ne_bytes([0, 1, 2, 3, 4, 5, 6, 7].map(|i| info[i]));
    let (seconds, micros) = (u64::try_from(seconds)?, u32::try_from(number(8))?);
    ensure!(
        seconds > 0 && micros < 1_000_000,
        "the start of process {pid} is not known"
    );
    Ok(SystemTime::UNIX_EPOCH + Duration::new(seconds, micros * 1000))
}

/// Up to the first zero byte. A name that fills its place has none.
fn text(chars: &[c_char]) -> String {
    let bytes: Vec<u8> = chars.iter().map(|c| *c as u8).collect();
    match CStr::from_bytes_until_nul(&bytes) {
        Ok(text) => text.to_string_lossy().into_owned(),
        Err(_) => String::from_utf8_lossy(&bytes).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use super::*;

    #[test]
    fn pair_only_a_small_y_is_a_yes() {
        assert!(is_yes("y\n"));
        for no in [
            "", "\n", "y", "Y\n", "yes\n", "n\n", " y\n", "y \n", "yy\n", "ye\n",
        ] {
            assert!(!is_yes(no), "{no:?}");
        }
    }

    #[test]
    fn pair_a_name_cannot_disguise_the_question() {
        assert_eq!(quoted("My Android"), "\"My Android\"");
        assert_eq!(
            quoted("A\r\u{1b}[2K\u{202e}"),
            "\"A\\u000d\\u001b[2K\\u202e\""
        );
        assert_eq!(quoted("A\" wants"), "\"A\\\" wants\"");
        let long = quoted(&"a".repeat(64));
        assert_eq!(long, format!("\"{}…\"", "a".repeat(40)));
    }

    /// A terminal of its own for the test below in a second process. Returns that process and this end of it.
    fn asks_in_a_terminal(answer: &Path) -> (std::process::Child, std::fs::File) {
        use std::os::fd::{FromRawFd, OwnedFd};
        use std::os::unix::process::CommandExt;

        let (mut ours, mut theirs) = (0, 0);
        let null = std::ptr::null_mut::<libc::c_void>();
        // SAFETY: both numbers are valid places, and nothing else is asked for.
        let opened = unsafe {
            libc::openpty(
                &mut ours,
                &mut theirs,
                null.cast(),
                null.cast(),
                null.cast(),
            )
        };
        assert_eq!(opened, 0);
        // SAFETY: both were just opened, and nothing else owns them.
        let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) };
        // SAFETY: as above, and it only takes numbers.
        unsafe { libc::fcntl(ours.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "cli::tests::child_asks_unseen",
                "--ignored",
                "--nocapture",
            ])
            .env(ANSWER, answer)
            .stdin(theirs.try_clone().unwrap())
            .stdout(theirs.try_clone().unwrap())
            .stderr(theirs);
        // SAFETY: all calls are allowed between fork and exec. The terminal becomes the one of the new process.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                interrupts(libc::SIG_BLOCK);
                match libc::ioctl(0, libc::TIOCSCTTY.into(), 0) {
                    0 => Ok(()),
                    _ => Err(io::Error::last_os_error()),
                }
            });
        }
        let child = command.spawn().unwrap();
        (child, ours.into())
    }

    const ANSWER: &str = "JACK_PILOT_TEST_ANSWER";
    const UNSEEN: &str = "tk_invented0token0for0tests";

    /// Lets this thread, and those that it starts, take Ctrl-C or not.
    fn interrupts(how: c_int) {
        // SAFETY: the set has only numbers, for which zero is valid, and it is valid during the calls.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGINT);
            libc::pthread_sigmask(how, &set, std::ptr::null_mut());
        }
    }

    /// Whether the terminal shows what is typed.
    fn shows(terminal: &std::fs::File) -> bool {
        // SAFETY: the struct has only numbers, for which zero is valid, and the place is valid during the call.
        unsafe {
            let mut now: libc::termios = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(terminal.as_raw_fd(), &mut now), 0);
            now.c_lflag & libc::ECHO != 0
        }
    }

    /// What the terminal shows up to this text.
    fn read_up_to(terminal: &mut std::fs::File, text: &str) -> String {
        let mut shown = Vec::new();
        while !String::from_utf8_lossy(&shown).contains(text) {
            let mut byte = [0];
            io::Read::read_exact(terminal, &mut byte).unwrap();
            shown.push(byte[0]);
        }
        String::from_utf8_lossy(&shown).into_owned()
    }

    /// Without this the process can't end: macOS lets it wait until somebody has read what it wrote.
    fn read_to_the_end(mut terminal: std::fs::File) -> String {
        let mut shown = Vec::new();
        // The end can be an error here.
        let _ = io::Read::read_to_end(&mut terminal, &mut shown);
        String::from_utf8_lossy(&shown).into_owned()
    }

    #[test]
    fn setup_what_is_typed_unseen_is_not_shown() {
        let dir = tempfile::tempdir().unwrap();
        let answer = dir.path().join("answer");
        let (mut child, mut terminal) = asks_in_a_terminal(&answer);
        read_up_to(&mut terminal, "The token: ");
        assert!(!shows(&terminal));
        terminal
            .write_all(format!("{UNSEEN}\n").as_bytes())
            .unwrap();
        let shown = read_to_the_end(terminal);
        assert!(child.wait().unwrap().success());
        assert!(shown.contains("asked"), "{shown}");
        assert_eq!(std::fs::read_to_string(&answer).unwrap(), UNSEEN);
        assert!(!shown.contains("tk_"), "{shown}");
    }

    #[test]
    fn setup_ctrl_c_at_an_unseen_question_leaves_a_terminal_that_shows() {
        use std::os::unix::process::ExitStatusExt;
        let dir = tempfile::tempdir().unwrap();
        let answer = dir.path().join("answer");
        let (mut child, mut terminal) = asks_in_a_terminal(&answer);
        read_up_to(&mut terminal, "The token: ");
        assert!(!shows(&terminal));
        terminal.write_all(b"tk_\x03").unwrap();
        let same = terminal.try_clone().unwrap();
        let shown = thread::spawn(move || read_to_the_end(terminal));
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGINT));
        assert!(shows(&same), "it still hides what is typed");
        assert!(!answer.exists());
        let shown = shown.join().unwrap();
        assert!(!shown.contains("tk_"), "{shown}");
    }

    #[test]
    #[ignore = "runs in a second process, started by the tests above"]
    fn child_asks_unseen() {
        let Some(answer) = std::env::var_os(ANSWER) else {
            return;
        };
        end_with_the_terminal();
        // The setup asks in its only thread, which gets the signal of Ctrl-C. Here the others don't take it.
        interrupts(libc::SIG_UNBLOCK);
        let typed = ask_unseen("The token: ").unwrap();
        std::fs::write(answer, typed).unwrap();
        say("asked");
    }

    #[test]
    fn setup_the_start_of_a_process_is_known_also_for_one_of_root() {
        // Its own start, as the call says it that only works for processes of the same user.
        let pid = std::process::id() as i32;
        // SAFETY: the struct has only numbers, for which zero is valid, and the buffer has its size.
        let info = unsafe {
            let mut info: libc::proc_bsdinfo = std::mem::zeroed();
            let size = size_of_val(&info) as i32;
            let buffer = (&raw mut info).cast();
            let filled = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, buffer, size);
            assert_eq!(filled, size);
            info
        };
        let own = Duration::new(info.pbi_start_tvsec, info.pbi_start_tvusec as u32 * 1000);
        assert_eq!(started(pid).unwrap(), SystemTime::UNIX_EPOCH + own);

        // launchd belongs to root and is older than everything else.
        assert_eq!(program_of(1).unwrap(), Path::new("/sbin/launchd"));
        assert!(started(1).unwrap() < started(pid).unwrap());
        assert!(started(i32::MAX).is_err());
    }

    #[test]
    fn admin_trust_commands_refuse_if_the_parents_are_not_known() {
        // Far above the highest number that macOS gives to a process.
        let error = refuse_below_jack(i32::MAX, CHANGES_TRUST).unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("cannot tell what started it"), "{error}");
        // The first process of the system has no parent to ask about.
        refuse_below_jack(1, CHANGES_TRUST).unwrap();
    }
}
