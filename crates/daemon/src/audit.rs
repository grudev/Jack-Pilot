//! The audit log: who sent, approved or denied what, and when. `audit.log` in the state folder, one
//! JSON object per line, only ever added to. Paired devices can read it in pages,
//! without the name of who approved a pairing; nothing can change or delete an entry.
//!
//! An action that cannot be recorded must not happen. So [`Audit::record`] comes first, and the
//! function that acts asks for the [`Recorded`] that only it can give:
//!
//! ```no_run
//! use jack_pilot::audit::{Action, Recorded, Session, Who};
//! # use jack_pilot::{devices::Device, state::State};
//! # fn example(state: &State, phone: &Device) -> anyhow::Result<()> {
//!
//! fn send_to_jack(_: Recorded, session: &str, text: &str) { /* ... */ }
//!
//! let session = Session { id: "s1", name: "login-fix" };
//! let text = "Run the tests again";
//! let recorded = state.audit().record(Who::device(phone), Action::Prompt { session, text })?;
//! send_to_jack(recorded, session.id, text);
//! # Ok(())
//! # }
//! ```
//!
//! An entry therefore says that something was about to happen, not that it worked. If only the last
//! step of writing failed, the log can also hold an entry for an action that was refused.
//!
//! The first entry of every log says that the log is new. So if one was deleted or emptied, the next
//! one shows it, by beginning later than the daemon was first used.
//!
//! **It can hold secrets.** Prompts go in whole, with any password a person typed into one. Pairing
//! secrets and keys never do: no [`Action`] has a place for them, and a caller must not put them into
//! a text.
//!
//! It is never rotated or shortened, so it grows for as long as the daemon is used.

use std::fmt::Write as _;
use std::fs::File;
use std::io::Write as _;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{ensure, Context, Result};
use jack_pilot_proto::wire::{AuditDevice, AuditEntry, AuditSession};
use jack_pilot_proto::{Fingerprint, MAX_DAEMON_FRAME};
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::admin::printable;
use crate::devices::{self, now};
use crate::state::Folder;

pub(crate) const FILE: &str = "audit.log";

/// A page ends before its entries pass this together, but has at least one.
const PAGE_BYTES: usize = 256 << 10;
/// A longer line was not written by a daemon: a prompt has at most 1 MiB, and escaped six times that.
const MAX_LINE: u64 = 8 << 20;
/// How much is read at a time while looking backwards for the start of a line.
const BLOCK: u64 = 64 << 10;

/// Entries, newest first.
pub(crate) struct Page {
    pub entries: Vec<AuditEntry>,
    /// Where the page after this one begins. `None` at the end of the log.
    pub next: Option<u64>,
}

/// Who asked for an action.
#[derive(Clone, Copy, Serialize)]
pub enum Who<'a> {
    /// Somebody at the Mac itself, or the daemon of its own accord. In the log this is a plain string
    /// and a device is an object, so a device that calls itself "this machine" does not pass for it.
    #[serde(rename = "this machine")]
    ThisMachine,
    #[serde(rename = "device")]
    Device(Device<'a>),
}

impl<'a> Who<'a> {
    /// A paired device.
    pub fn device(device: &'a devices::Device) -> Self {
        Self::Device(device.into())
    }
}

#[derive(Clone, Copy, Serialize)]
pub struct Device<'a> {
    /// What the device calls itself, which proves nothing. `None` if it was refused before it said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<&'a str>,
    pub fingerprint: Fingerprint,
}

impl<'a> From<&'a devices::Device> for Device<'a> {
    fn from(device: &'a devices::Device) -> Self {
        Self {
            name: Some(&device.name),
            fingerprint: device.fingerprint,
        }
    }
}

#[derive(Clone, Copy, Serialize)]
pub struct Session<'a> {
    pub id: &'a str,
    pub name: &'a str,
}

