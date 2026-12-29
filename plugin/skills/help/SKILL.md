---
name: help
description: Answers questions about Jack Pilot, the program that lets a paired phone follow and steer the Jack sessions on a Mac. Use it when the user asks how to pair a phone, what to do about a lost phone, what the phone may do, when it gets a notification, what push is and what it needs, why the phone can't reach the Mac, why Jack can't start in a session from the phone, or how to undo the setup.
---

# Help with Jack Pilot

Answer from this text, in plain words, and only what was asked. If the answer is not here, say so. For the state of this Mac, name `/jack-pilot:setup`: it reports what is missing and changes nothing.

## Rules

- Never run `jack-pilot setup`, `jack-pilot pair`, `jack-pilot revoke` or `sudo`.
- All commands here are for the user, in a terminal of their own and not in Jack. Those that change which devices are trusted, or settings of the Mac, refuse to run from Jack.
- Never ask for a pairing code, a key or a password, and never ask the user to paste one here. What you see goes to the model and stays in this session, and a pairing code lets a device in.

## Pairing a phone

1. The daemon has to run. The setup installs it.
2. At the Mac, the user runs `jack-pilot pair` in a terminal. It shows a code as a picture and as text. The last step of the setup does the same.
3. In the app, the user taps "Scan code", or pastes the text there. A computer can be paired too, with `jack-pilot-client`.
4. The app shows the key of the Mac. It must be the one that the terminal shows. Then the user taps "Pair this phone".
5. The terminal asks whether to allow the phone, and shows the phone's key. It must be the one that the app shows. Only the letter y is a yes. The question ends after a minute.

The code works once, for 5 minutes. Nobody else may see it. A device that was paired before is recognized, and nothing changes.

**The test in the setup.** After the pairing, the setup sends a test message and a test notification. The app confirms each one that it could show, and so does `jack-pilot-client listen`. If the setup says that the device is connected but did not answer, there are two usual reasons. An older app does not know the test. And the app does not confirm a notification while Android does not allow it to show any. That is so on a new phone, because the app asks for it only when its first session runs. The user can allow notifications for Jack Pilot in Android's settings and answer "Try again?" with y. The phone is paired all the same, and a no ends the setup well.

## A lost phone

1. The user runs `jack-pilot devices` in a terminal, which lists the paired devices with their names and fingerprints.
2. The user runs `jack-pilot revoke <name>` in a terminal. That device is not trusted any more, and its connections close at once. It also works while the daemon does not run. If two devices have the same name, the fingerprint names one.

Another paired phone can do it too, under "Devices" in the app. The sessions go on. If the phone also had access to a VPN, its administrator has to take that away. If it had push, its account on the user's ntfy server should be switched off too. Any paired device can remove any other one, so a stolen phone could do that too: it is best to be quick, and to do it at the Mac.

## A new device that the user does not know

When a device is paired, the other paired devices are told: the app shows its name, its key and the time, and so does `jack-pilot-client listen`. One that was not connected hears of it when it connects again, if the new device is still in the list and was paired in the last 30 days. The Mac cannot know who confirmed a pairing: any program that runs as the user can do it. So this makes such a pairing visible, not impossible. If the user does not know the device, they remove it like a lost phone.

## What the phone may do

It can see the names of the project folders that were chosen on the Mac, start, resume, rename and stop sessions there, send prompts and read what happens in the sessions. It can list and remove paired devices, and read the audit log. With a Jack that has `--bridge-fd`, a command can go on after its session was stopped. The steps to end it are at the end of this section.

It can't choose folders, pair a device or change the setup. And today:

