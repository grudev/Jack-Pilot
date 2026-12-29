//! Everything that the wizard and its steps touch outside their own memory.
//!
//! A step takes each folder, each program, the network, the clock and the terminal from here, and names no
//! real path itself. So a test that makes a [`Place`] of its own can't reach this Mac by a mistake.

use std::ffi::{CStr, OsStr, OsString};
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::time::{Duration, SystemTime};

use anyhow::{bail, ensure, Context, Result};
use jack_pilot_proto::identity::write_private;
use jack_pilot_proto::Fingerprint;

use crate::admin::printable;
use crate::cli::{self, ask_unseen, drop_what_was_typed, find_jack_in, is_yes};
use crate::jack::launch;
use crate::net::{this_machine, Present};
use crate::service::launchd::{Agent, Status, LABEL};
use crate::state;

/// Of what one program prints.
const MOST_SAID: u64 = 1 << 20;

/// Each one with its full path, and the label that belongs to one of them.
#[derive(Clone, Debug)]
pub struct Folders {
    /// Of the daemon. The wizard keeps its record there.
    pub state: PathBuf,
    pub home: PathBuf,
    /// Where Jack keeps its settings, for the Jack that the daemon starts.
    pub jack_config: PathBuf,
    /// For the launchd agents of this user.
    pub agents: PathBuf,
    /// By which launchd knows the agent of Jack Pilot. A test with the real launchd needs one of its own.
    pub label: String,
    /// For the launchd daemons of the system.
    pub daemons: PathBuf,
    /// The main settings file of sshd.
    pub sshd_config: PathBuf,
    /// Whose files sshd reads, every one of them.
    pub sshd_config_d: PathBuf,
    /// For what the SSH step has to keep where only an administrator can change it.
    pub ssh_own: PathBuf,
}

/// Each one with its full path.
#[derive(Clone, Debug)]
pub struct Programs {
    pub sudo: PathBuf,
    pub sw_vers: PathBuf,
    pub fdesetup: PathBuf,
    pub pmset: PathBuf,
    pub launchctl: PathBuf,
    pub plutil: PathBuf,
    pub sshd: PathBuf,
    /// In which newer versions of sshd run a session.
    pub sshd_session: PathBuf,
    pub ssh_keygen: PathBuf,
    pub install: PathBuf,
    pub mv: PathBuf,
    pub rm: PathBuf,
    pub sysctl: PathBuf,
    /// They tell the accounts of this Mac, and who is in a group.
    pub dscl: PathBuf,
    pub dsmemberutil: PathBuf,
    pub ping: PathBuf,
    pub open: PathBuf,
    /// The firewall of macOS.
    pub socketfilterfw: PathBuf,
    /// `None` if it is not installed, or not in the `PATH`.
    pub jack: Option<PathBuf>,
}

/// What a [`Place`] is made of besides names. A test puts a pretend one here.
pub trait Outside {
    /// Shows whole lines. An error means that nobody could read them.
    fn say(&mut self, text: &str) -> Result<()>;
    /// Shows the question and reads one line, with its end. `None` at the end of the input.
    fn ask(&mut self, question: &str) -> Result<Option<String>>;
    /// Runs a program without a terminal and returns what it printed. An error if it takes too long.
    fn run(&mut self, command: Command, limit: Duration) -> Result<Output>;
    /// Runs a program in this terminal, where it can ask for a password.
    fn run_here(&mut self, command: Command) -> Result<ExitStatus>;
    /// Whether something takes a TCP connection there.
    fn answers(&mut self, addr: SocketAddr, limit: Duration) -> bool;
    /// The addresses that this Mac has now.
    fn addresses(&mut self) -> Result<Vec<Present>>;
    /// The launchd agent with the label, folder and programs of `named`, as its plist describes it, and what
    /// launchd says about it. `None` if it is not installed.
    fn agent(&mut self, named: &Agent) -> Result<Option<(Agent, Status)>>;
    /// Returns when its process has ended.
    fn stop_agent(&mut self, agent: &Agent) -> Result<()>;
    fn start_agent(&mut self, agent: &Agent) -> Result<()>;
    fn now(&mut self) -> SystemTime;
    fn wait(&mut self, time: Duration);
    /// Something on the disk is about to change or has just changed. A test can end the run here, as Ctrl-C
    /// could.
    fn point(&mut self, _what: &str) {}

    /// As [`Self::ask`], for something secret: the terminal doesn't show what is typed. Only the push step needs it.
    fn ask_unseen(&mut self, _question: &str) -> Result<Option<String>> {
        bail!("nothing secret can be asked here")
    }

