//! Events that also go through the owner's ntfy server: the real daemon with a stand-in for Jack, real
//! connections and a pretend ntfy.
//!
//! That something is not sent is shown by the next event that is: pushes to one device come in their order.

mod common;

use std::fs::Permissions;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::ntfy::{Answer, Keys, Ntfy, Request, TOKEN};
use common::phone::{accepted, Phone};
use common::*;
use jack_pilot::devices::Device;
use jack_pilot::state::State;
use jack_pilot_proto::Identity;
use serde_json::{json, Value};

const PHONES: [&str; 2] = ["Phone 1", "Phone 2"];

fn state_file(setup: &Setup, name: &str) -> PathBuf {
    setup.root.join("state").join(name)
}

fn read(setup: &Setup, name: &str) -> String {
    std::fs::read_to_string(state_file(setup, name)).unwrap()
}

/// `Null` takes the part away. It counts for the next daemon.
fn configure(setup: &Setup, push: Value) {
    let mut config: Value = serde_json::from_str(&read(setup, "config.json")).unwrap();
    config.as_object_mut().unwrap().remove("push");
    if !push.is_null() {
        config["push"] = push;
    }
    std::fs::write(state_file(setup, "config.json"), config.to_string()).unwrap();
}

fn write_token(setup: &Setup, token: &str) {
    let file = state_file(setup, "push-token");
    std::fs::write(&file, token).unwrap();
    std::fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
}

/// A daemon with this script and this push server, and two paired devices.
async fn paired(script: Value, server: &str) -> (Setup, Vec<Identity>) {
    let mut setup = Setup::new(script).await;
    configure(&setup, json!({ "server": server }));
    // As an editor leaves it.
    write_token(&setup, &format!("{TOKEN}\n"));
    let keys = setup.trust(&PHONES);
    (setup, keys)
}

async fn begin(setup: &Setup, key: &Identity, name: &str) -> (String, Phone) {
    let start = json!({ "op": "start_session", "project": "shop-api", "name": name });
    let started = Phone::control(setup, key).await.requests(start).await;
    let id = started["session"]["session"].as_str();
    let id = id.unwrap_or_else(|| panic!("{started}")).to_string();
    let phone = Phone::follow_as(setup, key, &id).await;
    (id, phone)
}

/// The device gives this address. Returns the keys that read what is sent there.
async fn register(setup: &Setup, key: &Identity, endpoint: &str) -> Keys {
    let keys = Keys::new();
    let mut control = Phone::control(setup, key).await;
    let done = control.requests(keys.register(endpoint)).await;
    assert_eq!(done, json!({ "id": 1, "result": "push_registered" }));
    keys
}

/// What a new connection of this device hears about push.
async fn push_in_ready(setup: &Setup, key: &Identity) -> Value {
    Phone::control(setup, key).await.ready["push"].clone()
}

