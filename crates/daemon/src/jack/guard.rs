//! Refuses tool calls that would change files which can start commands later.
//!
//! Jack writes inside the session's folder without asking. That includes its own settings, the MCP
//! server list and git's hooks, and each of those can run a command nobody approved. Jack runs this
//! check as a `PreToolUse` hook, which can refuse a call but cannot ask about it.
//!
//! Jack lets the call run when a hook breaks. So only one exact answer means "allowed", and
//! [`command`] turns everything else, a crash or a missing program included, into a refusal.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use super::launch;

/// What the guard prints when the call may run.
const ALLOWED: &str = "jack-pilot-guard: allowed";
/// The exit code Jack reads as "refused". It needs no output, so there is nothing to get lost.
pub const REFUSED: u8 = 2;
/// Far below the hook's own time limit, after which Jack would let the call run.
const TIME_LIMIT: Duration = Duration::from_secs(10);
/// For all questions to git together. It ends before [`TIME_LIMIT`], because a git that still runs
/// has to be ended by the guard and would outlive it otherwise.
const ALL_GIT_TIME_LIMIT: Duration = Duration::from_secs(9);
/// For one question to git, which normally answers in a few hundredths of a second.
const GIT_TIME_LIMIT: Duration = Duration::from_secs(3);
/// Part of the reason when git is the cause of a refusal.
pub(super) const NO_ANSWER: &str = "git gives no answer";

/// Protected at any depth, in any spelling the file system accepts.
const PROTECTED: [&str; 3] = [".jack", ".mcp.json", ".git"];

/// Jack's tools that write to a path the model chooses.
const WRITERS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];

/// `SendMessage` gives another session on this Mac a task, and that session may run commands without
/// asking. The schedule and the teams are shared by all sessions: a call can remove an entry of
/// another one, and a scheduled prompt runs when somebody resumes this session in a terminal.
/// `Config` shows the user's own settings.
const REFUSED_TOOLS: [&str; 5] = [
    "Config",
    "Schedule",
    "SendMessage",
    "TeamCreate",
    "TeamDelete",
];

/// Jack's other tools. `Bash`, `Monitor` and `WatchOutput` can change any file, but Jack asks before
/// running them. The rest write nothing, or only Jack's own records outside the folder.
const NOT_WRITERS: [&str; 32] = [
    "Agent",
    "AskUserQuestion",
    "Bash",
    "Brief",
    "EnterPlanMode",
    "ExitPlanMode",
    "Glob",
    "ListMcpResourcesTool",
    "ListPeers",
    "Monitor",
    "Read",
    "ReadMcpResourceTool",
    "RequestRestart",
    "Skill",
    "StopWorker",
    "TaskOutput",
    "TaskStop",
    "TodoWrite",
    "WatchOutput",
    "WebFetch",
    "WebSearch",
    "find_agents",
    "find_skills",
    "find_tools",
    "recall_shed",
    "remember_fact",
    "sage_backlog",
    "sage_recall",
    "sage_reflect",
    "sage_task",
    "sage_turn",
    "self_map",
];

/// The shell command Jack runs as the hook. `program` is this program's absolute path, `git` the
/// one git is asked with.
pub fn command(program: &str, git: &str) -> String {
    let [program, git] = [program, git].map(|p| p.replace('\'', r"'\''"));
    format!(
        "answer=$('{program}' guard --git '{git}') && [ \"$answer\" = '{ALLOWED}' ] && exit 0; \
         echo 'Refused by Jack Pilot.' >&2; exit {REFUSED}"
    )
}

/// Reads one hook call from standard input and answers it.
pub fn run(git: &Path) -> ExitCode {
    let git = Git {
        program: git,
        deadline: Instant::now() + ALL_GIT_TIME_LIMIT,
    };
    std::thread::spawn(|| {
        std::thread::sleep(TIME_LIMIT);
        // Not `eprintln!`: a panic here would end only this thread.
        let _ = writeln!(std::io::stderr(), "The check of this call took too long.");
        std::process::exit(REFUSED.into());
    });
    let mut call = Vec::new();
    let answer = match std::io::stdin().read_to_end(&mut call) {
        Ok(_) => check(&call, &git),
        Err(e) => Err(format!("The call could not be read: {e}.")),
    };
    match answer.and_then(|()| {
        writeln!(std::io::stdout(), "{ALLOWED}").map_err(|e| format!("No answer possible: {e}."))
    }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("{reason}");
            ExitCode::from(REFUSED)
        }
    }
}

