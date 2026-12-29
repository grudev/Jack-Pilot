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
- **Code `busy` for `revoke_device`:** the daemon could not write to its disk. The `message` says whether the device is refused already. Send the request again. A device that revoked itself and is refused already cannot: the daemon takes nothing from it any more, so only another paired device can send it.

**Not paired any more:** on the main port, only the TLS alert `access_denied` means that the daemon does not know the phone's key, and only then may the phone forget its pairing. With TLS 1.3 it can come after the phone's side of the handshake is finished. Any other alert or close is a failure to try again after, for example `handshake_failure` when the daemon cannot read its own list of devices.

### The audit log

`list_audit` is a control request that reads the log of who did what. Any paired device may read it, as it may list devices. Nothing in the protocol changes or deletes an entry, and reading makes none.

- **Pages:** newest first. Without `before`, the reply begins with the newest entry. It has `next` if there may be older ones: send it as `before` for the page after this one. Without `next` this was the last page. Entries that are written meanwhile are newer, so they neither shift a page nor appear in a later one.
- **`limit`:** 1 to 100 entries, 50 without it. More means 100, and 0 means 1. A page also ends before its entries pass 256 KiB together, so it can have fewer entries than `limit` and still have a `next`. It always has at least one, unless there is none left.
- **`id`, `before`, `next`:** numbers that only the daemon understands. An `id` is unique and larger for a newer entry. If the daemon answers a `before` with `bad_frame`, the log is another one now: load it again from the newest entry.
- **`action`:** `log_created`, `paired`, `pairing_refused`, `connected`, `refused_key`, `refused_keys_left_out`, `started`, `resumed`, `stopped`, `renamed`, `prompt`, `interrupt`, `approved`, `denied`, `answered`, `answer_failed`, `revoked` or `unreadable`. More will come: show an unknown one with its name. An entry says that something was about to happen, not that it worked.
- **`approved`, `denied`, `answered`:** what a device answered to a request, written before Jack gets the answer. `text` has the whole request: the tool and each field of its input, or the questions with what was chosen for them. If a device wanted to answer no question, it says `(declined)`. An entry with a `reason` was no answer by hand: the device sent an `interrupt` without effect, and the daemon denied for it what was open then. What the daemon denies by itself for another reason is only in the messages of the session.
- **`answer_failed`:** the answer in an earlier entry of the same session did not count, or the daemon cannot know whether it did. `reason` says why. The daemon writes it, so it has no `by`.
- **`by`:** the device that did it. Absent means at the Mac itself. A `paired` entry has the new device in `by`. The yes to it came from the Mac, but not always from a person: a program that runs there as the same user can pair a key too, and the entry looks the same.
- **`unreadable`:** the line in the log is damaged or cut off. It has no other field, and its `ts` is 0, so show no time and no device for it.
- **Fields:** `session` (its `id`, and the `name` it had then), `device` (the revoked one), `text` (a prompt, or a request with its answer), `new_name`, `reason`, `count` and `last` (the short fingerprint of the last device that `count` counts). Each is there only for the actions that have it. A device may have no `name`.
- **Escaping:** the daemon has made invisible and direction-changing characters visible, as `\u202e` and the like. Line breaks and tabs stay in `text`. In every field but `text`, the path of the home folder is `~`. A prompt can hold anything a person typed, also a password.
- **Code `busy`:** the Mac cannot read its log now.

### The test at the end of the setup

`test_message` and `test_notification` are control events. The daemon sends them only when the person at the Mac tries out a paired device, as `jack-pilot setup` does after the pairing, and only to that device. They belong to no session, and neither a session nor the audit log keeps them.