    // Only the SSH step needs the following ones, so a pretend place can leave them out.

    /// The name and the number of the account that runs this program.
    fn account(&mut self) -> Result<(String, u32)> {
        bail!("the account is not known here")
    }
    /// The IPv4 addresses that this Mac has now, without loopback, and how many bits of each one name its
    /// network.
    fn networks(&mut self) -> Result<Vec<(Present, u8)>> {
        bail!("the networks are not known here")
    }
    /// The full path of this program.
    fn own_program(&mut self) -> Result<PathBuf> {
        bail!("the path of this program is not known here")
    }
    /// The number of the process that started this one.
    fn parent(&mut self) -> Result<i32> {
        bail!("the parent process is not known here")
    }
    /// The parent of a process, the full path of its program, and when it started by the clock of that moment.
    /// The system says this, and no variable can change it.
    fn process(&mut self, _pid: i32) -> Result<(i32, PathBuf, SystemTime)> {
        bail!("processes are not known here")
    }
    /// What sshd says about both ends of the connection, in a variable. Anybody can set it.
    fn ssh_connection(&mut self) -> Result<Option<OsString>> {
        bail!("the SSH connection is not known here")
    }

    // Only the last step needs this one.

    /// Pairs a device in this terminal, with the daemon of this state folder. Returns its key.
    fn pair(&mut self, _state: &Path) -> Result<Fingerprint> {
        bail!("no device can be paired here")
    }
}

/// The one way from the wizard to the outside.
///
/// Everybody can make one with folders and programs of their own choice:
///
/// ```
/// use jack_pilot::setup::{Folders, Outside, Place, Programs};
/// fn pretend(folders: Folders, programs: Programs, outside: Box<dyn Outside>) -> Place {
///     Place::new(folders, programs, outside)
/// }
/// ```
///
/// But the one with the real folders and programs of this Mac is only for the command `jack-pilot setup`. The
/// tests in `tests/` link this library built without `cfg(test)`, so a panic could not stop them. Instead,
/// `real` is private to the library, and a test that names it doesn't compile. It is the only thing below
/// that isn't also above or in the standard library:
///
/// ```compile_fail,E0624
/// use jack_pilot::setup::Place;
/// fn real(state: &std::path::Path) -> anyhow::Result<Place> {
///     Place::real(state)
/// }
/// ```
pub struct Place {
    pub folders: Folders,
    pub programs: Programs,
    outside: Box<dyn Outside>,
}

impl Place {
    pub fn new(folders: Folders, programs: Programs, outside: Box<dyn Outside>) -> Self {
        Self {
            folders,
            programs,
            outside,
        }
    }

    /// This Mac. Only for the command `jack-pilot setup`.
    pub(crate) fn real(state: &Path) -> Result<Self> {
        // The tests in this library could name it. Those in `tests/` can't, see above.
        if cfg!(test) {
            panic!("a test must not reach the real place");
        }
        let home = std::env::home_dir().filter(|home| home.is_absolute());
        let home = home.context("cannot find the home folder")?;
        let path = std::env::var_os("PATH");
        let folders = Folders {
            // As the daemon takes it: with a slash at the end, the system would follow a symlink.
            state: std::path::absolute(state)?.components().collect(),
            // Not from `JACK_CONFIG_DIR`, even if it is set here: a daemon that launchd starts doesn't have that
            // variable, and it is the daemon's list of trusted folders that counts.
            jack_config: home.join(".jack"),
            home,
            agents: Agent::real_folder()?,
            label: LABEL.into(),
            daemons: "/Library/LaunchDaemons".into(),
            sshd_config: "/etc/ssh/sshd_config".into(),
            sshd_config_d: "/etc/ssh/sshd_config.d".into(),
            ssh_own: "/Library/Application Support/dev.jackpilot".into(),
        };
        let programs = Programs {
            sudo: "/usr/bin/sudo".into(),
            sw_vers: "/usr/bin/sw_vers".into(),
            fdesetup: "/usr/bin/fdesetup".into(),
            pmset: "/usr/bin/pmset".into(),
            launchctl: "/bin/launchctl".into(),
            plutil: "/usr/bin/plutil".into(),
            sshd: "/usr/sbin/sshd".into(),
            sshd_session: "/usr/libexec/sshd-session".into(),
            ssh_keygen: "/usr/bin/ssh-keygen".into(),
            install: "/usr/bin/install".into(),
            mv: "/bin/mv".into(),
            rm: "/bin/rm".into(),
            sysctl: "/usr/sbin/sysctl".into(),
            dscl: "/usr/bin/dscl".into(),
            dsmemberutil: "/usr/bin/dsmemberutil".into(),
            ping: "/sbin/ping".into(),
            open: "/usr/bin/open".into(),
            socketfilterfw: "/usr/libexec/ApplicationFirewall/socketfilterfw".into(),
            jack: path.and_then(|path| find_jack_in(&path)),
        };
        Ok(Self::new(folders, programs, Box::new(ThisMac)))
    }