#[derive(Deserialize)]
struct Call {
    hook_event_name: String,
    cwd: PathBuf,
    tool_name: String,
    tool_input: Value,
}

/// `Err` holds the reason, which the model gets to read.
fn check(call: &[u8], git: &Git) -> Result<(), String> {
    let call: Call =
        serde_json::from_slice(call).map_err(|_| "The call has an unknown shape.".to_string())?;
    if call.hook_event_name != "PreToolUse" {
        return Err("The call has an unknown shape.".into());
    }
    let tool = call.tool_name.as_str();
    // MCP tools run without asking, by decision.
    if NOT_WRITERS.contains(&tool) || tool.starts_with("mcp__") {
        return Ok(());
    }
    if REFUSED_TOOLS.contains(&tool) {
        return Err(format!(
            "{tool} is not available here: it reaches beyond this session."
        ));
    }
    // A tool added by a newer Jack could carry a path anywhere in its input, so looking for one
    // proves nothing.
    if !WRITERS.contains(&tool) {
        return Err(format!("Jack Pilot does not know the tool {tool}."));
    }
    let mut checked = false;
    for key in ["file_path", "notebook_path"] {
        match call.tool_input.get(key) {
            None => {}
            Some(Value::String(path)) => {
                check_path(&call.cwd, path, git)?;
                checked = true;
            }
            Some(_) => return Err(format!("{key} is not a string.")),
        }
    }
    if checked {
        Ok(())
    } else {
        Err(format!("{tool} names no file."))
    }
}

fn check_path(folder: &Path, spelled: &str, git: &Git) -> Result<(), String> {
    let path = Path::new(spelled);
    // A sub-agent can work in another folder than the one this hook is told about, and Jack expands
    // `~` itself. The tools ask for absolute paths anyway.
    if !path.is_absolute() {
        return Err(format!("Use an absolute path instead of {spelled}."));
    }
    let unclear = |e: std::io::Error| format!("Cannot check {spelled}: {e}.");
    let refused = || {
        Err(format!(
            "{spelled} can start commands or is part of .jack, .mcp.json or .git. \
             It cannot be changed from this session."
        ))
    };
    let target = resolve(path, 0).map_err(unclear)?;
    if [path, &target].into_iter().any(has_protected_name) {
        return refused();
    }
    let folder = std::fs::canonicalize(folder).map_err(unclear)?;
    let mut places = led_to(&folder, &target, git).map_err(unclear)?;
    places.retain(|place| is_inside(&target, &place.path));
    if let Some(setting) = places.iter().find_map(|place| place.setting.as_ref()) {
        return Err(format!(
            "{spelled} can start commands: its name is in the git setting {setting}. \
             It cannot be changed from this session."
        ));
    }
    if !places.is_empty() {
        return refused();
    }
    match std::fs::metadata(&target) {
        // The other names of this file are unknown, and one could be a git hook.
        Ok(meta) if meta.is_file() && meta.nlink() > 1 => Err(format!(
            "{spelled} is a hard link, so it could also be a protected file."
        )),
        Err(e) if e.kind() != ErrorKind::NotFound => Err(unclear(e)),
        _ => Ok(()),
    }
}

/// The file the system would open for `path`. Its last parts need not exist, and links are followed
/// even when they lead nowhere yet.
fn resolve(path: &Path, links: u8) -> std::io::Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        done => return done,
    }
    let unclear = || std::io::Error::other("it does not lead to a file");
    // `file_name` is `None` for a path that ends in `..`, which means nothing below a missing folder.
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(unclear());
    };
    match std::fs::read_link(path) {
        Ok(_) if links == 32 => Err(unclear()),
        Ok(link) => resolve(&parent.join(link), links + 1),
        // Not there at all, or there but no link: the parent decides.
        Err(_) => Ok(resolve(parent, links)?.join(name)),
    }
}

pub(super) fn has_protected_name(path: &Path) -> bool {
    path.components().any(|part| match part {
        Component::Normal(name) => PROTECTED.contains(&fold(name).as_str()),
        _ => false,
    })
}