- **What the client does:** it shows the `text`, a `test_notification` as a notification, and then sends the control request `confirm_test`. Its `test` is the `id` of the event. Its own `id` is the one that every request has. The reply is `confirmed`.
- **What counts:** a confirmation from the device that was asked, for a test that is still open, and once. Anything else gets the code `not_pending` and changes nothing.
- **How long a test is open:** until it is confirmed, the time that the Mac waits is over, or the device has no control connection any more. It stays open if one connection ends while the device has another one. The daemon doesn't send it again by itself. The person can try again, and that is a new test with another `id`.
- **More than one connection:** each control connection that the device has when the test is sent gets the event, with the same `id`. One that it opens later doesn't get it, but the device can confirm the test there too. One confirmation is enough.
- **A client that doesn't know them:** it ignores them, like any unknown event. The Mac then says that the device is connected but didn't confirm.
- **`text`:** escape it before showing it.

### When a session needs attention

`attention` is a control event for a person who does not look at the session right now. The app can make a notification from it. The daemon sends it to each device that has a control connection, for the sessions of all devices.

- **`kind`:** `done`, a turn has finished. `problem`, a turn ended with an error, or Jack or the daemon ended in the middle of it. `question`, Jack asks something or needs a yes. More can come later: show an unknown one with the name of the session alone.
- **What makes none:** a turn that a person interrupts, a session that a person stops, a daemon that is ended in good order, and a request that the daemon denies at once.
- **How many for one turn:** at most one `done` or `problem` for each `result` of Jack's. Work in the background can end with a `result` of its own, so a second one can come without a new prompt.
- **`session`, `seq`:** where to look: the session, and the number of the message to open. That is the `result`, the request, the `pilot_turn_lost`, or the `pilot_line_dropped` in place of a `result`. The session can be gone by then, if its log was cleaned up.
- **`name`:** the name that the session had at that moment. Escape it before showing it. The event has nothing else about the work, because a notification can be on a locked screen: no prompt, no command, no question, no project, no answer.
- **`handled`:** `true` means that nobody can answer this question any more, because somebody did or because it was closed. The event comes again then, with the same `id` and otherwise unchanged, so the app takes its notification away. It can come more than once, so taking it again must do no harm. A client that does not know the `id` ignores it. A `done` or `problem` stays `false`.
- **`id`:** unique and larger for a newer event, also after a restart of the daemon. Nothing else can be read from it.

A client that comes back says in `last_event` of its `hello` which event it has: the largest `id` that it ever got, not the one that came last.

- **With `last_event`:** after `ready` and `addresses` it gets the events after that one, and then new ones as they come. One that was handled meanwhile comes only as handled. It also gets the earlier questions that were handled when the event in `last_event` was the newest one, or later. The client may know that already, for example if it lost the connection while it was catching up. So an update with `handled` `true` can come again. No other `attention` does, as long as the daemon has the one in `last_event`.
- **Without `last_event`:** nothing old, only new ones. A client that has no event yet sends none. With `0` it gets all that are kept.
- **How many are kept:** 100, for all sessions together, also over a restart of the daemon. When there are more, the oldest goes. An event stays as long as its question is open, however old it is, and once it is handled it counts as new again. So a client that is connected hears that a question was handled, however many events came since it was asked. A client that was away for too many events can miss it: `pending` in the `ready` of the session says what is still open. If the daemon is killed or the disk is full, the newest can be missing.
- **If the daemon does not have the event in `last_event`:** it is too old, or from another list because the state folder is a new one, or it was sent but never saved: the disk was full, and then the daemon was killed, or it ended in good order while the disk was still full. The client gets all that are kept, and it can have some of them already: questions that were open for long, and in the last case also turns that have finished or ended with a problem. The client cannot know which case it is. So it compares the `id` of **every** event with those that it has, and not only with the largest one. One that it has is not new: it takes only `handled` from it.
- **A client that takes its messages slowly:** it holds up no session. It gets each event in its last state, and misses those that are not kept any more by then.

A client that does not know `attention` ignores it, like any unknown event.

### Push

A phone in a pocket has no connection. So the daemon can send each new `attention` through an ntfy server too, one that the owner of the Mac runs. The app gets an address there from an app that receives such messages (UnifiedPush), and gives it to the daemon.

