//! The command line.

use std::ffi::{c_char, CStr};
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Parser, Subcommand};
use tokio::signal::unix::{signal, SignalKind};

use crate::admin::{self, printable, Admin, Listed, Reply, Request, Socket};
use crate::control;
use crate::jack::guard;
use crate::net::{Entrance, Options};
use crate::session::{Manager, Settings, Times};
use crate::state::State;

/// More parents than any real process has.
const MAX_ANCESTORS: usize = 1000;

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
    /// Jack runs this before every tool call; people never do.
    #[command(hide = true)]
    Guard {
        /// The git to ask about a repository.
        #[arg(long)]
        git: PathBuf,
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
    let result = match Cli::parse().command {
        Command::Run { state } => state.dir().and_then(|dir| run(&dir)),
        Command::Devices { state } => state.dir().and_then(|dir| devices(&dir)),
        Command::Revoke { device, state } => revoke(state, device),
        Command::Guard { git } => return guard::run(&git),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // Not `eprintln`, which panics when nobody reads it any more.
            let _ = writeln!(io::stderr(), "error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(dir: &Path) -> Result<()> {
    let state = open_to_run(dir)?;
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
        guard: std::env::current_exe()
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
        let manager = Manager::open(settings, &state)?;
        let handler = move |connection| control::handle(connection, manager.clone());
        let entrance = Entrance::open(&state, Options::new(state.config(), handler)).await?;
        let admin = Admin::open(socket, &state, entrance.live())?;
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
        admin.close().await;
        entrance.close().await;
        Ok(())
    });
    // Not by dropping it, which would wait for a start of Jack that hangs.
    runtime.shutdown_timeout(Duration::from_secs(1));
    ended
}

/// The first `jack` in `PATH`. A relative entry does not count: it would mean another folder for each
/// place from which the daemon is started.
fn find_jack() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let programs = std::env::split_paths(&path).map(|dir| dir.join("jack"));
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
    check_person()?;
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
        Reply::Devices { .. } => bail!("the daemon gave an answer that does not fit"),
    }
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

/// For every command that changes which devices are trusted: only a person may run it.
///
/// This is a safety net against a Jack that runs such a command by itself, and not a full defence.
/// Jack's tools run as the same user. So they can also open a terminal of their own and leave their
/// parents behind, talk to the socket directly or change the files.
fn check_person() -> Result<()> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "this command changes which devices are trusted, so it only runs in a terminal, without a pipe \
         or a file for its input or output"
    );
    // SAFETY: getppid takes no arguments, touches no memory and cannot fail.
    refuse_below_jack(unsafe { libc::getppid() })
}

/// Also refuses if it cannot tell.
fn refuse_below_jack(parent: i32) -> Result<()> {
    let jack = is_below_jack(parent).context(
        "this command changes which devices are trusted, and it cannot tell what started it. Try again \
         in a new terminal window",
    )?;
    ensure!(
        !jack,
        "this command changes which devices are trusted, so it does not run from Jack. Use a terminal \
         window of your own"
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

fn parent_and_name(pid: i32) -> Result<(i32, String)> {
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
    let mut path: [c_char; libc::PROC_PIDPATHINFO_MAXSIZE as usize] =
        [0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is valid for its whole size.
    let length =
        unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), size_of_val(&path) as u32) };
    if length <= 0 {
        let error = io::Error::last_os_error();
        return Err(error).with_context(|| format!("the program of process {pid} is not known"));
    }
    let path = text(&path);
    let name = Path::new(&path).file_name().unwrap_or_default();
    Ok(name.to_string_lossy().into_owned())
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
    use super::*;

    #[test]
    fn admin_trust_commands_refuse_if_the_parents_are_not_known() {
        // Far above the highest number that macOS gives to a process.
        let error = refuse_below_jack(i32::MAX).unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("cannot tell what started it"), "{error}");
        // The first process of the system has no parent to ask about.
        refuse_below_jack(1).unwrap();
    }
}