/// One spelling for all names a Mac file system may treat as the same. The protected names are plain
/// ASCII. Upper case first: only then do U+017F and U+212A become `s` and `k`.
fn fold(name: &OsStr) -> String {
    name.to_string_lossy()
        .chars()
        // HFS+ ignores these when it compares names.
        .filter(|c| {
            !matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{206a}'..='\u{206f}' | '\u{feff}')
        })
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_inside(path: &Path, dir: &Path) -> bool {
    let mut parts = path.components().map(|c| fold(c.as_os_str()));
    dir.components()
        .all(|c| parts.next() == Some(fold(c.as_os_str())))
}

/// A file or folder that is protected although its name is an ordinary one.
struct Place {
    path: PathBuf,
    /// The git setting that names it, for the reason: `clean` alone would explain nothing.
    setting: Option<String>,
}

impl From<PathBuf> for Place {
    fn from(path: PathBuf) -> Self {
        Self {
            path,
            setting: None,
        }
    }
}

/// Places with ordinary names that the protected files lead to: a git hook that is a link to
/// `scripts/`, a hooks folder set in git's configuration, a script that Jack's settings start.
fn led_to(folder: &Path, target: &Path, git: &Git) -> std::io::Result<Vec<Place>> {
    let mut found = Vec::new();
    for dir in target.ancestors().skip(1) {
        if !dir.starts_with(folder) {
            break;
        }
        follow(&dir.join(".mcp.json"), 0, &mut found)?;
        // Deep enough for `.jack/plugin/hooks/hooks.json`.
        follow(&dir.join(".jack"), 3, &mut found)?;
        repository(git, dir, &mut found)?;
    }
    // The session's folder can be a part of a repository whose hooks lie inside that part, and that
    // repository a part of another one.
    for dir in folder.ancestors().skip(1) {
        repository(git, dir, &mut found)?;
    }
    for config in [
        ".jack/settings.json",
        ".jack/settings.local.json",
        ".mcp.json",
    ] {
        // Jack starts nothing from a file it cannot read as JSON.
        let Some(text) = read(&folder.join(config))? else {
            continue;
        };
        let config: Value = serde_json::from_str(&text).unwrap_or_default();
        for key in ["hooks", "mcpServers"] {
            scripts(folder, &config[key], None, &mut found);
        }
    }
    Ok(found)
}

/// Collects where `path`, and the entries up to `depth` levels below it, really are.
fn follow(path: &Path, depth: u8, found: &mut Vec<Place>) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        meta => meta?,
    };
    let real = resolve(path, 0)?;
    if depth > 0 && real.is_dir() {
        for entry in std::fs::read_dir(&real)? {
            follow(&entry?.path(), depth - 1, found)?;
        }
    }
    if meta.is_symlink() {
        found.push(real.into());
    }
    Ok(())
}

/// Collects what the repository in `dir` leads to, if there is one.
fn repository(git: &Git, dir: &Path, found: &mut Vec<Place>) -> std::io::Result<()> {
    match std::fs::symlink_metadata(dir.join(".git")) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        // Any other error comes back below.
        _ => {}
    }
    let mut all = || {
        follow_git(dir, found)?;
        hooks_in_use(git, dir, found)?;
        let mut read = Vec::new();
        let conditional = settings(git, dir, None, &mut read, found)?;
        conditional_files(git, dir, conditional, read, found)
    };
    all().map_err(|e| {
        let dir = dir.display();
        std::io::Error::other(format!("{NO_ANSWER} about the repository in {dir}: {e}"))
    })
}

fn follow_git(dir: &Path, found: &mut Vec<Place>) -> std::io::Result<()> {
    let mut git = dir.join(".git");
    follow(&git, 0, found)?;
    if git.is_file() {
        // A worktree or a submodule: the file names the real folder.
        let text = read(&git)?.unwrap_or_default();
        let Some(real) = text.trim().strip_prefix("gitdir:") else {
            return Ok(());
        };
        git = resolve(&dir.join(real.trim()), 0)?;
        found.push(git.clone().into());
        if let Some(common) = read(&git.join("commondir"))? {
            git = resolve(&git.join(common.trim()), 0)?;
            found.push(git.clone().into());
        }
    }
    follow(&git.join("config"), 0, found)?;
    follow(&git.join("hooks"), 1, found)?;
    // `settings` finds all that git counts. This reader also takes one that git ignores, such as in
    // another section, which can only refuse more.
    for line in read(&git.join("config"))?.unwrap_or_default().lines() {
        if let Some((key, value)) = line.split_once('=') {
            if key.trim().eq_ignore_ascii_case("hookspath") {
                let hooks = resolve(&dir.join(value.trim().trim_matches('"')), 0)?;
                follow(&hooks, 1, found)?;
                found.push(hooks.into());
            }
        }
    }
    Ok(())
}

