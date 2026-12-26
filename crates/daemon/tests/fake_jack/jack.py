#!/usr/bin/python3
"""A stand-in for Jack: the same arguments and the same kind of messages, but no model.

It takes only the arguments that the daemon uses, and ends with an error for any other. As long as its
input is open it answers each prompt with a turn: an `init` message (the first one comes at the start),
what the script says, and a `result`.

The script is `script.json` beside this program: a list with one entry per turn, each a list of steps.
A turn without an entry repeats the prompt. The script can also be an object with two such lists: `first`
for the first Jack of a session, and `resumed` for every later one. With a text as `fails`, each later one
writes that to standard error and ends at once. With true as `saves_at_end`, the first one saves the
conversation when SIGTERM ends it, also in the middle of a turn. `init` changes the message at the start of
each Jack: an object has fields that replace its own, or remove them with null, a text is a line in its
place, and with false there is none. `init_after` is how many seconds each Jack waits before it. With a
number as `server`, each Jack first starts a command like an MCP server: it runs this many seconds in its own
session, ignores SIGTERM, and its number is added to `servers` beside the script. The steps:

  {"say": "text"}         a message with this text
  {"many": 1000}          this many messages, with their numbers from 0 on as text
  {"long": 1000}          a message with a text of this length
  {"raw": "text"}         a line as it is; "\\udcff" becomes the byte ff, which is not UTF-8
  {"stderr": "text"}      text for standard error
  {"wait": 0.5}           nothing, for this many seconds
  {"child": 60}           a command in its own session that runs this many seconds; says its number
  {"ignore_term": true}   from now on SIGTERM does nothing
  {"crash": 9}            death by this signal, in the middle of the turn
  {"exit": 1}             an exit with this code, in the middle of the turn
  {"unsaved": 0.5}        only as the first: this many seconds before the prompt is in the conversation
  {"background": "text"}  one more `result` after the turn's own, as for work in the background

Like Jack, it keeps each conversation from its first prompt on, in a file in Jack's settings folder. It goes
on only with one that is there, and begins only one that is not.

Every prompt that arrives is added to `received` beside the script, one JSON string per line. Every Jack
that runs a session is added to `started`, with its number and whether it goes on with one.
"""

import argparse
import json
import os
import queue
import signal
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))


def emit(message):
    write(json.dumps(message, separators=(",", ":")))


def write(line):
    sys.stdout.buffer.write(line.encode("utf-8", "surrogateescape") + b"\n")
    sys.stdout.buffer.flush()


def say(text):
    content = [{"type": "text", "text": text}]
    emit({"type": "assistant", "message": {"role": "assistant", "content": content}})


def result(text, subtype="success"):
    emit({"type": "result", "subtype": subtype, "is_error": subtype != "success", "result": text})


def open_files():
    found = []
    for fd in range(256):
        try:
            os.fstat(fd)
            found.append(fd)
        except OSError:
            pass
    return found


def serve(seconds):
    null = subprocess.DEVNULL
    # The new process keeps what its parent ignores.
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    server = subprocess.Popen(
        ["/bin/sleep", str(seconds)], stdin=null, stdout=null, stderr=null, start_new_session=True
    )
    signal.signal(signal.SIGTERM, signal.SIG_DFL)
    with open(os.path.join(HERE, "servers"), "a") as file:
        file.write(f"{server.pid}\n")


def play(steps):
    """Returns the texts of the results that come after the turn."""
    later = []
    for step in steps:
        ((what, value),) = step.items()
        if what == "say":
            say(value)
        elif what == "many":
            for number in range(value):
                say(str(number))
        elif what == "long":
            say("x" * value)
        elif what == "raw":
            write(value)
        elif what == "stderr":
            sys.stderr.write(value)
            sys.stderr.flush()
        elif what == "wait":
            time.sleep(value)
        elif what == "child":
            null = subprocess.DEVNULL
            command = ["/bin/sleep", str(value)]
            child = subprocess.Popen(
                command, stdin=null, stdout=null, stderr=null, start_new_session=True
            )
            say(f"child {child.pid}")
        elif what == "ignore_term":
            signal.signal(signal.SIGTERM, signal.SIG_IGN)
        elif what == "crash":
            os.kill(os.getpid(), value)
        elif what == "exit":
            os._exit(value)
        elif what == "background":
            later.append(value)
        else:
            sys.exit(f"unknown step {what}")
    return later


