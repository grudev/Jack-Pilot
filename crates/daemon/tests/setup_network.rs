//! The first two steps of `jack-pilot setup` on a pretend Mac: the check of the basics, and WireGuard. Nothing
//! here asks the network, launchd or a VPN of this Mac.

mod common;

use std::cell::RefCell;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use anyhow::{bail, Result};
use common::pretend_names;
use jack_pilot::net::Present;
use jack_pilot::service::launchd::{Agent, Status};
use jack_pilot::setup::{
    self, Change, Found, Outside, Place, Plan, Step, System, Thing, Value, WireGuard,
};
use jack_pilot::state::{State, NO_BACKUP_MARK};
use serde_json::{json, Value as Json};

const HOME: (&str, &str) = ("en0", "192.168.1.20");
const TUNNEL: (&str, &str) = ("utun4", "10.77.0.10");
const OTHER_VPN: (&str, &str) = ("utun3", "10.90.0.3");
const SHARED: (&str, &str) = ("utun2", "100.101.102.103");
const GATEWAY: &str = "10.77.0.1";

/// Parts of the questions.
const IS_IT: &str = "Is utun4 with 10.77.0.10 your WireGuard?";
const WHICH: &str = "Its number, or Enter for none:";
const ASK_GATEWAY: &str = "Address of the gateway";
const ALL_THE_SAME: &str = "Use 10.77.0.10 all the same?";
const DO_IT: &str = "Do this now?";
const GO_ON: &str = "Go on all the same?";
const ENDED: &str = "Press Enter when it has ended:";

/// With this the run ends where it is, as with Ctrl-C.
struct Stopped;

type Hook = Box<dyn FnMut()>;

struct World {
    /// By which the place names the agent.
    label: String,
    macos: Option<&'static str>,
    filevault: Option<&'static str>,
    addresses: Vec<(&'static str, &'static str)>,
    gateway_answers: bool,
    /// The state folder of the installed agent, and whether launchd runs it.
    agent: Option<(PathBuf, Status)>,
    /// What launchd says instead when it is asked for the first time. An error for `None`.
    first_status: Option<Option<Status>>,
    /// A daemon that runs, with its lock.
    daemon: Option<State>,
    /// What happens right after the agent has stopped.
    after_stop: Option<Hook>,
    /// With this error. Whether the daemon ends all the same is the second part.
    stop_fails: Option<(&'static str, bool)>,
    start_fails: bool,
    /// The questions that are expected, in order, each by a part of it and with its answer.
    answers: Vec<(&'static str, Option<&'static str>)>,
    /// Everything that happened, in order.
    events: Vec<String>,
    moments: usize,
    stop_at: Option<usize>,
}

struct Mac {
    dir: tempfile::TempDir,
    world: Rc<RefCell<World>>,
}

struct Pretend(Rc<RefCell<World>>);

impl Pretend {
    fn moment(&self, event: String) {
        let mut world = self.0.borrow_mut();
        world.events.push(event);
        world.moments += 1;
        if world.stop_at == Some(world.moments) {
            drop(world);
            // Without the message of a panic.
            resume_unwind(Box::new(Stopped));
        }
    }
}

impl Outside for Pretend {
    fn say(&mut self, text: &str) -> Result<()> {
        self.moment(format!("say {text}"));
        Ok(())
    }

    fn ask(&mut self, question: &str) -> Result<Option<String>> {
        self.moment(format!("ask {question}"));
        let mut world = self.0.borrow_mut();
        assert!(!world.answers.is_empty(), "unexpected: {question}");
        let (part, answer) = world.answers.remove(0);
        assert!(question.contains(part), "{question} instead of {part}");
        if part == ENDED && answer.is_some() {
            world.daemon = None;
        }
        Ok(answer.map(|answer| format!("{answer}\n")))
    }

    fn run(&mut self, command: Command, limit: Duration) -> Result<Output> {
        let words = std::iter::once(command.get_program()).chain(command.get_args());
        let words: Vec<_> = words.map(|w| w.to_str().unwrap()).collect();
        self.moment(format!("run {}", words.join(" ")));
        assert!(limit <= Duration::from_secs(10));
        let world = self.0.borrow();
        let said = match words[0] {
            "/pretend/sw_vers" => world.macos,
            "/pretend/fdesetup" => world.filevault,
            "/pretend/ping" => world.gateway_answers.then_some(""),
            "/pretend/sysctl" => Some("0000AAAA-0000-0000-0000-000000000001\n"),
            other => panic!("{other}"),
        };
        Ok(Output {
            status: ExitStatus::from_raw(if said.is_some() { 0 } else { 2 << 8 }),
            stdout: said.unwrap_or_default().into(),
            stderr: Vec::new(),
        })
    }

    fn run_here(&mut self, _: Command) -> Result<ExitStatus> {
        unreachable!("these steps need no administrator")
    }

    fn answers(&mut self, _: SocketAddr, _: Duration) -> bool {
        unreachable!("these steps open no connection")
    }

