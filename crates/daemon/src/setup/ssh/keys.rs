//! The keys that can log in now, read as sshd reads them.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use base64::prelude::{Engine, BASE64_STANDARD, BASE64_STANDARD_NO_PAD};
use sha2::{Digest, Sha256};

use super::files::{exists, read};
use super::sshd::Sshd;
use crate::admin::printable;
use crate::setup::Place;

/// The kinds that sshd takes by default, and of how many parts such a key is made, its kind included. One of
/// another kind stops the setup.
const KINDS: [(&str, usize); 7] = [
    ("ssh-ed25519", 2),
    ("ssh-rsa", 3),
    ("ecdsa-sha2-nistp256", 3),
    ("ecdsa-sha2-nistp384", 3),
    ("ecdsa-sha2-nistp521", 3),
    ("sk-ssh-ed25519@openssh.com", 3),
    ("sk-ecdsa-sha2-nistp256@openssh.com", 4),
];

pub struct Key {
    pub file: PathBuf,
    /// From 1.
    pub line: usize,
    pub kind: String,
    /// As `ssh-keygen -l` shows it.
    pub fingerprint: String,
    pub comment: String,
    /// What limits it or gives it more, such as a fixed command.
    pub options: String,
}

/// The keys, or why they can't be told, as one sentence for the person.
pub type Found = std::result::Result<Vec<Key>, String>;

pub fn of(place: &mut Place, sshd: &Sshd, user: &str, uid: u32) -> Result<Found> {
    // With the settings of macOS, the address makes no difference.
    let settings = sshd.settings(place, user, super::rules::OUTSIDE)?;
    let home = place.folders.home.clone();
    let mut keys = Vec::new();
    for name in settings
        .all("authorizedkeysfile")
        .iter()
        .flat_map(|names| names.split_whitespace())
    {
        if name == "none" {
            continue;
        }
        if name.contains('%') {
            return Ok(Err(format!(
                "sshd looks for keys in {name}, which the setup can't read as sshd does"
            )));
        }
        let file = home.join(name);
        if !exists(&file)? {
            continue;
        }
        if let Some(why) = ignored(&file, &home, uid)? {
            return Ok(Err(why));
        }
        let bytes = read(&file)?.context("the file with the keys has just disappeared")?;
        for (at, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some(key) = parse(line) else {
                return Ok(Err(format!(
                    "Line {} of {} is not a key that the setup knows, so it can't tell who can log in with it. \
                     Remove or correct it first.",
                    at + 1,
                    file.display()
                )));
            };
            keys.push(Key {
                file: file.clone(),
                line: at + 1,
                ..key
            });
        }
    }
    Ok(Ok(keys))
}

/// Why sshd ignores this file, if it does. By default, it takes no keys from a file that others could change,
/// or whose folders others could change, up to the home folder.
fn ignored(file: &Path, home: &Path, uid: u32) -> Result<Option<String>> {
    let real = |path: &Path| {
        std::fs::canonicalize(path).with_context(|| format!("cannot find {}", path.display()))
    };
    let (file, home) = (real(file)?, real(home)?);
    if !file.metadata()?.is_file() {
        return Ok(Some(format!(
            "{} is not a regular file, so sshd ignores it",
            file.display()
        )));
    }
    let mut at = Some(file.as_path());
    while let Some(path) = at {
        let meta = path
            .metadata()
            .with_context(|| format!("cannot look at {}", path.display()))?;
        let mode = meta.permissions().mode() & 0o7777;
        if ![0, uid].contains(&meta.uid()) || mode & 0o022 != 0 {
            return Ok(Some(format!(
                "Others can change {0} (rights {mode:o}), so sshd ignores the keys. To correct it: \
                 chmod go-w {1}",
                path.display(),
                crate::setup::place::shown_path(path)
            )));
        }
        if path == home {
            break;
        }
        at = path.parent();
    }
    Ok(None)
}

/// A line has the kind of the key, the key and a comment, and before them there can be options.
fn parse(line: &str) -> Option<Key> {
    let (options, rest) = match parts_of(line.split_whitespace().next()?) {
        Some(_) => ("", line),
        None => {
            let end = end_of_options(line)?;
            (&line[..end], line[end..].trim_start())
        }
    };
    let space = [' ', '\t'];
    let (kind, rest) = rest.split_once(space)?;
    let rest = rest.trim_start();
    let (blob, comment) = rest.split_once(space).unwrap_or((rest, ""));
    let comment = comment.trim();
    let bytes = BASE64_STANDARD.decode(blob).ok()?;
    if !is_whole(&bytes, kind, parts_of(kind)?) {
        return None;
    }
    let hash = BASE64_STANDARD_NO_PAD.encode(Sha256::digest(&bytes));
    Some(Key {
        file: PathBuf::new(),
        line: 0,
        kind: kind.into(),
        fingerprint: format!("SHA256:{hash}"),
        comment: comment.into(),
        options: options.into(),
    })
}

fn parts_of(kind: &str) -> Option<usize> {
    let known = KINDS.iter().find(|(name, _)| *name == kind);
    known.map(|(_, parts)| *parts)
}

