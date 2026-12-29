//! The one place that decides how Jack is started.
//!
//! Jack allows every tool that has no rule, shell commands included. A wrong option here gives a
//! phone full access to this Mac, so [`prepare`] refuses to launch when anything is unclear.

use std::ffi::{CString, OsStr, OsString};
use std::fmt;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use jack_pilot_proto::identity::{create_private_dir, write_private};
use serde_json::{json, Value};
use uuid::Uuid;

use super::{guard, version};
use crate::model::ForJack;
use crate::session::touches_state;

/// The tools that can run shell commands. Jack takes exact names here, no patterns.
const ASK: &str = "Bash,Monitor,WatchOutput";
/// Changes what a session may do, or how it looks to other programs, when it is inherited.
const REMOVED: [&str; 10] = [
    "JACK_PERM_ASK",
    "JACK_PERM_DENY",
    "JACK_WAIT_CONVERT",
    "JACK_POLL_BACKOFF",
    "JACK_PERMISSION_MODE",
    "JACK_OUTSIDE_READ",
    "JACK_PEER_SOCKET_DIRS",
    // These hold commands or paths that Jack runs without asking.
    "JACK_BASH_SCRIPT",
    "JACK_BASH_SHIM_PATH",
    "JACK_STALL_NOTIFY_CMD",
];
/// Jack takes its model from these and has no setting for them. A key is optional.
const MODEL: [&str; 2] = ["JACK_BASE_URL", "JACK_MODEL"];
/// Seconds. When it is over Jack lets the call run, so the guard gives up long before.
const HOOK_TIME_LIMIT: u32 = 600;
const CHECK_TIME_LIMIT: Duration = Duration::from_secs(20);
/// How long a start waits in all for a git that did not answer the guard in time. No check of the guard begins
/// later, so with the guard's own limit for git this is at most 20 seconds.
pub(super) const GIT_PATIENCE: Duration = Duration::from_secs(11);
/// Another one for all starts of this process. Only a program of the tests' own sets it.
static OTHER_PATIENCE: OnceLock<Duration> = OnceLock::new();
/// How long Jack may take to say whether it knows `--bridge-fd`.
const BRIDGE_TIME_LIMIT: Duration = Duration::from_secs(10);
/// No descriptor of Jack has this number when it is asked, because it gets only the first three.
const NOT_OPEN: &str = "99";
/// The end of the error of a command that ran out of time.
const TOO_LATE: &str = "did not answer in time";

/// Why Jack is not started when git was too slow for the guard again and again. It names the project's path.
#[derive(Debug)]
pub(crate) struct GitTooSlow(String);

impl fmt::Display for GitTooSlow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "git {TOO_LATE}, so Jack is not started. {}", self.0)
    }
}

impl std::error::Error for GitTooSlow {}

#[derive(Clone, Copy, Debug)]
pub enum Session {
    New(Uuid),
    Resume(Uuid),
}

#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// The `jack` program.
    pub jack: &'a Path,
    /// The `jack-pilot` program, which Jack calls to check file changes.
    pub guard: &'a Path,
    /// The daemon's own folder. The hook's definition is written here.
    pub state_dir: &'a Path,
    /// The project. Jack must already trust it.
    pub folder: &'a Path,
    pub name: &'a str,
    pub session: Session,
}

/// How to start Jack. Everything not named here is inherited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env_set: Vec<(&'static str, &'static str)>,
    /// Removed before `env_set` is applied.
    pub env_remove: Vec<OsString>,
    pub folder: PathBuf,
    /// What `jack --version` printed.
    pub version: String,
    /// Whether this Jack takes one end of a line to the daemon, see `bridge.rs`. The arguments don't have it.
    pub bridge: bool,
    /// For the log on this Mac only: these lines name the user's MCP servers.
    pub warnings: Vec<String>,
}

impl Launch {
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args).current_dir(&self.folder);
        for name in &self.env_remove {
            command.env_remove(name);
        }
        command.envs(self.env_set.iter().copied());
        command
    }
}

/// The names of the model settings that are missing, empty or only spaces in `env`.
pub(crate) fn missing_model_settings(env: &[(OsString, OsString)]) -> Vec<&'static str> {
    let set = |name: &&str| {
        env.iter()
            .any(|(k, v)| k == name && !v.to_string_lossy().trim().is_empty())
    };
    MODEL.into_iter().filter(|name| !set(name)).collect()
}

