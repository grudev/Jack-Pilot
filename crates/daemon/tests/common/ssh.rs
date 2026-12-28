//! For the tests of the SSH step of `jack-pilot setup`: a pretend Mac in a temporary folder.
//!
//! Its administrator and its launchd are pretend. The script of the way back, `install`, `mv`, `rm` and the test modes
//! of `sshd` are the real ones, and only work with files in the temporary folder. The clock that the script
//! reads is pretend too, except where a test runs the script itself on a Mac that has this clock.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use anyhow::Result;
use base64::prelude::{Engine, BASE64_STANDARD};
use jack_pilot::net::Present;
use jack_pilot::service::launchd::{Agent, Status};
use jack_pilot::setup::{self, Folders, Outside, Place, Programs, Ssh, Step};
use serde_json::{json, Value as Json};

use super::pretend_names;

pub const FILE: &str = "050-jack-pilot.conf";
pub const APPLES: &str = "100-macos.conf";
const SHIPPED: &str = "# Options set by macOS that differ from the OpenSSH defaults.\nUsePAM yes\n\
                       AcceptEnv LANG LC_*\nSubsystem\tsftp\t/usr/libexec/sftp-server\n";
pub const JOB: &str = "dev.jackpilot.ssh-way-back";
/// What the setup writes if every answer is the usual one.
pub const NEW: &str =
    "# Written by `jack-pilot setup`. To take it back: `jack-pilot setup --undo`\n\
                       PasswordAuthentication no\nKbdInteractiveAuthentication no\n\
                       AllowUsers dev@10.77.0.0/24 dev@192.168.7.0/24\n";
/// The same from an earlier run, when the tunnel had another address.
pub const EARLIER: &str =
    "# Written by `jack-pilot setup`. To take it back: `jack-pilot setup --undo`\n\
                           PasswordAuthentication no\nKbdInteractiveAuthentication no\n\
                           AllowUsers dev@192.168.7.0/24\n";
/// The other device.
pub const PHONE: &str = "10.77.0.3 50000 10.77.0.10 22";

/// With this the run ends where it is, as with Ctrl-C.
pub struct Stopped;

#[derive(Debug, PartialEq)]
pub enum Ended {
    Well,
    Stopped,
    Refused(String),
}

type Answer = Box<dyn FnMut(&str) -> Option<String>>;
type Hook = Box<dyn FnMut(&Mac, &str)>;

pub struct World {
    pub events: Vec<String>,
    pub moments: usize,
    pub stop_at: Option<usize>,
    answer: Option<Answer>,
    /// Sees each event before anything comes of it, and can change the Mac.
    hook: Option<Hook>,
    /// Only looks, and at each event, also at those that come from the hook.
    watch: Option<Hook>,
    /// Whether launchd has the job of the way back.
    pub loaded: bool,
    /// It has the job but never runs it.
    pub launchd_hangs: bool,
    /// `launchctl` doesn't say what launchd has.
    pub launchd_is_mute: bool,
    /// When launchd ran the job last.
    fired: u64,
    pub boot: String,
    pub clock: u64,
    /// What `sysctl` says instead of the time: its exit code and its whole output.
    pub no_clock: Option<(i32, String)>,
    pub remote_login: bool,
    /// Nobody enters the password any more, so `sudo` gives up.
    pub no_password: bool,
    /// Name, number and shell.
    pub accounts: Vec<(&'static str, u32, &'static str)>,
    /// Who may use SSH, or everybody.
    pub group: Option<Vec<&'static str>>,
    pub user: &'static str,
    /// The processes above the confirmation: number, parent, program and start.
    pub processes: Vec<(i32, i32, PathBuf, SystemTime)>,
    pub connection: Option<&'static str>,
}

#[derive(Clone)]
pub struct Mac {
    dir: Rc<tempfile::TempDir>,
    pub world: Rc<RefCell<World>>,
}

/// Every file and folder below one, with its rights and bytes.
pub type Listing = BTreeMap<PathBuf, (u32, Vec<u8>)>;

impl Mac {
    /// With Remote Login on, one account with one key, and a tunnel that the daemon listens on.
    pub fn new() -> Self {
        Self::below(&std::env::temp_dir())
    }

    /// The same at its real path. The temporary folder of macOS is behind a link.
    pub fn at_its_real_path() -> Self {
        Self::below(&std::env::temp_dir().canonicalize().unwrap())
    }