    fn addresses(&mut self) -> Result<Vec<Present>> {
        let present = |(interface, addr): &(&str, &str)| Present {
            interface: interface.to_string(),
            addr: addr.parse().unwrap(),
        };
        Ok(self.0.borrow().addresses.iter().map(present).collect())
    }

    fn agent(&mut self, named: &Agent) -> Result<Option<(Agent, Status)>> {
        let mut world = self.0.borrow_mut();
        world.events.push(format!("agent {}", named.label));
        assert_eq!(named.label, world.label);
        assert_eq!(named.launchctl, Path::new("/pretend/launchctl"));
        assert!(named.folder.ends_with("agents"));
        let first = world.first_status.take();
        if first == Some(None) {
            bail!("launchd does not answer");
        }
        Ok(world.agent.as_ref().map(|(state, status)| {
            let mut agent = named.clone();
            agent.state.clone_from(state);
            (agent, first.flatten().unwrap_or(*status))
        }))
    }

    fn stop_agent(&mut self, agent: &Agent) -> Result<()> {
        self.0.borrow_mut().events.push("stop".into());
        let mut world = self.0.borrow_mut();
        assert_eq!(agent.label, world.label);
        assert_eq!(agent.state, world.agent.as_ref().unwrap().0);
        if let Some((error, ends)) = world.stop_fails {
            if ends {
                world.daemon = None;
            }
            bail!(error);
        }
        world.agent.as_mut().unwrap().1 = Status::NotLoaded;
        world.daemon = None;
        if let Some(hook) = &mut world.after_stop {
            hook();
        }
        Ok(())
    }

    /// As the real daemon, it needs the lock and a good config. One that runs is left alone.
    fn start_agent(&mut self, agent: &Agent) -> Result<()> {
        let mut world = self.0.borrow_mut();
        world.events.push("start".into());
        assert_eq!(agent.label, world.label);
        if world.start_fails {
            bail!("launchd says no");
        }
        if world.daemon.is_some() {
            return Ok(());
        }
        std::fs::set_permissions(&agent.state, PermissionsExt::from_mode(0o700))?;
        world.daemon = Some(State::open(&agent.state)?);
        world.agent.as_mut().unwrap().1 = Status::Running { pid: 1 };
        Ok(())
    }

    fn now(&mut self) -> SystemTime {
        unreachable!("these steps don't ask for the time")
    }

    fn wait(&mut self, _: Duration) {
        unreachable!("these steps don't wait")
    }

    fn point(&mut self, what: &str) {
        self.moment(format!("point {what}"));
    }
}

/// Stands behind the others and shows that the setup came so far.
struct Next;

const REACHED: &str = "The next step was reached.";

impl Step for Next {
    fn id(&self) -> &'static str {
        "next"
    }
    fn title(&self) -> &'static str {
        "Next"
    }
    fn check(&mut self, _: &mut Place) -> Result<Found> {
        Ok(Found::AlreadyRight(REACHED.into()))
    }
    fn explain(&self) -> String {
        unreachable!()
    }
    fn plan(&mut self, _: &mut Place) -> Result<Plan> {
        unreachable!()
    }
    fn look(&mut self, _: &mut Place, _: &Thing) -> Result<Value> {
        unreachable!()
    }
    fn make(&mut self, _: &mut Place, _: &Change) -> Result<()> {
        unreachable!()
    }
    fn undo(&mut self, _: &mut Place, _: &Change) -> Result<()> {
        unreachable!()
    }
    fn verify(&mut self, _: &mut Place) -> Result<()> {
        unreachable!()
    }
}

#[derive(Debug, PartialEq)]
enum Ended {
    Well,
    Stopped,
    Refused(String),
}