async fn until_registered_is(setup: &Setup, key: &Identity, registered: bool) {
    // Each look is a new connection, and the daemon needs only a moment.
    for _ in 0..1000 {
        if push_in_ready(setup, key).await["registered"] == registered {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("registered is never {registered}");
}

/// Pushes for this address.
fn to(endpoint: &str, pushes: &[Request]) -> usize {
    let is_it = |push: &&Request| endpoint.contains(push.topic());
    pushes.iter().filter(is_it).count()
}

fn turns(count: usize) -> Value {
    json!(vec![json!([{ "say": "Hello" }]); count])
}

#[tokio::test(flavor = "multi_thread")]
async fn push_sends_all_three_kinds_with_the_id_of_the_event() {
    let gap = json!({ "subtype": "evidence_gap", "is_error": true, "result": "It works" });
    let script = json!({
        "first": [
            [{ "say": "Hello" }],
            [{ "result": gap }],
            [{ "ask": "touch a.txt" }],
            [{ "say": "Working" }, { "wait": "never" }],
        ],
        "resumed": turns(2),
    });
    let ntfy = Ntfy::open();
    let (mut setup, keys) = paired(script, &ntfy.origin()).await;
    let phone_keys = register(&setup, &keys[1], &ntfy.endpoint()).await;
    // The device is connected all the time, and gets the pushes too.
    let mut news = Phone::control(&setup, &keys[1]).await;
    let (_, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    let mut sent = Vec::new();

    for (prompt, kind) in [("Say hello", "done"), ("Prove it", "problem")] {
        phone.says(prompt).await;
        let event = news.attention().await;
        assert_eq!(event["kind"], kind);
        sent.push(event);
    }
    phone.says("Make a file").await;
    sent.push(news.attention().await);
    assert_eq!(sent[2]["kind"], "question");
    ntfy.until(3);
    let request = phone.request(1).await;
    assert_eq!(phone.decides(&request, "allow").await, accepted());
    // That it is handled comes only over the connection.
    assert_eq!(news.attention().await["handled"], true);
    sent.push(news.attention().await);
    ntfy.until(4);

    // The next daemon finds a turn that was lost. It sends that, and nothing from before.
    phone.says("Work").await;
    phone.until_said("Working").await;
    setup.start_daemon();
    let last = sent[3]["id"].as_u64();
    let mut news = Phone::control_after(&setup, &keys[1], last).await;
    sent.push(news.attention().await);
    assert_eq!(sent[4]["kind"], "problem");

    let pushes = ntfy.until(sent.len());
    let got: Vec<_> = pushes.iter().map(|p| phone_keys.event(p).0).collect();
    assert_eq!(got, sent);
    for push in &pushes {
        let token = format!("\r\nauthorization: Bearer {TOKEN}\r\n");
        assert!(push.head.contains(&token), "{}", push.head);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn push_a_foreign_address_is_refused_and_not_stored() {
    let (ntfy, evil) = (Ntfy::open(), Ntfy::open());
    let (setup, keys) = paired(turns(1), &ntfy.origin()).await;
    let (topic, port) = (common::ntfy::new_topic(), ntfy.port);
    let phone_keys = Keys::new();
    let mut control = Phone::control(&setup, &keys[1]).await;
    let expected = json!({ "server": ntfy.origin(), "registered": false });
    assert_eq!(control.ready["push"], expected);

    let good = ntfy.endpoint();
    // With no address stored, and then beside one that has to stay.
    for registered in [false, true] {
        let before = read(&setup, "devices.json");
        assert_eq!(before.contains("\"push\""), registered);
        for foreign in [
            evil.endpoint(),
            format!("http://localhost:{port}/{topic}?up=1"),
            format!("https://127.0.0.1:{port}/{topic}?up=1"),
            format!(
                "http://127.0.0.1:{port}@127.0.0.1:{}/{topic}?up=1",
                evil.port
            ),
            format!("http://127.0.0.1:{port}/{topic}"),
            format!("http://127.0.0.1:{port}/another?up=1"),
            format!("http://127.0.0.1:{port}/{topic}/json?up=1"),
            String::new(),
        ] {
            let reply = control.requests(phone_keys.register(&foreign)).await;
            assert_eq!(reply["result"], "error", "{foreign}: {reply}");
            assert_eq!(reply["code"], "bad_endpoint", "{foreign}: {reply}");
            let said = reply["message"].as_str().unwrap();
            assert!(
                !said.contains(&topic) && !said.contains("127.0.0.1"),
                "{said}"
            );
        }
        // Keys that nobody can encrypt for: too short, and not on the curve.
        let not_on_the_curve = format!("B{}", "A".repeat(86));
        for (field, bad) in [
            ("public_key", json!("BAAA")),
            ("public_key", json!(not_on_the_curve)),
            ("auth_secret", json!("AAAA")),
            ("auth_secret", Value::Null),
        ] {
            let mut request = phone_keys.register(&good);
            request[field] = bad;
            let reply = control.requests(request).await;
            assert_eq!(reply["code"], "bad_frame", "{field}: {reply}");
        }
        assert_eq!(read(&setup, "devices.json"), before);
        let push = push_in_ready(&setup, &keys[1]).await;
        assert_eq!(push["registered"], registered);
        if !registered {
            let done = control.requests(phone_keys.register(&good)).await;
            assert_eq!(done["result"], "push_registered", "{done}");
        }
    }

    let (_, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    phone.says("Say hello").await;
    let pushes = ntfy.until(1);
    assert_eq!((to(&good, &pushes), pushes.len()), (1, 1));
    assert_eq!(evil.connections(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn push_posts_only_to_the_configured_server() {
    let (ntfy, evil) = (Ntfy::open(), Ntfy::open());
    let (mut setup, keys) = paired(turns(3), &ntfy.origin()).await;
    let (first, second) = (ntfy.endpoint(), ntfy.endpoint());
    register(&setup, &keys[0], &first).await;
    let phone_keys = register(&setup, &keys[1], &second).await;

    // An address on another server gets into the file, whatever way. Or the setting has changed.
    setup.kill_daemon();
    let foreign = first.replace(&ntfy.origin(), &evil.origin());
    let devices = read(&setup, "devices.json");
    assert!(devices.contains(&first));
    let devices = devices.replace(&first, &foreign);
    std::fs::write(state_file(&setup, "devices.json"), devices).unwrap();
    setup.start_daemon();
    assert_eq!(push_in_ready(&setup, &keys[0]).await["registered"], false);
    assert_eq!(push_in_ready(&setup, &keys[1]).await["registered"], true);

    // And our server sends the daemon elsewhere.
    let moved = format!(
        "HTTP/1.1 307 x\r\nLocation: {}\r\nContent-Length: 0\r\n\r\n",
        evil.endpoint()
    );
    ntfy.next([Answer::Raw(moved)]);
    let (_, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    let mut news = Phone::control(&setup, &keys[1]).await;
    for turn in 1..=3 {
        phone.says("Say hello").await;
        let event = news.attention().await;
        let pushes = ntfy.until(turn);
        assert_eq!((pushes.len(), to(&second, &pushes)), (turn, turn));
        assert_eq!(phone_keys.event(&pushes[turn - 1]).0, event);
    }
    assert_eq!(evil.connections(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn push_a_dead_subscription_is_forgotten_and_507_is_not_dead() {
    let ntfy = Ntfy::open();
    let (setup, keys) = paired(turns(6), &ntfy.origin()).await;
    let (_, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    let mut news = Phone::control(&setup, &keys[1]).await;
    let mut sent = 0;

    // Nobody has subscribed lately. The same event comes again, and the address stays.
    let mut endpoint = ntfy.endpoint();
    let phone_keys = register(&setup, &keys[1], &endpoint).await;
    ntfy.next([Answer::Status(507)]);
    phone.says("Say hello").await;
    let event = news.attention().await;
    let pushes = ntfy.until(2);
    for push in &pushes {
        assert_eq!(phone_keys.event(push).0, event);
    }
    sent += 2;
    assert_eq!(push_in_ready(&setup, &keys[1]).await["registered"], true);

    for dead in [404, 410] {
        ntfy.next([Answer::Status(dead)]);
        phone.says("Say hello").await;
        news.attention().await;
        sent += 1;
        ntfy.until(sent);
        until_registered_is(&setup, &keys[1], false).await;
        // The file follows a moment later.
        eventually("forgotten in the file", || {
            (!read(&setup, "devices.json").contains(&endpoint)).then_some(())
        });
        // This one goes nowhere.
        phone.says("Say hello").await;
        news.attention().await;

        endpoint = ntfy.endpoint();
        let phone_keys = register(&setup, &keys[1], &endpoint).await;
        assert_eq!(push_in_ready(&setup, &keys[1]).await["registered"], true);
        if dead == 410 {
            phone.says("Say hello").await;
            let event = news.attention().await;
            sent += 1;
            let pushes = ntfy.until(sent);
            assert_eq!(pushes.len(), sent);
            assert_eq!(phone_keys.event(&pushes[sent - 1]).0, event);
        }
    }
    assert!(setup.daemon_log().contains("subscription of Phone 2"));
}

const TURNS: u32 = 3;
/// For one turn. The daemon gives up on a request after 10 seconds, so a turn that waited for a single one would need
/// more than this. On a quiet Mac it needs a tenth of a second.
const TOO_LONG: Duration = Duration::from_secs(9);

/// Several turns with a question each, while no push gets through.
async fn turns_go_on(server: String, ntfy: Option<Ntfy>) {
    let ask = json!([{ "ask": "touch a.txt" }]);
    let (setup, keys) = paired(json!(vec![ask; TURNS as usize]), &server).await;
    let endpoint = format!("{server}/{}?up=1", common::ntfy::new_topic());
    register(&setup, &keys[1], &endpoint).await;
    let mut news = Phone::control(&setup, &keys[1]).await;
    let (_, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    for turn in 1..=TURNS as usize {
        let began = Instant::now();
        phone.says("Make a file").await;
        assert_eq!(news.attention().await["kind"], "question");
        if let Some(ntfy) = &ntfy {
            // From here on, one is always on its way or waits for its next try.
            ntfy.until(1);
        }
        let request = phone.request(turn).await;
        assert_eq!(phone.decides(&request, "allow").await, accepted());
        assert_eq!(news.attention().await["handled"], true);
        assert_eq!(news.attention().await["kind"], "done");
        phone.until_turns(turn).await;
        let took = began.elapsed();
        assert!(took < TOO_LONG, "turn {turn}: {took:?}");
    }
    // Neither do requests of the device itself, on the connection that it has.
    let again = Keys::new().register(&endpoint);
    let done = news.requests(again).await;
    assert_eq!(done["result"], "push_registered", "{done}");
    if let Some(ntfy) = ntfy {
        assert_eq!(ntfy.most_open(), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn push_a_stopped_slow_or_silly_server_does_not_delay_a_turn() {
    // Nobody listens here, and nobody else gets the port.
    let stopped = tokio::net::TcpSocket::new_v4().unwrap();
    stopped.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = stopped.local_addr().unwrap();
    let mut servers = vec![(format!("http://{addr}"), None)];
    let endless = format!("HTTP/1.1 200 OK\r\nX: {}", "x".repeat(100_000));
    for answer in [
        Answer::Held(200),
        Answer::Drip,
        Answer::Raw("hello\r\n\r\n".into()),
        Answer::Raw(endless),
        Answer::Raw(String::new()),
    ] {
        let ntfy = Ntfy::open();
        ntfy.always(answer);
        servers.push((ntfy.origin(), Some(ntfy)));
    }
    // Two daemons at a time.
    for two in servers.chunks_mut(2) {
        let run = |(server, ntfy): &mut (String, Option<Ntfy>)| {
            tokio::spawn(turns_go_on(std::mem::take(server), ntfy.take()))
        };
        let runs: Vec<_> = two.iter_mut().map(run).collect();
        for run in runs {
            run.await.unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn push_the_body_shows_neither_name_nor_kind() {
    let failed = json!({ "subtype": "error", "is_error": true, "result": "secret-error" });
    let script = json!([
        [{ "say": "secret-answer" }],
        [{ "result": failed }],
        [{ "ask": "touch secret-file.txt" }],
    ]);
    let ntfy = Ntfy::open();
    let (setup, keys) = paired(script, &ntfy.origin()).await;
    let phone_keys = register(&setup, &keys[1], &ntfy.endpoint()).await;
    // Of very different length.
    let names = ["login-fix".to_string(), "ü".repeat(32)];
    let mut sessions = Vec::new();
    for (n, name) in names.iter().enumerate() {
        let (session, mut phone) = begin(&setup, &keys[0], name).await;
        for (turn, prompt) in (1..).zip(["secret-prompt", "secret-again", "secret-ask"]) {
            phone.says(prompt).await;
            ntfy.until(3 * n + turn);
        }
        sessions.push(session);
    }

    let pushes = ntfy.requests();
    let mut kinds = Vec::new();
    for push in &pushes {
        let raw = [push.head.as_bytes(), &push.body].concat();
        let raw = String::from_utf8_lossy(&raw).to_lowercase();
        let ids = sessions.iter().map(String::as_str);
        let names = names.iter().map(String::as_str);
        let words = [
            "done",
            "problem",
            "question",
            "attention",
            "secret",
            "shop-api",
        ];
        for word in ids.chain(names).chain(words) {
            assert!(!raw.contains(word), "{word} in {}", push.head);
        }
        // Nor does the length tell anything.
        assert_eq!(push.body.len(), pushes[0].body.len());
        let (event, length) = phone_keys.event(push);
        assert_eq!(length, 1024);
        assert_eq!(event.as_object().unwrap().len(), 8, "{event}");
        assert!(!event.to_string().contains("secret"), "{event}");
        kinds.push(event["kind"].as_str().unwrap().to_string());
    }
    assert_eq!(kinds, ["done", "problem", "question"].repeat(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn push_secrets_are_in_no_log_error_list_or_answer() {
    let ntfy = Ntfy::open();
    let (setup, keys) = paired(turns(5), &ntfy.origin()).await;
    let endpoint = ntfy.endpoint();
    let phone_keys = register(&setup, &keys[1], &endpoint).await;
    let topic = endpoint
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches("?up=1");
    let mut shown = Vec::new();
    let secrets = [
        TOKEN,
        topic,
        &phone_keys.public,
        &phone_keys.auth,
        "invented0token",
    ];
    // They are where they belong.
    let devices = read(&setup, "devices.json");
    for secret in &secrets[1..4] {
        assert!(devices.contains(secret));
    }

    let mut control = Phone::control(&setup, &keys[1]).await;
    shown.push(control.ready.to_string());
    for request in [
        json!({ "op": "list_devices" }),
        phone_keys.register(&format!("{endpoint}&x=1")),
        phone_keys.register(&endpoint.replace("http:", "https:")),
        json!({ "op": "register_push", "endpoint": endpoint, "public_key": phone_keys.public }),
        json!({ "op": "register_push", "endpoint": endpoint, "public_key": phone_keys.auth,
            "auth_secret": phone_keys.public }),
        phone_keys.register(&endpoint),
        json!({ "op": "list_audit" }),
    ] {
        shown.push(control.requests(request).await.to_string());
    }

    // Everything that the log says something about. The server repeats what it got.
    let repeats = format!("HTTP/1.1 403 {TOKEN}\r\nX: {topic}\r\nContent-Length: 0\r\n\r\n");
    let moved =
        format!("HTTP/1.1 302 {TOKEN}\r\nLocation: {endpoint}\r\nContent-Length: 0\r\n\r\n");
    ntfy.next([
        Answer::Raw(repeats),
        Answer::Raw(moved),
        Answer::Raw(format!("{TOKEN} {topic}\r\n\r\n")),
        Answer::Status(200),
        Answer::Status(404),
    ]);
    let (_, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    for pushes in [1, 2, 4, 5] {
        phone.says("Say hello").await;
        ntfy.until(pushes);
    }
    let of_phone = "Phone 2";
    for said in [
        format!("was not pushed to {of_phone}: the ntfy server refused the access token"),
        format!("was not pushed to {of_phone}: the ntfy server answered with a redirect (302)"),
        format!("are pushed to {of_phone} again"),
        format!("the subscription of {of_phone}"),
    ] {
        eventually(&said, || setup.daemon_log().contains(&said).then_some(()));
    }

    let log = setup.daemon_log();
    // The address is no secret for the device, but it doesn't belong into the log.
    assert!(!log.contains(&format!(":{}", ntfy.port)), "{log}");
    assert!(!log.contains(&keys[1].fingerprint.to_string()), "{log}");
    shown.push(log);
    for file in ["audit.log", "events.json", "config.json"] {
        shown.push(read(&setup, file));
    }
    // One that is stored again, for the commands at the Mac.
    register(&setup, &keys[1], &endpoint).await;
    for (command, args) in [
        ("devices", &[][..]),
        ("doctor", &[]),
        ("doctor", &["--json"]),
    ] {
        let out = setup.daemon_command(command, args).output().unwrap();
        assert!(out.status.success(), "{command}");
        let text = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert!(!text.is_empty(), "{command}");
        shown.push(text);
    }
    for text in shown {
        for secret in secrets {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn push_token_file_is_private_and_no_symlink() {
    let ntfy = Ntfy::open();
    let (mut setup, keys) = paired(turns(0), &ntfy.origin()).await;
    let token = state_file(&setup, "push-token");
    let elsewhere = setup.root.join("elsewhere");
    let mode = |mode| std::fs::set_permissions(&token, Permissions::from_mode(mode)).unwrap();
    let is_on = json!({ "server": ntfy.origin(), "registered": false });
    assert_eq!(push_in_ready(&setup, &keys[0]).await, is_on);

    for (case, why) in [
        ("open to others", "is open to others (mode 644)"),
        ("a symlink", "is a symlink"),
        ("a second name", "has 2 hard links"),
        ("a folder", "is not a regular file"),
        ("not text", "cannot read"),
        ("nothing", "there is no"),
        ("empty", "token is empty"),
    ] {
        write_token(&setup, TOKEN);
        match case {
            "open to others" => mode(0o644),
            "a symlink" => {
                std::fs::rename(&token, &elsewhere).unwrap();
                symlink(&elsewhere, &token).unwrap();
            }
            "a second name" => std::fs::hard_link(&token, &elsewhere).unwrap(),
            "a folder" => {
                std::fs::remove_file(&token).unwrap();
                std::fs::create_dir(&token).unwrap();
                mode(0o700);
            }
            "not text" => std::fs::write(&token, [TOKEN.as_bytes(), &[0xff]].concat()).unwrap(),
            "nothing" => std::fs::remove_file(&token).unwrap(),
            _ => write_token(&setup, "\n"),
        }
        setup.start_daemon();
        assert_eq!(push_in_ready(&setup, &keys[0]).await, Value::Null, "{case}");
        let log = setup.daemon_log();
        let line = log.lines().find(|line| line.starts_with("push is off: "));
        let line = line.unwrap_or_else(|| panic!("{case}: {log}"));
        assert!(line.contains(why), "{case}: {line}");
        assert!(!log.contains(TOKEN), "{case}: {log}");
        let _ = std::fs::remove_dir(&token);
        for file in [&token, &elsewhere] {
            let _ = std::fs::remove_file(file);
        }
    }
    write_token(&setup, TOKEN);
    setup.start_daemon();
    assert_eq!(push_in_ready(&setup, &keys[0]).await, is_on);
}

#[tokio::test(flavor = "multi_thread")]
async fn push_without_a_server_nothing_is_sent_or_asked() {
    let ntfy = Ntfy::open();
    let (mut setup, keys) = paired(turns(1), &ntfy.origin()).await;
    // It was there once, and the device keeps what it gave.
    let endpoint = ntfy.endpoint();
    register(&setup, &keys[1], &endpoint).await;

    let bad_ca = json!({ "server": "https://198.51.100.7", "ca_file": "/nonexistent/ca.pem" });
    for (push, why) in [
        (Value::Null, None),
        (json!(5), Some("needs a `server`")),
        (json!({}), Some("needs a `server`")),
        (
            json!({ "server": ntfy.origin(), "token": TOKEN }),
            Some("needs a `server`"),
        ),
        (
            json!({ "server": "198.51.100.7" }),
            Some("is not a full URL"),
        ),
        (
            json!({ "server": "http://198.51.100.7" }),
            Some("in the clear"),
        ),
        (
            json!({ "server": "https://198.51.100.7", "ca_file": "ca.pem" }),
            Some("not an absolute path"),
        ),
        (bad_ca, Some("could not read the CA file")),
    ] {
        configure(&setup, push.clone());
        setup.start_daemon();
        let mut control = Phone::control(&setup, &keys[1]).await;
        // Exactly what it was before there was push.
        assert_eq!(control.ready, json!({ "type": "ready", "proto": 1 }));
        for request in [
            Keys::new().register(&endpoint),
            json!({ "op": "unregister_push" }),
        ] {
            let reply = control.requests(request).await;
            assert_eq!(reply["code"], "not_running", "{push}: {reply}");
        }
        let (_, mut phone) = begin(&setup, &keys[0], "login-fix").await;
        phone.says("Say hello").await;
        assert_eq!(control.attention().await["kind"], "done");

        let log = setup.daemon_log();
        let line = log.lines().find(|line| line.contains("push"));
        match (line, why) {
            (None, None) => {}
            (Some(line), Some(why)) => assert!(line.contains(why), "{push}: {line}"),
            _ => panic!("{push}: {log}"),
        }
        for secret in [TOKEN, "198.51.100.7", &ntfy.origin()] {
            assert!(!log.contains(secret), "{push}: {log}");
        }
    }
    assert_eq!(ntfy.connections(), 0);

    // With the setting, all of it works again.
    configure(&setup, json!({ "server": ntfy.origin() }));
    setup.start_daemon();
    assert_eq!(push_in_ready(&setup, &keys[1]).await["registered"], true);
    let (_, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    phone.says("Say hello").await;
    assert_eq!(to(&endpoint, &ntfy.until(1)), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn push_a_revoked_device_has_no_address_any_more() {
    let ntfy = Ntfy::open();
    let (mut setup, keys) = paired(turns(2), &ntfy.origin()).await;
    let (stays, goes) = (ntfy.endpoint(), ntfy.endpoint());
    register(&setup, &keys[1], &goes).await;
    let (_, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    ntfy.next([Answer::Held(200)]);
    phone.says("Say hello").await;
    ntfy.until(1);
    register(&setup, &keys[0], &stays).await;
    assert!(read(&setup, "devices.json").contains(&goes));

    let revoke = json!({ "op": "revoke_device", "fingerprint": keys[1].fingerprint.to_string() });
    let done = Phone::control(&setup, &keys[0])
        .await
        .requests(revoke)
        .await;
    assert_eq!(done["result"], "revoked", "{done}");
    let devices = read(&setup, "devices.json");
    assert!(devices.contains(&stays) && !devices.contains(&goes));
    ntfy.release();
    phone.says("Say hello").await;
    let pushes = ntfy.until(2);
    assert_eq!((to(&stays, &pushes), to(&goes, &pushes)), (1, 1));

    // The same key, paired again, begins with nothing.
    setup.kill_daemon();
    let state = State::open(&setup.root.join("state")).unwrap();
    let again = Device::new(keys[1].fingerprint, PHONES[1].into(), "alex".into());
    state.devices().add(again).unwrap();
    drop(state);
    setup.start_daemon();
    assert_eq!(push_in_ready(&setup, &keys[1]).await["registered"], false);
    assert_eq!(push_in_ready(&setup, &keys[0]).await["registered"], true);
    let (_, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    phone.says("Say hello").await;
    let pushes = ntfy.until(3);
    assert_eq!((to(&stays, &pushes), to(&goes, &pushes)), (2, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn push_an_old_devices_file_is_read() {
    let ntfy = Ntfy::open();
    let (mut setup, keys) = paired(turns(1), &ntfy.origin()).await;
    setup.kill_daemon();
    // As the daemon wrote it before there was push.
    let old = json!({
        "version": 1,
        "devices": [{
            "fingerprint": keys[1].fingerprint.to_string(),
            "name": PHONES[1],
            "paired_at": 1_700_000_000_000_u64,
            "paired_by": "alex",
            "last_seen": null,
        }],
    });
    std::fs::write(state_file(&setup, "devices.json"), old.to_string()).unwrap();
    // A `config.json` without the part is written without it too.
    configure(&setup, Value::Null);
    let mut state = State::open(&setup.root.join("state")).unwrap();
    let mut config = state.config().clone();
    config.keep_logs_days += 1;
    state.set_config(config).unwrap();
    drop(state);
    assert!(!read(&setup, "config.json").contains("\"push\""));
    configure(&setup, json!({ "server": ntfy.origin() }));

    setup.start_daemon();
    assert_eq!(push_in_ready(&setup, &keys[1]).await["registered"], false);
    let endpoint = ntfy.endpoint();
    register(&setup, &keys[1], &endpoint).await;
    setup.start_daemon();
    let mut control = Phone::control(&setup, &keys[1]).await;
    assert_eq!(control.ready["push"]["registered"], true);

    // Without an address the file is as it was, and unregistering twice does no harm.
    for id in 1..=2 {
        let done = control.requests(json!({ "op": "unregister_push" })).await;
        assert_eq!(done, json!({ "id": id, "result": "push_unregistered" }));
    }
    let stored: Value = serde_json::from_str(&read(&setup, "devices.json")).unwrap();
    let fields: Vec<_> = stored["devices"][0].as_object().unwrap().keys().collect();
    let before: Vec<_> = old["devices"][0].as_object().unwrap().keys().collect();
    assert_eq!(fields, before);
    assert_eq!(push_in_ready(&setup, &keys[1]).await["registered"], false);
}
