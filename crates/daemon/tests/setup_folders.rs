//! Two steps of `jack-pilot setup` on a pretend Mac: the sleep setting and the project folders. Nothing here
//! changes a setting of this Mac or a file of its Jack.

mod common;

use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::slice::from_ref;

use common::folders::{Answers, Ended, Mac};
use common::{text, Setup, DAEMON};
use jack_pilot::setup::{ProjectFolders, Sleep};
use serde_json::{json, Value as Json};

const AWAY: &str = "Will you need to reach this Mac when you are away?";
const DO_IT: &str = "Do this now?";
const CHANGE_LIST: &str = "Change this list";
const NUMBERS: &str = "Their numbers";
const ADD: &str = "Full path of a folder to add";
const LET_TRUST: &str = "Let Jack trust this folder?";
const TAKE_BACK: &str = "Take Jack's trust in this folder back?";
/// Tells the process in which `JACK_CONFIG_DIR` is set that it is the one.
const INNER: &str = "JACK_PILOT_SETUP_FOLDERS_INNER";

fn set_sleep(mac: &Mac, answers: Answers) -> Ended {
    mac.go(false, Sleep, answers)
}

fn choose(mac: &Mac, answers: Answers) -> Ended {
    mac.go(false, ProjectFolders::default(), answers)
}

fn undo(mac: &Mac, answers: Answers) -> Ended {
    mac.go(true, ProjectFolders::default(), answers)
}

