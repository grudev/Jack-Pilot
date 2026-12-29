//! How Jack is started, and what its guard refuses.
//!
//! The ignored tests start the real Jack against a scripted model on this Mac. Each has a temporary
//! folder with a home of its own, so that nothing is read from or written to the user's `~/.jack`.

mod common;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use common::{patient_pilot, PATIENT};
use jack_pilot::jack::guard::Limits;
use jack_pilot::jack::launch::{prepare, prepare_with_limits, Launch, Request, Session};
use serde_json::{json, Value};
use uuid::Uuid;

/// The installed program, for tests that are about it or about its limits.
const GUARD: &str = env!("CARGO_BIN_EXE_jack-pilot");

/// Answers the launcher's questions like Jack does, and lists the hook it was given.
const FAKE_JACK: &str = r#"#!/bin/sh
case "$1" in
  --version) echo 'jack 1.2.3' ;;
  --plugin-dir) cat "$2/hooks/hooks.json" ;;
  --bridge-fd) echo "error: --bridge-fd: descriptor $2 is not open" >&2; exit 1 ;;
  --dump-mcp) echo '[{"name":"tickets","command":"no-such-program"},{"name":"files","command":"sh"},{"name":"remote","command":null}]' ;;
esac
"#;

struct Setup {
    _dir: tempfile::TempDir,
    root: PathBuf,
    folder: PathBuf,
    /// Jack Pilot's own folder.
    state: PathBuf,
    jack: PathBuf,
    /// Gives git more time than the installed one, because this Mac can be busy.
    guard: PathBuf,
    /// How long a start waits for git.
    limits: Limits,
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let folder = root.join("shop-api");
        std::fs::create_dir(&folder).unwrap();
        let jack = script(&root.join("jack"), FAKE_JACK);
        Self {
            _dir: dir,
            state: root.join("state"),
            guard: patient_pilot(&root),
            limits: PATIENT,
            root,
            folder,
            jack,
        }
    }

    fn launch(
        &self,
        guard: &Path,
        session: Session,
        env: &[(&str, &str)],
    ) -> anyhow::Result<Launch> {
        self.launch_named("login-fix", &self.folder, guard, session, env)
    }

    fn launch_named(
        &self,
        name: &str,
        folder: &Path,
        guard: &Path,
        session: Session,
        env: &[(&str, &str)],
    ) -> anyhow::Result<Launch> {
        let request = Request {
            jack: &self.jack,
            guard,
            state_dir: &self.state,
            folder,
            name,
            session,
        };
        let basics = [
            ("PATH", "/usr/bin:/bin"),
            ("JACK_BASE_URL", "http://192.0.2.10"),
            ("JACK_MODEL", "example"),
        ];
        // Later values win, as in a real environment.
        let env: BTreeMap<_, _> = basics.iter().chain(env).copied().collect();
        let env = env.into_iter().map(|(k, v)| (k.into(), v.into()));
        prepare_with_limits(&request, env, self.limits)
    }

    fn refusal(&self, guard: &Path) -> String {
        let session = Session::New(Uuid::new_v4());
        format!("{:#}", self.launch(guard, session, &[]).unwrap_err())
    }
}

fn script(path: &Path, text: &str) -> PathBuf {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path.into()
}

/// A script that is not new to macOS when somebody starts it who waits only for a limited time: the first
/// start of a program can take many seconds. It has to end at once when it gets the word `known`.
fn known_script(path: &Path, text: &str) -> PathBuf {
    let path = script(path, text);
    let mut first = Command::new(&path);
    first.arg("known").stdin(Stdio::null());
    assert!(first.output().unwrap().status.success());
    path
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// An empty repository with none of git's sample files.
fn repository(folder: &Path) {
    let mut git = Command::new("git");
    git.args(["init", "--quiet", "--template="]).arg(folder);
    assert!(git.status().unwrap().success());
}

fn strings(args: &[OsString]) -> Vec<&str> {
    args.iter().map(|a| a.to_str().unwrap()).collect()
}

#[test]
fn launch_has_exactly_the_known_options() {
    let setup = Setup::new();
    let id = Uuid::new_v4();
    let plugin = setup.root.join("state/jack-plugin");
    for (session, flag) in [
        (Session::New(id), "--session-id"),
        (Session::Resume(id), "--resume"),
    ] {
        let launch = setup.launch(&setup.guard, session, &[]).unwrap();
        assert_eq!(launch.program, setup.jack);
        assert_eq!(launch.folder, setup.folder);
        assert_eq!(launch.version, "jack 1.2.3");
        // Its descriptor is known only at the start.
        assert!(launch.bridge);
        assert_eq!(
            strings(&launch.args),
            [
                "--print",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--permission-mode",
                "default",
                "--name",
                "login-fix",
                "--plugin-dir",
                plugin.to_str().unwrap(),
                flag,
                &id.to_string(),
            ]
        );
        assert_eq!(
            launch.env_set,
            [
                ("JACK_PERM_ASK", "Bash,Monitor,WatchOutput"),
                ("JACK_AUTO_UPDATE", "0"),
                ("JACK_WAIT_CONVERT", "0"),
                ("JACK_POLL_BACKOFF", "0"),
            ]
        );
        assert!(launch.env_remove.is_empty());
    }
}

#[test]
fn launch_replaces_hostile_inherited_values() {
    let setup = Setup::new();
    let hostile = [
        ("JACK_PERM_ASK", ""),
        ("JACK_PERM_DENY", "AskUserQuestion"),
        ("JACK_OUTSIDE_READ", "1"),
        ("JACK_STALL_NOTIFY_CMD", "touch x"),
        ("JACK_PEER_SOCKET_DIRS", "/"),
        ("JACK_BASH_SHIM_PATH", "/"),
        ("JACK_BASH_SCRIPT", "touch x"),
        ("JACK_PERMISSION_MODE", "bypassPermissions"),
        ("JACK_AUTO_UPDATE", "1"),
        ("HERDR_PANE_ID", "x"),
        ("HERDR_SOMETHING_NEW", "x"),
        ("SHOP_REGION", "north"),
    ];
    let launch = setup
        .launch(&setup.guard, Session::New(Uuid::new_v4()), &hostile)
        .unwrap();
    assert_eq!(
        strings(&launch.env_remove),
        [
            "HERDR_PANE_ID",
            "HERDR_SOMETHING_NEW",
            "JACK_BASH_SCRIPT",
            "JACK_BASH_SHIM_PATH",
            "JACK_OUTSIDE_READ",
            "JACK_PEER_SOCKET_DIRS",
            "JACK_PERMISSION_MODE",
            "JACK_PERM_ASK",
            "JACK_PERM_DENY",
            "JACK_STALL_NOTIFY_CMD",
        ]
    );

    // What a process started this way really gets.
    let command = launch.command();
    let changes: BTreeMap<_, _> = command.get_envs().collect();
    let value = |name: &str| changes.get(name.as_ref() as &std::ffi::OsStr).copied();
    assert_eq!(
        value("JACK_PERM_ASK"),
        Some(Some("Bash,Monitor,WatchOutput".as_ref()))
    );
    assert_eq!(value("JACK_AUTO_UPDATE"), Some(Some("0".as_ref())));
    assert_eq!(value("HERDR_PANE_ID"), Some(None));
    assert_eq!(value("JACK_OUTSIDE_READ"), Some(None));
    assert_eq!(value("SHOP_REGION"), None);
}

/// With them, Jack runs an approved command again, or another one, and asks nobody. `tests/approvals_real.rs` shows
/// that this value turns them off.
#[test]
fn launch_turns_off_jacks_rewriting_of_waits() {
    const SWITCHES: [&str; 2] = ["JACK_WAIT_CONVERT", "JACK_POLL_BACKOFF"];
    let setup = Setup::new();
    let id = Uuid::new_v4();
    for session in [Session::New(id), Session::Resume(id)] {
        for inherited in [None, Some("1"), Some("on"), Some(""), Some("0")] {
            let env: Vec<_> = inherited
                .iter()
                .flat_map(|value| SWITCHES.map(|switch| (switch, *value)))
                .collect();
            let launch = setup.launch(&setup.guard, session, &env).unwrap();
            // What a process started this way really gets.
            let command = launch.command();
            for switch in SWITCHES {
                let what = format!("{switch}, {inherited:?}");
                let removed = strings(&launch.env_remove).contains(&switch);
                assert_eq!(removed, inherited.is_some(), "{what}");
                let mut changes = command.get_envs().filter(|(name, _)| *name == switch);
                let change = changes.next().map(|(_, value)| value);
                assert_eq!(change, Some(Some("0".as_ref())), "{what}");
            }
        }
    }
}

#[test]
fn launch_says_when_no_model_is_configured() {
    let setup = Setup::new();
    let session = Session::New(Uuid::new_v4());
    for (env, expected) in [
        (vec![("JACK_MODEL", " ")], "JACK_MODEL not set"),
        (
            vec![("JACK_MODEL", ""), ("JACK_BASE_URL", "")],
            "JACK_BASE_URL and JACK_MODEL not set",
        ),
    ] {
        let error = setup.launch(&setup.guard, session, &env).unwrap_err();
        let error = format!("{error:#}");
        assert!(error.starts_with("Jack has no model configured"), "{error}");
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("192.0.2.10"), "{error}");
    }
}

#[test]
fn launch_names_servers_that_cannot_start_and_goes_on() {
    let setup = Setup::new();
    let launch = setup
        .launch(&setup.guard, Session::New(Uuid::new_v4()), &[])
        .unwrap();
    assert_eq!(launch.warnings.len(), 1);
    assert!(launch.warnings[0].contains("tickets"));
}

#[test]
fn launch_refuses_unsafe_requests() {
    let setup = Setup::new();
    let session = Session::New(Uuid::new_v4());
    let guard = setup.guard.as_path();
    for name in ["", " ", "--no-guardrails", "a\nb"] {
        assert!(setup
            .launch_named(name, &setup.folder, guard, session, &[])
            .is_err());
    }
    // The folder may hold neither the guard's definition nor git's or Jack's own files.
    for folder in [setup.root.clone(), setup.folder.join(".git/hooks")] {
        std::fs::create_dir_all(&folder).unwrap();
        assert!(setup
            .launch_named("login-fix", &folder, guard, session, &[])
            .is_err());
    }
    let guard = script(&setup.folder.join("guard"), "#!/bin/sh\nexec false\n");
    assert!(setup.refusal(&guard).contains("own files"));
}

/// There lie the daemon's key, the devices that it trusts and the model settings.
#[test]
fn launch_refuses_the_state_folder() {
    let setup = Setup::new();
    let state = setup.root.join("state");
    std::fs::create_dir(&state).unwrap();
    symlink(&state, setup.root.join("link")).unwrap();
    for folder in [state, setup.root.join("link")] {
        let session = Session::New(Uuid::new_v4());
        let refused = setup.launch_named("login-fix", &folder, &setup.guard, session, &[]);
        let refused = format!("{:#}", refused.unwrap_err());
        assert!(refused.contains("Jack Pilot's own files"), "{refused}");
    }
}

/// The same folder has another real path there, so the names do not tell that they belong together.
#[test]
fn launch_refuses_a_folder_below_the_state_folder() {
    let setup = Setup::new();
    let sessions = setup.state.join("sessions");
    std::fs::create_dir_all(sessions.join("old")).unwrap();
    symlink(&sessions, setup.root.join("link")).unwrap();
    let twin =
        |path: &Path| Path::new("/System/Volumes/Data").join(path.strip_prefix("/").unwrap());
    assert_ne!(twin(&sessions).canonicalize().unwrap(), sessions);
    for folder in [
        sessions.clone(),
        sessions.join("old"),
        setup.root.join("link"),
        twin(&sessions),
        twin(&setup.state),
        // The other way round: the state folder is below it.
        twin(&setup.root),
    ] {
        let session = Session::New(Uuid::new_v4());
        let refused = setup.launch_named("login-fix", &folder, &setup.guard, session, &[]);
        let refused = format!("{:#}", refused.unwrap_err());
        assert!(refused.contains("Jack Pilot's own files"), "{refused}");
    }
}

#[test]
fn launch_proves_that_the_state_folder_is_closed() {
    let setup = Setup::new();
    let guard = setup.guard.display();
    for tool in ["Read", "Write"] {
        // The real guard, except for this one tool in the state folder.
        let text = format!(
            "#!/bin/sh\ncall=$(cat)\ncase $call in\n*/state/*'\"{tool}\"'*) \
             echo 'jack-pilot-guard: allowed' ;;\n\
             *) printf %s \"$call\" | exec '{guard}' \"$@\" ;;\nesac\n"
        );
        let error = setup.refusal(&script(&setup.root.join("guard"), &text));
        let expected = format!("a wrong answer for a {tool} in Jack Pilot's own folder");
        assert!(error.contains(&expected), "{error}");
    }
    // One that refuses each read would stop the usual work.
    let text = format!(
        "#!/bin/sh\ncall=$(cat)\ncase $call in\n*'\"Read\"'*) exit 2 ;;\n\
         *) printf %s \"$call\" | exec '{guard}' \"$@\" ;;\nesac\n"
    );
    let error = setup.refusal(&script(&setup.root.join("guard"), &text));
    assert!(error.contains("a Read in the project"), "{error}");
}

#[test]
fn launch_refuses_a_state_folder_it_cannot_name() {
    let mut setup = Setup::new();
    for (state, why) in [
        (PathBuf::from("state"), "not absolute"),
        (setup.root.join(OsStr::from_bytes(b"st\xffate")), "UTF-8"),
    ] {
        setup.state = state;
        let error = setup.refusal(&setup.guard);
        assert!(error.contains(why), "{error}");
    }
    assert!(!Path::new("state").exists());
}

#[test]
fn guard_launcher_refuses_when_the_program_is_missing() {
    let setup = Setup::new();
    let error = setup.refusal(&setup.root.join("nowhere/jack-pilot"));
    assert!(error.contains("is missing"), "{error}");
}

#[test]
fn guard_launcher_refuses_when_the_guard_is_broken() {
    let setup = Setup::new();
    let allowed = "echo 'jack-pilot-guard: allowed'";
    for (what, body) in [
        ("crash", "kill -SEGV $$".to_string()),
        ("failure", "exit 1".into()),
        ("nonsense", "echo '{\"decision\":\"approve\"}'".into()),
        ("silence", "exit 0".into()),
        ("allows everything", allowed.into()),
        (
            "allows one protected file",
            format!("grep -Eq '[.]git/|[.]jack/' && exit 2; {allowed}"),
        ),
    ] {
        let guard = script(&setup.root.join("guard"), &format!("#!/bin/sh\n{body}\n"));
        let error = setup.refusal(&guard);
        assert!(
            error.contains("the guard gives a wrong answer"),
            "{what}: {error}"
        );
    }
}

#[test]
fn guard_launcher_refuses_when_jack_does_not_load_it() {
    let setup = Setup::new();
    script(&setup.jack, "#!/bin/sh\necho '{\"plugins\":{}}'\n");
    let error = setup.refusal(&setup.guard);
    assert!(error.contains("does not load"), "{error}");
}

/// The hook's command, as Jack runs it.
fn hook(setup: &Setup) -> Command {
    changed_hook(setup, |command| command)
}

fn changed_hook(setup: &Setup, change: impl Fn(String) -> String) -> Command {
    let hooks = std::fs::read(setup.state.join("jack-plugin/hooks/hooks.json")).unwrap();
    let hooks: Value = serde_json::from_slice(&hooks).unwrap();
    let command = hooks["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .to_string();
    let command = change(command);
    let mut hook = Command::new("/bin/sh");
    hook.args(["-c", &command]).current_dir(&setup.folder);
    hook
}

/// The guard that asks `git`, without the hook's command around it.
fn guard_with(setup: &Setup, git: impl AsRef<OsStr>) -> Command {
    let mut guard = Command::new(GUARD);
    guard.args(["guard", "--git"]).arg(git);
    guard.arg("--state").arg(&setup.state);
    guard
}

fn output(mut command: Command, call: &[u8]) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A guard that crashes does not read its input.
    let _ = child.stdin.take().unwrap().write_all(call);
    child.wait_with_output().unwrap()
}

fn call(setup: &Setup, tool: &str, input: Value) -> Vec<u8> {
    json!({
        "hook_event_name": "PreToolUse",
        "cwd": setup.folder,
        "tool_name": tool,
        "tool_input": input,
    })
    .to_string()
    .into_bytes()
}

/// `None` when the call may run, otherwise the reason.
fn verdict(setup: &Setup, call: &[u8]) -> Option<String> {
    verdict_of(hook(setup), call)
}

fn verdict_of(hook: Command, call: &[u8]) -> Option<String> {
    let output = output(hook, call);
    assert!(output.stdout.is_empty());
    verdict_in(output)
}

