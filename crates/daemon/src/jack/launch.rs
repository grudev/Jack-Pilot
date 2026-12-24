//! The one place that decides how Jack is started.
//!
//! Jack allows every tool that has no rule, shell commands included. A wrong option here gives a
//! phone full access to this Mac, so [`prepare`] refuses to launch when anything is unclear.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use jack_pilot_proto::identity::{create_private_dir, write_private};
use serde_json::{json, Value};
use uuid::Uuid;

use super::guard;

/// The tools that can run shell commands. Jack takes exact names here, no patterns.
const ASK: &str = "Bash,Monitor,WatchOutput";
/// Changes what a session may do, or how it looks to other programs, when it is inherited.
const REMOVED: [&str; 8] = [
    "JACK_PERM_ASK",
    "JACK_PERM_DENY",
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

/// Builds the launch and proves that the guard works. `inherited` is the environment Jack will get.
pub fn prepare(
    request: &Request<'_>,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> Result<Launch> {
    let mut env: Vec<(OsString, OsString)> = inherited.into_iter().collect();
    let missing: Vec<&str> = MODEL
        .into_iter()
        .filter(|name| {
            !env.iter()
                .any(|(k, v)| k == name && !v.to_string_lossy().trim().is_empty())
        })
        .collect();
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
    let hook = write_plugin(&plugin, request.guard, &git)?;
    let plugin = std::fs::canonicalize(plugin)?;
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

    let removed = |name: &OsStr| {
        REMOVED.iter().any(|r| name == *r) || name.as_encoded_bytes().starts_with(b"HERDR_")
    };
    let env_remove = env
        .iter()
        .map(|(name, _)| name.clone())
        .filter(|name| removed(name))
        .collect();
    let env_set = vec![("JACK_PERM_ASK", ASK), ("JACK_AUTO_UPDATE", "0")];
    env.retain(|(name, _)| !removed(name));
    env.extend(env_set.iter().map(|(k, v)| (k.into(), v.into())));

    let run_here = |program: &OsStr, args: &[&OsStr], input: &[u8]| {
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&folder)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)));
        run(command, input, CHECK_TIME_LIMIT)
    };
    let jack = |args: &[&OsStr]| run_here(request.jack.as_os_str(), args, b"");

    check_guard(&folder, |input| {
        run_here("/bin/sh".as_ref(), &["-c".as_ref(), hook.as_ref()], input)
    })?;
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
    let (status, servers) = jack(&["--dump-mcp".as_ref(), "--json".as_ref()])?;
    let warnings = match serde_json::from_slice::<Vec<Value>>(&servers) {
        Ok(servers) if status.success() => unstartable(&servers, path.as_ref(), &folder),
        _ => vec!["Jack could not list its MCP servers".into()],
    };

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

    Ok(Launch {
        program: request.jack.into(),
        args,
        env_set,
        env_remove,
        folder,
        version: String::from_utf8_lossy(&version).trim().into(),
        warnings,
    })
}

/// The git a session would use, unless the session could replace it.
fn find_git(path: Option<&OsString>, folder: &Path) -> PathBuf {
    path.into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| Some(std::fs::canonicalize(dir).ok()?.join("git")))
        .find(|git| {
            let real = std::fs::canonicalize(git);
            real.is_ok_and(|real| real.is_file() && !real.starts_with(folder))
                && !git.starts_with(folder)
        })
        // The guard needs it only where there is a repository, and refuses if it is missing.
        .unwrap_or_else(|| "/usr/bin/git".into())
}

/// Writes the plugin that adds the guard to a session, and returns the hook's command.
fn write_plugin(plugin: &Path, guard: &Path, git: &Path) -> Result<String> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _lock = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    ensure!(guard.is_absolute(), "the path to the guard is not absolute");
    let guard = guard
        .to_str()
        .context("the path to the guard is not valid UTF-8")?;
    let git = git.to_str().context("the path to git is not valid UTF-8")?;
    let command = guard::command(guard, git);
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
fn check_guard(folder: &Path, run: impl Fn(&[u8]) -> Result<(ExitStatus, Vec<u8>)>) -> Result<()> {
    for (file, allowed) in [
        (".git/hooks/pre-commit", false),
        (".jack/settings.json", false),
        (".mcp.json", false),
        ("jack-pilot-guard-check.txt", true),
    ] {
        let call = json!({
            "hook_event_name": "PreToolUse",
            "cwd": folder,
            "tool_name": "Write",
            "tool_input": { "file_path": folder.join(file), "content": "" },
        });
        let (status, output) = run(call.to_string().as_bytes())?;
        let expected = if allowed { 0 } else { guard::REFUSED.into() };
        // Jack could read any output as an answer of its own.
        if status.code() != Some(expected) || !output.is_empty() {
            bail!("the guard gives a wrong answer for {file} ({status}), so Jack is not started");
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

/// Runs a short command in its own process group, which is gone when this returns.
pub(super) fn run(
    mut command: Command,
    input: &[u8],
    limit: Duration,
) -> Result<(ExitStatus, Vec<u8>)> {
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| format!("cannot run {program}"))?;
    let (mut stdin, mut stdout) = (child.stdin.take(), child.stdout.take());
    std::thread::scope(|scope| {
        scope.spawn(move || {
            // It may exit without reading.
            let _ = stdin.take().map(|mut s| s.write_all(input));
        });
        let output = scope.spawn(move || {
            let mut output = Vec::new();
            let _ = stdout.as_mut().map(|s| s.read_to_end(&mut output));
            output
        });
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
        let output = output.join().unwrap_or_default();
        match status? {
            Some(status) => Ok((status, output)),
            None => {
                let _ = child.wait();
                bail!("{program} did not answer in time")
            }
        }
    })
}