impl Mac {
    /// Everything is fine on it, and it has these addresses.
    fn with(addresses: &[(&'static str, &'static str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&state)
            .unwrap();
        // The mark that `tmutil` would leave, so that nothing starts it here.
        let mut mark = Command::new("/usr/bin/xattr");
        mark.args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"]);
        assert!(mark.arg(&state).status().unwrap().success());
        let world = World {
            label: pretend_names(dir.path()).0.label,
            macos: Some("26.1\n"),
            filevault: Some("FileVault is On.\n"),
            addresses: addresses.to_vec(),
            gateway_answers: true,
            agent: None,
            first_status: None,
            daemon: None,
            after_stop: None,
            stop_fails: None,
            start_fails: false,
            answers: Vec::new(),
            events: Vec::new(),
            moments: 0,
            stop_at: None,
        };
        Self {
            dir,
            world: Rc::new(RefCell::new(world)),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// `config.json` with these settings, as a person would write it.
    fn configured(self, mut config: Json) -> Self {
        config["version"] = json!(1);
        self.write_config(&config);
        self
    }

    fn write_config(&self, config: &Json) {
        let path = self.path("state/config.json");
        std::fs::write(&path, config.to_string()).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).unwrap();
    }

    fn config(&self) -> Json {
        let bytes = std::fs::read(self.path("state/config.json")).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn listens_on(&self) -> Json {
        self.config()["listen"]["addresses"].clone()
    }

    fn go(
        &self,
        undo: bool,
        jack: bool,
        mut steps: Vec<Box<dyn Step>>,
        answers: &[(&'static str, Option<&'static str>)],
    ) -> Ended {
        {
            let mut world = self.world.borrow_mut();
            world.answers = answers.to_vec();
            world.events.clear();
            world.moments = 0;
        }
        let (mut folders, mut programs) = pretend_names(self.dir.path());
        folders.label.clone_from(&self.world.borrow().label);
        if jack {
            programs.jack = Some(self.path("jack"));
        }
        let mut place = Place::new(folders, programs, Box::new(Pretend(self.world.clone())));
        let ended = catch_unwind(AssertUnwindSafe(|| {
            if undo {
                setup::undo(&mut place, &mut steps)
            } else {
                setup::run(&mut place, &mut steps)
            }
        }));
        let ended = match ended {
            Ok(Ok(())) => Ended::Well,
            Ok(Err(e)) => Ended::Refused(format!("{e:#}")),
            Err(end) if end.is::<Stopped>() => return Ended::Stopped,
            Err(end) => resume_unwind(end),
        };
        let left = &self.world.borrow().answers;
        assert!(left.is_empty(), "never asked: {left:?}");
        for line in self.events().iter().filter_map(|e| e.strip_prefix("say ")) {
            for line in line.lines() {
                // A path is one word, however long.
                let long = line.contains(self.dir.path().to_str().unwrap());
                assert!(line.chars().count() <= 80 || long, "{line}");
            }
        }
        ended
    }

    /// The step for WireGuard, and one behind it.
    fn run(&self, answers: &[(&'static str, Option<&'static str>)]) -> Ended {
        self.go(
            false,
            false,
            vec![Box::new(WireGuard), Box::new(Next)],
            answers,
        )
    }

    fn undo(&self, answers: &[(&'static str, Option<&'static str>)]) -> Ended {
        self.go(true, false, vec![Box::new(WireGuard)], answers)
    }

    /// The check of the basics, and one step behind it.
    fn basics(&self, jack: bool, answers: &[(&'static str, Option<&'static str>)]) -> Ended {
        let steps: Vec<Box<dyn Step>> = vec![Box::new(System::default()), Box::new(Next)];
        self.go(false, jack, steps, answers)
    }

    fn events(&self) -> Vec<String> {
        self.world.borrow().events.clone()
    }

    /// Everything that was shown or asked, with each line end and each group of spaces as one space.
    fn said(&self) -> String {
        let events = self.events();
        let shown = events
            .iter()
            .filter_map(|e| e.strip_prefix("say ").or(e.strip_prefix("ask ")));
        let words: Vec<_> = shown.flat_map(str::split_whitespace).collect();
        words.join(" ")
    }

    fn says(&self, parts: &[&str]) {
        let said = self.said();
        for part in parts {
            assert!(said.contains(part), "without \"{part}\": {said}");
        }
    }

    /// A program `jack` that says its version.
    fn has_jack(&self) {
        let jack = self.path("jack");
        std::fs::write(&jack, "#!/bin/sh\necho '9.8.7 (Jack)'\n").unwrap();
        std::fs::set_permissions(&jack, PermissionsExt::from_mode(0o700)).unwrap();
        // macOS looks at each new program when it starts for the first time, at one after the other for the
        // whole Mac. On a busy one that takes longer than the wizard waits for an answer. So the first start is
        // here, without a limit.
        let said = std::process::Command::new(&jack).output().unwrap();
        assert!(said.status.success());
    }

    /// A daemon of launchd that runs, with the state folder of this Mac.
    fn has_agent(&self) {
        let state = self.path("state");
        let mut world = self.world.borrow_mut();
        world.daemon = Some(State::open(&state).unwrap());
        world.agent = Some((state, Status::Running { pid: 1 }));
    }

    /// Where these happened, which has to be in this order.
    fn in_order(&self, parts: &[&str]) {
        let events = self.events();
        let mut from = 0;
        for part in parts {
            let at = events[from..].iter().position(|e| e.contains(part));
            from += at.unwrap_or_else(|| panic!("no \"{part}\" after {from}: {events:#?}")) + 1;
        }
    }
}

const YES: Option<&str> = Some("y");
const NO: Option<&str> = Some("n");
const ENTER: Option<&str> = Some("");
/// To the end, with one tunnel and without the check of the gateway.
const SAVES: [(&str, Option<&str>); 3] = [(IS_IT, YES), (ASK_GATEWAY, ENTER), (DO_IT, YES)];

#[test]
fn setup_system_needs_jack() {
    let mac = Mac::with(&[HOME]);
    // No error: somebody without Jack did nothing wrong.
    assert_eq!(mac.basics(false, &[]), Ended::Well);
    mac.says(&[
        "There is no program `jack` in the PATH.",
        "Install Jack, or add the folder of `jack` to PATH.",
        "To go on, run `jack-pilot setup",
    ]);
    assert!(!mac.said().contains(REACHED), "{}", mac.said());
    assert!(!mac.said().to_lowercase().contains("error"));

    mac.has_jack();
    assert_eq!(mac.basics(true, &[]), Ended::Well);
    mac.says(&["macOS 26.1", "9.8.7 (Jack)", "FileVault is on.", REACHED]);

    // One that is there and doesn't answer is for the person to judge.
    std::fs::write(mac.path("jack"), "#!/bin/sh\nexit 1\n").unwrap();
    assert_eq!(mac.basics(true, &[(GO_ON, YES)]), Ended::Well);
    mac.says(&["`jack --version`", REACHED]);
    mac.has_jack();
    mac.world.borrow_mut().macos = None;
    assert_eq!(mac.basics(true, &[(GO_ON, YES)]), Ended::Well);
    mac.says(&["macOS version: This could not be checked.", REACHED]);
}

#[test]
fn setup_system_lets_the_user_go_on_without_filevault() {
    let mac = Mac::with(&[HOME]);
    mac.has_jack();
    mac.world.borrow_mut().filevault = Some("FileVault is Off.\n");
    assert_eq!(mac.basics(true, &[(GO_ON, YES)]), Ended::Well);
    mac.says(&["FileVault is off", "read your projects", REACHED]);

    assert_eq!(mac.basics(true, &[(GO_ON, NO)]), Ended::Well);
    mac.says(&["FileVault is off", "To go on, run `jack-pilot setup"]);
    assert!(!mac.said().contains(REACHED), "{}", mac.said());

    for unclear in [None, Some("something new\n")] {
        mac.world.borrow_mut().filevault = unclear;
        assert_eq!(mac.basics(true, &[(GO_ON, YES)]), Ended::Well);
        mac.says(&["Whether FileVault is on could not be read.", REACHED]);
        assert!(!mac.said().contains("FileVault is off"));
    }
    // It changed nothing.
    assert!(!mac.path("state/setup.json").exists());
    assert!(!mac.path("state/config.json").exists());
}

#[test]
fn setup_wireguard_saves_the_right_address_beside_another_vpn() {
    let link_local = ("utun0", "fe80::1");
    // The numbers of the list, in the order of the addresses.
    let mac = Mac::with(&[link_local, OTHER_VPN, HOME, TUNNEL]);
    let gateway = [(ASK_GATEWAY, Some(GATEWAY)), (DO_IT, YES)];
    let choose = |number| [&[(WHICH, Some(number))][..], &gateway].concat();
    assert_eq!(mac.run(&choose("2")), Ended::Well);
    mac.says(&[
        "1. utun3 with 10.90.0.3",
        "2. utun4 with 10.77.0.10",
        "3. none of these",
        "The gateway 10.77.0.1 answers.",
        REACHED,
    ]);
    assert!(!mac.said().contains("fe80::1") && !mac.said().contains("192.168.1.20"));
    let ping = "run /pretend/ping -n -q -o -c 3 -t 5 -S 10.77.0.10 10.77.0.1";
    assert!(mac.events().iter().any(|e| e == ping), "{:?}", mac.events());
    assert_eq!(
        mac.config()["listen"],
        json!({ "interfaces": ["en*"], "addresses": ["10.77.0.10"] })
    );
    // Once it is right, nothing is asked.
    assert_eq!(mac.run(&[]), Ended::Well);
    mac.says(&["Already right: utun4 has 10.77.0.10"]);

    // An address that other VPNs use comes last, whatever the system says first, and with a remark.
    let mac = Mac::with(&[SHARED, HOME, TUNNEL]);
    assert_eq!(mac.run(&choose("1")), Ended::Well);
    mac.says(&[
        "what other VPNs give out as a rule",
        "1. utun4 with 10.77.0.10 2. utun2 with 100.101.102.103 (probably another VPN)",
    ]);
    assert_eq!(mac.listens_on(), json!(["10.77.0.10"]));

    // Alone it is not proposed either, but it can be chosen.
    let mac = Mac::with(&[SHARED, HOME]);
    assert_eq!(mac.run(&[(WHICH, ENTER)]), Ended::Well);
    assert!(!mac.said().contains("your WireGuard? [y/N]"));
    assert!(!mac.path("state/config.json").exists());
    let chosen = [(WHICH, Some("1")), (ASK_GATEWAY, ENTER), (DO_IT, YES)];
    assert_eq!(mac.run(&chosen), Ended::Well);
    assert_eq!(mac.listens_on(), json!(["100.101.102.103"]));

    // One tunnel is a question of yes and no, and what is in the config stays.
    let before = json!({
        "listen": { "interfaces": ["en0"], "addresses": ["192.168.1.20"] },
        "port": 50000,
        "projects": ["/pretend/shop-api"],
    });
    let mac = Mac::with(&[HOME, TUNNEL]).configured(before);
    assert_eq!(mac.run(&SAVES), Ended::Well);
    let config = mac.config();
    assert_eq!(
        config["listen"],
        json!({ "interfaces": ["en0"], "addresses": ["192.168.1.20", "10.77.0.10"] })
    );
    assert_eq!(
        (&config["port"], &config["pair_port"]),
        (&json!(50000), &json!(47601))
    );
    assert_eq!(config["projects"], json!(["/pretend/shop-api"]));
}

#[test]
fn setup_wireguard_a_silent_gateway_is_said() {
    let silent = [
        "The gateway 10.77.0.1 does not answer.",
        "Some gateways never answer",
    ];
    for (answer, saved) in [(NO, false), (YES, true)] {
        let mac = Mac::with(&[HOME, TUNNEL]);
        mac.world.borrow_mut().gateway_answers = false;
        let mut answers = vec![
            (IS_IT, YES),
            (ASK_GATEWAY, Some(GATEWAY)),
            (ALL_THE_SAME, answer),
        ];
        answers.extend(saved.then_some((DO_IT, YES)));
        assert_eq!(mac.run(&answers), Ended::Well);
        mac.says(&silent);
        mac.says(&[REACHED]);
        assert_eq!(mac.path("state/config.json").exists(), saved);
        // The address of the gateway is saved nowhere.
        for file in std::fs::read_dir(mac.path("state")).unwrap() {
            let text = std::fs::read(file.unwrap().path()).unwrap();
            let text = String::from_utf8_lossy(&text).replace("10.77.0.10", "");
            assert!(!text.contains(GATEWAY), "{text}");
        }
    }
    // Nobody outside is asked, and this Mac itself would always answer.
    let mac = Mac::with(&[HOME, TUNNEL]);
    let wrong = [
        "203.0.113.7",
        "10.77.0.10",
        "gateway",
        "fd00::1",
        "127.0.0.1",
    ];
    let mut answers = vec![(IS_IT, YES)];
    answers.extend(wrong.map(|wrong| (ASK_GATEWAY, Some(wrong))));
    answers.extend([(ASK_GATEWAY, ENTER), (DO_IT, NO)]);
    assert_eq!(mac.run(&answers), Ended::Well);
    assert!(!mac.events().iter().any(|e| e.starts_with("run ")));
    assert!(!mac.path("state/config.json").exists());
}

#[test]
fn setup_wireguard_names_what_to_ask_the_administrator_for() {
    let points = [
        "ask the administrator of your WireGuard",
        "a peer for this laptop, with a key of its own",
        "a fixed address for this laptop in the VPN",
        "PersistentKeepalive = 25",
    ];
    let usual = Mac::with(&[HOME]);
    assert_eq!(usual.run(&[]), Ended::Well);
    usual.says(&points);
    usual.says(&["on TCP 47600 (sessions) and TCP 47601 (pairing)"]);

    let other = json!({ "port": 50000, "pair_port": 50001 });
    let other = Mac::with(&[HOME]).configured(other);
    assert_eq!(other.run(&[]), Ended::Well);
    other.says(&points);
    other.says(&["on TCP 50000 (sessions) and TCP 50001 (pairing)"]);
    assert!(!other.said().contains("4760"), "{}", other.said());

    // Also if there is a tunnel that is not WireGuard.
    let mac = Mac::with(&[HOME, TUNNEL]);
    assert_eq!(mac.run(&[(IS_IT, NO)]), Ended::Well);
    mac.says(&points);
    for number in ["", "3"] {
        let mac = Mac::with(&[HOME, TUNNEL, OTHER_VPN]);
        assert_eq!(mac.run(&[(WHICH, Some(number))]), Ended::Well);
        mac.says(&points);
    }
}

#[test]
fn setup_wireguard_goes_on_with_the_local_network() {
    let local = [
        "goes on with the local network",
        "have to be in the same one",
        REACHED,
    ];
    let mac = Mac::with(&[HOME]);
    assert_eq!(mac.run(&[]), Ended::Well);
    mac.says(&local);
    assert!(!mac.path("state/config.json").exists());
    assert!(!mac.path("state/setup.json").exists());

    // The tunnel from the config is off: that is said, and the address stays.
    let off = json!({ "listen": { "interfaces": ["en*"], "addresses": ["10.77.0.10"] } });
    let mac = Mac::with(&[HOME, SHARED]).configured(off.clone());
    let before = mac.config();
    assert_eq!(mac.run(&[]), Ended::Well);
    mac.says(&[
        "does not have 10.77.0.10 from config.json now",
        "turn WireGuard on",
    ]);
    mac.says(&local);
    assert_eq!(mac.config(), before);

    // With a new address, the old one stays beside it.
    let new = [
        ("Is utun3 with 10.90.0.3 your WireGuard?", YES),
        (ASK_GATEWAY, ENTER),
        (DO_IT, YES),
    ];
    let mac = Mac::with(&[HOME, OTHER_VPN]).configured(off);
    assert_eq!(mac.run(&new), Ended::Well);
    mac.says(&["does not have 10.77.0.10 from config.json now"]);
    assert_eq!(mac.listens_on(), json!(["10.77.0.10", "10.90.0.3"]));

    // An address of the local network in the config is no tunnel that is off.
    let fixed = json!({ "listen": { "interfaces": [], "addresses": ["192.168.1.20"] } });
    let mac = Mac::with(&[HOME]).configured(fixed);
    assert_eq!(mac.run(&[]), Ended::Well);
    mac.says(&["PersistentKeepalive = 25"]);
    assert!(!mac.said().contains("does not have"), "{}", mac.said());
}

#[test]
fn setup_wireguard_a_missing_local_address_is_not_a_tunnel() {
    // From another network, for example. Nothing says that it was never a tunnel's.
    let old = json!({ "listen": { "interfaces": ["en*"], "addresses": ["192.168.7.20"] } });
    let mac = Mac::with(&[HOME]).configured(old);
    let before = mac.config();
    assert_eq!(mac.run(&[]), Ended::Well);
    mac.says(&[
        "This Mac does not have 192.168.7.20 from config.json now.",
        "Whether that belongs to a tunnel or to the local network, the setup can't tell",
        "If it is from your WireGuard, turn WireGuard on",
        "If it is out of date, take it out of listen.addresses.",
        REACHED,
    ]);
    let said = mac.said();
    assert!(!said.contains("tunnel is probably off"), "{said}");
    assert_eq!(mac.config(), before);
}

#[test]
fn setup_wireguard_says_truly_whether_the_local_network_is_used() {
    let used = "goes on with the local network";
    let not_used = "does not use the local network";
    let case = |listen: Json, addresses: &[(&'static str, &'static str)], answers: &[_]| {
        let mac = Mac::with(addresses).configured(json!({ "listen": listen }));
        assert_eq!(mac.run(answers), Ended::Well);
        mac.said()
    };
    let only = |addr: &str| json!({ "interfaces": [], "addresses": [addr] });
    // Its address names the local network as well as an interface does.
    for addr in ["192.168.1.20", "::ffff:192.168.1.20"] {
        let said = case(only(addr), &[HOME], &[]);
        assert!(said.contains(used), "{said}");
        assert!(said.contains("listens on 192.168.1.20"), "{said}");
        assert!(!said.contains(not_used), "{said}");
    }
    let said = case(only("192.168.1.20"), &[HOME, TUNNEL], &[(IS_IT, NO)]);
    assert!(said.contains(used) && !said.contains(not_used), "{said}");

    // These do not: one that is not there, and the Mac itself.
    let loopback = ("lo0", "127.0.0.1");
    for addr in ["10.77.0.10", "127.0.0.1"] {
        let said = case(only(addr), &[HOME, loopback], &[]);
        assert!(said.contains(not_used), "{said}");
        assert!(!said.contains(used), "{said}");
    }
    let usual = json!({ "interfaces": ["en*"], "addresses": [] });
    let said = case(usual, &[HOME], &[]);
    assert!(said.contains(used) && !said.contains(not_used), "{said}");
}

#[test]
fn setup_wireguard_knows_a_mapped_address() {
    let mapped = json!({ "interfaces": ["en*"], "addresses": ["::ffff:10.77.0.10"] });
    let mac = Mac::with(&[HOME, TUNNEL]).configured(json!({ "listen": mapped }));
    let before = mac.config();
    assert_eq!(mac.run(&[]), Ended::Well);
    mac.says(&["Already right: utun4 has 10.77.0.10"]);
    assert_eq!(mac.config(), before);

    // With the tunnel off, it is not taken for another one either.
    let mac = Mac::with(&[HOME]).configured(json!({ "listen": mapped }));
    assert_eq!(mac.run(&[]), Ended::Well);
    mac.says(&["does not have 10.77.0.10 from config.json now"]);

    // Written so by the person after the setup saved it: the undo knows that it is the same one.
    let mac = Mac::with(&[HOME, TUNNEL]);
    assert_eq!(mac.run(&SAVES), Ended::Well);
    let mut config = mac.config();
    config["listen"] = mapped;
    mac.write_config(&config);
    assert_eq!(mac.undo(&[]), Ended::Well);
    mac.says(&["Undone and checked."]);
    assert_eq!(mac.listens_on(), json!([]));
}

#[test]
fn setup_wireguard_a_no_beside_a_tunnel_that_is_off_asks_for_no_new_one() {
    let off = json!({ "listen": { "interfaces": ["en*"], "addresses": ["10.77.0.10"] } });
    let second = ("utun5", "10.91.0.3");
    let is_it = "Is utun3 with 10.90.0.3 your WireGuard?";
    for (tunnels, question, answer) in [
        (&[HOME, OTHER_VPN][..], is_it, NO),
        (&[HOME, OTHER_VPN, second], WHICH, ENTER),
        (&[HOME, OTHER_VPN, second], WHICH, Some("3")),
    ] {
        let mac = Mac::with(tunnels).configured(off.clone());
        let before = mac.config();
        assert_eq!(mac.run(&[(question, answer)]), Ended::Well);
        mac.says(&[
            "Skipped: This Mac does not have 10.77.0.10 from config.json now",
            "turn WireGuard on",
            "goes on with the local network",
            REACHED,
        ]);
        let said = mac.said();
        for wrong in [
            "administrator of your WireGuard",
            "a peer for",
            "no WireGuard tunnel yet",
        ] {
            assert!(!said.contains(wrong), "{said}");
        }
        assert_eq!(mac.config(), before);
        assert!(!mac.path("state/setup.json").exists());
    }
}

#[test]
fn setup_wireguard_undo_takes_only_its_own_address_out() {
    let before = json!({ "listen": { "interfaces": ["en0"], "addresses": ["192.168.1.20"] } });
    let mac = Mac::with(&[HOME, TUNNEL]).configured(before);
    assert_eq!(mac.run(&SAVES), Ended::Well);
    // The person goes on working with the file.
    let mut config = mac.config();
    config["listen"]["addresses"] = json!(["10.77.0.10", "10.99.0.4", "192.168.1.20"]);
    config["projects"] = json!(["/pretend/shop-api"]);
    config["port"] = json!(50000);
    mac.write_config(&config);
    assert_eq!(mac.undo(&[]), Ended::Well);
    config["listen"]["addresses"] = json!(["10.99.0.4", "192.168.1.20"]);
    assert_eq!(mac.config(), config);
    assert!(!mac.path("state/setup.json").exists());

    // One that was there before the setup is not the setup's.
    let mine = json!({ "listen": { "interfaces": ["en*"], "addresses": ["10.77.0.10"] } });
    let mac = Mac::with(&[HOME, TUNNEL]).configured(mine);
    assert_eq!(mac.run(&[]), Ended::Well);
    assert_eq!(mac.undo(&[]), Ended::Well);
    assert_eq!(mac.listens_on(), json!(["10.77.0.10"]));

    // The daemon would refuse a config with nothing to listen on.
    let mac = Mac::with(&[HOME, TUNNEL]);
    assert_eq!(mac.run(&SAVES), Ended::Well);
    let mut config = mac.config();
    config["listen"]["interfaces"] = json!([]);
    mac.write_config(&config);
    assert_eq!(mac.undo(&[]), Ended::Well);
    mac.says(&["this stays", "nothing to listen on"]);
    assert_eq!(mac.config(), config);
}

#[test]
fn setup_config_can_change_while_the_daemon_runs() {
    let mac = Mac::with(&[HOME, TUNNEL]);
    mac.has_agent();
    assert_eq!(mac.run(&SAVES), Ended::Well);
    mac.in_order(&[
        "The daemon runs now, and it has to stop",
        DO_IT,
        "Stopping the daemon.",
        "stop",
        "after the change of config.json",
        "start",
        "The daemon was started again.",
    ]);
    // It runs with the new address.
    let listen = || {
        let world = mac.world.borrow();
        let config = world.daemon.as_ref().unwrap().config();
        config.listen.addresses.clone()
    };
    assert_eq!(listen(), ["10.77.0.10".parse::<IpAddr>().unwrap()]);
    assert_eq!(mac.undo(&[]), Ended::Well);
    mac.in_order(&["it has to stop", "stop", "start", "was started again"]);
    assert!(listen().is_empty());

    // Also if the change fails, here because nobody may write to the folder.
    let state = mac.path("state");
    let lock = move || std::fs::set_permissions(&state, PermissionsExt::from_mode(0o500)).unwrap();
    mac.world.borrow_mut().after_stop = Some(Box::new(lock));
    let Ended::Refused(error) = mac.run(&SAVES) else {
        panic!("it did not notice");
    };
    assert!(error.contains("config.json"), "{error}");
    mac.in_order(&["stop", "start", "The daemon was started again."]);
    assert!(listen().is_empty());

    // If it can't be started again, both are said.
    mac.world.borrow_mut().start_fails = true;
    let Ended::Refused(error) = mac.run(&SAVES) else {
        panic!("it did not notice");
    };
    for part in [
        "change of config.json failed",
        "launchd says no",
        "jack-pilot run",
    ] {
        assert!(error.contains(part), "{error}");
    }
    std::fs::set_permissions(mac.path("state"), PermissionsExt::from_mode(0o700)).unwrap();
}

#[test]
fn setup_config_warns_when_launchd_is_unclear() {
    // Unclear before the yes, and clear when the daemon is stopped a moment later.
    for first in [Some(Status::Unknown), None] {
        let mac = Mac::with(&[HOME, TUNNEL]);
        mac.has_agent();
        mac.world.borrow_mut().first_status = Some(first);
        assert_eq!(mac.run(&SAVES), Ended::Well);
        mac.in_order(&[
            "It is not clear whether the daemon runs now.",
            DO_IT,
            "stop",
        ]);
        mac.says(&["the sessions that run then end with it"]);
    }
    // Without a daemon, nothing is said about one.
    let mac = Mac::with(&[HOME, TUNNEL]);
    assert_eq!(mac.run(&SAVES), Ended::Well);
    assert!(!mac.said().contains("daemon runs"), "{}", mac.said());
}

#[test]
fn setup_uses_the_label_of_its_place() {
    let own = "dev.jackpilot.test-of-its-own";
    let mac = Mac::with(&[HOME, TUNNEL]);
    mac.has_agent();
    mac.world.borrow_mut().label = own.into();
    assert_eq!(mac.run(&SAVES), Ended::Well);
    let asked = format!("agent {own}");
    // By the step before its question, and by the change of config.json after it.
    mac.in_order(&[&asked, DO_IT, &asked]);
    let events = mac.events();
    let mut agents = events.iter().filter(|e| e.starts_with("agent "));
    assert!(agents.all(|agent| *agent == asked), "{events:#?}");
}

#[test]
fn setup_config_does_not_claim_that_the_daemon_stopped() {
    // launchd may not say which process it runs. Then the daemon runs on, or it ended all the same.
    for ends in [false, true] {
        for start_fails in [false, true] {
            let mac = Mac::with(&[HOME, TUNNEL]);
            mac.has_agent();
            {
                let mut world = mac.world.borrow_mut();
                world.agent.as_mut().unwrap().1 = Status::Unknown;
                world.stop_fails = Some(("nobody knows whether it stopped", ends));
                world.start_fails = start_fails;
            }
            let Ended::Refused(error) = mac.run(&SAVES) else {
                panic!("it did not notice");
            };
            assert!(error.contains("nobody knows whether it stopped"), "{error}");
            // The start is tried in any case.
            mac.in_order(&["Stopping the daemon.", "stop", "start"]);
            let said = mac.said();
            assert!(!said.contains("The daemon was started again."), "{said}");
            assert!(!error.contains("was stopped"), "{error}");
            if start_fails {
                for part in [
                    "may have stopped or not",
                    "launchd says no",
                    "jack-pilot doctor",
                ] {
                    assert!(error.contains(part), "{error}");
                }
            } else {
                mac.says(&[
                    "Stopping the daemon failed.",
                    "launchd was told to start it",
                ]);
                assert!(mac.world.borrow().daemon.is_some());
            }
            assert!(!mac.path("state/config.json").exists());
        }
    }
}

#[test]
fn setup_config_waits_for_a_daemon_that_was_started_by_hand() {
    let by_hand = [
        (IS_IT, YES),
        (ASK_GATEWAY, ENTER),
        (DO_IT, YES),
        (ENDED, ENTER),
    ];
    // Without an agent, and with one for another state folder, which has to go on running.
    for other in [false, true] {
        let mac = Mac::with(&[HOME, TUNNEL]);
        mac.has_agent();
        let elsewhere = tempfile::tempdir().unwrap();
        let running = Status::Running { pid: 1 };
        mac.world.borrow_mut().agent = other.then(|| (elsewhere.path().into(), running));
        assert_eq!(mac.run(&by_hand), Ended::Well);
        mac.says(&[
            "probably a daemon that you started by hand",
            "End it with Ctrl-C",
        ]);
        assert!(!mac.said().contains("The daemon was started again."));
        assert!(!mac.events().iter().any(|e| e == "stop" || e == "start"));
        assert_eq!(mac.listens_on(), json!(["10.77.0.10"]));
    }
    // The end of the input is not an Enter.
    let mac = Mac::with(&[HOME, TUNNEL]);
    mac.has_agent();
    mac.world.borrow_mut().agent = None;
    let mut gone = by_hand;
    gone[3].1 = None;
    let Ended::Refused(error) = mac.run(&gone) else {
        panic!("it went on");
    };
    assert!(error.contains("still uses"), "{error}");
}

#[test]
fn setup_wireguard_ctrl_c_at_every_point_ends_the_same() {
    let listen = json!({ "interfaces": ["en*"], "addresses": ["10.77.0.10"] });
    for at in 1.. {
        let mac = Mac::with(&[HOME, TUNNEL]);
        // From a daemon or a wizard that was killed while it wrote.
        for name in ["config.tmp4242", "setup.tmp4242"] {
            let path = mac.path("state").join(name);
            std::fs::write(&path, "{").unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).unwrap();
        }
        mac.world.borrow_mut().stop_at = Some(at);
        let ended = mac.run(&SAVES);
        mac.world.borrow_mut().stop_at = None;
        if ended == Ended::Well {
            assert!(at > 10, "only {at}");
            assert!(!mac.path("state/config.tmp4242").exists());
            break;
        }
        assert_eq!(ended, Ended::Stopped);
        let done = mac.path("state/config.json").exists();
        let answers = if done { &[][..] } else { &SAVES };
        assert_eq!(mac.run(answers), Ended::Well, "after a stop at {at}");
        assert_eq!(mac.config()["listen"], listen, "after a stop at {at}");
        // The setup knows that this change is its own.
        assert_eq!(mac.undo(&[]), Ended::Well);
        assert_eq!(mac.listens_on(), json!([]), "after a stop at {at}");
    }
}