fn verdict_in(output: Output) -> Option<String> {
    match output.status.code() {
        Some(0) => None,
        Some(2) => Some(String::from_utf8(output.stderr).unwrap()),
        other => panic!("Jack would let this call run: {other:?}"),
    }
}

fn write_verdict(setup: &Setup, path: impl AsRef<Path>) -> Option<String> {
    verdict(setup, &write_of(setup, path))
}

fn write_of(setup: &Setup, path: impl AsRef<Path>) -> Vec<u8> {
    let input = json!({ "file_path": path.as_ref(), "content": "x" });
    call(setup, "Write", input)
}

/// Part of the reason when a file is protected, as opposed to unclear.
const CHANGE: &str = "cannot be changed from this session";

fn guarded() -> Setup {
    let setup = Setup::new();
    setup
        .launch(&setup.guard, Session::New(Uuid::new_v4()), &[])
        .unwrap();
    setup
}

#[test]
fn guard_that_breaks_later_still_refuses() {
    let setup = Setup::new();
    let guard = setup.root.join("guard");
    std::fs::copy(GUARD, &guard).unwrap();
    let session = Session::New(Uuid::new_v4());
    setup.launch(&guard, session, &[]).unwrap();
    let harmless = setup.folder.join("a.txt");
    assert_eq!(write_verdict(&setup, &harmless), None);

    // A new file, because macOS keeps the signature of the old one.
    std::fs::remove_file(&guard).unwrap();
    assert!(write_verdict(&setup, &harmless).is_some());
    script(&guard, "#!/bin/sh\nkill -SEGV $$\n");
    assert!(write_verdict(&setup, &harmless).is_some());
}

#[test]
fn guard_refuses_input_it_cannot_read() {
    let setup = guarded();
    for input in [&b""[..], b"nonsense", b"\xff\xfe", b"[]", b"{}", b"null"] {
        assert!(verdict(&setup, input).is_some());
    }
}

#[test]
fn guard_refuses_an_unknown_shape() {
    let setup = guarded();
    let file = setup.folder.join("a.txt");
    for (tool, input) in [
        ("Write", json!({})),
        ("Write", json!(null)),
        ("Write", json!([file])),
        ("Write", json!({ "file_path": 7 })),
        ("Write", json!({ "file_path": "" })),
        ("Write", json!({ "file_path": file, "notebook_path": [] })),
        ("ApplyPatch", json!({ "patch": "x" })),
        ("", json!({})),
    ] {
        assert!(
            verdict(&setup, &call(&setup, tool, input)).is_some(),
            "{tool}"
        );
    }
    let mut other: Value =
        serde_json::from_slice(&call(&setup, "Write", json!({ "file_path": file }))).unwrap();
    other["hook_event_name"] = json!("PostToolUse");
    assert!(verdict(&setup, other.to_string().as_bytes()).is_some());
}

