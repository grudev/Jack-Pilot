//! Refuses tool calls that would change files which can start commands later.
//!
//! Jack writes inside the session's folder without asking. That includes its own settings, the MCP
//! server list and git's hooks, and each of those can run a command nobody approved. Jack runs this
//! check as a `PreToolUse` hook, which can refuse a call but cannot ask about it.
//!
//! It also refuses the file tools in Jack Pilot's own folder, reading and searching included: see [`Own`].
//!
//! Jack lets the call run when a hook breaks. So only one exact answer means "allowed", and
//! [`command`] turns everything else, a crash or a missing program included, into a refusal.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use super::launch;
use crate::session::holds_home;

/// What the guard prints when the call may run.
const ALLOWED: &str = "jack-pilot-guard: allowed";
/// The exit code Jack reads as "refused". It needs no output, so there is nothing to get lost.
pub const REFUSED: u8 = 2;
/// Far below the hook's own time limit, after which Jack would let the call run.
const TIME_LIMIT: Duration = Duration::from_secs(10);
/// For all questions to git together. It ends before [`TIME_LIMIT`], because a git that still runs
/// has to be ended by the guard and would outlive it otherwise.
pub(super) const ALL_GIT_TIME_LIMIT: Duration = Duration::from_secs(9);
/// For one question to git, which normally answers in a few hundredths of a second.
const GIT_TIME_LIMIT: Duration = Duration::from_secs(3);

/// How long the guard waits, and a start for the guard's git. The installed program has no way to take others than [`Limits::default`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// For one question to git.
    pub question: Duration,
    /// For all questions to git together. It has to end before `call`.
    pub all_questions: Duration,
    /// For the whole check of a call.
    pub call: Duration,
    /// How long a start waits in all for a git that is too slow for the guard. `launch` uses it, not the guard.
    pub before_a_start: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            question: GIT_TIME_LIMIT,
            all_questions: ALL_GIT_TIME_LIMIT,
            call: TIME_LIMIT,
            before_a_start: launch::GIT_PATIENCE,
        }
    }
}

/// Part of the reason when git is the cause of a refusal.
pub(super) const NO_ANSWER: &str = "git gives no answer";

/// How many folders the `cd`s of one command may lead to. The guard has to look into all of them within
/// its time limit.
const MOST_FOLDERS: usize = 256;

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
/// running them. The rest write nothing, or only Jack's own records outside the folder. `Glob`, `Read` and
/// `remember_fact` open a path the model chooses, so it is checked where it leads.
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

/// Whether the guard knows this tool of Jack's. It refuses any other, so a session cannot use it.
pub fn knows(tool: &str) -> bool {
    [&WRITERS[..], &REFUSED_TOOLS, &NOT_WRITERS]
        .concat()
        .contains(&tool)
}

/// The shell command Jack runs as the hook. `program` is this program's absolute path, `git` the
/// one git is asked with, `state` the folder this daemon uses.
pub fn command(program: &str, git: &str, state: &str) -> String {
    let [program, git, state] = [program, git, state].map(|p| p.replace('\'', r"'\''"));
    format!(
        "answer=$('{program}' guard --git '{git}' --state '{state}') && [ \"$answer\" = '{ALLOWED}' ] && exit 0; \
         echo 'Refused by Jack Pilot.' >&2; exit {REFUSED}"
    )
}

/// Reads one hook call from standard input, answers it and returns the exit code. `state` is missing in the
/// command of a session that an older version started.
pub fn run(git: &Path, state: Option<&Path>, limits: Limits) -> u8 {
    let git = Git {
        program: git,
        limit: limits.question,
        deadline: Instant::now() + limits.all_questions,
    };
    std::thread::spawn(move || {
        std::thread::sleep(limits.call);
        // Not `eprintln!`: a panic here would end only this thread.
        let _ = writeln!(std::io::stderr(), "The check of this call took too long.");
        std::process::exit(REFUSED.into());
    });
    let mut call = Vec::new();
    let answer = match std::io::stdin().read_to_end(&mut call) {
        Ok(_) => check(&call, &git, state),
        Err(e) => Err(format!("The call could not be read: {e}.")),
    };
    match answer.and_then(|()| {
        writeln!(std::io::stdout(), "{ALLOWED}").map_err(|e| format!("No answer possible: {e}."))
    }) {
        Ok(()) => 0,
        Err(reason) => {
            eprintln!("{reason}");
            REFUSED
        }
    }
}

