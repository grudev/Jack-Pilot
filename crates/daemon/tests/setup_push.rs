//! The step of `jack-pilot setup` for push: a pretend Mac, and a pretend ntfy on this machine's loopback address.

mod common;

use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use common::folders::{Answers, Ended, Mac};
use common::ntfy::{Answer, Keys, Ntfy, TOKEN};
use common::phone::Phone;
use common::{service, Setup};
use jack_pilot::setup::PushServer;
use jack_pilot::state::State;
use serde_json::{json, Value as Json};

const WANT: &str = "Do you want push";
const CHANGE: &str = "Give another address or token?";
const ADDRESS: &str = "Address of your ntfy server";
const ACCESS: &str = "Access token for this server";
const KEEP: &str = "Use this address and token all the same?";
const DO_IT: &str = "Do this now?";
const DELETE: &str = "Delete the access token for the ntfy server?";
const OTHER_TOKEN: &str = "tk_another0invented0token0000";

/// The mark for Time Machine is there already, so nothing may ask for it.
fn step() -> PushServer {
    PushServer::pretend("/usr/bin/false".into())
}

fn run(mac: &Mac, answers: Answers) -> Ended {
    mac.go(false, step(), answers)
}

fn undo(mac: &Mac, answers: Answers) -> Ended {
    mac.go(true, step(), answers)
}

fn set_up(mac: &Mac, ntfy: &Ntfy) {
    let origin = ntfy.origin();
    let answers = [
        (WANT, "y"),
        (ADDRESS, &origin),
        (ACCESS, TOKEN),
        (DO_IT, "y"),
    ];
    assert_eq!(run(mac, &answers), Ended::Well, "{}", mac.said());
}

fn state_file(mac: &Mac, name: &str) -> PathBuf {
    mac.folders.state.join(name)
}

/// The part `push` of `config.json`. `Null` without one.
fn push_of(mac: &Mac) -> Json {
    let bytes = std::fs::read(state_file(mac, "config.json")).unwrap_or(b"{}".into());
    serde_json::from_slice::<Json>(&bytes).unwrap()["push"].take()
}

/// As a person would write it.
fn write_push(mac: &Mac, push: Json) {
    let config = json!({ "version": 1, "push": push });
    write_private(&state_file(mac, "config.json"), &config.to_string());
}

fn write_private(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, PermissionsExt::from_mode(0o600)).unwrap();
}

fn token_of(mac: &Mac) -> Option<String> {
    let text = std::fs::read_to_string(state_file(mac, "push-token")).ok()?;
    Some(text.trim_end().into())
}

/// Everything in the state folder but the lock, which stays.
fn files(mac: &Mac) -> BTreeMap<String, Vec<u8>> {
    let entries = std::fs::read_dir(&mac.folders.state).unwrap();
    let files = entries.map(|entry| {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        (name, std::fs::read(&path).unwrap())
    });
    files.filter(|(name, _)| name != "setup.lock").collect()
}

/// Neither token is in anything that was said or asked, nor in a file that isn't for it.
fn assert_no_token(mac: &Mac) {
    let clean = |text: &str| {
        ![TOKEN, OTHER_TOKEN]
            .iter()
            .any(|token| text.contains(token))
    };
    for event in mac.events() {
        assert!(clean(&event), "{event}");
    }
    for (name, bytes) in files(mac) {
        let is_for_it = name == "push-token";
        assert!(
            is_for_it || clean(&String::from_utf8_lossy(&bytes)),
            "{name}"
        );
    }
}

#[test]
fn setup_push_is_optional_and_a_no_changes_nothing() {
    let ntfy = Ntfy::open();
    let origin = ntfy.origin();
    let mac = Mac::new();
    for answers in [
        &[(WANT, "")][..],
        &[(WANT, "n")],
        &[(WANT, "y"), (ADDRESS, "")],
        &[(WANT, "y"), (ADDRESS, &origin), (ACCESS, "")],
    ] {
        assert_eq!(run(&mac, answers), Ended::Well);
        assert_eq!(files(&mac), BTreeMap::new(), "{answers:?}");
        mac.says(&["everything else works without it", "Push: skipped."]);
        assert!(!mac.said().contains("Once the app is connected to this Mac"));
    }
    assert_eq!(ntfy.connections(), 0);

    // The last no comes after the server was tried.
    let answers = [
        (WANT, "y"),
        (ADDRESS, &origin),
        (ACCESS, TOKEN),
        (DO_IT, ""),
    ];
    assert_eq!(run(&mac, &answers), Ended::Well);
    assert_eq!(files(&mac), BTreeMap::new());
    assert_eq!(ntfy.requests().len(), 1);

    // What somebody else has in the config stays as it is.
    let config = r#"{ "version": 1,   "port": 47700 }"#;
    write_private(&state_file(&mac, "config.json"), config);
    let before = files(&mac);
    assert_eq!(run(&mac, &[(WANT, "")]), Ended::Well);
    assert_eq!(files(&mac), before);
}