/// What is about to happen. The names in the log are these in snake case; never change one, because
/// old entries stay. Answers to Jack's questions will be more variants here.
#[derive(Clone, Copy, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action<'a> {
    /// The log was empty or missing. [`Audit`] writes this by itself, and nobody else does.
    LogCreated,
    /// The device in [`Who`] becomes a trusted one.
    Paired {
        /// The person who approved it.
        approved_by: &'a str,
    },
    PairingRefused {
        /// Never the secret that was sent, also not a wrong one.
        reason: &'a str,
    },
    Connected,
    /// A device that is not paired tried to connect.
    RefusedKey,
    /// More devices that are not paired tried to connect than are worth an entry each.
    RefusedKeysLeftOut {
        count: u64,
        /// The key of the last one, in the short form that people compare.
        #[serde(serialize_with = "short")]
        last: Fingerprint,
    },
    Started {
        session: Session<'a>,
    },
    Resumed {
        session: Session<'a>,
    },
    Stopped {
        session: Session<'a>,
    },
    Renamed {
        /// Still with the old name.
        session: Session<'a>,
        new_name: &'a str,
    },
    Prompt {
        session: Session<'a>,
        text: &'a str,
    },
    Interrupt {
        session: Session<'a>,
    },
    /// `device` is no longer trusted. [`Who`] is the one that revoked it.
    Revoked {
        device: Device<'a>,
    },
}

fn short<S: Serializer>(key: &Fingerprint, out: S) -> Result<S::Ok, S::Error> {
    out.serialize_str(&key.short())
}

#[derive(Serialize)]
struct Entry<'a> {
    /// Milliseconds since the Unix epoch.
    ts: u64,
    who: Who<'a>,
    #[serde(flatten)]
    action: Action<'a>,
}

/// Proof that an entry is on disk. Make every function that carries out a remote action take one, by
/// value: then it cannot be called without a record, nor twice for the same one.
#[must_use = "record an action only when it is about to happen"]
pub struct Recorded(());

/// A cheap handle to the one log of this daemon.
#[derive(Clone)]
pub struct Audit(Arc<Shared>);

struct Shared {
    folder: Arc<Folder>,
    /// Held while an entry is written.
    writing: Mutex<()>,
}

impl Audit {
    /// Creates the log on first use. A log that cannot be written stops the start, because nothing
    /// could be done without it.
    pub(crate) fn open(folder: Arc<Folder>) -> Result<Self> {
        open_log(&folder)
            .with_context(|| format!("cannot use {}", folder.path_of(FILE).display()))?;
        Ok(Self(Arc::new(Shared {
            folder,
            writing: Mutex::new(()),
        })))
    }

    /// Write down what is about to happen. After an error it must not happen.
    ///
    /// This waits for the disk, so async code calls it through `spawn_blocking`.
    pub fn record(&self, who: Who<'_>, action: Action<'_>) -> Result<Recorded> {
        self.append(who, action).with_context(|| {
            let path = self.0.folder.path_of(FILE);
            format!("refused, because {} cannot record it", path.display())
        })?;
        Ok(Recorded(()))
    }

    /// Up to `limit` entries that are older than `before`, or the newest ones without it. `None` if no
    /// line begins at `before`. An entry's id is where its line begins, and the log is only ever added
    /// to, so it stays the same.
    ///
    /// Reads files, so async code calls it through `spawn_blocking`.
    pub(crate) fn page(&self, before: Option<u64>, limit: usize) -> Result<Option<Page>> {
        let file = self.0.folder.open_to_read(FILE)?;
        // Only to ask for the length: then no entry is in the middle of being written.
        let len = {
            let lock = self.0.writing.lock();
            let _writing = lock.unwrap_or_else(PoisonError::into_inner);
            file.metadata()?.len()
        };
        let mut back = Backwards {
            file: &file,
            start: 0,
            block: Vec::new(),
        };
        let mut end = match before {
            None => back.line_start(len)?,
            Some(at) if at <= len && back.line_start(at)? == at => at,
            Some(_) => return Ok(None),
        };

        let home = home_paths();
        let mut entries: Vec<AuditEntry> = Vec::new();
        let mut bytes = 0;
        while end > 0 && entries.len() < limit {
            // Without the line end that is at `end - 1`.
            let start = back.line_start(end - 1)?;
            let entry = read_entry(&file, start, end - 1, &home)?;
            let size = serde_json::to_string(&entry)?.len();
            if !entries.is_empty() && bytes + size > PAGE_BYTES {
                break;
            }
            bytes += size;
            entries.push(entry);
            end = start;
        }
        let next = (end > 0).then_some(end);
        Ok(Some(Page { entries, next }))
    }