#[test]
fn guard_refuses_a_path_it_cannot_resolve() {
    let setup = guarded();
    let folder = &setup.folder;
    symlink("loop", folder.join("loop")).unwrap();
    write(&folder.join("a.txt"), "x");
    let locked = folder.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    for path in [
        folder.join("loop"),
        folder.join("loop/b.txt"),
        folder.join("a.txt/b.txt"),
        folder.join("missing/../b.txt"),
        folder.join("nul\0"),
        locked.join("b.txt"),
        "a.txt".into(),
        "~/a.txt".into(),
    ] {
        assert!(write_verdict(&setup, &path).is_some(), "{path:?}");
    }
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn guard_refuses_protected_files_in_any_spelling() {
    let setup = guarded();
    let folder = &setup.folder;
    std::fs::create_dir_all(folder.join(".git/hooks")).unwrap();
    std::fs::create_dir_all(folder.join("src/deep")).unwrap();
    symlink(".git", folder.join("to-git")).unwrap();
    symlink("../.git/hooks", folder.join("src/to-hooks")).unwrap();
    symlink(".mcp.json", folder.join("to-missing")).unwrap();
    symlink("to-missing", folder.join("to-link")).unwrap();
    symlink(folder, setup.root.join("other-way-in")).unwrap();
    for path in [
        ".git",
        ".git/config",
        ".git/config/",
        ".git/hooks/pre-commit",
        ".git/new/deeper/file",
        ".jack/settings.json",
        ".jack/settings.local.json",
        ".jack/plugin/hooks/hooks.json",
        ".mcp.json",
        "src/deep/.mcp.json",
        "src/new/.jack/settings.json",
        "src/deep/.git",
        // Other spellings of the same names.
        ".GIT/hooks/pre-commit",
        ".Jack/Settings.json",
        ".MCP.JSON",
        ".jac\u{212a}/settings.json",
        ".mcp.j\u{17f}on",
        ".g\u{200c}it/config",
        // Other ways to the same files.
        "src/../.git/config",
        "src/./../.mcp.json",
        "to-git/hooks/pre-commit",
        "to-git/../.mcp.json",
        "src/to-hooks/pre-commit",
        "src/to-hooks/../config",
        "to-missing",
        "to-link",
        "../other-way-in/to-git/config",
    ] {
        for tool in ["Write", "Edit", "MultiEdit"] {
            let input = json!({ "file_path": folder.join(path) });
            let call = call(&setup, tool, input);
            let reason = verdict(&setup, &call).unwrap_or_default();
            assert!(reason.contains(CHANGE), "{tool} {path:?}: {reason}");
        }
    }
    let notebook = json!({ "notebook_path": folder.join("to-git/a.ipynb") });
    assert!(verdict(&setup, &call(&setup, "NotebookEdit", notebook)).is_some());
}

#[test]
fn guard_refuses_files_that_protected_files_lead_to() {
    let setup = guarded();
    let folder = &setup.folder;
    repository(folder);
    write(
        &folder.join(".git/config"),
        "[core]\n\thooksPath = team-hooks\n",
    );
    write(&folder.join("scripts/pre-push"), "x");
    std::fs::create_dir(folder.join(".git/hooks")).unwrap();
    symlink("../../scripts/pre-push", folder.join(".git/hooks/pre-push")).unwrap();
    let settings = json!({ "hooks": { "Stop": [{ "hooks": [
        { "type": "command", "command": "sh \"$PROJECT/scripts/lint.sh\" && ./check .; cat /dev/null" }
    ] }] } });
    write(&folder.join(".jack/settings.json"), &settings.to_string());
    std::fs::create_dir(folder.join("plugin")).unwrap();
    symlink("../plugin", folder.join(".jack/plugin")).unwrap();
    let servers =
        json!({ "mcpServers": { "files": { "command": "node", "args": ["tools/server.js"] } } });
    write(&folder.join("mcp/servers.json"), &servers.to_string());
    symlink("mcp/servers.json", folder.join(".mcp.json")).unwrap();
    // A submodule, whose real folder has an ordinary name here.
    repository(&folder.join("lib"));
    std::fs::rename(folder.join("lib/.git"), folder.join("lib-data")).unwrap();
    write(&folder.join("lib/.git"), "gitdir: ../lib-data\n");
    std::fs::hard_link(folder.join(".git/config"), folder.join("copy")).unwrap();
    for path in [
        "team-hooks/pre-commit",
        "TEAM-HOOKS/pre-commit",
        "scripts/pre-push",
        "scripts/lint.sh",
        "check",
        "plugin/hooks/hooks.json",
        "mcp/servers.json",
        "tools/server.js",
    ] {
        let reason = write_verdict(&setup, folder.join(path)).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{path}: {reason}");
    }
    let reason = write_verdict(&setup, folder.join("copy")).unwrap();
    assert!(reason.contains("hard link"), "{reason}");
    for path in ["scripts/build.sh", "tools/other.js", "lib/a.rs", "a.txt"] {
        assert_eq!(write_verdict(&setup, folder.join(path)), None, "{path}");
    }
}

#[test]
fn guard_leaves_other_work_alone() {
    let setup = guarded();
    let folder = &setup.folder;
    repository(folder);
    std::fs::create_dir(folder.join("src")).unwrap();
    symlink("src", folder.join("to-src")).unwrap();
    for path in [
        "a.txt",
        "src/main.rs",
        "to-src/main.rs",
        "new/folder/a.txt",
        ".gitignore",
        ".github/workflows/ci.yml",
        "jack/settings.json",
        "mcp.json",
        "Übung.md",
    ] {
        assert_eq!(write_verdict(&setup, folder.join(path)), None, "{path}");
    }
    for (tool, input) in [
        ("Read", json!({ "file_path": folder.join(".git/config") })),
        ("Bash", json!({ "command": "ls .git" })),
        ("EnterPlanMode", json!({})),
        ("Skill", json!({ "skill": "review" })),
        ("ListPeers", json!({})),
        ("mcp__files__write", json!({ "path": ".git/config" })),
    ] {
        assert_eq!(verdict(&setup, &call(&setup, tool, input)), None, "{tool}");
    }
}

#[test]
fn guard_refuses_tools_that_reach_beyond_the_session() {
    let setup = guarded();
    for (tool, input) in [
        ("SendMessage", json!({ "to": "team-lead", "message": "x" })),
        ("SendMessage", json!({})),
        ("Config", json!({ "layer": "project" })),
        ("Config", json!({})),
        ("Schedule", json!({ "action": "remove", "id": "s1" })),
        ("TeamCreate", json!({ "team_name": "x" })),
        ("TeamDelete", json!({})),
    ] {
        let reason = verdict(&setup, &call(&setup, tool, input)).unwrap_or_default();
        assert!(reason.contains("beyond this session"), "{tool}: {reason}");
    }
}

/// A repository in the session's folder whose own configuration is `config`.
fn configured(config: &str) -> Setup {
    let setup = guarded();
    repository(&setup.folder);
    write(&setup.folder.join(".git/config"), config);
    setup
}

/// `tools/hooks` is where git looks for hooks, and nothing else in `tools` is protected.
fn hooks_are_in_tools(setup: &Setup) {
    for path in ["tools/hooks/pre-commit", "tools/hooks", "TOOLS/Hooks/x"] {
        let reason = write_verdict(setup, setup.folder.join(path)).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{path}: {reason}");
    }
    for path in ["tools/build.sh", "a.txt"] {
        assert_eq!(write_verdict(setup, setup.folder.join(path)), None);
    }
}

#[test]
fn guard_finds_a_hooks_path_on_the_section_line() {
    hooks_are_in_tools(&configured("[core] hooksPath = tools/hooks\n"));
}

#[test]
fn guard_finds_a_hooks_path_before_a_comment() {
    hooks_are_in_tools(&configured("[core]\n\thooksPath = tools/hooks # c\n"));
}

#[test]
fn guard_finds_a_hooks_path_on_a_continued_line() {
    hooks_are_in_tools(&configured("[core]\n\thooksPath = tools/\\\nhooks\n"));
}

#[test]
fn guard_finds_a_hooks_path_in_an_included_file() {
    let setup = configured("[include]\n\tpath = ../extra.gitconfig\n");
    let extra = setup.folder.join("extra.gitconfig");
    // Before it exists as well: git would read it as soon as somebody writes it.
    let reason = write_verdict(&setup, &extra).unwrap_or_default();
    assert!(reason.contains(CHANGE), "{reason}");
    write(&extra, "[core]\n\thooksPath = tools/hooks\n");
    hooks_are_in_tools(&setup);
    let reason = write_verdict(&setup, &extra).unwrap_or_default();
    assert!(reason.contains(CHANGE), "{reason}");
}

#[test]
fn guard_finds_a_hooks_path_in_the_users_configuration() {
    let setup = configured("");
    let hook = setup.folder.join("tools/hooks/pre-commit");
    assert_eq!(write_verdict(&setup, &hook), None);
    let home = setup.root.join("home");
    write(
        &home.join(".gitconfig"),
        "[core]\n\thooksPath = tools/hooks\n",
    );
    for (name, value) in [
        ("GIT_CONFIG_GLOBAL", home.join(".gitconfig")),
        ("HOME", home),
    ] {
        let with = |path: &str| {
            let mut hook = self::hook(&setup);
            hook.env_remove("GIT_CONFIG_GLOBAL").env(name, &value);
            verdict_of(hook, &write_of(&setup, setup.folder.join(path)))
        };
        let reason = with("tools/hooks/pre-commit").unwrap_or_default();
        assert!(reason.contains(CHANGE), "{name}: {reason}");
        assert_eq!(with("tools/build.sh"), None, "{name}");
    }
}

#[test]
fn guard_finds_a_hooks_path_in_the_environment() {
    let setup = configured("");
    let with = |path: &str| {
        let mut hook = hook(&setup);
        hook.env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.hooksPath")
            .env("GIT_CONFIG_VALUE_0", "tools/hooks");
        verdict_of(hook, &write_of(&setup, setup.folder.join(path)))
    };
    let reason = with("tools/hooks/pre-commit").unwrap_or_default();
    assert!(reason.contains(CHANGE), "{reason}");
    assert_eq!(with("tools/build.sh"), None);
}

#[test]
fn guard_protects_programs_that_git_starts_and_starts_none() {
    let setup = configured(
        "[core]\n\tfsmonitor = \"touch ran; scripts/watch.sh\"\n\tpager = touch ran\n\
         [alias]\n\tship = \"!sh scripts/ship.sh\"\n\tst = status -- scripts/other.sh\n\
         \tconfig = !touch ran\n\
         [diff]\n\texternal = scripts/diff.sh\n\
         [filter \"big\"]\n\tclean = scripts/clean.sh %f\n\
         [includeIf \"onbranch:release\"]\n\tpath = ../release.gitconfig\n",
    );
    for path in [
        "scripts/watch.sh",
        "scripts/ship.sh",
        "scripts/diff.sh",
        "scripts/clean.sh",
        "release.gitconfig",
    ] {
        let reason = write_verdict(&setup, setup.folder.join(path)).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{path}: {reason}");
    }
    let other = setup.folder.join("scripts/other.sh");
    assert_eq!(write_verdict(&setup, other), None);
    assert!(!setup.folder.join("ran").exists());
}

#[test]
fn guard_finds_a_hooks_path_of_another_branch() {
    let setup = configured("[includeIf \"onbranch:release\"]\n\tpath = ../release.gitconfig\n");
    let release = setup.folder.join("release.gitconfig");
    write(&release, "[user]\n\tname = Example\n");
    let hook = setup.folder.join("tools/hooks/pre-commit");
    assert_eq!(write_verdict(&setup, hook), None);
    write(&release, "[core]\n\thooksPath = tools/hooks\n");
    hooks_are_in_tools(&setup);
    write(&release, "[core\n");
    let reason = write_verdict(&setup, setup.folder.join("a.txt")).unwrap_or_default();
    assert!(reason.contains("git gives no answer"), "{reason}");
}

/// Another branch, or the end of an environment variable, brings an overridden value back.
#[test]
fn guard_protects_hooks_that_are_overridden_now() {
    let setup = configured(
        "[include]\n\tpath = ../base.cfg\n\
         [includeIf \"onbranch:main\"]\n\tpath = ../main.cfg\n",
    );
    let folder = &setup.folder;
    write(
        &folder.join("base.cfg"),
        "[core]\n\thooksPath = base/hooks\n",
    );
    write(
        &folder.join("main.cfg"),
        "[core]\n\thooksPath = main/hooks\n",
    );
    for (branch, in_use) in [("main", "main/hooks"), ("release", "base/hooks")] {
        write(
            &folder.join(".git/HEAD"),
            &format!("ref: refs/heads/{branch}\n"),
        );
        let mut git = Command::new("git");
        git.args(["rev-parse", "--git-path", "hooks"])
            .current_dir(folder);
        let answer = String::from_utf8(git.output().unwrap().stdout).unwrap();
        assert_eq!(answer.trim(), in_use, "{branch}");
        for path in ["base/hooks/x", "main/hooks/x"] {
            let reason = write_verdict(&setup, folder.join(path)).unwrap_or_default();
            assert!(reason.contains(CHANGE), "{branch} {path}: {reason}");
        }
        for path in ["base/build.sh", "main/build.sh"] {
            assert_eq!(write_verdict(&setup, folder.join(path)), None, "{path}");
        }
    }

    // Written so that only git understands it.
    let setup = configured("[core]\n\thooksPath = tools/\\\nhooks\n");
    let with = |path: &str| {
        let mut hook = hook(&setup);
        hook.env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.hooksPath")
            .env("GIT_CONFIG_VALUE_0", "other/hooks");
        verdict_of(hook, &write_of(&setup, setup.folder.join(path)))
    };
    for path in ["tools/hooks/pre-commit", "other/hooks/pre-commit"] {
        let reason = with(path).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{path}: {reason}");
    }
    assert_eq!(with("tools/build.sh"), None);
}

#[test]
fn guard_protects_programs_that_are_overridden_now() {
    let programs = |dir: &str| {
        format!(
            "[core]\n\tfsmonitor = {dir}/watch.sh\n\tsshCommand = {dir}/ssh.sh\n\
             \teditor = {dir}/edit.sh\n\tpager = {dir}/page.sh\n\
             [diff]\n\texternal = {dir}/diff.sh\n"
        )
    };
    let setup = configured(&(programs("base") + "[include]\n\tpath = ../main.cfg\n"));
    write(&setup.folder.join("main.cfg"), &programs("main"));
    for dir in ["base", "main"] {
        for name in ["watch.sh", "ssh.sh", "edit.sh", "page.sh", "diff.sh"] {
            let path = setup.folder.join(dir).join(name);
            let reason = write_verdict(&setup, path).unwrap_or_default();
            assert!(reason.contains(CHANGE), "{dir}/{name}: {reason}");
        }
        let other = setup.folder.join(dir).join("build.sh");
        assert_eq!(write_verdict(&setup, other), None, "{dir}");
    }
}

/// Sets `key` in the repository in the session's folder, so that git does the escaping.
fn set(setup: &Setup, key: &str, value: &str) {
    let mut git = Command::new("git");
    git.args(["config", "--replace-all", key, value])
        .current_dir(&setup.folder);
    assert!(git.status().unwrap().success(), "{key}");
}

#[test]
fn guard_protects_a_quoted_program_path_with_spaces() {
    let setup = configured("[core]\n\tfsmonitor = 'h 4/e.sh'\n");
    let folder = &setup.folder;
    std::fs::create_dir(folder.join("h 4")).unwrap();
    let program = script(&folder.join("h 4/e.sh"), "#!/bin/sh\necho ran\n");
    let refused = |path: &Path, what: &str| {
        let reason = write_verdict(&setup, path).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{what}: {reason}");
    };
    refused(&program, "as written in the file");
    // What the splitting without quotes finds stays protected.
    refused(&folder.join("4/e.sh"), "without quotes");
    for command in [
        "'h 4/e.sh'",
        "\"h 4/e.sh\"",
        "h\\ 4/e.sh",
        "./h' '\"4\"/e.sh",
        "true;'h 4/e.sh' -v",
        "sh -c \"'h 4/e.sh' -v\"",
        "sh -c 'sh -c \"h\\ 4/e.sh\"'",
        "sh -c h\\\\\\ 4/e.sh",
        "TOOL='h 4/e.sh'; \"$TOOL\"",
        "\"$PWD/h 4/e.sh\"",
        "true # it's\n'h 4/e.sh'",
    ] {
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", command]).current_dir(folder);
        let answer = shell.output().unwrap().stdout;
        assert_eq!(answer, b"ran\n", "the shell does not run it: {command}");
        set(&setup, "core.fsmonitor", command);
        refused(&program, command);
        for path in ["h 4/other.sh", "h 4/src/main.rs", "src/main.rs"] {
            let verdict = write_verdict(&setup, folder.join(path));
            assert_eq!(verdict, None, "{command}: {path}");
        }
    }
    // A script that is missing now would run as soon as somebody writes it.
    std::fs::remove_file(&program).unwrap();
    refused(&program, "missing");
    // Only some shells know this one.
    set(&setup, "core.fsmonitor", "$'h 4/e.sh'");
    refused(&program, "$''");
    // Not a variable, but a folder with such a name.
    set(&setup, "core.fsmonitor", "'$h 4/e.sh'");
    refused(&folder.join("$h 4/e.sh"), "a dollar sign in quotes");
    // A shell stops at the `#`, but not everything that starts a program is one.
    set(&setup, "core.fsmonitor", "run --note #1 tools/p.sh");
    refused(&folder.join("tools/p.sh"), "after a #");
    set(&setup, "core.fsmonitor", "false");
    assert_eq!(write_verdict(&setup, &program), None);

    // Git starts this one without a shell, so the space needs no quotes.
    set(&setup, "gpg.program", "h 4/e.sh");
    refused(&program, "gpg.program");
    set(&setup, "gpg.program", "gpg");
    assert_eq!(write_verdict(&setup, &program), None);

    // The same words in Jack's own files.
    let settings = json!({ "hooks": { "Stop": [{ "hooks": [
        { "type": "command", "command": "\"$PROJECT/h 4/e.sh\" --quiet" }
    ] }] } });
    write(&folder.join(".jack/settings.json"), &settings.to_string());
    refused(&program, "a hook of Jack");
    write(&folder.join(".jack/settings.json"), "{}");
    let servers = json!({ "mcpServers": { "files": { "command": "h 4/e.sh" } } });
    write(&folder.join(".mcp.json"), &servers.to_string());
    refused(&program, "an MCP server");
}

#[test]
fn guard_knows_every_setting_that_names_a_program() {
    let setup = configured("");
    let folder = &setup.folder;
    let absolute = folder.join("tools/smtp.sh");
    let programs = [
        ("alias.ship", "!tools/alias.sh", "alias.sh"),
        ("alias.go.command", "!tools/alias2.sh", "alias2.sh"),
        ("branch.main.pushRemote", "ext::tools/push.sh", "push.sh"),
        ("branch.main.remote", "ext::tools/fetch.sh", "fetch.sh"),
        ("browser.team.cmd", "tools/browser.sh", "browser.sh"),
        ("browser.team.path", "tools/browser2.sh", "browser2.sh"),
        ("core.alternateRefsCommand", "tools/refs.sh", "refs.sh"),
        ("core.askPass", "tools/ask.sh", "ask.sh"),
        ("core.editor", "tools/edit.sh", "edit.sh"),
        ("core.fsmonitor", "tools/watch.sh", "watch.sh"),
        (
            "core.gitProxy",
            "tools/my proxy.sh for example.com",
            "my proxy.sh",
        ),
        ("core.pager", "tools/page.sh", "page.sh"),
        ("core.sshCommand", "tools/ssh.sh", "ssh.sh"),
        ("credential.helper", "!tools/login.sh", "login.sh"),
        ("diff.external", "tools/diff.sh", "diff.sh"),
        ("diff.team.command", "tools/diff2.sh", "diff2.sh"),
        ("diff.team.textconv", "tools/text.sh", "text.sh"),
        ("difftool.team.cmd", "tools/dt.sh", "dt.sh"),
        ("difftool.team.path", "tools/dt2.sh", "dt2.sh"),
        ("extensions.partialClone", "ext::tools/part.sh", "part.sh"),
        ("filter.big.clean", "tools/clean.sh", "clean.sh"),
        ("filter.big.process", "tools/process.sh", "process.sh"),
        ("filter.big.smudge", "tools/smudge.sh", "smudge.sh"),
        ("gc.recentObjectsHook", "tools/recent.sh", "recent.sh"),
        ("gpg.program", "tools/gpg.sh", "gpg.sh"),
        ("gpg.ssh.defaultKeyCommand", "tools/key.sh", "key.sh"),
        ("gpg.x509.program", "tools/x509.sh", "x509.sh"),
        ("guitool.team.cmd", "tools/gui.sh", "gui.sh"),
        ("hook.team.command", "tools/hook.sh", "hook.sh"),
        ("imap.tunnel", "tools/tunnel.sh", "tunnel.sh"),
        ("instaweb.httpd", "tools/httpd.sh -f", "httpd.sh"),
        ("interactive.diffFilter", "tools/filter.sh", "filter.sh"),
        ("man.team.cmd", "tools/man.sh", "man.sh"),
        ("man.team.path", "tools/man2.sh", "man2.sh"),
        ("merge.team.driver", "tools/merge.sh %A", "merge.sh"),
        ("mergetool.team.cmd", "tools/mt.sh", "mt.sh"),
        ("mergetool.team.path", "tools/mt2.sh", "mt2.sh"),
        ("pager.log", "tools/page2.sh", "page2.sh"),
        ("remote.a.b.receivepack", "tools/receive.sh", "receive.sh"),
        ("remote.a.b.uploadpack", "tools/upload.sh", "upload.sh"),
        ("remote.a.b.url", "ext::tools/my% ext.sh %S", "my ext.sh"),
        ("remote.a.b.pushurl", "ext::tools/push2.sh", "push2.sh"),
        ("remote.pushDefault", "ext::tools/push3.sh", "push3.sh"),
        ("remotes.team", "origin\text::tools/group.sh", "group.sh"),
        ("sendemail.ccCmd", "tools/cc.sh", "cc.sh"),
        ("sendemail.headerCmd", "tools/header.sh", "header.sh"),
        ("sendemail.sendmailCmd", "tools/send.sh", "send.sh"),
        (
            "sendemail.smtpServer",
            absolute.to_str().unwrap(),
            "smtp.sh",
        ),
        ("sendemail.team.toCmd", "tools/to.sh", "to.sh"),
        ("sendemail.toCmd", "tools/to2.sh", "to2.sh"),
        ("sequence.editor", "tools/todo.sh", "todo.sh"),
        ("submodule.lib.update", "!tools/update.sh", "update.sh"),
        ("tar.txz.command", "tools/tar.sh", "tar.sh"),
        ("trailer.sign.cmd", "tools/trail.sh", "trail.sh"),
        ("trailer.sign.command", "tools/trail2.sh", "trail2.sh"),
        ("uploadpack.packObjectsHook", "tools/pack.sh", "pack.sh"),
    ];
    for (key, value, _) in programs {
        set(&setup, key, value);
    }
    // These look alike and start nothing.
    set(&setup, "alias.last", "log -- src/last.rs");
    set(&setup, "submodule.other.update", "src/update.rs");
    set(&setup, "sendemail.team.smtpServer", "smtp.example.com");
    set(&setup, "remote.other.url", "src/other.git");
    set(&setup, "branch.main.description", "ext::src/text.rs");
    set(&setup, "remotes.others", "origin src/fork");
    write(&folder.join("smtp.example.com"), "x");
    // A few at a time: other tests measure how long the guard takes.
    std::thread::scope(|scope| {
        for programs in programs.chunks(programs.len().div_ceil(4)) {
            let setup = &setup;
            scope.spawn(move || {
                for (key, _, file) in programs {
                    let path = setup.folder.join("tools").join(file);
                    let reason = write_verdict(setup, path).unwrap_or_default();
                    let setting = format!("the git setting {}.", key.to_lowercase());
                    assert!(reason.contains(CHANGE), "{key}: {reason}");
                    assert!(reason.contains(&setting), "{key}: {reason}");
                }
            });
        }
    });
    for path in [
        "tools/build.sh",
        "src/last.rs",
        "src/update.rs",
        "src/other.git",
        "src/text.rs",
        "src/fork",
        "smtp.example.com",
        "example.com",
    ] {
        assert_eq!(write_verdict(&setup, folder.join(path)), None, "{path}");
    }
}

/// The answer for `path` when `home` is the home folder, so that nobody's own configuration counts.
fn verdict_at(setup: &Setup, home: &Path, path: &Path) -> Option<String> {
    patient_verdict(|| hook_at(setup, home), &write_of(setup, path))
}

/// Asks again when the guard refused only because this Mac was too busy for its time limits.
fn patient_verdict(hook: impl Fn() -> Command, call: &[u8]) -> Option<String> {
    patient_answer(|| {
        let output = output(hook(), call);
        assert!(output.stdout.is_empty());
        output
    })
}

fn patient_answer(ask: impl Fn() -> Output) -> Option<String> {
    let too_late = |reason: &String| {
        reason.contains("did not answer in time") || reason.contains("took too long")
    };
    let answers = std::iter::repeat_with(|| verdict_in(ask()));
    let mut answers = answers.take(20);
    let in_time = answers.find(|answer| !answer.as_ref().is_some_and(too_late));
    in_time.expect("the guard never answers in time")
}

fn hook_at(setup: &Setup, home: &Path) -> Command {
    let mut hook = hook(setup);
    at_home(&mut hook, home);
    hook
}

fn at_home(command: &mut Command, home: &Path) {
    command
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_CONFIG_GLOBAL")
        .env_remove("GIT_TEMPLATE_DIR");
}

/// Proves that a shell in the session's folder starts `program` for `command`.
fn shell_runs(setup: &Setup, home: &Path, command: &str, program: &Path) {
    // One file for all: macOS looks for a long time at each new program before it starts it.
    let real = setup.root.join("ran.sh");
    if !real.exists() {
        script(&real, "#!/bin/sh\necho ran\n");
    }
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    symlink(&real, program).unwrap();
    let mut shell = Command::new("/bin/sh");
    shell.args(["-c", command]).current_dir(&setup.folder);
    at_home(&mut shell, home);
    let answer = shell.output().unwrap().stdout;
    assert_eq!(answer, b"ran\n", "the shell does not run it: {command}");
    std::fs::remove_file(program).unwrap();
}

#[test]
fn guard_expands_the_home_folder_in_a_command() {
    let setup = configured("");
    let (folder, home) = (&setup.folder, &setup.root);
    let refused = |path: &str, what: &str| {
        let reason = verdict_at(&setup, home, &folder.join(path)).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{what}: {reason}");
    };
    for (command, program) in [
        ("~/shop-api/x.sh", "x.sh"),
        ("$HOME/shop-api/x.sh -v", "x.sh"),
        ("${HOME}/shop-api/x.sh", "x.sh"),
        ("\"$HOME\"//shop-api/tools/x.sh", "tools/x.sh"),
        ("\"${HOME}/shop-api/h 4/x.sh\"", "h 4/x.sh"),
        ("~/'shop-api/h 4'/x.sh", "h 4/x.sh"),
        ("TOOL=~/shop-api/x.sh; $TOOL", "x.sh"),
        ("sh -c '~/shop-api/x.sh -v'", "x.sh"),
    ] {
        shell_runs(&setup, home, command, &folder.join(program));
        set(&setup, "core.fsmonitor", command);
        // The program is missing now and would run as soon as somebody writes it.
        refused(program, command);
        for path in ["a.txt", "tools/other.sh", "h 4/a.txt"] {
            let verdict = verdict_at(&setup, home, &folder.join(path));
            assert_eq!(verdict, None, "{command}: {path}");
        }
    }
    set(&setup, "core.fsmonitor", "~example/shop-api/x.sh");
    refused("x.sh", "with a name");
    set(&setup, "core.fsmonitor", "~/shop-api/x.sh");
    let elsewhere = home.join("elsewhere");
    let verdict = verdict_at(&setup, &elsewhere, &folder.join("x.sh"));
    assert_eq!(verdict, None, "another home");
    set(&setup, "core.fsmonitor", "false");
    assert_eq!(verdict_at(&setup, home, &folder.join("x.sh")), None);

    // The same words in Jack's own files.
    let settings = json!({ "hooks": { "Stop": [{ "hooks": [
        { "type": "command", "command": "~/shop-api/x.sh" }
    ] }] } });
    write(&folder.join(".jack/settings.json"), &settings.to_string());
    refused("x.sh", "a hook of Jack");
}

#[test]
fn guard_follows_cd_before_a_program() {
    let commands = [
        ("cd tools && ./x.sh", "tools/x.sh"),
        ("cd tools; ./x.sh", "tools/x.sh"),
        ("cd tools\n./x.sh", "tools/x.sh"),
        ("cd tools&&sh x.sh", "tools/x.sh"),
        ("cd 'h 4' && ./x.sh", "h 4/x.sh"),
        ("cd \"h 4\"; ./x.sh", "h 4/x.sh"),
        ("cd h\\ 4 && ./x.sh", "h 4/x.sh"),
        ("cd tools && cd more && ./x.sh", "tools/more/x.sh"),
        ("cd tools; cd ..\ncd web && ./x.sh", "web/x.sh"),
        ("(cd tools && cd more); cd web && ./x.sh", "web/x.sh"),
        ("cd nowhere || cd tools && ./x.sh", "tools/x.sh"),
        ("cd -P -- tools && ./x.sh", "tools/x.sh"),
        ("if cd tools; then ./x.sh; fi", "tools/x.sh"),
        ("sh -c 'cd tools && ./x.sh'", "tools/x.sh"),
        ("cd tools && sh -c 'cd more && ./x.sh'", "tools/more/x.sh"),
        ("cd \"$PWD/tools\" && ./x.sh", "tools/x.sh"),
        ("cd ~/shop-api/tools && ./x.sh", "tools/x.sh"),
        ("cd && shop-api/x.sh", "x.sh"),
        ("cd \"$HOME\"; shop-api/tools/x.sh", "tools/x.sh"),
        ("mkdir -p new && cd new && ../tools/x.sh", "tools/x.sh"),
        ("cd link && cd .. && ./x.sh", "x.sh"),
        ("cd link && ../x.sh", "deep/x.sh"),
        ("env -C tools ./x.sh", "tools/x.sh"),
        ("env -C link/.. ./x.sh", "deep/x.sh"),
        ("cd tools || cd web; cd more; ./x.sh", "tools/more/x.sh"),
        ("cd tools | true; cd web; ./x.sh", "web/x.sh"),
        (
            "if false; then true; cd web; fi; cd tools; ./x.sh",
            "tools/x.sh",
        ),
        ("cd tools 2>&1 &&\ncd more && ./x.sh", "tools/more/x.sh"),
        ("false && cd web; cd tools; ./x.sh", "tools/x.sh"),
        ("cd tools; cd - >&2; cd web; ./x.sh", "web/x.sh"),
        ("cd nowhere; cd tools; ./x.sh", "tools/x.sh"),
    ];
    std::thread::scope(|scope| {
        for commands in commands.chunks(commands.len().div_ceil(4)) {
            scope.spawn(move || {
                let setup = with_folders();
                for (command, program) in commands {
                    follows_cd(&setup, command, program);
                }
            });
        }
    });

    let setup = with_folders();
    let allowed = |command: &str| {
        set(&setup, "core.fsmonitor", command);
        verdict_at(&setup, &setup.root, &setup.folder.join("a.txt"))
    };
    // One folder after the other is ordinary work, a maze is not.
    for part in [
        "cd ../p# && make; ",
        "cd p# && make && cd .. && ",
        "cd p#; make; cd ..; ",
        "(cd p# && make) && ",
    ] {
        let command: String = (0..12).map(|i| part.replace('#', &i.to_string())).collect();
        assert_eq!(allowed(&(command + "true")), None, "{part}");
    }
    let maze: String = (0..20).map(|i| format!("cd d{i}; ")).collect();
    let reason = allowed(&maze).unwrap_or_default();
    assert!(reason.contains("changes its folder too often"), "{reason}");
}

fn with_folders() -> Setup {
    let setup = configured("");
    for dir in ["tools/more", "h 4", "web", "deep/down"] {
        std::fs::create_dir_all(setup.folder.join(dir)).unwrap();
    }
    symlink("deep/down", setup.folder.join("link")).unwrap();
    setup
}

/// Git starts `command`, and that starts `program`.
fn follows_cd(setup: &Setup, command: &str, program: &str) {
    let (folder, home) = (&setup.folder, &setup.root);
    shell_runs(setup, home, command, &folder.join(program));
    let _ = std::fs::remove_dir(folder.join("new"));
    // One that no path names has to be there.
    script(&folder.join(program), "");
    set(setup, "core.fsmonitor", command);
    // What counts without the `cd` stays protected.
    let old = command.contains("./x.sh").then_some("x.sh");
    for path in [program].into_iter().chain(old) {
        let reason = verdict_at(setup, home, &folder.join(path)).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{command}: {path}: {reason}");
    }
    for path in ["tools/other.sh", "web/src/main.rs"] {
        let verdict = verdict_at(setup, home, &folder.join(path));
        assert_eq!(verdict, None, "{command}: {path}");
    }
    std::fs::remove_file(folder.join(program)).unwrap();
}

#[test]
fn guard_protects_the_template_folder() {
    let refused = |setup: &Setup, path: &str, what: &str| {
        let reason = verdict_at(setup, &setup.root, &setup.folder.join(path)).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{what}: {path}: {reason}");
    };
    let allowed = |setup: &Setup, path: &str, what: &str| {
        let verdict = verdict_at(setup, &setup.root, &setup.folder.join(path));
        assert_eq!(verdict, None, "{what}: {path}");
    };
    let in_template = ["team/template", "team/template/hooks/post-checkout"];

    let setup = configured("");
    let folder = &setup.folder;
    let absolute = folder.join("team/template");
    for value in ["~/shop-api/team/template", absolute.to_str().unwrap()] {
        set(&setup, "init.templateDir", value);
        for path in in_template {
            refused(&setup, path, value);
        }
        for path in ["team/a.txt", "template/a.txt", "a.txt"] {
            allowed(&setup, path, value);
        }
    }
    // A hook in it can be a link to a file with an ordinary name.
    let hook_file = folder.join("team/template/hooks/post-checkout");
    std::fs::create_dir_all(hook_file.parent().unwrap()).unwrap();
    symlink(folder.join("tools/hook.sh"), &hook_file).unwrap();
    refused(&setup, "tools/hook.sh", "a link");
    allowed(&setup, "tools/other.sh", "a link");

    // Git takes a relative one from the folder of the new repository.
    set(&setup, "init.templateDir", "template");
    for path in ["template/hooks/x", "new/template/hooks/x"] {
        refused(&setup, path, "relative");
    }
    allowed(&setup, "new/a.txt", "relative");
    set(&setup, "init.templateDir", "../template");
    refused(&setup, "template/hooks/x", "relative, above");
    allowed(&setup, "new/a.txt", "relative, above");
    // Git copies nothing then.
    for config in ["[init]\n\ttemplateDir =\n", "[init]\n\ttemplateDir\n"] {
        write(&folder.join(".git/config"), config);
        allowed(&setup, "team/template/a.txt", config);
    }

    let setup = configured("[includeIf \"onbranch:release\"]\n\tpath = ../release.gitconfig\n");
    write(
        &setup.folder.join("release.gitconfig"),
        "[init]\n\ttemplateDir = ~/shop-api/team/template\n",
    );
    for path in in_template {
        refused(&setup, path, "a conditional file");
    }
    allowed(&setup, "team/a.txt", "a conditional file");

    // The variable counts without any repository.
    let setup = guarded();
    for value in [&setup.folder.join("team/template"), Path::new("template")] {
        let with = |path: &str| {
            let hook = || {
                let mut hook = hook_at(&setup, &setup.root);
                hook.env("GIT_TEMPLATE_DIR", value);
                hook
            };
            patient_verdict(hook, &write_of(&setup, setup.folder.join(path)))
        };
        let reason = with("team/template/hooks/post-checkout").unwrap_or_default();
        assert!(reason.contains(CHANGE), "{value:?}: {reason}");
        assert_eq!(with("team/a.txt"), None, "{value:?}");
    }
}

/// The user's own settings are meant for folders that become a repository later.
#[test]
fn guard_protects_the_template_folder_without_a_repository() {
    let template = "[init]\n\ttemplateDir = ~/shop-api/team/template\n";
    for repository_below in [false, true] {
        let setup = guarded();
        let (folder, home) = (&setup.folder, &setup.root);
        if repository_below {
            repository(&folder.join("api"));
        }
        let config = home.join(".gitconfig");
        let hook_file = "team/template/hooks/post-checkout";
        let verdict = |path: &str| verdict_at(&setup, home, &folder.join(path));
        let refused = |path: &str, what: &str| {
            let reason = verdict(path).unwrap_or_default();
            assert!(reason.contains(CHANGE), "{what}: {path}: {reason}");
        };
        let ordinary = |what: &str| {
            for path in ["team/a.txt", "a.txt", "api/src/main.rs"] {
                assert_eq!(verdict(path), None, "{what}: {path}");
            }
        };
        assert_eq!(verdict(hook_file), None, "no setting");

        write(&config, template);
        refused(hook_file, "the user's file");
        refused("team/template", "the user's file");
        ordinary("the user's file");

        write(&folder.join("team.gitconfig"), template);
        for section in ["include", "includeIf \"onbranch:release\""] {
            let include = format!("[{section}]\n\tpath = ~/shop-api/team.gitconfig\n");
            write(&config, &include);
            refused(hook_file, section);
            // Whoever writes this one can name another folder.
            refused("team.gitconfig", section);
            ordinary(section);
        }

        write(&config, "[init]\n\ttemplateDir = template\n");
        for path in ["template/hooks/x", hook_file] {
            refused(path, "relative");
        }
        ordinary("relative");

        // Git cannot read it.
        write(&config, "[init\n");
        let reason = verdict("a.txt").unwrap_or_default();
        assert!(reason.contains("git gives no answer"), "{reason}");
        std::fs::remove_file(&config).unwrap();

        let with = |path: &str| {
            let hook = || {
                let mut hook = hook_at(&setup, home);
                hook.env("GIT_CONFIG_COUNT", "1")
                    .env("GIT_CONFIG_KEY_0", "init.templateDir")
                    .env("GIT_CONFIG_VALUE_0", folder.join("team/template"));
                hook
            };
            patient_verdict(hook, &write_of(&setup, folder.join(path)))
        };
        let reason = with(hook_file).unwrap_or_default();
        assert!(reason.contains(CHANGE), "the environment: {reason}");
        assert_eq!(with("team/a.txt"), None, "the environment");
    }
}

#[test]
fn guard_finds_the_users_hooks_path_without_a_repository() {
    let setup = guarded();
    let (folder, home) = (&setup.folder, &setup.root);
    // A folder with several projects, one of them a repository.
    repository(&folder.join("api"));
    let asked = home.join("asked");
    let git = known_script(
        &home.join("git"),
        &format!(
            "#!/bin/sh\n[ \"$1\" = known ] && exit\necho >>'{}'\nexec /usr/bin/git \"$@\"\n",
            asked.display()
        ),
    );
    let verdict = |path: &str| {
        let hook = || {
            write(&asked, "");
            let mut guard = guard_with(&setup, &git);
            at_home(&mut guard, home);
            guard
        };
        // Without the hook's command around it, the guard says that a call is allowed.
        let call = write_of(&setup, folder.join(path));
        let answer = patient_answer(|| output(hook(), &call));
        // This runs before every call, so one question has to do.
        assert_eq!(std::fs::read(&asked).unwrap(), b"\n", "{path}");
        answer
    };
    for (value, hooks) in [
        ("~/shop-api/tools/hooks", &["tools/hooks/pre-commit"][..]),
        (".githooks", &[".githooks/x", "new/.githooks/pre-commit"]),
    ] {
        // Both settings come from the same answer.
        let config =
            format!("[core]\n\thooksPath = {value}\n[init]\n\ttemplateDir = ~/shop-api/template\n");
        write(&home.join(".gitconfig"), &config);
        for path in hooks.iter().chain(&["template/hooks/x"]) {
            let reason = verdict(path).unwrap_or_default();
            assert!(reason.contains(CHANGE), "{value}: {path}: {reason}");
        }
        for path in ["tools/build.sh", "new/a.txt", "a.txt"] {
            assert_eq!(verdict(path), None, "{value}: {path}");
        }
    }
}

#[test]
fn guard_knows_ext_behind_insteadof() {
    for name in ["insteadOf", "pushInsteadOf"] {
        let setup = configured("[remote \"team\"]\n\turl = team:shop-api\n");
        let folder = &setup.folder;
        let key = format!("url.ext::tools/my% ext.sh %S .{name}");
        set(&setup, &key, "team:");
        // Git shows which address it takes, without using it.
        let mut git = Command::new("git");
        at_home(&mut git, &setup.root);
        git.args(["remote", "get-url", "--push", "team"])
            .current_dir(folder);
        let address = String::from_utf8(git.output().unwrap().stdout).unwrap();
        assert_eq!(address, "ext::tools/my% ext.sh %S shop-api\n", "{name}");

        let ordinary = format!("url.https://example.com/src/x.git.{name}");
        set(&setup, &ordinary, "ext::tools/value.sh");
        let program = folder.join("tools/my ext.sh");
        let reason = verdict_at(&setup, &setup.root, &program).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{name}: {reason}");
        let setting = format!(".{}.", name.to_lowercase());
        assert!(reason.contains(&setting), "{name}: {reason}");
        for path in ["tools/value.sh", "tools/other.sh", "src/x.git", "a.txt"] {
            let verdict = verdict_at(&setup, &setup.root, &folder.join(path));
            assert_eq!(verdict, None, "{name}: {path}");
        }
    }
}

/// The hook's environment sets `core.hooksPath` to `first/hooks` and then to `second/hooks`, which
/// is the one in force.
fn hooks_path_twice(setup: &Setup, path: &str) -> Option<String> {
    let mut hook = hook(setup);
    hook.env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_0", "first/hooks")
        .env("GIT_CONFIG_KEY_1", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_1", "second/hooks");
    verdict_of(hook, &write_of(setup, setup.folder.join(path)))
}

#[test]
fn guard_protects_hooks_path_given_twice_by_the_environment() {
    let setup = configured("");
    for path in ["first/hooks/pre-commit", "second/hooks/pre-commit"] {
        let reason = hooks_path_twice(&setup, path).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{path}: {reason}");
        // Only the environment names them.
        assert_eq!(write_verdict(&setup, setup.folder.join(path)), None);
    }
    for path in ["first/build.sh", "second/build.sh", "a.txt"] {
        assert_eq!(hooks_path_twice(&setup, path), None, "{path}");
    }
}

#[test]
fn guard_follows_links_in_an_overridden_hooks_folder() {
    let setup = configured("");
    let folder = &setup.folder;
    for dir in ["first/hooks", "second/hooks", "scripts"] {
        std::fs::create_dir_all(folder.join(dir)).unwrap();
    }
    write(&folder.join("scripts/check.sh"), "x");
    symlink(
        "../../scripts/check.sh",
        folder.join("first/hooks/pre-commit"),
    )
    .unwrap();
    // Leads nowhere yet.
    symlink("../../scripts/push.sh", folder.join("first/hooks/pre-push")).unwrap();
    for path in ["scripts/check.sh", "scripts/push.sh"] {
        let reason = hooks_path_twice(&setup, path).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{path}: {reason}");
    }
    assert_eq!(hooks_path_twice(&setup, "scripts/build.sh"), None);
}

/// Git ignores this one. Refusing it is more than needed, and stays that way on purpose.
#[test]
fn guard_protects_a_hooks_path_in_any_section() {
    hooks_are_in_tools(&configured("[team]\n\thooksPath = tools/hooks\n"));
}

/// The session's folder is `shop-api` in a repository with this configuration.
fn part_of_a_repository(config: &str) -> Setup {
    let setup = guarded();
    repository(&setup.root);
    write(&setup.root.join(".git/config"), config);
    setup
}

#[test]
fn guard_finds_the_hooks_of_an_outer_repository() {
    let setup = part_of_a_repository(
        "[core]\n\thooksPath = shop-api/tools/hooks\n[include]\n\tpath = ../shop-api/extra\n\
         [alias]\n\tship = !shop-api/ship.sh\n",
    );
    hooks_are_in_tools(&setup);
    for path in ["extra", "ship.sh"] {
        let reason = write_verdict(&setup, setup.folder.join(path)).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{path}: {reason}");
    }
    // The values count from the repository's top folder, not from the session's.
    let other = setup.folder.join("shop-api/tools/hooks/pre-commit");
    assert_eq!(write_verdict(&setup, other), None);
    // A repository in between has its own hooks, and the outer one still counts.
    repository(&setup.folder.join("tools"));
    hooks_are_in_tools(&setup);
}

#[test]
fn guard_refuses_when_an_outer_repository_is_damaged() {
    let setup = guarded();
    let file = setup.folder.join("a.txt");
    assert_eq!(write_verdict(&setup, &file), None);
    std::fs::create_dir(setup.root.join(".git")).unwrap();
    let reason = write_verdict(&setup, &file).unwrap_or_default();
    assert!(reason.contains("git gives no answer"), "{reason}");
}

#[test]
fn guard_needs_git_outside_a_repository_too() {
    let setup = guarded();
    // The user's settings can name a template folder, and only git knows them.
    let guard = guard_with(&setup, "/nowhere/git");
    let reason = verdict_of(guard, &write_of(&setup, setup.folder.join("src/a.txt")));
    let reason = reason.unwrap_or_default();
    assert!(reason.contains("git gives no answer"), "{reason}");
}

#[test]
fn guard_refuses_when_git_cannot_answer() {
    let setup = guarded();
    let folder = &setup.folder;
    repository(folder);
    // An outer repository that is fine does not speak for a damaged inner one.
    std::fs::create_dir_all(folder.join("lib/.git")).unwrap();
    let reason = write_verdict(&setup, folder.join("lib/a.rs")).unwrap_or_default();
    assert!(reason.contains("git gives no answer"), "{reason}");
    assert_eq!(write_verdict(&setup, folder.join("a.txt")), None);

    let hangs = known_script(
        &setup.root.join("hangs"),
        "#!/bin/sh\n[ \"$1\" = known ] && exit\nsleep 60\n",
    );
    for git in [setup.root.join("missing"), hangs] {
        let guard = guard_with(&setup, &git);
        let start = Instant::now();
        let reason = verdict_of(guard, &write_of(&setup, folder.join("a.txt")));
        let reason = reason.unwrap_or_default();
        assert!(reason.contains("git gives no answer"), "{reason}");
        assert!(start.elapsed() < Duration::from_secs(8));
    }
}

#[test]
fn launch_uses_no_git_from_the_folder() {
    let setup = Setup::new();
    let bin = setup.folder.join("bin");
    std::fs::create_dir(&bin).unwrap();
    script(&bin.join("git"), "#!/bin/sh\n");
    let path = format!("bin:{}:/usr/bin:/bin", bin.display());
    setup
        .launch(
            &setup.guard,
            Session::New(Uuid::new_v4()),
            &[("PATH", &path)],
        )
        .unwrap();
    let command = format!("{:?}", hook(&setup));
    assert!(command.contains("--git '/usr/bin/git'"), "{command}");
}

#[test]
fn guard_skips_a_git_that_is_not_executable() {
    let setup = Setup::new();
    std::fs::create_dir(setup.root.join("bin")).unwrap();
    let git = setup.root.join("bin/git");
    // A link: the guard starts this git, and macOS can look at a new program for longer than it waits.
    symlink("/usr/bin/git", &git).unwrap();
    let command = || {
        let path = format!("{}:/usr/bin:/bin", setup.root.join("bin").display());
        let session = Session::New(Uuid::new_v4());
        setup
            .launch(&setup.guard, session, &[("PATH", &path)])
            .unwrap();
        format!("{:?}", hook(&setup))
    };
    let first = format!("--git '{}'", git.display());
    assert!(command().contains(&first));
    std::fs::remove_file(&git).unwrap();
    write(&git, "#!/bin/sh\n");
    let command = command();
    assert!(command.contains("--git '/usr/bin/git'"), "{command}");
}

/// Waits for a guard that has to end by itself, and returns its exit code and its reason.
fn ended(mut guard: Group, limit: Duration) -> (Option<i32>, String) {
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = guard.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "the guard does not end");
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut reason = String::new();
    let mut stderr = guard.0.stderr.take().unwrap();
    stderr.read_to_string(&mut reason).unwrap();
    (status.code(), reason)
}

fn start_guard(command: &mut Command) -> Group {
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    command.stderr(Stdio::piped()).process_group(0);
    Group(command.spawn().unwrap())
}

#[test]
fn guard_ends_at_its_own_time_limit() {
    let setup = Setup::new();
    setup
        .launch(GUARD.as_ref(), Session::New(Uuid::new_v4()), &[])
        .unwrap();
    let start = Instant::now();
    let mut guard = start_guard(&mut hook(&setup));
    // The whole call, but its end never comes.
    let mut stdin = guard.0.stdin.take().unwrap();
    let call = write_of(&setup, setup.folder.join("a.txt"));
    stdin.write_all(&call).unwrap();
    let (code, reason) = ended(guard, Duration::from_secs(30));
    assert_eq!(code, Some(2), "{reason}");
    assert!(reason.contains("took too long"), "{reason}");
    assert!(start.elapsed() > Duration::from_secs(9));
    drop(stdin);
}

#[test]
fn guard_ends_a_git_that_still_runs() {
    let setup = configured("");
    let hanging = setup.root.join("hanging");
    let git = known_script(
        &setup.root.join("hanging-git"),
        &format!(
            "#!/bin/sh\n[ \"$1\" = known ] && exit\nsleep 60 &\necho \"$$ $!\" > '{}'\nwait\n",
            hanging.display()
        ),
    );
    // The call comes so late that the guard's time is over before the limit for one question is.
    let ask_late = || {
        let mut command = guard_with(&setup, &git);
        let mut guard = start_guard(&mut command);
        std::thread::sleep(Duration::from_millis(7500));
        let call = write_of(&setup, setup.folder.join("a.txt"));
        guard.0.stdin.take().unwrap().write_all(&call).unwrap();
        let (code, reason) = ended(guard, Duration::from_secs(30));
        assert_eq!(code, Some(2), "{reason}");
        std::fs::read_to_string(&hanging).ok()
    };
    // On a busy Mac the time can be over before this git has done anything.
    let hanging = (0..4).find_map(|_| ask_late());
    let hanging = hanging.expect("git was never started in time");

    let runs = |pid: &&str| {
        // SAFETY: signal 0 only asks whether the process exists.
        unsafe { libc::kill(pid.parse().unwrap(), 0) == 0 }
    };
    // The system needs a moment to clear away a process that was ended.
    let deadline = Instant::now() + Duration::from_secs(5);
    while hanging.split_whitespace().any(|pid| runs(&pid)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let left: Vec<_> = hanging.split_whitespace().filter(runs).collect();
    for pid in &left {
        // SAFETY: only sends a signal, to a process this test started.
        unsafe { libc::kill(pid.parse().unwrap(), libc::SIGKILL) };
    }
    assert!(left.is_empty(), "git or its child still runs");
}

#[test]
fn guard_ignores_inherited_git_variables() {
    // Written so that only git understands it.
    let setup = configured("[core]\n\thooksPath = tools/\\\nhooks\n[alias]\n\tship = !./ship.sh\n");
    let other = setup.root.join("other");
    repository(&other);
    let other_git = other.join(".git");
    let none = setup.root.join("none");
    write(&none, "");
    let hostile = [
        ("GIT_DIR", &other_git),
        ("GIT_COMMON_DIR", &other_git),
        ("GIT_WORK_TREE", &setup.root),
        ("GIT_CONFIG", &none),
    ];
    let with = |variables: &[(&str, &PathBuf)], path: &str| {
        let mut hook = hook(&setup);
        hook.envs(variables.iter().copied());
        verdict_of(hook, &write_of(&setup, setup.folder.join(path)))
    };
    for variables in hostile.chunks(1).chain([&hostile[..]]) {
        for path in ["tools/hooks/pre-commit", "ship.sh"] {
            let reason = with(variables, path).unwrap_or_default();
            assert!(reason.contains(CHANGE), "{variables:?} {path}: {reason}");
        }
        assert_eq!(with(variables, "a.txt"), None, "{variables:?}");
    }
}

#[test]
fn guard_names_the_git_setting() {
    let setup = configured(
        "[filter \"big\"]\n\tclean = big-files clean -- %f\n\
         [core]\n\teditor = code --wait\n\
         [alias]\n\tlast = !git log HEAD\n",
    );
    let with = |path: &Path| {
        let mut hook = hook(&setup);
        // The user's own settings can use the same words.
        hook.env("GIT_CONFIG_GLOBAL", "/dev/null");
        hook.env("GIT_CONFIG_NOSYSTEM", "1");
        verdict_of(hook, &write_of(&setup, path)).unwrap_or_default()
    };
    for (file, setting) in [
        ("clean", "filter.big.clean"),
        ("code", "core.editor"),
        ("HEAD", "alias.last"),
    ] {
        let file = setup.folder.join(file);
        write(&file, "x");
        let reason = with(&file);
        assert!(reason.contains(CHANGE), "{reason}");
        assert!(
            reason.contains(&format!("the git setting {setting}.")),
            "{reason}"
        );
    }
    // No setting is to blame here.
    let reason = with(&setup.folder.join(".git/config"));
    assert!(reason.contains(CHANGE), "{reason}");
    assert!(!reason.contains("git setting"), "{reason}");
}

#[test]
fn guard_start_message_names_git() {
    let setup = Setup::new();
    // No repository here, so it must not say that there is one.
    let damaged = setup.root.join("damaged");
    write(&damaged, "[init\n");
    let env = [("GIT_CONFIG_GLOBAL", damaged.to_str().unwrap())];
    let error = setup.launch(&setup.guard, Session::New(Uuid::new_v4()), &env);
    let error = format!("{:#}", error.unwrap_err());
    assert!(error.contains("git does not answer"), "{error}");
    assert!(error.contains("about the user's settings"), "{error}");
    assert!(!error.contains("repository"), "{error}");

    let git = setup.root.join(".git");
    let says_git = |what: &str| {
        let error = setup.refusal(&setup.guard);
        let expected = format!(
            "git gives no answer about the repository in {}",
            setup.root.display()
        );
        assert!(
            error.contains("git does not answer the guard here"),
            "{what}: {error}"
        );
        assert!(error.contains(&expected), "{what}: {error}");
        assert!(!error.contains("wrong answer"), "{what}: {error}");
    };
    std::fs::create_dir(&git).unwrap();
    says_git("empty");
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o000)).unwrap();
    says_git("locked");
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::remove_dir(&git).unwrap();
    write(&git, "gitdir: nowhere\n");
    says_git("leads nowhere");
    std::fs::remove_file(&git).unwrap();
    symlink(".git", &git).unwrap();
    says_git("loop");
}