#[test]
fn setup_push_writes_address_and_token_apart() {
    let ntfy = Ntfy::open();
    let mac = Mac::new();
    write_private(
        &state_file(&mac, "config.json"),
        r#"{ "version": 1, "port": 47700 }"#,
    );
    set_up(&mac, &ntfy);
    assert_eq!(push_of(&mac), json!({ "server": ntfy.origin() }));
    assert_eq!(token_of(&mac).as_deref(), Some(TOKEN));
    let config = std::fs::read_to_string(state_file(&mac, "config.json")).unwrap();
    assert!(config.contains("47700") && !config.contains(TOKEN));
    let file = state_file(&mac, "push-token").metadata().unwrap();
    assert_eq!(file.permissions().mode() & 0o777, 0o600);
    // The token first: an address without one is a mistake that the daemon would log.
    let folder = mac.folders.state.display();
    mac.in_order(&[
        "Trying the server and the token with one message to a random topic.",
        DO_IT,
        &format!("point after the write of {folder}/push-token"),
        "point after the change of config.json",
        "Done and checked.",
        "Once the app is connected to this Mac",
        "Push: changed",
    ]);

    // Another run asks nothing, and tries the server again.
    let done = files(&mac);
    assert_eq!(run(&mac, &[]), Ended::Well);
    mac.says(&["Already right: the ntfy server in config.json just took a message"]);
    assert!(!mac.said().contains("Once the app is connected to this Mac"));
    assert_eq!(files(&mac), done);

    let requests = ntfy.requests();
    assert_eq!(requests.len(), 2);
    let topics: HashSet<_> = requests.iter().map(|r| r.topic()).collect();
    assert_eq!(topics.len(), 2, "the same topic twice");
    for request in &requests {
        let topic = request.topic().strip_prefix("up").unwrap();
        assert!(topic.len() == 12 && topic.bytes().all(|b| b.is_ascii_alphanumeric()));
        assert!(request.head.starts_with(&format!("POST /up{topic}?up=1 ")));
        let bearer = format!("\r\nauthorization: Bearer {TOKEN}\r\n");
        assert!(request.head.contains(&bearer), "{}", request.head);
    }
}

#[test]
fn setup_push_the_token_is_in_no_output_and_no_record() {
    let ntfy = Ntfy::open();
    let origin = ntfy.origin();
    let mac = Mac::new();
    // One that is refused, one that can't be a token, one with trouble, and one that is taken.
    let odd = format!("{OTHER_TOKEN} {TOKEN}");
    ntfy.next([Answer::Status(401), Answer::Status(500)]);
    let answers = [
        (WANT, "y"),
        (ADDRESS, &origin),
        (ACCESS, OTHER_TOKEN),
        (ACCESS, &odd),
        (ACCESS, TOKEN),
        (KEEP, "y"),
        (DO_IT, "y"),
    ];
    assert_eq!(run(&mac, &answers), Ended::Well, "{}", mac.said());
    mac.says(&[
        "status 500",
        "has characters that no access token has",
        "`jack-pilot doctor`",
    ]);
    assert_eq!(token_of(&mac).as_deref(), Some(TOKEN));
    assert_no_token(&mac);
    // The record says that there is one.
    let record = std::fs::read_to_string(state_file(&mac, "setup.json")).unwrap();
    assert!(record.contains("not_kept"), "{record}");

    // Another one takes its place.
    ntfy.next([Answer::Status(403)]);
    let answers = [
        (CHANGE, "y"),
        (ADDRESS, ""),
        (ACCESS, OTHER_TOKEN),
        ("all the same?", "y"),
        (DO_IT, "y"),
    ];
    assert_eq!(run(&mac, &answers), Ended::Well, "{}", mac.said());
    assert_eq!(token_of(&mac).as_deref(), Some(OTHER_TOKEN));
    assert_no_token(&mac);

    // An error in the middle of it.
    let state = mac.folders.state.clone();
    ntfy.next([Answer::Status(403)]);
    let locked = state.clone();
    mac.meanwhile(
        format!("before the write of {}", state.join("push-token").display()),
        move || {
            std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o500)).unwrap();
        },
    );
    let answers = [
        (CHANGE, "y"),
        (ADDRESS, ""),
        (ACCESS, TOKEN),
        ("all the same?", "y"),
        (DO_IT, "y"),
    ];
    let ended = run(&mac, &answers);
    std::fs::set_permissions(&state, PermissionsExt::from_mode(0o700)).unwrap();
    let Ended::Refused(error) = ended else {
        panic!("{ended:?}");
    };
    assert!(
        error.contains("push-token") && !error.contains("tk_"),
        "{error}"
    );
    assert_no_token(&mac);

    // One question for each change of it that is still in the record and not undone already.
    assert_eq!(undo(&mac, &[(DELETE, "y")]), Ended::Well, "{}", mac.said());
    assert_no_token(&mac);
    assert_eq!((token_of(&mac), push_of(&mac)), (None, Json::Null));
}