    /// Shows whole lines. Control and invisible characters are shown as escapes, except the ends of lines.
    pub fn say(&mut self, text: &str) -> Result<()> {
        self.outside.say(&harmless(text))
    }

    /// Only `y` is a yes. Everything else is a no, the end of the input too.
    pub fn ask_yes(&mut self, question: &str) -> Result<bool> {
        let answer = self
            .outside
            .ask(&format!("{} [y/N] ", harmless(question)))?;
        Ok(answer.is_some_and(|line| is_yes(&line)))
    }

    /// One line without the space around it. `None` at the end of the input.
    pub fn ask_line(&mut self, question: &str) -> Result<Option<String>> {
        let answer = self.outside.ask(&format!("{} ", harmless(question)))?;
        Ok(answer.map(|line| line.trim().to_string()))
    }

    /// [`Self::ask_line`] for something secret, which the terminal doesn't show.
    pub fn ask_unseen(&mut self, question: &str) -> Result<Option<String>> {
        let answer = self
            .outside
            .ask_unseen(&format!("{} ", harmless(question)))?;
        Ok(answer.map(|line| line.trim().to_string()))
    }

    /// The place of the chosen one in `options`. `None` for none of them, which is also what Enter means and
    /// the end of the input.
    pub fn choose(&mut self, question: &str, options: &[String]) -> Result<Option<usize>> {
        let hint = "Its number, or Enter for none:";
        let chosen = self.choose_up_to(1, question, options, hint)?;
        Ok(chosen.first().copied())
    }

    /// The places of the chosen ones in `options`, in order. Enter means none, and so does the end of the
    /// input.
    pub fn choose_several(&mut self, question: &str, options: &[String]) -> Result<Vec<usize>> {
        let hint = "Their numbers, with spaces between them, or Enter for none:";
        self.choose_up_to(options.len(), question, options, hint)
    }

    fn choose_up_to(
        &mut self,
        most: usize,
        question: &str,
        options: &[String],
        hint: &str,
    ) -> Result<Vec<usize>> {
        self.say(question)?;
        for (i, option) in options.iter().enumerate() {
            // An option is one line, whatever is in it.
            self.say(&format!("  {}. {}", i + 1, printable(option)))?;
        }
        loop {
            let Some(line) = self.ask_line(hint)? else {
                return Ok(Vec::new());
            };
            match numbers(&line, options.len()) {
                Some(chosen) if chosen.len() <= most => return Ok(chosen),
                _ => self.say("That does not fit the list. Nothing was chosen.")?,
            }
        }
    }

    /// Runs a program without a terminal and returns what it printed. It must not need a password: that is
    /// what [`Self::sudo`] is for.
    pub fn run(&mut self, command: Command, limit: Duration) -> Result<Output> {
        check_absolute(Path::new(command.get_program()))?;
        self.outside.run(command, limit)
    }

    /// The one way to run something as an administrator: shows the whole command as it will run, and then
    /// runs it in this terminal. There is no shell in between. An error if it can't be shown or fails.
    pub fn sudo(&mut self, program: &Path, args: &[impl AsRef<OsStr>]) -> Result<()> {
        check_absolute(program)?;
        check_absolute(&self.programs.sudo)?;
        let command = self.as_administrator(program, args);
        let shown = shown(&command);
        self.say(&format!(
            "This command needs an administrator, so macOS may ask for your password:\n\n  {shown}\n"
        ))?;
        let status = self.outside.run_here(command)?;
        ensure!(status.success(), "this command failed ({status}): {shown}");
        Ok(())
    }

    /// The command of [`Self::sudo`].
    pub(super) fn as_administrator(&self, program: &Path, args: &[impl AsRef<OsStr>]) -> Command {
        let mut command = Command::new(&self.programs.sudo);
        command.arg("--").arg(program).args(args);
        command
    }

