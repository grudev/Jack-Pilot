//! The daemon as a launchd agent of this user: it starts at login and again after a crash.
//!
//! launchd is only asked whether it knows the label, for the number of the process and for the last exit
//! code. Its output is no stable interface, so what cannot be read counts as unknown.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions, Permissions};
use std::io::{ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};

use crate::admin;
use crate::cli::find_jack_in;
use crate::jack::launch;
use crate::state::State;

/// The label of the daemon that people use.
pub const LABEL: &str = "dev.jackpilot.daemon";
/// In the state folder, what the daemon writes to standard output and error.
pub const LOG: &str = "daemon.log";

/// For one call of `launchctl` or `plutil`.
const CALL_TIME: Duration = Duration::from_secs(30);
/// Of what one of the two prints.
const MOST_SAID: u64 = 1 << 20;
/// For launchd to forget a job and for its process to end. It kills one that takes too long.
const STOP_TIME: Duration = Duration::from_secs(40);
/// For a new program to answer.
const REPLACE_TIME: Duration = Duration::from_secs(30);
/// For one answer of the daemon: at least so long, also when the time of `check` is up, or a healthy one
/// could pass for silent.
const ANSWER_TIME: (Duration, Duration) = (Duration::from_millis(500), Duration::from_secs(2));
const PAUSE: Duration = Duration::from_millis(50);
/// For launchd to name the process of a job, if its answer cannot be read at first.
const NUMBER_TIME: Duration = Duration::from_secs(1);
/// For the old agent to have a process again after a failed [`Agent::install`].
const AGAIN_TIME: Duration = Duration::from_secs(10);
/// For the installed daemon to answer, before the copy of an older program is deleted.
const PROOF_TIME: Duration = Duration::from_secs(3);
/// What a program at login cannot read, because macOS would have to ask the person first.
const GUARDED: [&str; 3] = ["Documents", "Desktop", "Downloads"];
/// Where Homebrew puts programs.
const EXTRA_PATH: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];
const SYSTEM_PATH: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];
/// With which `launchctl print` says that the label, or the whole domain, is not there.
const UNKNOWN: [i32; 3] = [112, 113, 125];
/// The states of a job in which `launchctl print` names no process because there is none.
const NO_PROCESS: [&str; 3] = ["not running", "spawn scheduled", "waiting"];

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
    /// launchd knows the label, but its answer does not say which process runs, or that none does.
    Unknown,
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
    /// More environment variables.
    pub extra_env: Vec<(String, String)>,
    /// The two programs of the system. Only [`Self::real`] knows where they are, so that a test that means a
    /// pretend one cannot reach the real one.
    pub launchctl: PathBuf,
    pub plutil: PathBuf,
}

