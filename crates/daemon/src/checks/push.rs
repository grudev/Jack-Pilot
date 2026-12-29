//! The push server. This is the one check that sends something: a message to a random topic on the owner's own
//! server, with nothing about a device or a session in it. No text here has the token, a topic or an address.

use std::path::Path;
use std::time::Duration;

use super::{About, Check};
use crate::push::{is_token, own_address, try_out, Tried};
use crate::state::{peek_push_token, Config};

const ABOUT: About = About("push", "Push");
const SETUP: &str = "Run `jack-pilot setup`, which asks for address and token and tries them.";

pub(crate) fn push(config: Option<&Config>, state: &Path, limit: Duration) -> Check {
    let Some(config) = config else {
        return ABOUT.no_config(state);
    };
    let by_hand = "Correct the part `push` in config.json, or run `jack-pilot setup`.";
    let config = match config.push() {
        Ok(Some(config)) => config,
        Ok(None) => {
            return ABOUT.not_needed(
                "No push server is set up, so a phone hears of events only while it is connected.",
            );
        }
        Err(e) => return ABOUT.attention(format!("Push is off: {e:#}."), by_hand),
    };
    if let Err(e) = own_address(&config) {
        return ABOUT.attention(format!("Push is off: {e:#}."), by_hand);
    }
    let token = match peek_push_token(state) {
        Ok(Some(token)) => token,
        Ok(None) => {
            return ABOUT.attention(
                "Push is off: there is no file push-token with the access token for the ntfy server.",
                SETUP,
            );
        }
        // The error has the path.
        Err(_) => {
            return ABOUT.attention(
                "Push is off: push-token is not a file of yours that only you can use.",
                "Make push-token a file of your own, not a link, with `chmod 600`.",
            );
        }
    };
    if !is_token(&token) {
        return ABOUT.attention(
            "Push is off: what is in the file push-token can't be an access token.",
            SETUP,
        );
    }
    match try_out(&config, &token, limit) {
        Ok(Tried::Good) => ABOUT.ok(
            "The ntfy server took a message to a random topic, which tries only the server and the token, and \
             not a phone.",
        ),
        Ok(Tried::Refused) => ABOUT.attention(
            "The ntfy server does not take the access token.",
            "Let the token write to topics that begin with `up`, or run `jack-pilot setup` to give another one.",
        ),
        Ok(Tried::Trouble(why)) => ABOUT.attention(
            format!("The ntfy server did not take a test message: {why}."),
            "See whether the server runs and this Mac reaches it, or run `jack-pilot setup` to give another \
             address.",
        ),
        // Without the error, which has the path of the file.
        Err(_) if config.ca_file.is_some() => ABOUT.attention(
            "Push is off: the `ca_file` in the part `push` of config.json can't be used.",
            "Let it name a PEM file with the authority that signed the certificate of the ntfy server.",
        ),
        Err(_) => ABOUT.unknown("See why push is off in daemon.log in the state folder."),
    }
}
