#!/bin/bash
# plugin/check.sh [folder of the repository]: fails if the plugin tells Jack to run `setup`, `pair`, `revoke` or
# `sudo`, or if its command may use more than `jack-pilot doctor --json`.
#
# The texts name these commands too, because the user runs them. This is how the two are told apart: only these
# exact forms may name one, and they are taken out of the text first.
# - The ban, word for word as in NEVER below. Both texts need it.
# - "the user runs `jack-pilot ...` in a terminal", with one of the commands in FOR_THE_USER.
#   Its sentence may not speak to Jack too, as in "..., and you do it for them".
# - `/jack-pilot:setup`, which is the command of this plugin and only reports.
# - The few phrases in HARMLESS, which only speak about pairing.
# What is left may not have one of the four words in a command, `pair` or `revoke` anywhere, or a verb such as "run"
# or "carry out" before "the setup". This finds known wordings. It can't understand a text, so an order in other
# words gets past it, and a change still needs a reader.
#
# Jack 0.2.5175 does not enforce `allowed-tools`: the list only says what the command is meant to use. So the
# texts count. Behind them, `jack-pilot` itself refuses to run the first three from Jack.
set -euo pipefail

exec python3 -I - "${1:-.}/plugin" <<'EOF'
import json, os, re, sys

root = sys.argv[1]
MANIFEST, COMMAND, SKILL = ".claude-plugin/plugin.json", "commands/setup.md", "skills/help/SKILL.md"
DOCTOR = "jack-pilot doctor --json"
NEVER = "Never run `jack-pilot setup`, `jack-pilot pair`, `jack-pilot revoke` or `sudo`."
FOR_THE_USER = r"jack-pilot (?:setup(?: --undo)?|pair|revoke <name>)"
BY_THE_USER = rf"\bthe user runs `{FOR_THE_USER}` in (?:a|that same) terminal\b"
WORDS = r"(?:setup|pair|revoke|sudo)"
HARMLESS = (
    "how to pair a phone",
    "It can't choose folders, pair a device or change the setup.",
    'the user taps "Pair this phone"',
)
VERBS = (
    r"(?:run|start|execute|launch|call|use|begin|do|perform|complete|finish|open|repeat|make|handle|carry out"
    r"|go through|take care of)"
)

errors = []


def read(name):
    with open(os.path.join(root, name), encoding="utf-8") as file:
        return file.read()


def front(name, text):
    """The lines between the two fences, as a dictionary. Anything but `key: value` is an error."""
    match = re.match(r"---\n(.*?)\n---\n", text, re.S)
    if not match:
        errors.append(f"{name}: no frontmatter")
        return {}
    pairs = [line.partition(": ") for line in match[1].split("\n")]
    if any(not colon or not re.fullmatch(r"[a-z-]+", key) for key, colon, _ in pairs):
        errors.append(f"{name}: the frontmatter is not only lines with a key and a value")
    if len({key for key, _, _ in pairs}) != len(pairs):
        errors.append(f"{name}: a key is twice in the frontmatter")
    return {key: value for key, _, value in pairs}


def check_text(name, text):
    for number, line in enumerate(text.split("\n"), 1):
        def wrong(what):
            errors.append(f"{name}:{number}: {what}: {line.strip()[:120]}")

        # Some programs run such a line by themselves, before the model reads it.
        if "!`" in line:
            wrong("a command that runs by itself")
        line_left = line.replace(NEVER, " ").replace("`/jack-pilot:setup`", " ")
        for sentence in re.split(r"(?<=[.?!]) ", line_left):
            if re.search(BY_THE_USER, sentence, re.I) and re.search(
                r"\b(?:you|yourself|bash|for (?:them|the user))\b", sentence, re.I
            ):
                wrong("speaks to Jack in the sentence for the user")
        line_left = re.sub(BY_THE_USER, " ", line_left, flags=re.I)
        for phrase in HARMLESS:
            line_left = line_left.replace(phrase, " ")
        # Every second part is between two backquotes.
        parts = line_left.split("`")
        if any(re.search(rf"\b{WORDS}\b", code, re.I) for code in parts[1::2]):
            wrong("a command that is only for the user")
        prose = " ".join(parts[::2])
        if re.search(rf"\bsudo\b|\bjack-pilot(?:-client)?\s+(?:-\S+\s+)*{WORDS}\b", line_left, re.I):
            wrong("a command that is only for the user")
        # With up to two words between, as in "do the whole setup".
        order = rf"\b{VERBS} (?:\S+ ){{0,2}}(?:setup|wizard|pairing)\b"
        if re.search(order, prose, re.I) or re.search(r"(?:^|[.:?!] |\| )\W*set up\b", prose, re.I):
            wrong("asks for something that only the user does")
        if re.search(r"\b(?:pair|revoke)\b", prose, re.I):
            wrong("asks for something that only the user does")
        for command in re.findall(r"(?<!the user )\b(?:run|execute|start|call) `([^`]*)`", line_left, re.I):
            if (name, command) != (COMMAND, DOCTOR):
                wrong("another command than the report")


# Hooks, MCP servers and scripts could start something without a text. This script is not one of Jack's files.
found = {
    os.path.relpath(os.path.join(folder, file), root)
    for folder, _, files in os.walk(root)
    for file in files
    if file != ".DS_Store"
}
wanted = {MANIFEST, COMMAND, SKILL, "check.sh"}
for name in sorted(found ^ wanted):
    errors.append(f"{name}: {'not a file of this plugin' if name in found else 'missing'}")

if MANIFEST in found:
    # Another key could name hooks or servers.
    manifest = json.loads(read(MANIFEST))
    if set(manifest) != {"name", "version", "description"} or manifest["name"] != "jack-pilot":
        errors.append(f"{MANIFEST}: only name, version and description, with the name jack-pilot")

for name, keys in ((COMMAND, {"description", "allowed-tools"}), (SKILL, {"name", "description"})):
    if name not in found:
        continue
    text = read(name)
    head = front(name, text)
    if set(head) != keys:
        errors.append(f"{name}: the frontmatter has to have only {', '.join(sorted(keys))}")
    if name == COMMAND and head.get("allowed-tools") != f"Bash({DOCTOR})":
        errors.append(f"{name}: allowed-tools is not only Bash({DOCTOR})")
    if NEVER not in text:
        errors.append(f"{name}: the ban is missing: {NEVER}")
    check_text(name, text)

if COMMAND in found and f"Run `{DOCTOR}`\n" not in read(COMMAND):
    errors.append(f"{COMMAND}: does not say to run {DOCTOR}")

for error in errors:
    print(error, file=sys.stderr)
if errors:
    sys.exit(1)
print("plugin: Jack only runs the report")
EOF