    fn append(&self, who: Who<'_>, action: Action<'_>) -> Result<()> {
        // It guards no data, so there is nothing a panic could have left half-done.
        let lock = self.0.writing.lock();
        let _writing = lock.unwrap_or_else(PoisonError::into_inner);

        // Opened for each entry: if the log was deleted, or opened to others, since the last one, an
        // old handle would not notice.
        write_entry(&mut open_log(&self.0.folder)?, who, action)
    }
}

/// Finds the starts of lines from the end of a file, a block at a time.
struct Backwards<'a> {
    file: &'a File,
    /// Where `block` begins in the file.
    start: u64,
    block: Vec<u8>,
}

impl Backwards<'_> {
    /// Where the line begins that holds the byte at `at`: behind the last line end before it, or at 0.
    fn line_start(&mut self, mut at: u64) -> std::io::Result<u64> {
        while at > 0 {
            if at <= self.start || at > self.start + self.block.len() as u64 {
                self.start = at.saturating_sub(BLOCK);
                self.block.resize((at - self.start) as usize, 0);
                self.file.read_exact_at(&mut self.block, self.start)?;
            }
            let before = &self.block[..(at - self.start) as usize];
            if let Some(found) = before.iter().rposition(|b| *b == b'\n') {
                return Ok(self.start + found as u64 + 1);
            }
            at = self.start;
        }
        Ok(0)
    }
}

/// The paths that stand for the home folder, the longest first.
fn home_paths() -> Vec<String> {
    let home = std::env::home_dir().filter(|h| h.is_absolute() && h.parent().is_some());
    let Some(home) = home else { return Vec::new() };
    let real = home.canonicalize().ok();
    let paths = [Some(home), real].into_iter().flatten();
    let mut paths: Vec<String> = paths.filter_map(|p| text_of(&p)).collect();
    paths.sort_by_key(|p| std::cmp::Reverse(p.len()));
    paths
}

fn text_of(path: &Path) -> Option<String> {
    // Without a slash at the end, so that what follows the path keeps its own.
    let text = path.to_str()?.trim_end_matches('/');
    (!text.is_empty()).then(|| text.into())
}

/// The entry in these bytes of the log. One that cannot be read says only that.
fn read_entry(file: &File, start: u64, end: u64, home: &[String]) -> Result<AuditEntry> {
    let mut entry = None;
    if end - start <= MAX_LINE {
        let mut line = vec![0; (end - start) as usize];
        file.read_exact_at(&mut line, start)?;
        entry = parse(start, &line, home);
    }
    // Only a log that somebody else wrote has such an entry: the reply must fit in one message.
    let too_large = |e: &AuditEntry| {
        serde_json::to_string(e).map_or(true, |json| json.len() > MAX_DAEMON_FRAME - (64 << 10))
    };
    let entry = entry.filter(|e| !too_large(e));
    Ok(entry.unwrap_or_else(|| bare(start, 0, "unreadable".into())))
}

fn bare(id: u64, ts: u64, action: String) -> AuditEntry {
    AuditEntry {
        id,
        ts,
        action,
        by: None,
        session: None,
        device: None,
        text: None,
        new_name: None,
        reason: None,
        count: None,
        last: None,
    }
}

