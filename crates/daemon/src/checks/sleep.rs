use std::path::Path;
use std::process::Command;

use super::{said, About, Check};
use crate::doctor::Setup;

/// The parts of what [`sleep_command`] prints.
pub(crate) const ON_POWER: &str = "AC Power:";
pub(crate) const ON_BATTERY: &str = "Battery Power:";

pub(crate) fn sleep(setup: &Setup) -> Check {
    let about = About("sleep", "Sleep");
    let custom = said(sleep_command(&setup.pmset), setup.limit);
    let minutes = custom.and_then(|custom| minutes_until_sleep(&custom, ON_POWER));
    match minutes {
        Some(0) => about.ok("The Mac does not go to sleep by itself on power."),
        Some(minutes) => about.attention(
            format!(
                "On power the Mac sleeps after {minutes} min, and then no phone reaches it unless Jack is \
                 at work."
            ),
            "Run `jack-pilot setup` and say that you need to reach this Mac when you are away. It can keep \
             the Mac from sleeping on power (needs administrator rights).",
        ),
        None => about.unknown("Look at the output of `pmset -g custom`."),
    }
}

/// Only reads.
pub(crate) fn sleep_command(pmset: &Path) -> Command {
    let mut command = Command::new(pmset);
    command.args(["-g", "custom"]);
    command
}

/// The minutes of `sleep` in this part, 0 for never.
pub(crate) fn minutes_until_sleep(custom: &str, part: &str) -> Option<u32> {
    let mut here = false;
    for line in custom.lines() {
        if !line.starts_with(' ') {
            here = line.trim_end() == part;
            continue;
        }
        let mut words = line.split_whitespace();
        if here && words.next() == Some("sleep") {
            return words.next()?.parse().ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on_power(custom: &str) -> Option<u32> {
        minutes_until_sleep(custom, ON_POWER)
    }

    #[test]
    fn only_the_value_on_power_counts() {
        let both = "Battery Power:\n Sleep On Power Button 1\n sleep  1\nAC Power:\n disksleep 10\n sleep  0\n";
        assert_eq!(on_power(both), Some(0));
        assert_eq!(minutes_until_sleep(both, ON_BATTERY), Some(1));
        assert_eq!(
            on_power("AC Power:\n sleep\t15 (sleep prevented)\n"),
            Some(15)
        );
        assert_eq!(on_power("Battery Power:\n sleep 1\n"), None);
        assert_eq!(on_power(""), None);
    }
}
