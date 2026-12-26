//! With clocks that only the test moves, and logs that it wrote itself.

use std::fs::Permissions;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use super::super::tests::{within, Setup, TIMES};
use super::super::{children, ErrorKind, Session, Settings};
use super::*;
use crate::audit::Recorded;
use crate::state::tests::{open, private_tempdir};
use crate::state::State;

const FIRST: &str = "0000000000000001.log";

/// What a test writes as the log of a session that has ended.
#[derive(Clone)]
struct Written {
    began: u64,
    last: u64,
    /// Of Jack's one message, in bytes.
    long: usize,
}

impl Written {
    fn at(last: u64) -> Self {
        let began = last - 1000;
        Self {
            began,
            last,
            long: 10,
        }
    }

    fn text(&self) -> String {
        let turns = json!({ "prompts": 0, "begun": 0, "answered": 0, "stopped": false });
        let header = json!({ "version": 1, "first": 1, "turns": turns, "ids": [] });
        let frame = |seq: u64, ts: u64, msg: Value| {
            format!("{seq} {{\"type\":\"frame\",\"seq\":{seq},\"ts\":{ts},\"msg\":{msg}}}\n")
        };
        let started = json!({ "type": "pilot_session_started", "resumed": false });
        let said = json!({ "type": "assistant", "text": "x".repeat(self.long) });
        let stopped = json!({ "type": "pilot_session_stopped", "requested": true });
        [
            format!("{header}\n"),
            frame(1, self.began, started),
            frame(2, self.began, said),
            frame(3, self.last, stopped),
        ]
        .concat()
    }

    fn write(&self, sessions: &Path, name: &str) -> PathBuf {
        let dir = sessions.join(name);
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let about = json!({
            "version": 1,
            "name": "login-fix",
            "folder": "/work/shop-api",
            "started_at": self.began,
            "jack_version": "jack 1.2.3",
        });
        write_private(&dir.join(ABOUT), about.to_string().as_bytes()).unwrap();
        write_private(&dir.join(FIRST), self.text().as_bytes()).unwrap();
        // The number of this process, but from another time. So that Jack is gone.
        write_note(&dir, std::process::id(), (1, 1), "jack");
        dir
    }
}

fn write_note(dir: &Path, pid: u32, started: (u64, u64), program: &str) {
    let note = json!({
        "version": 1,
        "pid": pid,
        "started": started,
        "program": program,
        "jack_config": "/work/.jack",
        "stopping": true,
    });
    write_private(&dir.join(recover::NOTE), note.to_string().as_bytes()).unwrap();
}

struct Place {
    tmp: tempfile::TempDir,
    state: State,
    wall: Arc<AtomicU64>,
}

impl Place {
    fn new() -> Self {
        let tmp = private_tempdir();
        let state = open(&tmp.path().join("state")).unwrap();
        let sessions = state.dir().join("sessions");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(sessions)
            .unwrap();
        Self {
            tmp,
            state,
            wall: Arc::new(AtomicU64::new(now())),
        }
    }

    fn sessions(&self) -> PathBuf {
        self.state.dir().join("sessions")
    }

    fn put(&self, log: &Written) -> (Uuid, PathBuf) {
        let id = Uuid::new_v4();
        (id, log.write(&self.sessions(), &id.to_string()))
    }

    /// As a daemon that was just started.
    fn manager(&self) -> Manager {
        let settings = Settings {
            jack: "/nowhere/jack".into(),
            guard: "/nowhere/guard".into(),
            times: TIMES,
        };
        Manager::open(settings, &self.state).unwrap()
    }

    fn cleaner(&self, manager: &Manager) -> Cleaner {
        cleaner(manager, self.state.config(), &self.wall)
    }

    fn now(&self) -> u64 {
        self.wall.load(Ordering::SeqCst)
    }

    fn pass(&self, time: u64) {
        self.wall.fetch_add(time, Ordering::SeqCst);
    }
}

fn cleaner(manager: &Manager, config: &Config, wall: &Arc<AtomicU64>) -> Cleaner {
    let mut cleaner = Cleaner::new(manager.clone(), config);
    let wall = wall.clone();
    cleaner.clocks.wall = Arc::new(move || wall.load(Ordering::SeqCst));
    cleaner
}