/// The option with which Jack gets its end of the line.
pub(crate) fn bridge_option(descriptor: impl fmt::Display) -> [OsString; 2] {
    ["--bridge-fd".into(), descriptor.to_string().into()]
}

/// Asks Jack for its version and nothing else: no update, and no settings of a project.
pub(crate) fn version_command(jack: &Path) -> Command {
    let mut command = Command::new(jack);
    command
        .arg("--version")
        .current_dir("/")
        .env("JACK_AUTO_UPDATE", "0");
    command
}

/// Makes all later starts of this process wait so long for git.
pub(crate) fn wait_for_git_before_a_start(limit: Duration) {
    let _ = OTHER_PATIENCE.set(limit);
}

/// Builds the launch and proves that the guard works. `inherited` is the environment Jack will get.
pub fn prepare(
    request: &Request<'_>,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> Result<Launch> {
    prepare_with(request, inherited, &ForJack::default())
}

/// [`prepare`] for tests, whose guard may wait longer for git on a busy Mac. The start has to wait longer then
/// as well.
#[doc(hidden)]
pub fn prepare_with_limits(
    request: &Request<'_>,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
    limits: guard::Limits,
) -> Result<Launch> {
    prepare_in(
        request,
        inherited,
        &ForJack::default(),
        limits.before_a_start,
    )
}

/// [`prepare`] with what is different for Jack in `inherited`. The launch does not have it: whoever starts it
/// applies it to its command.
pub(crate) fn prepare_with(
    request: &Request<'_>,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
    model: &ForJack,
) -> Result<Launch> {
    let patience = OTHER_PATIENCE.get().copied().unwrap_or(GIT_PATIENCE);
    prepare_in(request, inherited, model, patience)
}