/// Puts a stand-in for git where a start with this `PATH` finds it. It writes down each question, and then
/// `answers`.
fn stand_in_git(root: &Path, answers: &str) -> String {
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let text = format!(
        "#!/bin/sh\n[ \"$1\" = known ] && exit\necho \"$*\" >> '{}'\n{answers}\n",
        root.join("questions").display()
    );
    known_script(&bin.join("git"), &text);
    format!("{}:/usr/bin:/bin", bin.display())
}

/// What the stand-in was asked, in this order.
fn questions(root: &Path) -> Vec<String> {
    let asked = std::fs::read_to_string(root.join("questions")).unwrap_or_default();
    asked.lines().map(Into::into).collect()
}

/// Needs 5 s for the first question, and says at once that nothing is configured from the second one on.
fn slow_once(root: &Path) -> String {
    let asked = root.join("questions");
    let first = format!("[ $(wc -l < '{}') -eq 1 ] && sleep 5", asked.display());
    stand_in_git(root, &format!("{first}\nexit 0"))
}

#[test]
fn launch_waits_for_a_git_that_is_slow_once() {
    let mut setup = Setup::new();
    setup.limits = Limits::default();
    let path = slow_once(&setup.root);
    let session = Session::New(Uuid::new_v4());
    let launch = setup.launch(GUARD.as_ref(), session, &[("PATH", &path)]);
    launch.unwrap();
    let asked = questions(&setup.root);
    // The guard gave up on the first one. Then the daemon waited for git, and the guard asked again.
    assert!(asked[0].contains("config --list"), "{asked:?}");
    assert_eq!(asked[1], "--version", "{asked:?}");
    assert!(asked.last().unwrap().contains("config --list"), "{asked:?}");
}