- **With a released Jack, nobody can approve or answer anything.** Jack asks before it runs a shell command. A released Jack can't pass that question on, so it refuses shell commands by itself. It needs a Jack with the option `--bridge-fd`, which no released one has.
- **With such a Jack**, the app can approve, deny and answer. For a yes, Android asks for the fingerprint, or for the screen lock on a phone where no fingerprint and no equally strong face is set up. A paired computer can do it in `jack-pilot-client chat`, or with the commands `approve`, `deny` and `answer` of `jack-pilot-client`. A command that somebody approves can do whatever the user can do on this Mac, so they should approve only what they understand. It could also let in a device of its own, or use the key of a terminal client on this Mac, and approve later requests with it. So it is good to look at the list of devices now and then, with `jack-pilot devices`.
- **Interrupting Jack in the middle of its work** needs such a Jack too. Then the app has Stop in the chat, and `jack-pilot-client` has Ctrl-C in its chat and the command `interrupt`. With any Jack, the phone can stop the whole session.
- **A stop can have no effect.** The Jack that this was tried with doesn't stop a turn that it began by itself, which can happen when a command in the background has ended. It may also refuse a stop for a moment right after a prompt, and another one works then. The app and `jack-pilot-client` say that the stop had no effect. A request that was open is denied then, unless somebody has answered it, and Jack may ask again. Stopping the session ends the turn, but a command that runs may go on: the steps to end it are below.
- **An approved command can outlast both.** Jack can move one that has run for about 15 seconds to the background, and there it goes on, also after an interrupt. Stopping the session doesn't end a running command either: it goes on until it ends by itself, or until the user ends it with the steps below.
- Approvals, answers, Stop, notifications and push have not been tried on a real phone yet.

Jack does change files in the folder of the session without asking, and MCP tools run without asking. A guard refuses calls of Jack's file tools that would change files which can start commands later, such as those in `.jack` and `.git`, and it keeps these tools out of Jack Pilot's own folder. It refuses before Jack asks anybody, so no answer lifts that.

An approved command can go on after its session was stopped. If the user wants to end it, show these steps, and never run the `kill` yourself. The user stops the session first. Then, in a terminal on the Mac, `ps -axwwo ppid,pgid,etime,command | awk '$1 == 1 && /[_]_jack_bash_/ {print $2, $3, $4}'` lists what is left. Each line is a command of Jack that no Jack waits for any more. The first number is its group, and the second says how long it has run. With that number in place of `<group>`, `lsof -a -g <group> -d cwd` shows the names of its programs, and the folder that they work in. The user goes on only if both are what they expect. Then `kill -- -<group>` ends all programs of that group at once. The user copies the number from the list and checks it before they press Return. It is never 1: `kill -- -1` would end all their programs. After that, the line is gone from the list. No line doesn't mean that nothing runs: a program that the command itself put into the background, with `&`, may be missing from the list. `lsof -d cwd | grep <folder of the project>` shows every program that works in that folder, the user's own ones too. If they are sure which one it is, `kill <PID>` with the number after its name ends it.

## Notifications

The app tells the user when Jack is done or hit a problem, with any Jack. That Jack has a question is told only with a Jack that has `--bridge-fd`. On a locked screen the notification has the name of the session, or only "Jack is done" if Android hides private things there. Commands, questions, projects and results are in neither.

If none comes:

- The app is only connected while it is open on the screen, or while a session is active that this phone started, resumed or opened. Without push, the user hears nothing until it connects again. Then it tells what it missed, as far as the Mac still has it.
- With push, Android may stop the ntfy app, unless its battery setting is "Unrestricted". Push brings only the notifications about a session, not the one about a new device.
- Android may cut the connection while the phone sleeps, unless the app is allowed to stay connected. The app asks for that.
- Notifications may be off for the app in Android's settings, or the session may be muted in its menu on the home screen.
- There is none for a session whose chat is on the screen, and none for a turn or a session that somebody stopped.

## Push

Push is optional, and everything else works without it. With it, the phone also hears while the app is not connected that Jack is done or hit a problem. That Jack has a question comes only with a Jack that has `--bridge-fd`. Nobody has tried push with a real phone yet.

It needs:

- An ntfy server of the user's own, such as `https://ntfy.example.internal`, that the Mac and the phone can both reach. The public ntfy server is refused. Anonymous write access is not needed.
- An account there for the Mac, with an access token. It only has to write to topics that begin with `up`.
- An account there for the phone, with a name and a password. It only has to read these topics.
- The ntfy app from F-Droid on the phone.

On the Mac, the user runs `jack-pilot setup` in a terminal, which has a step for push and asks for the address and the token. Never ask for the token here. After that, once the app is connected, the menu on its home screen has "Push", which leads through the steps on the phone up to "Switch on".

