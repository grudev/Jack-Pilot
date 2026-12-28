//! Requests of a real Jack that takes a private line, with the real daemon and a scripted model on this
//! machine. `tests/approvals.rs` has everything that a stand-in can show.

mod common;

use std::slice::from_ref;

use common::phone::{accepted, Phone};
use common::real_jack::{run, start_as, Model, Step};
use common::*;
use jack_pilot_proto::Identity;
use serde_json::{json, Value};

/// A daemon with the real Jack, a paired device and a session of it. `None` without such a Jack.
async fn real(steps: Vec<Step>) -> Option<(Setup, Identity, String)> {
    let mut setup = Setup::with_real_jack(&Model::new(steps)).await?;
    let key = setup.trust(&["Phone 1"]).remove(0);
    let session = start_as(&setup, &key).await;
    Some((setup, key, session))
}

async fn control(setup: &Setup, key: &Identity, op: &str, session: &str) {
    let request = json!({ "op": op, "session": session });
    let done = Phone::control(setup, key).await.requests(request).await;
    assert_ne!(done["result"], "error", "{done}");
}

/// Jack begins its numbers anew at each start. So its first request after the resume has the number of the one
/// that was open before.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts a real Jack that takes a line"]
async fn real_approvals_an_old_number_does_not_allow_a_new_command() {
    let commands = ["touch old.txt", "touch new.txt", "touch allowed.txt"];
    let script = vec![
        run(commands[0]),
        run(commands[1]),
        None,
        run(commands[2]),
        None,
    ];
    let Some((setup, key, session)) = real(script).await else {
        return;
    };
    let shop = setup.root.join("alex/shop-api");
    let mut phone = Phone::follow_as(&setup, &key, &session).await;
    phone.says("Try the first one").await;
    let old = phone.request(1).await;
    assert_eq!(old["input"]["command"], commands[0]);
    control(&setup, &key, "stop_session", &session).await;
    control(&setup, &key, "resume_session", &session).await;
    phone.says("Try the next one").await;
    let new = phone.request(2).await;
    assert_eq!(new["input"]["command"], commands[1]);
    assert_ne!(new["request_id"], old["request_id"]);

    let late = phone.decides(&old, "allow").await;
    assert_eq!(late["code"], "not_pending", "{late}");
    assert_eq!(phone.resolved(&old).await["decision"], "deny");
    let other = Phone::follow_as(&setup, &key, &session).await;
    assert_eq!(other.pending(), from_ref(&new));
    assert_eq!(phone.decides(&new, "deny").await, accepted());
    phone
        .until(1, |msg| {
            msg["type"] == "result" && msg["result"] == "Finished."
        })
        .await;
    for file in ["old.txt", "new.txt"] {
        assert!(!shop.join(file).exists(), "{file}");
    }

    // With the right one, this Jack does what was approved.
    phone.says("Try the last one").await;
    let last = phone.request(3).await;
    assert_eq!(phone.decides(&last, "allow").await, accepted());
    assert_eq!(phone.resolved(&last).await["by"], "Phone 1");
    eventually("the file of the approved command", || {
        shop.join("allowed.txt").exists().then_some(())
    });
    control(&setup, &key, "stop_session", &session).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts a real Jack that takes a line"]
async fn real_approvals_kill_9_denies_an_open_request() {
    let Some((mut setup, key, session)) = real(vec![run("touch new.txt"), None]).await else {
        return;
    };
    let mut phone = Phone::follow_as(&setup, &key, &session).await;
    phone.says("Try it").await;
    let request = phone.request(1).await;
    let jack = setup.real_jack(&session);
    let since = started(jack);
    assert!(since.is_some());

    setup.kill_daemon();
    // It ends by itself: no daemon runs that could end it.
    eventually("the end of Jack", || (started(jack) != since).then_some(()));
    let file = setup.root.join("alex/shop-api/new.txt");
    assert!(!file.exists());

    setup.start_daemon();
    let mut phone = Phone::follow_as(&setup, &key, &session).await;
    assert_eq!(phone.pending(), [Value::Null; 0]);
    let end = phone.resolved(&request).await;
    assert_eq!(
        (&end["decision"], &end["by"]),
        (&json!("deny"), &json!("@daemon"))
    );
    let late = phone.decides(&request, "allow").await;
    assert_eq!(late["code"], "not_pending", "{late}");
    assert!(!file.exists());
}