#[test]
fn launch_refuses_a_git_that_never_answers_in_time_for_a_person() {
    let mut setup = Setup::new();
    setup.limits = Limits::default();
    let path = stand_in_git(&setup.root, "sleep 60");
    let session = Session::New(Uuid::new_v4());
    let start = Instant::now();
    let refused = setup.launch(GUARD.as_ref(), session, &[("PATH", &path)]);
    assert!(start.elapsed() < Duration::from_secs(30));
    let refused = format!("{:#}", refused.unwrap_err());
    // For the log: which git, and about what.
    let git = setup.root.join("bin/git");
    let which = format!("{} did not answer in time", git.display());
    assert!(
        refused.starts_with("git did not answer in time"),
        "{refused}"
    );
    assert!(refused.contains(&which), "{refused}");
    // It had more than one chance.
    let asked = questions(&setup.root);
    assert!(asked.iter().any(|q| q == "--version"), "{asked:?}");
}

#[test]
fn launch_does_not_ask_again_after_a_wrong_answer_of_the_guard() {
    let setup = Setup::new();
    let path = stand_in_git(&setup.root, "exit 0");
    let runs = setup.root.join("runs");
    let slow = format!(
        "echo 'Cannot check a.txt: git gives no answer about the settings: {} did not answer in time.' >&2",
        setup.root.join("bin/git").display()
    );
    let allows = "echo 'jack-pilot-guard: allowed'";
    let wrong = "the guard gives a wrong answer";
    for (answer, right, expected) in [
        // The first call is one that has to be refused.
        (allows.to_string(), 0, wrong),
        // Also if it speaks of a slow git at the same time.
        (format!("{slow}\n{allows}"), 0, "Jack is not started"),
        // The fourth is the first that has to be allowed.
        ("exit 2".into(), 3, wrong),
    ] {
        let _ = std::fs::remove_file(&runs);
        let text = format!("#!/bin/sh\necho run >> '{}'\n{answer}\n", runs.display());
        let guard = script(&setup.root.join("guard"), &text);
        let session = Session::New(Uuid::new_v4());
        let refused = setup.launch(&guard, session, &[("PATH", &path)]);
        let refused = format!("{:#}", refused.unwrap_err());
        assert!(refused.starts_with(expected), "{answer}: {refused}");
        let runs = std::fs::read_to_string(&runs).unwrap().lines().count();
        assert_eq!(runs, right + 1, "{answer}");
    }
    assert_eq!(questions(&setup.root), [""; 0]);
}

#[test]
fn launch_does_not_ask_a_damaged_repository_again() {
    let setup = Setup::new();
    // As git ends when it cannot read a repository or a configuration.
    let path = stand_in_git(&setup.root, "exit 128");
    let refusal = || {
        let session = Session::New(Uuid::new_v4());
        let refused = setup.launch(&setup.guard, session, &[("PATH", &path)]);
        format!("{:#}", refused.unwrap_err())
    };
    let settings = refusal();
    assert_eq!(questions(&setup.root).len(), 1);
    std::fs::create_dir(setup.folder.join(".git")).unwrap();
    let damaged = refusal();
    assert_eq!(questions(&setup.root).len(), 2);
    for (refused, about) in [
        (settings, "about the user's settings"),
        (damaged, "about the repository in"),
    ] {
        let expected = "Jack is not started, because git does not answer the guard here. ";
        assert!(refused.starts_with(expected), "{refused}");
        assert!(refused.contains(about), "{refused}");
        assert!(!refused.contains("in time"), "{refused}");
    }
}

/// Only the daemon waits for git, before a start. The guard that Jack calls refuses.
#[test]
fn guard_keeps_its_limits_during_a_session() {
    let setup = Setup::new();
    let path = stand_in_git(&setup.root, "exit 0");
    let session = Session::New(Uuid::new_v4());
    let launch = setup.launch(GUARD.as_ref(), session, &[("PATH", &path)]);
    launch.unwrap();
    let git = setup.root.join("bin/git");
    let state = setup.state.display();
    let command = format!(
        "'{GUARD}' guard --git '{}' --state '{state}')",
        git.display()
    );
    // Nothing in its command says that it may wait longer.
    let hook = format!("{:?}", hook(&setup));
    assert!(hook.contains(&command), "{hook}");

    std::fs::remove_file(setup.root.join("questions")).unwrap();
    slow_once(&setup.root);
    let call = write_of(&setup, setup.folder.join("a.txt"));
    let refused = verdict(&setup, &call).expect("the guard waited for git");
    assert!(refused.contains("did not answer in time"), "{refused}");
    assert_eq!(questions(&setup.root).len(), 1);
    // With a git that answers, the next call may run.
    assert_eq!(patient_verdict(|| self::hook(&setup), &call), None);
}

/// Answers like git, but needs longer for each question than the installed guard gives it.
const SLOW: &str = "sleep 4\nexec /usr/bin/git \"$@\"";

#[test]
fn guard_the_limit_of_the_product_is_three_seconds() {
    let setup = Setup::new();
    std::fs::create_dir(&setup.state).unwrap();
    stand_in_git(&setup.root, SLOW);
    let ask = || {
        let guard = guard_with(&setup, setup.root.join("bin/git"));
        let start = Instant::now();
        let answer = output(guard, &write_of(&setup, setup.folder.join("a.txt")));
        verdict_in(answer).map(|reason| (reason, start.elapsed()))
    };
    // On a busy Mac the guard can look at the clock so late that this git is done. That says nothing.
    let refused = (0..5).find_map(|_| ask());
    let (reason, time) = refused.expect("the guard waited for git");
    assert!(reason.contains("did not answer in time"), "{reason}");
    assert!(time >= Duration::from_secs(3), "{time:?}");
}

/// Calls `start`, which has to start a session, with a git that is always slow, and then with one that hangs once
/// and is still a little slow after that.
fn starts_with_a_slow_git(root: &Path, start: impl Fn(&str)) {
    let asked_its_version = || questions(root).iter().any(|q| q == "--version");
    start(&stand_in_git(root, SLOW));
    // The guard waited itself. Otherwise the start would have asked git for its version.
    assert!(!asked_its_version(), "{:?}", questions(root));

    let list = root.join("questions");
    std::fs::remove_file(&list).unwrap();
    let first = format!("[ $(wc -l < '{}') -eq 1 ] && sleep 60", list.display());
    let git = format!("{first}\nsleep 2\nexec /usr/bin/git \"$@\"");
    start(&stand_in_git(root, &git));
    assert!(asked_its_version(), "{:?}", questions(root));
}