fn told(cleaner: &Cleaner, id: Uuid) -> Vec<&String> {
    let id = id.to_string();
    let lines = cleaner.told.iter();
    lines.filter(|line| line.contains(&id)).collect()
}

fn kind<T>(result: Result<T, super::super::Error>) -> Option<ErrorKind> {
    result.err().map(|e| e.kind)
}

fn never(_: &Session) -> Result<Recorded, super::super::Error> {
    panic!("nothing may be resumed here");
}

fn set_time(file: &Path, seconds: u64) {
    let time = std::time::UNIX_EPOCH + Duration::from_secs(seconds);
    let file = File::options().append(true).open(file).unwrap();
    file.set_modified(time).unwrap();
}

#[test]
fn old_logs_go_after_their_days() {
    let place = Place::new();
    let now = place.now();
    let month = 30 * DAY_MS;
    let (due, due_dir) = place.put(&Written::at(now - month));
    // Its files look new, as after a copy.
    let (almost, almost_dir) = place.put(&Written::at(now - month + 1));
    // It began long ago and its files look old, but somebody used it yesterday.
    let long_used = Written {
        began: now - 90 * DAY_MS,
        ..Written::at(now - DAY_MS)
    };
    let (used, used_dir) = place.put(&long_used);
    for file in [FIRST, ABOUT] {
        set_time(&used_dir.join(file), 1_000_000_000);
    }
    let manager = place.manager();
    let mut cleaner = place.cleaner(&manager);
    cleaner.check();
    assert!(!due_dir.exists() && almost_dir.exists() && used_dir.exists());
    assert_eq!(kind(manager.get(due)), Some(ErrorKind::NoSuchSession));
    assert!(manager.get(almost).is_ok() && manager.get(used).is_ok());
    assert_eq!(manager.list().len(), 2);
    place.pass(1);
    cleaner.check();
    assert!(!almost_dir.exists() && used_dir.exists());
    for _ in 0..28 {
        place.pass(DAY_MS);
        cleaner.check();
    }
    assert!(used_dir.exists());
    place.pass(DAY_MS);
    cleaner.check();
    assert!(!used_dir.exists());
    assert!(manager.list().is_empty());
}

#[test]
fn old_logs_that_are_damaged_go_too_but_not_at_once() {
    let place = Place::new();
    let long_ago = Written::at(place.now() - 300 * DAY_MS);
    let (_, last_line) = place.put(&long_ago);
    let text = long_ago.text().replace("\n3 {\"type\"", "\n3 {\"ty");
    write_private(&last_line.join(FIRST), text.as_bytes()).unwrap();
    let (_, header) = place.put(&long_ago);
    write_private(&header.join(FIRST), b"no line break").unwrap();
    // This one is no session for the daemon.
    let (_, about) = place.put(&long_ago);
    write_private(&about.join(ABOUT), b"{").unwrap();
    write_private(&about.join(FIRST), b"{}\n{}\n").unwrap();
    let damaged = [last_line, header, about];
    // Only cut off by a crash, or without a message in the newest file: that can still be read.
    let (_, cut_off) = place.put(&long_ago);
    let text = long_ago.text() + "4 {\"type\":\"fra";
    write_private(&cut_off.join(FIRST), text.as_bytes()).unwrap();
    write_private(&cut_off.join("0000000000000004.log"), b"{}\n").unwrap();

    let manager = place.manager();
    assert_eq!(manager.list().len(), 3);
    let mut cleaner = place.cleaner(&manager);
    for _ in 0..30 {
        cleaner.check();
        assert!(!cut_off.exists());
        assert!(damaged.iter().all(|dir| dir.exists()));
        place.pass(DAY_MS - 1);
    }
    // The changes were made a moment after the clock of this test was set.
    place.pass(DAY_MS);
    cleaner.check();
    assert!(!damaged.iter().any(|dir| dir.exists()));
    assert!(manager.list().is_empty());
}