    /// Whether something takes a TCP connection there.
    pub fn answers(&mut self, addr: SocketAddr, limit: Duration) -> bool {
        self.outside.answers(addr, limit)
    }

    pub fn addresses(&mut self) -> Result<Vec<Present>> {
        self.outside.addresses()
    }

    /// The launchd agent of Jack Pilot, if its daemon works with this state folder.
    pub(super) fn agent(&mut self) -> Result<Option<(Agent, Status)>> {
        let named = Agent::named(
            &self.folders.label,
            self.folders.agents.clone(),
            self.programs.launchctl.clone(),
            self.programs.plutil.clone(),
        );
        let same = |one: &Path, other: &Path| {
            let real = std::fs::canonicalize(one).ok();
            real.is_some() && real == std::fs::canonicalize(other).ok()
        };
        let found = self.outside.agent(&named)?;
        Ok(found.filter(|(agent, _)| same(&agent.state, &self.folders.state)))
    }

    pub(super) fn stop_agent(&mut self, agent: &Agent) -> Result<()> {
        self.outside.stop_agent(agent)
    }

    pub(super) fn start_agent(&mut self, agent: &Agent) -> Result<()> {
        self.outside.start_agent(agent)
    }

    pub fn now(&mut self) -> SystemTime {
        self.outside.now()
    }

    pub fn wait(&mut self, time: Duration) {
        self.outside.wait(time);
    }

    /// Replaces a file in one step with one that only this user can read, and makes that last through a power
    /// cut.
    pub fn write_private(&mut self, path: &Path, bytes: &[u8]) -> Result<()> {
        let name = path.display();
        self.point(&format!("before the write of {name}"));
        write_private(path, bytes).with_context(|| format!("cannot save {name}"))?;
        self.point(&format!("after the write of {name}"));
        sync_folder_of(path)?;
        self.point(&format!("after the sync of {name}"));
        Ok(())
    }

    /// Fine if there is no such file.
    pub fn remove_file(&mut self, path: &Path) -> Result<()> {
        let name = path.display();
        self.point(&format!("before the removal of {name}"));
        match std::fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            removed => removed.with_context(|| format!("cannot remove {name}"))?,
        }
        self.point(&format!("after the removal of {name}"));
        sync_folder_of(path)
    }

    /// Removes a folder of the wizard's own with everything in it. Fine if there is none.
    pub(super) fn remove_own_folder(&mut self, folder: &Path) -> Result<()> {
        let name = folder.display();
        ensure!(
            folder.starts_with(&self.folders.state) && *folder != self.folders.state,
            "{name} is not a folder of the setup"
        );
        self.point(&format!("before the removal of {name}"));
        match std::fs::remove_dir_all(folder) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            removed => removed.with_context(|| format!("cannot remove {name}")),
        }
    }

    pub(super) fn point(&mut self, what: &str) {
        self.outside.point(what);
    }

    pub(super) fn account(&mut self) -> Result<(String, u32)> {
        self.outside.account()
    }

    pub(super) fn networks(&mut self) -> Result<Vec<(Present, u8)>> {
        self.outside.networks()
    }

    pub(super) fn own_program(&mut self) -> Result<PathBuf> {
        self.outside.own_program()
    }

    pub(super) fn parent(&mut self) -> Result<i32> {
        self.outside.parent()
    }

    pub(super) fn process(&mut self, pid: i32) -> Result<(i32, PathBuf, SystemTime)> {
        self.outside.process(pid)
    }

    pub(super) fn ssh_connection(&mut self) -> Result<Option<OsString>> {
        self.outside.ssh_connection()
    }

    /// The code is shown and the question is asked without this place, so that neither passes through it.
    pub(super) fn pair(&mut self) -> Result<Fingerprint> {
        self.outside.pair(&self.folders.state)
    }
}

fn sync_folder_of(path: &Path) -> Result<()> {
    let folder = path.parent().context("a file without a folder")?;
    let synced = std::fs::File::open(folder).and_then(|folder| folder.sync_all());
    synced.with_context(|| format!("cannot sync {}", folder.display()))
}

/// Without a full path, the `PATH` would decide what runs.
fn check_absolute(program: &Path) -> Result<()> {
    ensure!(
        program.is_absolute(),
        "{} is not the full path of a program",
        shown_word(program.as_os_str())
    );
    Ok(())
}