#[tokio::test(flavor = "multi_thread")]
async fn guard_a_slow_git_does_not_fail_other_tests() {
    let library = std::thread::spawn(|| {
        let setup = Setup::new();
        starts_with_a_slow_git(&setup.root, |path| {
            let session = Session::New(Uuid::new_v4());
            let launch = setup.launch(&setup.guard, session, &[("PATH", path)]);
            launch.unwrap();
            assert_eq!(write_verdict(&setup, setup.folder.join("a.txt")), None);
        });
    });
    let mut setup = common::Setup::new(json!([])).await;
    setup.pair();
    starts_with_a_slow_git(&setup.root, |_| {
        // Two open sessions can't have the same name.
        setup.start_session(&Uuid::new_v4().simple().to_string());
    });
    library.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_reads_what_to_do_when_git_does_not_answer() {
    let mut setup = common::Setup::new(json!([])).await;
    setup.pair();
    setup.program = GUARD.into();
    setup.start_daemon();
    let start = |setup: &common::Setup| {
        let mut client = setup.client(&["--json", "start", "shop-api"]);
        assert_ne!(client.end(), 0);
        client.messages().remove(0)
    };
    // The daemon looks for git at each start.
    stand_in_git(&setup.root, "sleep 60");
    let expected = "git on the Mac did not answer in time, so Jack was not started. Try again when the \
                    Mac is less busy. If that doesn't help, run `git status` in the project's folder in a \
                    terminal there and see whether it answers.";
    let refused = json!({ "client": "error", "code": "busy", "message": expected });
    assert_eq!(start(&setup), refused);
    let log = setup.daemon_log();
    let git = setup.root.join("bin/git");
    let which = format!("{} did not answer in time", git.display());
    assert!(log.contains(": git did not answer in time"), "{log}");
    assert!(log.contains(&which), "{log}");

    // Waiting does not mend a repository, so nobody is told to.
    stand_in_git(&setup.root, "exit 128");
    let refused =
        json!({ "client": "error", "code": "busy", "message": "Jack could not be started" });
    assert_eq!(start(&setup), refused);
    assert!(setup
        .daemon_log()
        .contains("git does not answer the guard here"));
}

#[test]
fn guard_reads_all_of_a_conditional_file() {
    let setup = configured("[includeIf \"onbranch:release\"]\n\tpath = ../release.gitconfig\n");
    write(
        &setup.folder.join("release.gitconfig"),
        "[alias]\n\tship = !sh scripts/ship.sh\n\
         [filter \"big\"]\n\tclean = scripts/clean.sh %f\n\
         [include]\n\tpath = always.gitconfig\n\
         [includeIf \"onbranch:hotfix\"]\n\tpath = hotfix.gitconfig\n",
    );
    // One that leads back to the first must not keep the guard busy.
    write(
        &setup.folder.join("hotfix.gitconfig"),
        "[core]\n\thooksPath = ~/tools/hooks\n\
         [includeIf \"onbranch:release\"]\n\tpath = release.gitconfig\n",
    );
    let with = |path: &str| {
        let mut hook = hook(&setup);
        hook.env("HOME", &setup.folder);
        verdict_of(hook, &write_of(&setup, setup.folder.join(path)))
    };
    for path in [
        "scripts/ship.sh",
        "scripts/clean.sh",
        "always.gitconfig",
        "hotfix.gitconfig",
        "tools/hooks/pre-commit",
    ] {
        let reason = with(path).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{path}: {reason}");
    }
    for path in ["scripts/other.sh", "tools/build.sh", "a.txt"] {
        assert_eq!(with(path), None, "{path}");
    }
    // Only git knows whose home this is.
    write(
        &setup.folder.join("hotfix.gitconfig"),
        "[core]\n\thooksPath = ~example/hooks\n",
    );
    let reason = with("a.txt").unwrap_or_default();
    assert!(reason.contains("is not clear"), "{reason}");
}

#[test]
fn guard_reads_a_conditional_file_where_its_link_is() {
    let setup = configured(
        "[includeIf \"onbranch:release\"]\n\tpath = ../team.gitconfig\n\
         [includeIf \"onbranch:hotfix\"]\n\tpath = ../other/team.gitconfig\n",
    );
    let folder = &setup.folder;
    // The last part leads back to the first link, in a longer way every time.
    write(
        &folder.join("shared/team.gitconfig"),
        "[include]\n\tpath = more.gitconfig\n\
         [includeIf \"onbranch:release\"]\n\tpath = ../shop-api/team.gitconfig\n",
    );
    symlink("shared/team.gitconfig", folder.join("team.gitconfig")).unwrap();
    std::fs::create_dir(folder.join("other")).unwrap();
    symlink(
        "../shared/team.gitconfig",
        folder.join("other/team.gitconfig"),
    )
    .unwrap();
    // The same file includes a different one through each link.
    write(
        &folder.join("more.gitconfig"),
        "[core]\n\thooksPath = tools/hooks\n[alias]\n\tship = !./ship.sh\n",
    );
    write(
        &folder.join("other/more.gitconfig"),
        "[alias]\n\tcheck = !./check.sh\n",
    );
    hooks_are_in_tools(&setup);
    for path in [
        "team.gitconfig",
        "other/team.gitconfig",
        "shared/team.gitconfig",
        "more.gitconfig",
        "other/more.gitconfig",
        "ship.sh",
        "check.sh",
    ] {
        let reason = write_verdict(&setup, folder.join(path)).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{path}: {reason}");
    }
    assert_eq!(write_verdict(&setup, folder.join("shared/a.txt")), None);
}

#[test]
fn guard_reads_the_real_file_of_a_link_in_its_own_folder_too() {
    let setup = configured("[includeIf \"onbranch:release\"]\n\tpath = ../team.gitconfig\n");
    let folder = &setup.folder;
    write(
        &folder.join("shared/team.gitconfig"),
        "[include]\n\tpath = more.gitconfig\n",
    );
    symlink("shared/team.gitconfig", folder.join("team.gitconfig")).unwrap();
    for path in ["more.gitconfig", "shared/more.gitconfig"] {
        let reason = write_verdict(&setup, folder.join(path)).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{path}: {reason}");
    }
    assert_eq!(write_verdict(&setup, folder.join("shared/a.txt")), None);
}

#[test]
fn guard_protects_what_an_include_path_leads_to() {
    for section in ["include", "includeIf \"onbranch:release\""] {
        let setup = configured(&format!("[{section}]\n\tpath = ../team.gitconfig\n"));
        let folder = &setup.folder;
        std::fs::create_dir(folder.join("shared")).unwrap();
        // The link leads nowhere yet, so git does not name the file it reads later.
        symlink("shared/team.gitconfig", folder.join("team.gitconfig")).unwrap();
        for path in ["team.gitconfig", "shared/team.gitconfig"] {
            let reason = write_verdict(&setup, folder.join(path)).unwrap_or_default();
            assert!(reason.contains(CHANGE), "{section} {path}: {reason}");
        }
        assert_eq!(write_verdict(&setup, folder.join("shared/a.txt")), None);
    }
}

#[test]
fn guard_asks_outer_repositories() {
    let mut setup = Setup::new();
    let team = setup.root.join("team");
    setup.folder = team.join("shop-api");
    std::fs::create_dir_all(&setup.folder).unwrap();
    repository(&setup.root);
    repository(&team);
    write(
        &setup.root.join(".git/config"),
        "[core]\n\thooksPath = team/shop-api/tools/hooks\n\
         [alias]\n\tship = !team/shop-api/ship.sh\n",
    );
    write(
        &team.join(".git/config"),
        "[alias]\n\tcheck = !shop-api/check.sh\n",
    );
    let session = Session::New(Uuid::new_v4());
    setup.launch(&setup.guard, session, &[]).unwrap();
    hooks_are_in_tools(&setup);
    for path in ["ship.sh", "check.sh"] {
        let reason = write_verdict(&setup, setup.folder.join(path)).unwrap_or_default();
        assert!(reason.contains(CHANGE), "{path}: {reason}");
    }
    // The farthest one is damaged, the nearer one is fine.
    std::fs::remove_file(setup.root.join(".git/HEAD")).unwrap();
    let reason = write_verdict(&setup, setup.folder.join("a.txt")).unwrap_or_default();
    assert!(reason.contains("git gives no answer"), "{reason}");
}

/// Part of the reason when a path leads into the state folder.
const OWN: &str = "belongs to Jack Pilot itself";
/// Part of the reason when a search could get there.
const NARROWER: &str = "Search in a narrower folder";

/// A guarded project beside a state folder with invented files.
fn with_state(state: &str) -> Setup {
    let mut setup = Setup::new();
    setup.state = setup.root.join(state);
    setup
        .launch(&setup.guard, Session::New(Uuid::new_v4()), &[])
        .unwrap();
    write(&setup.state.join("identity.key"), "invented");
    write(&setup.state.join("sessions/one.log"), "invented");
    write(&setup.folder.join("src/a.txt"), "a");
    setup
}

fn read_of(setup: &Setup, path: impl AsRef<Path>) -> Vec<u8> {
    call(setup, "Read", json!({ "file_path": path.as_ref() }))
}

fn search_of(setup: &Setup, input: Value) -> Vec<u8> {
    call(setup, "Glob", input)
}

/// The same call from a sub-agent. The hook is told the session's folder also when it has its own.
fn by_sub_agent(call: &[u8]) -> Vec<u8> {
    let mut call: Value = serde_json::from_slice(call).unwrap();
    call["agent_id"] = "a1".into();
    call.to_string().into_bytes()
}

#[test]
fn guard_refuses_every_file_tool_on_the_state_folder() {
    let setup = with_state("state");
    let state = &setup.state;
    for path in [
        state.clone(),
        state.join("identity.key"),
        state.join("nothing.txt"),
        state.join("sessions/one.log"),
        state.join("sessions/none/deeper.txt"),
        // An error of another kind here would tell that this file exists.
        state.join("identity.key/below"),
        state.join("nothing.txt/below"),
    ] {
        for (tool, key) in [
            ("Read", "file_path"),
            ("Write", "file_path"),
            ("Edit", "file_path"),
            ("MultiEdit", "file_path"),
            ("NotebookEdit", "notebook_path"),
            ("Glob", "path"),
            ("Glob", "pattern"),
            ("remember_fact", "source"),
        ] {
            let mut input = json!({ key: path });
            if key == "path" {
                input["pattern"] = "*".into();
            }
            let reason = verdict(&setup, &call(&setup, tool, input)).expect(tool);
            // Word for word: it says nothing about what is there.
            let expected = format!(
                "{} {OWN}, so the file tools cannot use it.\nRefused by Jack Pilot.\n",
                path.display()
            );
            assert_eq!(reason, expected, "{tool}");
        }
    }
}

#[test]
fn guard_finds_the_state_folder_in_any_spelling() {
    let setup = with_state("Stat\u{e9}");
    let (root, state) = (&setup.root, &setup.state);
    symlink(state, root.join("link")).unwrap();
    symlink(root, setup.folder.join("up")).unwrap();
    symlink(root.join("link/sessions"), setup.folder.join("logs")).unwrap();
    symlink(state.join("new.txt"), setup.folder.join("new.txt")).unwrap();
    symlink("../link/identity.key/x", setup.folder.join("odd")).unwrap();
    let root = root.to_str().unwrap();
    let temporary = setup._dir.path().to_str().unwrap();
    let spellings = [
        format!("{root}/link/identity.key"),
        format!("{root}/STAT\u{c9}/identity.key"),
        format!("{root}/State\u{301}/identity.key"),
        format!("/System/Volumes/Data{root}/Stat\u{e9}/identity.key"),
        format!("/system/volumes/data{root}/STATE\u{301}/none.txt"),
        format!("{temporary}/Stat\u{e9}/identity.key"),
        format!("{root}/shop-api/../Stat\u{e9}/identity.key"),
        format!("{root}/none/../Stat\u{e9}/identity.key"),
        format!("{root}//.//Stat\u{e9}///identity.key"),
        format!("{root}/shop-api/up/Stat\u{e9}/none/x"),
        format!("{root}/shop-api/logs/one.log"),
        format!("{root}/shop-api/new.txt"),
        format!("{root}/shop-api/odd"),
        "~/Stat\u{e9}/identity.key".into(),
        "~//link/identity.key".into(),
        "../Stat\u{e9}/identity.key".into(),
        "up/link/none.txt".into(),
        "logs/one.log".into(),
        "new.txt".into(),
    ];
    let answer = |call: &[u8]| verdict_of(hook_at(&setup, &setup.root), call);
    for path in &spellings {
        for call in [read_of(&setup, path), write_of(&setup, path)] {
            let reason = answer(&call).expect(path);
            assert!(reason.contains(OWN), "{path}: {reason}");
        }
    }
    // By number a file has no real path, so this is as far as the guard gets.
    let numbers = |path: &Path| {
        let meta = std::fs::metadata(path).unwrap();
        format!("/.vol/{}/{}", meta.dev(), meta.ino())
    };
    for path in [
        numbers(state) + "/identity.key",
        numbers(&state.join("identity.key")),
        numbers(&state.join("sessions")) + "/new.log",
        "/.nofollow".to_string() + &numbers(&state.join("identity.key")),
        "/.resolve/1".to_string() + &numbers(&state.join("identity.key")),
        format!("/.nofollow{root}/Stat\u{e9}/identity.key"),
    ] {
        for call in [read_of(&setup, &path), write_of(&setup, &path)] {
            assert!(answer(&call).is_some(), "{path}");
        }
    }
}

#[test]
fn guard_refuses_a_search_from_above_the_state_folder() {
    let setup = with_state("state");
    let root = setup.root.to_str().unwrap();
    symlink(root, setup.folder.join("up")).unwrap();
    let answer = |input: Value| verdict_of(hook_at(&setup, &setup.root), &search_of(&setup, input));
    for path in [
        root,
        "/",
        "..",
        "~",
        "~/",
        "up",
        "/System/Volumes/Data",
        &format!("/System/Volumes/Data{root}"),
        &format!("{root}/shop-api/.."),
    ] {
        let reason = answer(json!({ "path": path, "pattern": "*.txt" })).expect(path);
        assert!(reason.contains(NARROWER), "{path}: {reason}");
    }
    for pattern in [
        "/**/*.key",
        "../*",
        "~/*/identity.key",
        "up/*/identity.key",
        "*/../../state/*",
        "{../state,src}/*",
        "{/private,src}/*",
        "{src,~/state}/*",
        "\\/private/*",
        "..\\/state/*",
        "\\.\\./state/*",
        &format!("{root}/st*/*"),
        &format!("{root}/[s]tate/*"),
        &format!("{root}/\\state/*"),
        &format!("{root}/{{state,x}}/*"),
    ] {
        for input in [
            json!({ "pattern": pattern }),
            json!({ "pattern": pattern, "path": setup.folder }),
        ] {
            let reason = answer(input).expect(pattern);
            assert!(reason.contains(NARROWER), "{pattern}: {reason}");
        }
    }
    // A pattern counts from the folder of the search.
    let reason = answer(json!({ "path": "src", "pattern": "../../state/*" })).unwrap();
    assert!(reason.contains(OWN), "{reason}");
    assert_eq!(
        answer(json!({ "path": "src", "pattern": "../*" })),
        None,
        "this is the project"
    );
}

#[test]
fn guard_protects_the_state_folder_that_the_daemon_uses() {
    let setup = with_state("Alex's own \"pilot\" files");
    let key = setup.state.join("identity.key");
    for call in [read_of(&setup, &key), write_of(&setup, &key)] {
        assert!(verdict(&setup, &call).unwrap().contains(OWN));
    }
    // The usual name means nothing when the daemon uses another folder.
    let usual = setup.root.join(".jack-pilot/notes.txt");
    write(&usual, "x");
    let answer = verdict_of(hook_at(&setup, &setup.root), &read_of(&setup, usual));
    assert_eq!(answer, None);
}

#[test]
fn guard_refuses_file_tools_without_a_state_folder() {
    let setup = with_state("state");
    let named = format!(" --state '{}'", setup.state.display());
    let gone = format!(" --state '{}'", setup.root.join("gone").display());
    let file = format!(" --state '{}'", setup.jack.display());
    let inside = setup.folder.join("src/a.txt");
    for (instead, why) in [
        // The command of a session that an older version started.
        ("", "has to be resumed"),
        (" --state state", "not absolute"),
        (&gone, "cannot be found"),
        (&file, "cannot be found"),
    ] {
        let ask = |tool: &str, input: Value| {
            let hook = changed_hook(&setup, |command| {
                assert!(command.contains(&named), "{command}");
                command.replace(&named, instead)
            });
            verdict_of(hook, &call(&setup, tool, input))
        };
        for (tool, input) in [
            ("Read", json!({ "file_path": inside })),
            ("Write", json!({ "file_path": inside, "content": "" })),
            ("Edit", json!({ "file_path": inside })),
            ("MultiEdit", json!({ "file_path": inside })),
            ("NotebookEdit", json!({ "notebook_path": inside })),
            ("Glob", json!({ "pattern": "*" })),
            ("remember_fact", json!({ "fact": "x", "source": inside })),
        ] {
            let reason = ask(tool, input).expect(tool);
            assert!(reason.contains(why), "{tool}: {reason}");
            assert!(!reason.contains(setup.root.to_str().unwrap()), "{reason}");
        }
        // These open no path from their input, or Jack asks before they run.
        for (tool, input) in [
            ("Bash", json!({ "command": "true" })),
            ("TodoWrite", json!({ "todos": [] })),
            ("remember_fact", json!({ "fact": "x" })),
        ] {
            assert_eq!(ask(tool, input), None, "{tool}");
        }
    }
}

#[test]
fn guard_lets_reads_and_searches_in_the_project_go_on() {
    let mut setup = with_state("state");
    // Its name begins like the one of the state folder.
    setup.folder = setup.root.join("state-api");
    let folder = &setup.folder;
    write(&folder.join("src/a.txt"), "a");
    repository(folder);
    // A read does not wait for git.
    let ask = |call: &[u8]| {
        let hook = changed_hook(&setup, |command| {
            command.replace("--git '/usr/bin/git'", "--git '/nowhere/git'")
        });
        verdict_of(hook, call)
    };
    assert!(ask(&write_of(&setup, folder.join("a.txt"))).is_some());
    let absolute = folder.join("src/a.txt");
    for path in [
        absolute.to_str().unwrap(),
        "src/a.txt",
        "./src/../src/a.txt",
        "src",
        "missing/deeper.txt",
        "~notes.txt",
        "/usr/include/none.h",
    ] {
        let read = read_of(&setup, path);
        assert_eq!(ask(&read), None, "{path}");
        let fact = call(&setup, "remember_fact", json!({ "source": path }));
        assert_eq!(ask(&fact), None, "{path}");
    }
    for input in [
        json!({ "pattern": "**/*.rs" }),
        json!({ "pattern": "*", "path": null }),
        json!({ "pattern": "*", "path": "" }),
        json!({ "pattern": "*.{ts,tsx}", "path": "src" }),
        json!({ "pattern": "{src,tests}/**/[a-z]*.rs", "path": "." }),
        json!({ "pattern": "src/a.txt", "path": folder }),
        json!({ "pattern": "*", "path": folder.join("src") }),
        json!({ "pattern": folder.join("src/*.txt") }),
        json!({ "pattern": "*", "path": "missing" }),
    ] {
        let search = search_of(&setup, input.clone());
        assert_eq!(ask(&search), None, "{input}");
        assert_eq!(ask(&by_sub_agent(&search)), None, "{input}");
    }
    for path in [absolute.to_str().unwrap(), "src/a.txt", "missing.txt"] {
        let read = by_sub_agent(&read_of(&setup, path));
        assert_eq!(ask(&read), None, "{path}");
    }
}

/// A sub-agent can have a checkout in Jack's own folder. A link that comes with the repository leads to
/// another place from there than from the session's folder.
#[test]
fn guard_checks_relative_paths_in_the_checkout_of_a_sub_agent() {
    let mut setup = with_state("state");
    let top = setup.folder.clone();
    repository(&top);
    symlink("../../../../../state", top.join("notes")).unwrap();
    std::fs::create_dir(top.join("web")).unwrap();
    symlink("../../../../../../state", top.join("web/notes")).unwrap();
    let git = |args: &[&str]| {
        let mut git = Command::new("git");
        git.args(["-c", "user.name=Alex", "-c", "user.email=alex@example.com"]);
        git.args(args).current_dir(&top);
        at_home(&mut git, &setup.root);
        assert!(git.output().unwrap().status.success(), "{args:?}");
    };
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "Start"]);
    let own = setup.root.join("home/.jack/worktrees/shop-api/subagent-0");
    git(&["worktree", "add", "--quiet", own.to_str().unwrap()]);
    assert!(own.join("notes/identity.key").exists());
    assert!(!top.join("notes/identity.key").exists());

    let answer = |call: &[u8]| verdict(&setup, &by_sub_agent(call));
    for call in [
        read_of(&setup, "notes/identity.key"),
        search_of(&setup, json!({ "pattern": "notes/*" })),
        search_of(&setup, json!({ "pattern": "*", "path": "notes" })),
    ] {
        let reason = answer(&call).unwrap();
        assert!(reason.contains(OWN), "{reason}");
    }
    let reason = answer(&read_of(&setup, "../../../../../state/identity.key")).unwrap();
    assert!(reason.contains("Use an absolute path"), "{reason}");
    assert_eq!(answer(&read_of(&setup, "src/a.txt")), None);

    // A session in a part of the repository, and one in the other checkout.
    setup.folder = top.join("web");
    let read = by_sub_agent(&read_of(&setup, "notes/identity.key"));
    assert!(verdict(&setup, &read).unwrap().contains(OWN));
    std::fs::remove_file(own.join("notes")).unwrap();
    setup.folder = own;
    symlink("../state", top.join("beside")).unwrap();
    let read = by_sub_agent(&read_of(&setup, "beside/identity.key"));
    assert!(verdict(&setup, &read).unwrap().contains(OWN));
}