fn str_of(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn setup_sleep_changes_only_mains_power() {
    let mac = Mac::new();
    assert_eq!(set_sleep(&mac, &[(AWAY, "y"), (DO_IT, "y")]), Ended::Well);
    let world = || (mac.world.borrow().power, mac.world.borrow().battery);
    assert_eq!(world(), (Some(0), Some(1)));
    mac.in_order(&[
        AWAY,
        "now 1, then 0",
        DO_IT,
        "/pretend/sudo -- /pretend/pmset -c sleep 0",
        "root /pretend/sudo|--|/pretend/pmset|-c|sleep|0",
        "run /pretend/pmset|-g|custom",
        "Done and checked.",
    ]);
    mac.says(&["nothing changes on battery"]);
    // Once it is right, nothing changes.
    let again = [("Change this answer?", "n")];
    assert_eq!(set_sleep(&mac, &again), Ended::Well);
    mac.says(&["This is right already"]);
    assert!(!mac.events().iter().any(|e| e.starts_with("root ")));

    // A Mac without a battery.
    let mac = Mac::new();
    mac.world.borrow_mut().battery = None;
    assert_eq!(set_sleep(&mac, &[(AWAY, "y"), (DO_IT, "y")]), Ended::Well);
    assert_eq!(mac.world.borrow().power, Some(0));

    // It looks at the other value too.
    let mac = Mac::new();
    mac.world.borrow_mut().mixes_up = true;
    let Ended::Refused(error) = set_sleep(&mac, &[(AWAY, "y"), (DO_IT, "y")]) else {
        panic!("it did not notice");
    };
    assert!(error.contains("on battery has changed too"), "{error}");

    // What it can't read, it does not change.
    let mac = Mac::new();
    mac.world.borrow_mut().power = None;
    let Ended::Refused(error) = set_sleep(&mac, &[(AWAY, "y")]) else {
        panic!("it went on");
    };
    assert!(error.contains("does not say when"), "{error}");
}

#[test]
fn setup_sleep_is_left_alone_without_remote_access() {
    let mac = Mac::new();
    // At the first question, and when the answer is known.
    for answers in [[(AWAY, "n")], [("Change this answer?", "n")]] {
        assert_eq!(set_sleep(&mac, &answers), Ended::Well);
        mac.says(&["Skipped: It is only needed to reach this Mac when you are away."]);
        // It isn't even read.
        let events = mac.events();
        let ran = |e: &String| e.starts_with("run ") || e.starts_with("root ");
        assert!(!events.iter().any(ran), "{events:#?}");
    }
    assert_eq!(mac.world.borrow().power, Some(1));
}

#[test]
fn setup_sleep_undo_restores_the_old_value() {
    let after = |minutes: i64| {
        let mac = Mac::new();
        mac.world.borrow_mut().power = Some(15);
        assert_eq!(set_sleep(&mac, &[(AWAY, "y"), (DO_IT, "y")]), Ended::Well);
        mac.world.borrow_mut().power = Some(minutes);
        mac
    };
    let mac = after(0);
    assert_eq!(mac.go(true, Sleep, &[]), Ended::Well);
    mac.in_order(&["root /pretend/sudo|--|/pretend/pmset|-c|sleep|15"]);
    let world = (mac.world.borrow().power, mac.world.borrow().battery);
    assert_eq!(world, (Some(15), Some(1)));
    assert!(!mac.has_record());

    // Somebody has changed it since, so that is up to the person.
    for (answer, minutes) in [("n", 5), ("y", 15)] {
        let mac = after(5);
        let answers = [("Set it back to 15 all the same?", answer)];
        assert_eq!(mac.go(true, Sleep, &answers), Ended::Well);
        assert_eq!(mac.world.borrow().power, Some(minutes));
        assert_eq!(mac.has_record(), answer == "n");
    }
}

#[test]
fn setup_folders_refuses_what_can_never_hold_a_session() {
    let mac = Mac::new();
    let shop = mac.folder("home/shop-api");
    let link = mac.root.join("link");
    symlink(&shop, &link).unwrap();
    let file = mac.root.join("file");
    std::fs::write(&file, "x").unwrap();
    let state = mac.folders.state.clone();
    let logs = mac.folder("own/state/sessions");
    let missing = mac.root.join("missing");
    let home = mac.folders.home.clone();
    let (own, too_high) = ("Jack Pilot's own folder, or in it", "the home folder, or");
    let paths = [
        ("/".into(), too_high),
        ("/System/Volumes/Data".into(), too_high),
        (home.clone(), too_high),
        (mac.root.clone(), too_high),
        (state.clone(), own),
        (logs, own),
        (mac.root.join("own"), own),
        (missing, "No such file"),
        (file, "Not a directory"),
    ];
    // So that none of them is refused only because Jack does not trust it.
    let mut all: Vec<PathBuf> = paths.iter().map(|(path, _)| path.clone()).collect();
    all.push(shop.clone());
    mac.trust(&all);

    let mut typed: Vec<_> = paths
        .iter()
        .map(|(path, why)| (str_of(path), *why))
        .collect();
    let relative = "This is not a full path.";
    typed.extend([
        ("~", too_high),
        ("~/", too_high),
        ("~/../own/state", own),
        ("shop-api", relative),
        ("~alex/shop-api", relative),
    ]);
    let twice = "This folder is in the list already.";
    let good = [
        ("~/shop-api", ADD),
        (str_of(&shop), twice),
        (str_of(&link), twice),
    ];
    // Of all that Jack trusts, only the one that can be used is offered.
    let mut answers = vec![(NUMBERS, "")];
    answers.extend(typed.iter().chain(&good).map(|(path, _)| (ADD, *path)));
    answers.extend([(ADD, ""), (DO_IT, "y")]);
    assert_eq!(choose(&mac, &answers), Ended::Well);
    assert_eq!(mac.projects(), from_ref(&shop));

    let events = mac.events();
    let offered = events.iter().filter(|e| e.starts_with("say   1. "));
    let offered: Vec<_> = offered.collect();
    assert_eq!(offered, [&format!("say   1. {}", shop.display())]);
    assert!(!events.iter().any(|e| e.starts_with("say   2. ")));
    // The reason is what comes after each path.
    let mut asked = events.iter().enumerate().filter(|(_, e)| e.contains(ADD));
    for (path, why) in typed.iter().chain(&good) {
        let (at, _) = asked.next().unwrap();
        assert!(events[at + 1].contains(why), "{path}: {}", events[at + 1]);
    }

    // The same last part is no reason: the phone gets longer names, and here they are shown.
    let mac = Mac::new();
    let both = [mac.folder("home/a/shop-api"), mac.folder("home/b/shop-api")];
    mac.trust(&both);
    let answers = [(NUMBERS, "1 2"), (ADD, ""), (DO_IT, "y")];
    assert_eq!(choose(&mac, &answers), Ended::Well);
    assert_eq!(mac.projects(), both);
    let shown = mac.shown();
    for (name, path) in ["a/shop-api", "b/shop-api"].iter().zip(&both) {
        let line = format!("  {name}: {}", path.display());
        assert!(shown.contains(&line), "{line}: {shown:#?}");
    }
}

#[test]
fn setup_folders_trust_is_explained_and_asked() {
    let mac = Mac::new();
    // Trust does not reach down.
    let (work, shop) = (mac.folder("home/work"), mac.folder("home/work/shop-api"));
    mac.trust(from_ref(&work));
    let path = str_of(&shop);
    let line = format!("say   {path}");
    let explained = [
        "Jack does not trust this folder yet:",
        &line,
        "settings, hooks and MCP",
        LET_TRUST,
    ];

    let no = [(NUMBERS, ""), (ADD, path), (LET_TRUST, "n"), (ADD, "")];
    assert_eq!(choose(&mac, &no), Ended::Well);
    mac.in_order(&explained);
    mac.says(&["It is left out"]);
    assert!(mac.projects().is_empty() && !mac.has_record());
    assert_eq!(mac.trusted(), from_ref(&work));

    let yes = [
        (NUMBERS, ""),
        (ADD, path),
        (LET_TRUST, "y"),
        (ADD, ""),
        (DO_IT, "y"),
    ];
    // If Jack refuses, the folder does not get into the list.
    mac.world.borrow_mut().jack_fails = Some("jack: no\n");
    let Ended::Refused(error) = choose(&mac, &yes) else {
        panic!("it did not notice");
    };
    assert!(error.contains("jack: no"), "{error}");
    assert!(mac.projects().is_empty());
    mac.world.borrow_mut().jack_fails = None;

    assert_eq!(choose(&mac, &yes), Ended::Well);
    mac.in_order(&explained);
    mac.in_order(&[LET_TRUST, DO_IT, "run /pretend/jack|--trust-workspace"]);
    assert_eq!(mac.trusted(), [work.clone(), shop.clone()]);
    assert_eq!(mac.projects(), from_ref(&shop));

    // One that is in the list already, and that Jack does not trust any more.
    mac.trust(&[]);
    let again = |answer| [(CHANGE_LIST, "y"), (NUMBERS, ""), (LET_TRUST, answer)];
    let no = [&again("n")[..], &[(ADD, "")]].concat();
    assert_eq!(choose(&mac, &no), Ended::Well);
    mac.says(&["not shown, because Jack does not trust it"]);
    assert_eq!(
        (mac.trusted(), mac.projects()),
        (vec![], vec![shop.clone()])
    );
    // The setup gave that trust before, so the frame asks too.
    let over = ("all the same?", "y");
    let yes = [&again("y")[..], &[(ADD, ""), over, (DO_IT, "y")]].concat();
    assert_eq!(choose(&mac, &yes), Ended::Well);
    assert_eq!(mac.trusted(), [shop]);

    // A list that can't be read is not taken for an empty one.
    std::fs::write(mac.trust_file(), "{").unwrap();
    let Ended::Refused(error) = choose(&mac, &[]) else {
        panic!("it went on");
    };
    assert!(error.contains("is damaged"), "{error}");
    assert_eq!(std::fs::read(mac.trust_file()).unwrap(), b"{");
}

#[test]
fn setup_folders_a_second_path_leads_to_the_same_folder() {
    /// The same folder by the path of its volume, which is a real path too.
    fn second(folder: &Path) -> PathBuf {
        let second = Path::new("/System/Volumes/Data").join(folder.strip_prefix("/").unwrap());
        assert_eq!(second.canonicalize().unwrap(), second);
        second
    }
    let mac = Mac::new();
    let shop = mac.folder("home/shop-api");
    let twin = second(&shop);
    let first_line = format!("say   {}", shop.display());
    let add = [
        (ADD, str_of(&twin)),
        (LET_TRUST, "y"),
        (ADD, str_of(&twin)),
        (ADD, ""),
        (DO_IT, "y"),
    ];
    assert_eq!(choose(&mac, &add), Ended::Well);
    mac.in_order(&["does not trust this folder yet", &first_line, LET_TRUST]);
    mac.says(&["This folder is in the list already."]);
    assert_eq!(mac.projects(), from_ref(&shop));
    assert_eq!(mac.trusted(), from_ref(&shop));
    // So the setup knows what it did, and asks.
    assert_eq!(undo(&mac, &[(TAKE_BACK, "y")]), Ended::Well);
    assert!(mac.trusted().is_empty() && !mac.has_record());

    // One that Jack trusts already is not called untrusted.
    mac.trust(from_ref(&shop));
    let known = [(NUMBERS, ""), (ADD, str_of(&twin)), (ADD, ""), (DO_IT, "y")];
    assert_eq!(choose(&mac, &known), Ended::Well);
    assert_eq!(mac.projects(), from_ref(&shop));
    assert_eq!(undo(&mac, &[]), Ended::Well);
    assert_eq!(mac.trusted(), from_ref(&shop));

    // In the list by its second path, also through a link: no question about trust, but what to do.
    mac.trust(&[]);
    let link = mac.root.join("link");
    symlink(&twin, &link).unwrap();
    for listed in [&twin, &link] {
        mac.set_projects(from_ref(listed));
        let keep = [(CHANGE_LIST, "y"), (NUMBERS, ""), (ADD, "")];
        assert_eq!(choose(&mac, &keep), Ended::Well);
        mac.says(&["not shown, because Jack knows it by another path"]);
        let listed_line = format!("say   {}", listed.display());
        mac.in_order(&[
            "No session can start",
            &listed_line,
            "Jack knows it only by its other path.",
            &first_line,
        ]);
        assert!(mac.trusted().is_empty() && !mac.has_record());

        let swap = [
            (CHANGE_LIST, "y"),
            (NUMBERS, "1"),
            (ADD, str_of(&shop)),
            (LET_TRUST, "y"),
            (ADD, ""),
            (DO_IT, "y"),
        ];
        assert_eq!(choose(&mac, &swap), Ended::Well);
        assert_eq!(mac.projects(), from_ref(&shop));
        assert_eq!(mac.trusted(), from_ref(&shop));
        assert_eq!(undo(&mac, &[(TAKE_BACK, "y")]), Ended::Well);
        assert_eq!(mac.projects(), from_ref(listed));
        assert!(mac.trusted().is_empty() && !mac.has_record());
    }
}

#[test]
fn setup_folders_a_folder_that_changes_meanwhile_is_noticed() {
    let answers = |shop| [(ADD, shop), (LET_TRUST, "y"), (ADD, ""), (DO_IT, "y")];
    // A link in its place, right before Jack would trust what is there.
    let mac = Mac::new();
    let (shop, other) = (mac.folder("home/shop-api"), mac.folder("home/other"));
    let (path, moved) = (shop.clone(), mac.root.join("moved"));
    let record = mac.folders.state.join("setup.json");
    mac.meanwhile(
        format!("after the sync of {}", record.display()),
        move || {
            std::fs::rename(&path, moved).unwrap();
            symlink(other, path).unwrap();
        },
    );
    let Ended::Refused(error) = choose(&mac, &answers(str_of(&shop))) else {
        panic!("it did not notice");
    };
    assert!(error.contains("has changed meanwhile"), "{error}");
    assert!(mac.trusted().is_empty() && mac.projects().is_empty());

    // Gone after the last change: then the step does not say that all is well.
    let mac = Mac::new();
    let shop = mac.folder("home/shop-api");
    let path = shop.clone();
    let remove = move || std::fs::remove_dir(path).unwrap();
    mac.meanwhile("after the change of config.json", remove);
    let Ended::Refused(error) = choose(&mac, &answers(str_of(&shop))) else {
        panic!("it did not notice");
    };
    assert!(error.contains("no session can start in"), "{error}");
}

#[test]
fn setup_folders_undo_asks_before_trust_is_taken_back() {
    let mac = Mac::new();
    let (shop, docs) = (mac.folder("home/shop-api"), mac.folder("home/docs"));
    let gone = mac.root.join("not there any more");
    // Trusted before the setup.
    let before = [docs.clone(), gone.clone()];
    mac.trust(&before);
    let file = mac.trust_file();
    std::fs::set_permissions(&file, PermissionsExt::from_mode(0o640)).unwrap();
    let answers = [
        (NUMBERS, "1"),
        (ADD, str_of(&shop)),
        (LET_TRUST, "y"),
        (ADD, ""),
        (DO_IT, "y"),
    ];
    assert_eq!(choose(&mac, &answers), Ended::Well);
    assert_eq!(mac.projects(), [docs.clone(), shop.clone()]);
    let after = [&before[..], from_ref(&shop)].concat();
    assert_eq!(mac.trusted(), after);

    // One question, and it is about the folder that the setup let Jack trust.
    assert_eq!(undo(&mac, &[(TAKE_BACK, "n")]), Ended::Well);
    let line = format!("say   {}", shop.display());
    mac.in_order(&["let Jack trust it", str_of(&file), TAKE_BACK]);
    assert!(mac.events().contains(&line));
    assert!(mac.projects().is_empty());
    assert_eq!(mac.trusted(), after);
    assert!(mac.has_record());

    // If Jack writes to its list in this moment, that stays.
    let new = [&after[..], &[mac.root.join("home/login-fix")]].concat();
    let (path, text) = (file.clone(), serde_json::to_string(&new).unwrap());
    let write = move || std::fs::write(path, text).unwrap();
    mac.meanwhile("before the change of Jack's list", write);
    let Ended::Refused(error) = undo(&mac, &[(TAKE_BACK, "y")]) else {
        panic!("it did not notice");
    };
    assert!(error.contains("has changed just now"), "{error}");
    assert_eq!(mac.trusted(), new);

    // Also if the folder is gone: it could come back.
    std::fs::remove_dir(&shop).unwrap();
    assert_eq!(undo(&mac, &[(TAKE_BACK, "y")]), Ended::Well);
    let left = [&before[..], &new[3..]].concat();
    assert_eq!(mac.trusted(), left);
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o640);
    assert!(!mac.has_record());
    // Nothing else is left beside the list.
    let files = std::fs::read_dir(&mac.folders.jack_config).unwrap();
    assert_eq!(files.count(), 1);
}