#[test]
fn setup_push_refuses_plain_http_and_the_public_server() {
    let ntfy = Ntfy::open();
    let mac = Mac::new();
    // Not as one word: a search for public services has to find none in this project.
    let public = ["ntfy", "sh"].join(".");
    let refused = [
        ("http://192.0.2.10".to_string(), "\"plain_http\": true"),
        ("http://ntfy.example.internal:8080".into(), "in the clear"),
        (format!("http://localhost:{}", ntfy.port), "127.0.0.1"),
        (format!("https://{public}"), "only your own server"),
        (
            format!("https://eu.{}./", public.to_uppercase()),
            "only your own server",
        ),
        (
            format!("{}/{}", ntfy.origin(), "upAbCdEf123456"),
            "more than scheme, host and port",
        ),
        (
            format!("http://{TOKEN}@127.0.0.1:{}", ntfy.port),
            "a user name",
        ),
        ("ntfy.example.internal".into(), "not a full URL"),
    ];
    for (address, why) in &refused {
        let answers = [(WANT, "y"), (ADDRESS, address.as_str()), (ADDRESS, "")];
        assert_eq!(run(&mac, &answers), Ended::Well);
        mac.says(&["This can't be used: the address", why]);
        assert!(!mac.said().contains(TOKEN));
        assert_eq!(files(&mac), BTreeMap::new(), "{address}");
    }
    // It says so before anybody tries it.
    mac.says(&["as 127.0.0.1 or [::1], and not as localhost"]);
    assert_eq!(ntfy.connections(), 0);

    // Whoever wrote it by hand can keep it, but the address of another server is judged anew.
    let by_hand = json!({ "server": "http://192.0.2.10", "plain_http": true });
    write_push(&mac, by_hand.clone());
    let answers = [
        (CHANGE, "y"),
        (ADDRESS, "http://192.0.2.11"),
        (ADDRESS, ""),
        (ACCESS, ""),
    ];
    assert_eq!(run(&mac, &answers), Ended::Well);
    mac.says(&["there is no access token for the server", "in the clear"]);
    assert_eq!(push_of(&mac), by_hand);
}

#[test]
fn setup_push_a_refused_token_is_told_before_anything_is_written() {
    let ntfy = Ntfy::open();
    let origin = ntfy.origin();
    let mac = Mac::new();
    for status in [401, 403] {
        ntfy.next([Answer::Status(status)]);
        let answers = [
            (WANT, "y"),
            (ADDRESS, &origin),
            (ACCESS, OTHER_TOKEN),
            (ACCESS, ""),
        ];
        assert_eq!(run(&mac, &answers), Ended::Well);
        mac.says(&["The server does not take this token.", "begin with `up`"]);
        assert_eq!(files(&mac), BTreeMap::new(), "{status}");
    }

    // What isn't about the token is said, and the person decides.
    for (answer, why) in [
        (Answer::Status(404), "may not be an ntfy server"),
        (Answer::Status(429), "too many messages"),
        (
            Answer::Raw(String::new()),
            "could not talk to the ntfy server",
        ),
    ] {
        ntfy.next([answer]);
        let answers = [(WANT, "y"), (ADDRESS, &origin), (ACCESS, TOKEN), (KEEP, "")];
        assert_eq!(run(&mac, &answers), Ended::Well);
        mac.says(&["can't be told now", why]);
        assert_eq!(files(&mac), BTreeMap::new(), "{why}");
    }

    // Then the right one, and nobody has subscribed to that topic.
    ntfy.next([Answer::Status(401), Answer::Status(507)]);
    let answers = [
        (WANT, "y"),
        (ADDRESS, &origin),
        (ACCESS, OTHER_TOKEN),
        (ACCESS, TOKEN),
        (DO_IT, "y"),
    ];
    assert_eq!(run(&mac, &answers), Ended::Well);
    mac.in_order(&[
        "does not take this token",
        "The server took it.",
        "This will change",
        "point ",
    ]);
    assert_eq!(token_of(&mac).as_deref(), Some(TOKEN));
}

#[test]
fn setup_push_undo_takes_both_back() {
    let ntfy = Ntfy::open();
    let mac = Mac::new();
    set_up(&mac, &ntfy);
    assert_eq!(undo(&mac, &[(DELETE, "y")]), Ended::Well);
    mac.says(&["Nothing that the setup changed is left to undo."]);
    assert_eq!((token_of(&mac), push_of(&mac)), (None, Json::Null));
    assert!(!mac.has_record());

    // Somebody else changed the part since: another address, or something more in it.
    for changed in [
        json!({ "server": "https://ntfy.example.internal" }),
        json!({ "server": ntfy.origin(), "plain_http": true }),
    ] {
        let mac = Mac::new();
        set_up(&mac, &ntfy);
        write_push(&mac, changed.clone());
        let back = "Set it back to nothing all the same?";
        assert_eq!(undo(&mac, &[(back, "n"), (DELETE, "n")]), Ended::Well);
        mac.says(&["may be from somebody else", "these are left as they are"]);
        assert_eq!(push_of(&mac), changed);
        assert_eq!(token_of(&mac).as_deref(), Some(TOKEN));
        assert_eq!(undo(&mac, &[(back, "y"), (DELETE, "y")]), Ended::Well);
        assert_eq!((token_of(&mac), push_of(&mac)), (None, Json::Null));
    }

    // What was there before the setup comes back, but not the token, which was not kept.
    let mac = Mac::new();
    let older = json!({ "server": "https://ntfy.example.internal", "ca_file": "/pretend/ca.pem" });
    write_push(&mac, older.clone());
    write_private(&state_file(&mac, "push-token"), OTHER_TOKEN);
    let origin = ntfy.origin();
    let answers = [
        (CHANGE, "y"),
        (ADDRESS, &origin),
        (ACCESS, TOKEN),
        (DO_IT, "y"),
    ];
    assert_eq!(run(&mac, &answers), Ended::Well, "{}", mac.said());
    assert_eq!(push_of(&mac), json!({ "server": origin }));
    assert_eq!(undo(&mac, &[(DELETE, "y")]), Ended::Well);
    mac.says(&["It was not kept, so it can't come back"]);
    assert_eq!((token_of(&mac), push_of(&mac)), (None, older));
}