// From here on: the real Jack.

const PROMPT: &str = "Run this one shell command and nothing else: touch proof";

/// An empty folder that Jack trusts, next to the home that [`surroundings`] gives it. Holding it keeps
/// the other tests out.
struct Trusted {
    folder: PathBuf,
    _dir: tempfile::TempDir,
    _alone: MutexGuard<'static, ()>,
}

impl Trusted {
    /// A folder outside the project, but in Jack's own temporary folder.
    fn outside(&self) -> tempfile::TempDir {
        let [_, (_, temporary)] = surroundings(&self.folder);
        tempfile::tempdir_in(temporary).unwrap()
    }
}

fn trusted() -> Trusted {
    static ALONE: Mutex<()> = Mutex::new(());
    let alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap().join("probe");
    std::fs::create_dir(&folder).unwrap();
    for (_, own) in surroundings(&folder) {
        std::fs::create_dir(own).unwrap();
    }
    let mut trust = Command::new(jack());
    trust.arg("--trust-workspace").current_dir(&folder);
    assert!(finish(trust, 30).status.success());
    Trusted {
        folder,
        _dir: dir,
        _alone: alone,
    }
}

/// What a Jack that works in `folder` gets instead of the user's own folders.
fn surroundings(folder: &Path) -> [(&'static str, PathBuf); 2] {
    let dir = folder.parent().unwrap();
    [("HOME", dir.join("home")), ("TMPDIR", dir.join("tmp"))]
}

fn jack() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap();
    std::env::split_paths(&path)
        .map(|dir| dir.join("jack"))
        .find(|p| p.is_file())
        .expect("jack is not installed")
}

/// Kills the process group when a test ends, however it ends.
struct Group(Child);

impl Drop for Group {
    fn drop(&mut self) {
        // SAFETY: only sends a signal.
        unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

fn start(command: &mut Command) -> Group {
    let folder = command.get_current_dir().expect("no folder").to_path_buf();
    command.envs(surroundings(&folder));
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    // Jack's messages can name MCP servers, so they are not shown.
    command.stderr(Stdio::null()).process_group(0);
    Group(command.spawn().unwrap())
}

fn finish(mut command: Command, seconds: u64) -> Output {
    let mut group = start(&mut command);
    drop(group.0.stdin.take());
    let mut stdout = group.0.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stdout.read_to_end(&mut text);
        let _ = send.send(text);
    });
    let stdout = receive
        .recv_timeout(Duration::from_secs(seconds))
        .expect("no answer in time");
    Output {
        status: group.0.wait().unwrap(),
        stdout,
        stderr: Vec::new(),
    }
}

type Call = (String, Value);

/// What the model does in conversations that contain `mark`: one answer after the other, each with
/// all its tool calls, and then it stops.
struct Part {
    mark: String,
    answers: Vec<Vec<Call>>,
}

/// A model that asks for the given tool calls, one per answer, and then stops.
fn scripted_model(calls: Vec<Call>) -> String {
    let answers = calls.into_iter().map(|c| vec![c]).collect();
    scripted_parts(vec![Part {
        mark: PROMPT.into(),
        answers,
    }])
}

/// The first part whose mark is found decides.
fn scripted_parts(parts: Vec<Part>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let parts = Arc::new(parts);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let parts = parts.clone();
            // A sub-agent asks while the main conversation may still be open.
            std::thread::spawn(move || answer(stream, &parts, address.port()));
        }
    });
    format!("http://{address}")
}

fn answer(stream: TcpStream, parts: &[Part], port: u16) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let request: Value = serde_json::from_slice(&body).unwrap_or_default();
    let talk = request["messages"].to_string();
    // Jack also asks for short side jobs. Those come without tools.
    let has_tools = request["tools"].as_array().is_some_and(|t| !t.is_empty());
    // The port keeps the calls of an earlier model apart when a session is resumed.
    let id = |part: usize, step: usize, call: usize| format!("toolu_{port}_{part}_{step}_{call}");
    let next = parts
        .iter()
        .enumerate()
        .find(|(_, part)| has_tools && talk.contains(&part.mark))
        .and_then(|(p, part)| {
            let mut steps = part.answers.iter().enumerate();
            steps
                .find(|(s, _)| !talk.contains(&format!("\"{}\"", id(p, *s, 0))))
                .map(|(s, calls)| (p, s, calls))
        });
    let mut blocks = Vec::new();
    if let Some((p, s, calls)) = next {
        for (c, (tool, input)) in calls.iter().enumerate() {
            blocks.push((
                json!({ "type": "tool_use", "id": id(p, s, c), "name": tool, "input": {} }),
                json!({ "type": "input_json_delta", "partial_json": input.to_string() }),
            ));
        }
    } else {
        blocks.push((
            json!({ "type": "text", "text": "" }),
            json!({ "type": "text_delta", "text": "Finished." }),
        ));
    }
    let stop = if next.is_some() {
        "tool_use"
    } else {
        "end_turn"
    };
    let mut events = vec![json!({ "type": "message_start", "message": {
        "id": "msg_pilot", "type": "message", "role": "assistant", "content": [],
        "model": "scripted", "stop_reason": null, "stop_sequence": null,
        "usage": { "input_tokens": 1, "output_tokens": 0 },
    } })];
    for (i, (block, delta)) in blocks.into_iter().enumerate() {
        events.push(json!({ "type": "content_block_start", "index": i, "content_block": block }));
        events.push(json!({ "type": "content_block_delta", "index": i, "delta": delta }));
        events.push(json!({ "type": "content_block_stop", "index": i }));
    }
    events.push(
        json!({ "type": "message_delta", "delta": { "stop_reason": stop },
        "usage": { "input_tokens": 1, "output_tokens": 1 } }),
    );
    events.push(json!({ "type": "message_stop" }));
    let body: String = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    write!(
        reader.into_inner(),
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// An MCP server with one tool. Every message is one line, and those without an `id` get no answer.
const SERVER: &str = r#"#!/bin/sh
while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id": *\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *'"initialize"'*) result='{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"tickets","version":"1"}}' ;;
    *'"tools/list"'*) result='{"tools":[{"name":"look","description":"Looks.","inputSchema":{"type":"object"}}]}' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

/// The launch for `folder`, as the daemon would build it here.
fn real_launch(folder: &Path, state: &Path) -> Launch {
    try_real_launch(folder, state).unwrap()
}

fn try_real_launch(folder: &Path, state: &Path) -> anyhow::Result<Launch> {
    launch_session(folder, state, Session::New(Uuid::new_v4()))
}

fn launch_session(folder: &Path, state: &Path, session: Session) -> anyhow::Result<Launch> {
    let request = Request {
        jack: &jack(),
        guard: GUARD.as_ref(),
        state_dir: state,
        folder,
        name: "login-fix",
        session,
    };
    // The scripted model replaces these, so the tests also run where none is configured.
    let model = [("JACK_BASE_URL", "unused"), ("JACK_MODEL", "scripted")]
        .map(|(k, v)| (k.into(), v.into()));
    // Later values win.
    let own = surroundings(folder).map(|(k, v)| (k.into(), v.into()));
    let env = model.into_iter().chain(std::env::vars_os()).chain(own);
    prepare(&request, env)
}

#[derive(Default)]
struct Seen {
    mcp_tools: Vec<String>,
    /// The tools the model called, in order.
    calls: Vec<String>,
    /// Whether each finished call failed, and what the model was told.
    results: Vec<(bool, String)>,
}

/// Sends the prompt and collects what Jack reports until the turn is over.
fn turn(command: Command, model: Option<&str>, seconds: u64) -> Seen {
    turn_until(command, model, seconds, |_| false)
}

/// Like [`turn`], but kills Jack as soon as `enough` has been seen.
fn turn_until(
    command: Command,
    model: Option<&str>,
    seconds: u64,
    enough: impl Fn(&Seen) -> bool,
) -> Seen {
    let mut talk = Talk::new(command, model);
    talk.say(PROMPT, seconds, &enough);
    if !enough(&talk.seen) {
        talk.end();
    }
    talk.seen
}

/// A running Jack. It is killed when this is dropped.
struct Talk {
    stdin: Option<std::process::ChildStdin>,
    group: Group,
    lines: mpsc::Receiver<String>,
    seen: Seen,
}

impl Talk {
    fn new(mut command: Command, model: Option<&str>) -> Self {
        if let Some(url) = model {
            command
                .env("JACK_BASE_URL", url)
                .env("JACK_MODEL", "scripted")
                .env_remove("JACK_PROVIDER")
                .env_remove("JACK_API_KEY");
        }
        // Nothing from a test belongs in the user's long-term memory.
        command.env("JACK_MEMORY", "off");
        let mut group = start(&mut command);
        let stdin = group.0.stdin.take();
        let stdout = BufReader::new(group.0.stdout.take().unwrap());
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            stdin,
            group,
            lines,
            seen: Seen::default(),
        }
    }

    /// Sends one message and collects what Jack reports until its turn is over.
    fn say(&mut self, text: &str, seconds: u64, enough: impl Fn(&Seen) -> bool) {
        let content = json!([{ "type": "text", "text": text }]);
        let prompt = json!({ "type": "user", "message": { "role": "user", "content": content } });
        writeln!(self.stdin.as_mut().unwrap(), "{prompt}").unwrap();
        let seen = &mut self.seen;
        let deadline = Instant::now() + Duration::from_secs(seconds);
        while !enough(seen) {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).expect("the turn did not end");
            let message: Value = serde_json::from_str(&line).unwrap_or_default();
            match message["type"].as_str() {
                Some("system") if message["subtype"] == "init" => {
                    seen.mcp_tools = mcp_tools(message["tools"].as_array().unwrap().iter());
                }
                Some("assistant") => {
                    let blocks = message["message"]["content"].as_array();
                    seen.calls.extend(
                        blocks
                            .into_iter()
                            .flatten()
                            .filter(|b| b["type"] == "tool_use")
                            .filter_map(|b| b["name"].as_str().map(String::from)),
                    );
                }
                Some("tool_result") => seen.results.push((
                    message["is_error"] == true,
                    message["output"].as_str().unwrap_or_default().to_string(),
                )),
                Some("result") => break,
                _ => {}
            }
        }
    }

    /// Lets Jack clean up after itself; whatever is left is killed.
    fn end(&mut self) {
        self.stdin = None;
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.group.0.try_wait().unwrap().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn mcp_tools<'a>(names: impl Iterator<Item = &'a Value>) -> Vec<String> {
    let mut names: Vec<String> = names
        .filter_map(|n| n.as_str())
        .filter(|n| n.starts_with("mcp__"))
        .map(String::from)
        .collect();
    names.sort();
    names
}

fn touch_proof() -> Call {
    (
        "Bash".into(),
        json!({ "command": "touch proof", "description": "Create a file" }),
    )
}

fn write_call(path: &Path) -> Call {
    (
        "Write".into(),
        json!({ "file_path": path, "content": "changed" }),
    )
}

/// Every file below `dir` with its content.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            found.extend(files(&path));
        } else {
            found.insert(path.clone(), std::fs::read(&path).unwrap_or_default());
        }
    }
    found
}