#[derive(Deserialize)]
struct Call {
    hook_event_name: String,
    cwd: PathBuf,
    tool_name: String,
    tool_input: Value,
    /// Only a sub-agent has one.
    agent_id: Option<Value>,
}

impl Call {
    fn text(&self, key: &str) -> Result<Option<&str>, String> {
        match self.tool_input.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(format!("{key} is not a string.")),
        }
    }
}

/// `Err` holds the reason, which the model gets to read.
fn check(call: &[u8], git: &Git, state: Option<&Path>) -> Result<(), String> {
    let call: Call =
        serde_json::from_slice(call).map_err(|_| "The call has an unknown shape.".to_string())?;
    if call.hook_event_name != "PreToolUse" {
        return Err("The call has an unknown shape.".into());
    }
    let tool = call.tool_name.as_str();
    match tool {
        "Read" => {
            let path = call.text("file_path")?.ok_or("Read names no file.")?;
            return Own::find(state)?.check_file(&call, path);
        }
        "Glob" => return Own::find(state)?.check_search(&call),
        "remember_fact" => {
            return match call.text("source")? {
                Some(path) => Own::find(state)?.check_file(&call, path),
                None => Ok(()),
            };
        }
        _ => {}
    }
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
    let own = Own::find(state)?;
    let mut checked = false;
    for key in ["file_path", "notebook_path"] {
        match call.tool_input.get(key) {
            None => {}
            Some(Value::String(path)) => {
                // First, because it does not wait for git.
                own.check_file(&call, path)?;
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

/// Jack Pilot's own folder. There lie the daemon's key, the devices that it trusts and the audit log.
///
/// Folders are compared by device and number, because one folder can have many names: links, another case,
/// another Unicode form, and `/System/Volumes/Data` in front.
struct Own {
    path: PathBuf,
    identity: (u64, u64),
}

impl Own {
    fn find(state: Option<&Path>) -> Result<Self, String> {
        let Some(state) = state else {
            return Err(
                "This check does not know where Jack Pilot's own folder is, so it refuses the file \
                 tools. A session from before an update of Jack Pilot has to be resumed."
                    .into(),
            );
        };
        if !state.is_absolute() {
            return Err(
                "The path of Jack Pilot's own folder is not absolute, so the file tools are refused."
                    .into(),
            );
        }
        let found = std::fs::canonicalize(state).and_then(|path| {
            let meta = std::fs::metadata(&path)?;
            if !meta.is_dir() {
                return Err(ErrorKind::NotADirectory.into());
            }
            let identity = (meta.dev(), meta.ino());
            Ok(Self { path, identity })
        });
        found.map_err(|e| {
            format!("Jack Pilot's own folder cannot be found, so the file tools are refused: {e}.")
        })
    }

    /// Refuses a file in this folder, whether it is there or not.
    fn check_file(&self, call: &Call, spelled: &str) -> Result<(), String> {
        for path in meanings(call, spelled)? {
            self.real(&path, spelled)?;
        }
        Ok(())
    }

    /// Refuses a search in this folder and in every one above it. Jack does not follow links that it meets
    /// in a search, so only the start of one has to be checked.
    fn check_search(&self, call: &Call) -> Result<(), String> {
        let folder = call.text("path")?.unwrap_or_default();
        let pattern = call.text("pattern")?.ok_or("Glob names no pattern.")?;
        let too_wide = |spelled: &str| {
            Err(format!(
                "A search in {spelled} could lead into Jack Pilot's own folder. \
                 Search in a narrower folder, such as one in the project."
            ))
        };
        // Up to the last folder without a wildcard. `\` can hide any character, so it counts as one.
        let end = pattern.find(['*', '?', '[', '{', '\\']);
        let end = end.map_or(pattern.len(), |i| {
            pattern[..i].rfind('/').map_or(0, |slash| slash + 1)
        });
        let (start, rest) = pattern.split_at(end);
        let rest = rest.replace('\\', "");
        let mut parts = rest.split(['/', '{', '}', ',']);
        // `{/a,b}/*` starts in two places.
        let elsewhere = start.is_empty()
            && rest.starts_with(['/', '{'])
            && ["{/", ",/", "{~", ",~"]
                .iter()
                .any(|p| format!("{{{rest}").contains(p));
        if elsewhere || parts.any(|part| part == "..") {
            return too_wide(pattern);
        }
        let joined = Path::new(folder).join(start);
        let joined = joined.to_string_lossy();
        let named = if folder.is_empty() { pattern } else { folder };
        let mut places = vec![(folder, named), (&*joined, pattern)];
        if start.starts_with('~') {
            places.push((start, pattern));
        }
        for (place, spelled) in places {
            for path in meanings(call, place)? {
                let real = self.real(&path, spelled)?;
                let above = match std::fs::metadata(&real) {
                    Err(e) if is_missing(&e) => Ok(false),
                    Err(e) => Err(e),
                    Ok(_) => holds_home(&real, &self.path),
                };
                if above.map_err(|e| format!("Cannot check {spelled}: {e}."))? {
                    return too_wide(spelled);
                }
            }
        }
        Ok(())
    }

    /// Where `path` really leads, if that is not in this folder.
    fn real(&self, path: &Path, spelled: &str) -> Result<PathBuf, String> {
        // Jack or the system may take `..` as the part before it, also where that is no folder.
        for path in [without_dots(path), path.to_path_buf()] {
            let inside = resolve_with(&path, 0, is_missing).and_then(|real| self.holds(&real));
            if inside.map_err(|e| format!("Cannot check {spelled}: {e}."))? {
                return Err(format!(
                    "{spelled} belongs to Jack Pilot itself, so the file tools cannot use it."
                ));
            }
        }
        resolve_with(path, 0, is_missing).map_err(|e| format!("Cannot check {spelled}: {e}."))
    }

    fn holds(&self, real: &Path) -> std::io::Result<bool> {
        if is_inside(real, &self.path) {
            return Ok(true);
        }
        for dir in real.ancestors() {
            match std::fs::metadata(dir) {
                Ok(meta) if (meta.dev(), meta.ino()) == self.identity => return Ok(true),
                Err(e) if !is_missing(&e) => return Err(e),
                _ => {}
            }
        }
        // `/.vol/<device>/<number>` opens a file whose real path nobody gets to know, and the other two can
        // stand before it.
        let special = ["/.vol", "/.nofollow", "/.resolve"];
        if special.iter().any(|dir| is_inside(real, Path::new(dir))) {
            return Err(std::io::Error::other("its real path is unknown"));
        }
        Ok(false)
    }
}

/// Also for a path that goes on below a file. As an error, it would tell that there is such a file.
fn is_missing(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// The paths that Jack can mean by `spelled`. It expands `~`, and takes a relative path from the session's
/// folder, except in a sub-agent with a checkout of its own: the hook is not told where that is.
fn meanings(call: &Call, spelled: &str) -> Result<Vec<PathBuf>, String> {
    let mut folders = vec![call.cwd.clone()];
    let sub_agent = call.agent_id.as_ref().is_some_and(|id| !id.is_null());
    if sub_agent && Path::new(spelled).is_relative() && !spelled.starts_with('~') {
        if Path::new(spelled)
            .components()
            .any(|c| c == Component::ParentDir)
        {
            return Err(format!("Use an absolute path instead of {spelled}."));
        }
        let others = other_checkouts(&call.cwd);
        folders.extend(others.map_err(|e| format!("Cannot check {spelled}: {e}."))?);
    }
    let (start, rest) = spelled.split_once('/').unwrap_or((spelled, ""));
    let home = in_home(&call.cwd, start, rest);
    Ok(folders
        .iter()
        .map(|dir| dir.join(spelled))
        .chain(home)
        .collect())
}

/// The other checkouts of the repository around `folder`, as git's files name them. Git itself is not asked:
/// reads are frequent, and must not wait for it.
fn other_checkouts(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut tops = folder.ancestors();
    let Some(top) = tops.find(|dir| std::fs::symlink_metadata(dir.join(".git")).is_ok()) else {
        return Ok(Vec::new());
    };
    let mut git = top.join(".git");
    if git.is_file() {
        let text = read(&git)?.unwrap_or_default();
        let real = text.trim().strip_prefix("gitdir:").unwrap_or_default();
        git = resolve(&top.join(real.trim()), 0)?;
        if let Some(common) = read(&git.join("commondir"))? {
            git = resolve(&git.join(common.trim()), 0)?;
        }
    }
    let mut found: Vec<PathBuf> = git.parent().map(Into::into).into_iter().collect();
    match std::fs::read_dir(git.join("worktrees")) {
        Err(e) if is_missing(&e) => {}
        entries => {
            for entry in entries? {
                let entry = entry?.path();
                // It names the `.git` in the checkout.
                if let Some(text) = read(&entry.join("gitdir"))? {
                    found.extend(entry.join(text.trim()).parent().map(Into::into));
                }
            }
        }
    }
    // The session can run in a part of the repository.
    let part = folder.strip_prefix(top).unwrap_or(Path::new(""));
    let parts: Vec<_> = found.iter().map(|top| top.join(part)).collect();
    found.extend(parts);
    Ok(found)
}

/// The file the system would open for `path`. Its last parts need not exist, and links are followed
/// even when they lead nowhere yet.
fn resolve(path: &Path, links: u8) -> std::io::Result<PathBuf> {
    resolve_with(path, links, |e| e.kind() == ErrorKind::NotFound)
}

/// [`resolve`] that goes on after the errors that `missing` names.
fn resolve_with(
    path: &Path,
    links: u8,
    missing: fn(&std::io::Error) -> bool,
) -> std::io::Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Err(e) if missing(&e) => {}
        done => return done,
    }
    let unclear = || std::io::Error::other("it does not lead to a file");
    // `file_name` is `None` for a path that ends in `..`, which means nothing below a missing folder.
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(unclear());
    };
    match std::fs::read_link(path) {
        Ok(_) if links == 32 => Err(unclear()),
        Ok(link) => resolve_with(&parent.join(link), links + 1, missing),
        // Not there at all, or there but no link: the parent decides.
        Err(_) => Ok(resolve_with(parent, links, missing)?.join(name)),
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
    /// A relative one is meant from every folder.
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
    let mut any_repository = false;
    for dir in target.ancestors().skip(1) {
        if !dir.starts_with(folder) {
            break;
        }
        follow(&dir.join(".mcp.json"), 0, &mut found)?;
        // Deep enough for `.jack/plugin/hooks/hooks.json`.
        follow(&dir.join(".jack"), 3, &mut found)?;
        any_repository |= repository(git, dir, &mut found)?;
    }
    // The session's folder can be a part of a repository whose hooks lie inside that part, and that
    // repository a part of another one.
    for dir in folder.ancestors().skip(1) {
        any_repository |= repository(git, dir, &mut found)?;
    }
    // The answers above include the user's settings.
    if !any_repository {
        user_folders(git, folder, &mut found)?;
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
            scripts(folder, &config[key], None, &mut found)?;
        }
    }
    if let Some(dir) = std::env::var_os("GIT_TEMPLATE_DIR").filter(|dir| !dir.is_empty()) {
        for_new_repositories(dir.into(), &mut found)?;
    }
    let (relative, mut found): (Vec<_>, Vec<_>) = found
        .into_iter()
        .partition(|place| place.path.is_relative());
    for dir in target.ancestors().skip(1) {
        if !dir.starts_with(folder) {
            break;
        }
        for place in &relative {
            // `dir` can be missing, and `..` means nothing below it then.
            for_new_repositories(without_dots(&dir.join(&place.path)), &mut found)?;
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

/// Collects a folder from which new repositories get their hooks: the template folder, whose content git
/// copies, or the user's hooks folder. Git looks for a relative one where the new repository will be,
/// which can be any folder.
fn for_new_repositories(path: PathBuf, found: &mut Vec<Place>) -> std::io::Result<()> {
    if path.is_relative() {
        found.push(path.into());
        return Ok(());
    }
    let real = resolve(&path, 0)?;
    // Deep enough for `hooks/post-checkout`.
    follow(&real, 2, found)?;
    found.push(real.into());
    Ok(())
}

/// Collects the folders that the user's settings name for new repositories, and the files that decide
/// which ones these are. `dir` is in no repository.
fn user_folders(git: &Git, dir: &Path, found: &mut Vec<Place>) -> std::io::Result<()> {
    all_settings(git, dir, Wanted::ForNewRepositories, found)
        .map_err(|e| std::io::Error::other(format!("{NO_ANSWER} about the user's settings: {e}")))
}

/// Collects what the repository in `dir` leads to, and returns whether there is one.
fn repository(git: &Git, dir: &Path, found: &mut Vec<Place>) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(dir.join(".git")) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        // Any other error comes back below.
        _ => {}
    }
    let mut all = || {
        follow_git(dir, found)?;
        hooks_in_use(git, dir, found)?;
        all_settings(git, dir, Wanted::All, found)
    };
    all().map(|()| true).map_err(|e| {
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
    /// For one question.
    limit: Duration,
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
        let output = launch::run(command, b"", self.limit.min(left), Stdio::null())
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

/// What to look for in git's configuration, apart from its files.
#[derive(Clone, Copy, PartialEq)]
enum Wanted {
    All,
    /// The hooks folder and the template folder.
    ForNewRepositories,
}

fn all_settings(
    git: &Git,
    dir: &Path,
    wanted: Wanted,
    found: &mut Vec<Place>,
) -> std::io::Result<()> {
    let mut read = Vec::new();
    let conditional = settings(git, dir, None, wanted, &mut read, found)?;
    conditional_files(git, dir, conditional, wanted, read, found)
}

/// Collects the files that git's configuration consists of, and the hooks folders and scripts that
/// settings in it name. `only` is one file that does not count now; without it, all that count are
/// read. Adds what was read to `read`, and returns the files that a condition may keep out.
fn settings(
    git: &Git,
    dir: &Path,
    only: Option<&Path>,
    wanted: Wanted,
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
        } else if key == "init.templatedir" {
            // Without a value git copies nothing.
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                for_new_repositories(expand(value)?, found)?;
            }
        } else if key == "core.hookspath" {
            // Also when a later value wins now: on another branch, or without a variable that is
            // set here, this one can be in force.
            let value =
                value.ok_or_else(|| std::io::Error::other("core.hooksPath has no value"))?;
            if !value.is_empty() && wanted == Wanted::ForNewRepositories {
                for_new_repositories(expand(value)?, found)?;
            } else if !value.is_empty() {
                let hooks = resolve(&dir.join(expand(value)?), 0)?;
                follow(&hooks, 1, found)?;
                found.push(hooks.into());
            }
        } else if wanted == Wanted::All {
            let value = String::from_utf8_lossy(value.unwrap_or_default());
            if starts_a_program(&key, &value) {
                let command = shell_command(&key, &value);
                scripts(dir, &Value::String(command), Some(&key), found)?;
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
    wanted: Wanted,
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
        files.extend(settings(git, dir, Some(&file), wanted, &mut read, found)?);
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

/// The address that git puts in place of the start of another one, from the key of that setting.
fn replacing_address(key: &str) -> Option<&str> {
    let key = key.strip_prefix("url.")?;
    key.strip_suffix(".insteadof")
        .or_else(|| key.strip_suffix(".pushinsteadof"))
}

/// Whether git runs `value` as a command. Git prints the last part of a key in lower case.
fn starts_a_program(key: &str, value: &str) -> bool {
    if let Some(address) = replacing_address(key) {
        return is_address_command(address);
    }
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
    // The command is in the key there.
    let value = replacing_address(key).unwrap_or(value);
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

/// Collects the files that the commands in `config` name when they start in `folder`. `setting` is
/// git's name for it.
fn scripts(
    folder: &Path,
    config: &Value,
    setting: Option<&str>,
    found: &mut Vec<Place>,
) -> std::io::Result<()> {
    match config {
        Value::Array(items) => items
            .iter()
            .try_for_each(|v| scripts(folder, v, setting, found)),
        Value::Object(items) => items
            .values()
            .try_for_each(|v| scripts(folder, v, setting, found)),
        Value::String(text) => {
            let words = possible_paths(text);
            let start = BTreeSet::from([folder.to_path_buf()]);
            let mut folders = start.clone();
            possible_folders(text, start, &mut folders)?;
            for folder in &folders {
                for (path, sure) in words.iter().flat_map(|word| readings(folder, word)) {
                    // `cd build && ../check.sh` works as soon as somebody makes the folder.
                    let short = without_dots(&path);
                    for path in [Some(&path), Some(&short).filter(|short| **short != path)] {
                        let Some(path) = path else { continue };
                        // A script that is missing now would run as soon as somebody writes it.
                        if !path.is_dir() && (sure || path.exists()) {
                            // A word that cannot be a path is no script either.
                            found.extend(resolve(path, 0).map(|path| Place {
                                path,
                                setting: setting.map(Into::into),
                            }));
                        }
                    }
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Adds every folder to `all` in which a part of the command `text` can run when it starts in one of
/// `now`. What a program does with its words is unknown, so each can be a command of its own.
fn possible_folders(
    text: &str,
    mut now: BTreeSet<PathBuf>,
    all: &mut BTreeSet<PathBuf>,
) -> std::io::Result<()> {
    let commands = shell_commands(text);
    // Elsewhere a `cd` may be left out or run in a subshell, so the folder before it counts as well.
    let plain = commands.iter().all(|(words, end)| {
        let first = words.first().map_or("", String::as_str);
        *end != End::Other
            && ![
                "if", "while", "until", "for", "select", "case", "function", "{",
            ]
            .contains(&first)
    });
    // Where a list of commands with `&&` can have stopped.
    let mut stopped = BTreeSet::new();
    let mut outside = Vec::new();
    let mut after_and = false;
    for (words, end) in &commands {
        let mut here = now.clone();
        for (i, word) in words.iter().enumerate() {
            let mut rest = words[i + 1..].iter().map(String::as_str);
            let to = match word.as_str() {
                "cd" | "pushd" => rest
                    .find(|w| *w == "-" || !w.starts_with('-'))
                    .or(Some("~")),
                "popd" => Some("-"),
                "-C" => rest.next(),
                _ => None,
            };
            let Some(to) = to else { continue };
            let mut next = BTreeSet::new();
            if to == "-" {
                next.clone_from(all);
            } else {
                for from in &now {
                    let (found, sure) = entered(from, to);
                    next.extend(found);
                    if !sure {
                        stopped.insert(from.clone());
                    }
                }
            }
            all.extend(next.iter().cloned());
            if all.len() > MOST_FOLDERS {
                let error = "a command in the settings changes its folder too often";
                return Err(std::io::Error::other(error));
            }
            here.extend(next.iter().cloned());
            // `git -C dir` counts for this command alone.
            if word != "-C" {
                if plain && i == 0 {
                    now = next;
                } else {
                    now.extend(next);
                }
            }
        }
        for word in words {
            // A word without a space cannot change to a folder.
            if word != text && word.contains(char::is_whitespace) {
                possible_folders(word, here.clone(), all)?;
            }
        }
        if words.first().is_some_and(|word| word != "cd") {
            stopped.extend(now.iter().cloned());
        }
        match end {
            // The list goes on in the next line.
            End::Next if after_and && words.is_empty() => continue,
            End::Next | End::Other => now.append(&mut stopped),
            End::Open => outside.push((now.clone(), std::mem::take(&mut stopped))),
            End::Close => {
                if let Some(before) = outside.pop() {
                    (now, stopped) = before;
                    stopped.extend(now.iter().cloned());
                }
            }
            End::And => {}
        }
        after_and = *end == End::And;
    }
    Ok(())
}

/// The folders to which `cd to` can lead, and whether it does so for sure.
fn entered(from: &Path, to: &str) -> (Vec<PathBuf>, bool) {
    let literal = from.join(to);
    let (start, rest) = to.split_once('/').unwrap_or((to, ""));
    let mut sure = true;
    let mut found = Vec::new();
    if let Some(path) = in_home(from, start, rest) {
        found.push(path);
    } else if start.starts_with('$') {
        // The variable can hold any folder, this one too.
        sure = false;
        found.push(from.join(rest.trim_start_matches('/')));
    }
    if found.is_empty() || literal.is_dir() {
        found.push(literal);
    }
    // Whoever leaves a missing folder with `..` was in it, so it is there by then.
    sure &= found.iter().all(|path| without_dots(path).is_dir());
    let found = found.iter().flat_map(|path| {
        // A shell takes `..` as the folder it came through, also after a link. Git and others follow
        // the link first.
        let short = without_dots(path);
        let real = resolve(path, 0).ok();
        let real = real.filter(|real| resolve(&short, 0).ok().as_ref() != Some(real));
        [Some(short), real]
    });
    (found.flatten().collect(), sure)
}

/// The path that `start` and `/rest` name if `start` stands for the user's home. `~name` is read like
/// this whatever the name is, which can only refuse more.
fn in_home(folder: &Path, start: &str, rest: &str) -> Option<PathBuf> {
    if !start.starts_with('~') && !["$HOME", "${HOME}"].contains(&start) {
        return None;
    }
    let home = folder.join(std::env::home_dir()?);
    Some(home.join(rest.trim_start_matches('/')))
}

/// What `word` can mean as a path in `folder`, and whether it is one for sure. Otherwise it counts
/// only if there is such a file.
fn readings(folder: &Path, word: &str) -> Vec<(PathBuf, bool)> {
    let mut found = vec![(folder.join(word), word.contains('/'))];
    let (start, rest) = word.split_once('/').unwrap_or((word, ""));
    // `$PROJECT/scripts/check.sh`, or a folder whose name starts like that.
    if start.starts_with('$') && start != word {
        found.push((folder.join(rest), rest.contains('/')));
    }
    found.extend(in_home(folder, start, rest).map(|path| (path, true)));
    found
}

/// `path` with every `..` taken as the part before it, without a look at links.
fn without_dots(path: &Path) -> PathBuf {
    let mut short = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            short.pop();
        } else {
            short.push(part);
        }
    }
    short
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
        for word in shell_commands(&text)
            .into_iter()
            .flat_map(|(words, _)| words)
        {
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

/// What comes after a command in a shell.
#[derive(Clone, Copy, PartialEq)]
enum End {
    /// `;`, a new line or nothing.
    Next,
    /// `&&`
    And,
    /// `(`
    Open,
    /// `)`
    Close,
    /// `|`, `||`, `&` or a backquote.
    Other,
}

/// The commands a shell makes of `text`, each as its words without the quotes. Nothing in them is
/// expanded.
fn shell_commands(text: &str) -> Vec<(Vec<String>, End)> {
    let mut commands = Vec::new();
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut last = ' ';
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let before = std::mem::replace(&mut last, c);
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
            (None, _) if " \t\n`;&|()<>".contains(c) => {
                words.push(std::mem::take(&mut word));
                let end = match c {
                    ' ' | '\t' | '<' | '>' => continue,
                    // `2>&1` and `&>file`
                    '&' if "<>".contains(before) || chars.peek() == Some(&'>') => continue,
                    '&' if chars.next_if_eq(&'&').is_some() => End::And,
                    ';' | '\n' => End::Next,
                    '(' => End::Open,
                    ')' => End::Close,
                    _ => End::Other,
                };
                commands.push((std::mem::take(&mut words), end));
            }
            (None, _) => word.push(c),
        }
    }
    words.push(word);
    commands.push((words, End::Next));
    for (words, _) in &mut commands {
        words.retain(|word| !word.is_empty());
    }
    commands
}

fn read(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_limits_stay_as_they_are() {
        // A busy Mac is no reason to raise them: `launch` waits for git before a start.
        let limits = [GIT_TIME_LIMIT, ALL_GIT_TIME_LIMIT, TIME_LIMIT];
        assert_eq!(limits, [3, 9, 10].map(Duration::from_secs));
        let used = Limits::default();
        assert_eq!([used.question, used.all_questions, used.call], limits);
        assert_eq!(used.before_a_start, Duration::from_secs(11));
    }
}