/// What launchd says about a label that it knows.
struct Job {
    process: Process,
    last_exit: Option<i32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Process {
    Runs(u32),
    No,
    /// It may run.
    Unknown,
}

impl Agent {
    /// The agent that people use, with `jack` from the `PATH` of whoever calls this.
    pub fn real(program: PathBuf, state: PathBuf) -> Result<Self> {
        let (launchctl, plutil) = ("/bin/launchctl".into(), "/usr/bin/plutil".into());
        let mut agent = Self::named(LABEL, Self::real_folder()?, launchctl, plutil);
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
    pub fn named(label: &str, folder: PathBuf, launchctl: PathBuf, plutil: PathBuf) -> Self {
        Self {
            label: label.into(),
            folder,
            program: PathBuf::new(),
            state: PathBuf::new(),
            path: OsString::new(),
            session: Session::Screen,
            extra_env: Vec::new(),
            launchctl,
            plutil,
        }
    }

    /// The agent as its plist describes it, without `path` and `extra_env`. `program` and `state` are empty if
    /// the plist doesn't name both where this version does, as one that somebody made by hand.
    pub fn installed(
        label: &str,
        folder: PathBuf,
        launchctl: PathBuf,
        plutil: PathBuf,
    ) -> Result<Self> {
        let mut agent = Self::named(label, folder, launchctl, plutil);
        let plist = agent.plist_path()?;
        ensure!(
            plist.try_exists()?,
            "{label} is not installed: there is no {}",
            plist.display()
        );
        let (program, state) = (
            agent.extract(&plist, "ProgramArguments.0")?,
            agent.extract(&plist, "ProgramArguments.3")?,
        );
        if let (Some(program), Some(state)) = (program, state) {
            agent.session = agent.session_of(&plist)?;
            (agent.program, agent.state) = (program.into(), state.into());
        }
        Ok(agent)
    }

    /// The agent with the label of this one as [`Self::installed`] finds it. An error if the plist doesn't name
    /// its program and its state folder.
    fn installed_and_named(&self) -> Result<Self> {
        let (launchctl, plutil) = (self.launchctl.clone(), self.plutil.clone());
        let installed = Self::installed(&self.label, self.folder.clone(), launchctl, plutil)?;
        ensure!(
            !installed.program.as_os_str().is_empty(),
            "{} does not name a program and a state folder",
            self.plist_path()?.display()
        );
        Ok(installed)
    }

    /// The text of the plist. An error without `jack`, or if a value cannot be written there.
    pub fn plist(&self) -> Result<String> {
        self.plist_with(&self.own_path()?)
    }

    /// The `PATH` that the agent gets.
    pub(crate) fn own_path(&self) -> Result<OsString> {
        agent_path(&self.path)
    }

    /// [`Self::plist`] with exactly this `PATH` for the agent.
    pub(crate) fn plist_with(&self, path: &OsStr) -> Result<String> {
        ensure!(
            self.program.is_absolute() && self.state.is_absolute(),
            "the paths of the program and of the state folder have to be full ones"
        );
        let program = xml(self.program.as_os_str())?;
        let state = xml(self.state.as_os_str())?;
        let log = xml(self.state.join(LOG).as_os_str())?;
        let label = xml(OsStr::new(&self.label))?;
        let mut env = format!("\t\t<key>PATH</key>\n\t\t<string>{}</string>\n", xml(path)?);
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

    /// Writes the plist and starts the agent. An agent that is there is stopped first. If the new one cannot
    /// be started, the old plist comes back, and the old agent too if launchd had it.
    pub fn install(&self) -> Result<()> {
        self.install_with(&mut |_| ())
    }

    /// [`Self::install`], and calls `off` whenever the daemon is off for a moment, with what has just been done.
    pub(crate) fn install_with(&self, off: &mut dyn FnMut(&str)) -> Result<()> {
        // Everything that can be refused is checked while an older daemon still runs.
        check_program(&self.program)?;
        refuse_bad_place(&self.program, &home()?)?;
        let plist = self.plist()?;
        let path = self.plist_path()?;
        let old = read_if_there(&path)?;
        let before = self.loaded_and_clear()?.map(|(_, job)| job.process);

        let taken = (|| {
            self.stop()?;
            off("after the stop of the older agent");
            prepare_state(&self.state)?;
            write_plist(&self.folder, &path, plist.as_bytes())?;
            off("after the write of the new plist");
            self.start()
        })();
        let Err(why) = taken else {
            return Ok(());
        };
        // Each step also if the one before it failed: without a start there is no daemon at all.
        let stopped = self.stop();
        let restored = self.restore_plist(old.as_deref());
        off("after the return of the old plist");
        let started = match before {
            None => Ok(()),
            Some(Process::Runs(_)) => self.start().and_then(|()| self.has_process(AGAIN_TIME)),
            Some(_) => self.start(),
        };
        match all_of([stopped, restored, started]) {
            Ok(()) => Err(why.context(match before {
                None => "the agent was not installed",
                // Whether its daemon answers is another question.
                Some(Process::Runs(_)) => {
                    "the agent was not installed, and launchd has started the old one again"
                }
                Some(_) => "the agent was not installed, the old one is loaded again",
            })),
            Err(e) => bail!(
                "the agent was not installed: {why:#}. Going back to what was there before failed too: \
                 {e:#}. {}",
                self.what_is_left_installed()
            ),
        }
    }

    /// Stops the agent and deletes its plist. Fine if there is nothing.
    pub fn remove(&self) -> Result<()> {
        self.stop()?;
        remove_if_there(&self.plist_path()?)
    }

    /// Loads the agent, or starts its process again if it is loaded and does not run.
    pub fn start(&self) -> Result<()> {
        if let Some((target, job)) = self.loaded()? {
            // It does nothing to a process that runs, so it is right also if that is not known.
            if !matches!(job.process, Process::Runs(_)) {
                self.launchctl(&["kickstart".as_ref(), target.as_ref()])?;
            }
            return Ok(());
        }
        let plist = self.plist_path()?;
        ensure!(plist.try_exists()?, "{} is not installed", self.label);
        let session = self.session_of(&plist)?;
        let domain = domain(session);
        let args = ["bootstrap".as_ref(), domain.as_ref(), plist.as_os_str()];
        self.launchctl(&args).with_context(|| match session {
            Session::Screen => {
                "without a login at the screen, only a background agent can start".into()
            }
            Session::Background => format!("cannot load {}", self.label),
        })
    }

    /// Takes the agent out of launchd and waits until its process has ended. The plist stays, so the next
    /// login starts it again. Without the number of the process nobody could tell when it has ended, so then
    /// this is an error, and the agent stays as it is.
    pub fn stop(&self) -> Result<()> {
        while let Some((target, job)) = self.loaded_and_clear()? {
            let mut process = job.process;
            let deadline = Instant::now() + STOP_TIME;
            // It can fail although it works, so what counts is what launchd knows afterwards.
            let asked = self.launchctl(&["bootout".as_ref(), target.as_ref()]);
            loop {
                let known = self.job_at(&target, CALL_TIME)?;
                match known.as_ref().map(|job| job.process) {
                    // launchd may have started one since it was asked first.
                    Some(Process::Runs(pid)) => process = Process::Runs(pid),
                    Some(Process::Unknown) if process == Process::No => process = Process::Unknown,
                    _ => {}
                }
                let ended = match process {
                    Process::Runs(pid) => !is_alive(pid),
                    Process::No => true,
                    Process::Unknown => false,
                };
                if known.is_none() {
                    if ended {
                        break;
                    }
                    ensure!(
                        process != Process::Unknown,
                        "launchd has let go of {}, but did not say which process it ran, so that one may \
                         still run",
                        self.label
                    );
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
        self.status_with(CALL_TIME)
    }

    /// [`Self::status`] for who must not wait long: `launchctl` gets at most `limit` for each call.
    pub(crate) fn status_with(&self, limit: Duration) -> Result<Status> {
        Ok(match self.loaded_with(limit)? {
            Some((_, job)) => match job.process {
                Process::Runs(pid) => Status::Running { pid },
                Process::No => Status::NotRunning {
                    last_exit: job.last_exit,
                },
                Process::Unknown => Status::Unknown,
            },
            None if self.plist_path()?.try_exists()? => Status::NotLoaded,
            None => Status::NotInstalled,
        })
    }

    /// Waits at most `limit` until launchd names a process of the agent.
    fn has_process(&self, limit: Duration) -> Result<()> {
        let deadline = Instant::now() + limit;
        loop {
            let status = self.status()?;
            if matches!(status, Status::Running { .. }) {
                return Ok(());
            }
            ensure!(
                Instant::now() < deadline,
                "launchd names no process of {}: {status:?}",
                self.label
            );
            thread::sleep(PAUSE);
        }
    }

    /// That the agent runs and that its own daemon answers on the socket, not one that was started by hand.
    /// Waits for both at most `limit`.
    pub fn check(&self, limit: Duration) -> Result<()> {
        let deadline = Instant::now() + limit;
        loop {
            let status = self.status()?;
            let running = matches!(status, Status::Running { .. });
            let left = deadline.saturating_duration_since(Instant::now());
            let time = left.clamp(ANSWER_TIME.0, ANSWER_TIME.1);
            let answers = running && admin::daemon_answers(&self.state, time);
            let by = answers.then(|| process_behind(&self.state)).flatten();
            if matches!(status, Status::Running { pid } if by == Some(pid)) {
                return Ok(());
            }
            if left.is_zero() {
                ensure!(
                    status != Status::Unknown,
                    "launchd does not say clearly whether {} runs",
                    self.label
                );
                ensure!(running, "{} does not run: {status:?}", self.label);
                ensure!(
                    !answers,
                    "{} runs, but another daemon answers in its place",
                    self.label
                );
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

    /// [`Self::replace_program`] with `off` as for [`Self::install_with`].
    pub(crate) fn replace_program_with(&self, new: &Path, off: &mut dyn FnMut(&str)) -> Result<()> {
        self.replace(new, REPLACE_TIME, off)
    }

    /// [`Self::replace_program`] with another time for the new program to answer.
    pub fn replace_program_within(&self, new: &Path, limit: Duration) -> Result<()> {
        self.replace(new, limit, &mut |_| ())
    }

    fn replace(&self, new: &Path, limit: Duration, off: &mut dyn FnMut(&str)) -> Result<()> {
        let installed = self.installed_and_named()?;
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
        // While the daemon still runs: what cannot be cleared away, or cannot be stopped, stops nothing.
        self.loaded_and_clear()?;
        self.remove_kept(&old)?;
        let copied = copy_program(new, &fresh);
        if copied.is_err() {
            let _ = std::fs::remove_file(&fresh);
        }
        copied?;

        let mut changed = false;
        let taken = (|| {
            self.stop()?;
            off("after the stop of the older program");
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
            off("after the change of the program");
            self.start()?;
            self.check(limit)
        })();

        let Err(why) = taken else {
            // The new one runs. A leftover does no harm.
            let _ = std::fs::remove_file(&old);
            return Ok(());
        };
        let _ = std::fs::remove_file(&fresh);
        // Each step also if the one before it failed: the old program has to be in its place for the next
        // start, and without a start there is no daemon at all.
        let stopped = self.stop();
        let restored = if changed {
            std::fs::rename(&old, &self.program)
                .context("cannot put the old program back")
                .and_then(|()| sync_folder(&self.program))
        } else if is_same_file(&self.program, &old) {
            remove_if_there(&old)
        } else {
            Ok(())
        };
        off("after the return of the old program");
        let answers = self.start().and_then(|()| self.check(REPLACE_TIME));
        // Without the first two it can be the new one that answers.
        let Err(e) = all_of([stopped, restored, answers]) else {
            return Err(why.context("the new program was not taken, and the old one answers again"));
        };
        let first = if changed && old.symlink_metadata().is_ok() {
            format!(
                "The old program is now {}: move it to {} first. ",
                old.display(),
                self.program.display()
            )
        } else {
            String::new()
        };
        bail!(
            "the new program was not taken: {why:#}. Going back to the old one failed too: {e:#}. {}",
            self.what_is_left(&first)
        )
    }

    /// Deletes the copy that an earlier replacement left behind. If that one could not go back, the copy is
    /// the only program that works, so it goes only if the program in its place is seen to work now.
    fn remove_kept(&self, old: &Path) -> Result<()> {
        // Two names of one file: nothing is lost with one of them.
        if old.symlink_metadata().is_ok() && !is_same_file(&self.program, old) {
            self.check(PROOF_TIME).with_context(|| {
                let (old, program) = (old.display(), self.program.display());
                format!(
                    "{old} was left by an earlier replacement and may be the only program that works, \
                     because the installed daemon, {program}, does not show that it does. Nothing was \
                     changed. If {old} is the good one, move it to {program}; if not, move it elsewhere. Then \
                     try again"
                )
            })?;
        }
        remove_if_there(old)
    }

    /// The plist as it was before. `None` if there was none.
    pub(crate) fn restore_plist(&self, old: Option<&[u8]>) -> Result<()> {
        let path = self.plist_path()?;
        if read_if_there(&path)?.as_deref() == old {
            return Ok(());
        }
        match old {
            Some(old) => write_plist(&self.folder, &path, old),
            None => remove_if_there(&path),
        }
        .context("cannot put the old plist back")
    }

    /// [`Self::what_is_left`] for the agent that the plist describes now. After a failed [`Self::install`]
    /// that can be the old one, with another program and another state folder.
    fn what_is_left_installed(&self) -> String {
        let installed = self.installed_and_named();
        let status = self.status();
        match installed {
            Ok(installed) => {
                if matches!(status, Ok(Status::Running { .. })) {
                    // It was only just started. What came of it is looked at below.
                    let _ = installed.check(REPLACE_TIME);
                }
                installed.what_is_left("")
            }
            Err(e) => {
                let runs = match status {
                    Ok(Status::Running { .. }) => "launchd runs a process for it",
                    Ok(Status::Unknown) | Err(_) => {
                        "Whether launchd runs a daemon could not be checked"
                    }
                    Ok(_) => "launchd runs no daemon now",
                };
                format!(
                    "{runs}. Which program and which state folder are installed cannot be read ({e:#}). \
                     Install the agent again, or start a daemon by hand with `jack-pilot run` and the \
                     --state that you use"
                )
            }
        }
    }

    /// After a way back that failed: whether a daemon runs now, and what to do. `first` comes before the rest
    /// of what to do.
    fn what_is_left(&self, first: &str) -> String {
        let start = format!(
            "{first}Log in again, or start a daemon by hand: '{}' run --state '{}'",
            self.program.display(),
            self.state.display()
        );
        if admin::daemon_answers(&self.state, ANSWER_TIME.1) {
            return format!("A daemon answers all the same. {first}`jack-pilot doctor` says more");
        }
        match self.status() {
            Ok(Status::Running { .. }) => format!(
                "launchd runs a process for it, but no daemon answers in {}. {first}Look at {}",
                self.state.display(),
                self.state.join(LOG).display()
            ),
            Ok(Status::Unknown) | Err(_) => format!(
                "No daemon answers, and whether launchd runs one could not be checked. {start}"
            ),
            Ok(_) => format!("No daemon runs now. {start}"),
        }
    }

    /// The text of the plist that is there now.
    pub(crate) fn plist_now(&self) -> Result<Option<Vec<u8>>> {
        read_if_there(&self.plist_path()?)
    }

    /// The `PATH` in the plist that is there now.
    pub(crate) fn path_now(&self) -> Result<Option<String>> {
        self.extract(&self.plist_path()?, "EnvironmentVariables.PATH")
    }

    /// Whether all that the installed agent prints goes to its log in this state folder, as in each plist of this
    /// file. The daemon prints a line at each start.
    pub(crate) fn logs_in(&self, state: &Path) -> Result<bool> {
        let (plist, log) = (self.plist_path()?, state.join(LOG));
        for key in ["StandardOutPath", "StandardErrorPath"] {
            if self.extract(&plist, key)?.map(PathBuf::from).as_ref() != Some(&log) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The command with which a person can load the installed agent.
    pub(crate) fn command_to_start(&self) -> Result<Command> {
        let plist = self.plist_path()?;
        let mut command = Command::new(&self.launchctl);
        command.args(["bootstrap", &domain(self.session_of(&plist)?)]);
        command.arg(plist);
        Ok(command)
    }

    pub(crate) fn plist_path(&self) -> Result<PathBuf> {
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
        self.loaded_with(CALL_TIME)
    }

    fn loaded_with(&self, limit: Duration) -> Result<Option<(String, Job)>> {
        self.plist_path()?;
        for session in [Session::Screen, Session::Background] {
            let target = format!("{}/{}", domain(session), self.label);
            if let Some(job) = self.job_at(&target, limit)? {
                return Ok(Some((target, job)));
            }
        }
        Ok(None)
    }

    /// [`Self::loaded`], and an error if it stays unknown whether the job has a process, or which one.
    fn loaded_and_clear(&self) -> Result<Option<(String, Job)>> {
        let deadline = Instant::now() + NUMBER_TIME;
        loop {
            let loaded = self.loaded()?;
            if !matches!(&loaded, Some((_, job)) if job.process == Process::Unknown) {
                return Ok(loaded);
            }
            ensure!(
                Instant::now() < deadline,
                "launchd knows {}, but which process it runs cannot be read. So nobody could tell when it \
                 has ended, and it was not stopped",
                self.label
            );
            thread::sleep(PAUSE);
        }
    }

    /// `None` if launchd does not know `target`.
    fn job_at(&self, target: &str, limit: Duration) -> Result<Option<Job>> {
        let args = ["print".as_ref(), target.as_ref()];
        let out = call_within(&self.launchctl, &args, limit)?;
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
        let process = match (value("pid"), value("state")) {
            // Zero and negative numbers mean more than one process to `kill`.
            (Some(pid), _) => match pid.parse::<i32>() {
                Ok(pid) if pid > 0 => Process::Runs(pid.unsigned_abs()),
                _ => Process::Unknown,
            },
            (None, Some(state)) if NO_PROCESS.contains(&state) => Process::No,
            (None, _) => Process::Unknown,
        };
        Ok(Some(Job {
            process,
            last_exit: value("last exit code").and_then(|v| v.parse().ok()),
        }))
    }

    fn launchctl(&self, args: &[&OsStr]) -> Result<()> {
        let out = call_within(&self.launchctl, args, CALL_TIME)?;
        ensure!(
            out.code == Some(0),
            "launchctl {} failed: {}",
            args[0].to_string_lossy(),
            out.stderr.lines().next().unwrap_or("without a word")
        );
        Ok(())
    }

    /// One value of a plist, or `None` if it is not there.
    fn extract(&self, plist: &Path, key: &str) -> Result<Option<String>> {
        let args = ["-extract", key, "raw", "-o", "-"].map(OsStr::new);
        let args = [&args[..], &[plist.as_os_str()]].concat();
        let out = call_within(&self.plutil, &args, CALL_TIME)?;
        let value = out.stdout.strip_suffix('\n').unwrap_or(&out.stdout);
        Ok((out.code == Some(0)).then(|| value.into()))
    }

    fn session_of(&self, plist: &Path) -> Result<Session> {
        // A file that cannot be read must not pass for one without the key.
        ensure!(
            self.extract(plist, "Label")?.is_some(),
            "{} is damaged",
            plist.display()
        );
        let session = self.extract(plist, "LimitLoadToSessionType")?;
        Ok(match session.as_deref() {
            Some("Background") => Session::Background,
            _ => Session::Screen,
        })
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

/// All that failed, as one error.
fn all_of<const N: usize>(steps: [Result<()>; N]) -> Result<()> {
    let failed = steps.into_iter().filter_map(Result::err);
    let failed: Vec<_> = failed.map(|e| format!("{e:#}")).collect();
    ensure!(failed.is_empty(), "{}", failed.join("; "));
    Ok(())
}

fn read_if_there(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// A new file beside it and then a rename, so that launchd never reads half of one.
fn write_plist(folder: &Path, path: &Path, text: &[u8]) -> Result<()> {
    std::fs::create_dir_all(folder)
        .with_context(|| format!("cannot create {}", folder.display()))?;
    let fresh = path.with_extension(format!("plist.tmp{}", std::process::id()));
    let written = (|| {
        remove_if_there(&fresh)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&fresh)?;
        file.write_all(text)?;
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

pub(crate) fn copy_program(from: &Path, to: &Path) -> Result<()> {
    let failed = || format!("cannot copy {} to {}", from.display(), to.display());
    remove_if_there(to)?;
    std::fs::copy(from, to).with_context(failed)?;
    std::fs::set_permissions(to, Permissions::from_mode(0o755)).with_context(failed)?;
    File::open(to)
        .and_then(|file| file.sync_all())
        .with_context(failed)
}

pub(crate) fn sync_folder(of: &Path) -> Result<()> {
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

/// The process that listens on the socket of this state folder.
pub(crate) fn process_behind(state: &Path) -> Option<u32> {
    let stream = UnixStream::connect(state.join("admin.sock")).ok()?;
    let mut pid: libc::pid_t = 0;
    let mut size = std::mem::size_of_val(&pid) as libc::socklen_t;
    // SAFETY: the socket is open, and the buffer is valid for `size` bytes.
    let asked = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &mut size,
        )
    };
    (asked == 0 && pid > 0).then(|| pid.unsigned_abs())
}

fn is_alive(pid: u32) -> bool {
    // SAFETY: signal 0 only asks whether there is such a process.
    let found = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

struct Output {
    /// `None` if a signal ended it.
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs a program of the system, with a time limit.
fn call_within(program: &Path, args: &[&OsStr], limit: Duration) -> Result<Output> {
    let mut command = Command::new(program);
    command.args(args);
    // What it started ends with it, so that nothing keeps the pipes open.
    let out = launch::run_keeping(command, b"", limit, Stdio::piped(), MOST_SAID)?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    Ok(Output {
        code: out.status.code(),
        stdout: text(&out.stdout),
        stderr: text(&out.stderr),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    const PLUTIL: &str = "/usr/bin/plutil";

    /// A test's agent, never the real label or folder, and a `jack` of its own.
    fn agent(root: &Path) -> Agent {
        let jack = root.join("tools & <more>");
        std::fs::create_dir_all(&jack).unwrap();
        std::fs::write(jack.join("jack"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(jack.join("jack"), Permissions::from_mode(0o755)).unwrap();
        let label = format!("dev.jackpilot.test-{}", uuid::Uuid::new_v4().simple());
        // None of these tests may ask launchd.
        let launchctl = root.join("no-launchctl");
        let mut agent = Agent::named(&label, root.join("agents"), launchctl, PLUTIL.into());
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
            let args = [&args[..], &[file.as_os_str()]].concat();
            call_within(Path::new(PLUTIL), &args, CALL_TIME).unwrap()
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