#[test]
fn setup_folders_undo_leaves_what_the_user_changed() {
    let mac = Mac::new();
    let folders = ["a", "b", "c", "d"].map(|name| mac.folder(&format!("home/{name}")));
    let [a, b, c, d] = folders.clone();
    mac.trust(&folders);
    // One of them by a link, and one that is not there.
    let (link, missing) = (mac.root.join("link"), mac.root.join("missing"));
    symlink(&b, &link).unwrap();
    mac.set_projects(&[a.clone(), link.clone(), missing.clone()]);
    let answers = [
        (CHANGE_LIST, "y"),
        (NUMBERS, "2 3"),
        // `b` is known, so only the other two are offered.
        (NUMBERS, "1 2"),
        (ADD, ""),
        (DO_IT, "y"),
    ];
    assert_eq!(choose(&mac, &answers), Ended::Well);
    mac.says(&["not shown, because it is not there"]);
    assert_eq!(mac.projects(), [a.clone(), c.clone(), d.clone()]);

    // The person takes out one that the setup added, and adds one.
    let mine = mac.folder("home/mine");
    mac.set_projects(&[mine.clone(), a.clone(), d]);
    assert_eq!(undo(&mac, &[]), Ended::Well);
    let mut left = mac.projects();
    left.sort();
    let mut expected = vec![mine, a.clone(), link.clone(), missing.clone()];
    expected.sort();
    assert_eq!(left, expected);
    assert!(!mac.has_record());

    // One that was just taken away and is typed again stays as it was.
    mac.set_projects(&[a.clone(), link.clone()]);
    let answers = [
        (CHANGE_LIST, "y"),
        (NUMBERS, "2"),
        (NUMBERS, ""),
        (ADD, str_of(&b)),
        (ADD, ""),
    ];
    assert_eq!(choose(&mac, &answers), Ended::Well);
    mac.says(&["The list stays as it is."]);
    assert_eq!(mac.projects(), [a, link]);
    assert!(!mac.has_record());
}

