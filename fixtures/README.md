# Sample messages

One file for each message type of the Jack Pilot protocol. The Rust tests and the app's tests read the same files, so that both sides agree on the format. The types, and the order of messages on each connection, are in [`crates/proto/src/wire.rs`](../crates/proto/src/wire.rs).

All content is invented. The keys and secrets are repeated bytes and open nothing. The addresses are from the ranges reserved for documentation.

## File names

`<group>.<type>.json`, or `<group>.<type>.<case>.json` when a type has more than one sample. The case says what is different: in `no_name`, the optional `name` is absent.

| Files | Connection | Direction | What it is |
|---|---|---|---|
| `pairing_code.json` | none | shown on the Mac, read by the phone | The pairing code (`uri`), next to the values it contains. This file is not a message. |
| `pair_request.json` | pairing | phone to daemon | The only message the phone sends here. It has no type field. |
| `pair_reply.*.json` | pairing | daemon to phone | The type is in `type`. |
| `control_hello.*.json` | control | phone to daemon | The first message. The type is in `type`. |
| `control_request.*.json` | control | phone to daemon | A request. The type is in `op`, and the phone chooses the `id`. |
| `control_link.*.json` | control | daemon to phone | About the connection itself: `ready`, or an error. The type is in `type`. |
| `control_reply.*.json` | control | daemon to phone | The answer to the request with the same `id`. The type is in `result`. |
| `control_event.*.json` | control | daemon to phone | News that no request asked for. The type is in `event`. It never answers a request, even if it has a field called `id`. |
| `client_frame.*.json` | session | phone to daemon | The type is in `type`. `hello` comes first. |
| `agent_frame.*.json` | session | daemon to phone | The type is in `type`. |
| `pilot_message.*.json` | session | daemon to phone | A whole `frame` message whose `msg` is one of the daemon's own messages. The type is in `msg.type` and starts with `pilot_`. |

On the control connection the daemon sends three groups. Look at which field is there: `type`, `result` or `event`.

## Connections

The path of the WebSocket request chooses the kind of connection:

| Path | Port | Connection |
|---|---|---|
| `/pair` | pairing | pairing |
| `/control` | main | control |
| `/session/<session id>` | main | session |

A session id has only the letters `a` to `z` and `A` to `Z`, digits, `-` and `_`, so nothing in a path needs escaping. The daemon refuses any other path during the WebSocket handshake, with HTTP 404.

On a session connection the path names the session. No message does. If there is no such session, the daemon still completes the handshake and reads the `hello`. Then it sends an `error` with the code `no_such_session` in place of `ready`, and closes the connection. It checks `proto` first.

### What a session replays

- **`hello` with `from_seq`:** the daemon sends the frames after that number, then new frames as they come.
- **`hello` without `from_seq`:** the daemon sends every frame it still holds, then new frames as they come.
- **`from_seq: 0`:** the same as no `from_seq`, because the first frame has `seq` 1.

In the last two cases, an `oldest_seq` above 1 in `ready` means that older history is gone.

### Devices

`list_devices` and `revoke_device` are control requests.

- **`fingerprint`:** the full one, 32 bytes in base64url without padding. A request names a device by this and nothing else, because the names and the short fingerprints of two devices can look the same. Show people the short form: the first 8 bytes in hex, as in `0303-0303-0303-0303`.
- **`name`:** as the device sent it. Escape it before showing it.
- **`last_seen`:** when the device last connected. If it never has, the field is absent.
- **`connected`:** the device has a connection now.
- **`this_device`:** the device that asks. The daemon knows it by the key of the connection.
- **Who may revoke:** until there are roles, any paired device can revoke any other, so a stolen phone could too; `jack-pilot devices` and `jack-pilot revoke` on the Mac are the way back.
- **What happens to a revoked device:** all its connections close at once, those of its sessions too, with the WebSocket code 1008. Its sessions go on. A request of it that has begun is still carried out, but gets no reply. The daemon begins nothing new for it, and a `revoke_device` that still waits for another one to finish does nothing any more: if two devices revoke each other, the first one wins.
- **A device that revokes itself:** `revoked` is the last message on the connection that asked, just before it closes. If the message does not arrive, the phone sees only the close, and the next connection ends with `access_denied`.
- **No such device:** code `no_such_device`, also for one that was revoked a moment ago. A `fingerprint` that cannot be read is a wrong field, code `bad_frame`.
- **Code `busy` for `revoke_device`:** the daemon could not write to its disk. The `message` says whether the device is refused already. Send the request again.

**Not paired any more:** on the main port, only the TLS alert `access_denied` means that the daemon does not know the phone's key, and only then may the phone forget its pairing. With TLS 1.3 it can come after the phone's side of the handshake is finished. Any other alert or close is a failure to try again after, for example `handshake_failure` when the daemon cannot read its own list of devices.

### Permission requests and questions

Jack waits until somebody answers a `permission_request` or a `question_request`. The phone answers with `permission_reply` or `question_reply`.