struct Git<'a> {
    program: &'a Path,
    /// When the last question has to be answered.
    deadline: Instant,
}

impl Git<'_> {
    /// Asks one question about the repository in `dir`. The questions here make git start no
    /// program, whatever the configuration says.
    fn ask(&self, dir: &Path, question: &[&OsStr]) -> std::io::Result<Vec<u8>> {
        let mut command = Command::new(self.program);
        // Named, because git would answer for an outer repository when this one is damaged.
        command.args(["--no-pager", "--git-dir"]);
        command.arg(dir.join(".git"));
        command.args(question).current_dir(dir);
        for (name, _) in std::env::vars_os() {
            let bytes = name.as_bytes();
            // Those with `GIT_CONFIG_` count for the session's git as well.
            if bytes.starts_with(b"GIT_") && !bytes.starts_with(b"GIT_CONFIG_") {
                command.env_remove(name);
            }
        }
        command.env("GIT_TERMINAL_PROMPT", "0");
        let left = self.deadline.saturating_duration_since(Instant::now());
        let output = launch::run(command, b"", GIT_TIME_LIMIT.min(left), Stdio::null())
            .map_err(|e| std::io::Error::other(format!("{e:#}")))?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(std::io::Error::other(output.status.to_string()))
        }
    }
}

/// Collects the hooks folder that git uses for the repository in `dir`.
fn hooks_in_use(git: &Git, dir: &Path, found: &mut Vec<Place>) -> std::io::Result<()> {
    let question = ["rev-parse", "--path-format=absolute", "--git-path", "hooks"];
    let hooks = git.ask(dir, &question.map(OsStr::new))?;
    let hooks = hooks.strip_suffix(b"\n").unwrap_or(&hooks);
    let hooks = resolve(&dir.join(OsStr::from_bytes(hooks)), 0)?;
    follow(&hooks, 1, found)?;
    found.push(hooks.into());
    Ok(())
}

/// Collects the files that git's configuration consists of, and the hooks folders and scripts that
/// settings in it name. `only` is one file that does not count now; without it, all that count are
/// read. Adds what was read to `read`, and returns the files that a condition may keep out.
fn settings(
    git: &Git,
    dir: &Path,
    only: Option<&Path>,
    read: &mut Vec<PathBuf>,
    found: &mut Vec<Place>,
) -> std::io::Result<Vec<PathBuf>> {
    let mut question = ["config", "--list", "--show-origin", "-z", "--includes"]
        .map(OsStr::new)
        .to_vec();
    if let Some(file) = only {
        question.extend([OsStr::new("--file"), file.as_os_str()]);
    }
    let config = git.ask(dir, &question)?;
    let mut parts = config.split(|b| *b == 0);
    let mut last = None;
    let mut conditional = Vec::new();
    while let (Some(origin), Some(entry)) = (parts.next(), parts.next()) {
        // Settings from the environment have no file.
        let file = origin.strip_prefix(b"file:");
        let file = file.map(|f| dir.join(OsStr::from_bytes(f)));
        if last != Some(origin) {
            last = Some(origin);
            if let Some(file) = &file {
                found.push(resolve(file, 0)?.into());
                read.push(as_named(file)?);
            }
        }
        let mut entry = entry.splitn(2, |b| *b == b'\n');
        let key = String::from_utf8_lossy(entry.next().unwrap_or_default());
        let value = entry.next();
        if key.starts_with("include") && key.ends_with(".path") {
            // It may be missing, or count only on some branches, so it need not be an origin.
            let from = file.as_deref().and_then(Path::parent).unwrap_or(dir);
            let path = from.join(expand(value.unwrap_or_default())?);
            if key.starts_with("includeif.") {
                conditional.push(as_named(&path)?);
            }
            found.push(resolve(&path, 0)?.into());
        } else if key == "core.hookspath" {
            // Also when a later value wins now: on another branch, or without a variable that is
            // set here, this one can be in force.
            let value =
                value.ok_or_else(|| std::io::Error::other("core.hooksPath has no value"))?;
            if !value.is_empty() {
                let hooks = resolve(&dir.join(expand(value)?), 0)?;
                follow(&hooks, 1, found)?;
                found.push(hooks.into());
            }
        } else {
            let value = String::from_utf8_lossy(value.unwrap_or_default());
            if starts_a_program(&key, &value) {
                let command = shell_command(&key, &value);
                scripts(dir, &Value::String(command), Some(&key), found);
            }
        }
    }
    Ok(conditional)
}

