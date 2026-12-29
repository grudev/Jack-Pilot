//! Push: the address of the owner's ntfy server in `config.json`, and the access token for it in a file of its own.
//!
//! **The token leaves this file only** to its own file and to the server. It is typed without being shown, no text
//! and no error has it, and the record says that there is one and not which.
//!
//! Both are tried before anything is written, with the message of [`push::try_out`].
//!
//! **An address never stands beside the token for another server**, also not after a stop at any point: the daemon,
//! `doctor` and the next run of the setup send what they find there. So before another address comes, or an old one
//! comes back, the token goes, in the same stop of the daemon. An address without a token does no harm: push is off.

use std::path::PathBuf;

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value as Json};

use super::{config, tell, Change, Found, LastLook, Place, Plan, Step, Thing, Undo, Value};
use crate::push::{self, own_address, Tried};
use crate::state::{self, PushConfig};

/// The names in the record. They stay the same from version to version.
const TOKEN: &str = "access token for the ntfy server";
const SERVER: &str = "ntfy server for push";

pub struct PushServer {
    tmutil: PathBuf,
    /// Why what is set up already does not work.
    trouble: Option<String>,
    /// What the person gave.
    given: Option<Given>,
    /// Whether this run has changed something.
    changed: bool,
    /// Whether the person was asked to let the token go with the address that is undone now.
    token_goes_too: bool,
}

struct Given {
    server: String,
    /// Never to be shown.
    token: String,
    /// Whether the address changes too.
    new_address: bool,
    /// Whether there was a part `push` already, for another server or for none that can be told. Then the address
    /// comes before the token.
    other_server: bool,
    /// The server could not be tried, and the person keeps both all the same.
    untried: bool,
}

impl Default for PushServer {
    fn default() -> Self {
        Self::pretend(state::TMUTIL.into())
    }
}

impl PushServer {
    /// For tests: with another program in place of `tmutil`.
    pub fn pretend(tmutil: PathBuf) -> Self {
        Self {
            tmutil,
            trouble: None,
            given: None,
            changed: false,
            token_goes_too: false,
        }
    }

    /// Asks for the token until the server takes one. Returns it, whether it is the kept one, and whether it could
    /// not be tried. `None` if the person has enough.
    fn ask_for_token(
        place: &mut Place,
        config: &PushConfig,
        mut kept: Option<String>,
    ) -> Result<Option<(String, bool, bool)>> {
        loop {
            let or = match kept {
                Some(_) => "or Enter for the one that is kept already",
                None => "or Enter to change nothing",
            };
            let question =
                format!("Access token for this server (it is not shown while you type), {or}:");
            let typed = place.ask_unseen(&question)?.unwrap_or_default();
            let is_kept = typed.is_empty();
            let token = if is_kept {
                // Once, or Enter would never end this.
                match kept.take() {
                    Some(kept) => kept,
                    None => return Ok(None),
                }
            } else {
                typed
            };
            if !push::is_token(&token) {
                tell(place, "This has characters that no access token has.")?;
                continue;
            }
            tell(
                place,
                "Trying the server and the token with one message to a random topic. Nothing about a phone or a \
                 session is in it.",
            )?;
            let why = match push::try_out(config, &token, push::TIMEOUT) {
                Ok(Tried::Good) => {
                    tell(place, "The server took it.")?;
                    return Ok(Some((token, is_kept, false)));
                }
                Ok(Tried::Refused) => {
                    tell(
                        place,
                        "The server does not take this token. It can be a wrong one, or one that may not write to \
                         topics that begin with `up`. Nothing was changed.",
                    )?;
                    continue;
                }
                Ok(Tried::Trouble(why)) => why,
                Err(e) => format!("{e:#}"),
            };
            tell(
                place,
                &format!("Whether they are right can't be told now: {why}."),
            )?;
            if why.contains("authority that is not trusted") {
                tell(
                    place,
                    "If that authority is your own, write \"ca_file\" with the full path of its PEM file into the \
                     part `push` of config.json by hand afterwards.",
                )?;
            }
            let keeps = place.ask_yes("Use this address and token all the same?")?;
            return Ok(keeps.then_some((token, is_kept, true)));
        }
    }

    /// What this run is to save.
    fn given(&self) -> Result<&Given> {
        let given = self.given.as_ref();
        given.context("there is no access token to save")
    }

    /// Makes sure that the token may be saved in the state folder.
    fn prepare(&self, place: &mut Place) -> Result<()> {
        tell(
            place,
            "Saving the access token. If macOS was not told yet to keep the state folder out of the backups, it \
             is told first, and that can take a minute.",
        )?;
        let opened = state::open_dir(&place.folders.state, false)?;
        let (dir, folder) = opened.context("the state folder disappeared")?;
        state::keep_out_of_backups_now(&dir, &folder, &self.tmutil)
            .context("the access token is not saved")
    }

