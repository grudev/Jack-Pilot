use std::process::Command;

use super::{said, About, Check};
use crate::doctor::Setup;

pub(crate) fn sleep(setup: &Setup) -> Check {
    let about = About("sleep", "Sleep");
    let mut command = Command::new(&setup.pmset);
    command.args(["-g", "custom"]);
    let custom = said(command, setup.limit);
    match custom.as_deref().and_then(on_power) {
        Some(0) => about.ok("The Mac does not go to sleep by itself on power."),
        Some(minutes) => about.attention(
            format!(
                "On power the Mac sleeps after {minutes} min, and then no phone reaches it unless Jack is \
                 at work."
            ),
            "In System Settings, keep it from sleeping on power (needs administrator rights).",
        ),
        None => about.unknown("Look at the output of `pmset -g custom`."),
    }
}

/// The minutes of `sleep` in the part for power, 0 for never.
fn on_power(custom: &str) -> Option<u32> {
    let mut power = false;
    for line in custom.lines() {
        if !line.starts_with(' ') {
            power = line.trim_end() == "AC Power:";
            continue;
        }
        let mut words = line.split_whitespace();
        if power && words.next() == Some("sleep") {
            return words.next()?.parse().ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_value_on_power_counts() {
        let both = "Battery Power:\n Sleep On Power Button 1\n sleep  1\nAC Power:\n disksleep 10\n sleep  0\n";
        assert_eq!(on_power(both), Some(0));
        assert_eq!(
            on_power("AC Power:\n sleep\t15 (sleep prevented)\n"),
            Some(15)
        );
        assert_eq!(on_power("Battery Power:\n sleep 1\n"), None);
        assert_eq!(on_power(""), None);
    }
}
