//! Every file in `fixtures/` against the value it stands for. The values are written out here, because
//! a file that lost an optional field would still survive a plain round trip.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::path::PathBuf;

use jack_pilot_proto::wire::{
    attention_kind, drop_reason, dropped_type, error_code, resolved_by, AgentFrame, Attention,
    AuditDevice, AuditEntry, AuditSession, ClientFrame, ControlEvent, ControlHello, ControlLink,
    ControlMessage, ControlOp, ControlReply, ControlRequest, ControlResult, Decision, DeviceInfo,
    Incoming, PairReply, PairRequest, PendingRequest, PermissionRequest, PilotMessage, PushInfo,
    PushSubscription, Question, QuestionOption, QuestionRequest, SessionInfo, Tagged,
};
use jack_pilot_proto::{Fingerprint, PairingCode, PROTO};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use Incoming::{Known, Unknown};

type Samples<T> = Vec<(&'static str, T)>;

/// The byte that begins an uncompressed point, and then one byte again and again. It is on no curve.
const PUSH_KEY: &str =
    "BAUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQU";

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn read(file: &str) -> String {
    std::fs::read_to_string(dir().join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

/// The file decodes to the value, and the value encodes to exactly the JSON in the file.
fn check<T>(file: &str, expected: &T)
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    let text = read(file);
    let decoded: T = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{file}: {e}"));
    assert_eq!(&decoded, expected, "{file} decodes to another value");
    let json: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        serde_json::to_value(expected).unwrap(),
        json,
        "the value for {file} encodes to other JSON"
    );
}

/// The files that were checked, to find those that no table names.
#[derive(Default)]
struct Checked(BTreeSet<String>);

impl Checked {
    fn add(&mut self, file: &str) {
        assert!(self.0.insert(file.into()), "{file} is listed twice");
    }

    fn all<T>(&mut self, samples: Samples<T>)
    where
        T: Serialize + DeserializeOwned + PartialEq + Debug,
    {
        for (file, expected) in &samples {
            check(file, expected);
            self.add(file);
        }
    }
}

fn unknown<T>(raw: Value) -> Incoming<T> {
    Unknown(raw.as_object().unwrap().clone())
}

fn session() -> SessionInfo {
    SessionInfo {
        session: "s-0001".into(),
        name: "login-fix".into(),
        project: "shop-api".into(),
        started_at: 1_700_000_000_000,
        running: true,
        seq: 42,
    }
}

fn devices() -> Vec<DeviceInfo> {
    vec![
        DeviceInfo {
            fingerprint: Fingerprint([3; 32]),
            name: "My Android".into(),
            paired_at: 1_700_000_000_000,
            last_seen: Some(1_700_000_360_000),
            connected: true,
            this_device: true,
        },
        DeviceInfo {
            fingerprint: Fingerprint([4; 32]),
            name: "My tablet".into(),
            paired_at: 1_700_000_120_000,
            last_seen: None,
            connected: false,
            this_device: false,
        },
    ]
}

/// An entry with only what every one has.
fn entry(id: u64, ts: u64, action: &str) -> AuditEntry {
    AuditEntry {
        id,
        ts,
        action: action.into(),
        by: None,
        session: None,
        device: None,
        text: None,
        new_name: None,
        reason: None,
        count: None,
        last: None,
    }
}

/// One entry for each set of fields.
fn audit_entries() -> Vec<AuditEntry> {
    let device = |name: &str, key| AuditDevice {
        name: Some(name.into()),
        fingerprint: Fingerprint([key; 32]),
    };
    let by = |mut entry: AuditEntry| {
        entry.by = Some(device("My Android", 3));
        entry
    };
    let session = |mut entry: AuditEntry| {
        entry.session = Some(AuditSession {
            id: "s-0001".into(),
            name: "login-fix".into(),
        });
        entry
    };
    vec![
        AuditEntry {
            text: Some("Fix the login test.\nThen run it.".into()),
            ..session(by(entry(1800, 1_700_000_500_000, "prompt")))
        },
        AuditEntry {
            new_name: Some("login".into()),
            ..session(by(entry(1500, 1_700_000_400_000, "renamed")))
        },
        AuditEntry {
            device: Some(device("My tablet", 4)),
            ..by(entry(1200, 1_700_000_300_000, "revoked"))
        },
        AuditEntry {
            by: Some(AuditDevice {
                name: None,
                fingerprint: Fingerprint([9; 32]),
            }),
            reason: Some("The code has expired.".into()),
            ..entry(900, 1_700_000_200_000, "pairing_refused")
        },
        AuditEntry {
            count: Some(12),
            last: Some(Fingerprint([9; 32]).short()),
            ..entry(600, 1_700_000_100_000, "refused_keys_left_out")
        },
        session(by(entry(450, 1_700_000_050_000, "from_the_future"))),
        entry(300, 0, "unreadable"),
    ]
}

fn pair_requests() -> Samples<PairRequest> {
    vec![(
        "pair_request.json",
        PairRequest {
            proto: PROTO,
            secret: "AgICAgICAgICAgICAgICAg".into(),
            device_name: "My Android".into(),
        },
    )]
}

fn pair_replies() -> Samples<Incoming<PairReply>> {
    vec![
        ("pair_reply.confirming.json", Known(PairReply::Confirming)),
        (
            "pair_reply.paired.json",
            Known(PairReply::Paired {
                daemon_name: "My Mac".into(),
            }),
        ),
        (
            "pair_reply.refused.json",
            Known(PairReply::Refused {
                reason: "The code has expired.".into(),
            }),
        ),
        (
            "pair_reply.unknown.json",
            unknown(json!({"type": "from_the_future", "detail": "example"})),
        ),
    ]
}

fn control_hellos() -> Samples<ControlHello> {
    let hello = |last_event| ControlHello::Hello {
        proto: PROTO,
        client: "My Android".into(),
        last_event,
    };
    vec![
        ("control_hello.hello.json", hello(None)),
        (
            "control_hello.hello.last_event.json",
            hello(Some(1_700_000_000_041)),
        ),
    ]
}

fn control_requests() -> Samples<Incoming<ControlRequest>> {
    let request = |id, op| Known(ControlRequest { id, op });
    vec![
        (
            "control_request.list_projects.json",
            request(1, ControlOp::ListProjects),
        ),
        (
            "control_request.list_sessions.json",
            request(2, ControlOp::ListSessions),
        ),
        (
            "control_request.start_session.json",
            request(
                3,
                ControlOp::StartSession {
                    project: "shop-api".into(),
                    name: Some("login-fix".into()),
                },
            ),
        ),
        (
            "control_request.start_session.no_name.json",
            request(
                4,
                ControlOp::StartSession {
                    project: "shop-api".into(),
                    name: None,
                },
            ),
        ),
        (
            "control_request.rename_session.json",
            request(
                5,
                ControlOp::RenameSession {
                    session: "s-0001".into(),
                    name: "login-fix".into(),
                },
            ),
        ),
        (
            "control_request.stop_session.json",
            request(
                6,
                ControlOp::StopSession {
                    session: "s-0001".into(),
                },
            ),
        ),
        (
            "control_request.resume_session.json",
            request(
                7,
                ControlOp::ResumeSession {
                    session: "s-0001".into(),
                },
            ),
        ),
        (
            "control_request.list_devices.json",
            request(10, ControlOp::ListDevices),
        ),
        (
            "control_request.revoke_device.json",
            request(
                11,
                ControlOp::RevokeDevice {
                    fingerprint: Fingerprint([4; 32]),
                },
            ),
        ),
        (
            "control_request.list_audit.json",
            request(
                13,
                ControlOp::ListAudit {
                    before: Some(300),
                    limit: Some(20),
                },
            ),
        ),
        (
            "control_request.list_audit.newest.json",
            request(
                14,
                ControlOp::ListAudit {
                    before: None,
                    limit: None,
                },
            ),
        ),
        (
            "control_request.confirm_test.json",
            request(
                15,
                ControlOp::ConfirmTest {
                    test: "t-0001".into(),
                },
            ),
        ),
        (
            "control_request.register_push.json",
            request(
                16,
                ControlOp::RegisterPush(PushSubscription {
                    endpoint: "https://ntfy.example.internal/upAbCdEf123456?up=1".into(),
                    public_key: PUSH_KEY.into(),
                    auth_secret: "BgYGBgYGBgYGBgYGBgYGBg".into(),
                }),
            ),
        ),
        (
            "control_request.unregister_push.json",
            request(17, ControlOp::UnregisterPush),
        ),
        (
            "control_request.unknown.json",
            unknown(json!({"id": 8, "op": "from_the_future", "detail": "example"})),
        ),
    ]
}

fn control_messages() -> Samples<Incoming<ControlMessage>> {
    let link = |link| Known(ControlMessage::Link(link));
    let reply = |id, result| Known(ControlMessage::Reply(ControlReply { id, result }));
    let event = |event| Known(ControlMessage::Event(event));
    vec![
        (
            "control_link.ready.json",
            link(ControlLink::Ready {
                proto: PROTO,
                push: None,
            }),
        ),
        (
            "control_link.ready.push.json",
            link(ControlLink::Ready {
                proto: PROTO,
                push: Some(PushInfo {
                    server: "https://ntfy.example.internal".into(),
                    registered: true,
                }),
            }),
        ),
        (
            "control_link.error.json",
            link(ControlLink::Error {
                code: error_code::PROTO_MISMATCH.into(),
                message: "This daemon speaks version 1.".into(),
            }),
        ),
        (
            "control_link.unknown.json",
            unknown(json!({"type": "from_the_future", "detail": "example"})),
        ),
        (
            "control_reply.projects.json",
            reply(
                1,
                ControlResult::Projects {
                    projects: vec!["shop-api".into(), "shop-web".into()],
                },
            ),
        ),
        (
            "control_reply.sessions.json",
            reply(
                2,
                ControlResult::Sessions {
                    sessions: vec![session()],
                },
            ),
        ),
        (
            "control_reply.started.json",
            reply(3, ControlResult::Started { session: session() }),
        ),
        (
            "control_reply.renamed.json",
            reply(5, ControlResult::Renamed { session: session() }),
        ),
        (
            "control_reply.stopped.json",
            reply(6, ControlResult::Stopped),
        ),
        (
            "control_reply.resumed.json",
            reply(7, ControlResult::Resumed { session: session() }),
        ),
        (
            "control_reply.devices.json",
            reply(10, ControlResult::Devices { devices: devices() }),
        ),
        (
            "control_reply.revoked.json",
            reply(11, ControlResult::Revoked),
        ),
        (
            "control_reply.audit.json",
            reply(
                14,
                ControlResult::Audit {
                    entries: audit_entries(),
                    next: Some(300),
                },
            ),
        ),
        (
            "control_reply.audit.last.json",
            reply(
                13,
                ControlResult::Audit {
                    entries: vec![entry(0, 1_700_000_000_000, "log_created")],
                    next: None,
                },
            ),
        ),
        (
            "control_reply.confirmed.json",
            reply(15, ControlResult::Confirmed),
        ),
        (
            "control_reply.push_registered.json",
            reply(16, ControlResult::PushRegistered),
        ),
        (
            "control_reply.push_unregistered.json",
            reply(17, ControlResult::PushUnregistered),
        ),
        (
            "control_reply.error.bad_endpoint.json",
            reply(
                18,
                ControlResult::Error {
                    code: error_code::BAD_ENDPOINT.into(),
                    message: "The push endpoint is not on the configured ntfy server.".into(),
                },
            ),
        ),
        (
            "control_reply.error.no_such_device.json",
            reply(
                12,
                ControlResult::Error {
                    code: error_code::NO_SUCH_DEVICE.into(),
                    message: "There is no such device.".into(),
                },
            ),
        ),
        (
            "control_reply.error.json",
            reply(
                8,
                ControlResult::Error {
                    code: error_code::UNKNOWN_OP.into(),
                    message: "This daemon does not know that request.".into(),
                },
            ),
        ),
        (
            "control_reply.unknown.json",
            unknown(json!({"id": 9, "result": "from_the_future", "detail": "example"})),
        ),
        (
            "control_event.addresses.json",
            event(ControlEvent::Addresses {
                addrs: vec![
                    "192.0.2.10".parse().unwrap(),
                    "2001:db8::10".parse().unwrap(),
                ],
            }),
        ),
        (
            "control_event.test_message.json",
            event(ControlEvent::TestMessage {
                id: "t-0001".into(),
                text: "Messages from your Mac arrive here.".into(),
            }),
        ),
        (
            "control_event.test_notification.json",
            event(ControlEvent::TestNotification {
                id: "t-0002".into(),
                text: "Notifications from your Mac arrive here.".into(),
            }),
        ),
        (
            "control_event.unknown.json",
            unknown(json!({"event": "from_the_future", "detail": "example"})),
        ),
        (
            "control_event.unknown.with_id.json",
            unknown(json!({"event": "from_the_future", "id": 5})),
        ),
        (
            "control_event.attention.json",
            attention(1_700_000_000_041, attention_kind::QUESTION, 41, false),
        ),
        (
            "control_event.attention.handled.json",
            attention(1_700_000_000_041, attention_kind::QUESTION, 41, true),
        ),
        (
            "control_event.attention.done.json",
            attention(1_700_000_360_000, attention_kind::DONE, 58, false),
        ),
        (
            "control_event.attention.problem.json",
            attention(1_700_000_720_000, attention_kind::PROBLEM, 73, false),
        ),
        (
            "control_event.device_paired.json",
            event(ControlEvent::DevicePaired {
                fingerprint: Fingerprint([4; 32]),
                name: "My tablet".into(),
                ts: 1_700_000_120_000,
            }),
        ),
    ]
}

/// The daemon takes the time as the `id`, unless that is not larger than the last one.
fn attention(ts: u64, kind: &str, seq: u64, handled: bool) -> Incoming<ControlMessage> {
    Known(ControlMessage::Event(ControlEvent::Attention(Attention {
        id: ts,
        session: "s-0001".into(),
        name: "login-fix".into(),
        kind: kind.into(),
        ts,
        seq,
        handled,
    })))
}

fn permission_request() -> PermissionRequest {
    PermissionRequest {
        request_id: "r-0001".into(),
        tool: "Bash".into(),
        input: json!({"command": "cargo test --workspace", "description": "Run all tests"}),
        reason: "Bash commands need approval.".into(),
        timeout_ms: 120_000,
        seq: 41,
        ts: 1_700_000_000_041,
    }
}

fn question_request() -> QuestionRequest {
    let option = |label: &str, description: &str, preview: Option<&str>| QuestionOption {
        label: label.into(),
        description: description.into(),
        preview: preview.map(Into::into),
    };
    QuestionRequest {
        request_id: "r-0002".into(),
        timeout_ms: 120_000,
        seq: 42,
        questions: vec![
            Question {
                id: "q0".into(),
                header: "Database".into(),
                question: "Which database should the tests use?".into(),
                multi_select: false,
                options: vec![
                    option(
                        "SQLite",
                        "No server needed",
                        Some("DATABASE_URL=sqlite::memory:"),
                    ),
                    option("Postgres", "The same as in production", None),
                ],
            },
            Question {
                id: "q1".into(),
                header: "Checks".into(),
                question: "Which checks should run first?".into(),
                multi_select: true,
                options: vec![
                    option("Format", "cargo fmt", None),
                    option("Lint", "cargo clippy", None),
                ],
            },
        ],
    }
}

fn client_frames() -> Samples<Incoming<ClientFrame>> {
    let permission_reply = |decision| {
        Known(ClientFrame::PermissionReply {
            request_id: "r-0001".into(),
            decision,
            id: "a-0001".into(),
        })
    };
    vec![
        (
            "client_frame.hello.json",
            Known(ClientFrame::Hello {
                proto: PROTO,
                client: "My Android".into(),
                from_seq: Some(40),
            }),
        ),
        (
            "client_frame.hello.no_cursor.json",
            Known(ClientFrame::Hello {
                proto: PROTO,
                client: "My Android".into(),
                from_seq: None,
            }),
        ),
        (
            "client_frame.say.json",
            Known(ClientFrame::Say {
                id: "p-0001".into(),
                text: "Fix the login test.".into(),
            }),
        ),
        (
            "client_frame.interrupt.json",
            Known(ClientFrame::Interrupt {
                id: "i-0001".into(),
            }),
        ),
        (
            "client_frame.permission_reply.json",
            permission_reply(Decision::Allow),
        ),
        (
            "client_frame.permission_reply.deny.json",
            permission_reply(Decision::Deny),
        ),
        (
            "client_frame.question_reply.json",
            Known(ClientFrame::QuestionReply {
                request_id: "r-0002".into(),
                declined: false,
                answers: BTreeMap::from([
                    ("q0".into(), vec!["SQLite".into()]),
                    ("q1".into(), vec!["Format".into(), "Lint".into()]),
                ]),
                id: "a-0002".into(),
            }),
        ),
        (
            "client_frame.question_reply.declined.json",
            Known(ClientFrame::QuestionReply {
                request_id: "r-0002".into(),
                declined: true,
                answers: BTreeMap::new(),
                id: "a-0002".into(),
            }),
        ),
        (
            "client_frame.unknown.json",
            unknown(json!({"type": "from_the_future", "detail": "example"})),
        ),
    ]
}

fn agent_frames() -> Samples<Incoming<AgentFrame>> {
    let ready = |pending| {
        Known(AgentFrame::Ready {
            proto: PROTO,
            session: "s-0001".into(),
            seq: 42,
            oldest_seq: 1,
            running: true,
            pending,
        })
    };
    let permission_resolved = |decision, by: &str| {
        Known(AgentFrame::PermissionResolved {
            request_id: "r-0001".into(),
            decision,
            by: by.into(),
            seq: 43,
        })
    };
    let question_resolved = |by: &str, declined| {
        Known(AgentFrame::QuestionResolved {
            request_id: "r-0002".into(),
            by: by.into(),
            declined,
            seq: 44,
        })
    };
    vec![
        ("agent_frame.ready.json", ready(vec![])),
        (
            "agent_frame.ready.pending.json",
            ready(vec![
                Known(PendingRequest::PermissionRequest(permission_request())),
                Known(PendingRequest::QuestionRequest(question_request())),
            ]),
        ),
        (
            "agent_frame.ready.unknown_pending.json",
            ready(vec![unknown(
                json!({"type": "from_the_future", "detail": "example"}),
            )]),
        ),
        (
            "agent_frame.permission_request.json",
            Known(AgentFrame::PermissionRequest(permission_request())),
        ),
        (
            "agent_frame.permission_resolved.json",
            permission_resolved(Decision::Allow, "My Android"),
        ),
        (
            "agent_frame.permission_resolved.by_mac.json",
            permission_resolved(Decision::Allow, resolved_by::MAC),
        ),
        (
            "agent_frame.permission_resolved.by_daemon.json",
            permission_resolved(Decision::Deny, resolved_by::DAEMON),
        ),
        (
            "agent_frame.question_request.json",
            Known(AgentFrame::QuestionRequest(question_request())),
        ),
        (
            "agent_frame.question_resolved.json",
            question_resolved("My Android", false),
        ),
        (
            "agent_frame.question_resolved.by_daemon.json",
            question_resolved(resolved_by::DAEMON, true),
        ),
        (
            "agent_frame.frame.json",
            Known(AgentFrame::Frame {
                seq: 42,
                ts: 1_700_000_000_042,
                author: None,
                msg: json!({
                    "type": "assistant",
                    "message": {
                        "role": "assistant",
                        "content": [{"type": "text", "text": "The login test passes now."}],
                    },
                }),
            }),
        ),
        (
            "agent_frame.accepted.json",
            Known(AgentFrame::Accepted {
                reference: "p-0001".into(),
            }),
        ),
        (
            "agent_frame.error.json",
            Known(AgentFrame::Error {
                code: error_code::NOT_RUNNING.into(),
                reference: Some("p-0001".into()),
                message: "The session is stopped.".into(),
            }),
        ),
        (
            "agent_frame.error.not_pending.json",
            Known(AgentFrame::Error {
                code: error_code::NOT_PENDING.into(),
                reference: Some("a-0001".into()),
                message: "This request was already answered.".into(),
            }),
        ),
        (
            "agent_frame.error.cannot_interrupt.json",
            Known(AgentFrame::Error {
                code: error_code::CANNOT_INTERRUPT.into(),
                reference: Some("i-0001".into()),
                message: "Jack did not take this stop.".into(),
            }),
        ),
        (
            "agent_frame.error.no_ref.json",
            Known(AgentFrame::Error {
                code: error_code::PROTO_MISMATCH.into(),
                reference: None,
                message: "This daemon speaks version 1.".into(),
            }),
        ),
        (
            "agent_frame.unknown.json",
            unknown(json!({"type": "from_the_future", "detail": "example"})),
        ),
    ]
}

/// What is in `msg` of the frame in each file.
fn pilot_messages() -> Samples<Incoming<PilotMessage>> {
    vec![
        (
            "pilot_message.prompt.json",
            Known(PilotMessage::Prompt {
                id: "p-0001".into(),
                text: "Fix the login test.".into(),
            }),
        ),
        (
            "pilot_message.turn_lost.json",
            Known(PilotMessage::TurnLost),
        ),
        (
            "pilot_message.turn_started.json",
            Known(PilotMessage::TurnStarted),
        ),
        (
            "pilot_message.session_started.json",
            Known(PilotMessage::SessionStarted {
                resumed: true,
                approvals: Some(true),
            }),
        ),
        (
            "pilot_message.session_started.no_approvals.json",
            Known(PilotMessage::SessionStarted {
                resumed: true,
                approvals: None,
            }),
        ),
        (
            "pilot_message.approvals_lost.json",
            Known(PilotMessage::ApprovalsLost),
        ),
        (
            "pilot_message.session_stopped.json",
            Known(PilotMessage::SessionStopped { requested: true }),
        ),
        (
            "pilot_message.line_dropped.json",
            Known(PilotMessage::LineDropped {
                why: drop_reason::TOO_LONG.into(),
                bytes: 20_000_000,
                was: Some(dropped_type::RESULT.into()),
            }),
        ),
        (
            "pilot_message.line_dropped.no_was.json",
            Known(PilotMessage::LineDropped {
                why: drop_reason::NOT_UTF8.into(),
                bytes: 12,
                was: None,
            }),
        ),
        (
            "pilot_message.unknown.json",
            unknown(json!({"type": "pilot_from_the_future", "detail": "example"})),
        ),
    ]
}

fn check_pilot_message(file: &str, expected: &Incoming<PilotMessage>) {
    let msg = match expected {
        Known(message) => message.to_msg(),
        Unknown(raw) => Value::Object(raw.clone()),
    };
    let author =
        matches!(expected, Known(PilotMessage::Prompt { .. })).then(|| "My Android".to_string());
    let read_back = PilotMessage::from_msg(&msg).expect("a pilot message");
    assert_eq!(&read_back.unwrap(), expected, "{file}");
    check(
        file,
        &AgentFrame::Frame {
            seq: 43,
            ts: 1_700_000_000_043,
            author,
            msg,
        },
    );
}

/// The code is a URI and not JSON, so the file holds it next to what it contains.
fn check_pairing_code(file: &str) {
    let code = PairingCode {
        fingerprint: Fingerprint([1; 32]),
        secret: [2; 16],
        addrs: vec![
            "192.0.2.10".parse().unwrap(),
            "2001:db8::10".parse().unwrap(),
        ],
        port: 47600,
        pair_port: 47601,
        name: "My Mac".into(),
    };
    let json: Value = serde_json::from_str(&read(file)).unwrap();
    assert_eq!(
        json!({
            "uri": code.to_uri(),
            "fingerprint": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE",
            "secret": "AgICAgICAgICAgICAgICAg",
            "addrs": ["192.0.2.10", "2001:db8::10"],
            "port": 47600,
            "pair_port": 47601,
            "name": "My Mac",
        }),
        json,
        "{file}"
    );
    let parsed = PairingCode::parse(json["uri"].as_str().unwrap()).unwrap();
    assert_eq!(parsed, code, "{file}");
}

#[test]
fn every_file_matches_its_value() {
    let mut checked = Checked::default();
    checked.all(pair_requests());
    checked.all(pair_replies());
    checked.all(control_hellos());
    checked.all(control_requests());
    checked.all(control_messages());
    checked.all(client_frames());
    checked.all(agent_frames());
    for (file, expected) in &pilot_messages() {
        check_pilot_message(file, expected);
        checked.add(file);
    }
    check_pairing_code("pairing_code.json");
    checked.add("pairing_code.json");

    let mut present: BTreeSet<String> = std::fs::read_dir(dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    present.remove("README.md");
    assert_eq!(
        present, checked.0,
        "files on the left, files this test reads on the right"
    );
}

#[test]
fn test_messages_match_the_samples() {
    let requests = control_requests();
    let (file, confirm) = requests
        .iter()
        .find(|(file, _)| *file == "control_request.confirm_test.json")
        .unwrap();
    check(file, confirm);
    let messages = control_messages();
    let files = [
        "control_event.test_message.json",
        "control_event.test_notification.json",
        "control_reply.confirmed.json",
    ];
    for wanted in files {
        let (file, message) = messages.iter().find(|(file, _)| *file == wanted).unwrap();
        check(file, message);
    }
}

#[test]
fn push_messages_match_the_samples() {
    let requests = control_requests();
    for wanted in [
        "control_request.register_push.json",
        "control_request.unregister_push.json",
    ] {
        let (file, request) = requests.iter().find(|(file, _)| *file == wanted).unwrap();
        check(file, request);
        // The endpoint and the keys are secret.
        let shown = format!("{request:?}");
        for secret in ["ntfy", "upAbCdEf", PUSH_KEY, "BgYG"] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }
    let messages = control_messages();
    for wanted in [
        "control_link.ready.json",
        "control_link.ready.push.json",
        "control_reply.push_registered.json",
        "control_reply.push_unregistered.json",
        "control_reply.error.bad_endpoint.json",
    ] {
        let (file, message) = messages.iter().find(|(file, _)| *file == wanted).unwrap();
        check(file, message);
    }
}

#[test]
fn turn_started_matches_the_sample() {
    let messages = pilot_messages();
    let wanted = "pilot_message.turn_started.json";
    let (file, message) = messages.iter().find(|(file, _)| *file == wanted).unwrap();
    assert_eq!(*message, Known(PilotMessage::TurnStarted));
    check_pilot_message(file, message);
}

#[test]
fn attention_messages_match_the_samples() {
    let hellos = control_hellos();
    let wanted = "control_hello.hello.last_event.json";
    let (file, hello) = hellos.iter().find(|(file, _)| *file == wanted).unwrap();
    check(file, hello);
    let messages = control_messages();
    let events = messages
        .iter()
        .filter(|(file, _)| file.starts_with("control_event.attention."));
    let mut kinds = BTreeSet::new();
    for (file, message) in events {
        check(file, message);
        // Nothing else may ever be on a lock screen.
        let json: Value = serde_json::from_str(&read(file)).unwrap();
        let fields: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        let known = [
            "event", "handled", "id", "kind", "name", "seq", "session", "ts",
        ];
        assert_eq!(fields, known, "{file}");
        kinds.insert(json["kind"].as_str().unwrap().to_string());
    }
    let all = [
        attention_kind::DONE,
        attention_kind::PROBLEM,
        attention_kind::QUESTION,
    ];
    assert_eq!(kinds, all.map(String::from).into());
}

#[test]
fn device_paired_matches_the_sample() {
    let messages = control_messages();
    let wanted = "control_event.device_paired.json";
    let (file, message) = messages.iter().find(|(file, _)| *file == wanted).unwrap();
    check(file, message);
    // Nothing that sounds as if somebody had approved it.
    let json: Value = serde_json::from_str(&read(file)).unwrap();
    let fields: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
    assert_eq!(fields, ["event", "fingerprint", "name", "ts"]);
    // The same device as in the list, which has the time as `paired_at`.
    let list: Value = serde_json::from_str(&read("control_reply.devices.json")).unwrap();
    let tablet = &list["devices"][1];
    assert_eq!(
        [&json["fingerprint"], &json["name"], &json["ts"]],
        [
            &tablet["fingerprint"],
            &tablet["name"],
            &tablet["paired_at"]
        ]
    );
}

/// Writes a `match` without a wildcard and the list of its names from one source. A new variant does
/// not compile until it is here, and once it is here it needs a fixture.
macro_rules! variants {
    ($enum:ident, $name_of:ident, $names:ident, { $($pattern:pat => $name:literal,)+ }) => {
        const $names: &[&str] = &[$($name),+];
        fn $name_of(value: &$enum) -> &'static str {
            match value {
                $($pattern => $name,)+
            }
        }
    };
}

variants!(PairReply, pair_reply, PAIR_REPLIES, {
    PairReply::Confirming => "confirming",
    PairReply::Paired { .. } => "paired",
    PairReply::Refused { .. } => "refused",
});
variants!(ControlHello, control_hello, CONTROL_HELLOS, {
    ControlHello::Hello { .. } => "hello",
});
variants!(ControlOp, control_op, CONTROL_OPS, {
    ControlOp::ListProjects => "list_projects",
    ControlOp::ListSessions => "list_sessions",
    ControlOp::StartSession { .. } => "start_session",
    ControlOp::RenameSession { .. } => "rename_session",
    ControlOp::StopSession { .. } => "stop_session",
    ControlOp::ResumeSession { .. } => "resume_session",
    ControlOp::ListDevices => "list_devices",
    ControlOp::RevokeDevice { .. } => "revoke_device",
    ControlOp::ListAudit { .. } => "list_audit",
    ControlOp::ConfirmTest { .. } => "confirm_test",
    ControlOp::RegisterPush(_) => "register_push",
    ControlOp::UnregisterPush => "unregister_push",
});
variants!(ControlLink, control_link, CONTROL_LINKS, {
    ControlLink::Ready { .. } => "ready",
    ControlLink::Error { .. } => "error",
});
variants!(ControlResult, control_result, CONTROL_RESULTS, {
    ControlResult::Projects { .. } => "projects",
    ControlResult::Sessions { .. } => "sessions",
    ControlResult::Started { .. } => "started",
    ControlResult::Resumed { .. } => "resumed",
    ControlResult::Renamed { .. } => "renamed",
    ControlResult::Stopped => "stopped",
    ControlResult::Devices { .. } => "devices",
    ControlResult::Revoked => "revoked",
    ControlResult::Audit { .. } => "audit",
    ControlResult::Confirmed => "confirmed",
    ControlResult::PushRegistered => "push_registered",
    ControlResult::PushUnregistered => "push_unregistered",
    ControlResult::Error { .. } => "error",
});
variants!(ControlEvent, control_event, CONTROL_EVENTS, {
    ControlEvent::Addresses { .. } => "addresses",
    ControlEvent::TestMessage { .. } => "test_message",
    ControlEvent::TestNotification { .. } => "test_notification",
    ControlEvent::Attention(_) => "attention",
    ControlEvent::DevicePaired { .. } => "device_paired",
});
variants!(ClientFrame, client_frame, CLIENT_FRAMES, {
    ClientFrame::Hello { .. } => "hello",
    ClientFrame::Say { .. } => "say",
    ClientFrame::Interrupt { .. } => "interrupt",
    ClientFrame::PermissionReply { .. } => "permission_reply",
    ClientFrame::QuestionReply { .. } => "question_reply",
});
variants!(AgentFrame, agent_frame, AGENT_FRAMES, {
    AgentFrame::Ready { .. } => "ready",
    AgentFrame::Frame { .. } => "frame",
    AgentFrame::PermissionRequest(_) => "permission_request",
    AgentFrame::PermissionResolved { .. } => "permission_resolved",
    AgentFrame::QuestionRequest(_) => "question_request",
    AgentFrame::QuestionResolved { .. } => "question_resolved",
    AgentFrame::Accepted { .. } => "accepted",
    AgentFrame::Error { .. } => "error",
});
variants!(PendingRequest, pending_request, PENDING_REQUESTS, {
    PendingRequest::PermissionRequest(_) => "permission_request",
    PendingRequest::QuestionRequest(_) => "question_request",
});
variants!(PilotMessage, pilot_message, PILOT_MESSAGES, {
    PilotMessage::Prompt { .. } => "pilot_prompt",
    PilotMessage::TurnLost => "pilot_turn_lost",
    PilotMessage::TurnStarted => "pilot_turn_started",
    PilotMessage::SessionStarted { .. } => "pilot_session_started",
    PilotMessage::ApprovalsLost => "pilot_approvals_lost",
    PilotMessage::SessionStopped { .. } => "pilot_session_stopped",
    PilotMessage::LineDropped { .. } => "pilot_line_dropped",
});

/// The known samples of a family, which must also have an unknown one.
fn known<T: Debug>(samples: Samples<Incoming<T>>) -> Vec<T> {
    let total = samples.len();
    let known: Vec<T> = samples
        .into_iter()
        .filter_map(|(_, sample)| match sample {
            Known(message) => Some(message),
            Unknown(_) => None,
        })
        .collect();
    assert!(known.len() < total, "no unknown type next to {known:?}");
    known
}

fn assert_all_sampled(variants: &[&str], sampled: impl IntoIterator<Item = &'static str>) {
    let variants: BTreeSet<&str> = variants.iter().copied().collect();
    let sampled: BTreeSet<&str> = sampled.into_iter().collect();
    assert_eq!(variants, sampled, "variants, then those with a fixture");
}

/// The names a receiver knows are the names of the variants, no more and no fewer.
fn assert_tags<T: Tagged>(expected: &[(&str, &[&str])]) {
    let sorted = |tags: &[(&str, &[&str])]| -> Vec<(String, BTreeSet<String>)> {
        tags.iter()
            .map(|(key, names)| {
                let names = names.iter().map(|name| name.to_string()).collect();
                (key.to_string(), names)
            })
            .collect()
    };
    assert_eq!(sorted(T::TAGS), sorted(expected));
}

#[test]
fn every_variant_has_a_fixture() {
    assert_all_sampled(PAIR_REPLIES, known(pair_replies()).iter().map(pair_reply));
    assert_all_sampled(
        CONTROL_HELLOS,
        control_hellos().iter().map(|(_, m)| control_hello(m)),
    );
    assert_all_sampled(
        CONTROL_OPS,
        known(control_requests()).iter().map(|r| control_op(&r.op)),
    );

    let (mut links, mut results, mut events) = (vec![], vec![], vec![]);
    for message in known(control_messages()) {
        match message {
            ControlMessage::Link(link) => links.push(control_link(&link)),
            ControlMessage::Reply(reply) => results.push(control_result(&reply.result)),
            ControlMessage::Event(event) => events.push(control_event(&event)),
        }
    }
    assert_all_sampled(CONTROL_LINKS, links);
    assert_all_sampled(CONTROL_RESULTS, results);
    assert_all_sampled(CONTROL_EVENTS, events);

    assert_all_sampled(
        CLIENT_FRAMES,
        known(client_frames()).iter().map(client_frame),
    );
    assert_all_sampled(AGENT_FRAMES, known(agent_frames()).iter().map(agent_frame));

    let mut pending = vec![];
    for frame in known(agent_frames()) {
        if let AgentFrame::Ready { pending: open, .. } = frame {
            pending.extend(open.into_iter().map(|request| ("in ready", request)));
        }
    }
    assert_all_sampled(PENDING_REQUESTS, known(pending).iter().map(pending_request));
    assert_all_sampled(
        PILOT_MESSAGES,
        known(pilot_messages()).iter().map(pilot_message),
    );
}

#[test]
fn receivers_know_every_variant() {
    assert_tags::<PairReply>(&[("type", PAIR_REPLIES)]);
    assert_tags::<ControlRequest>(&[("op", CONTROL_OPS)]);
    assert_tags::<ControlMessage>(&[
        ("type", CONTROL_LINKS),
        ("result", CONTROL_RESULTS),
        ("event", CONTROL_EVENTS),
    ]);
    assert_tags::<ClientFrame>(&[("type", CLIENT_FRAMES)]);
    assert_tags::<AgentFrame>(&[("type", AGENT_FRAMES)]);
    assert_tags::<PendingRequest>(&[("type", PENDING_REQUESTS)]);
    assert_tags::<PilotMessage>(&[("type", PILOT_MESSAGES)]);
}

#[test]
fn only_requests_and_replies_have_a_request_id() {
    fn ids<T: Tagged>(samples: Samples<Incoming<T>>) -> Vec<(&'static str, u64)> {
        samples
            .iter()
            .filter_map(|(file, sample)| Some((*file, sample.unknown_id()?)))
            .collect()
    }
    assert_eq!(
        ids(control_requests()),
        [("control_request.unknown.json", 8)]
    );
    assert_eq!(ids(control_messages()), [("control_reply.unknown.json", 9)]);
}

#[test]
fn messages_from_jack_are_not_pilot_messages() {
    let frame: AgentFrame = serde_json::from_str(&read("agent_frame.frame.json")).unwrap();
    let AgentFrame::Frame { msg, .. } = frame else {
        panic!("not a frame: {frame:?}");
    };
    assert!(PilotMessage::from_msg(&msg).is_none());
}