    fn below(folder: &Path) -> Self {
        let dir = Rc::new(tempfile::tempdir_in(folder).unwrap());
        let world = World {
            events: Vec::new(),
            moments: 0,
            stop_at: None,
            answer: None,
            hook: None,
            watch: None,
            loaded: false,
            launchd_hangs: false,
            launchd_is_mute: false,
            fired: 0,
            boot: "0000AAAA-0000-0000-0000-000000000001".into(),
            clock: 5000,
            no_clock: None,
            remote_login: true,
            no_password: false,
            accounts: vec![("daemon", 1, "/usr/bin/false"), ("dev", 501, "/bin/zsh")],
            group: Some(vec!["dev"]),
            user: "dev",
            processes: Vec::new(),
            connection: None,
        };
        let mac = Self {
            dir,
            world: Rc::new(RefCell::new(world)),
        };
        for (folder, mode) in [
            ("daemons", 0o755),
            ("sshd_config.d", 0o755),
            ("home", 0o755),
            ("home/.ssh", 0o700),
            ("state", 0o700),
        ] {
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(mode).create(mac.path(folder)).unwrap();
        }
        let include = format!(
            "# A comment\n\nInclude {}/*\n",
            mac.path("sshd_config.d").display()
        );
        let main = format!("{include}#Port 22\nAuthorizedKeysFile\t.ssh/authorized_keys\n");
        mac.write("sshd_config", &main, 0o644);
        mac.write(&format!("sshd_config.d/{APPLES}"), SHIPPED, 0o644);
        mac.write(
            "home/.ssh/authorized_keys",
            &format!("{} phone\n", key(1)),
            0o600,
        );
        let config =
            json!({"version": 1, "listen": {"interfaces": [], "addresses": ["10.77.0.10"]}});
        mac.write("state/config.json", &config.to_string(), 0o600);

        mac.answers(usual);
        mac
    }

