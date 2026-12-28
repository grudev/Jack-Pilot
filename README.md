# Jack Pilot

Follow and steer the Jack sessions on your Mac from your Android phone, over your own network.

Jack is a coding agent for the command line. Jack Pilot adds a small daemon on the Mac that starts Jack and keeps its sessions. The phone only connects to it. If the phone loses its connection, the work on the Mac goes on, and the phone catches up later. The phone sees only the sessions that Jack Pilot started, not one that you started yourself in a terminal.

> **This is early.** Nobody has run the whole setup on a real Mac yet: its steps are tested one by one and together on a pretend Mac. There are no releases, so you build everything from source. Read [what doesn't work yet](#what-doesnt-work-yet) before you start.

## What you need

- **A Mac** with Jack. Jack Pilot is tested with Jack 0.2.5175. It also starts other versions, but if the first message of one doesn't have the expected form, it stops that Jack and says that this version isn't supported yet.
- **An Android phone** with Android 13 or newer. There is no app for iPhones. A second computer can stand in for the phone, with the terminal client.
- **The same network for both**, or a WireGuard VPN that somebody already runs. Jack Pilot makes no VPN keys and sets up no VPN server.
- **To build:** Rust 1.89 or newer. For the app also a JDK (our checks use 21) and the Android SDK with platform 36.

## Install

```sh
git clone https://github.com/grudev/Jack-Pilot
cd Jack-Pilot
cargo install --locked --path crates/daemon
```

This installs the program `jack-pilot` into `~/.cargo/bin`, which has to be in your `PATH`.

**The app.** With `ANDROID_HOME` set to your Android SDK, and the phone connected with USB debugging on:

```sh
cd apps
./gradlew :android:assembleDebug
adb install android/build/outputs/apk/debug/android-debug.apk
```

This is a debug build, with a few extra screens for testing.

**The terminal client**, for a second computer in place of a phone:

```sh
cargo install --locked --path crates/cli-client
```

## The plugin for Jack (optional)

The plugin explains inside Jack what is set up and what is missing. It doesn't contain the program, and it changes nothing. In the folder of the clone:

```sh
jack plugin install plugin
jack plugin enable jack-pilot
```

You need both commands: installing alone doesn't enable it. Then start a new Jack session.

- `/jack-pilot:setup` runs `jack-pilot doctor --json`, explains the report and names the next step.
- Questions such as "How do I remove a lost phone?" are answered by its help skill.

The plugin tells Jack never to run the setup, a pairing or `sudo`, and `jack-pilot` refuses to run its setup, `pair` and `revoke` from Jack. The reason: whatever Jack sees goes to its model, and a pairing code must not end up there. **Never paste a pairing code into Jack.**

Jack keeps a copy of the plugin. After a `git pull`, replace that copy:

```sh
jack plugin disable jack-pilot
jack plugin uninstall jack-pilot
jack plugin install plugin
jack plugin enable jack-pilot
```

## Set up the Mac

Run this in a normal terminal window, not in Jack:

```sh
jack-pilot setup
```

If Jack finds its model through `JACK_BASE_URL`, `JACK_MODEL` and `JACK_API_KEY`, use a terminal in which they are set.

Each step says what it will do, and nothing changes without your yes. Only the letter `y` is a yes. Commands that need an administrator are shown before they run. You can stop with Ctrl-C at any time and run it again: it goes on where it stopped.

1. **This Mac.** Looks at macOS, Jack and FileVault, and changes nothing. Without Jack the setup stops here. If FileVault is off, it says what that means and asks whether to go on.
2. **WireGuard.** Looks for a tunnel and asks whether it is your WireGuard. If you know the address of the gateway, it can check whether the gateway answers. Then the daemon also listens on the address of the tunnel. Without a tunnel, it lists what to ask the administrator of your VPN for and goes on with the local network.
3. **SSH** (optional). See [below](#the-ssh-step). First the setup asks whether you will need to reach this Mac when you are away. After a no, it leaves out this step and the next one.
4. **Sleep** (optional). Keeps the Mac from going to sleep by itself while it is on power. Nothing changes on battery, and closing the lid can still put it to sleep.
5. **Project folders.** You choose the folders in which the phone may start sessions. If Jack doesn't trust one yet, the setup asks whether it should. Read [what trust means](#what-trust-means) first.
6. **Daemon.** Installs a launchd agent that starts the daemon at each login, and again after a crash. It runs a copy of the program in `~/.jack-pilot/bin`. A daemon that starts at login doesn't get the variables of your terminal, so the setup offers to keep the three model settings in a file that only your user can read. At the end it checks that the daemon answers on its addresses. If the firewall of macOS is on, macOS may ask whether `jack-pilot` may accept incoming connections: the answer is Allow, or no phone gets through.
7. **Pair a device and test it.** Shows a pairing code, asks before the device is trusted, and sends it a test message and a test notification. See [Pairing](#pairing).

Three things to know:

- **`JACK_PROVIDER` isn't kept** for the daemon. If it is set, the setup says so. If your model needs it, sessions of the daemon may fail.
- **`daemon.log`** in `~/.jack-pilot` gets a line "TLS handshake failed" for each address that the setup checks. These lines are harmless.
- **After an update** of the source, run `cargo install` and then `jack-pilot setup` again. It offers to replace the daemon's copy of the program.

### The SSH step

This step is for reaching the Mac itself when the app isn't enough. It lets SSH accept only keys, no passwords, and only logins of your own account from private IPv4 addresses that you choose. It adds one file, `050-jack-pilot.conf`, to `/etc/ssh/sshd_config.d`. It doesn't turn Remote Login on, and it removes no key.

**Be at the Mac when you do this for the first time**, and have another device ready that can log in with a key:

1. Before the change, the setup starts a small job of macOS that brings the old settings back after a little less than 5 minutes.
2. After the change, open a **new** SSH session from the other device and run the command there that the setup shows. A session from before the change doesn't count.
3. Without this confirmation the old settings come back by themselves, also if the window of the setup is closed.

If you have SSH rules of your own, or if other accounts may use SSH, the setup says so and leaves SSH as it is. It does the same on a Mac without the clock that the way back needs, for example a virtual one.

## Pairing

The last step of the setup pairs a device. To pair another one later, run `jack-pilot pair` in a terminal at the Mac. The daemon has to be running.

1. The terminal shows a code, as a picture and as text. It works once, for 5 minutes. Show it to nobody.
2. In the app, tap **Scan code**, or paste the text. The app then shows the key of the Mac, which has to be the one that the terminal shows. Tap **Pair this phone**. On a computer, run `jack-pilot-client pair` and paste the text.
3. The device shows its own key, and the terminal asks whether to allow the device with this key. Compare the two, and type `y` if they are the same. The question ends after a minute.

**The test in the setup.** A device is paired after step 3, but only the terminal client confirms the test today:

- **Terminal client:** run `jack-pilot-client listen` on it. It shows and confirms the message and the notification.
- **Phone:** the app reads the test but doesn't confirm it yet. So the setup says that the device is connected, but did not answer, and that "an older app does not know the test". It says so for the newest app too. Your phone is paired all the same. Answer the question "Try again?" with Enter, and the setup ends well.

**A lost phone:** remove it at once.

```sh
jack-pilot devices          # the paired devices, with their names and fingerprints
jack-pilot revoke <name>    # its connections close, and it can't connect again
```

You can also do this in the app of another paired phone. If the lost phone had access to your VPN, ask its administrator to take that away.

## See what is set up

```sh
jack-pilot doctor
```

This reports the state of each part and what to do next. It changes nothing. `--json` gives the same report for programs.

## Undo the setup

```sh
jack-pilot setup --undo
```

This takes back what the setup changed, the newest first. You can stop it and run it again.

Two things stay, and the undo says so on the way, not at the end:

- **Paired devices** stay trusted: they can connect as soon as a daemon runs. The undo only mentions those that the setup itself paired. See all of them with `jack-pilot devices` and remove one with `jack-pilot revoke`.
- **The key of this Mac, the logs and `config.json`** stay in `~/.jack-pilot`. When the undo removes the daemon, it says so and shows how to delete them.

So the last line can say that nothing is left to undo, although your phone is still paired.

At the end the undo lists what else is left, for example a change that you chose to keep, or **files of an SSH change that never began**, after a stopped setup. For these files it shows, where that is safe, the command that deletes them. Run it right then, and don't keep it for later.

If you stopped the setup while it had the daemon off for a moment, the next `setup` starts the daemon again, or says that it is off and how to start it. `setup --undo` removes the daemon that the setup installed, so that one stays off. Only if a launchd agent from before the setup is left, the undo starts that one again, or says how to start it.

## Security

- **Each device has a key of its own.** You approve it once, at the Mac. The phone keeps its key in the Android Keystore. Being in your network or VPN is not enough to connect.
- **Both sides prove their key** on every connection, with TLS 1.3. The phone knows the key of the Mac from the pairing code.
- **Private addresses only.** The daemon refuses to listen on a public address or on all interfaces at once.
- **No outside service.** Jack Pilot contacts none while it runs: no account, no relay, no telemetry. Jack itself still talks to the model that you gave it.
- **Shell commands are refused in these sessions.** Jack asks before it runs one, and a released Jack can't pass that question on. That needs a Jack with the option `--bridge-fd`: see [below](#with-a-jack-that-has---bridge-fd).
- **Files and MCP tools:** Jack changes files in the folder of the session without asking, and it uses the tools of its MCP servers without asking. A guard refuses calls of Jack's file tools that would change files which can start commands later, such as those in `.git` and `.jack`. It also keeps these tools out of `~/.jack-pilot`. The guard refuses before Jack asks anybody, so no answer lifts that.
- **Every paired device has the same rights.** Each can start and stop sessions, send prompts and remove any other device. With a Jack that has `--bridge-fd`, each may also answer what Jack asks. So revoke a lost phone at once.
- **The audit log** in `~/.jack-pilot` keeps each prompt from a device in full, with a password if you typed one into it. An answer of a device to a request is written there too, with the whole command or question, before Jack gets it. An answer that Jack did not get can be missing, for example one that came too late. Jack Pilot shortens neither prompts nor answers there.

### What trust means

Sessions only start in folders that Jack trusts. Jack reads the settings, hooks, MCP servers, skills and `JACK.md` of a trusted project, and it can start the programs that they name. A link in such a project can also bring in files from outside it, Jack Pilot's own included. **So only trust a project whose contents you know.**

### With a Jack that has `--bridge-fd`

No released Jack has this option. With a released one, `jack-pilot-client chat` says at the start of a session that approvals and interrupts are not available. With one that has the option:

- **Approvals:** Jack asks before it runs a shell command, and waits. A paired device answers with the terminal client, in `jack-pilot-client chat` or with its commands `approve` and `deny`. Questions that Jack asks are answered in that chat too, or with `answer`. The first answer that Jack takes counts. It is in the audit log with the whole command or question.
- **Interrupting:** Ctrl-C in that chat, or `jack-pilot-client interrupt`, stops the turn that runs when the interrupt reaches Jack. That can be the turn of the next prompt already, also of one from another device. A command that has run for about 15 seconds by then may go on running, because Jack moves it to the background.
- **The phone app** can do none of this yet.
- **Not fully tested yet:** automatic tests approve, deny, answer and interrupt with the terminal client, the daemon and a real Jack that has this option. They use a scripted model, and everything runs on one Mac as the same user. The check with the terminal client on another account or another machine is still open: a person has to do it. A check with a real model is still open too.

**A command that you approve runs as you.** It can do what you can do on this Mac. It could also let in a device of its own, or use the key of a terminal client on the same Mac, and approve later requests with it. So approve only what you understand, and look at the list of devices now and then with `jack-pilot devices`.

## What doesn't work yet

- **Approvals and questions:** you can't allow a shell command or answer a question. That needs a Jack with the option `--bridge-fd`, which no released one has, and even then it works only [with the terminal client](#with-a-jack-that-has---bridge-fd), not in the app.
- **Notifications:** the phone doesn't tell you when Jack is done or needs you.
- **Interrupting:** you can stop a session, but not a single answer. The same holds here: it needs such a Jack and the terminal client.
- **The test of the setup** isn't confirmed by the app, see [Pairing](#pairing).
- **Away from home** you need a WireGuard that somebody else runs. Without one, phone and Mac have to be in the same network.
- **After a restart** of the Mac nothing runs until you have logged in.

## If something doesn't work

**The phone can't reach the Mac**
1. Run `jack-pilot doctor`. It says whether the daemon runs, and on which addresses.
2. Is the Mac awake? No phone reaches one that sleeps.
3. Are both in the same network, or is WireGuard on, on both? The VPN has to let the phone reach the Mac on TCP 47600 for sessions and TCP 47601 for pairing.
4. Is `jack-pilot` allowed in System Settings > Network > Firewall?

**Jack can't start in a session**
- The daemon has no model settings: run the setup in a terminal in which they are set.
- Jack doesn't trust the folder: run the setup again and choose it.
- An MCP server doesn't answer: start `jack` in that folder in a terminal, and see which one it is.

## The code

| Folder | What is in it |
|---|---|
| `crates/daemon` | The daemon and the setup, `jack-pilot` |
| `crates/cli-client` | The terminal client, `jack-pilot-client` |
| `crates/proto` | The messages, the keys and the pairing code |
| `apps` | The Android app, in Kotlin |
| `fixtures` | Sample messages that both sides are tested with, and the [description of the protocol](fixtures/README.md) |
| `plugin` | The plugin for Jack. `plugin/check.sh` looks for known wordings that would tell Jack to run the setup, a pairing or `sudo`. It can't catch every one |

```sh
cargo test --workspace --locked
cd apps && ./gradlew test
```

[MIT License](LICENSE)