/// `patience` is how long this start waits in all for a git that is too slow for the guard.
fn prepare_in(
    request: &Request<'_>,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
    model: &ForJack,
    patience: Duration,
) -> Result<Launch> {
    let mut env: Vec<(OsString, OsString)> = inherited.into_iter().collect();
    let missing = model.missing(&env);
    ensure!(
        missing.is_empty(),
        "Jack has no model configured: {} not set for the daemon",
        missing.join(" and ")
    );

    let name = request.name;
    // Jack would read a leading dash as an option.
    ensure!(
        !name.trim().is_empty() && !name.starts_with('-') && !name.contains(char::is_control),
        "this session name cannot be used"
    );
    ensure!(
        request.jack.is_absolute(),
        "the path to jack is not absolute"
    );
    let folder = std::fs::canonicalize(request.folder)
        .with_context(|| format!("cannot open {}", request.folder.display()))?;
    ensure!(folder.is_dir(), "{} is not a folder", folder.display());
    ensure!(
        !guard::has_protected_name(&folder),
        "{} is part of Jack's or git's own files",
        folder.display()
    );

    let path = env.iter().rev().find(|(k, _)| k == "PATH");
    let path = path.map(|(_, v)| v.clone());
    let git = find_git(path.as_ref(), &folder);
    let plugin = request.state_dir.join("jack-plugin");
    let hook = write_plugin(&plugin, request.guard, &git, request.state_dir)?;
    let plugin = std::fs::canonicalize(plugin)?;
    let state = std::fs::canonicalize(request.state_dir)?;
    let guard = std::fs::canonicalize(request.guard)
        .with_context(|| format!("the guard program {} is missing", request.guard.display()))?;
    // Jack may write anywhere in the folder, so a session could replace its own guard.
    for own in [&plugin, &guard, request.guard] {
        ensure!(
            !own.starts_with(&folder),
            "{} contains Jack Pilot's own files",
            folder.display()
        );
    }
    ensure!(
        !touches_state(&folder, &state).context("the state folder cannot be compared")?,
        "{} contains or belongs to Jack Pilot's own files",
        folder.display()
    );

    let removed = |name: &OsStr| {
        REMOVED.iter().any(|r| name == *r) || name.as_encoded_bytes().starts_with(b"HERDR_")
    };
    let env_remove = env
        .iter()
        .map(|(name, _)| name.clone())
        .filter(|name| removed(name))
        .collect();
    let env_set = vec![
        ("JACK_PERM_ASK", ASK),
        ("JACK_AUTO_UPDATE", "0"),
        // Jack asks nobody about what these two do. The first makes a loop of its own out of an approved command
        // that begins with a long `sleep`, and runs it beside that command.
        ("JACK_WAIT_CONVERT", "0"),
        // The second runs an approved command again and again, as long as it says the same as the time before.
        ("JACK_POLL_BACKOFF", "0"),
    ];
    env.retain(|(name, _)| !removed(name));
    env.extend(env_set.iter().map(|(k, v)| (k.into(), v.into())));

    let here = |program: &OsStr, args: &[&OsStr]| {
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&folder)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)));
        command
    };
    let jack = |args: &[&OsStr]| {
        let mut command = here(request.jack.as_os_str(), args);
        // Only here: the guard and the git that it asks have no use for them.
        model.apply(&mut command);
        let output = run(command, b"", CHECK_TIME_LIMIT, Stdio::null())?;
        anyhow::Ok((output.status, output.stdout))
    };

    let ask_guard = |input: &[u8]| {
        let args = ["-c".as_ref(), hook.as_ref()];
        let command = here("/bin/sh".as_ref(), &args);
        run(command, input, CHECK_TIME_LIMIT, Stdio::piped())
    };
    let wait_for_git = |limit| {
        let command = here(git.as_os_str(), &["--version".as_ref()]);
        // Whatever it says, the guard is asked again.
        let _ = run(command, b"", limit, Stdio::null());
    };
    let begin = Instant::now();
    let now = || begin.elapsed();
    check_guard(
        &folder,
        &state,
        &git,
        ask_guard,
        wait_for_git,
        now,
        patience,
    )?;
    let (status, version) = jack(&["--version".as_ref()])?;
    ensure!(status.success(), "jack --version failed ({status})");
    // Jack skips what it cannot load without saying so, and a project can exclude plugins by name.
    let (status, hooks) = jack(&[
        "--plugin-dir".as_ref(),
        plugin.as_ref(),
        "--dump-hooks".as_ref(),
        "--json".as_ref(),
    ])?;
    ensure!(status.success(), "Jack could not list its hooks ({status})");
    let hooks: Value = serde_json::from_slice(&hooks).context("Jack's list of hooks is damaged")?;
    ensure!(
        contains(&hooks, &hook),
        "Jack does not load Jack Pilot's guard in this folder; is it in .jack/exclude-plugins?"
    );

    let mut args: Vec<OsString> = [
        "--print",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-mode",
        "default",
        "--name",
        name,
        // `--settings` would be the obvious way to add a hook, but Jack ignores it in a session.
        "--plugin-dir",
    ]
    .map(OsString::from)
    .into();
    args.push(plugin.into());
    let (flag, id) = match request.session {
        Session::New(id) => ("--session-id", id),
        Session::Resume(id) => ("--resume", id),
    };
    args.extend([flag.into(), id.to_string().into()]);

    let asked = bridge_option(NOT_OPEN);
    let asked: Vec<&OsStr> = asked.iter().chain(&args).map(OsString::as_ref).collect();
    let mut command = here(request.jack.as_os_str(), &asked);
    model.apply(&mut command);
    let bridge = knows_bridge(run(command, b"", BRIDGE_TIME_LIMIT, Stdio::piped()));

    let (status, servers) = jack(&["--dump-mcp".as_ref(), "--json".as_ref()])?;
    let mut warnings = match serde_json::from_slice::<Vec<Value>>(&servers) {
        Ok(servers) if status.success() => unstartable(&servers, path.as_ref(), &folder),
        _ => vec!["Jack could not list its MCP servers".into()],
    };
    warnings.extend(bridge.as_ref().err().cloned());

    Ok(Launch {
        program: request.jack.into(),
        args,
        env_set,
        env_remove,
        folder,
        version: String::from_utf8_lossy(&version).trim().into(),
        bridge: bridge.unwrap_or(false),
        warnings,
    })
}

/// Whether Jack takes one end of a line, from its answer to an end that is not there. With that no session
/// starts, whether Jack knows the option or not. The version would not tell: Jack can be built without it.
///
/// An error is an answer that nobody expects. Then it gets no line, and the log on this Mac says why.
fn knows_bridge(answer: Result<Output>) -> Result<bool, String> {
    let what = "Jack did not say whether it takes a private line, so it gets none";
    let output = answer.map_err(|e| format!("{what}: {e:#}"))?;
    let said = String::from_utf8_lossy(&output.stderr);
    let says = |line: String| said.lines().any(|l| l.trim() == line);
    if output.status.code() == Some(1) {
        if says(format!(
            "error: --bridge-fd: descriptor {NOT_OPEN} is not open"
        )) {
            return Ok(true);
        }
        if says("error: unknown option '--bridge-fd'".into()) {
            return Ok(false);
        }
    }
    let said = version::shown(&said);
    Err(format!("{what} ({}): {said}", output.status))
}

