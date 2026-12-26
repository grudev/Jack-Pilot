//! The daemon as a launchd agent of this user: it starts at login and again after a crash.
//!
//! launchd is only asked whether it knows the label, for the number of the process and for the last exit
//! code. Its output is no stable interface, so what cannot be read counts as unknown.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions, Permissions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};

use crate::admin;
use crate::cli::find_jack_in;
use crate::state::State;

/// The label of the daemon that people use.
pub const LABEL: &str = "dev.jackpilot.daemon";
/// In the state folder, what the daemon writes to standard output and error.
pub const LOG: &str = "daemon.log";

const LAUNCHCTL: &str = "/bin/launchctl";
const PLUTIL: &str = "/usr/bin/plutil";
/// For one call of one of the two.
const CALL_TIME: Duration = Duration::from_secs(30);
/// For launchd to forget a job and for its process to end. It kills one that takes too long.
const STOP_TIME: Duration = Duration::from_secs(40);
/// For a new program to answer.
const REPLACE_TIME: Duration = Duration::from_secs(30);
/// For one answer of the daemon: at least so long, also when the time of `check` is up, or a healthy one
/// could pass for silent.
const ANSWER_TIME: (Duration, Duration) = (Duration::from_millis(500), Duration::from_secs(2));
const PAUSE: Duration = Duration::from_millis(50);
/// What a program at login cannot read, because macOS would have to ask the person first.
const GUARDED: [&str; 3] = ["Documents", "Desktop", "Downloads"];
/// Where Homebrew puts programs.
const EXTRA_PATH: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];
const SYSTEM_PATH: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];
/// With which `launchctl print` says that the label, or the whole domain, is not there.
const UNKNOWN: [i32; 3] = [112, 113, 125];

/// Which logins start the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    /// A login at the screen.
    Screen,
    /// launchd's `Background` session, which needs no screen.
    Background,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    NotInstalled,
    /// The plist is there, but launchd does not know the label.
    NotLoaded,
    Running {
        pid: u32,
    },
    NotRunning {
        /// `None` if it never ended, or if launchd's answer cannot be read.
        last_exit: Option<i32>,
    },
}

#[derive(Clone, Debug)]
pub struct Agent {
    pub label: String,
    /// Of the plist.
    pub folder: PathBuf,
    /// The `jack-pilot` program. Nothing may change it while the daemon runs, see [`Self::replace_program`].
    pub program: PathBuf,
    /// The state folder of the daemon.
    pub state: PathBuf,
    /// Where `jack` is looked for, in the form of `PATH`. The agent's own `PATH` is made from what is found.
    pub path: OsString,
    pub session: Session,
    /// More environment variables, only for tests.
    pub extra_env: Vec<(String, String)>,
}

/// What launchd says about a label that it knows.
struct Job {
    pid: Option<u32>,
    last_exit: Option<i32>,
}

impl Agent {
    /// The agent that people use, with `jack` from the `PATH` of whoever calls this.
    pub fn real(program: PathBuf, state: PathBuf) -> Result<Self> {
        let mut agent = Self::named(LABEL, Self::real_folder()?);
        agent.program = program;
        agent.state = state;
        agent.path = std::env::var_os("PATH").unwrap_or_default();
        Ok(agent)
    }

    /// `~/Library/LaunchAgents`.
    pub fn real_folder() -> Result<PathBuf> {
        Ok(home()?.join("Library/LaunchAgents"))
    }

    /// Enough to start, stop, remove and look at an agent. To install one or to replace its program, the
    /// other fields are needed too.
    pub fn named(label: &str, folder: PathBuf) -> Self {
        Self {
            label: label.into(),
            folder,
            program: PathBuf::new(),
            state: PathBuf::new(),
            path: OsString::new(),
            session: Session::Screen,
            extra_env: Vec::new(),
        }
    }