- **`push` in `ready`:** only on the control connection, and only if the Mac has a push server that it can use. `server` is its scheme, host and port, without the port if it is the usual one. `registered` says whether the daemon has an address of this device on that server. Without `push` there is nothing to register: both requests get the code `not_running`.
- **`register_push`:** `endpoint` is the address, `public_key` and `auth_secret` are the keys of the subscription, both in base64url without padding. The reply is `push_registered`. A device has one address, and a new one takes the place of the one before.
- **What the daemon accepts:** only an address on `server`, as ntfy makes them for UnifiedPush: `<server>/up` with 12 letters or digits, and `?up=1`. Any other gets the code `bad_endpoint`. Keys that cannot be used are a wrong field, code `bad_frame`. In both cases the address from before stays.
- **`unregister_push`:** the daemon forgets the address. The reply is `push_unregistered`, also if there was none. Revoking a device forgets its address too.
- **Secrets:** whoever has the address can send something to it, and whoever has the keys can read what is sent. The daemon shows them to no device, not in `list_devices` either, and an app keeps them out of its log.
- **What is sent:** the `attention` as the control connection has it, with the same `id`, for all kinds. It is encrypted for the device with RFC 8291 (`aes128gcm`), so the ntfy server sees neither the name nor the kind. The JSON has spaces at its end that make each one 1024 bytes long, so that the length tells nothing.
- **When:** also if the device is connected. The app compares the `id` and shows an event once. A question that was handled before its push was sent is not sent. That a question was handled later is not sent either: the control connection says it.
- **Nothing old:** the daemon sends what happens after its start and after the registration. A turn that it finds lost at its start is new.
- **A push can be missing:** the server can be away or refuse it. The daemon tries again a few times and then gives up this event. Pushes can also come late, twice or in another order. The control connection has the facts, so the app connects and says its `last_event`, whatever came by push. That is no reason to raise `last_event`: an event before it can be missing.
- **A push carries no answer and no command**, in neither direction. An answer to a question goes over a connection to the daemon.
- **When the address is dead:** if the server says that it doesn't know the address any more, the daemon forgets it, and `registered` is `false` in the next `ready`. The app looks at `registered` each time it connects, and registers again if it wants push.

A daemon that does not know push sends no `push`, and answers both requests with `unknown_op`. An app that does not know it ignores the field.

### When another device was paired

`device_paired` is a control event that makes each pairing visible on the other devices. The daemon sends it to every control connection of every other paired device, once the new device is saved. The new device itself does not get it.

- **What it means:** the daemon trusts a new key. It does not say who wanted that. The daemon trusts each program that runs on the Mac as the same user, so a command that somebody allowed once can pair a key of its own. Never show the event as a pairing that somebody approved. Show what was paired and when, and how to look and to remove it: `list_devices` and `revoke_device`, or `jack-pilot devices` and `jack-pilot revoke` on the Mac.
- **`fingerprint`:** the full one, as in `list_devices`.
- **`name`:** as the device sent it. Escape it before showing it. Anybody can choose any name, also that of another device, so show the short fingerprint too.
- **`ts`:** when it was paired, the `paired_at` of `list_devices`.
- **A device that was away:** right after `ready` and `addresses`, a new control connection gets one event for each device in the list, other than itself, that was paired later than itself and in the last 30 days, the oldest first. The hello has no field for it.
- **It can come again:** with each new connection, and now and then twice on one connection. A client that wants to show it once compares `fingerprint` and `ts`. A key that was revoked and paired again has another `ts`, and that is news.
- **What a device that was away is not told:** of a device that was revoked again meanwhile, of one that was paired more than 30 days ago, and of one that was paired later but has an earlier time, because the clock of the Mac was set back between the two pairings. `list_devices` has each device that is paired now, however old its pairing is.

A client that does not know `device_paired` ignores it, like any unknown event.

### Permission requests and questions

Jack waits until somebody answers a `permission_request` or a `question_request`. The phone answers with `permission_reply` or `question_reply`.