def prompt_of(line):
    try:
        message = json.loads(line)
        assert message["type"] == "user" and message["message"]["role"] == "user"
        return "".join(part["text"] for part in message["message"]["content"])
    except (ValueError, KeyError, TypeError, AssertionError):
        return ""


def session(args, files):
    try:
        with open(os.path.join(HERE, "script.json")) as file:
            script = json.load(file)
    except FileNotFoundError:
        script = []
    id = args.session_id or args.resume
    with open(os.path.join(HERE, "started"), "a+") as file:
        file.seek(0)
        later = any(json.loads(line)["session"] == id for line in file)
        me = {"pid": os.getpid(), "session": id, "resumed": bool(args.resume)}
        file.write(json.dumps(me) + "\n")
    saves_at_end = False
    first_init = {}
    init_after = 0
    if isinstance(script, dict):
        first_init = script.get("init", {})
        init_after = script.get("init_after", 0)
        if "server" in script:
            serve(script["server"])
        saves_at_end = not later and script.get("saves_at_end", False)
        if later and "fails" in script:
            sys.exit(script["fails"])
        script = script["resumed" if later else "first"]

    config = os.environ.get("JACK_CONFIG_DIR") or os.path.expanduser("~/.jack")
    folder = os.path.join(config, "projects", os.getcwd().replace("/", "-"))
    os.makedirs(folder, exist_ok=True)
    conversation = os.path.join(folder, f"{id}.jsonl")
    if args.resume and not os.path.exists(conversation):
        sys.exit(f"No conversation found with session ID: {id}")
    if args.session_id and os.path.exists(conversation):
        sys.exit(f"Error: Session ID {id} is already in use.")

    def terminated(*_):
        if saves_at_end:
            with open(conversation, "a") as file:
                file.write(json.dumps({"type": "user", "text": ""}) + "\n")
        result("", "error_during_execution")
        os._exit(143)

    signal.signal(signal.SIGTERM, terminated)

    def init(changes):
        message = {
            "type": "system",
            "subtype": "init",
            "cwd": os.getcwd(),
            "session_id": id,
            # Not in Jack's own message.
            "open_files": files,
            "name": args.name,
        }
        message.update(changes)
        emit({name: value for name, value in message.items() if value is not None})

    time.sleep(init_after)
    if isinstance(first_init, str):
        write(first_init)
    elif first_init is not False:
        init(first_init)
    # Like Jack, read ahead during a turn.
    prompts = queue.Queue()

    def read():
        for line in sys.stdin.buffer:
            with open(os.path.join(HERE, "received"), "a") as file:
                file.write(json.dumps(prompt_of(line)) + "\n")
            prompts.put(line)
        prompts.put(None)

    threading.Thread(target=read, daemon=True).start()
    turn = 0
    while (line := prompts.get()) is not None:
        text = prompt_of(line)
        if not text:
            emit({"type": "error", "code": "stdin_skipped", "message": "not a user frame"})
            continue
        steps = script[turn] if turn < len(script) else [{"say": f"You said: {text}"}]
        if steps and "unsaved" in steps[0]:
            time.sleep(steps[0]["unsaved"])
            steps = steps[1:]
        with open(conversation, "a") as file:
            file.write(json.dumps({"type": "user", "text": text}) + "\n")
        if turn > 0:
            init({})
        turn += 1
        later = play(steps)
        result(f"turn {turn}")
        for text in later:
            time.sleep(0.2)
            result(text)


def main():
    files = open_files()
    if sys.argv[1:] == ["--version"]:
        print("jack 1.2.3")
        return
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("--plugin-dir")
    parser.add_argument("--dump-hooks", action="store_true")
    parser.add_argument("--dump-mcp", action="store_true")
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--print", action="store_true")
    parser.add_argument("--verbose", action="store_true")
    parser.add_argument("--input-format", choices=["stream-json"])
    parser.add_argument("--output-format", choices=["stream-json"])
    parser.add_argument("--permission-mode", choices=["default"])
    parser.add_argument("--name")
    which = parser.add_mutually_exclusive_group()
    which.add_argument("--session-id")
    which.add_argument("--resume")
    args = parser.parse_args()
    if args.dump_hooks:
        with open(os.path.join(args.plugin_dir, "hooks", "hooks.json")) as file:
            print(file.read())
    elif args.dump_mcp:
        print("[]")
    elif args.input_format and args.output_format and (args.session_id or args.resume):
        session(args, files)
    else:
        parser.error("this is not how the daemon starts a session")


main()