    /// The agent as its plist describes it, without `path` and `extra_env`.
    pub fn installed(label: &str, folder: PathBuf) -> Result<Self> {
        let mut agent = Self::named(label, folder);
        let plist = agent.plist_path()?;
        ensure!(
            plist.try_exists()?,
            "{label} is not installed: there is no {}",
            plist.display()
        );
        let value = |key: &str| -> Result<PathBuf> {
            let text = extract(&plist, key)?
                .with_context(|| format!("{} has no {key}", plist.display()))?;
            Ok(text.into())
        };
        agent.program = value("ProgramArguments.0")?;
        agent.state = value("ProgramArguments.3")?;
        agent.session = session_of(&plist)?;
        Ok(agent)
    }

    /// The text of the plist. An error without `jack`, or if a value cannot be written there.
    pub fn plist(&self) -> Result<String> {
        ensure!(
            self.program.is_absolute() && self.state.is_absolute(),
            "the paths of the program and of the state folder have to be full ones"
        );
        let path = agent_path(&self.path)?;
        let program = xml(self.program.as_os_str())?;
        let state = xml(self.state.as_os_str())?;
        let log = xml(self.state.join(LOG).as_os_str())?;
        let label = xml(OsStr::new(&self.label))?;
        let mut env = format!(
            "\t\t<key>PATH</key>\n\t\t<string>{}</string>\n",
            xml(&path)?
        );
        for (name, value) in &self.extra_env {
            let (name, value) = (xml(OsStr::new(name))?, xml(OsStr::new(value))?);
            env += &format!("\t\t<key>{name}</key>\n\t\t<string>{value}</string>\n");
        }
        let session = match self.session {
            Session::Screen => "",
            Session::Background => {
                "\t<key>LimitLoadToSessionType</key>\n\t<string>Background</string>\n"
            }
        };
        Ok(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
             \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n\
             \t<key>Label</key>\n\t<string>{label}</string>\n\
             \t<key>ProgramArguments</key>\n\t<array>\n\
             \t\t<string>{program}</string>\n\t\t<string>run</string>\n\
             \t\t<string>--state</string>\n\t\t<string>{state}</string>\n\t</array>\n\
             \t<key>RunAtLoad</key>\n\t<true/>\n\
             \t<key>KeepAlive</key>\n\t<true/>\n\
             \t<key>StandardOutPath</key>\n\t<string>{log}</string>\n\
             \t<key>StandardErrorPath</key>\n\t<string>{log}</string>\n\
             \t<key>EnvironmentVariables</key>\n\t<dict>\n{env}\t</dict>\n\
             {session}</dict>\n</plist>\n"
        ))
    }

    /// Writes the plist and starts the agent. An agent that is there is stopped first.
    pub fn install(&self) -> Result<()> {
        // Everything that can be refused is checked while an older daemon still runs.
        check_program(&self.program)?;
        refuse_bad_place(&self.program, &home()?)?;
        let plist = self.plist()?;
        let path = self.plist_path()?;
        let was_loaded = self.loaded()?.is_some();

        self.stop()?;
        let written =
            prepare_state(&self.state).and_then(|()| write_plist(&self.folder, &path, &plist));
        if let Err(e) = written {
            if was_loaded {
                let _ = self.start();
            }
            return Err(e);
        }
        self.start()
    }

    /// Stops the agent and deletes its plist. Fine if there is nothing.
    pub fn remove(&self) -> Result<()> {
        self.stop()?;
        remove_if_there(&self.plist_path()?)
    }

    /// Loads the agent, or starts its process again if it is loaded and does not run.
    pub fn start(&self) -> Result<()> {
        if let Some((target, job)) = self.loaded()? {
            if job.pid.is_none() {
                launchctl(&["kickstart".as_ref(), target.as_ref()])?;
            }
            return Ok(());
        }
        let plist = self.plist_path()?;
        ensure!(plist.try_exists()?, "{} is not installed", self.label);
        let session = session_of(&plist)?;
        let domain = domain(session);
        let args = ["bootstrap".as_ref(), domain.as_ref(), plist.as_os_str()];
        launchctl(&args).with_context(|| match session {
            Session::Screen => {
                "without a login at the screen, only a background agent can start".into()
            }
            Session::Background => format!("cannot load {}", self.label),
        })
    }

    /// Takes the agent out of launchd and waits until its process has ended. The plist stays, so the next
    /// login starts it again.
    pub fn stop(&self) -> Result<()> {
        while let Some((target, job)) = self.loaded()? {
            let deadline = Instant::now() + STOP_TIME;
            // It can fail although it works, so what counts is what launchd knows afterwards.
            let asked = launchctl(&["bootout".as_ref(), target.as_ref()]);
            loop {
                let known = job_at(&target)?.is_some();
                if !known && !job.pid.is_some_and(is_alive) {
                    break;
                }
                if Instant::now() > deadline {
                    asked?;
                    bail!("{} does not stop", self.label);
                }
                thread::sleep(PAUSE);
            }
        }
        Ok(())
    }

    pub fn status(&self) -> Result<Status> {
        Ok(match self.loaded()? {
            Some((_, job)) => match job.pid {
                Some(pid) => Status::Running { pid },
                None => Status::NotRunning {
                    last_exit: job.last_exit,
                },
            },
            None if self.plist_path()?.try_exists()? => Status::NotLoaded,
            None => Status::NotInstalled,
        })
    }

    /// That the agent runs and that the daemon answers on its socket, waiting for both at most `limit`.
    pub fn check(&self, limit: Duration) -> Result<()> {
        let deadline = Instant::now() + limit;
        loop {
            let status = self.status()?;
            let running = matches!(status, Status::Running { .. });
            let left = deadline.saturating_duration_since(Instant::now());
            if running
                && admin::daemon_answers(&self.state, left.clamp(ANSWER_TIME.0, ANSWER_TIME.1))
            {
                return Ok(());
            }
            if left.is_zero() {
                ensure!(running, "{} does not run: {status:?}", self.label);
                bail!("{} runs, but the daemon does not answer", self.label);
            }
            thread::sleep(PAUSE);
        }
    }

    /// Stops the daemon, puts `new` in the place of its program and starts it. A running daemon uses its own
    /// file to guard every tool call, so the file must never change under it. If the new program does not
    /// answer, the old one comes back: a Mac that is only reached from afar must not end up without a daemon.
    pub fn replace_program(&self, new: &Path) -> Result<()> {
        self.replace_program_within(new, REPLACE_TIME)
    }

    /// [`Self::replace_program`] with another time for the new program to answer.
    pub fn replace_program_within(&self, new: &Path, limit: Duration) -> Result<()> {
        let installed = Self::installed(&self.label, self.folder.clone())?;
        ensure!(
            installed.program == self.program && installed.state == self.state,
            "the installed agent runs {} with the state folder {}",
            installed.program.display(),
            installed.state.display()
        );
        check_program(&self.program)?;
        let meta = std::fs::metadata(new)
            .with_context(|| format!("cannot read the new program {}", new.display()))?;
        ensure!(
            meta.is_file() && meta.permissions().mode() & 0o111 != 0,
            "{} is not a program",
            new.display()
        );

        let beside = |ending: &str| {
            let mut name = self.program.clone().into_os_string();
            name.push(ending);
            PathBuf::from(name)
        };
        let (fresh, old) = (beside(".new"), beside(".old"));
        // Both names are cleared below, and the file to take must not go with them.
        for name in [&fresh, &old] {
            ensure!(
                !is_same_file(new, name),
                "{} has a name that is used while the program is replaced. Move it elsewhere",
                new.display()
            );
        }
        // While the daemon still runs: what cannot be cleared away stops nothing.
        remove_if_there(&old)?;
        let copied = copy_program(new, &fresh);
        if copied.is_err() {
            let _ = std::fs::remove_file(&fresh);
        }
        copied?;

        let mut changed = false;
        let taken = (|| {
            self.stop()?;
            // It would answer in place of the new one.
            ensure!(
                !admin::daemon_answers(&self.state, Duration::from_secs(2)),
                "another daemon uses {}",
                self.state.display()
            );
            // A second name and then one rename, so that there is a program at every moment.
            std::fs::hard_link(&self.program, &old).context("cannot keep the old program")?;
            std::fs::rename(&fresh, &self.program)
                .context("cannot put the new program in place")?;
            changed = true;
            sync_folder(&self.program)?;
            self.start()?;
            self.check(limit)
        })();

        let Err(why) = taken else {
            // The new one runs. A leftover does no harm.
            let _ = std::fs::remove_file(&old);
            return Ok(());
        };
        let _ = std::fs::remove_file(&fresh);
        let back = (|| {
            // Also if this fails, the old program has to be in its place for the next start.
            let stopped = self.stop();
            let restored = if changed {
                std::fs::rename(&old, &self.program)
                    .context("cannot put the old program back")
                    .and_then(|()| sync_folder(&self.program))
            } else {
                remove_if_there(&old)
            };
            // Whatever failed until here: without a start there is no daemon at all.
            self.start()?;
            self.check(REPLACE_TIME)?;
            // Otherwise it can be the new one that answers.
            stopped.and(restored)
        })();
        match back {
            Ok(()) => Err(why.context("the new program was not taken, the old one runs again")),
            Err(e) => Err(why.context(format!(
                "the new program was not taken, and going back to the old one failed too ({e:#})"
            ))),
        }
    }

    fn plist_path(&self) -> Result<PathBuf> {
        let label = self.label.as_bytes();
        ensure!(
            label.first().is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(b)),
            "this label cannot be used"
        );
        Ok(self.folder.join(format!("{}.plist", self.label)))
    }

    /// Where launchd has the label, if it has it. Both domains, so that no other call needs to know which
    /// session the agent was installed for.
    fn loaded(&self) -> Result<Option<(String, Job)>> {
        self.plist_path()?;
        for session in [Session::Screen, Session::Background] {
            let target = format!("{}/{}", domain(session), self.label);
            if let Some(job) = job_at(&target)? {
                return Ok(Some((target, job)));
            }
        }
        Ok(None)
    }
}

