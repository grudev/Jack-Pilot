#!/usr/bin/python3
"""A stand-in for Jack: the same arguments and the same kind of messages, but no model.

It takes only the arguments that the daemon uses, and ends with an error for any other. As long as its
input is open it answers each prompt with a turn: an `init` message (the first one comes at the start),
what the script says, and a `result`. With `--bridge-fd` it writes each message to that line too, after
standard output and with its fields sorted, and does there what Jack does: it answers `hello`, asks, and takes
answers and interrupts.

The script is `script.json` beside this program: a list with one entry per turn, each a list of steps.
A turn without an entry repeats the prompt. The script can also be an object with two such lists: `first`
for the first Jack of a session, and `resumed` for every later one. With a text as `fails`, each later one
writes that to standard error and ends at once. With true as `saves_at_end`, the first one saves the
conversation when SIGTERM ends it, also in the middle of a turn. `init` changes the message at the start of
each Jack: an object has fields that replace its own, or remove them with null, a text is a line in its
place, and with false there is none. `init_after` is how many seconds each Jack waits before it. With a
number as `server`, each Jack first starts a command like an MCP server: it runs this many seconds in its own
session, ignores SIGTERM, and its number is added to `servers` beside the script. With false as `bridge` it is
a Jack that does not know `--bridge-fd`; with "refused" it says that it does, and refuses it when a session
starts; any other text is a wrong answer to whether it does. A number as `proto` is the version that it speaks
on the line. The steps:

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
  {"result": {}}          these fields in the turn's own `result`, in place of its own or besides them
  {"background": "text"}  one more `result` after the turn's own, as for work in the background
  {"own": []}             after the turn, one more with these steps that Jack begins by itself. It has no `init`, and
                          of what it does only the requests and the `result` can be seen, unless a step says
                          something. Like Jack it is not busy then, so it refuses an interrupt
  {"ask": "command"}      a request to run this command, and what became of it. Nothing runs
  {"write": "path"}       a request to write this file, and what became of it. Nothing is written
  {"tool": ["Name", {}]}  a request to use this tool with this input, and what became of it. Nothing runs
  {"question": "text"}    a question with this text, and what became of it
  {"questions": [["text", true, ["Red"]]]}  the same for several at once: the text of each, whether it takes
                          more than one option, and the labels of its options
  {"hang_up": true}       the end of the line, as when Jack cannot write to it
  {"line": "text"}        text for the line alone, as it is
  {"over": true}          from now on no turn runs for an interrupt, as when one comes just after the end. With
                          false, one does
  {"deaf": true}          from now on Jack does nothing with an interrupt, and says nothing to it
  {"ignore": 1}           this many of the next answers get nothing at all, as if Jack still had them to read
  {"refuse": 1}           this many of the next answers, after those to ignore, get an error in place of what
                          they ask for
  {"slow": "go"}          each answer and interrupt from now on waits for this, like a step `wait`, before Jack
                          does what it says
  {"look": "path"}        each answer from now on is noted with the last line that this file has right then

Like Jack, it keeps each conversation from its first prompt on, in a file in Jack's settings folder. It goes
on only with one that is there, and begins only one that is not.

Every prompt that arrives is added to `received` beside the script, one JSON string per line. Every Jack
that runs a session is added to `started`, with its number and whether it goes on with one, its arguments and
the tools for which it has to ask. One that refuses the line is added to `refused` in the same way. Every
interrupt is added to `came` as soon as it is on the line, as it came. It is added to `interrupts` once Jack has
done what it does with it: who it came from, and whether it stopped a turn. Every answer to a request is added to
`answers` as it came, before anything is done with it.
"""

import argparse
import json
import os
import queue
import signal
import socket
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))


def compact(message, **how):
    return json.dumps(message, separators=(",", ":"), **how)


def emit(message):
    write(compact(message))


def write(line):
    sys.stdout.buffer.write(line.encode("utf-8", "surrogateescape") + b"\n")
    sys.stdout.buffer.flush()
    if LINE:
        try:
            LINE.message(json.loads(line))
        except ValueError:
            # Jack leaves out what is no JSON.
            pass