/// Collects the same from files that do not count now. Another branch can make them count, and then
/// the programs they name run.
fn conditional_files(
    git: &Git,
    dir: &Path,
    mut files: Vec<PathBuf>,
    mut read: Vec<PathBuf>,
    found: &mut Vec<Place>,
) -> std::io::Result<()> {
    while let Some(file) = files.pop() {
        // One that is missing says nothing yet, and nobody can write it from here.
        if read.contains(&file) || !file.try_exists()? {
            continue;
        }
        // An empty file is no origin of anything.
        read.push(file.clone());
        files.extend(settings(git, dir, Some(&file), &mut read, found)?);
        // For a link, git does not read the real file in its own folder. Doing it as well can only
        // refuse more.
        files.push(resolve(&file, 0)?);
    }
    Ok(())
}

/// The one spelling of `path` that git reads the same way. A link at its end stays, because git
/// takes the paths in a linked file from the folder of the link. Everything before it is resolved,
/// so that files which lead to each other do not get a longer path every time.
fn as_named(path: &Path) -> std::io::Result<PathBuf> {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => Ok(resolve(parent, 0)?.join(name)),
        _ => resolve(path, 0),
    }
}

/// A path as git's configuration spells it. Only git knows what `~name/`, `%(prefix)/` and
/// `:(optional)` stand for.
fn expand(value: &[u8]) -> std::io::Result<PathBuf> {
    if let Some(rest) = value.strip_prefix(b"~/") {
        if let Some(home) = std::env::var_os("HOME") {
            let start = rest.iter().take_while(|b| **b == b'/').count();
            return Ok(Path::new(&home).join(OsStr::from_bytes(&rest[start..])));
        }
    }
    if [&b"~"[..], b"%(", b":("]
        .iter()
        .any(|p| value.starts_with(p))
    {
        let value = String::from_utf8_lossy(value);
        return Err(std::io::Error::other(format!("{value} is not clear")));
    }
    Ok(OsStr::from_bytes(value).into())
}

/// How the address of another repository starts when it is a command to run.
const ADDRESS_COMMAND: &str = "ext::";

fn is_address_command(value: &str) -> bool {
    value.starts_with(ADDRESS_COMMAND)
}

/// Whether git runs `value` as a command. Git prints the last part of a key in lower case.
fn starts_a_program(key: &str, value: &str) -> bool {
    let section = key.split('.').next().unwrap_or_default();
    let name = key.rsplit('.').next().unwrap_or_default();
    match (section, name) {
        ("alias", _) | ("submodule", "update") => value.starts_with('!'),
        ("pager", _)
        | ("browser" | "difftool" | "man" | "mergetool", "path")
        | ("core", "gitproxy")
        | ("imap", "tunnel")
        | ("instaweb", "httpd")
        | ("interactive", "difffilter")
        | ("remote", "receivepack" | "uploadpack") => true,
        // Anything else is the name of a host.
        ("sendemail", "smtpserver") => value.starts_with('/'),
        ("remotes", _) if value.split_whitespace().any(is_address_command) => true,
        (_, "partialclone" | "pushdefault" | "pushremote" | "pushurl" | "remote" | "url") => {
            is_address_command(value)
        }
        _ => {
            ["command", "cmd", "hook"].iter().any(|e| name.ends_with(e))
                || [
                    "askpass",
                    "clean",
                    "driver",
                    "editor",
                    "external",
                    "fsmonitor",
                    "helper",
                    "pager",
                    "process",
                    "program",
                    "smudge",
                    "textconv",
                ]
                .contains(&name)
        }
    }
}