#[test]
fn setup_folders_long_paths_are_shown_in_full() {
    let mac = Mac::new();
    let long = format!("home/{}", "a-long-name-of-a-folder/".repeat(5));
    let folders = [
        mac.folder(&format!("{long}shop-api-1")),
        mac.folder(&format!("{long}shop-api-2")),
        mac.folder("home/two  spaces"),
        mac.folder("home/two spaces"),
        mac.folder("home/login\u{202e}fix"),
    ];
    let [one, two, wide, narrow, odd] = &folders;
    // Jack trusts two of them, so that each kind of question comes.
    mac.trust(&[one.clone(), wide.clone()]);
    let answers = [
        (NUMBERS, "1 2"),
        (ADD, str_of(two)),
        (LET_TRUST, "y"),
        (ADD, str_of(narrow)),
        (LET_TRUST, "y"),
        (ADD, str_of(odd)),
        (LET_TRUST, "y"),
        (ADD, ""),
        (DO_IT, "y"),
    ];
    assert_eq!(choose(&mac, &answers), Ended::Well);
    let shown = |folder: &PathBuf| str_of(folder).replace('\u{202e}', "\\u202e");
    let events = mac.events();
    let line_before = |question: &str, line: &str| {
        let asked = events.iter().position(|e| e.contains(question)).unwrap();
        let found = events[..asked]
            .iter()
            .filter(|e| e.lines().any(|l| l == line));
        assert_eq!(found.count(), 1, "{line} before {question}: {events:#?}");
    };
    line_before(NUMBERS, &format!("say   1. {}", shown(one)));
    line_before(NUMBERS, &format!("say   2. {}", shown(wide)));
    line_before(LET_TRUST, &format!("say   {}", shown(two)));
    let names = [
        "shop-api-1",
        "shop-api-2",
        "two  spaces",
        "two spaces",
        "login\\u202efix",
    ];
    for (name, folder) in names.iter().zip([one, two, wide, narrow, odd]) {
        line_before(DO_IT, &format!("say   {name}: {}", shown(folder)));
    }
    // What counts are the values, also in the record.
    let order = [one, wide, two, narrow, odd].map(Clone::clone);
    assert_eq!(mac.projects(), order);

    // The undo shows each one in full too, before what it does with it.
    let answers = [(TAKE_BACK, "y"), (TAKE_BACK, "y"), (TAKE_BACK, "n")];
    assert_eq!(undo(&mac, &answers), Ended::Well);
    let lines = mac.shown();
    for folder in &folders {
        let line = format!("  {}", shown(folder));
        assert!(lines.contains(&line), "{line}: {lines:#?}");
    }
    assert_eq!(mac.trusted(), [one, wide, two].map(Clone::clone));
}