class Line:
    """Jack's end of the line to the daemon."""

    def __init__(self, end, session, proto):
        self.socket = socket.socket(fileno=end)
        os.set_inheritable(end, False)
        self.session, self.proto = session, proto
        # Held by whoever writes or changes one of the others.
        self.changed = threading.Condition()
        self.frames = []
        self.greeted = self.closed = self.busy = self.interrupted = False
        self.requests = 0
        # What the script does with answers.
        self.ignores, self.refuses, self.slow, self.look, self.deaf = 0, 0, None, None, False
        # From the id of each open request to its answer.
        self.open = {}
        # Read ahead, so that a test can see what came while Jack is still slow with something else.
        self.came = queue.Queue()
        threading.Thread(target=self.listen, daemon=True).start()
        threading.Thread(target=self.work, daemon=True).start()

    def write(self, text):
        try:
            self.socket.sendall(text.encode("utf-8", "surrogateescape") + b"\n")
        except OSError:
            pass

    def frame(self, build):
        with self.changed:
            frame = compact(build(len(self.frames) + 1))
            self.frames.append(frame)
            if self.greeted:
                self.write(frame)

    def message(self, message):
        message = json.loads(compact(message, sort_keys=True))
        now = int(time.time() * 1000)
        self.frame(lambda seq: {"type": "frame", "seq": seq, "ts": now, "msg": message})

    def refuse(self, code, message, frame):
        error = {"type": "error", "code": code, "message": message}
        # What Jack cannot read has no id for it.
        if "id" in frame and code != "bad_frame":
            error["ref"] = frame["id"]
        with self.changed:
            self.write(compact(error))

    def listen(self):
        try:
            for line in self.socket.makefile("rb"):
                frame = json.loads(line.decode())
                if frame["type"] == "interrupt":
                    with open(os.path.join(HERE, "came"), "a") as file:
                        file.write(json.dumps(frame) + "\n")
                self.came.put(frame)
        except (OSError, ValueError):
            pass
        self.came.put(None)

    def work(self):
        while (frame := self.came.get()) is not None:
            self.take(frame)
        self.close()

    def take(self, frame):
        kind = frame["type"]
        if kind == "hello":
            with self.changed:
                self.write(compact({
                    "type": "ready", "proto": self.proto, "agent": "jack", "session": self.session,
                    "seq": len(self.frames), "replay": True, "participants": [], "pending": [],
                }))
                for old in self.frames[frame["from_seq"]:]:
                    self.write(old)
                self.greeted = True
        elif kind == "interrupt":
            if self.slow is not None:
                time.sleep(self.slow)
            stops = self.busy and not self.deaf
            if stops:
                self.interrupted = True
                self.cancel()
            elif not self.deaf:
                # Jack does not name the message here.
                self.refuse("busy", "no turn in flight to interrupt", {})
            with open(os.path.join(HERE, "interrupts"), "a") as file:
                file.write(json.dumps({"author": frame["author"], "stopped": stops}) + "\n")
        elif kind in ("permission_reply", "question_reply"):
            what = "permission" if kind == "permission_reply" else "question"
            seen = {}
            if self.look:
                with open(os.path.join(HERE, self.look), "rb") as file:
                    seen = {"seen": file.read().decode().splitlines()[-1]}
            with open(os.path.join(HERE, "answers"), "a") as file:
                file.write(json.dumps({**frame, **seen}) + "\n")
            if self.slow is not None:
                time.sleep(self.slow)
            if self.ignores:
                self.ignores -= 1
                return
            if self.refuses:
                self.refuses -= 1
                return self.refuse("bad_frame", "malformed frame", frame)
            with self.changed:
                known = self.open.get(frame["request_id"], frame) is None
            if not known:
                return self.refuse("not_pending", f"the {what} prompt is no longer pending", frame)
            self.resolve(frame["request_id"], what, frame)

    def resolve(self, id, what, answer):
        if what == "permission":
            self.frame(lambda seq: {
                "type": "permission_resolved", "request_id": id, "decision": answer["decision"],
                "by": answer["author"], "seq": seq,
            })
        else:
            self.frame(lambda seq: {
                "type": "question_resolved", "request_id": id, "by": answer["author"],
                "declined": answer["declined"], "seq": seq,
            })
        with self.changed:
            self.open[id] = answer
            self.changed.notify_all()

    def cancel(self):
        with self.changed:
            ids = [id for id, answer in self.open.items() if answer is None]
        for id in ids:
            what = "permission" if id[0] == "p" else "question"
            self.resolve(id, what, CANCELLED)

    def close(self):
        with self.changed:
            self.closed = True
        try:
            self.socket.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.cancel()

    def ask(self, prefix, build):
        """Waits for the answer. `None` if nobody can give one any more."""
        with self.changed:
            if self.closed:
                return None
            self.requests += 1
            id = f"{prefix}{self.requests}"
            self.open[id] = None
        self.frame(lambda seq: build(id, seq))
        with self.changed:
            self.changed.wait_for(lambda: self.open[id] is not None)
            answer = self.open[id]
        # Not by its author: a device can have that name.
        return None if answer is CANCELLED else answer