    fn write_token(&self, place: &mut Place) -> Result<()> {
        let bytes = format!("{}\n", self.given()?.token);
        let dir = place.folders.state.clone();
        let saved = place.write_private(&state::push_token_path(&dir), bytes.as_bytes());
        saved.inspect_err(|_| {
            // A part of the token can be in it. If this fails too, the next run or the next daemon does it.
            let _ = state::remove_leftovers(&dir, state::is_half_a_push_token);
        })
    }

    fn save_token(&self, place: &mut Place) -> Result<()> {
        let given = self.given()?;
        if given.other_server {
            let there = state::peek_push_token(&place.folders.state);
            // By `change_server`.
            if there.is_ok_and(|token| token.as_ref() == Some(&given.token)) {
                return Ok(());
            }
        }
        self.prepare(place)?;
        // The address for it comes next, and stops the daemon anyway.
        if given.new_address && !given.other_server {
            return self.write_token(place);
        }
        change_token(place, |place| self.write_token(place))
    }

    /// Old token away, new address, new token, in one stop of the daemon. If there was no old token, the new one
    /// only comes with its own change, because the record has to say first that there will be one.
    fn change_server(&self, place: &mut Place, part: Option<Json>) -> Result<()> {
        let had_token = has_token(place)?;
        if had_token {
            self.prepare(place)?;
        }
        config::while_stopped(
            place,
            "the address of the ntfy server",
            |place, mut state| {
                place.remove_file(&state::push_token_path(&place.folders.state))?;
                config::set(place, &mut state, |config| config.push = part)?;
                if had_token {
                    self.write_token(place)?;
                }
                Ok(())
            },
        )
    }

    /// The part `push` as it was, or none. The token goes first if the person was asked about it.
    fn bring_back(&self, place: &mut Place, part: Option<Json>) -> Result<()> {
        config::while_stopped(
            place,
            "the address of the ntfy server",
            |place, mut state| {
                if self.token_goes_too {
                    place.remove_file(&state::push_token_path(&place.folders.state))?;
                }
                let other =
                    part.is_some() && !same_server(state.config().push.as_ref(), part.as_ref());
                ensure!(
                    !other || !has_token(place)?,
                    "an access token was saved meanwhile, and the old address must not get it"
                );
                config::set(place, &mut state, |config| config.push = part)
            },
        )
    }
}

