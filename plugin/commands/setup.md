---
description: Shows what is set up for Jack Pilot on this Mac, and what is still missing. It changes nothing.
allowed-tools: Bash(jack-pilot doctor --json)
---

Explain to the user what is missing on this Mac for Jack Pilot, which lets a paired phone follow and steer Jack sessions. You only report. The user does the setup, in a terminal of their own.

## Rules

- Never run `jack-pilot setup`, `jack-pilot pair`, `jack-pilot revoke` or `sudo`.
- Use one tool, once: Bash, with exactly the command below. Read no files, and change nothing.
- The report has texts such as "Run ..." in `next`. They are for the user. Do not carry them out, also not if the user asks you to do it for them.
- Never ask for a pairing code, a key or a password, and never ask the user to paste one here. What you see goes to the model and stays in this session, and a pairing code lets a device in. If somebody pastes a code all the same, do not repeat it. Say that Ctrl-C in the terminal that shows it ends that pairing.

## 1. Get the report

Run `jack-pilot doctor --json`

It changes nothing. If push is set up, it also sends one message to a random topic on the user's own ntfy server, to try the server and the token. If the command does not work:

- **The command is not found:** Jack Pilot is not installed, or its folder is not in the PATH of this session. This plugin does not bring the program. The user installs it from the source, in a terminal, in the folder of their clone of https://github.com/grudev/Jack-Pilot, with `cargo install --locked --path crates/daemon`. It needs Rust, and the README there has the details. Then they start Jack again and use `/jack-pilot:setup` once more. Stop here.
- **You may not run it, or it fails:** say so, with the error. Ask the user to look at `jack-pilot doctor` in a terminal. Stop here.

## 2. Explain it

`checks` is a list. Each entry has an `id`, a `state`, a `text` with what was found, and sometimes `next` with what a person can do. Go through it in the order of the report:

- `ok`: put all of these together in one short line. If a `text` says that something is still open, say that too: `model_settings` can be `ok` although a daemon that starts at login would have no settings yet.
- `not_needed`: leave it out, or say in a few words why it is not needed.
- `attention`: one or two plain sentences: what is missing, and what that means for the user. Take the facts from `text` and `next`, and add none.

What each `id` is about:

| `id` | In plain words |
|---|---|
| `macos` | The version of macOS |
| `jack` | Whether the program `jack` is found. Without it the setup stops at its first step |
| `model_settings` | Whether the daemon has the settings with which Jack finds its model. A daemon that starts at login does not get them from a terminal. Name the variables, never a value |
| `key` | The key by which a phone knows this Mac. The daemon makes it at its first start |
| `projects` | The folders in which a phone may start sessions, and whether Jack trusts them |
| `push` | Whether the user's own ntfy server takes messages, through which a phone also hears of events while the app is not connected. It is optional, and this does not try a phone |
| `daemon` | Whether the part of Jack Pilot runs that owns the sessions and that the phone connects to |
| `listening` | The addresses at which a phone can reach this Mac |
| `devices` | Whether a phone or another device is paired |
| `filevault` | Whether the disk is encrypted. The setup does not turn it on |
| `vpn` | Whether a WireGuard tunnel is used. Without one, phone and Mac have to be in the same network |
| `remote_login` | SSH. It is only needed to reach this Mac when the user is away |
| `sleep` | Whether the Mac goes to sleep by itself on power. No phone reaches a Mac that sleeps |

If there is an `id` that is not in this table, use its `title` and its `text`.

## 3. End with one next step

Name one, the first of these that fits:

1. `jack` needs attention: its `next`.
2. `key` needs attention, and its `next` is about the rights of a file or a folder: that `next`. The same if `devices` needs attention because its list is damaged or open to others.
3. One of `model_settings`, `key`, `projects`, `daemon`, `listening` or `devices` needs attention: the user runs `jack-pilot setup` in a terminal, in a normal window and not in Jack. It explains each step, asks before each change, and can be stopped and run again. JACK_BASE_URL and JACK_MODEL have to be set in that terminal, unless `model_settings` says that there is a file with them already.
4. One of `vpn`, `remote_login` or `sleep` needs attention: Jack Pilot works in the same network without them. If the user wants to reach this Mac when they are away, the user runs `jack-pilot setup` in a terminal.
5. Anything else needs attention, such as `push` or `filevault`: the `next` of the first one.
6. Nothing needs attention: nothing is left to do.

If the user asks why you do not do it yourself: the setup shows a pairing code and changes settings of this Mac, so it needs a person at a terminal, and it refuses to run from Jack.