The Mac encrypts each event for the phone. The ntfy server can read neither the name of the session nor what happened. It still sees that something was sent, when, and to which topic. A push decides nothing: it answers no question and starts nothing on the Mac. It can be late or missing, and the app catches up when it connects again.

`jack-pilot doctor` tries the server and the token with one message to a random topic. It does not try whether a phone gets a push.

A version of Jack Pilot from before push can't read `config.json` once push is set up, nor `devices.json` once a phone has switched push on. Before the user installs such a version, they tap "Switch off" under "Push" in the app of each such phone, while it is connected. Then they delete the part `push` from `config.json` in `~/.jack-pilot`.

## What trust means

A session only starts in a folder that Jack trusts. Jack reads the settings, hooks, MCP servers, skills and `JACK.md` of such a project, and can start the programs that they name. A link in the project can also bring in files from outside it, Jack Pilot's own included. So only trust a project whose contents you know.

## The phone can't reach the Mac

Go through these in order:

1. **Is the daemon running?** `jack-pilot doctor` in a terminal says it, and at which addresses it listens. If it does not run, the user runs `jack-pilot setup` in a terminal, which starts it.
2. **Is the Mac awake?** No phone reaches a Mac that sleeps. While Jack works, the daemon keeps it awake, but closing the lid can still put it to sleep.
3. **Are both in the same network?** Without WireGuard they have to be. Some networks, such as those for guests, keep devices apart.
4. **With WireGuard:** is the tunnel on, on the Mac and on the phone? The daemon only listens on the tunnel's address if the setup has saved it. The administrator of the VPN has to let phones reach this Mac on TCP 47600 for sessions and TCP 47601 for pairing, unless other ports are in `config.json`.
5. **The firewall of macOS:** see System Settings > Network > Firewall, and allow `jack-pilot` there. macOS can ask again after an update.
6. **Was the phone removed?** Then the app says so, and it has to be paired again.

`daemon.log` in `~/.jack-pilot` says more. The setup tries each address itself and leaves a line "TLS handshake failed" for it. Those lines are harmless.

## Jack can't start in a session from the phone

- **The model settings:** a daemon that starts at login does not get JACK_BASE_URL, JACK_MODEL and JACK_API_KEY from a terminal. The setup can keep them. The user sets them in a terminal, and then the user runs `jack-pilot setup` in that same terminal. JACK_PROVIDER is not kept, so a model that needs it may not work.
- **Trust:** Jack has to trust the folder. The step for the project folders can do that, after a yes.
- **An MCP server that does not answer:** Jack then says nothing in time and is stopped. Starting `jack` in that folder, in a terminal, can show which server it is.
- **The version of Jack:** the app then says that this version is not supported yet.
- **`jack` is not found:** the daemon looks for it in the folder where the setup found it. If it has moved, the setup has to run again.

## Undoing the setup

The user runs `jack-pilot setup --undo` in a terminal. It takes back what the setup changed, the newest first, and can be stopped and run again.

- Paired devices stay trusted: they can connect as soon as a daemon runs. The undo says so on the way, and only for those that the setup itself paired. `jack-pilot devices` lists all of them. If a phone has switched push on, its address for push stays with it in `devices.json`. Without a push server, nothing is sent there.
- Of push, the undo takes the address of the ntfy server out of `config.json`, or puts back the one from before the setup. It asks before it deletes the access token. A token from before the setup was not kept and can't come back.
- The key of the Mac, the logs, `config.json` and `events.json` stay in `~/.jack-pilot`. `events.json` has the names of sessions. The undo says so when it removes the daemon, and shows how to delete them.
- So its last line can say that nothing is left to undo, although a phone is still paired.
- At the end it lists what else is left, for example a change that the user chose to keep, or files of a change to SSH that never began. If it shows a command that deletes such files, that command is for right then and not to be kept.
- If the setup was stopped while it had the daemon off, the next run starts it again, or says that it is off and how to start it. The undo removes the daemon that the setup installed, so that one stays off. Only if a launchd agent from before the setup is left, the undo starts that one again, or says how to start it.
- After a change to SSH that nobody has confirmed, the old settings come back by themselves after a little less than 5 minutes.