- **Which requests are open:** those in `pending` of `ready`, and those with a `seq` above the one in `ready`, until the `permission_resolved` or `question_resolved` with the same `request_id` comes. A replayed request that is not in `pending` is already closed. If `pending` is absent, there are none.
- **`decision`:** exactly `allow` or `deny`. Any other value is a wrong field, code `bad_frame`. It never counts as an answer.
- **`timeout_ms`:** advice for a countdown. When it is over, the request is still open. The phone must not take that as an answer.
- **`answers`:** from the `id` of a question to a list of strings, also for a single choice.
- **`by`:** the name of the device that answered, `@mac` for the person at the Mac, or `@daemon` when nobody could answer. `@daemon` always comes with `deny` or `declined`. The daemon fills `by` in from the key of the connection. A reply has no field for it, and no device name starts with `@`.

The daemon answers every `say`, `interrupt`, `permission_reply` and `question_reply` with one `accepted` or one `error`. Its `ref` is the `id` of that message. An `interrupt` when no turn runs is `accepted`. A reply to a request that is no longer open gets the code `not_pending`: show it as "already answered", not as a failure.

### Lines that could not be passed on

When a line from Jack cannot be passed on, the daemon sends `pilot_line_dropped` in its place. The client shows there that something is missing, and counts the frame's `seq` as received, like any other.

- **`why`:** `too_long`, `not_utf8` or `not_a_message`. More can come later. It is plain text, so an unknown one is not an error: show the same notice without a reason.
- **`bytes`:** the length of the line.
- **`was`:** `result` means that the turn is over, although its `result` never comes. `init` means that a turn began. For any other line, or if the daemon could not tell, the field is absent. Treat an unknown value like an absent one.

### After an error

These errors close the connection:

- `proto_mismatch`
- `too_large`
- `no_such_session` on a session connection
- `bad_frame` for the first message

After any other error the connection stays open. This includes `bad_frame` for a later message, `unknown_op`, `no_such_device`, `not_running`, `busy` and `not_pending`.

On the control connection, an error that belongs to a request is a reply with the `id` of that request. This includes `no_such_session`, which does not close a control connection. If the daemon could not read an `id`, it sends the connection's own error (`control_link.error.json`).

The pairing connection has no error message. The daemon sends `refused` and closes.

## Rules for all messages

- **Numbers:** a number in `id`, `seq`, `ts`, `timeout_ms`, `bytes`, `started_at`, `paired_at` or `last_seen` is always below 2^53, so every JSON reader can hold it exactly.
- **Times:** `ts`, `started_at`, `paired_at` and `last_seen` are milliseconds since the Unix epoch.
- **Optional fields:** an absent field is left out. It is never sent as `null`.
- **Repeated keys:** a sender never puts the same key twice in one object. A receiver takes the last one or refuses the message.
- **Size:** the limit applies to the raw message, before it is decoded. It is 1 MiB from phone to daemon and 16 MiB from daemon to phone.
- **Addresses:** the phone ignores addresses in `addresses` that are not private. Do this after decoding: the sample has documentation addresses, which are not private, and it must still decode.

## Unknown types

A newer app or daemon can send a type that the other side does not know. This must never break the connection. The files with `unknown` in the name are samples of this.

- **Unknown type:** ignore the message and keep the connection open.
- **`seq` of an unknown type:** a client counts the `seq` of a message with an unknown type as received, if it has one.
- **Unknown `op` in a control request:** the daemon reads the `id` and answers with an error, code `unknown_op`.
- **Unknown `result` in a control reply:** the phone reads the `id` and treats that request as failed.
- **An `id` anywhere else:** only an unknown `op` or `result` has the `id` of a request. An unknown `event` or `type` can have an `id` that means something else. Ignore the whole message, and do not touch the request with that number. The sample is `control_event.unknown.with_id.json`.
- **Unknown `msg.type` that starts with `pilot_`:** ignore `msg`, but count the frame's `seq` as received. Other `msg` types come from Jack.
- **Unknown `type` inside `pending`:** ignore that entry, and use the rest of `ready`. The sample is `agent_frame.ready.unknown_pending.json`.
- **Unknown field in a known type:** ignore the field.
- **Known type with a missing or wrong field:** this is an error, code `bad_frame`. It is not an unknown type.
- **No type field at all, or one that is not a string:** also `bad_frame`. On the control connection, the first of `type`, `result` and `event` that is there counts. `pair_request.json` is the only message without one.
- **First message:** it must be the right one. The daemon refuses anything else and closes the connection.

## Error codes

| Code | Meaning |
|---|---|
| `proto_mismatch` | The two sides speak different protocol versions. The connection closes. |
| `bad_frame` | Not JSON, or a known type with missing or wrong fields. The connection closes only if it was the first message. |
| `too_large` | The message is over the size limit. The connection closes. |
| `unknown_op` | The daemon does not know this control request. |
| `no_such_project` | There is no project with this name. |
| `no_such_session` | There is no session with this id. A session connection closes. |
| `no_such_device` | No paired device has this fingerprint. |
| `not_running` | The session exists, but Jack does not run in it. |
| `busy` | The session or the daemon cannot do this now. Try again later. |
| `not_pending` | The request is not open: it was already answered, its turn or session ended, or it never existed. |

More codes can come later. Treat an unknown code as a plain failure and show `message`.

## Changing a file

The expected values are written out twice: for the daemon in [`crates/proto/tests/fixtures.rs`](../crates/proto/tests/fixtures.rs), and for the app in [`SamplesTest.kt`](../apps/core/src/test/kotlin/dev/jackpilot/core/wire/SamplesTest.kt). Each test fails when a file and its value differ, when a message type has no file, and when a file here is not read by the test. Change the file and both tests together.
