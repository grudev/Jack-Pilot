//! Refuses tool calls that would change files which can start commands later.
//!
//! Jack writes inside the session's folder without asking. That includes its own settings, the MCP
//! server list and git's hooks, and each of those can run a command nobody approved. Jack runs this
//! check as a `PreToolUse` hook, which can refuse a call but cannot ask about it.
//!
//! Jack lets the call run when a hook breaks. So only one exact answer means "allowed", and
//! [`command`] turns everything else, a crash or a missing program included, into a refusal.

use std::ffi::OsStr;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use super::launch;

/// What the guard prints when the call may run.
const ALLOWED: &str = "jack-pilot-guard: allowed";
/// The exit code Jack reads as "refused". It needs no output, so there is nothing to get lost.
pub const REFUSED: u8 = 2;
/// Far below the hook's own time limit, after which Jack would let the call run.
const TIME_LIMIT: Duration = Duration::from_secs(10);
/// For one question to git, which normally answers in a few hundredths of a second.
const GIT_TIME_LIMIT: Duration = Duration::from_secs(3);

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
    std::thread::spawn(|| {
        std::thread::sleep(TIME_LIMIT);
        // Not `eprintln!`: a panic here would end only this thread.
        let _ = writeln!(std::io::stderr(), "The check of this call took too long.");
        std::process::exit(REFUSED.into());
    });
    let mut call = Vec::new();
    let answer = match std::io::stdin().read_to_end(&mut call) {
        Ok(_) => check(&call, git),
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
fn check(call: &[u8], git: &Path) -> Result<(), String> {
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

fn check_path(folder: &Path, spelled: &str, git: &Path) -> Result<(), String> {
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
    if led_to(&folder, &target, git)
        .map_err(unclear)?
        .iter()
        .any(|p| is_inside(&target, p))
    {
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

/// Places with ordinary names that the protected files lead to: a git hook that is a link to
/// `scripts/`, a hooks folder set in git's configuration, a script that Jack's settings start.
fn led_to(folder: &Path, target: &Path, git: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for dir in target.ancestors().skip(1) {
        if !dir.starts_with(folder) {
            break;
        }
        follow(&dir.join(".mcp.json"), 0, &mut found)?;
        // Deep enough for `.jack/plugin/hooks/hooks.json`.
        follow(&dir.join(".jack"), 3, &mut found)?;
        follow_git(dir, &mut found)?;
        ask_git(git, dir, &mut found)?;
    }
    // The session's folder can be a part of a repository whose hooks lie inside that part. A folder
    // with its own `.git` was asked about above.
    let repository = folder.ancestors().find(|dir| {
        let meta = std::fs::symlink_metadata(dir.join(".git"));
        !matches!(meta, Err(e) if e.kind() == ErrorKind::NotFound)
    });
    if let Some(outer) = repository.filter(|dir| *dir != folder) {
        follow_git(outer, &mut found)?;
        ask_git(git, outer, &mut found)?;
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
            scripts(folder, &config[key], &mut found);
        }
    }
    Ok(found)
}

/// Collects where `path`, and the entries up to `depth` levels below it, really are.
fn follow(path: &Path, depth: u8, found: &mut Vec<PathBuf>) -> std::io::Result<()> {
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
        found.push(real);
    }
    Ok(())
}

fn follow_git(dir: &Path, found: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut git = dir.join(".git");
    follow(&git, 0, found)?;
    if git.is_file() {
        // A worktree or a submodule: the file names the real folder.
        let text = read(&git)?.unwrap_or_default();
        let Some(real) = text.trim().strip_prefix("gitdir:") else {
            return Ok(());
        };
        git = resolve(&dir.join(real.trim()), 0)?;
        found.push(git.clone());
        if let Some(common) = read(&git.join("commondir"))? {
            git = resolve(&git.join(common.trim()), 0)?;
            found.push(git.clone());
        }
    }
    follow(&git.join("config"), 0, found)?;
    follow(&git.join("hooks"), 1, found)?;
    for line in read(&git.join("config"))?.unwrap_or_default().lines() {
        if let Some((key, value)) = line.split_once('=') {
            if key.trim().eq_ignore_ascii_case("hookspath") {
                let hooks = resolve(&dir.join(value.trim().trim_matches('"')), 0)?;
                follow(&hooks, 1, found)?;
                found.push(hooks);
            }
        }
    }
    Ok(())
}

/// Collects what git itself says about the repository in `dir`: where its hooks are, the
/// configuration files it reads, and the scripts that settings in them start. [`follow_git`] knows
/// neither included files nor the user's own configuration, and only the simplest spelling.
fn ask_git(git: &Path, dir: &Path, found: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let repository = dir.join(".git");
    match std::fs::symlink_metadata(&repository) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        meta => meta?,
    };
    const GET_ALL: &str = "--get-all";
    // None of the questions makes git start a program, whatever the configuration says.
    let ask = |question: &[&OsStr]| {
        let mut command = Command::new(git);
        // Named, because git would answer for an outer repository when this one is damaged.
        command.arg("--no-pager").arg("--git-dir").arg(&repository);
        command.args(question).current_dir(dir);
        for (name, _) in std::env::vars_os() {
            let bytes = name.as_bytes();
            // Those with `GIT_CONFIG_` count for the session's git as well.
            if bytes.starts_with(b"GIT_") && !bytes.starts_with(b"GIT_CONFIG_") {
                command.env_remove(name);
            }
        }
        command.env("GIT_TERMINAL_PROMPT", "0");
        match launch::run(command, b"", GIT_TIME_LIMIT) {
            Ok((status, answer)) if status.success() => Ok(answer),
            // Not a failure: the key is not set.
            Ok((status, _)) if status.code() == Some(1) && question.contains(&GET_ALL.as_ref()) => {
                Ok(Vec::new())
            }
            _ => Err(std::io::Error::other(format!(
                "git gives no answer about the repository in {}",
                dir.display()
            ))),
        }
    };

    let hooks =
        ask(&["rev-parse", "--path-format=absolute", "--git-path", "hooks"].map(OsStr::new))?;
    let hooks = hooks.strip_suffix(b"\n").unwrap_or(&hooks);
    let hooks = resolve(&dir.join(OsStr::from_bytes(hooks)), 0)?;
    follow(&hooks, 1, found)?;
    found.push(hooks);

    let config = ask(&["config", "--list", "--show-origin", "-z", "--includes"].map(OsStr::new))?;
    let mut parts = config.split(|b| *b == 0);
    let mut last = None;
    let (mut in_use, mut conditional) = (Vec::new(), Vec::new());
    while let (Some(origin), Some(entry)) = (parts.next(), parts.next()) {
        // Settings from the environment have no file.
        let file = origin.strip_prefix(b"file:");
        let file = file.map(|f| dir.join(OsStr::from_bytes(f)));
        if last != Some(origin) {
            last = Some(origin);
            if let Some(file) = &file {
                in_use.push(resolve(file, 0)?);
            }
        }
        let entry = String::from_utf8_lossy(entry);
        let (key, value) = entry.split_once('\n').unwrap_or((&entry, ""));
        if key.starts_with("include") && key.ends_with(".path") {
            // It may be missing, or count only on some branches, so it need not be an origin.
            let path = match (value.strip_prefix("~/"), std::env::var_os("HOME")) {
                (Some(rest), Some(home)) => Path::new(&home).join(rest),
                _ => {
                    let from = file.as_deref().and_then(Path::parent);
                    from.unwrap_or(dir).join(value)
                }
            };
            let path = resolve(&path, 0)?;
            if key.starts_with("includeif.") {
                conditional.push(path.clone());
            }
            found.push(path);
        } else if starts_a_program(key, value) {
            // `!` only tells git that this is a shell command.
            let command = value.trim_start_matches('!');
            scripts(dir, &Value::String(command.into()), found);
        }
    }
    // Another branch can make these count, and then the hooks they name run.
    conditional.retain(|file| !in_use.contains(file));
    for file in conditional {
        let question = ["config", "--includes", "--type=path", "-z", GET_ALL].map(OsStr::new);
        let key = [
            "--file".as_ref(),
            file.as_os_str(),
            "core.hooksPath".as_ref(),
        ];
        let answer = ask(&[&question[..], &key[..]].concat())?;
        for hooks in answer.split(|b| *b == 0).filter(|h| !h.is_empty()) {
            let hooks = resolve(&dir.join(OsStr::from_bytes(hooks)), 0)?;
            follow(&hooks, 1, found)?;
            found.push(hooks);
        }
    }
    found.extend(in_use);
    Ok(())
}

/// Whether git runs `value` as a command. Git prints the last part of a key in lower case.
fn starts_a_program(key: &str, value: &str) -> bool {
    let name = key.rsplit('.').next().unwrap_or_default();
    match key.split('.').next() {
        Some("alias") => value.starts_with('!'),
        Some("pager") => true,
        _ => {
            name.ends_with("command")
                || [
                    "askpass",
                    "clean",
                    "cmd",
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

/// Collects the files in `folder` that the commands in `config` name.
fn scripts(folder: &Path, config: &Value, found: &mut Vec<PathBuf>) {
    match config {
        Value::Array(items) => items.iter().for_each(|v| scripts(folder, v, found)),
        Value::Object(items) => items.values().for_each(|v| scripts(folder, v, found)),
        Value::String(text) => {
            for word in text.split(|c: char| c.is_whitespace() || "'\"`;&|()<>=".contains(c)) {
                // `$PROJECT/scripts/check.sh`
                let word = match word.split_once('/') {
                    Some((start, rest)) if start.starts_with('$') => rest,
                    _ => word,
                };
                let path = folder.join(word);
                // A script that is missing now would run as soon as somebody writes it.
                if !path.is_dir() && (word.contains('/') || path.exists()) {
                    // A word that cannot be a path is no script either.
                    found.extend(resolve(&path, 0));
                }
            }
        }
        _ => {}
    }
}

fn read(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(e),
    }
}