- **Which requests are open:** those in `pending` of `ready`, and those with a `seq` above the one in `ready`, until the `permission_resolved` or `question_resolved` with the same `request_id` comes. A replayed request that is not in `pending` is already closed. If `pending` is absent, there are none.
- **`decision`:** exactly `allow` or `deny`. Any other value is a wrong field, code `bad_frame`. It never counts as an answer.
- **The first answer counts:** `accepted` comes when Jack has taken the answer, and so does the `permission_resolved` or `question_resolved` for every client. Another answer that comes meanwhile waits, and then gets the code `not_pending`. But if Jack refused the first one, the next one counts. After an error with another code the request is still open: `busy` if the Mac cannot record the answer or Jack did not take it, `bad_frame` if a text in `answers` is too long for Jack. `busy` also comes at once if 64 answers of this connection still wait. Then the daemon did not look at the request, and this answer changed nothing. All answers to one request may have about 512 KiB together.
- **How a request ends without an answer:** with an interrupt, the end of its turn, of the session or of the line to Jack. Then `by` is `@daemon`. If the line is cut or the daemon is killed while an `allow` is on its way to Jack, this says `deny` too, although Jack may have run the command. After a restart of the daemon no request from before is open.
- **`request_id`:** the daemon's own, and never used twice.
- **A request that is too long to be recorded whole, or that cannot be shown:** the daemon denies it at once, so its end comes right after it. Its `input` is empty and `reason` says why; for a question, the text of its only question says it.
- **`timeout_ms`:** advice for a countdown. When it is over, the request is still open. The phone must not take that as an answer.
- **`answers`:** from the `id` of a question to a list of strings, also for a single choice.
- **`by`:** the name of the device that answered, `@mac` for the person at the Mac, or `@daemon` when nobody could answer. After an `interrupt` without effect it is the device that sent that. `@daemon` always comes with `deny` or `declined`. The daemon fills `by` in from the key of the connection. A reply has no field for it, and no device name starts with `@`.

The daemon answers every `say`, `interrupt`, `permission_reply` and `question_reply` with one `accepted` or one `error`. Its `ref` is the `id` of that message. An `interrupt` when no turn runs is `accepted`, and nothing happens. The answer to an `interrupt` during a turn can take some seconds, and what the client sends meanwhile is carried out. A reply to a request that is no longer open gets the code `not_pending`: show it as "already answered", not as a failure.

### Whether approvals and interrupts work

They need a line between the daemon and Jack. Only a Jack with the option `--bridge-fd` has one, and no released Jack has that option.

- **`approvals` in `pilot_session_started`:** with `true`, Jack asks the daemon before it does something that needs a yes, and a turn can be interrupted. With `false`, neither works in this session: Jack denies by itself what it would have to ask. If the field is absent, it is not known, because an older daemon wrote the message. It counts until the next `pilot_session_started`: after a resume, Jack can be another one.
- **`pilot_approvals_lost`:** the line has ended, and Jack goes on without it. Until the next `pilot_session_started`, nothing can be approved or interrupted, and Jack denies what it would have to ask. It comes at most once for each `pilot_session_started`, and only after one with `approvals` `true`. When Jack itself ends, `pilot_session_stopped` says that, and this message comes before it only if Jack closes the line first and then needs more than a second to end.
- **`interrupt` during a turn:** the daemon tells Jack to stop, and waits. `accepted` means that the turn is over. It does not mean that the interrupt ended it: the `result` says how it ended. An `interrupt` names no turn: it stops the one that runs when it reaches Jack. If the turn that the person meant has just ended by itself and the turn of the next prompt has begun, that next turn is stopped, also if another device sent its prompt. If the daemon knows of no turn that runs, the answer is `accepted` too, and nothing is stopped. Prompts that still wait get their turns all the same. Without the line, the answer is `busy`, and `message` says why.
- **`cannot_interrupt`:** the `interrupt` had no effect, and as far as the daemon knows, the turn goes on. Either Jack refused it and the turn did not end within two seconds after that, or nothing was heard from Jack for ten seconds. `message` says which. Jack may ask again in this turn. Stopping the session ends it, but a command that runs may go on. If the turn ends later, its `result` comes as always.
- **An `interrupt` right after a prompt:** for the daemon a turn runs as soon as Jack is given its prompt, or as soon as the turn before it is over if the prompt waited. Jack begins to work on it a moment later, after its `init`, and until then it refuses an `interrupt`. So the answer is `cannot_interrupt`, although this turn can be interrupted: another `interrupt` a moment later can stop it.
- **What was open when that `interrupt` came:** the daemon denies it, or declines it for a question, as if the device had answered. It does that before it answers `cannot_interrupt`, and `message` says so, or that the request may still be open if that failed. The daemon touches nothing that Jack asked later, and no request that somebody has answered. If that answer was an `allow`, the request may still be carried out, and `message` says that. If it was an answer to a question, `message` says that somebody answered it. After a `deny` by hand it says nothing about the request.
- **More than one `interrupt` for a turn:** one that comes while another waits for its answer, from whichever device, is not sent to Jack. It gets the same answer. At most 64 of one connection wait at a time, and the next one gets `busy`.

