---
name: help
description: Answers questions about Jack Pilot, the program that lets a paired phone follow and steer the Jack sessions on a Mac. Use it when the user asks how to pair a phone, what to do about a lost phone, what the phone may do, why the phone can't reach the Mac, why Jack can't start in a session from the phone, or how to undo the setup.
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

**The test in the setup.** After the pairing, the setup sends a test message and a test notification. Today's app reads them but does not confirm them yet, so the setup says that the device is connected but did not answer, and that an older app does not know the test. It says that for the newest app too. The phone is paired all the same, and a no to "Try again?" ends the setup well. `jack-pilot-client listen` confirms both tests.

## A lost phone

1. The user runs `jack-pilot devices` in a terminal, which lists the paired devices with their names and fingerprints.
2. The user runs `jack-pilot revoke <name>` in a terminal. That device is not trusted any more, and its connections close at once. It also works while the daemon does not run. If two devices have the same name, the fingerprint names one.

Another paired phone can do it too, under "Devices" in the app. The sessions go on. If the phone also had access to a VPN, its administrator has to take that away. Any paired device can remove any other one, so a stolen phone could do that too: it is best to be quick, and to do it at the Mac.

## What the phone may do

It can see the names of the project folders that were chosen on the Mac, start, resume, rename and stop sessions there, send prompts and read what happens in the sessions. It can list and remove paired devices, and read the audit log.

It can't choose folders, pair a device or change the setup. And today:

- **Nobody can approve anything from the phone yet.** Jack asks before it runs a shell command. A released Jack can't pass that question on, so shell commands are refused. It needs a Jack with the option `--bridge-fd`. With one, a paired computer can answer in `jack-pilot-client chat`, but the phone app can't yet. A command that somebody approves can do whatever the user can do on this Mac, so they should approve only what they understand. It could also let in a device of its own, or use the key of a terminal client on this Mac, and approve later requests with it. So it is good to look at the list of devices now and then, with `jack-pilot devices`.
- It can't interrupt Jack in the middle of its work. That needs such a Jack too, and then only `jack-pilot-client` can do it. The phone can stop the session.
- There is no notification when Jack is done.

Jack does change files in the folder of the session without asking, and MCP tools run without asking. A guard refuses calls of Jack's file tools that would change files which can start commands later, such as those in `.jack` and `.git`, and it keeps these tools out of Jack Pilot's own folder. It refuses before Jack asks anybody, so no answer lifts that.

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

- Paired devices stay trusted: they can connect as soon as a daemon runs. The undo says so on the way, and only for those that the setup itself paired. `jack-pilot devices` lists all of them.
- The key of the Mac, the logs and `config.json` stay in `~/.jack-pilot`. The undo says so when it removes the daemon, and shows how to delete them.
- So its last line can say that nothing is left to undo, although a phone is still paired.
- At the end it lists what else is left, for example a change that the user chose to keep, or files of a change to SSH that never began. If it shows a command that deletes such files, that command is for right then and not to be kept.
- If the setup was stopped while it had the daemon off, the next run starts it again, or says that it is off and how to start it. The undo removes the daemon that the setup installed, so that one stays off. Only if a launchd agent from before the setup is left, the undo starts that one again, or says how to start it.
- After a change to SSH that nobody has confirmed, the old settings come back by themselves after a little less than 5 minutes.