fn harmless(text: &str) -> String {
    text.split('\n')
        .map(printable)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The numbers in a line, from 1 to `most`, as places from 0, in order and each one once. `None` if anything
/// else is in it.
fn numbers(line: &str, most: usize) -> Option<Vec<usize>> {
    let words = line.split([' ', ',']).filter(|word| !word.is_empty());
    let places = words.map(|word| {
        let number: usize = word.parse().ok()?;
        (1..=most).contains(&number).then(|| number - 1)
    });
    let mut places = places.collect::<Option<Vec<_>>>()?;
    places.sort_unstable();
    places.dedup();
    Some(places)
}

/// A command as a shell would read it: what is seen is what runs, word by word.
pub(super) fn shown(command: &Command) -> String {
    let words = std::iter::once(command.get_program()).chain(command.get_args());
    words.map(shown_word).collect::<Vec<_>>().join(" ")
}

fn shown_word(word: &OsStr) -> String {
    let plain = |b: &u8| b.is_ascii_alphanumeric() || b"/._-+=:,@%".contains(b);
    let bytes = word.as_bytes();
    if !bytes.is_empty() && bytes.iter().all(plain) {
        return word.to_string_lossy().into_owned();
    }
    match word.to_str() {
        Some(text) if printable(text) == text => format!("'{}'", text.replace('\'', r"'\''")),
        // What a terminal would obey, hide or can't show, byte by byte.
        _ => {
            let bytes = bytes.iter().map(|b| match b {
                b'\'' | b'\\' => format!("\\{}", char::from(*b)),
                b' '..=b'~' => char::from(*b).to_string(),
                _ => format!("\\x{b:02x}"),
            });
            format!("$'{}'", bytes.collect::<String>())
        }
    }
}

/// The path of a folder or file as a word of a command.
pub(super) fn shown_path(path: &Path) -> String {
    shown_word(&OsString::from(path))
}

/// The terminal, the programs, the network and the clock of this Mac.
struct ThisMac;

impl Outside for ThisMac {
    fn say(&mut self, text: &str) -> Result<()> {
        writeln!(io::stdout(), "{text}").context("cannot write to this terminal")
    }

    fn ask(&mut self, question: &str) -> Result<Option<String>> {
        let mut out = io::stdout();
        write!(out, "{question}")
            .and_then(|()| out.flush())
            .context("cannot write to this terminal")?;
        drop_what_was_typed()?;
        let mut line = String::new();
        let read = io::stdin().read_line(&mut line);
        let read = read.context("cannot read from this terminal")?;
        if !line.ends_with('\n') {
            // The cursor is still behind the question.
            self.say("")?;
        }
        Ok((read > 0).then_some(line))
    }

    fn ask_unseen(&mut self, question: &str) -> Result<Option<String>> {
        ask_unseen(question).map(Some)
    }

    fn run(&mut self, command: Command, limit: Duration) -> Result<Output> {
        launch::run_keeping(command, b"", limit, Stdio::piped(), MOST_SAID)
    }

    fn run_here(&mut self, mut command: Command) -> Result<ExitStatus> {
        let program = command.get_program().to_string_lossy().into_owned();
        command
            .status()
            .with_context(|| format!("cannot run {program}"))
    }

    fn answers(&mut self, addr: SocketAddr, limit: Duration) -> bool {
        TcpStream::connect_timeout(&addr, limit).is_ok()
    }

    fn addresses(&mut self) -> Result<Vec<Present>> {
        this_machine()().context("cannot list the addresses of this Mac")
    }

    fn agent(&mut self, named: &Agent) -> Result<Option<(Agent, Status)>> {
        let status = named.status()?;
        if status == Status::NotInstalled {
            return Ok(None);
        }
        let (launchctl, plutil) = (named.launchctl.clone(), named.plutil.clone());
        let agent = Agent::installed(&named.label, named.folder.clone(), launchctl, plutil)?;
        Ok(Some((agent, status)))
    }

    fn stop_agent(&mut self, agent: &Agent) -> Result<()> {
        agent.stop()
    }

    fn start_agent(&mut self, agent: &Agent) -> Result<()> {
        agent.start()
    }

    fn now(&mut self) -> SystemTime {
        SystemTime::now()
    }

    fn wait(&mut self, time: Duration) {
        std::thread::sleep(time);
    }

    fn account(&mut self) -> Result<(String, u32)> {
        // SAFETY: it takes no arguments and cannot fail.
        let uid = unsafe { libc::getuid() };
        // SAFETY: no other thread of the wizard asks for accounts, so the answer stays valid until it is
        // copied. A null pointer is checked for.
        let name = unsafe {
            let found = libc::getpwuid(uid);
            ensure!(!found.is_null(), "this account has no name");
            CStr::from_ptr((*found).pw_name).to_owned()
        };
        let name = name.into_string().context("the name of this account")?;
        Ok((name, uid))
    }

    fn networks(&mut self) -> Result<Vec<(Present, u8)>> {
        let all = if_addrs::get_if_addrs().context("cannot list the addresses of this Mac")?;
        let networks = all.into_iter().filter_map(|i| match &i.addr {
            if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() => {
                let (addr, length) = (v4.ip.into(), v4.prefixlen);
                let interface = i.name;
                Some((Present { interface, addr }, length))
            }
            _ => None,
        });
        Ok(networks.collect())
    }

    fn own_program(&mut self) -> Result<PathBuf> {
        std::env::current_exe()
            .and_then(std::path::absolute)
            .context("cannot find the path of this program")
    }

    fn parent(&mut self) -> Result<i32> {
        // SAFETY: it takes no arguments, touches no memory and cannot fail.
        Ok(unsafe { libc::getppid() })
    }

    fn process(&mut self, pid: i32) -> Result<(i32, PathBuf, SystemTime)> {
        let (parent, _) = cli::parent_and_name(pid)?;
        Ok((parent, cli::program_of(pid)?, cli::started(pid)?))
    }

    fn ssh_connection(&mut self) -> Result<Option<OsString>> {
        Ok(std::env::var_os("SSH_CONNECTION"))
    }

    fn pair(&mut self, state: &Path) -> Result<Fingerprint> {
        cli::pair_here(state)?.context("the daemon does not run any more")
    }
}

/// ` --state <folder>` if the wizard doesn't work with the usual folder, for the commands that it names.
pub(super) fn state_option(folders: &Folders) -> String {
    if folders.state == folders.home.join(state::STATE_DIR) {
        return String::new();
    }
    format!(" --state {}", shown_path(&folders.state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_the_real_place_is_not_for_tests() {
        // The other half is the example at `Place` that must not compile.
        let folder = tempfile::tempdir().unwrap();
        let made = std::panic::catch_unwind(|| Place::real(folder.path()).is_ok());
        let said = made.unwrap_err();
        let said = said.downcast_ref::<&str>().unwrap();
        assert!(said.contains("must not reach the real place"), "{said}");
    }

    #[test]
    fn setup_the_system_tells_who_runs_this_and_below_what() {
        // These only read, so the real ones can run here.
        let mut mac = ThisMac;
        let (name, uid) = mac.account().unwrap();
        assert!(!name.is_empty());
        // SAFETY: it takes no arguments and cannot fail.
        assert_eq!(uid, unsafe { libc::getuid() });
        assert!(mac.own_program().unwrap().is_absolute());

        // Up to the first process, which belongs to root like some of those in between.
        let mut pid = mac.parent().unwrap();
        while pid > 1 {
            let (parent, program, started) = mac.process(pid).unwrap();
            assert!(program.is_absolute() && started <= SystemTime::now());
            pid = parent;
        }
        let (_, program, _) = mac.process(1).unwrap();
        assert_eq!(program, Path::new("/sbin/launchd"));
        let networks = mac.networks().unwrap();
        assert!(networks
            .iter()
            .all(|(here, length)| !here.addr.is_loopback() && *length <= 32));
    }

    #[test]
    fn setup_a_command_is_shown_word_by_word() {
        for (word, shown) in [
            ("/usr/bin/pmset", "/usr/bin/pmset"),
            ("-c", "-c"),
            ("", "''"),
            ("two words", "'two words'"),
            ("a;b", "'a;b'"),
            ("$(id)", "'$(id)'"),
            ("it's", r"'it'\''s'"),
            ("größe", "'größe'"),
            ("a\nb", r"$'a\x0ab'"),
            ("a\u{202e}'\\b", r"$'a\xe2\x80\xae\'\\b'"),
        ] {
            assert_eq!(shown_word(OsStr::new(word)), shown);
        }
        assert_eq!(shown_word(OsStr::from_bytes(b"a\xffb")), r"$'a\xffb'");
    }

    #[test]
    fn setup_only_numbers_from_the_list_are_a_choice() {
        assert_eq!(numbers("", 3), Some(vec![]));
        assert_eq!(numbers("3, 1 1", 3), Some(vec![0, 2]));
        for bad in ["0", "4", "1 x", "-1", "1-3"] {
            assert_eq!(numbers(bad, 3), None, "{bad}");
        }
    }
}