### A turn that Jack begins by itself

When a command that Jack had moved to the background ends, Jack can go on without a prompt. The daemon sends `pilot_turn_started` before the first message or request of such a turn. From then until the next `result`, or until Jack ends, a turn runs: `running` in `ready` is `true`, and an `interrupt` is for this turn.

- **How the daemon knows:** each turn for a prompt begins with Jack's `system` message of subtype `init`. So after a `result`, an `assistant` message or a request without an `init` before it is the beginning of such a turn.
- **One that is not announced:** if Jack says and asks nothing in it, its `result` is the first that can be seen. Then there is no `pilot_turn_started`, and that `result` ends no turn.
- **Prompts:** it answers none. One that was sent meanwhile waits and gets its own turn, with an `init`.
- **An `interrupt`:** the Jack that the daemon was tested with refuses one in such a turn, so the answer is `cannot_interrupt`.
- **An older daemon** does not send this message.

### Lines that could not be passed on

When a line from Jack cannot be passed on, the daemon sends `pilot_line_dropped` in its place. The client shows there that something is missing, and counts the frame's `seq` as received, like any other.

- **`why`:** `too_long`, `not_utf8` or `not_a_message`. More can come later. It is plain text, so an unknown one is not an error: show the same notice without a reason.
- **`bytes`:** the length of the line.
- **`was`:** `result` means that the turn is over, although its `result` never comes. `init` means that a turn began. For any other line, or if the daemon could not tell, the field is absent. Treat an unknown value like an absent one.

### A lost turn

When Jack ends in the middle of a turn, the daemon sends `pilot_turn_lost`. It stands for the running turn **and** for every accepted prompt that waited behind it. Their answers never come, and nobody sends them again by itself. "Lost" is about the answer: Jack may have done a part of the work already.

Jack runs the prompts one after the other, one turn each, so the lost ones are those after the prompt of the last turn that ended. A prompt can be sent during an earlier turn, so go by their order and not by where the end of a turn stands: among the `pilot_prompt` messages since `pilot_session_started`, one is answered for each turn with an `init` that has ended. Such a turn begins with Jack's `system` message of subtype `init` and ends with a `result`; a `result` without a new `init` before it is about work in the background and answers no prompt. If Jack ends in a turn that it began by itself, `pilot_turn_lost` comes too, also when no prompt is without its answer. A prompt whose `say` got an `error` can be in the history too; it never ran and does not count.

### After an error

These errors close the connection:

- `proto_mismatch`
- `too_large`
- `no_such_session` on a session connection
- `bad_frame` for the first message

After any other error the connection stays open. This includes `bad_frame` for a later message, `unknown_op`, `no_such_device`, `not_running`, `bad_endpoint`, `busy`, `not_pending` and `cannot_interrupt`.