#[test]
fn old_logs_go_oldest_first_over_the_limit() {
    let mut place = Place::new();
    let mut config = place.state.config().clone();
    config.keep_logs_mb = 1;
    place.state.set_config(config).unwrap();
    let now = place.now();
    let of = |hours: u64, began: u64| Written {
        began: now - began * DAY_MS,
        last: now - hours * 60 * 60 * 1000,
        long: 300_000,
    };
    // The one that began first was used last.
    let logs = [of(1, 20), of(4, 2), of(2, 10), of(3, 1), of(5, 3)];
    let dirs = logs.map(|log| place.put(&log).1);
    let there = || dirs.each_ref().map(|dir| dir.exists());
    let manager = place.manager();
    let mut cleaner = place.cleaner(&manager);
    cleaner.check();
    // Three of them are below 1 MB together.
    assert_eq!(there(), [true, false, true, true, false]);
    assert_eq!(manager.list().len(), 3);
    cleaner.check();
    assert_eq!(there(), [true, false, true, true, false]);
    assert!(cleaner.told.is_empty());

    // One that nobody can remove counts too, and then the next one goes in its place.
    let (id, open) = place.put(&of(200, 20));
    write_note(&open, 0, (1, 1), "jack");
    cleaner.check();
    assert_eq!(there(), [true, false, true, false, false]);
    assert!(open.exists());
    assert_eq!(told(&cleaner, id).len(), 1);
}

/// Ends with the test.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn old_logs_never_go_while_running_or_followed() {
    let setup = Setup::new(json!([]), TIMES);
    let manager = &setup.manager;
    let sessions = manager.sessions_dir();
    let dir = |id: Uuid| sessions.join(id.to_string());
    let old = Written::at(now() - 40 * DAY_MS);

    let running = setup.start().await;
    let mut ended = Vec::new();
    for _ in 0..3 {
        let session = setup.start().await;
        setup.stop(&session).await.unwrap();
        ended.push(session.id());
    }
    let [followed, resuming, plain] = ended[..] else {
        unreachable!()
    };
    let (_, follower) = manager.get(followed).unwrap().follow(0).unwrap();
    // What a resume holds from its beginning on.
    let claim = manager.claim(resuming).unwrap();
    let starting = manager.new_session(None, &setup.shop).unwrap();
    old.write(&sessions, &starting.id().to_string());
    // The daemon has died, and its Jack goes on.
    let orphan = Uuid::new_v4();
    let jack = Running(Command::new("/bin/sleep").arg("120").spawn().unwrap());
    let since = children::find(jack.0.id()).unwrap().unwrap();
    write_note(
        &old.write(&sessions, &orphan.to_string()),
        jack.0.id(),
        since.started,
        "sleep",
    );

    let wall = Arc::new(AtomicU64::new(now() + 40 * DAY_MS));
    let mut cleaner = cleaner(manager, setup.state.config(), &wall);
    // Because of the age, and then because of the size.
    for limit in [u64::MAX, 0] {
        cleaner.keep_mb = limit;
        cleaner.check();
        assert!(!dir(plain).exists());
        for kept in [running.id(), followed, resuming, starting.id(), orphan] {
            assert!(dir(kept).join(FIRST).exists());
            assert!(dir(kept).join(ABOUT).exists());
        }
        for id in [running.id(), followed, resuming] {
            assert!(manager.get(id).is_ok());
        }
    }
    // Once, however often it looks.
    let full = |cleaner: &Cleaner| {
        let lines = cleaner.told.iter();
        lines.filter(|l| l.contains("no other can go")).count()
    };
    assert_eq!((full(&cleaner), told(&cleaner, orphan).len()), (1, 1));

    drop((follower, claim, starting, jack));
    cleaner.check();
    for id in [followed, resuming, orphan] {
        assert!(!dir(id).exists());
    }
    assert_eq!(manager.list().len(), 1);
    assert_eq!(full(&cleaner), 1);
    assert_eq!(running.state(), super::super::State::Running);
    setup.stop(&running).await.unwrap();
    let id = running.id();
    drop(running);
    cleaner.check();
    assert!(!dir(id).exists());
}