impl Step for PushServer {
    fn id(&self) -> &'static str {
        "push"
    }

    fn title(&self) -> &'static str {
        "Push"
    }

    /// The lock of the record is held, so no other wizard is writing now.
    fn clean_up(&mut self, place: &mut Place) -> Result<()> {
        state::remove_leftovers(&place.folders.state, state::is_half_a_push_token)
    }

    /// Also sends the message with which the server is tried, if there is one. Nobody else would notice a token
    /// that the server doesn't take any more.
    fn check(&mut self, place: &mut Place) -> Result<Found> {
        let dir = &place.folders.state;
        let config = state::peek_config(dir)?.push();
        let token = state::peek_push_token(dir);
        let trouble = match (config, token) {
            (Ok(None), _) => return Ok(Found::ToDo),
            (Err(e), _) | (_, Err(e)) => format!("{e:#}"),
            (Ok(Some(_)), Ok(None)) => "there is no access token for the server".into(),
            (Ok(Some(config)), Ok(Some(token))) => {
                match push::try_out(&config, &token, push::TIMEOUT) {
                    Ok(Tried::Good) => {
                        return Ok(Found::AlreadyRight(
                            "the ntfy server in config.json just took a message to a random topic, with the \
                             access token that is kept for it."
                                .into(),
                        ));
                    }
                    Ok(Tried::Refused) => "the server does not take the access token".into(),
                    Ok(Tried::Trouble(why)) => why,
                    Err(e) => format!("{e:#}"),
                }
            }
        };
        self.trouble = Some(trouble);
        Ok(Found::ToDo)
    }

    fn explain(&self) -> String {
        "With push, your phone also hears while the app is not connected that Jack is done or has a problem, and \
         that Jack has a question if your Jack has the option `--bridge-fd`. It needs an ntfy server of your own \
         and the ntfy app on the phone, and everything else works without it."
            .into()
    }

    fn plan(&mut self, place: &mut Place) -> Result<Plan> {
        self.given = None;
        let now = state::peek_config(&place.folders.state)?;
        if let Some(why) = self.trouble.take() {
            tell(
                place,
                &format!("Push is set up, but it does not work now: {why}."),
            )?;
            if !place.ask_yes("Give another address or token?")? {
                return Ok(Plan::Skip("Push stays as it is.".into()));
            }
        } else if !place.ask_yes("Do you want push through your own ntfy server?")? {
            return Ok(Plan::Skip(
                "You did not say yes, so there is no push.".into(),
            ));
        }

        let usable = now.push().ok().flatten();
        let usable = usable.filter(|config| own_address(config).is_ok());
        let Some((part, config)) = ask_for_address(place, usable.as_ref(), now.push.as_ref())?
        else {
            return Ok(Plan::Skip("You gave no address.".into()));
        };
        // A token that was meant for another server is not offered, or this one would get it.
        let other_server = now.push.is_some() && !same_server(now.push.as_ref(), Some(&part));
        let kept = if other_server {
            None
        } else {
            state::peek_push_token(&place.folders.state).ok().flatten()
        };
        let Some((token, is_kept, untried)) = Self::ask_for_token(place, &config, kept)? else {
            return Ok(Plan::Skip("Nothing was changed.".into()));
        };

        let dir = &place.folders.state;
        let mut changes = Vec::new();
        if !is_kept {
            let thing = Thing::at(TOKEN, &state::push_token_path(dir));
            changes.push((thing, Value::not_kept()));
        }
        let after = in_record(Some(&part));
        let new_address = !in_record(now.push.as_ref()).is(&after);
        if new_address {
            changes.push((Thing::at(SERVER, &dir.join("config.json")), after));
        }
        if other_server {
            changes.reverse();
        }
        if changes.is_empty() {
            return Ok(Plan::Skip("Address and token stay as they are.".into()));
        }
        self.given = Some(Given {
            server: config.server,
            token,
            new_address,
            other_server,
            untried,
        });
        config::tell_what_stops(place)?;
        Ok(Plan::Changes(changes))
    }

    fn look(&mut self, place: &mut Place, thing: &Thing) -> Result<Value> {
        let dir = &place.folders.state;
        if name_of(thing)? == SERVER {
            return Ok(in_record(state::peek_config(dir)?.push.as_ref()));
        }
        Ok(if has_token(place)? {
            Value::not_kept()
        } else {
            Value::nothing()
        })
    }

    fn make(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        if name_of(&change.thing)? == TOKEN {
            return self.save_token(place);
        }
        let part = from_record(&change.after)?;
        if self.given()?.other_server {
            return self.change_server(place, part);
        }
        config::change(place, |config| config.push = part)
    }

    fn before_undo(&mut self, place: &mut Place, change: &Change) -> Result<Undo> {
        if name_of(&change.thing)? == TOKEN {
            if !change.before.is_nothing() {
                tell(
                    place,
                    "\nBefore this change there was another access token. It was not kept, so it can't come back.",
                )?;
            }
            if is_in_use(place)? {
                config::tell_what_stops(place)?;
            }
            return Ok(Undo::Clear(
                "Delete the access token for the ntfy server?".into(),
            ));
        }
        config::tell_what_stops(place)?;
        let has_token = has_token(place)?;
        let Ok(before) = from_record(&change.before) else {
            tell(
                place,
                "\nBefore the setup, the part `push` of config.json could not be used. It was not kept, so it can't \
                 come back.",
            )?;
            self.token_goes_too = has_token;
            // A run that was stopped can have left it without a line of its own in the record.
            return Ok(if has_token {
                Undo::Clear("Delete the address and the access token all the same?".into())
            } else {
                Undo::Remove
            });
        };
        let now = state::peek_config(&place.folders.state)?.push;
        self.token_goes_too =
            has_token && before.is_some() && !same_server(now.as_ref(), before.as_ref());
        if !self.token_goes_too {
            return Ok(Undo::Go);
        }
        tell(
            place,
            "\nThe access token that is there now is not for the server from before, which must not get it. So the \
             address can only come back without it. Push is off then, until the setup gets a token for that server.",
        )?;
        Ok(Undo::Ask(
            "Delete the access token and set the address back all the same?".into(),
        ))
    }

    fn undo(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        if name_of(&change.thing)? == SERVER {
            // Without the part if that could not be used.
            return self.bring_back(place, from_record(&change.before).unwrap_or(None));
        }
        let path = state::push_token_path(&place.folders.state);
        change_token(place, |place| place.remove_file(&path))
    }

    fn verify(&mut self, place: &mut Place) -> Result<()> {
        let given = self.given.as_ref().context("nothing was given")?;
        let dir = &place.folders.state;
        let server = state::peek_config(dir)?.push()?.map(|config| config.server);
        let token = state::peek_push_token(dir)?;
        ensure!(
            server.as_ref() == Some(&given.server) && token.as_ref() == Some(&given.token),
            "somebody else has changed the address or the token just now"
        );
        self.changed = true;
        Ok(())
    }

    fn done(&self) -> &'static str {
        if self.given.as_ref().is_some_and(|given| given.untried) {
            "Saved, but the server did not take a test message yet. `jack-pilot doctor` tries it again."
        } else {
            "Done and checked."
        }
    }

    fn brings_back(&self) -> Option<&'static str> {
        Some(
            "either somebody else did that, or a run of the setup that was stopped while it changed the server",
        )
    }

    /// Finds nothing. But this is what the person reads last, when the phone may be paired already.
    fn last_look(&mut self, place: &mut Place, undoing: bool) -> Result<LastLook> {
        if self.changed && !undoing {
            tell(
                place,
                "\nOnce the app is connected to this Mac, the menu on its home screen has \"Push\", with the \
                 steps on the phone.",
            )?;
        }
        Ok(LastLook::default())
    }
}