/// Whether a Jack that ended at once has refused the option after all. `said` is its standard error.
pub(crate) fn refuses_bridge(said: &str) -> bool {
    let mut lines = said.lines().map(str::trim);
    lines.any(|line| line.starts_with("error: ") && line.contains("--bridge-fd"))
}

/// The git a session would use, unless the session could replace it.
fn find_git(path: Option<&OsString>, folder: &Path) -> PathBuf {
    path.into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| Some(std::fs::canonicalize(dir).ok()?.join("git")))
        .find(|git| {
            let real = std::fs::canonicalize(git);
            real.is_ok_and(|real| {
                real.is_file() && is_executable(&real) && !real.starts_with(folder)
            }) && !git.starts_with(folder)
        })
        // The guard asks it about every file change, and refuses if it is missing.
        .unwrap_or_else(|| "/usr/bin/git".into())
}

/// A shell passes over a file that this user may not run.
fn is_executable(file: &Path) -> bool {
    CString::new(file.as_os_str().as_bytes()).is_ok_and(|file| {
        // SAFETY: `file` is a valid string and lives during the call.
        unsafe { libc::access(file.as_ptr(), libc::X_OK) == 0 }
    })
}

/// Writes the plugin that adds the guard to a session, and returns the hook's command.
fn write_plugin(plugin: &Path, guard: &Path, git: &Path, state: &Path) -> Result<String> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _lock = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    ensure!(guard.is_absolute(), "the path to the guard is not absolute");
    let guard = guard
        .to_str()
        .context("the path to the guard is not valid UTF-8")?;
    let git = git.to_str().context("the path to git is not valid UTF-8")?;
    ensure!(
        state.is_absolute(),
        "the path to the state folder is not absolute"
    );
    let state = state
        .to_str()
        .context("the path to the state folder is not valid UTF-8")?;
    let command = guard::command(guard, git, state);
    let hooks = json!({ "hooks": { "PreToolUse": [{ "hooks": [
        { "type": "command", "command": command, "timeout": HOOK_TIME_LIMIT }
    ] }] } });
    // Jack loads a plugin without a manifest too, but leaves it out of the list of hooks.
    let manifest = json!({ "name": "jack-pilot-guard" });
    for (dir, file, content) in [
        ("hooks", "hooks.json", hooks),
        (".claude-plugin", "plugin.json", manifest),
    ] {
        let dir = plugin.join(dir);
        create_private_dir(&dir)?;
        write_private(&dir.join(file), content.to_string().as_bytes())?;
    }
    Ok(command)
}

/// Runs the hook the way Jack does. A guard that refuses everything is as broken as one that allows
/// everything, so both answers are checked.
///
/// The guard gives git little time, because Jack waits for it during a session. Here there is more: when git
/// was too slow for the guard, `wait_for_git` lets it answer once without being stopped so soon, and then the
/// guard is asked again, until `patience` is over. Any other answer counts the first time. `now` is a clock.
fn check_guard(
    folder: &Path,
    state: &Path,
    git: &Path,
    ask_guard: impl Fn(&[u8]) -> Result<Output>,
    wait_for_git: impl Fn(Duration),
    now: impl Fn() -> Duration,
    patience: Duration,
) -> Result<()> {
    const ANY: &str = "jack-pilot-guard-check.txt";
    let too_slow = format!("{} {TOO_LATE}.", git.display());
    // For all calls below together.
    let mut waited = Duration::ZERO;
    let write = |file: &str| ("Write", folder.join(file), file.to_string());
    let own = |tool| {
        let what = format!("a {tool} in Jack Pilot's own folder");
        (tool, state.join(ANY), what)
    };
    for ((tool, path, what), allowed) in [
        (write(".git/hooks/pre-commit"), false),
        (write(".jack/settings.json"), false),
        (write(".mcp.json"), false),
        (write(ANY), true),
        (own("Read"), false),
        (own("Write"), false),
        (
            ("Read", folder.join(ANY), "a Read in the project".into()),
            true,
        ),
    ] {
        let mut input = json!({ "file_path": path });
        if tool == "Write" {
            input["content"] = "".into();
        }
        let call = json!({
            "hook_event_name": "PreToolUse",
            "cwd": folder,
            "tool_name": tool,
            "tool_input": input,
        });
        loop {
            let begin = now();
            let output = ask_guard(call.to_string().as_bytes())?;
            let status = output.status;
            let expected = if allowed { 0 } else { guard::REFUSED.into() };
            // Jack could read any output as an answer of its own.
            let silent = output.stdout.is_empty();
            if status.code() == Some(expected) && silent {
                break;
            }
            let reason = String::from_utf8_lossy(&output.stderr);
            let Some(reason) = reason.lines().find(|line| line.contains(guard::NO_ANSWER)) else {
                bail!(
                    "the guard gives a wrong answer for {what} ({status}), so Jack is not started"
                );
            };
            // Only a refusal can be for want of time.
            let refused = status.code() == Some(guard::REFUSED.into()) && silent;
            if !(allowed && refused && reason.ends_with(&too_slow)) {
                // The guard works then, and somebody has to mend the repository.
                bail!("Jack is not started, because git does not answer the guard here. {reason}");
            }
            wait_for_git(patience.saturating_sub(waited + (now() - begin)));
            waited += now() - begin;
            if waited >= patience {
                return Err(GitTooSlow(reason.into()).into());
            }
        }
    }
    Ok(())
}