#[tokio::test]
async fn old_logs_whoever_is_first_wins() {
    let place = Place::new();
    let old = Written::at(place.now() - 40 * DAY_MS);
    let (id, dir) = place.put(&old);
    let manager = place.manager();
    let mut cleaner = place.cleaner(&manager);

    // Somebody has the session already, but none of its messages, and its new name is not saved yet.
    let session = manager.get(id).unwrap();
    let name = manager.new_name(id, "tests").unwrap();
    // And somebody wants to resume it while the cleaning looks at it.
    let claim = manager.claim(id).unwrap();
    let resumed = tokio::spawn({
        let manager = manager.clone();
        async move { kind(manager.resume(id, never).await) }
    });
    tokio::task::yield_now().await;
    let (_, follower) = session.follow(0).unwrap();
    assert!(!claim.close(), "somebody follows it");
    assert_eq!(session.newest().unwrap(), 3);
    drop(follower);
    assert!(claim.close());
    assert_eq!(kind(session.follow(0)), Some(ErrorKind::NoSuchSession));
    // It could not be deleted, so everything is as before.
    claim.reopen();
    drop(session.follow(0).unwrap());
    assert!(claim.close());
    manager.forget(&claim);
    drop(claim);
    let resumed = within(resumed).await.unwrap();
    assert_eq!(resumed, Some(ErrorKind::NoSuchSession));
    assert_eq!(kind(session.follow(0)), Some(ErrorKind::NoSuchSession));
    let audit = place.state.audit();
    let id_text = id.to_string();
    let action = crate::audit::Action::Renamed {
        session: super::super::tests::named(&id_text),
        new_name: "tests",
    };
    let recorded = audit
        .record(crate::audit::Who::ThisMachine, action)
        .unwrap();
    assert_eq!(kind(name.save(recorded)), Some(ErrorKind::NoSuchSession));
    let about = std::fs::read_to_string(dir.join(ABOUT)).unwrap();
    assert!(about.contains("login-fix"));
    cleaner.check();
    assert!(!dir.exists());
}

#[test]
fn old_logs_stay_if_somebody_used_them_since_the_look() {
    let place = Place::new();
    let before = Last::Message(place.now() - 40 * DAY_MS);
    let (id, dir) = place.put(&Written::at(place.now()));
    let manager = place.manager();
    let mut cleaner = place.cleaner(&manager);
    let path = place.sessions();
    let sessions = open_folder(&path).unwrap();
    for why in [Why::Age, Why::Size] {
        let old = Old { id, last: before };
        assert_eq!(cleaner.remove(&sessions, &path, old, why), 0);
        assert!(dir.join(ABOUT).exists());
        assert!(manager.get(id).unwrap().follow(0).is_ok());
    }
    // With the right time it goes.
    let last = Last::Message(place.now());
    assert!(cleaner.remove(&sessions, &path, Old { id, last }, Why::Size) > 0);
    assert!(!dir.exists());
}