#[test]
fn setup_folders_use_the_list_of_their_place() {
    if std::env::var_os(INNER).is_none() {
        // The variable is for the whole process, so this runs in one of its own.
        let elsewhere = tempfile::tempdir().unwrap();
        let mut inner = Command::new(std::env::current_exe().unwrap());
        inner.args(["--exact", "setup_folders_use_the_list_of_their_place"]);
        inner
            .env(INNER, "1")
            .env("JACK_CONFIG_DIR", elsewhere.path());
        let out = inner.output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{said}");
        assert!(said.contains("1 passed"), "{said}");
        return;
    }
    let mac = Mac::new();
    let (shop, docs) = (mac.folder("home/shop-api"), mac.folder("home/docs"));
    // The list of this terminal has the one, and the daemon's the other.
    let other = PathBuf::from(std::env::var_os("JACK_CONFIG_DIR").unwrap());
    let other = other.join("trusted-workspaces.json");
    let text = json!([shop]).to_string();
    std::fs::write(&other, &text).unwrap();
    mac.trust(from_ref(&docs));

    let answers = [
        (NUMBERS, ""),
        (ADD, str_of(&docs)),
        (ADD, str_of(&shop)),
        (LET_TRUST, "y"),
        (ADD, ""),
        (DO_IT, "y"),
    ];
    assert_eq!(choose(&mac, &answers), Ended::Well);
    mac.says(&[
        "JACK_CONFIG_DIR is set in this terminal.",
        &format!("1. {}", docs.display()),
    ]);
    assert_eq!(mac.projects(), [docs.clone(), shop.clone()]);
    assert_eq!(mac.trusted(), [docs.clone(), shop]);
    assert_eq!(std::fs::read_to_string(&other).unwrap(), text);

    assert_eq!(undo(&mac, &[(TAKE_BACK, "y")]), Ended::Well);
    assert_eq!(mac.trusted(), [docs]);
    assert_eq!(std::fs::read_to_string(&other).unwrap(), text);
}