/// Field by field, so that an entry of a newer version still shows what this one knows of it. What a
/// phone must not see has no field here, so it cannot go out.
fn parse(id: u64, line: &[u8], home: &[String]) -> Option<AuditEntry> {
    /// Larger numbers are not exact in every JSON reader.
    const EXACT: u64 = 1 << 53;
    let line: Value = serde_json::from_slice(line).ok()?;
    let number = |v: &Value| v.as_u64().filter(|n| *n < EXACT);
    let clean = |v: &Value| {
        let mut text = v.as_str()?.to_owned();
        for path in home {
            text = text.replace(path, "~");
        }
        Some(printable(&text))
    };
    let field = |name: &str| line.get(name).and_then(clean);
    let device = |v: &Value| {
        Some(AuditDevice {
            name: v.get("name").and_then(clean),
            fingerprint: serde_json::from_value(v.get("fingerprint")?.clone()).ok()?,
        })
    };

    let mut entry = bare(id, number(line.get("ts")?)?, field("action")?);
    // Without it, an entry would claim that somebody at the Mac did this.
    entry.by = match line.get("who")? {
        who if who == "this machine" => None,
        who => Some(device(who.get("device")?)?),
    };
    entry.session = line.get("session").and_then(|s| {
        Some(AuditSession {
            id: clean(s.get("id")?)?,
            name: clean(s.get("name")?)?,
        })
    });
    entry.device = line.get("device").and_then(device);
    entry.text = line.get("text").and_then(Value::as_str).map(prompt_text);
    entry.new_name = field("new_name");
    entry.reason = field("reason");
    entry.count = line.get("count").and_then(number);
    entry.last = field("last");
    Some(entry)
}

/// A prompt as typed, except that what cannot be seen shows. Line breaks and tabs stay.
fn prompt_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['\n', '\t', '\r']) {
        let (before, after) = rest.split_at(at);
        out.push_str(&printable(before));
        // A return on its own would hide what is before it on a terminal.
        match &after[..1] {
            "\r" if !after.starts_with("\r\n") => out.push_str(&printable("\r")),
            kept => out.push_str(kept),
        }
        rest = &after[1..];
    }
    out.push_str(&printable(rest));
    out
}

/// Opens the log to add an entry. A new one gets its first entry here.
fn open_log(folder: &Folder) -> Result<File> {
    let mut file = folder.open_to_append(FILE)?;
    // Not only if this call created it: a crash can come before the first entry, and somebody can
    // empty a log instead of deleting it.
    if file.metadata()?.len() == 0 {
        write_entry(&mut file, Who::ThisMachine, Action::LogCreated)?;
    }
    Ok(file)
}

fn write_entry(file: &mut File, who: Who<'_>, action: Action<'_>) -> Result<()> {
    let mut line = String::new();
    if !ends_a_line(file)? {
        line.push('\n');
    }
    let ts = now();
    let entry = serde_json::to_string(&Entry { ts, who, action })?;
    escape_unseen(&entry, &mut line);
    line.push('\n');

    // One call and not `write_all`, so that an entry is never put together from pieces.
    let written = file.write(line.as_bytes())?;
    ensure!(
        written == line.len(),
        "only {written} of {} bytes were written",
        line.len()
    );
    file.sync_data()?;
    Ok(())
}

/// False if a crash or a full disk cut off the last entry.
fn ends_a_line(file: &File) -> Result<bool> {
    let Some(last) = file.metadata()?.len().checked_sub(1) else {
        return Ok(true);
    };
    let mut byte = [0];
    file.read_exact_at(&mut byte, last)?;
    Ok(byte == *b"\n")
}

/// JSON only has to escape the controls below U+0020. But a stranger picks a device's name, a terminal
/// obeys some of the others too, and what is invisible or turns the direction of the text around can
/// make an entry look like another one. In JSON text all of these can only be inside a string, where
/// an escape means the same.
pub(crate) fn escape_unseen(json: &str, out: &mut String) {
    for c in json.chars() {
        if c.is_control() || is_unseen(c) {
            // Two escapes for a character above U+FFFF, as JSON wants it.
            for unit in c.encode_utf16(&mut [0; 2]) {
                let _ = write!(out, "\\u{unit:04x}");
            }
        } else {
            out.push(c);
        }
    }
}

/// Whether a character shows nothing at all.
pub(crate) fn is_blank(c: char) -> bool {
    c.is_whitespace() || c.is_control() || is_unseen(c)
}