#[test]
fn old_logs_a_removal_that_was_cut_off_is_finished() {
    let place = Place::new();
    // Not old, so that this is not why they go.
    let log = Written::at(place.now());
    let rest = [
        FIRST,
        "0000000000000004.log",
        recover::NOTE,
        "jack.tmp77",
        MARK,
    ];
    let mut dirs = Vec::new();
    for deleted in 0..=rest.len() {
        let (_, dir) = place.put(&log);
        write_private(&dir.join(rest[1]), b"{}\n").unwrap();
        write_private(&dir.join("jack.json"), b"{").unwrap();
        std::fs::write(dir.join(rest[3]), "{").unwrap();
        std::fs::set_permissions(dir.join(rest[3]), Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(dir.join(ABOUT), dir.join(MARK)).unwrap();
        for name in &rest[..deleted] {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        dirs.push(dir);
    }
    let (kept, kept_dir) = place.put(&log);
    let manager = place.manager();
    let listed: Vec<_> = manager.list().iter().map(|s| s.id()).collect();
    assert_eq!(listed, [kept]);
    let mut cleaner = place.cleaner(&manager);
    cleaner.check();
    assert!(!dirs.iter().any(|dir| dir.exists()));
    assert!(kept_dir.join(FIRST).exists());
    assert!(cleaner.told.is_empty(), "{:?}", cleaner.told);
}

/// Makes a file that nobody can delete, or one that can be deleted again.
fn protect(file: &Path, flags: u32) {
    let file = std::ffi::CString::new(file.to_str().unwrap()).unwrap();
    // SAFETY: the path ends with a zero byte.
    assert_eq!(unsafe { libc::chflags(file.as_ptr(), flags) }, 0);
}

#[test]
fn old_logs_that_cannot_be_deleted_are_no_session_either() {
    let place = Place::new();
    let old = Written::at(place.now() - 40 * DAY_MS);
    let ((id, dir), (whole, whole_dir)) = (place.put(&old), place.put(&old));
    let manager = place.manager();
    let mut cleaner = place.cleaner(&manager);
    protect(&dir.join(FIRST), libc::UF_IMMUTABLE);
    // Here the first step fails already, and nothing has happened.
    protect(&whole_dir.join(ABOUT), libc::UF_IMMUTABLE);
    for _ in 0..2 {
        cleaner.check();
        assert!(dir.join(FIRST).exists() && dir.join(MARK).exists());
        assert_eq!(kind(manager.get(id)), Some(ErrorKind::NoSuchSession));
        assert_eq!(place.manager().list().len(), 1);
        assert_eq!(told(&cleaner, id).len(), 1);
        let session = manager.get(whole).unwrap();
        assert_eq!(session.follow(0).unwrap().0.newest, 3);
        assert_eq!(told(&cleaner, whole).len(), 1);
    }
    protect(&dir.join(FIRST), 0);
    protect(&whole_dir.join(ABOUT), 0);
    cleaner.check();
    assert!(!dir.exists() && !whole_dir.exists());
}

/// The daemon reads such a `session.json`, but the cleaning would leave it behind.
#[test]
fn old_logs_stay_whole_if_their_session_json_cannot_go() {
    let place = Place::new();
    let old = Written::at(place.now() - 40 * DAY_MS);
    let second_name = place.tmp.path().join("second-name");
    let (linked, linked_dir) = place.put(&old);
    std::fs::hard_link(linked_dir.join(ABOUT), &second_name).unwrap();
    let (read_only, read_only_dir) = place.put(&old);
    let mode = |mode: u32| {
        let mode = Permissions::from_mode(mode);
        std::fs::set_permissions(read_only_dir.join(ABOUT), mode).unwrap();
    };
    mode(0o400);
    // As if a removal had been cut off, and then somebody put another one there.
    let (_, marked_dir) = place.put(&old);
    write_private(&marked_dir.join(MARK), b"{}").unwrap();
    symlink(&second_name, marked_dir.join("link")).unwrap();
    std::fs::rename(marked_dir.join("link"), marked_dir.join(ABOUT)).unwrap();

    let manager = place.manager();
    let mut cleaner = place.cleaner(&manager);
    // Because of the age, and then because of the size.
    for limit in [u64::MAX, 0] {
        cleaner.keep_mb = limit;
        cleaner.check();
        // Also as the next start finds them.
        for manager in [&manager, &place.manager()] {
            assert_eq!(manager.list().len(), 2);
            for (id, dir) in [(linked, &linked_dir), (read_only, &read_only_dir)] {
                assert_eq!(std::fs::read_dir(dir).unwrap().count(), 3);
                assert!(dir.join(recover::NOTE).exists());
                let session = manager.get(id).unwrap();
                assert_eq!(session.follow(0).unwrap().0.newest, 3);
                assert_eq!(told(&cleaner, id).len(), 1);
            }
        }
        assert!(marked_dir.join(FIRST).exists() && marked_dir.join(MARK).exists());
    }

    // Once it is like the others again, all of it goes.
    std::fs::remove_file(&second_name).unwrap();
    mode(0o600);
    cleaner.check();
    assert!(!linked_dir.exists() && !read_only_dir.exists());
    assert!(manager.list().is_empty() && place.manager().list().is_empty());
}

/// macOS finds `Session.json` as `session.json`, and so does the daemon.
#[test]
fn old_logs_stay_whole_with_another_spelling_of_session_json() {
    let place = Place::new();
    let old = Written::at(place.now() - 40 * DAY_MS);
    let (id, dir) = place.put(&old);
    std::fs::rename(dir.join(ABOUT), dir.join("Session.json")).unwrap();
    if !dir.join(ABOUT).exists() {
        // This disk tells the two apart, so it is no session.
        return;
    }
    let names = || {
        let names = std::fs::read_dir(&dir).unwrap();
        let names = names.map(|e| e.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.collect();
        names.sort();
        names
    };
    let whole = [FIRST, "Session.json", recover::NOTE];

    let manager = place.manager();
    let mut cleaner = place.cleaner(&manager);
    for limit in [u64::MAX, 0] {
        cleaner.keep_mb = limit;
        cleaner.check();
        assert_eq!(names(), whole);
        // Also as the next start finds it.
        for manager in [&manager, &place.manager()] {
            let session = manager.get(id).unwrap();
            assert_eq!(session.follow(0).unwrap().0.newest, 3);
        }
        assert_eq!(told(&cleaner, id).len(), 1);
    }

    // It can also come after the look, whatever was there before.
    let sessions = place.sessions();
    let look = || {
        let found = Found::look(&open_folder(&sessions).unwrap(), &sessions, id);
        found.unwrap().unwrap()
    };
    let away = place.tmp.path().join("away");
    std::fs::rename(dir.join("Session.json"), &away).unwrap();
    let found = look();
    std::fs::rename(&away, dir.join("Session.json")).unwrap();
    assert!(found.check_about().is_err());
    assert!(found.mark().is_err());
    assert_eq!(names(), whole);

    // With its own name, all of it goes.
    std::fs::rename(dir.join("Session.json"), dir.join(ABOUT)).unwrap();
    cleaner.check();
    assert!(!dir.exists() && manager.list().is_empty());
}

#[test]
fn old_logs_only_in_folders_the_daemon_made_and_through_no_link() {
    let place = Place::new();
    let old = Written::at(place.now() - 40 * DAY_MS);
    let sessions = place.sessions();
    let outside = place.tmp.path().join("outside");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&outside)
        .unwrap();
    let id = || Uuid::new_v4().to_string();

    // A link in place of a session's folder, to one that looks like a session.
    let target = old.write(&outside, &id());
    let link = sessions.join(id());
    symlink(&target, &link).unwrap();
    // Names that are not those of a session.
    let foreign_names = [
        "notes".to_string(),
        id().to_uppercase(),
        id().replace('-', ""),
        format!("{}.old", id()),
        format!("{{{}}}", id()),
    ]
    .map(|name| old.write(&sessions, &name));
    // Open to others.
    let open_to_others = old.write(&sessions, &id());
    std::fs::set_permissions(&open_to_others, Permissions::from_mode(0o750)).unwrap();
    let file = sessions.join(id());
    std::fs::write(&file, "mine").unwrap();
    let untouched = [&target, &link, &open_to_others];
    let untouched = untouched.into_iter().chain(&foreign_names);

    // A link in place of a log. Its target is a log that could go.
    let (with_link, with_link_dir) = place.put(&old);
    let log = outside.join(FIRST);
    std::fs::rename(with_link_dir.join(FIRST), &log).unwrap();
    symlink(&log, with_link_dir.join(FIRST)).unwrap();
    // Files that somebody put into the folder of a session, and one that is ours but has a second name.
    let (with_files, with_files_dir) = place.put(&old);
    let foreign = [
        "notes.txt",
        ".DS_Store",
        "1.log",
        "0000000000000000.log",
        "0000000000000001.log.old",
        "session.tmp",
        "session.tmp1x",
        "session.tmp007",
        "session.json.tmp7",
        "notes.tmp7",
    ];
    for name in foreign {
        write_private(&with_files_dir.join(name), b"mine").unwrap();
    }
    std::fs::create_dir(with_files_dir.join("0000000000000009.log")).unwrap();
    let ours = ["session.tmp7", "jack.tmp4242", "0000000000000004.tmp7"];
    for name in ours {
        std::fs::write(with_files_dir.join(name), "").unwrap();
        std::fs::set_permissions(with_files_dir.join(name), Permissions::from_mode(0o600)).unwrap();
    }
    let linked = outside.join("second-name");
    std::fs::hard_link(with_files_dir.join(recover::NOTE), &linked).unwrap();

    let manager = place.manager();
    let mut cleaner = place.cleaner(&manager);
    cleaner.keep_mb = 0;
    // The logs that cannot be read go a month after the links and folders were put there.
    for _ in 0..32 {
        cleaner.check();
        place.pass(DAY_MS);
    }
    for dir in untouched {
        assert!(dir.join(FIRST).exists(), "{}", dir.display());
        assert!(dir.join(ABOUT).exists(), "{}", dir.display());
    }
    assert!(link.is_symlink());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
    assert_eq!(std::fs::read_to_string(&log).unwrap(), old.text());
    let left = |dir: &Path| {
        let names = std::fs::read_dir(dir).unwrap();
        let names = names.map(|e| e.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.collect();
        names.sort();
        names
    };
    assert_eq!(left(&with_link_dir), [FIRST]);
    let mut expected: Vec<_> = foreign.iter().map(ToString::to_string).collect();
    expected.extend(["0000000000000009.log".into(), recover::NOTE.into()]);
    expected.sort();
    assert_eq!(left(&with_files_dir), expected);
    for name in foreign {
        assert_eq!(std::fs::read(with_files_dir.join(name)).unwrap(), b"mine");
    }
    assert!(linked.exists());
    // What is left makes no session, now and after the next start, and is told once.
    for manager in [&manager, &place.manager()] {
        for id in [with_link, with_files] {
            assert_eq!(kind(manager.get(id)), Some(ErrorKind::NoSuchSession));
            assert_eq!(told(&cleaner, id).len(), 1, "{:?}", told(&cleaner, id));
        }
    }
}

#[test]
fn old_logs_stay_while_it_is_not_certain_that_jack_is_gone() {
    let place = Place::new();
    let old = Written::at(place.now() - 40 * DAY_MS);
    let own = children::find(std::process::id()).unwrap().unwrap();
    // As old as this process, but with another name.
    let (other, other_dir) = place.put(&old);
    write_note(&other_dir, std::process::id(), own.started, "jack");
    let (damaged, damaged_dir) = place.put(&old);
    write_private(&damaged_dir.join(recover::NOTE), b"{").unwrap();
    // From before there was a note. Because of the size alone it does not go.
    let recent = Written::at(place.now() - 28 * DAY_MS);
    let (without, without_dir) = place.put(&recent);
    std::fs::remove_file(without_dir.join(recover::NOTE)).unwrap();

    let manager = place.manager();
    let mut cleaner = place.cleaner(&manager);
    cleaner.keep_mb = 0;
    for _ in 0..2 {
        cleaner.check();
        for (id, dir) in [
            (other, &other_dir),
            (damaged, &damaged_dir),
            (without, &without_dir),
        ] {
            assert!(dir.join(FIRST).exists());
            assert!(manager.get(id).unwrap().follow(0).is_ok());
            assert_eq!(told(&cleaner, id).len(), 1);
        }
        place.pass(DAY_MS - 1);
    }
    place.pass(2);
    cleaner.check();
    assert!(!without_dir.exists());
    assert!(other_dir.exists() && damaged_dir.exists());
}

#[tokio::test]
async fn old_logs_are_checked_at_the_start_and_once_a_day() {
    let place = Place::new();
    let old = Written::at(place.now() - 40 * DAY_MS);
    let manager = place.manager();
    let mut cleaner = place.cleaner(&manager);
    // The clock of the runtime does not move with this one, as after the Mac has slept.
    let (steady, looks) = (Arc::new(AtomicU64::new(5)), Arc::new(AtomicU64::new(0)));
    let (clock, count) = (steady.clone(), looks.clone());
    cleaner.clocks.steady = Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        Duration::from_millis(clock.load(Ordering::SeqCst))
    });
    cleaner.clocks.look_every = Duration::from_millis(1);
    let until = |what: Box<dyn Fn() -> bool>| {
        within(async move {
            while !what() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
    };

    let (_, dir) = place.put(&old);
    let task = tokio::spawn(cleaner.run());
    until(Box::new(move || !dir.exists())).await;
    for day in 1..=3 {
        let (_, dir) = place.put(&old);
        place.pass(DAY_MS);
        steady.store(5 + day * DAY_MS - 1, Ordering::SeqCst);
        // It looks at the clock again and again, and it is not time yet.
        let (looks, before) = (looks.clone(), looks.load(Ordering::SeqCst));
        until(Box::new(move || looks.load(Ordering::SeqCst) > before + 20)).await;
        assert!(dir.exists());
        steady.store(5 + day * DAY_MS, Ordering::SeqCst);
        until(Box::new(move || !dir.exists())).await;
    }
    task.abort();
    assert!(since_boot() > Duration::ZERO);
}

#[test]
fn old_logs_do_not_go_at_once_when_the_clock_jumps() {
    let place = Place::new();
    let now = place.now();
    let logs = [1, 2, 20].map(|days| place.put(&Written::at(now - days * DAY_MS)).1);
    let there = || logs.iter().filter(|dir| dir.exists()).count();
    let manager = place.manager();
    let year = 365 * DAY_MS;
    let mut cleaner = place.cleaner(&manager);
    cleaner.check();
    place.pass(10 * year);
    cleaner.check();
    assert_eq!(there(), 3);
    // Also not after a new start with the wrong clock, and it is right again in time.
    place.pass(DAY_MS / 2);
    place.cleaner(&manager).check();
    assert_eq!(there(), 3);
    place.wall.store(now + DAY_MS, Ordering::SeqCst);
    cleaner.check();
    place.pass(DAY_MS);
    cleaner.check();
    assert_eq!(there(), 3);

    // The Mac was off for a year. The day after, it is certain.
    place.pass(year);
    cleaner.check();
    assert_eq!(there(), 3);
    // The size does not depend on the clock.
    cleaner.keep_mb = 0;
    cleaner.check();
    assert_eq!(there(), 0);
    let (_, last) = place.put(&Written::at(now));
    cleaner.keep_mb = 1;
    cleaner.check();
    assert!(last.exists());
    place.pass(DAY_MS);
    cleaner.check();
    assert!(!last.exists());

    // Nothing says when the last check was.
    let note = place.state.dir().join(state::CLEANING);
    for text in ["{", r#"{"version":2,"at":1,"doubted":null}"#] {
        write_private(&note, text.as_bytes()).unwrap();
        let checked = Checked::load(&note).unwrap();
        assert_eq!(checked.doubts(place.now()), Some(place.now()));
    }
}

#[test]
fn old_logs_limits_come_from_the_config() {
    let defaults = Config::default();
    assert_eq!((defaults.keep_logs_days, defaults.keep_logs_mb), (30, 1000));

    // A file from before has neither, and one of them is enough.
    let Place { tmp, state, wall } = Place::new();
    let file = state.dir().join("config.json");
    // It is locked, and the next one opens it again.
    drop(state);
    for (text, expected) in [
        (r#"{"version": 1}"#, (30, 1000)),
        (r#"{"version": 1, "keep_logs_days": 3}"#, (3, 1000)),
        (r#"{"version": 1, "keep_logs_mb": 1}"#, (30, 1)),
    ] {
        write_private(&file, text.as_bytes()).unwrap();
        let state = open(&tmp.path().join("state")).unwrap();
        let config = state.config();
        assert_eq!((config.keep_logs_days, config.keep_logs_mb), expected);
    }

    for (text, there) in [
        (r#"{"version": 1}"#, [true, true]),
        (r#"{"version": 1, "keep_logs_mb": 1}"#, [true, false]),
        (r#"{"version": 1, "keep_logs_days": 3}"#, [false, false]),
    ] {
        write_private(&file, text.as_bytes()).unwrap();
        let place = Place {
            tmp: private_tempdir(),
            state: open(&tmp.path().join("state")).unwrap(),
            wall: wall.clone(),
        };
        let long = |days: u64| Written {
            long: 600_000,
            ..Written::at(place.now() - days * DAY_MS)
        };
        let dirs = [long(4), long(5)].map(|log| place.put(&log).1);
        place.cleaner(&place.manager()).check();
        assert_eq!(dirs.each_ref().map(|dir| dir.exists()), there, "{text}");
        for dir in dirs.iter().filter(|dir| dir.exists()) {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[test]
fn old_logs_the_last_message_is_found_whatever_its_length() {
    let place = Place::new();
    let now = place.now();
    for long in [1, TAIL as usize - 200, TAIL as usize, 3_000_000] {
        let log = Written {
            long,
            ..Written::at(now - 5)
        };
        let (_, dir) = place.put(&log);
        let mut file = File::open(dir.join(FIRST)).unwrap();
        let line = last_line(&mut file).unwrap().unwrap();
        assert!(line.starts_with(b"3 {") && line.ends_with(b"}}"));
        // Without the end, the long one is the last.
        let text = log.text();
        let text = &text[..text.find("\n3 ").unwrap() + 1];
        write_private(&dir.join(FIRST), text.as_bytes()).unwrap();
        let mut file = File::open(dir.join(FIRST)).unwrap();
        let line = last_line(&mut file).unwrap().unwrap();
        assert!(line.starts_with(b"2 {") && line.len() > long);
    }
}