/// Whether a key has all of its parts and nothing behind them, and names its kind once more in the first one.
/// Each part has its length in front, in 4 bytes. sshd ignores a key that was cut off, so nobody could log in
/// with it.
fn is_whole(mut bytes: &[u8], kind: &str, parts: usize) -> bool {
    for at in 0..parts {
        let Some((length, rest)) = bytes.split_first_chunk() else {
            return false;
        };
        let length = u32::from_be_bytes(*length) as usize;
        let Some((part, rest)) = rest.split_at_checked(length) else {
            return false;
        };
        if part.is_empty() || (at == 0 && part != kind.as_bytes()) {
            return false;
        }
        bytes = rest;
    }
    bytes.is_empty()
}

/// The first space that is not between quotation marks.
fn end_of_options(line: &str) -> Option<usize> {
    let mut quoted = false;
    let mut escaped = false;
    for (at, c) in line.char_indices() {
        match c {
            '"' if !escaped => quoted = !quoted,
            ' ' | '\t' if !quoted => return Some(at),
            _ => {}
        }
        escaped = c == '\\' && !escaped;
    }
    None
}

impl Key {
    /// For the question about it, on several lines. Whoever wrote the file chose the comment.
    pub fn shown(&self) -> String {
        let mut text = format!("  {} {}", self.kind, self.fingerprint);
        let comment = match self.comment.as_str() {
            "" => "none".into(),
            comment => format!("\"{}\"", printable(comment)),
        };
        text += &format!("\n  comment: {comment}");
        if !self.options.is_empty() {
            text += &format!("\n  options: {}", printable(&self.options));
        }
        if self.is_authority() {
            text += "\n  This is an authority: each key that it signs can log in.";
        }
        text + &format!("\n  line {} of {}", self.line, self.file.display())
    }

    fn is_authority(&self) -> bool {
        self.options.to_ascii_lowercase().contains("cert-authority")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key of zeros, as text.
    fn blob(kind: &str) -> String {
        let mut bytes = (kind.len() as u32).to_be_bytes().to_vec();
        bytes.extend(kind.as_bytes());
        bytes.extend([0, 0, 0, 32]);
        bytes.extend([0; 32]);
        BASE64_STANDARD.encode(bytes)
    }

    #[test]
    fn setup_ssh_keys_are_read_as_sshd_reads_them() {
        let kind = "ssh-ed25519";
        let other = blob("ssh-ed25518");
        let blob = blob(kind);
        let key = parse(&format!("{kind}  {blob}  phone of dev")).unwrap();
        assert_eq!(
            (key.comment.as_str(), key.options.as_str()),
            ("phone of dev", "")
        );
        assert!(key.fingerprint.starts_with("SHA256:") && key.fingerprint.len() == 50);

        let key = parse(&format!(
            "command=\"echo \\\"a b\\\"\",no-pty\t{kind}  {blob}"
        ))
        .unwrap();
        assert_eq!(key.options, "command=\"echo \\\"a b\\\"\",no-pty");
        assert_eq!(key.comment, "");
        assert!(!key.shown().contains("authority"));
        let key = parse(&format!("cert-authority {kind} {blob} \u{1b}[2J")).unwrap();
        assert!(
            key.shown().contains("authority: each key"),
            "{}",
            key.shown()
        );
        assert!(!key.shown().contains('\u{1b}'));

        for bad in [
            format!("{kind} {}", &blob[..20]),
            format!("ssh-rsa {blob}"),
            format!("ssh-dss {blob}"),
            // Of the right number of parts, but another kind inside.
            format!("{kind} {other}"),
            format!("command=\"open {kind} {blob}"),
            kind.into(),
            "words".into(),
        ] {
            assert!(parse(&bad).is_none(), "{bad}");
        }
        // Cut off anywhere, or with something behind it.
        let whole = BASE64_STANDARD.decode(&blob).unwrap();
        for length in 0..whole.len() {
            let cut = BASE64_STANDARD.encode(&whole[..length]);
            assert!(parse(&format!("{kind} {cut} phone")).is_none(), "{length}");
        }
        let more = BASE64_STANDARD.encode([&whole[..], &[0]].concat());
        assert!(parse(&format!("{kind} {more}")).is_none());
    }

    #[test]
    fn setup_ssh_real_keys_have_the_fingerprint_that_ssh_keygen_shows() {
        let folder = tempfile::tempdir().unwrap();
        let keygen = |args: &[&str], file: &Path| {
            let mut command = std::process::Command::new("/usr/bin/ssh-keygen");
            let out = command.args(args).arg("-f").arg(file).output().unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        for (kind, bits) in [
            ("ed25519", "256"),
            ("rsa", "2048"),
            ("ecdsa", "256"),
            ("ecdsa", "384"),
            ("ecdsa", "521"),
        ] {
            let file = folder.path().join(format!("{kind}-{bits}"));
            keygen(
                &["-q", "-t", kind, "-b", bits, "-N", "", "-C", "a test"],
                &file,
            );
            let line = std::fs::read_to_string(file.with_extension("pub")).unwrap();
            let key = parse(line.trim()).unwrap_or_else(|| panic!("{kind} {bits}"));
            let shown = keygen(&["-l"], &file.with_extension("pub"));
            assert_eq!(
                shown.split(' ').nth(1),
                Some(key.fingerprint.as_str()),
                "{kind} {bits}"
            );
            assert_eq!(key.comment, "a test");
        }
    }
}