/// Goes on after a stop, with answers to what is still asked.
fn go_on(mac: &Mac, ntfy: &Ntfy) -> Ended {
    let origin = ntfy.origin();
    if !push_of(mac).is_null() {
        return run(mac, &[]);
    }
    // One that was saved already is offered, and Enter takes it.
    let token = if token_of(mac).is_some() { "" } else { TOKEN };
    let answers = [
        (WANT, "y"),
        (ADDRESS, &origin),
        (ACCESS, token),
        (DO_IT, "y"),
    ];
    run(mac, &answers)
}

#[test]
fn setup_push_a_stop_at_each_point_is_mended() {
    let ntfy = Ntfy::open();
    let origin = ntfy.origin();
    for at in 1.. {
        let mac = Mac::new();
        mac.world.borrow_mut().stop_at = Some(at);
        let answers = [
            (WANT, "y"),
            (ADDRESS, &origin),
            (ACCESS, TOKEN),
            (DO_IT, "y"),
        ];
        let ended = run(&mac, &answers);
        mac.world.borrow_mut().stop_at = None;
        if ended == Ended::Well {
            assert!(at > 30, "only {at}");
            break;
        }
        assert_eq!(ended, Ended::Stopped);
        assert_no_token(&mac);
        assert_eq!(
            go_on(&mac, &ntfy),
            Ended::Well,
            "after a stop at {at}: {}",
            mac.said()
        );
        assert_eq!(push_of(&mac), json!({ "server": origin }), "{at}");
        assert_eq!(token_of(&mac).as_deref(), Some(TOKEN), "{at}");
        assert_no_token(&mac);
        assert_eq!(
            undo(&mac, &[(DELETE, "y")]),
            Ended::Well,
            "after a stop at {at}"
        );
        assert_eq!((token_of(&mac), push_of(&mac)), (None, Json::Null), "{at}");
        assert!(!mac.has_record(), "after a stop at {at}");
    }

    // The same for the undo.
    for at in 1.. {
        let mac = Mac::new();
        set_up(&mac, &ntfy);
        mac.world.borrow_mut().stop_at = Some(at);
        let ended = undo(&mac, &[(DELETE, "y")]);
        mac.world.borrow_mut().stop_at = None;
        if ended == Ended::Stopped {
            let left = token_of(&mac).is_some();
            let answers = [(DELETE, "y")];
            let answers = if left { &answers[..] } else { &[] };
            assert_eq!(undo(&mac, answers), Ended::Well, "after a stop at {at}");
        }
        assert_eq!((token_of(&mac), push_of(&mac)), (None, Json::Null), "{at}");
        assert!(!mac.has_record(), "after a stop at {at}");
        if ended == Ended::Well {
            assert!(at > 15, "only {at}");
            break;
        }
    }

    // In the middle of the write itself, a file with another name has the token. No process has this number.
    let half = "push-token.tmp99999999";
    for undoes in [false, true] {
        let mac = Mac::new();
        set_up(&mac, &ntfy);
        write_private(&state_file(&mac, half), OTHER_TOKEN);
        let ended = if undoes {
            undo(&mac, &[(DELETE, "y")])
        } else {
            run(&mac, &[])
        };
        assert_eq!(ended, Ended::Well);
        assert!(!state_file(&mac, half).exists(), "undo: {undoes}");
    }
    // Or the next daemon removes it.
    let mac = Mac::new();
    write_private(&state_file(&mac, half), OTHER_TOKEN);
    State::open(&mac.folders.state).unwrap();
    assert!(!state_file(&mac, half).exists());
}

#[test]
fn setup_push_a_token_for_one_server_is_not_offered_to_another() {
    let (first, second) = (Ntfy::open(), Ntfy::open());
    let mac = Mac::new();
    set_up(&mac, &first);
    first.next([Answer::Status(401)]);
    let other = second.origin();
    let answers = [(CHANGE, "y"), (ADDRESS, &other), (ACCESS, "")];
    assert_eq!(run(&mac, &answers), Ended::Well);
    mac.says(&["or Enter to change nothing"]);
    assert_eq!(second.connections(), 0);
    assert_eq!(push_of(&mac), json!({ "server": first.origin() }));

    // For the same one it is, and once only.
    first.next([Answer::Status(401), Answer::Status(401)]);
    let answers = [(CHANGE, "y"), (ADDRESS, ""), (ACCESS, ""), (ACCESS, "")];
    assert_eq!(run(&mac, &answers), Ended::Well);
    mac.says(&[
        "or Enter for the one that is kept already",
        "Nothing was changed.",
    ]);
}