# Only with `--bridge-fd`.
LINE = None
# In a turn that Jack began by itself: nobody hears then which tool it uses.
IS_OWN = False
# In place of an answer when nobody gave one.
CANCELLED = {"decision": "cancelled", "author": "cancelled", "declined": True}


def tool(number, name, given, output, is_error):
    """Jack says first what it wants to do. `output` waits for the answer and returns what became of it."""
    if IS_OWN:
        return output()
    call = {"type": "tool_use", "id": f"call-{number}", "name": name, "input": given}
    emit({"type": "assistant", "message": {"role": "assistant", "content": [call]}})
    text = output()
    emit({
        "type": "tool_result", "tool_use_id": call["id"], "is_error": is_error(text), "output": text,
    })


def ask(number, name, given):
    def output():
        if not LINE:
            return "the permission prompt has no viewer attached; denied"
        now = int(time.time() * 1000)
        answer = LINE.ask("p", lambda id, seq: {
            "type": "permission_request", "request_id": id, "tool": name, "input": given,
            "reason": f"Permission to use {name} requires confirmation (JACK_PERM_ASK).",
            "timeout_ms": 120000, "seq": seq, "ts": now,
        })
        if answer is None:
            return "the permission prompt went unanswered"
        if answer["decision"].lower() in ("allow", "always"):
            return "allowed"
        return f"denied by {answer['author']}"

    tool(number, name, given, output, lambda text: text != "allowed")


def question(text, number):
    options = [{"label": "Yes", "description": "Do it"}, {"label": "No", "description": "Leave it"}]
    questions([{"header": "Choice", "multiSelect": False, "options": options, "question": text}], number)


def several(questions):
    for text, multi, labels in questions:
        options = [{"label": label, "description": ""} for label in labels]
        yield {"header": "Choice", "multiSelect": multi, "options": options, "question": text}


def questions(asked, number):
    def shown(at, one):
        options = [{**option, "preview": None} for option in one["options"]]
        return dict(sorted({**one, "id": f"q{at}", "options": options}.items()))

    def output():
        answer = LINE and LINE.ask("q", lambda id, seq: {
            "type": "question_request", "request_id": id, "timeout_ms": 120000, "seq": seq,
            "questions": [shown(at, one) for at, one in enumerate(asked)],
        })
        if not answer or answer["declined"]:
            return "The user declined to answer the questions."
        given = [", ".join(answer["answers"].get(f"q{at}", [])) for at in range(len(asked))]
        return "answered: " + "; ".join(given)

    tool(number, "AskUserQuestion", {"questions": asked}, output, lambda text: text[0] != "a")


def say(text):
    content = [{"type": "text", "text": text}]
    emit({"type": "assistant", "message": {"role": "assistant", "content": content}})


def result(text, subtype="success", fields={}):
    message = {"type": "result", "subtype": subtype, "is_error": subtype != "success", "result": text}
    emit({**message, **fields})


def end_of_turn(text, fields):
    if LINE and LINE.interrupted:
        emit({
            "type": "result", "subtype": "error", "is_error": True, "result": "",
            "stop_reason": "interrupted",
        })
    else:
        result(text, fields=fields)
    if LINE:
        LINE.busy = LINE.interrupted = False


def own_turn(steps):
    global IS_OWN
    IS_OWN = True
    fields, _ = play(steps)
    IS_OWN = False
    end_of_turn("own turn", fields)