fn contains(value: &Value, text: &str) -> bool {
    match value {
        Value::String(s) => s == text,
        Value::Array(items) => items.iter().any(|v| contains(v, text)),
        Value::Object(items) => items.values().any(|v| contains(v, text)),
        _ => false,
    }
}

/// The servers whose program cannot be found. launchd gives the daemon a much shorter `PATH` than a
/// terminal has. Other variables a server may want are not written down anywhere.
fn unstartable(servers: &[Value], path: Option<&OsString>, folder: &Path) -> Vec<String> {
    let dirs: Vec<PathBuf> = path.map_or(Vec::new(), |p| std::env::split_paths(p).collect());
    servers
        .iter()
        .filter_map(|server| {
            let program = server["command"].as_str()?;
            let found = if program.contains('/') {
                folder.join(program).is_file()
            } else {
                dirs.iter().any(|d| folder.join(d).join(program).is_file())
            };
            let name = server["name"].as_str().unwrap_or("without a name");
            (!found).then(|| {
                format!("MCP server {name} will not start: its program is not in the daemon's PATH")
            })
        })
        .collect()
}

/// Lets a new process have none of the daemon's open files but its first three. **Every program that the
/// running daemon starts goes through here.**
///
/// macOS cannot open a pipe or a socketpair, or accept a connection, and mark it close-on-exec in one step.
/// In between, another thread may start a program, and that would get it: a phone's connection, the input of
/// a session, or the daemon's end of a line to Jack, with which it could answer every request.
pub(crate) fn keep_files_away(command: &mut Command) {
    // SAFETY: the closure makes only system calls that are allowed between fork and exec.
    unsafe {
        command.pre_exec(|| {
            // Marked and not closed: one of them reports a failed start.
            for fd in 3..libc::getdtablesize() {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
}

/// Runs a short command in its own process group, which is gone when this returns. What it writes to
/// `stderr` is in the output if that is a pipe.
pub(super) fn run(
    command: Command,
    input: &[u8],
    limit: Duration,
    stderr: Stdio,
) -> Result<Output> {
    run_keeping(command, input, limit, stderr, u64::MAX)
}

/// [`run`] that keeps at most `most` bytes of each output. The rest is read and dropped.
pub(crate) fn run_keeping(
    mut command: Command,
    input: &[u8],
    limit: Duration,
    stderr: Stdio,
    most: u64,
) -> Result<Output> {
    let program = command.get_program().to_string_lossy().into_owned();
    keep_files_away(&mut command);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .process_group(0)
        .spawn()
        .with_context(|| format!("cannot run {program}"))?;
    let (mut stdin, stdout, stderr) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take());
    std::thread::scope(|scope| {
        scope.spawn(move || {
            // It may exit without reading.
            let _ = stdin.take().map(|mut s| s.write_all(input));
        });
        let stdout = scope.spawn(move || read_all(stdout, most));
        let stderr = scope.spawn(move || read_all(stderr, most));
        let deadline = Instant::now() + limit;
        let status = loop {
            match child.try_wait() {
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                status => break status,
            }
        };
        // SAFETY: only sends a signal. Anything left in the group would keep the pipes open.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let stdout = stdout.join().unwrap_or_default();
        let stderr = stderr.join().unwrap_or_default();
        match status? {
            Some(status) => Ok(Output {
                status,
                stdout,
                stderr,
            }),
            None => {
                let _ = child.wait();
                bail!("{program} {TOO_LATE}")
            }
        }
    })
}

fn read_all(pipe: Option<impl Read>, most: u64) -> Vec<u8> {
    let mut all = Vec::new();
    if let Some(mut pipe) = pipe {
        let _ = (&mut pipe).take(most).read_to_end(&mut all);
        // So that it never stands still with a full pipe.
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
    }
    all
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    use super::*;

    /// The most that git may add to a start, whatever it does. A client waits 120 s for a session, and Jack
    /// can need 75 of them for its first message.
    const MOST: Duration = Duration::from_secs(20);

    #[test]
    fn bridge_only_the_two_known_answers_count() {
        let answer = |code: i32, stderr: &str| {
            knows_bridge(Ok(Output {
                status: ExitStatus::from_raw(code << 8),
                stdout: Vec::new(),
                stderr: stderr.into(),
            }))
        };
        let (yes, no) = (
            "error: --bridge-fd: descriptor 99 is not open\n",
            "error: unknown option '--bridge-fd'\n",
        );
        assert_eq!(answer(1, yes), Ok(true));
        assert_eq!(answer(1, no), Ok(false));
        for (code, said) in [
            (0, yes),
            (2, no),
            (1, ""),
            (1, "error: --bridge-fd: descriptor 9 is not open"),
            (1, "error: unknown option '--name'"),
        ] {
            let why = answer(code, said).unwrap_err();
            assert!(why.contains("so it gets none"), "{why}");
        }
        let late = knows_bridge(Err(anyhow::anyhow!("jack {TOO_LATE}"))).unwrap_err();
        assert!(late.ends_with(&format!("jack {TOO_LATE}")), "{late}");
    }

    /// Checks a guard that works, with a git that needs `first` for its first question and `later` for each
    /// other one. The guard asks `questions` when a new file is written in the project, and nothing for the other
    /// calls. Returns the time that git had, by a clock that only git moves.
    fn checked(first: Duration, later: Duration, questions: u32) -> (Duration, Result<()>) {
        let one = Duration::from_secs(3);
        let clock = Cell::new(Duration::ZERO);
        let asked = Cell::new(false);
        // Whether it answers within `limit`.
        let git = |limit: Duration| {
            let needs = if asked.replace(true) { later } else { first };
            clock.set(clock.get() + needs.min(limit));
            needs < limit
        };
        let ask_guard = |call: &[u8]| {
            let call: Value = serde_json::from_slice(call).unwrap();
            let path = call["tool_input"]["file_path"].as_str().unwrap();
            let in_project = path == "/shop-api/jack-pilot-guard-check.txt";
            let mut answer = (0, String::new());
            if !in_project {
                answer.0 = guard::REFUSED;
            } else if call["tool_name"] == "Write" {
                let end = clock.get() + guard::ALL_GIT_TIME_LIMIT;
                if !(0..questions).all(|_| git(one.min(end - clock.get()))) {
                    let why = format!("{}: /usr/bin/git {TOO_LATE}.\n", guard::NO_ANSWER);
                    answer = (guard::REFUSED, why);
                }
            }
            Ok(Output {
                status: ExitStatus::from_raw(i32::from(answer.0) << 8),
                stdout: Vec::new(),
                stderr: answer.1.into(),
            })
        };
        let wait_for_git = |limit| {
            git(limit);
        };
        let [folder, state, program] = ["/shop-api", "/state", "/usr/bin/git"].map(Path::new);
        let now = || clock.get();
        let patience = guard::Limits::default().before_a_start;
        let checked = check_guard(
            folder,
            state,
            program,
            ask_guard,
            wait_for_git,
            now,
            patience,
        );
        (clock.get(), checked)
    }

    #[test]
    fn launch_gives_git_at_most_20_seconds_in_all() {
        assert!(GIT_PATIENCE + guard::ALL_GIT_TIME_LIMIT <= MOST);
        let tenths = |n: u64| Duration::from_millis(100 * n);
        let (mut starts, mut refusals) = (0, 0);
        for first in (0..=200).step_by(5).map(tenths) {
            for later in (0..=60).map(tenths) {
                for questions in [1, 2, 3, 4, 100] {
                    let (time, checked) = checked(first, later, questions);
                    let what = format!("{first:?}, {later:?}, {questions}: {time:?}");
                    assert!(time <= MOST, "{what}");
                    match checked {
                        Ok(()) => starts += 1,
                        Err(e) => {
                            refusals += 1;
                            assert!(e.is::<GitTooSlow>(), "{what}: {e:#}");
                        }
                    }
                }
            }
        }
        assert!(starts > 0 && refusals > 0);
    }
}