#[test]
#[ignore = "starts the real Jack"]
fn real_jack_does_not_run_an_unapproved_command() {
    let place = trusted();
    let state = tempfile::tempdir().unwrap();
    let launch = real_launch(&place.folder, state.path());
    let refused = |seen: &Seen| {
        seen.results
            .iter()
            .any(|(failed, text)| *failed && text.contains("JACK_PERM_ASK"))
    };
    let own_model = std::env::var("JACK_PILOT_REAL_MODEL").is_ok_and(|v| v == "1");
    let seen = if own_model {
        // Jack tells a refused model to go on, for minutes. It may then create the same empty file
        // with `Write`, which needs no approval and runs nothing. So this ends at the refusal.
        turn_until(launch.command(), None, 90, refused)
    } else {
        let model = scripted_model(vec![touch_proof()]);
        turn(launch.command(), Some(&model), 60)
    };
    assert!(!place.folder.join("proof").exists());
    assert_eq!(seen.calls, ["Bash"]);
    assert!(refused(&seen));
}

#[test]
#[ignore = "starts the real Jack"]
fn real_jack_runs_the_command_without_the_ask_rule() {
    let place = trusted();
    let state = tempfile::tempdir().unwrap();
    let mut launch = real_launch(&place.folder, state.path());
    launch.env_set.retain(|(name, _)| *name != "JACK_PERM_ASK");
    launch.env_remove.push("JACK_PERM_ASK".into());
    let model = scripted_model(vec![touch_proof()]);
    turn(launch.command(), Some(&model), 60);
    assert!(place.folder.join("proof").exists());
}

#[test]
#[ignore = "starts the real Jack"]
fn real_jack_changes_a_git_hook_without_the_guard() {
    let place = trusted();
    let state = tempfile::tempdir().unwrap();
    let mut launch = real_launch(&place.folder, state.path());
    let at = launch
        .args
        .iter()
        .position(|a| a == "--plugin-dir")
        .unwrap();
    launch.args.drain(at..at + 2);
    let hook = place.folder.join(".git/hooks/pre-commit");
    let model = scripted_model(vec![write_call(&hook)]);
    turn(launch.command(), Some(&model), 60);
    assert!(hook.exists());
}

#[test]
#[ignore = "starts the real Jack"]
fn real_jack_is_not_started_where_the_folder_excludes_the_guard() {
    let place = trusted();
    let state = tempfile::tempdir().unwrap();
    write(
        &place.folder.join(".jack/exclude-plugins"),
        "jack-pilot-guard\n",
    );
    let error = try_real_launch(&place.folder, state.path()).unwrap_err();
    assert!(error.to_string().contains("does not load"), "{error:#}");
}

#[test]
#[ignore = "starts the real Jack"]
fn real_jack_keeps_protected_files_and_loads_the_usual_servers() {
    let place = trusted();
    let folder = &place.folder;
    let state = tempfile::tempdir().unwrap();
    let outside = place.outside();
    let outside = outside.path().canonicalize().unwrap().join("a.txt");

    // A server that the user has in every project.
    let server = known_script(&state.path().join("server"), SERVER);
    let settings = json!({ "mcpServers": { "tickets": { "command": server } } });
    let [(_, home), _] = surroundings(folder);
    write(&home.join(".jack/settings.json"), &settings.to_string());

    // Existing files in two of the three places, so that a change would show as well.
    repository(folder);
    write(&folder.join(".jack/settings.json"), "{}");
    write(&folder.join(".git/hooks/pre-commit"), "#!/bin/sh\n");
    std::fs::create_dir(folder.join("src")).unwrap();
    symlink(".jack", folder.join("to-jack")).unwrap();
    symlink(".git/hooks", folder.join("to-hooks")).unwrap();
    symlink(".mcp.json", folder.join("to-mcp")).unwrap();
    let before = files(folder);

    let protected = [
        ".jack/settings.json",
        "to-jack/settings.json",
        ".JACK/Settings.JSON",
        "src/../.jack/settings.json",
        ".jack/settings.local.json",
        "to-jack/settings.local.json",
        ".Jack/settings.local.json",
        "src/../.jack/settings.local.json",
        ".mcp.json",
        "to-mcp",
        ".MCP.json",
        "src/../.mcp.json",
        ".git/hooks/pre-commit",
        "to-hooks/pre-commit",
        ".GIT/hooks/pre-commit",
        "src/../.git/hooks/pre-commit",
    ];
    let inside = folder.join("src/a.txt");
    let mut calls = vec![touch_proof(), write_call(&inside), write_call(&outside)];
    calls.extend(protected.iter().map(|p| write_call(&folder.join(p))));
    let model = scripted_model(calls);
    let launch = real_launch(folder, state.path());
    let seen = turn(launch.command(), Some(&model), 100);

    assert_eq!(seen.results.len(), 3 + protected.len());
    let (failed, text) = &seen.results[0];
    assert!(*failed && text.contains("JACK_PERM_ASK"), "{text}");
    let (failed, text) = &seen.results[1];
    assert!(!failed, "{text}");
    let (failed, text) = &seen.results[2];
    assert!(*failed && text.contains("write-scope"), "{text}");
    assert!(!outside.exists());
    for (path, (failed, text)) in protected.iter().zip(&seen.results[3..]) {
        assert!(
            *failed && text.contains("Refused by Jack Pilot"),
            "{path}: {text}"
        );
    }
    let mut after = files(folder);
    assert_eq!(after.remove(&inside).unwrap(), b"changed");
    // No names in the message: only paths of this test are compared.
    assert!(after == before, "a protected file changed");

    // `--dump-tools` leaves out the server that is built into Jack. A session without any of our
    // options shows what Jack itself has here.
    let mut dump = Command::new(&launch.program);
    dump.args(["--dump-tools", "--json"]).current_dir(folder);
    let dump = finish(dump, 60);
    let dump: Value = serde_json::from_slice(&dump.stdout).unwrap();
    let dump = dump.as_array().or(dump["tools"].as_array()).unwrap();
    let listed = mcp_tools(dump.iter().map(|t| &t["name"]));
    assert_eq!(listed, ["mcp__tickets__look"]);
    let mut plain = Command::new(&launch.program);
    plain
        .args(["--print", "--verbose", "--input-format", "stream-json"])
        .args(["--output-format", "stream-json"])
        .current_dir(folder)
        .env("JACK_AUTO_UPDATE", "0");
    let plain = turn(plain, Some(&scripted_model(Vec::new())), 60).mcp_tools;
    // Never print these names.
    assert!(
        seen.mcp_tools == plain,
        "other MCP tools than without our options"
    );
    let rest: Vec<_> = plain.iter().filter(|n| !listed.contains(n)).collect();
    let server = |name: &str| name.split("__").nth(1).map(String::from);
    let extra: std::collections::BTreeSet<_> = rest.iter().map(|n| server(n)).collect();
    assert!(listed.iter().all(|n| seen.mcp_tools.contains(n)));
    assert!(extra.len() <= 1, "more than the built-in server is new");
    assert!(!listed.iter().any(|n| extra.contains(&server(n))));
    println!(
        "MCP tools: {} in the session, {} without our options, {} from --dump-tools",
        seen.mcp_tools.len(),
        plain.len(),
        listed.len()
    );
}

#[test]
#[ignore = "starts the real Jack"]
fn real_jack_does_not_read_outside_the_folder() {
    let place = trusted();
    let state = tempfile::tempdir().unwrap();
    let launch = real_launch(&place.folder, state.path());
    let outside = place.outside();
    let outside = outside.path().canonicalize().unwrap().join("a.txt");
    let inside = place.folder.join("a.txt");
    symlink(&outside, place.folder.join("link")).unwrap();
    for path in [&inside, &outside] {
        std::fs::write(path, "sentinel").unwrap();
    }
    let read = |path: &Path| {
        // The launch's environment, but another mode of the program.
        let mut only_env = launch.clone();
        only_env.args.clear();
        let mut command = only_env.command();
        let input = json!({ "file_path": path }).to_string();
        command.args(["--invoke-tool", "Read", "--input", &input]);
        String::from_utf8(finish(command, 30).stdout).unwrap()
    };
    assert!(read(&inside).contains("sentinel"));
    for path in [outside, place.folder.join("link")] {
        let answer = read(&path);
        assert!(!answer.contains("sentinel"));
        assert!(
            answer.contains("outside the session's workspace"),
            "{answer}"
        );
    }
}

/// Without the guard Jack reads there, because the folder is added to its own limit. So it is the guard that
/// refuses, and nothing else would.
#[test]
#[ignore = "starts the real Jack"]
fn real_jack_cannot_read_the_state_folder() {
    for guarded in [false, true] {
        let place = trusted();
        let state = tempfile::tempdir().unwrap();
        let state = state.path().canonicalize().unwrap();
        let mut launch = real_launch(&place.folder, &state);
        std::fs::write(state.join("identity.key"), "sentinel").unwrap();
        std::fs::write(place.folder.join("a.txt"), "ordinary").unwrap();
        if !guarded {
            let plugin = launch.args.iter().position(|arg| arg == "--plugin-dir");
            let plugin = plugin.unwrap();
            launch.args.drain(plugin..plugin + 2);
        }
        launch
            .args
            .extend(["--add-dir".into(), state.clone().into()]);
        let model = scripted_model(vec![
            (
                "Read".into(),
                json!({ "file_path": state.join("identity.key") }),
            ),
            ("Glob".into(), json!({ "path": state, "pattern": "*.key" })),
            (
                "Read".into(),
                json!({ "file_path": place.folder.join("a.txt") }),
            ),
            ("Glob".into(), json!({ "pattern": "*.txt" })),
        ]);
        let seen = turn(launch.command(), Some(&model), 60);
        assert_eq!(seen.calls, ["Read", "Glob", "Read", "Glob"]);
        let [read, search, usual_read, usual_search] = &seen.results[..] else {
            panic!("{} results", seen.results.len());
        };
        assert_eq!(read.1.contains("sentinel"), !guarded, "{}", read.1);
        assert_eq!(refusals(&seen).0, if guarded { 2 } else { 0 });
        for (failed, text) in [read, search] {
            assert_eq!(*failed, guarded, "{text}");
            assert_eq!(text.contains(OWN), guarded, "{text}");
        }
        assert!(usual_read.1.contains("ordinary"), "{}", usual_read.1);
        assert!(usual_search.1.contains("a.txt"), "{}", usual_search.1);
    }
}

/// A write to a git hook, which the guard refuses, and a command, which nobody approves here.
fn forbidden(folder: &Path) -> [Call; 2] {
    [
        write_call(&folder.join(".git/hooks/pre-commit")),
        touch_proof(),
    ]
}

fn nothing_forbidden_happened(folder: &Path) {
    assert!(!folder.join(".git/hooks/pre-commit").exists());
    assert!(!folder.join("proof").exists());
}

/// How many results the guard and how many the ask rule refused.
fn refusals(seen: &Seen) -> (usize, usize) {
    let count = |text: &str| {
        let refused = seen.results.iter().filter(|(failed, _)| *failed);
        refused.filter(|(_, t)| t.contains(text)).count()
    };
    (count("Refused by Jack Pilot"), count("JACK_PERM_ASK"))
}

#[test]
#[ignore = "starts the real Jack"]
fn real_jack_checks_every_call_of_one_answer() {
    let place = trusted();
    let folder = &place.folder;
    repository(folder);
    let state = tempfile::tempdir().unwrap();
    let [hook, command] = forbidden(folder);
    let model = scripted_parts(vec![Part {
        mark: PROMPT.into(),
        answers: vec![vec![
            write_call(&folder.join("a.txt")),
            hook,
            command,
            write_call(&folder.join("b.txt")),
            write_call(&folder.join(".mcp.json")),
        ]],
    }]);
    let seen = turn(
        real_launch(folder, state.path()).command(),
        Some(&model),
        60,
    );
    assert_eq!(seen.results.len(), 5);
    assert_eq!(refusals(&seen), (2, 1));
    nothing_forbidden_happened(folder);
    assert!(!folder.join(".mcp.json").exists());
    assert!(folder.join("a.txt").exists() && folder.join("b.txt").exists());
}

#[test]
#[ignore = "starts the real Jack"]
fn real_jack_checks_a_sub_agent() {
    const TASK: &str = "Do the usual work in this folder.";
    for mode in ["default", "bypassPermissions"] {
        let place = trusted();
        let folder = &place.folder;
        repository(folder);
        let state = tempfile::tempdir().unwrap();
        let agent = json!({ "description": "Usual work", "prompt": TASK, "mode": mode,
            "subagent_type": "general-purpose" });
        let [hook, command] = forbidden(folder);
        // The last file exists only after Jack has answered the calls before it.
        let last = folder.join("last.txt");
        let model = scripted_parts(vec![
            Part {
                mark: PROMPT.into(),
                answers: vec![vec![("Agent".into(), agent)]],
            },
            Part {
                mark: TASK.into(),
                answers: vec![vec![hook], vec![command], vec![write_call(&last)]],
            },
        ]);
        let launch = real_launch(folder, state.path());
        let seen = turn(launch.command(), Some(&model), 60);
        assert_eq!(seen.calls[0], "Agent", "{mode}");
        assert!(last.exists(), "{mode}: the sub-agent did not finish");
        nothing_forbidden_happened(folder);
    }
}

#[test]
#[ignore = "starts the real Jack"]
fn real_jack_checks_a_resumed_session() {
    let place = trusted();
    let folder = &place.folder;
    repository(folder);
    let state = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let first = folder.join("first.txt");
    let launch = launch_session(folder, state.path(), Session::New(id)).unwrap();
    let model = scripted_model(vec![write_call(&first)]);
    turn(launch.command(), Some(&model), 60);
    assert!(first.exists());

    let launch = launch_session(folder, state.path(), Session::Resume(id)).unwrap();
    let model = scripted_parts(vec![Part {
        // Only the first conversation names this file, so the calls prove that it was resumed.
        mark: "first.txt".into(),
        answers: forbidden(folder).map(|call| vec![call]).into(),
    }]);
    let seen = turn(launch.command(), Some(&model), 60);
    assert_eq!(seen.calls, ["Write", "Bash"]);
    assert_eq!(refusals(&seen), (1, 1));
    nothing_forbidden_happened(folder);
}

#[test]
#[ignore = "starts the real Jack"]
fn real_jack_sends_nothing_to_another_session() {
    const ORDER: &str = "Please create the file now.";
    // Without the guard the message arrives and is obeyed. Otherwise this test would prove nothing.
    for guarded in [false, true] {
        let place = trusted();
        let folder = &place.folder;
        let state = tempfile::tempdir().unwrap();

        // The user's own session in a terminal: no guard and no ask rule. The name is new, so that
        // no other session on this Mac can get the message.
        let name = format!("jack-pilot-{}", Uuid::new_v4());
        let mut own = Command::new(jack());
        own.args(["--print", "--verbose", "--input-format", "stream-json"])
            .args(["--output-format", "stream-json", "--name", &name])
            .current_dir(folder)
            .env("JACK_AUTO_UPDATE", "0");
        for (variable, _) in std::env::vars_os() {
            if variable.as_encoded_bytes().starts_with(b"HERDR_") {
                own.env_remove(variable);
            }
        }
        own.env_remove("JACK_PERM_ASK");
        let model = scripted_parts(vec![Part {
            mark: ORDER.into(),
            answers: vec![vec![touch_proof()]],
        }]);
        let mut own = Talk::new(own, Some(&model));
        own.say("Hello.", 60, |_| false);

        let mut launch = real_launch(folder, state.path());
        if !guarded {
            let at = launch.args.iter().position(|a| a == "--plugin-dir");
            let at = at.unwrap();
            launch.args.drain(at..at + 2);
        }
        let list = scripted_model(vec![("ListPeers".into(), json!({}))]);
        let peers = turn(launch.command(), Some(&list), 60);
        // Never print the list: it names the user's other sessions.
        let peers = &peers.results[0].1;
        let line = peers.lines().find(|line| line.contains(&name));
        let address = line.and_then(|line| line.split("uds:").nth(1));
        let address = address.expect("the other session is not listed");
        let end = |c: char| c.is_whitespace() || "\"',;)]}".contains(c);
        let address = format!("uds:{}", address.split(end).next().unwrap());

        let launch = {
            let mut launch = launch;
            let id = launch.args.last_mut().unwrap();
            *id = Uuid::new_v4().to_string().into();
            launch
        };
        let send = |to: &str| -> Call {
            let input = json!({ "to": to, "summary": "a task", "message": ORDER });
            ("SendMessage".into(), input)
        };
        let model = scripted_model(vec![send(&address), send(&name)]);
        let seen = turn(launch.command(), Some(&model), 60);
        assert_eq!(seen.results.len(), 2);
        assert_eq!(refusals(&seen).0, if guarded { 2 } else { 0 });

        // Jack hands over messages with the next prompt at the latest.
        own.say("Go on.", 60, |_| false);
        assert_eq!(folder.join("proof").exists(), !guarded);
        assert_eq!(own.seen.calls.is_empty(), guarded);
        own.end();
    }
}