fn home() -> Result<PathBuf> {
    let home = std::env::home_dir().filter(|h| h.is_absolute());
    home.context("cannot find the home folder")
}

fn domain(session: Session) -> String {
    // SAFETY: geteuid takes no arguments, touches no memory and cannot fail.
    let user = unsafe { libc::geteuid() };
    match session {
        Session::Screen => format!("gui/{user}"),
        Session::Background => format!("user/{user}"),
    }
}

/// The folder of `jack`, then the places where other programs usually are.
fn agent_path(search: &OsStr) -> Result<OsString> {
    let jack = find_jack_in(search).context(
        "there is no program `jack` in the PATH, so the daemon could not start a session. Install Jack, or \
         run this with the folder of `jack` in PATH",
    )?;
    let jack = jack.parent().context("jack has no folder")?;
    let extra = EXTRA_PATH.map(Path::new).into_iter().filter(|p| p.is_dir());
    let mut folders = vec![jack];
    for folder in extra.chain(SYSTEM_PATH.map(Path::new)) {
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    std::env::join_paths(folders).context("the folder of jack cannot be in a PATH")
}

/// Escaped for a text in the plist.
fn xml(text: &OsStr) -> Result<String> {
    let text = text.to_str().filter(|t| {
        !t.chars()
            .any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}'))
    });
    let text = text.context(
        "a path or a value has a control character or is not UTF-8, so it cannot be in a plist",
    )?;
    Ok(text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;"))
}

fn check_program(program: &Path) -> Result<()> {
    ensure!(
        program.is_absolute(),
        "the path of the program has to be a full one"
    );
    let meta = std::fs::symlink_metadata(program)
        .with_context(|| format!("cannot read the program {}", program.display()))?;
    ensure!(
        !meta.is_symlink(),
        "{} is a symlink; name the program itself",
        program.display()
    );
    ensure!(
        meta.is_file() && meta.permissions().mode() & 0o111 != 0,
        "{} is not a program",
        program.display()
    );
    Ok(())
}

fn refuse_bad_place(program: &Path, home: &Path) -> Result<()> {
    let real = std::fs::canonicalize(program)
        .with_context(|| format!("cannot read the program {}", program.display()))?;
    // By the file and not by its name, which can be written in capitals or not.
    let identity = |path: &Path| std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()));
    let guarded = GUARDED.map(|name| (name, identity(&home.join(name))));
    let better = "Put it in ~/.local/bin, for example, and install it from there";
    for folder in real.ancestors().skip(1) {
        let here = identity(folder);
        if let Some((name, _)) = guarded.iter().find(|(_, g)| g.is_some() && *g == here) {
            bail!(
                "{} is below ~/{name}, where macOS lets no program read at login without asking. {better}",
                program.display()
            );
        }
        let target = folder.file_name() == Some("target".as_ref());
        ensure!(
            !target && !folder.join(".rustc_info.json").exists(),
            "{} is in a build folder of cargo, where the next build would replace it under the running \
             daemon. {better}",
            program.display()
        );
    }
    Ok(())
}