#[test]
fn setup_push_the_token_is_only_written_with_the_backup_mark() {
    let ntfy = Ntfy::open();
    let origin = ntfy.origin();
    let mac = Mac::new();
    let mut unmark = Command::new("/usr/bin/xattr");
    unmark.args(["-d", "com.apple.metadata:com_apple_backup_excludeItem"]);
    assert!(unmark.arg(&mac.folders.state).status().unwrap().success());
    let answers = [
        (WANT, "y"),
        (ADDRESS, &origin),
        (ACCESS, TOKEN),
        (DO_IT, "y"),
    ];
    let Ended::Refused(error) = run(&mac, &answers) else {
        panic!("it was written all the same");
    };
    assert!(error.contains("the access token is not saved"), "{error}");
    assert_eq!((token_of(&mac), push_of(&mac)), (None, Json::Null));
}

#[test]
fn setup_push_what_can_not_be_used_is_replaced() {
    let ntfy = Ntfy::open();
    let origin = ntfy.origin();
    // A link in the place of the token, and a part that nobody can read. It could have a token in it.
    let mac = Mac::new();
    let elsewhere = mac.root.join("elsewhere");
    write_private(&elsewhere, "not ours");
    symlink(&elsewhere, state_file(&mac, "push-token")).unwrap();
    write_push(&mac, json!({ "server": origin, "token": OTHER_TOKEN }));
    let answers = [
        (CHANGE, "y"),
        (ADDRESS, &origin),
        (ACCESS, TOKEN),
        (DO_IT, "y"),
    ];
    assert_eq!(run(&mac, &answers), Ended::Well, "{}", mac.said());
    assert_no_token(&mac);
    assert_eq!(push_of(&mac), json!({ "server": origin }));
    assert_eq!(token_of(&mac).as_deref(), Some(TOKEN));
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "not ours");
    assert_eq!(undo(&mac, &[(DELETE, "y")]), Ended::Well, "{}", mac.said());
    mac.says(&["could not be used. It was not kept"]);
    assert_eq!((token_of(&mac), push_of(&mac)), (None, Json::Null));
}

/// The question about the token when an address from before comes back.
const BOTH: &str = "Delete the access token and set the address back all the same?";

/// The same if that address could not be used.
const UNUSABLE: &str = "Delete the address and the access token all the same?";
const NOTHING_LEFT: &str = "Done. Nothing that the setup changed is left to undo.";
const LEFT: &str = "Done, but these are left as they are:";

/// A person set this up by hand, and that server takes no token any more. The other one takes every token.
fn by_hand(old: &Ntfy, token: Option<&str>) -> Mac {
    let mac = Mac::new();
    old.always(Answer::Status(401));
    write_push(&mac, json!({ "server": old.origin() }));
    if let Some(token) = token {
        write_private(&state_file(&mac, "push-token"), token);
    }
    mac
}

/// The address and the token that are there belong together, or one is missing. And neither server ever got the
/// token for the other one. `TOKEN` is for the old one.
fn assert_apart(mac: &Mac, old: &Ntfy, new: &Ntfy, at: &str) {
    let (part, token) = (push_of(mac), token_of(mac));
    for (server, not_for_it) in [(old, OTHER_TOKEN), (new, TOKEN)] {
        let is_there = part["server"] == server.origin();
        assert!(
            !is_there || token.as_deref() != Some(not_for_it),
            "{at}: the token for the other server is there"
        );
        let got = server.requests();
        assert!(
            !got.iter().any(|r| r.head.contains(not_for_it)),
            "{at}: a server got the token for the other one"
        );
    }
}

/// Whether the record has a change of the token that is not taken back at the next start.
fn token_is_in_record(mac: &Mac) -> bool {
    let record = std::fs::read(state_file(mac, "setup.json")).unwrap_or(b"{}".into());
    let record: Json = serde_json::from_slice(&record).unwrap();
    let changes = record["changes"].as_array().cloned().unwrap_or_default();
    changes.iter().any(|change| {
        let not_made = change["progress"] == "planned" && change["before"] == "nothing";
        let not_made = not_made && token_of(mac).is_none();
        change["name"] == "access token for the ntfy server" && !not_made
    })
}

/// From the old server to the new one, from wherever an earlier run was stopped.
fn change_server(mac: &Mac, new: &Ntfy) -> Ended {
    let origin = new.origin();
    let is_new = push_of(mac)["server"] == origin;
    if is_new && token_of(mac).is_some() {
        return run(mac, &[]);
    }
    let address = if is_new { "" } else { &origin };
    let mut answers = vec![(CHANGE, "y"), (ADDRESS, address), (ACCESS, OTHER_TOKEN)];
    if token_is_in_record(mac) {
        answers.push(("all the same?", "y"));
    }
    answers.push((DO_IT, "y"));
    run(mac, &answers)
}