#[test]
fn setup_folders_ctrl_c_at_every_point_ends_the_same() {
    for at in 1.. {
        let mac = Mac::new();
        let (shop, docs) = (mac.folder("home/shop-api"), mac.folder("home/docs"));
        mac.trust(from_ref(&docs));
        let answers = [
            (NUMBERS, "1"),
            (ADD, str_of(&shop)),
            (LET_TRUST, "y"),
            (ADD, ""),
            (DO_IT, "y"),
        ];
        mac.world.borrow_mut().stop_at = Some(at);
        let ended = choose(&mac, &answers);
        mac.world.borrow_mut().stop_at = None;
        if ended == Ended::Well {
            assert!(at > 20, "only {at}");
            break;
        }
        assert_eq!(ended, Ended::Stopped);

        // The person answers what is still asked.
        let (listed, trusted) = (mac.projects(), mac.trusted().contains(&shop));
        let mut rest = Vec::new();
        if !listed.is_empty() {
            rest.extend([(CHANGE_LIST, "y"), (NUMBERS, "")]);
        }
        let left = [(&docs, true), (&shop, trusted)];
        let offered = left
            .iter()
            .filter(|(f, trusted)| *trusted && !listed.contains(f));
        match offered.count() {
            0 => {}
            1 => rest.push((NUMBERS, "1")),
            _ => rest.push((NUMBERS, "1 2")),
        }
        if !trusted {
            rest.extend([(ADD, str_of(&shop)), (LET_TRUST, "y")]);
        }
        rest.push((ADD, ""));
        if listed.len() < 2 {
            rest.push((DO_IT, "y"));
        }
        assert_eq!(choose(&mac, &rest), Ended::Well, "after a stop at {at}");
        assert_eq!(mac.projects(), [docs.clone(), shop.clone()], "{at}");
        assert_eq!(mac.trusted(), [docs.clone(), shop], "{at}");
        // The setup knows what is its own, and what isn't.
        assert_eq!(undo(&mac, &[(TAKE_BACK, "y")]), Ended::Well, "{at}");
        assert!(mac.projects().is_empty(), "after a stop at {at}");
        assert_eq!(mac.trusted(), [docs], "after a stop at {at}");
    }
}