def open_files():
    found = []
    for fd in sorted(map(int, os.listdir("/dev/fd"))):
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
    """Returns the fields for the result of the turn, and what comes after it: the text of a result, or the steps of a
    turn that Jack begins by itself."""
    fields, later = {}, []
    for number, step in enumerate(steps, 1):
        if LINE and LINE.interrupted:
            break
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
        elif what == "result":
            fields.update(value)
        elif what in ("background", "own"):
            later.append(value)
        elif what == "ask":
            ask(number, "Bash", {"command": value, "description": "Run it"})
        elif what == "write":
            ask(number, "Write", {"file_path": value, "content": "new"})
        elif what == "tool":
            ask(number, *value)
        elif what == "question":
            question(value, number)
        elif what == "questions":
            questions(list(several(value)), number)
        elif what == "hang_up":
            LINE.close()
        elif what == "line":
            with LINE.changed:
                LINE.write(value)
        elif what == "over":
            LINE.busy = not value
        elif what == "deaf":
            LINE.deaf = value
        elif what == "ignore":
            LINE.ignores = value
        elif what == "refuse":
            LINE.refuses = value
        elif what == "slow":
            LINE.slow = value
        elif what == "look":
            LINE.look = value
        else:
            sys.exit(f"unknown step {what}")
    return fields, later


def prompt_of(line):
    try:
        message = json.loads(line)
        assert message["type"] == "user" and message["message"]["role"] == "user"
        return "".join(part["text"] for part in message["message"]["content"])
    except (ValueError, KeyError, TypeError, AssertionError):
        return ""


def read_script():
    try:
        with open(os.path.join(HERE, "script.json")) as file:
            return json.load(file)
    except FileNotFoundError:
        return []


def about_me(args):
    return {
        "pid": os.getpid(), "session": args.session_id or args.resume, "resumed": bool(args.resume),
        "args": sys.argv[1:], "ask": os.environ.get("JACK_PERM_ASK"),
    }


def check_line(args):
    """Before anything else, like Jack. Ends with an error if there is no line."""
    script = read_script()
    takes = script.get("bridge", True) if isinstance(script, dict) else True
    unknown = "error: unknown option '--bridge-fd'"
    try:
        os.fstat(args.bridge_fd)
        is_open = True
    except OSError:
        is_open = False
    if is_open and takes is True:
        return
    if is_open and takes == "refused":
        with open(os.path.join(HERE, "refused"), "a") as file:
            file.write(json.dumps(about_me(args)) + "\n")
        takes = False
    if takes in (True, "refused"):
        sys.exit(f"error: --bridge-fd: descriptor {args.bridge_fd} is not open")
    sys.exit(takes or unknown)


def session(args, files):
    global LINE
    script = read_script()
    id = args.session_id or args.resume
    with open(os.path.join(HERE, "started"), "a+") as file:
        file.seek(0)
        later = any(json.loads(line)["session"] == id for line in file)
        file.write(json.dumps(about_me(args)) + "\n")
    saves_at_end = False
    first_init = {}
    init_after = 0
    if args.bridge_fd is not None:
        LINE = Line(args.bridge_fd, id, script.get("proto", 1) if isinstance(script, dict) else 1)
    if isinstance(script, dict):
        first_init = script.get("init", {})
        init_after = script.get("init_after", 0)
        if "server" in script:
            serve(script["server"])
        saves_at_end = not later and script.get("saves_at_end", False)
        if later and "fails" in script:
            sys.exit(script["fails"])
        script = script.get("resumed" if later else "first", [])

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
            "bridge_fd": args.bridge_fd,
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
        if LINE:
            LINE.busy = True
        fields, later = play(steps)
        if LINE and LINE.interrupted:
            later = []
        end_of_turn(f"turn {turn}", fields)
        for more in later:
            if isinstance(more, list):
                own_turn(more)
            else:
                time.sleep(0.2)
                result(more)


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
    parser.add_argument("--bridge-fd", type=int)
    which = parser.add_mutually_exclusive_group()
    which.add_argument("--session-id")
    which.add_argument("--resume")
    args = parser.parse_args()
    if args.bridge_fd is not None:
        check_line(args)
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