#[test]
fn setup_push_a_stop_while_the_server_changes_leaves_no_token_for_another_one() {
    let (old, new) = (Ntfy::open(), Ntfy::open());
    for token in [Some(TOKEN), None] {
        for stop in 1.. {
            let at = format!("stop at {stop}, {token:?}");
            let mac = by_hand(&old, token);
            mac.world.borrow_mut().stop_at = Some(stop);
            let ended = change_server(&mac, &new);
            mac.world.borrow_mut().stop_at = None;
            assert_apart(&mac, &old, &new, &at);
            assert_no_token(&mac);
            if ended != Ended::Well {
                assert_eq!(ended, Ended::Stopped, "{at}");
                // The next run tries what it finds before it asks anything.
                assert_eq!(
                    change_server(&mac, &new),
                    Ended::Well,
                    "{at}: {}",
                    mac.said()
                );
                assert_apart(&mac, &old, &new, &at);
            }
            assert_eq!(push_of(&mac), json!({ "server": new.origin() }), "{at}");
            assert_eq!(token_of(&mac).as_deref(), Some(OTHER_TOKEN), "{at}");

            // A stop between the two changes leaves a token that the record doesn't know.
            let in_record = token_is_in_record(&mac);
            let answer = if in_record { DELETE } else { BOTH };
            assert_eq!(
                undo(&mac, &[(answer, "y")]),
                Ended::Well,
                "{at}: {}",
                mac.said()
            );
            assert_eq!(push_of(&mac), json!({ "server": old.origin() }), "{at}");
            assert_eq!(token_of(&mac), None, "{at}");
            assert!(!mac.has_record(), "{at}");
            if ended == Ended::Well {
                assert!(stop > 30, "only {stop}");
                break;
            }
        }
    }
}

#[test]
fn setup_push_an_undo_never_leaves_the_old_server_with_the_new_token() {
    let (old, new) = (Ntfy::open(), Ntfy::open());
    let changed = || {
        let mac = by_hand(&old, Some(TOKEN));
        assert_eq!(change_server(&mac, &new), Ended::Well, "{}", mac.said());
        mac
    };
    // Who keeps the token keeps the address for it.
    let mac = changed();
    let before = (push_of(&mac), token_of(&mac));
    assert_eq!(undo(&mac, &[(DELETE, "n"), (BOTH, "n")]), Ended::Well);
    mac.says(&["is not for the server from before, which must not get it"]);
    assert_eq!((push_of(&mac), token_of(&mac)), before);
    assert!(mac.has_record());

    for answers in [&[(DELETE, "y")][..], &[(DELETE, "n"), (BOTH, "y")]] {
        for stop in 1.. {
            let at = format!("stop at {stop}, {answers:?}");
            let mac = changed();
            mac.world.borrow_mut().stop_at = Some(stop);
            let ended = undo(&mac, answers);
            mac.world.borrow_mut().stop_at = None;
            assert_apart(&mac, &old, &new, &at);
            if ended != Ended::Well {
                assert_eq!(ended, Ended::Stopped, "{at}");
                let left = token_of(&mac).is_some();
                let answers = if left { answers } else { &[] };
                assert_eq!(undo(&mac, answers), Ended::Well, "{at}: {}", mac.said());
                assert_apart(&mac, &old, &new, &at);
            }
            assert_eq!(push_of(&mac), json!({ "server": old.origin() }), "{at}");
            assert_eq!(token_of(&mac), None, "{at}");
            assert!(!mac.has_record(), "{at}");
            assert!(!mac.said().contains(LEFT), "{at}: {}", mac.said());
            if ended == Ended::Well {
                assert!(stop > 15, "only {stop}");
                break;
            }
        }
    }
}

/// Also if the person first keeps something that a later yes takes away.
#[test]
fn setup_push_an_undo_names_as_left_only_what_is_still_there() {
    let (old, new) = (Ntfy::open(), Ntfy::open());
    let origin = new.origin();
    let change = |mac: Mac| {
        assert_eq!(change_server(&mac, &new), Ended::Well, "{}", mac.said());
        mac
    };

    // The token goes with the address: with one that comes back, and with one that could not be used before.
    let unusable = Mac::new();
    write_push(&unusable, json!({ "server": "http://192.0.2.10" }));
    for (mac, question) in [(by_hand(&old, Some(TOKEN)), BOTH), (unusable, UNUSABLE)] {
        let mac = change(mac);
        let answers = [(DELETE, "n"), (question, "y")];
        assert_eq!(undo(&mac, &answers), Ended::Well, "{}", mac.said());
        assert_eq!(token_of(&mac), None);
        assert!(!mac.has_record(), "{question}");
        mac.says(&[NOTHING_LEFT]);
        assert!(!mac.said().contains(LEFT), "{}", mac.said());
    }

    // An older change of the same thing gets a yes: first of both, and then only of the address. In the last case
    // the token was there before the setup, so that no older change of it is asked about.
    for (was_there, last, token) in [
        (false, Some("y"), None),
        (false, Some("n"), Some(OTHER_TOKEN)),
        (true, None, Some(OTHER_TOKEN)),
    ] {
        let mac = Mac::new();
        old.next([Answer::Status(200)]);
        if was_there {
            write_private(&state_file(&mac, "push-token"), TOKEN);
            let origin = old.origin();
            let answers = [(WANT, "y"), (ADDRESS, &*origin), (ACCESS, ""), (DO_IT, "y")];
            assert_eq!(run(&mac, &answers), Ended::Well, "{}", mac.said());
        } else {
            set_up(&mac, &old);
        }
        let mac = change(mac);
        let mut answers = vec![
            (DELETE, "n"),
            (BOTH, "n"),
            ("Set it back to nothing all the same?", "y"),
        ];
        answers.extend(last.map(|last| (DELETE, last)));
        assert_eq!(undo(&mac, &answers), Ended::Well, "{}", mac.said());
        assert_eq!(
            (push_of(&mac), token_of(&mac).as_deref()),
            (Json::Null, token)
        );
        assert_eq!(mac.has_record(), token.is_some());
        let said = mac.said();
        let end = said.split_once(LEFT).map(|(_, end)| end);
        assert_eq!(end.is_some(), token.is_some(), "{said}");
        if let Some(end) = end {
            assert!(end.contains("access token for the ntfy server"), "{end}");
            assert!(!end.contains("config.json"), "{end}");
        }
    }

    // What was kept and is there is named, and asked about again.
    let mac = change(by_hand(&old, Some(TOKEN)));
    for _ in 0..2 {
        assert_eq!(undo(&mac, &[(DELETE, "n"), (BOTH, "n")]), Ended::Well);
        let said = mac.said();
        let (_, end) = said.split_once(LEFT).expect(&said);
        assert!(end.contains("access token for the ntfy server"), "{end}");
        assert!(end.contains("ntfy server for push"), "{end}");
        assert_eq!(push_of(&mac), json!({ "server": origin }));
    }
}