    /// With the file of an earlier run, which allows less than is needed now.
    pub fn with_earlier_file() -> Self {
        let mac = Self::new();
        mac.write(&format!("sshd_config.d/{FILE}"), EARLIER, 0o644);
        mac
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn write(&self, name: &str, text: &str, mode: u32) {
        let path = self.path(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
    }

    pub fn answers(&self, answer: impl FnMut(&str) -> Option<String> + 'static) {
        self.world.borrow_mut().answer = Some(Box::new(answer));
    }

    pub fn when(&self, hook: impl FnMut(&Mac, &str) + 'static) {
        self.world.borrow_mut().hook = Some(Box::new(hook));
    }

    pub fn watch(&self, watch: impl FnMut(&Mac, &str) + 'static) {
        self.world.borrow_mut().watch = Some(Box::new(watch));
    }

    pub fn names(&self) -> (Folders, Programs) {
        let (folders, mut programs) = pretend_names(self.dir.path());
        programs.sshd = "/usr/sbin/sshd".into();
        programs.sshd_session = "/usr/libexec/sshd-session".into();
        programs.ssh_keygen = "/usr/bin/ssh-keygen".into();
        programs.install = "/usr/bin/install".into();
        programs.mv = "/bin/mv".into();
        programs.rm = "/bin/rm".into();
        (folders, programs)
    }

    pub fn place(&self) -> Place {
        let (folders, programs) = self.names();
        Place::new(folders, programs, Box::new(self.clone()))
    }

    pub fn attempt(&self, work: impl FnOnce(&mut Place) -> Result<()>) -> Ended {
        let mut place = self.place();
        match catch_unwind(AssertUnwindSafe(|| work(&mut place))) {
            Ok(Ok(())) => Ended::Well,
            Ok(Err(e)) => Ended::Refused(format!("{e:#}")),
            Err(end) if end.is::<Stopped>() => Ended::Stopped,
            Err(end) => resume_unwind(end),
        }
    }

    /// For a new run, which ends at this event.
    pub fn fresh(&self, stop_at: Option<usize>) {
        let mut world = self.world.borrow_mut();
        world.events.clear();
        (world.moments, world.stop_at) = (0, stop_at);
    }

    /// The wizard with this step alone.
    pub fn run_until(&self, stop_at: Option<usize>) -> Ended {
        self.fresh(stop_at);
        self.attempt(|place| setup::run(place, &mut steps()))
    }

    pub fn run(&self) -> Ended {
        self.run_until(None)
    }

    pub fn undo_until(&self, stop_at: Option<usize>) -> Ended {
        self.fresh(stop_at);
        self.attempt(|place| setup::undo(place, &mut steps()))
    }

    pub fn undo(&self) -> Ended {
        self.undo_until(None)
    }

    /// `--confirm-ssh`, as what runs above it says. The events go behind those of the wizard.
    pub fn confirm(&self) -> Ended {
        self.attempt(setup::confirm_ssh)
    }

    /// A session as sshd opens it: a first process with the connection, one below it after the login, and the
    /// shell.
    pub fn session(&self, began: SystemTime, logged_in: SystemTime, from: &'static str) {
        let sshd = PathBuf::from("/usr/libexec/sshd-session");
        let mut world = self.world.borrow_mut();
        world.processes = vec![
            (500, 400, "/bin/zsh".into(), logged_in),
            (400, 300, sshd.clone(), logged_in),
            (300, 1, sshd, began),
        ];
        world.connection = Some(from);
    }

    /// Somebody logs in from the other device in the third second and confirms.
    pub fn confirms_soon(&self) {
        let mut seconds = 0;
        self.when(move |mac, event| {
            seconds += usize::from(event == "wait" && mac.conf().as_deref() == Some(NEW));
            if event == "wait" && seconds == 3 {
                let now = SystemTime::now();
                mac.session(now, now, PHONE);
                if mac.confirm() == Ended::Stopped {
                    resume_unwind(Box::new(Stopped));
                }
            }
        });
    }

    pub fn conf(&self) -> Option<String> {
        std::fs::read_to_string(self.path("sshd_config.d").join(FILE)).ok()
    }

    /// The folder of sshd, and where the way back lies.
    pub fn listing(&self) -> Listing {
        let mut all = BTreeMap::new();
        for folder in ["sshd_config.d", "daemons", "ssh_own"] {
            list(&self.path(folder), self.dir.path(), &mut all);
        }
        all
    }

    /// Time goes by without the wizard, and launchd does its part.
    pub fn later(&self, seconds: u64) {
        for _ in 0..seconds {
            self.world.borrow_mut().clock += 1;
            self.launchd();
        }
    }

    /// The Mac sleeps so long. launchd makes up for all that it missed with one run.
    pub fn sleep(&self, seconds: u64) {
        self.world.borrow_mut().clock += seconds;
        self.launchd();
    }

    /// The Mac starts anew.
    pub fn restart(&self) {
        let loaded = self.path("daemons").join(format!("{JOB}.plist")).exists();
        {
            let mut world = self.world.borrow_mut();
            world.boot = "0000AAAA-0000-0000-0000-000000000002".into();
            (world.clock, world.fired, world.loaded) = (20, 0, loaded);
        }
        self.launchd();
    }

    fn launchd(&self) {
        let due = {
            let world = self.world.borrow();
            world.loaded && !world.launchd_hangs && world.clock >= world.fired + 10
        };
        if due {
            self.fire();
        }
    }

    /// Runs the job as its plist says, only with the pretend clock.
    fn fire(&self) {
        let (boot, (code, clock)) = {
            let mut world = self.world.borrow_mut();
            world.fired = world.clock;
            let clock = world.no_clock.clone();
            let clock = clock.unwrap_or_else(|| (0, format!("{}\n", world.clock)));
            (format!("{}\n", world.boot), clock)
        };
        let words = self.job();
        assert_eq!(words[0], "/bin/sh");
        // The second one is for a Mac that has a daemon too.
        let launchctl = Path::new(&words[5]);
        assert!(
            launchctl == Path::new("/pretend/launchctl")
                || launchctl == self.path("tools/launchctl"),
            "{words:?}"
        );
        let Ok(script) = std::fs::read_to_string(&words[1]) else {
            return;
        };
        let script = with_answer(&script, "kern.bootsessionuuid", 0, &boot);
        let script = with_answer(&script, "kern.monotonicclock", code, &clock);
        self.write("way-back-with-the-pretend-clock", &script, 0o644);
        let mut command = Command::new("/bin/sh");
        command
            .arg(self.path("way-back-with-the-pretend-clock"))
            .args(&words[2..5]);
        let out = command.arg("/bin/echo").env_clear().output().unwrap();
        assert!(out.status.success(), "{out:?}");
        if !out.stdout.is_empty() {
            assert_eq!(out.stdout, format!("bootout system/{JOB}\n").as_bytes());
            self.world.borrow_mut().loaded = false;
        }
    }

    /// The command of the job, from the plist that launchd would read, or that it has read already.
    pub fn job(&self) -> Vec<String> {
        let plist = self.path("daemons").join(format!("{JOB}.plist"));
        let mut plutil = Command::new("/usr/bin/plutil");
        let out = plutil
            .args(["-convert", "json", "-o", "-"])
            .arg(plist)
            .output()
            .unwrap();
        let job: Json = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(job["Label"], JOB);
        assert_eq!(
            (&job["RunAtLoad"], &job["StartInterval"]),
            (&json!(true), &json!(10))
        );
        let words = job["ProgramArguments"].as_array().unwrap().iter();
        words
            .map(|word| word.as_str().unwrap().to_string())
            .collect()
    }

    pub fn events(&self) -> Vec<String> {
        self.world.borrow().events.clone()
    }

    /// The commands that ran as an administrator, with ROOT for the folder of this Mac.
    pub fn root_commands(&self) -> Vec<String> {
        let events = self.events();
        let commands = events.iter().filter_map(|e| e.strip_prefix("root "));
        commands
            .map(|c| c.replace(self.dir.path().to_str().unwrap(), "ROOT"))
            .collect()
    }

    /// Everything that was shown or asked, with each line end and each group of spaces as one space.
    pub fn said(&self) -> String {
        let events = self.events();
        let shown = events
            .iter()
            .filter_map(|e| e.strip_prefix("say ").or(e.strip_prefix("ask ")));
        let words: Vec<_> = shown.flat_map(str::split_whitespace).collect();
        words.join(" ")
    }

    /// What a `sudo` does that the wizard left behind, when it gets its password at last.
    pub fn runs_late(&self, event: &str) -> bool {
        let words = event.strip_prefix("root ").unwrap().split('|');
        self.administrator(&words.map(String::from).collect::<Vec<_>>()) == 0
    }

    /// Something happens, and the run can end here.
    pub fn moment(&self, event: &str) {
        let watch = self.world.borrow_mut().watch.take();
        if let Some(mut watch) = watch {
            watch(self, event);
            self.world.borrow_mut().watch = Some(watch);
        }
        let hook = {
            let mut world = self.world.borrow_mut();
            world.events.push(event.into());
            world.moments += 1;
            if world.stop_at == Some(world.moments) {
                drop(world);
                // Without the message of a panic.
                resume_unwind(Box::new(Stopped));
            }
            world.hook.take()
        };
        // It is away while it works, so what it does itself doesn't call it.
        if let Some(mut hook) = hook {
            let ended = catch_unwind(AssertUnwindSafe(|| hook(self, event)));
            self.world.borrow_mut().hook.get_or_insert(hook);
            ended.unwrap_or_else(|end| resume_unwind(end));
        }
    }

    /// What an administrator would do, but only in the folder of this Mac. The owner stays.
    fn administrator(&self, words: &[String]) -> i32 {
        let ours = |word: &String| Path::new(word).starts_with(self.dir.path());
        let mut command = Command::new(&words[0]);
        match words[0].as_str() {
            "/usr/bin/install" => {
                assert!(ours(words.last().unwrap()));
                let mut args = words[1..].iter();
                while let Some(word) = args.next() {
                    match word.as_str() {
                        "-o" | "-g" => drop(args.next()),
                        _ => drop(command.arg(word)),
                    }
                }
            }
            "/bin/mv" | "/bin/rm" => {
                assert!(words[1..]
                    .iter()
                    .all(|word| word.starts_with('-') || ours(word)));
                command.args(&words[1..]);
            }
            program => {
                assert_eq!(program, "/pretend/launchctl");
                let plist = self.path("daemons").join(format!("{JOB}.plist"));
                let job = format!("system/{JOB}");
                if words[1..] == ["bootstrap", "system", plist.to_str().unwrap()] {
                    self.world.borrow_mut().loaded = true;
                    if !self.world.borrow().launchd_hangs {
                        self.fire();
                    }
                    return 0;
                }
                assert_eq!(words[1..], ["bootout", job.as_str()]);
                let loaded = std::mem::take(&mut self.world.borrow_mut().loaded);
                return if loaded { 0 } else { 3 };
            }
        }
        let out = command.output().unwrap();
        if !out.status.success() {
            // Printed by the test itself, so it is seen only if the test fails.
            println!("{words:?}: {}", String::from_utf8_lossy(&out.stderr));
        }
        out.status.code().unwrap()
    }

    fn accounts(&self, words: &[String]) -> (i32, String) {
        let world = self.world.borrow();
        let words: Vec<_> = words.iter().map(String::as_str).collect();
        let lines =
            |line: &dyn Fn(&(&str, u32, &str)) -> String| world.accounts.iter().map(line).collect();
        match words[..] {
            ["/pretend/dscl", ".", "-list", "/Groups"] => {
                let group = world
                    .group
                    .as_ref()
                    .map_or("", |_| "com.apple.access_ssh\n");
                (0, format!("admin\n{group}staff\n"))
            }
            ["/pretend/dscl", ".", "-list", "/Users", "UniqueID"] => {
                (0, lines(&|(name, uid, _)| format!("{name:<24}{uid}\n")))
            }
            ["/pretend/dscl", ".", "-list", "/Users", "UserShell"] => {
                (0, lines(&|(name, _, shell)| format!("{name:<24}{shell}\n")))
            }
            ["/pretend/dsmemberutil", "checkmembership", "-U", name, "-G", "com.apple.access_ssh"] =>
            {
                let not = if world.group.as_ref().unwrap().contains(&name) {
                    ""
                } else {
                    "not "
                };
                (0, format!("user is {not}a member of the group\n"))
            }
            _ => panic!("{words:?}"),
        }
    }
}

impl Outside for Mac {
    fn say(&mut self, text: &str) -> Result<()> {
        self.moment(&format!("say {text}"));
        Ok(())
    }

    fn ask(&mut self, question: &str) -> Result<Option<String>> {
        self.moment(&format!("ask {question}"));
        let mut answer = self.world.borrow_mut().answer.take().unwrap();
        let line = answer(question);
        self.world.borrow_mut().answer = Some(answer);
        Ok(line.map(|line| format!("{line}\n")))
    }

    fn run(&mut self, mut command: Command, _: Duration) -> Result<Output> {
        let words = words(&command);
        let done = |code: i32, said: String| Output {
            status: ExitStatus::from_raw(code << 8),
            stdout: said.into(),
            stderr: Vec::new(),
        };
        self.world
            .borrow_mut()
            .events
            .push(format!("run {}", words.join(" ")));
        Ok(match words[0].as_str() {
            "/usr/sbin/sshd" => {
                assert!(words[1] == "-t" || words[1..3] == ["-T", "-C"], "{words:?}");
                assert!(words[words.len() - 4..][0] == "-f", "{words:?}");
                assert!(Path::new(&words[words.len() - 3]).starts_with(self.dir.path()));
                command.output()?
            }
            "/usr/bin/ssh-keygen" => command.output()?,
            "/pretend/sysctl" => {
                assert_eq!(
                    words[1..],
                    ["-n", "kern.bootsessionuuid", "kern.monotonicclock"]
                );
                let world = self.world.borrow();
                let (code, said) = world
                    .no_clock
                    .clone()
                    .unwrap_or_else(|| (0, format!("{}\n{}\n", world.boot, world.clock)));
                done(code, said)
            }
            "/pretend/open" => done(0, String::new()),
            "/pretend/dscl" | "/pretend/dsmemberutil" => {
                let (code, said) = self.accounts(&words);
                done(code, said)
            }
            program => {
                assert_eq!(program, "/pretend/launchctl");
                assert_eq!(words[1..], ["print".to_string(), format!("system/{JOB}")]);
                let world = self.world.borrow();
                let code = match (world.launchd_is_mute, world.loaded) {
                    (true, _) => 1,
                    (_, true) => 0,
                    _ => 113,
                };
                done(code, String::new())
            }
        })
    }

    fn run_here(&mut self, command: Command) -> Result<ExitStatus> {
        let words = words(&command);
        assert_eq!(words[..2], ["/pretend/sudo", "--"]);
        self.moment(&format!("root {}", words[2..].join("|")));
        let no_password = self.world.borrow().no_password;
        let code = if no_password {
            1
        } else {
            self.administrator(&words[2..])
        };
        self.moment("after root");
        Ok(ExitStatus::from_raw(code << 8))
    }

    fn answers(&mut self, addr: SocketAddr, _: Duration) -> bool {
        assert_eq!(addr, "127.0.0.1:22".parse().unwrap());
        self.world.borrow().remote_login
    }

    fn addresses(&mut self) -> Result<Vec<Present>> {
        let mut all = vec![Present {
            interface: "lo0".into(),
            addr: "127.0.0.1".parse()?,
        }];
        all.extend(self.networks()?.into_iter().map(|(here, _)| here));
        Ok(all)
    }

    fn agent(&mut self, _: &Agent) -> Result<Option<(Agent, Status)>> {
        unreachable!("this step does not ask for the daemon")
    }

    fn stop_agent(&mut self, _: &Agent) -> Result<()> {
        unreachable!("this step does not stop the daemon")
    }

    fn start_agent(&mut self, _: &Agent) -> Result<()> {
        unreachable!("this step does not start the daemon")
    }

    /// The files have the times of the real clock.
    fn now(&mut self) -> SystemTime {
        SystemTime::now()
    }

    fn wait(&mut self, time: Duration) {
        assert_eq!(time, Duration::from_secs(1));
        self.moment("wait");
        self.later(1);
    }

    fn point(&mut self, what: &str) {
        self.moment(&format!("point {what}"));
    }

    fn account(&mut self) -> Result<(String, u32)> {
        // The number of the real one, because the files belong to it.
        let uid = std::fs::metadata(self.dir.path())?.uid();
        Ok((self.world.borrow().user.into(), uid))
    }

    fn networks(&mut self) -> Result<Vec<(Present, u8)>> {
        let networks = [("en0", "192.168.7.10", 24), ("utun4", "10.77.0.10", 32)];
        let networks = networks.map(|(interface, addr, length)| {
            let addr = addr.parse().unwrap();
            (
                Present {
                    interface: interface.into(),
                    addr,
                },
                length,
            )
        });
        Ok(networks.into())
    }

    fn own_program(&mut self) -> Result<PathBuf> {
        Ok("/Applications/Jack Pilot/jack-pilot".into())
    }

    fn parent(&mut self) -> Result<i32> {
        Ok(500)
    }

    fn process(&mut self, pid: i32) -> Result<(i32, PathBuf, SystemTime)> {
        let world = self.world.borrow();
        let found = world.processes.iter().find(|p| p.0 == pid);
        let (_, parent, program, started) =
            found.ok_or_else(|| anyhow::anyhow!("no process {pid}"))?;
        Ok((*parent, program.clone(), *started))
    }

    fn ssh_connection(&mut self) -> Result<Option<OsString>> {
        Ok(self.world.borrow().connection.map(OsString::from))
    }
}

/// The script of the way back with a pretend answer of `sysctl` to its question for this name. No program is made
/// for it: macOS looks at each new one before it runs, and that takes long.
pub fn with_answer(script: &str, name: &str, code: i32, said: &str) -> String {
    let asks = format!("/usr/sbin/sysctl -n {name}");
    assert_eq!(script.matches(&asks).count(), 1);
    script.replace(&asks, &format!("{{ printf '%s' '{said}'; exit {code}; }}"))
}

pub fn steps() -> Vec<Box<dyn Step>> {
    vec![Box::new(Ssh)]
}

/// Yes to the setup, and Enter or the first one of a list.
pub fn usual(question: &str) -> Option<String> {
    let answer = match question {
        q if q.starts_with("Change this answer?") || q.starts_with("Leave SSH like this") => "n",
        q if q.contains("[y/N]") => "y",
        q if q.starts_with("Their numbers") => "1",
        _ => "",
    };
    Some(answer.into())
}

/// A public key that nobody has the other half of, as a line without a comment.
pub fn key(number: u8) -> String {
    let mut bytes = vec![0, 0, 0, 11];
    bytes.extend(b"ssh-ed25519");
    bytes.extend([0, 0, 0, 32]);
    bytes.extend([number; 32]);
    format!("ssh-ed25519 {}", BASE64_STANDARD.encode(bytes))
}

fn words(command: &Command) -> Vec<String> {
    let words = std::iter::once(command.get_program()).chain(command.get_args());
    words.map(|w| w.to_str().unwrap().to_string()).collect()
}

fn list(path: &Path, root: &Path, all: &mut Listing) {
    let Ok(meta) = path.symlink_metadata() else {
        return;
    };
    let mut bytes = Vec::new();
    if meta.is_dir() {
        for entry in std::fs::read_dir(path).unwrap() {
            list(&entry.unwrap().path(), root, all);
        }
    } else {
        bytes = std::fs::read(path).unwrap();
    }
    all.insert(
        path.strip_prefix(root).unwrap().into(),
        (meta.permissions().mode() & 0o7777, bytes),
    );
}