/// The value of a setting that starts a program, as a shell would spell the command.
fn shell_command(key: &str, value: &str) -> String {
    // `!` only tells git that this is a shell command.
    let value = value.trim_start_matches('!');
    if key.starts_with("remotes.") {
        // A group of remotes and addresses. White space always ends an address here.
        let words = value.split_whitespace();
        let words = words.map(|word| word.strip_prefix(ADDRESS_COMMAND).unwrap_or(word));
        return format!("{value} {}", words.collect::<Vec<_>>().join(" "));
    }
    match (
        value.split_once(" for "),
        value.strip_prefix(ADDRESS_COMMAND),
    ) {
        // `proxy.sh for example.com`
        (Some((command, _)), _) if key == "core.gitproxy" => command.into(),
        // `% ` is a space inside a word there.
        (_, Some(command)) => format!("{value} {}", command.replace("% ", "\\ ")),
        _ => value.into(),
    }
}

/// Collects the files in `folder` that the commands in `config` name. `setting` is git's name for it.
fn scripts(folder: &Path, config: &Value, setting: Option<&str>, found: &mut Vec<Place>) {
    match config {
        Value::Array(items) => items
            .iter()
            .for_each(|v| scripts(folder, v, setting, found)),
        Value::Object(items) => items
            .values()
            .for_each(|v| scripts(folder, v, setting, found)),
        Value::String(text) => {
            for word in &possible_paths(text) {
                // `$PROJECT/scripts/check.sh`, or a folder whose name starts like that.
                let below = word.split_once('/').filter(|(s, _)| s.starts_with('$'));
                for word in [Some(word.as_str()), below.map(|(_, rest)| rest)] {
                    let Some(word) = word else { continue };
                    let path = folder.join(word);
                    // A script that is missing now would run as soon as somebody writes it.
                    if !path.is_dir() && (word.contains('/') || path.exists()) {
                        // A word that cannot be a path is no script either.
                        found.extend(resolve(&path, 0).map(|path| Place {
                            path,
                            setting: setting.map(Into::into),
                        }));
                    }
                }
            }
        }
        _ => {}
    }
}

/// Everything in a command that could be the path of a script. Which reading is the right one
/// depends on the program that gets the words, so all of them count.
fn possible_paths(command: &str) -> BTreeSet<String> {
    // Without regard to quotes, because they can mean something else than in a shell.
    let mut found: BTreeSet<String> = command
        .split(|c: char| c.is_whitespace() || "'\"`;&|()<>=".contains(c))
        .map(Into::into)
        .collect();
    let mut unread = vec![command.to_string()];
    while let Some(text) = unread.pop() {
        for word in shell_words(&text) {
            // `--tool='my tools/check.sh'`
            found.extend(word.split('=').map(Into::into));
            found.extend(word.split_once('=').map(|(_, value)| value.into()));
            // `sh -c "'my tools/check.sh' --all"`: a word can be a command again. It is shorter
            // than the text it comes from, so this ends.
            if word != text {
                unread.push(word);
            }
        }
        // As a whole too: some programs are started without a shell.
        found.insert(text);
    }
    found
}

/// The words a shell makes of `text`, without the quotes. Nothing in them is expanded.
fn shell_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (Some('"'), '\\') => match chars.next() {
                Some('\n') => {}
                Some(next) if "$`\"\\".contains(next) => word.push(next),
                next => {
                    word.push(c);
                    word.extend(next);
                }
            },
            (Some(_), _) => word.push(c),
            (None, '\\') => word.extend(chars.next().filter(|next| *next != '\n')),
            (None, '\'' | '"') => quote = Some(c),
            // `$'...'` and `$"..."` are quotes as well.
            (None, '$') if matches!(chars.peek(), Some('\'' | '"')) => {}
            // A quote in a comment opens nothing.
            (None, '#') if word.is_empty() => while chars.next_if(|c| *c != '\n').is_some() {},
            (None, _) if " \t\n`;&|()<>".contains(c) => words.push(std::mem::take(&mut word)),
            (None, _) => word.push(c),
        }
    }
    words.push(word);
    words.retain(|word| !word.is_empty());
    words
}

fn read(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(e),
    }
}