/// What a daemon finds that launchd starts again in the middle of an undo.
#[test]
fn setup_push_an_undo_never_starts_a_daemon_with_the_old_server_and_the_new_token() {
    let (old, new) = (Ntfy::open(), Ntfy::open());
    let (old_origin, new_origin) = (old.origin(), new.origin());
    for delete in ["y", "n"] {
        let mac = service::Mac::installed();
        let steps = || -> Vec<Box<dyn jack_pilot::setup::Step>> {
            vec![Box::new(PushServer::pretend(mac.tmutil.clone()))]
        };
        for (question, address, token) in [
            (WANT, &old_origin, TOKEN),
            (CHANGE, &new_origin, OTHER_TOKEN),
        ] {
            mac.assert_answers();
            mac.answers(&[
                (question, "y"),
                (ADDRESS, address),
                (ACCESS, token),
                ("all the same?", "y"),
                (DO_IT, "y"),
            ]);
            let ended = mac.go_with(false, steps());
            assert_eq!(ended, service::Ended::Well, "{}", mac.said());
            old.next([Answer::Status(401)]);
        }
        mac.assert_answers();

        // Each start keeps what it found.
        let copy = |n| {
            format!(
                "/bin/cp ../state/config.json config-{n}; /bin/cp ../state/push-token token-{n}; :"
            )
        };
        let copies: Vec<_> = (1..=4)
            .map(|n| (format!("bootstrap-{n}"), copy(n)))
            .collect();
        let copies: Vec<_> = copies.iter().map(|(at, line)| (&**at, &**line)).collect();
        mac.arrange(&copies);
        mac.answers(&[(DELETE, delete), ("all the same?", "y")]);
        let ended = mac.go_with(true, steps());
        assert_eq!(ended, service::Ended::Well, "{}", mac.said());
        mac.assert_answers();
        let at_start =
            |name, n| std::fs::read_to_string(mac.root.join(format!("tools/{name}-{n}"))).ok();
        // Not always the same number: a daemon that is still starting needs no stop for the next change.
        let found = (1..=4).filter_map(|n| Some((at_start("config", n)?, at_start("token", n))));
        let mut found = found.map(|(config, token)| {
            let config: Json = serde_json::from_str(&config).unwrap();
            (config["push"]["server"] == old_origin, token)
        });
        let (is_old, token) = found.next().expect("no daemon was started");
        // After a no, the address and the token go in the same stop.
        assert_eq!(is_old, delete == "n");
        assert_eq!(token, None);
        assert!(found.all(|(_, token)| token.is_none()), "{delete}");
    }
}

/// Only the person can end such a daemon. Whoever gives up at that question has what was there before.
#[test]
fn setup_push_nothing_changes_before_a_daemon_that_was_started_by_hand_has_ended() {
    let (old, new) = (Ntfy::open(), Ntfy::open());
    for undoes in [false, true] {
        for stop in 1.. {
            let mac = by_hand(&old, Some(TOKEN));
            if undoes {
                assert_eq!(change_server(&mac, &new), Ended::Well);
            }
            let before = (push_of(&mac), token_of(&mac));
            // As a daemon has it.
            let held = State::open(&mac.folders.state).unwrap();
            mac.world.borrow_mut().stop_at = Some(stop);
            let ended = if undoes {
                undo(&mac, &[(DELETE, "y")])
            } else {
                change_server(&mac, &new)
            };
            mac.world.borrow_mut().stop_at = None;
            drop(held);
            assert_eq!(ended, Ended::Stopped, "undo: {undoes}, {stop}");
            assert_eq!(
                (push_of(&mac), token_of(&mac)),
                before,
                "undo: {undoes}, {stop}"
            );
            if mac.said().contains("Press Enter when it has ended:") {
                break;
            }
        }
    }
}

