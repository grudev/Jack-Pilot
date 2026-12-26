//! Whether the daemon understands the Jack that it has just started.
//!
//! Jack updates often, and its messages can change with it. The first one comes before any prompt, so a
//! Jack with another one is stopped before it has done anything. Only its shape counts: a version that
//! nobody has tested is no reason to refuse it.

use serde_json::Value;
use uuid::Uuid;

use crate::admin::printable;

/// The oldest and the newest Jack with which `tests/jack_contract.rs` has passed. After an update of Jack,
/// run `cargo test -p jack-pilot --test jack_contract -- --ignored`. If it passes, the installed version
/// is the newest one. Write down only versions that were really run.
pub const OLDEST_TESTED: &str = "0.2.5175";
pub const NEWEST_TESTED: &str = "0.2.5175";

/// Of a version that somebody gets to read, in characters.
const LONGEST: usize = 60;

/// Whether the first message is the one that the daemon expects from the Jack of this session. An error
/// says what is different, for the log on this Mac.
///
/// Expect only what somebody needs, and say here who that is. A Jack that changes anything else still works.
pub fn check(first: &str, session: Uuid) -> Result<(), String> {
    let first: Value = serde_json::from_str(first).map_err(|_| "it is not JSON")?;
    let session = session.to_string();
    let expected = [
        // The session's log and the clients know by these two that a turn began. Without them, no turn
        // would ever end.
        ("type", "system"),
        ("subtype", "init"),
        // The daemon finds Jack's conversation by it when the session is resumed. With another one, the
        // next Jack would know nothing of this one.
        ("session_id", &session),
    ];
    for (field, expected) in expected {
        match first.get(field) {
            Some(Value::String(found)) if found == expected => {}
            Some(Value::String(found)) => {
                let found = shown(found);
                return Err(format!(
                    "its `{field}` is \"{found}\" and not \"{expected}\""
                ));
            }
            Some(_) => return Err(format!("its `{field}` is not a text")),
            None => return Err(format!("it has no `{field}`")),
        }
    }
    Ok(())
}

/// The version that a first message names. Nothing depends on this field: `jack --version` says the same.
pub fn named_in(first: &str) -> Option<String> {
    let first: Value = serde_json::from_str(first).ok()?;
    let version = first.get("jack_code_version")?.as_str()?;
    (!version.trim().is_empty()).then(|| version.into())
}

/// A text from Jack, short and safe to show.
pub fn shown(text: &str) -> String {
    let text = text.trim();
    match text.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}...", printable(&text[..end])),
        None => printable(text),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn contract_only_the_fields_that_somebody_needs_count() {
        let id = Uuid::new_v4();
        let good = json!({ "type": "system", "subtype": "init", "session_id": id.to_string() });
        assert_eq!(check(&good.to_string(), id), Ok(()));
        // As a later Jack could send it.
        let mut other = good.clone();
        other["tools"] = json!({ "Bash": {} });
        other["jack_code_version"] = json!(7);
        other["new"] = json!([1, 2]);
        assert_eq!(check(&other.to_string(), id), Ok(()));

        for field in ["type", "subtype", "session_id"] {
            let mut without = good.clone();
            without.as_object_mut().unwrap().remove(field);
            let why = check(&without.to_string(), id).unwrap_err();
            assert_eq!(why, format!("it has no `{field}`"));
            for wrong in [json!(null), json!(1), json!(["system"]), json!({})] {
                let mut changed = good.clone();
                changed[field] = wrong;
                let why = check(&changed.to_string(), id).unwrap_err();
                assert_eq!(why, format!("its `{field}` is not a text"));
            }
            let mut changed = good.clone();
            changed[field] = json!("other\u{1b}[2J");
            let why = check(&changed.to_string(), id).unwrap_err();
            let begin = format!(r#"its `{field}` is "other\u001b[2J" and not ""#);
            assert!(why.starts_with(&begin), "{why}");
        }
        for bad in ["", "[]", "7", "null", r#"["system","init"]"#] {
            assert!(check(bad, id).is_err(), "{bad}");
        }
    }

    #[test]
    fn contract_a_version_is_short_and_safe_to_show() {
        assert_eq!(shown(" jack 1.2.3 (unknown)\n"), "jack 1.2.3 (unknown)");
        assert_eq!(shown("1\u{1b}[2J\n\u{202e}2"), r"1\u001b[2J\u000a\u202e2");
        let whole = "\u{e4}".repeat(LONGEST);
        assert_eq!(shown(&whole), whole);
        assert_eq!(shown(&format!("{whole}x")), format!("{whole}..."));

        let named = |version: Value| named_in(&json!({ "jack_code_version": version }).to_string());
        assert_eq!(named(json!("jack 1.2.3")).as_deref(), Some("jack 1.2.3"));
        for none in [json!(null), json!(1), json!(" ")] {
            assert_eq!(named(none), None);
        }
        assert_eq!(named_in("[]"), None);
    }
}