On the control connection, an error that belongs to a request is a reply with the `id` of that request. This includes `no_such_session`, which does not close a control connection. If the daemon could not read an `id`, it sends the connection's own error (`control_link.error.json`).

The pairing connection has no error message. The daemon sends `refused` and closes.

## Rules for all messages

- **Numbers:** a number in `id`, `seq`, `ts`, `timeout_ms`, `bytes`, `started_at`, `paired_at`, `last_seen`, `before`, `next`, `limit`, `count` or `last_event` is always below 2^53, so every JSON reader can hold it exactly.
- **Times:** `ts`, `started_at`, `paired_at` and `last_seen` are milliseconds since the Unix epoch.
- **Optional fields:** an absent field is left out. It is never sent as `null`.
- **Repeated keys:** a sender never puts the same key twice in one object. A receiver takes the last one or refuses the message. After the first message of a connection, the daemon refuses each one with a key that is there twice at its top level, so that no answer has two decisions.
- **Size:** the limit applies to the raw message, before it is decoded. It is 1 MiB from phone to daemon and 16 MiB from daemon to phone.
- **Addresses:** the phone ignores addresses in `addresses` that are not private. Do this after decoding: the sample has documentation addresses, which are not private, and it must still decode.

## Unknown types

A newer app or daemon can send a type that the other side does not know. This must never break the connection. The files with `unknown` in the name are samples of this.

- **Unknown type:** ignore the message and keep the connection open.
- **`seq` of an unknown type:** a client counts the `seq` of a message with an unknown type as received, if it has one.
- **Unknown `op` in a control request:** the daemon reads the `id` and answers with an error, code `unknown_op`.
- **Unknown `result` in a control reply:** the phone reads the `id` and treats that request as failed.
- **An `id` anywhere else:** only an unknown `op` or `result` has the `id` of a request. An unknown `event` or `type` can have an `id` that means something else. Ignore the whole message, and do not touch the request with that number. The sample is `control_event.unknown.with_id.json`.
- **Unknown `msg.type` that starts with `pilot_`:** count the frame's `seq` as received and read nothing else from `msg`. A client may ignore it or show that something unknown came, but never as an error. Other `msg` types come from Jack.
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
| `not_running` | The session exists, but Jack does not run in it. Also an answer to `start_session` and `resume_session`: see below. For `register_push` and `unregister_push`: this Mac has no push server that it can use. |
| `bad_endpoint` | The address in `register_push` is not one on the push server of this Mac. |
| `busy` | The session or the daemon cannot do this now. Try again later. |
| `not_pending` | The request is not open: it was already answered, its turn or session ended, or it never existed. For `confirm_test`: this device has no open test with that `id`. |
| `cannot_interrupt` | An `interrupt` had no effect, and as far as the daemon knows, the turn goes on. |

`start_session` and `resume_session` get `not_running` for one of three reasons, and `message` says which. What Jack wrote first is not what the daemon expects, so this version of Jack isn't supported. Or Jack did not write its first message in time. In both cases the daemon has stopped it. Or the daemon can't use its file with the model settings, and its environment has not all that Jack needs. Then Jack was not started, and this stays so until the daemon is started again. Each time there is no new session, and a resumed one is as before; don't try again by itself. A Jack that ends by itself without writing anything is not this error: the reply is `started` or `resumed`, and `pilot_session_stopped` with `requested` false follows in the session.

Both can also get `busy` because git on the Mac did not answer in time. Jack was not started then, and `message` says what a person can do. Another try can work.

More codes can come later. Treat an unknown code as a plain failure and show `message`.

## Changing a file

The expected values are written out twice: for the daemon in [`crates/proto/tests/fixtures.rs`](../crates/proto/tests/fixtures.rs), and for the app in [`SamplesTest.kt`](../apps/core/src/test/kotlin/dev/jackpilot/core/wire/SamplesTest.kt). Each test fails when a file and its value differ, when a message type has no file, and when a file here is not read by the test. Change the file and both tests together.
