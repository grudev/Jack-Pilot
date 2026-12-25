//! Names of sessions. They are on lock screens, in the audit log and on Jack's command line.

use uuid::Uuid;

use super::{Error, ErrorKind};
use crate::audit::escape_unseen;

/// In Unicode code points. What is invisible is refused, so this is about what a person counts.
const MAX: usize = 32;

/// The name as the session gets it: without spaces around it, which a phone's keyboard likes to add.
pub(super) fn check(wanted: &str) -> Result<&str, Error> {
    let refused = |why| Err(Error::new(ErrorKind::BadName(why), why));
    let name = wanted.trim();
    let mut seen = String::new();
    // All of it, or a line break at the end would be cut off without a word.
    escape_unseen(wanted, &mut seen);
    if seen != wanted {
        return refused("a session name is one line, without control or invisible characters");
    }
    if name.is_empty() {
        return refused("a session name cannot be empty");
    }
    if name.chars().count() > MAX {
        return refused("a session name has at most 32 characters");
    }
    // Jack would read it as an option.
    if name.starts_with('-') {
        return refused("a session name cannot begin with a dash");
    }
    Ok(name)
}

/// For a session that nobody named. It says nothing about the work.
pub(super) fn random() -> String {
    let [a, b, ..] = *Uuid::new_v4().as_bytes();
    format!("jack-{a:02x}{b:02x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_session_names_are_short_and_visible() {
        let longest = "ü".repeat(MAX);
        for good in ["login-fix", "x", "Fix the login 2", "修复登录", &longest] {
            assert_eq!(check(good).unwrap(), good);
        }
        assert_eq!(check(" login-fix ").unwrap(), "login-fix");
        for (bad, why) in [
            ("", "empty"),
            ("  ", "empty"),
            (&"x".repeat(MAX + 1), "at most 32"),
            ("two\nlines", "one line"),
            ("login-fix\n", "one line"),
            ("a\tb", "one line"),
            ("a\u{1b}[2Jb", "one line"),
            ("a\u{2028}b", "one line"),
            ("a\u{200b}b", "invisible"),
            ("a\u{202e}b", "invisible"),
            ("-p", "dash"),
            (" --resume", "dash"),
        ] {
            let error = check(bad).unwrap_err();
            assert!(matches!(error.kind, ErrorKind::BadName(_)), "{bad:?}");
            assert!(error.to_string().contains(why), "{bad:?}: {error}");
        }
    }

    #[test]
    fn control_random_names_have_four_hex_digits() {
        let names: Vec<_> = (0..50).map(|_| random()).collect();
        for name in &names {
            let digits = name.strip_prefix("jack-").unwrap();
            assert_eq!(digits.len(), 4);
            let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
            assert!(digits.bytes().all(hex), "{name}");
            assert_eq!(check(name).unwrap(), name);
        }
        assert!(names.iter().any(|name| *name != names[0]));
    }
}