/// The part `push` as it will be in `config.json`, and what it says. `None` if the person gives no address.
/// `usable` is what is there now, if it can be used, and `now` how it is written.
fn ask_for_address(
    place: &mut Place,
    usable: Option<&PushConfig>,
    now: Option<&Json>,
) -> Result<Option<(Json, PushConfig)>> {
    tell(
        place,
        "The address has a scheme, a host and, if it is not the usual one, a port, for example \
         https://ntfy.example.internal:8443. With http it can only be a server on this Mac, as 127.0.0.1 or [::1], \
         and not as localhost.",
    )?;
    let or = match usable {
        Some(_) => "or Enter for the one that is there now",
        None => "or Enter to change nothing",
    };
    loop {
        let typed = place.ask_line(&format!("Address of your ntfy server, {or}:"))?;
        let typed = typed.unwrap_or_default();
        if typed.is_empty() {
            let both = now.cloned().zip(usable.cloned());
            return Ok(both);
        }
        let mut config = PushConfig {
            server: typed,
            ca_file: None,
            // Only a person writes this, by hand.
            plain_http: false,
        };
        config.server = match own_address(&config) {
            Ok(server) => server,
            Err(e) => {
                tell(place, &format!("This can't be used: {e:#}."))?;
                continue;
            }
        };
        let mut part = json!({ "server": config.server });
        // It is about who signs the owner's certificates, so it probably holds for the new address too.
        // Also if the rest can't be used, for example because the address was http.
        let ca_file = now.and_then(|part| part["ca_file"].as_str());
        let ca_file = ca_file.map(PathBuf::from).filter(|file| file.is_absolute());
        if let Some(file) = ca_file.filter(|_| config.server.starts_with("https:")) {
            part["ca_file"] = json!(file);
            config.ca_file = Some(file);
        }
        return Ok(Some((part, config)));
    }
}

fn name_of(thing: &Thing) -> Result<&'static str> {
    let name = [TOKEN, SERVER].into_iter().find(|name| *name == thing.name);
    name.with_context(|| format!("\"{}\" is not from this step", thing.name))
}

/// What the record says of the part `push`: its address, or the whole part as JSON if there is more in it, so that
/// an undo notices what somebody added. One that can't be used is not kept, because anything can be in it.
fn in_record(part: Option<&Json>) -> Value {
    let Some(part) = part else {
        return Value::nothing();
    };
    let usable = PushConfig::deserialize(part).ok();
    match usable.filter(|config| own_address(config).is_ok()) {
        None => Value::not_kept(),
        Some(config) if *part == json!({ "server": config.server }) => {
            Value::without_secret(config.server)
        }
        Some(_) => Value::without_secret(part.to_string()),
    }
}

/// The other way. An error if it was not kept.
fn from_record(value: &Value) -> Result<Option<Json>> {
    if value.is_nothing() {
        return Ok(None);
    }
    let text = value.as_text().context("the old settings were not kept")?;
    if text.starts_with('{') {
        let part = serde_json::from_str(text).ok();
        return Ok(Some(
            part.context("the record of the old settings is damaged")?,
        ));
    }
    Ok(Some(json!({ "server": text })))
}

/// Whether both parts `push` are for the same server. Not if one of them is missing or can't be used.
fn same_server(one: Option<&Json>, other: Option<&Json>) -> bool {
    let server = |part: Option<&Json>| own_address(&PushConfig::deserialize(part?).ok()?).ok();
    server(one).is_some_and(|one| Some(one) == server(other))
}

/// Also if it can't be used, for example a link that leads nowhere.
fn has_token(place: &Place) -> Result<bool> {
    match state::push_token_path(&place.folders.state).symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).context("cannot look at the file with the access token"),
    }
}

/// Whether a daemon that runs may use the token.
fn is_in_use(place: &Place) -> Result<bool> {
    Ok(state::peek_config(&place.folders.state)?.push.is_some())
}

/// A daemon reads the token only at its start, so one that may use it is stopped for the change and started again.
fn change_token(place: &mut Place, change: impl FnOnce(&mut Place) -> Result<()>) -> Result<()> {
    if !is_in_use(place)? {
        return change(place);
    }
    config::while_stopped(place, "the file with the access token", |place, _| {
        change(place)
    })
}