#[test]
fn setup_folders_ctrl_c_at_every_point_of_an_undo_ends_the_same() {
    for at in 1.. {
        let mac = Mac::new();
        let (shop, docs) = (mac.folder("home/shop-api"), mac.folder("home/docs"));
        mac.trust(from_ref(&docs));
        let answers = [
            (NUMBERS, ""),
            (ADD, str_of(&shop)),
            (LET_TRUST, "y"),
            (ADD, ""),
            (DO_IT, "y"),
        ];
        assert_eq!(choose(&mac, &answers), Ended::Well);
        mac.world.borrow_mut().stop_at = Some(at);
        let ended = undo(&mac, &[(TAKE_BACK, "y")]);
        mac.world.borrow_mut().stop_at = None;
        if ended == Ended::Stopped {
            let left = mac.trusted().contains(&shop);
            let answers = [(TAKE_BACK, "y")];
            let answers = if left { &answers[..] } else { &[] };
            assert_eq!(undo(&mac, answers), Ended::Well, "after a stop at {at}");
        }
        assert!(mac.projects().is_empty(), "after a stop at {at}");
        assert_eq!(mac.trusted(), [docs], "after a stop at {at}");
        assert!(!mac.has_record(), "after a stop at {at}");
        let files = std::fs::read_dir(&mac.folders.jack_config).unwrap();
        assert_eq!(files.count(), 1, "after a stop at {at}");
        if ended == Ended::Well {
            assert!(at > 20, "only {at}");
            break;
        }
    }
}