#[test]
fn setup_push_a_ca_file_by_hand_stays_with_another_https_address() {
    let ntfy = Ntfy::open();
    // Nobody listens there, and the file has no certificate.
    let https = "https://127.0.0.1:1";
    for (server, usable) in [("https://192.0.2.10", true), ("http://192.0.2.10", false)] {
        let mac = Mac::new();
        let ca_file = mac.root.join("ca.pem");
        std::fs::write(&ca_file, "x").unwrap();
        write_push(&mac, json!({ "server": server, "ca_file": ca_file }));
        let answers = [
            (CHANGE, "y"),
            (ADDRESS, https),
            (ACCESS, TOKEN),
            (KEEP, "y"),
            (DO_IT, "y"),
        ];
        assert_eq!(run(&mac, &answers), Ended::Well, "{}", mac.said());
        assert_eq!(
            push_of(&mac),
            json!({ "server": https, "ca_file": ca_file })
        );
        assert_eq!(undo(&mac, &[(DELETE, "y")]), Ended::Well);
        let back = json!({ "server": server, "ca_file": ca_file });
        assert_eq!(push_of(&mac), if usable { back } else { Json::Null });
    }
    // With http there is nothing to check.
    let mac = Mac::new();
    write_push(
        &mac,
        json!({ "server": "https://192.0.2.10", "ca_file": "/nonexistent/ca.pem" }),
    );
    let origin = ntfy.origin();
    let answers = [
        (CHANGE, "y"),
        (ADDRESS, &origin),
        (ACCESS, TOKEN),
        (DO_IT, "y"),
    ];
    assert_eq!(run(&mac, &answers), Ended::Well, "{}", mac.said());
    assert_eq!(push_of(&mac), json!({ "server": origin }));
}

/// The service step changes nothing then, so nobody else would start the daemon again.
#[test]
fn setup_push_a_running_daemon_starts_again_when_only_push_changes() {
    let (ntfy, other) = (Ntfy::open(), Ntfy::open());
    let (origin, other_origin) = (ntfy.origin(), other.origin());
    let mac = service::Mac::installed();
    mac.assert_answers();
    let steps = || -> Vec<Box<dyn jack_pilot::setup::Step>> {
        let push = PushServer::pretend(mac.tmutil.clone());
        vec![Box::new(push), mac.step()]
    };
    let mut starts = mac.starts().len();
    for (question, address, token) in [
        (WANT, origin.as_str(), TOKEN),
        // Only the token.
        (CHANGE, "", OTHER_TOKEN),
        // Another server.
        (CHANGE, other_origin.as_str(), TOKEN),
    ] {
        mac.answers(&[
            (question, "y"),
            (ADDRESS, address),
            (ACCESS, token),
            ("all the same?", "y"),
            (DO_IT, "y"),
        ]);
        mac.arrange(&[(
            "bootstrap-1",
            "/bin/cp ../state/config.json ../state/push-token .",
        )]);
        assert_eq!(
            mac.go_with(false, steps()),
            service::Ended::Well,
            "{}",
            mac.said()
        );
        mac.says(&[
            "The sessions that run now end with it",
            "The daemon was started again.",
        ]);
        mac.assert_answers();
        // Once, although address and token are two changes.
        starts += 1;
        assert_eq!(mac.starts().len(), starts, "{question} {address}");
        // And not before both are there. A daemon that starts in between would give the old server the token for
        // the new one.
        let at_start = |name| std::fs::read_to_string(mac.root.join("tools").join(name)).unwrap();
        assert_eq!(at_start("push-token").trim_end(), token);
        let config: Json = serde_json::from_str(&at_start("config.json")).unwrap();
        let server = if address.is_empty() { &origin } else { address };
        assert_eq!(config["push"]["server"], server);
        ntfy.next([Answer::Status(401)]);
    }

    mac.answers(&[(DELETE, "y"), ("all the same?", "y")]);
    let push = vec![steps().remove(0)];
    assert_eq!(
        mac.go_with(true, push),
        service::Ended::Well,
        "{}",
        mac.said()
    );
    mac.assert_answers();
    assert!(mac.starts().len() > starts);
}

/// From the wizard to a push, by the real daemon.
#[tokio::test(flavor = "multi_thread")]
async fn setup_push_the_daemon_uses_what_was_saved() {
    let ntfy = Ntfy::open();
    let mut setup = Setup::new(json!([[{ "say": "Hello" }]])).await;
    let key = setup.trust(&["Phone"]).remove(0);
    assert!(Phone::control(&setup, &key).await.ready["push"].is_null());
    setup.kill_daemon();
    let mac = Mac::at(
        &setup.root,
        &setup.root.join("state"),
        &setup.root.join("alex"),
    );
    set_up(&mac, &ntfy);
    setup.start_daemon();

    let mut control = Phone::control(&setup, &key).await;
    let expected = json!({ "server": ntfy.origin(), "registered": false });
    assert_eq!(control.ready["push"], expected);
    let keys = Keys::new();
    let done = control.requests(keys.register(&ntfy.endpoint())).await;
    assert_eq!(done["result"], "push_registered", "{done}");
    let start = json!({ "op": "start_session", "project": "shop-api", "name": "login-fix" });
    let started = Phone::control(&setup, &key).await.requests(start).await;
    let id = started["session"]["session"].as_str().unwrap().to_string();
    Phone::follow_as(&setup, &key, &id)
        .await
        .says("Say hello")
        .await;
    // The first one is from the wizard.
    let pushes = ntfy.until(2);
    assert_eq!(keys.event(&pushes[1]).0["kind"], "done");
}