/// Whether a character is invisible or directs how others are shown.
///
/// The set is everything that Unicode 18.0 gives the general category `Cf` (format characters: the
/// direction marks, zero-width characters and tags) or the property `Default_Ignorable_Code_Point`
/// (what a program shows as nothing if it does not know it: also fillers and variation selectors, and
/// code points that are kept free for more of the kind). With them go U+2028 and U+2029, at which some
/// programs end a line. A few signs in it are visible, and the parts of a joined emoji are written one
/// by one. Neither loses anything, so the set has no exceptions. Other spaces are not in it: they show.
fn is_unseen(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{600}'..='\u{605}'
            | '\u{61c}'
            | '\u{6dd}'
            | '\u{70f}'
            | '\u{890}'..='\u{891}'
            | '\u{8e2}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use serde_json::{json, Value};

    use super::*;
    use crate::state::tests::{child_dir, chmod, open, private_tempdir, refusal, Process};

    const SESSION: Session<'_> = Session {
        id: "s1",
        name: "login-fix",
    };

    fn phone(name: &str) -> Who<'_> {
        Who::Device(Device {
            name: Some(name),
            fingerprint: Fingerprint([7; 32]),
        })
    }

    fn prompt(text: &str) -> Action<'_> {
        Action::Prompt {
            session: SESSION,
            text,
        }
    }

    fn read(dir: &Path) -> String {
        std::fs::read_to_string(dir.join(FILE)).unwrap()
    }

    /// Every line of the log, each of which has to be valid. Without the first one, which has to say
    /// that the log is new.
    fn entries(dir: &Path) -> Vec<Value> {
        let log = read(dir);
        assert!(log.ends_with('\n'));
        let parse = |line| serde_json::from_str(line).unwrap();
        let mut entries: Vec<Value> = log.lines().map(parse).collect();
        let first = entries.remove(0);
        let ts = &first["ts"];
        assert!(ts.is_u64());
        let expected = json!({"ts": ts, "who": "this machine", "action": "log_created"});
        assert_eq!(first, expected);
        entries
    }

    #[test]
    fn a_prompt_with_newlines_and_quotes_stays_on_one_line() {
        let tmp = private_tempdir();
        let audit = open(tmp.path()).unwrap().audit();
        let text = "Say \"hi\"\nand 'bye'\r\n\\n {\"action\":\"revoked\"}\n";
        let before = now();
        let _ = audit.record(phone("Phone 1"), prompt(text)).unwrap();
        let after = now();

        assert_eq!(read(tmp.path()).matches('\n').count(), 2);
        let entry = &entries(tmp.path())[0];
        let ts = entry["ts"].as_u64().unwrap();
        assert!((before..=after).contains(&ts));
        let expected = json!({
            "ts": ts,
            "who": {"device": {
                "name": "Phone 1",
                "fingerprint": Fingerprint([7; 32]).to_string(),
            }},
            "action": "prompt",
            "session": {"id": "s1", "name": "login-fix"},
            "text": text,
        });
        assert_eq!(*entry, expected);
    }

    #[test]
    fn every_action_has_its_own_entry() {
        let tmp = private_tempdir();
        let audit = open(tmp.path()).unwrap().audit();
        let session = SESSION;
        let stranger = Device {
            name: None,
            fingerprint: Fingerprint([9; 32]),
        };
        let device = json!({"fingerprint": stranger.fingerprint.to_string()});
        let in_session = json!({"id": "s1", "name": "login-fix"});
        let approved_by = "alex";
        let reason = "wrong code";
        let new_name = "login";
        let last = stranger.fingerprint;
        let cases = [
            (Action::LogCreated, json!({"action": "log_created"})),
            (
                Action::RefusedKeysLeftOut { count: 3, last },
                json!({"action": "refused_keys_left_out", "count": 3, "last": last.short()}),
            ),
            (
                Action::Paired { approved_by },
                json!({"action": "paired", "approved_by": "alex"}),
            ),
            (
                Action::PairingRefused { reason },
                json!({"action": "pairing_refused", "reason": "wrong code"}),
            ),
            (Action::Connected, json!({"action": "connected"})),
            (Action::RefusedKey, json!({"action": "refused_key"})),
            (
                Action::Started { session },
                json!({"action": "started", "session": in_session}),
            ),
            (
                Action::Resumed { session },
                json!({"action": "resumed", "session": in_session}),
            ),
            (
                Action::Stopped { session },
                json!({"action": "stopped", "session": in_session}),
            ),
            (
                Action::Renamed { session, new_name },
                json!({"action": "renamed", "session": in_session, "new_name": "login"}),
            ),
            (
                prompt("go"),
                json!({"action": "prompt", "session": in_session, "text": "go"}),
            ),
            (
                Action::Interrupt { session },
                json!({"action": "interrupt", "session": in_session}),
            ),
            (
                Action::Revoked { device: stranger },
                json!({"action": "revoked", "device": device}),
            ),
        ];
        for (action, _) in &cases {
            let _ = audit.record(Who::ThisMachine, *action).unwrap();
            let _ = audit.record(Who::Device(stranger), *action).unwrap();
        }

        let entries = entries(tmp.path());
        assert_eq!(entries.len(), 2 * cases.len());
        for (pair, (_, expected)) in entries.chunks(2).zip(&cases) {
            for (entry, who) in pair.iter().zip([
                json!("this machine"),
                json!({"device": {"fingerprint": stranger.fingerprint.to_string()}}),
            ]) {
                let mut expected = expected.clone();
                expected["ts"] = entry["ts"].clone();
                expected["who"] = who;
                assert_eq!(*entry, expected);
            }
        }
    }

    #[test]
    fn a_device_name_cannot_control_a_terminal_or_forge_an_entry() {
        let tmp = private_tempdir();
        let audit = open(tmp.path()).unwrap().audit();
        let name =
            "\u{1b}[2J\0\u{7f}\u{85}\u{9b}31m\u{2028}\u{2029}\r\n{\"who\":\"this machine\"}\t📱é";
        let _ = audit.record(phone(name), Action::RefusedKey).unwrap();
        let _ = audit
            .record(phone("this machine"), Action::RefusedKey)
            .unwrap();

        let log = read(tmp.path());
        let odd = |c: char| (c.is_control() && c != '\n') || matches!(c, '\u{2028}' | '\u{2029}');
        assert!(!log.contains(odd), "{log:?}");
        assert!(log.contains("📱é"), "other text stays readable");
        let entries = entries(tmp.path());
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["who"]["device"]["name"], name);
        assert_ne!(entries[1]["who"], json!("this machine"));
    }

    #[test]
    fn audit_escapes_invisible_characters() {
        let tmp = private_tempdir();
        let audit = open(tmp.path()).unwrap().audit();
        let unseen = "\u{ad}\u{34f}\u{61c}\u{180e}\u{200b}\u{200d}\u{200f}\u{202a}\u{202e}\u{2060}\
                      \u{2066}\u{2069}\u{3164}\u{fe0f}\u{feff}\u{fffb}\u{e0001}\u{e0041}\u{e007f}\u{e0100}";
        let readable = "Zoë's 📱 – 手机 طلب שלום ½ \u{a0}|";
        let text = format!("{readable}{unseen}{readable}");
        let _ = audit.record(phone(&text), prompt(&text)).unwrap();

        let log = read(tmp.path());
        assert!(!log.contains(|c| unseen.contains(c)), "{log:?}");
        assert_eq!(log.matches(readable).count(), 4, "other text stays");
        assert_eq!(log.matches(r"\u202e").count(), 2);
        assert_eq!(log.matches(r"\udb40\udc41").count(), 2, "a tag character");
        let entry = &entries(tmp.path())[0];
        assert_eq!(entry["who"]["device"]["name"], text);
        assert_eq!(entry["text"], text);
    }

    #[test]
    fn audit_refuses_a_log_with_a_second_link() {
        let tmp = private_tempdir();
        let dir = tmp.path().join("pilot");
        let audit = open(&dir).unwrap().audit();
        let (path, other) = (dir.join(FILE), tmp.path().join("other"));
        let _ = audit.record(Who::ThisMachine, prompt("one")).unwrap();
        let before = read(&dir);

        std::fs::hard_link(&path, &other).unwrap();
        let expected = format!("{} has 2 hard links", path.display());
        let error = refusal(audit.record(Who::ThisMachine, prompt("two")));
        assert!(error.contains(&expected), "{error}");
        // The daemon does not start like this either.
        drop(audit);
        let error = refusal(open(&dir));
        assert!(error.contains(&expected), "{error}");
        assert_eq!(read(&dir), before);

        std::fs::remove_file(&other).unwrap();
        let audit = open(&dir).unwrap().audit();
        let _ = audit.record(Who::ThisMachine, prompt("three")).unwrap();
        assert_eq!(entries(&dir).len(), 2);
    }

    #[test]
    fn audit_a_new_log_says_so() {
        let tmp = private_tempdir();
        let path = tmp.path().join(FILE);
        let start = || open(tmp.path()).unwrap().audit();
        // `entries` checks the first line.
        drop(start());
        assert!(entries(tmp.path()).is_empty());
        let audit = start();
        let _ = audit.record(Who::ThisMachine, prompt("one")).unwrap();
        assert_eq!(entries(tmp.path()).len(), 1, "it says so only once");

        // It vanishes, or is emptied, while the daemon runs.
        for emptied in [false, true] {
            if emptied {
                std::fs::write(&path, "").unwrap();
            } else {
                std::fs::remove_file(&path).unwrap();
            }
            let _ = audit.record(Who::ThisMachine, prompt("two")).unwrap();
            let entries = entries(tmp.path());
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0]["text"], "two");
        }

        // And while it does not.
        drop(audit);
        std::fs::remove_file(&path).unwrap();
        drop(start());
        assert!(entries(tmp.path()).is_empty());
    }

    #[test]
    fn an_unwritable_log_refuses_a_prompt() {
        let tmp = private_tempdir();
        let audit = open(tmp.path()).unwrap().audit();
        let path = tmp.path().join(FILE);
        let _ = audit.record(phone("Phone 1"), prompt("one")).unwrap();
        let before = read(tmp.path());

        chmod(&path, 0o400);
        let error = refusal(audit.record(phone("Phone 1"), prompt("SECRET")));
        assert!(error.contains(path.to_str().unwrap()), "{error}");
        assert!(error.contains("Permission denied"), "{error}");
        assert!(!error.contains("SECRET"), "{error}");
        assert_eq!(read(tmp.path()), before);
        // The daemon does not start like this either.
        drop(audit);
        assert!(refusal(open(tmp.path())).contains("Permission denied"));

        chmod(&path, 0o600);
        let audit = open(tmp.path()).unwrap().audit();
        let _ = audit.record(phone("Phone 1"), prompt("two")).unwrap();
        assert_eq!(entries(tmp.path()).len(), 2);
    }

    #[test]
    fn a_log_that_changed_while_running_is_checked_again() {
        let tmp = private_tempdir();
        let dir = tmp.path().join("pilot");
        let audit = open(&dir).unwrap().audit();
        let path = dir.join(FILE);
        let record = || audit.record(Who::ThisMachine, prompt("go"));
        let _ = record().unwrap();

        chmod(&path, 0o640);
        assert!(refusal(record()).contains("is open to others"));
        chmod(&path, 0o600);

        let moved = tmp.path().join("moved");
        std::fs::rename(&path, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &path).unwrap();
        assert!(refusal(record()).contains("is a symlink"));
        std::fs::remove_file(&path).unwrap();
        let kept = std::fs::read_to_string(&moved).unwrap();
        assert_eq!(kept.lines().count(), 2, "nothing went through the link");

        // It is gone, and cannot be created again.
        chmod(&dir, 0o500);
        let error = refusal(record());
        chmod(&dir, 0o700);
        assert!(error.contains("Permission denied"), "{error}");
        assert!(!path.exists());
        let _ = record().unwrap();
        assert_eq!(entries(&dir).len(), 1);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        // Another folder at the same path is not the one this daemon has locked.
        std::fs::rename(&dir, tmp.path().join("old")).unwrap();
        drop(open(&dir).unwrap());
        assert!(refusal(record()).contains("was replaced"));
        assert!(entries(&dir).is_empty());
    }

    #[test]
    fn threads_never_mix_their_lines() {
        const EACH: usize = 40;
        let tmp = private_tempdir();
        let state = open(tmp.path()).unwrap();
        // Long, and different in every entry, so that a mix would show.
        let text = |name: &str, n: usize| format!("{name}{n}\n").repeat(2000);
        std::thread::scope(|s| {
            for name in ["a", "b"] {
                let audit = state.audit();
                s.spawn(move || {
                    for n in 0..EACH {
                        let _ = audit.record(phone(name), prompt(&text(name, n))).unwrap();
                    }
                });
            }
        });

        let entries = entries(tmp.path());
        assert_eq!(entries.len(), 2 * EACH);
        for name in ["a", "b"] {
            let own = entries
                .iter()
                .filter(|e| e["who"]["device"]["name"] == *name);
            let texts: Vec<_> = own.map(|e| e["text"].as_str().unwrap()).collect();
            let expected: Vec<_> = (0..EACH).map(|n| text(name, n)).collect();
            assert!(texts == expected, "an entry of {name} is lost or changed");
        }
    }

    #[test]
    fn a_line_cut_off_by_a_crash_is_not_continued() {
        let tmp = private_tempdir();
        let record = |text| {
            let audit = open(tmp.path()).unwrap().audit();
            let _ = audit.record(Who::ThisMachine, prompt(text)).unwrap();
        };
        record("one");
        let whole = read(tmp.path());
        let cut = &whole[..whole.len() - 10];
        std::fs::write(tmp.path().join(FILE), cut).unwrap();
        record("two");
        record("three");

        let log = read(tmp.path());
        let lines: Vec<_> = log.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[..2].join("\n"), cut);
        for (line, text) in lines[2..].iter().zip(["two", "three"]) {
            let entry: Value = serde_json::from_str(line).unwrap();
            assert_eq!(entry["text"], text);
        }
    }

    #[test]
    fn a_partly_written_entry_is_refused_and_not_continued() {
        let tmp = private_tempdir();
        let mut child = Process::start("audit::tests::child_hits_a_size_limit", tmp.path());
        while !child.has_ended() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let log = read(tmp.path());
        let lines: Vec<_> = log.lines().collect();
        assert_eq!(lines.len(), 4, "{log}");
        assert!(lines[2].starts_with("{\"ts\":") && lines[2].ends_with("xxx"));
        for (line, text) in [(lines[1], "one"), (lines[3], "three")] {
            let entry: Value = serde_json::from_str(line).unwrap();
            assert_eq!(entry["text"], text);
        }
    }

    /// The limit counts for a whole process, so this needs its own.
    #[test]
    #[ignore = "runs in a second process, started by the test above"]
    fn child_hits_a_size_limit() {
        let Some(dir) = child_dir() else { return };
        let audit = open(&dir).unwrap().audit();
        let _ = audit.record(Who::ThisMachine, prompt("one")).unwrap();

        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: the pointer is valid, and ignoring a signal runs no code of ours.
        unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut limit), 0);
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        }
        let set = |rlim_cur| {
            let new = libc::rlimit { rlim_cur, ..limit };
            // SAFETY: the pointer is valid.
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &new) }, 0);
        };
        set(std::fs::metadata(dir.join(FILE)).unwrap().len() + 1000);
        let result = audit.record(Who::ThisMachine, prompt(&"x".repeat(5000)));
        set(limit.rlim_cur);
        let error = refusal(result);
        // How much fits differs between systems, but it is never all.
        assert!(error.contains("bytes were written"), "{error}");
        let _ = audit.record(Who::ThisMachine, prompt("three")).unwrap();
    }
}