/// From the wizard to a paired client, by the real daemon.
#[tokio::test(flavor = "multi_thread")]
async fn setup_folders_the_client_gets_exactly_the_chosen_projects() {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    setup.kill_daemon();
    let (state, home) = (setup.root.join("state"), setup.root.join("alex"));
    let mac = Mac::at(&setup.root, &state, &home);
    let new = mac.folder("alex/login-fix");
    // Without `docs`, which was in the list, and with a new one.
    let answers = [
        (CHANGE_LIST, "y"),
        (NUMBERS, "2"),
        (ADD, str_of(&new)),
        (LET_TRUST, "y"),
        (ADD, ""),
        (DO_IT, "y"),
    ];
    assert_eq!(choose(&mac, &answers), Ended::Well);
    setup.start_daemon();
    let projects = setup.ask(&["projects"]);
    assert_eq!(projects["projects"], json!(["shop-api", "login-fix"]));
    let mut refused = setup.client(&["--json", "start", "docs"]);
    assert_ne!(refused.end(), 0);
    let said = text(&refused.said) + &text(&refused.errors);
    assert!(said.contains("no_such_project"), "{said}");
}

#[test]
fn setup_folders_doctor_says_that_a_daemon_from_login_has_no_jack_config_dir() {
    let mac = Mac::new();
    let shop = mac.folder("home/shop-api");
    mac.set_projects(from_ref(&shop));
    let other = mac.folder("other");
    let look = |variable: bool| {
        let mut doctor = Command::new(DAEMON);
        doctor.args(["doctor", "--json", "--state"]);
        doctor.arg(&mac.folders.state).env_clear();
        doctor.env("HOME", &mac.folders.home);
        if variable {
            doctor.env("JACK_CONFIG_DIR", &other);
        }
        let out = doctor.output().unwrap();
        let report: Json = serde_json::from_slice(&out.stdout).unwrap();
        let mut checks = report["checks"].as_array().unwrap().iter();
        let check = checks.find(|c| c["id"] == "projects").unwrap();
        let get = |field: &str| check[field].as_str().unwrap().to_string();
        (get("state"), get("text"))
    };
    let warned = "A daemon that starts at login does not use that variable.";
    // Untrusted by both, then trusted only in the folder that is set here.
    for state in ["attention", "ok"] {
        let (found, said) = look(true);
        assert_eq!(found, state, "{said}");
        assert!(said.ends_with(warned), "{said}");
        let (found, said) = look(false);
        assert_eq!(found, "attention", "{said}");
        assert!(!said.contains("JACK_CONFIG_DIR"), "{said}");
        let list = json!([shop]).to_string();
        std::fs::write(other.join("trusted-workspaces.json"), list).unwrap();
    }
}