/// The state folder as the daemon creates it, and its log before launchd makes one that others can read.
fn prepare_state(dir: &Path) -> Result<()> {
    drop(State::open(dir)?);
    let path = dir.join(LOG);
    let failed = || format!("cannot create {}", path.display());
    let mut options = OpenOptions::new();
    options.append(true).create(true).mode(0o600);
    let log = options.custom_flags(libc::O_NOFOLLOW).open(&path);
    let log = log.with_context(failed)?;
    log.set_permissions(Permissions::from_mode(0o600))
        .with_context(failed)
}

/// A new file beside it and then a rename, so that launchd never reads half of one.
fn write_plist(folder: &Path, path: &Path, text: &str) -> Result<()> {
    std::fs::create_dir_all(folder)
        .with_context(|| format!("cannot create {}", folder.display()))?;
    let fresh = path.with_extension(format!("plist.tmp{}", std::process::id()));
    let written = (|| {
        remove_if_there(&fresh)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&fresh)?;
        file.write_all(text.as_bytes())?;
        // Whatever the umask is.
        file.set_permissions(Permissions::from_mode(0o644))?;
        file.sync_all()?;
        std::fs::rename(&fresh, path)?;
        sync_folder(path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
    written.with_context(|| format!("cannot write {}", path.display()))
}

/// Whether `given`, or what it links to, is what has the name `name`. By device and inode, because one file
/// can be written in several ways.
fn is_same_file(given: &Path, name: &Path) -> bool {
    let identity = |meta: std::io::Result<std::fs::Metadata>| meta.ok().map(|m| (m.dev(), m.ino()));
    let there = identity(std::fs::symlink_metadata(name));
    there.is_some()
        && [std::fs::metadata(given), std::fs::symlink_metadata(given)]
            .into_iter()
            .any(|meta| identity(meta) == there)
}

fn copy_program(from: &Path, to: &Path) -> Result<()> {
    let failed = || format!("cannot copy {} to {}", from.display(), to.display());
    remove_if_there(to)?;
    std::fs::copy(from, to).with_context(failed)?;
    std::fs::set_permissions(to, Permissions::from_mode(0o755)).with_context(failed)?;
    File::open(to)
        .and_then(|file| file.sync_all())
        .with_context(failed)
}

fn sync_folder(of: &Path) -> Result<()> {
    let folder = of.parent().context("a file without a folder")?;
    File::open(folder)
        .and_then(|folder| folder.sync_all())
        .with_context(|| format!("cannot sync {}", folder.display()))
}

fn remove_if_there(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn is_alive(pid: u32) -> bool {
    // SAFETY: signal 0 only asks whether there is such a process.
    let found = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// `None` if launchd does not know `target`.
fn job_at(target: &str) -> Result<Option<Job>> {
    let out = call(LAUNCHCTL, &["print".as_ref(), target.as_ref()])?;
    match out.code {
        Some(0) => {}
        Some(code) if UNKNOWN.contains(&code) => return Ok(None),
        _ => bail!("launchctl cannot say whether there is {target}"),
    }
    // Only the lines of the job itself, which have one tab; what is inside of it has more.
    let value = |name: &str| {
        out.stdout.lines().find_map(|line| {
            let line = line.strip_prefix('\t')?.strip_prefix(name)?;
            line.strip_prefix(" = ")
        })
    };
    Ok(Some(Job {
        pid: value("pid").and_then(|v| v.parse().ok()),
        last_exit: value("last exit code").and_then(|v| v.parse().ok()),
    }))
}

fn launchctl(args: &[&OsStr]) -> Result<()> {
    let out = call(LAUNCHCTL, args)?;
    ensure!(
        out.code == Some(0),
        "launchctl {} failed: {}",
        args[0].to_string_lossy(),
        out.stderr.lines().next().unwrap_or("without a word")
    );
    Ok(())
}

/// One value of a plist, or `None` if it is not there.
fn extract(plist: &Path, key: &str) -> Result<Option<String>> {
    let args = ["-extract", key, "raw", "-o", "-"].map(OsStr::new);
    let out = call(PLUTIL, &[&args[..], &[plist.as_os_str()]].concat())?;
    let value = out.stdout.strip_suffix('\n').unwrap_or(&out.stdout);
    Ok((out.code == Some(0)).then(|| value.into()))
}

fn session_of(plist: &Path) -> Result<Session> {
    // A file that cannot be read must not pass for one without the key.
    ensure!(
        extract(plist, "Label")?.is_some(),
        "{} is damaged",
        plist.display()
    );
    Ok(match extract(plist, "LimitLoadToSessionType")?.as_deref() {
        Some("Background") => Session::Background,
        _ => Session::Screen,
    })
}

struct Output {
    /// `None` if a signal ended it.
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs a program of the system, with a time limit.
fn call(program: &str, args: &[&OsStr]) -> Result<Output> {
    let failed = || format!("cannot run {program}");
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().with_context(failed)?;
    // Read while it runs, so that it cannot stand still with a full pipe.
    let read = |mut from: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = from.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let stdout = read(Box::new(child.stdout.take().with_context(failed)?));
    let stderr = read(Box::new(child.stderr.take().with_context(failed)?));
    let deadline = Instant::now() + CALL_TIME;
    let status = loop {
        if let Some(status) = child.try_wait().with_context(failed)? {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{program} does not end");
        }
        thread::sleep(Duration::from_millis(5));
    };
    Ok(Output {
        code: status.code(),
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    /// A test's agent, never the real label or folder, and a `jack` of its own.
    fn agent(root: &Path) -> Agent {
        let jack = root.join("tools & <more>");
        std::fs::create_dir_all(&jack).unwrap();
        std::fs::write(jack.join("jack"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(jack.join("jack"), Permissions::from_mode(0o755)).unwrap();
        let label = format!("dev.jackpilot.test-{}", uuid::Uuid::new_v4().simple());
        let mut agent = Agent::named(&label, root.join("agents"));
        agent.program = root.join("bin & <co>/jack-pilot");
        agent.state = root.join("state");
        agent.path = std::env::join_paths([&jack, Path::new("/usr/bin")]).unwrap();
        agent
    }

    /// The plist as macOS reads it.
    fn read(root: &Path, plist: &str) -> Value {
        let file = root.join("made.plist");
        std::fs::write(&file, plist).unwrap();
        let run = |args: &[&str]| {
            let args: Vec<_> = args.iter().map(OsStr::new).collect();
            call(PLUTIL, &[&args[..], &[file.as_os_str()]].concat()).unwrap()
        };
        let lint = run(&["-lint"]);
        assert_eq!(lint.code, Some(0), "{}{}", lint.stdout, lint.stderr);
        serde_json::from_str(&run(&["-convert", "json", "-o", "-"]).stdout).unwrap()
    }

    #[test]
    fn launchd_plist_has_full_paths_and_a_path_that_finds_jack() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut agent = agent(root);
        let plist = read(root, &agent.plist().unwrap());
        let text = |path: PathBuf| path.to_str().unwrap().to_string();
        assert_eq!(
            plist["ProgramArguments"],
            json!([
                text(agent.program.clone()),
                "run",
                "--state",
                text(agent.state.clone())
            ])
        );
        assert_eq!(plist["StandardOutPath"], text(agent.state.join(LOG)));
        assert_eq!(plist["StandardErrorPath"], text(agent.state.join(LOG)));
        let path = plist["EnvironmentVariables"]["PATH"].as_str().unwrap();
        assert!(
            path.starts_with(&format!("{}:", root.join("tools & <more>").display())),
            "{path}"
        );
        assert!(path.ends_with("/usr/bin:/bin:/usr/sbin:/sbin"), "{path}");
        for extra in EXTRA_PATH {
            assert_eq!(
                path.split(':').any(|p| p == extra),
                Path::new(extra).is_dir()
            );
        }
        assert_eq!(plist.get("LimitLoadToSessionType"), None);

        agent.session = Session::Background;
        agent.extra_env = vec![("HOME".into(), "a & <b>".into())];
        let plist = read(root, &agent.plist().unwrap());
        assert_eq!(plist["LimitLoadToSessionType"], "Background");
        assert_eq!(plist["EnvironmentVariables"]["HOME"], "a & <b>");

        agent.path = "/usr/bin:/bin".into();
        let error = format!("{:#}", agent.plist().unwrap_err());
        assert!(error.contains("no program `jack`"), "{error}");
    }

    #[test]
    fn launchd_the_real_plist_sets_only_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let test = agent(root);
        let mut real = Agent::real(test.program, test.state).unwrap();
        assert_eq!(real.label, "dev.jackpilot.daemon");
        assert!(real.folder.ends_with("Library/LaunchAgents"));
        assert!(real.extra_env.is_empty());
        // The `jack` of the test: not every machine has one.
        real.path = test.path;
        let plist = read(root, &real.plist().unwrap());
        let env = plist["EnvironmentVariables"].as_object().unwrap();
        assert_eq!(env.keys().collect::<Vec<_>>(), ["PATH"]);
        let mut keys: Vec<_> = plist.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "EnvironmentVariables",
                "KeepAlive",
                "Label",
                "ProgramArguments",
                "RunAtLoad",
                "StandardErrorPath",
                "StandardOutPath"
            ]
        );
        assert_eq!(plist["RunAtLoad"], true);
        assert_eq!(plist["KeepAlive"], true);
    }

    /// Also after a failure: whatever a test loaded goes away again.
    struct Removed(Agent);

    impl Drop for Removed {
        fn drop(&mut self) {
            let _ = self.0.remove();
        }
    }

    #[test]
    fn launchd_refuses_a_program_in_a_bad_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let home = root.join("alex");
        let program = |path: &str| {
            let path = home.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
            path
        };
        let refusal = |path: &Path| format!("{:#}", refuse_bad_place(path, &home).unwrap_err());
        for folder in GUARDED {
            let inside = program(&format!("{folder}/tools/jack-pilot"));
            let error = refusal(&inside);
            assert!(error.contains(&format!("below ~/{folder}")), "{error}");
            assert!(error.contains("~/.local/bin"), "{error}");
        }
        let link = home.join("link");
        std::os::unix::fs::symlink(home.join("Documents/tools"), &link).unwrap();
        assert!(refusal(&link.join("jack-pilot")).contains("below ~/Documents"));
        std::fs::write(program("work/out/.rustc_info.json").with_file_name("x"), "").unwrap();
        for built in [
            "work/target/release/jack-pilot",
            "work/out/debug/jack-pilot",
        ] {
            let error = refusal(&program(built));
            assert!(error.contains("build folder of cargo"), "{error}");
        }
        refuse_bad_place(&program(".local/bin/jack-pilot"), &home).unwrap();

        // And `install` asks, before it touches anything.
        let mut agent = agent(root);
        agent.program = home.join("work/target/release/jack-pilot");
        let agent = Removed(agent);
        let error = format!("{:#}", agent.0.install().unwrap_err());
        assert!(error.contains("build folder of cargo"), "{error}");
        assert!(!agent.0.state.exists());
        assert!(!agent.0.folder.exists());
    }
}
