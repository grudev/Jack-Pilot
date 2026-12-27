//! What sshd says about its settings, and what somebody else has set.
//!
//! sshd is only asked, in its two test modes. They need no administrator if they get a host key, so there is
//! one that is made for this and thrown away. It opens nothing.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, ensure, Context, Result};

use super::files::{exists, folder, read, scratch};
use super::rules::{Rules, OUTSIDE};
use super::{FILE, LIMIT};
use crate::admin::printable;
use crate::setup::Place;

/// The file of macOS in the folder of sshd.
const APPLES: &str = "100-macos.conf";
/// Everybody in this group may use SSH. Without it, every account may.
const GROUP: &str = "com.apple.access_ssh";
/// From here on, accounts are of people.
const FIRST_PERSON: u32 = 500;

/// One setting per line, as `sshd -T` prints them.
pub struct Settings(Vec<(String, String)>);

impl Settings {
    /// In order. The name in small letters.
    pub fn all(&self, name: &str) -> Vec<&str> {
        let lines = self.0.iter().filter(|(n, _)| n == name);
        lines.map(|(_, value)| value.as_str()).collect()
    }
}

/// A settings file that sshd can be asked about.
pub struct Sshd {
    config: PathBuf,
    host_key: PathBuf,
}

impl Sshd {
    /// With the settings that count on this Mac.
    pub fn real(place: &mut Place) -> Result<Self> {
        let config = place.folders.sshd_config.clone();
        Self::with(place, config)
    }

    /// As it would be with this text in our file: a copy of everything, in the wizard's own folder.
    pub fn rehearsal(place: &mut Place, text: &str) -> Result<Self> {
        let copy = folder(place)?.join("sshd_config.d");
        place.remove_own_folder(&copy)?;
        std::fs::create_dir(&copy).with_context(|| format!("cannot create {}", copy.display()))?;
        for path in listed(place)? {
            let name = path
                .file_name()
                .context("a file without a name")?
                .to_owned();
            if name != FILE {
                let bytes = read(&path)?.context("a file of sshd has just disappeared")?;
                scratch(&copy.join(name), &bytes)?;
            }
        }
        scratch(&copy.join(FILE), text.as_bytes())?;

        let main = place.folders.sshd_config.clone();
        let include = words(&include(place));
        let mut lines = String::new();
        for line in lines_of(&main)? {
            if words(&line) == include {
                lines += &format!("Include \"{}/*\"\n", copy.display());
            } else {
                lines += &format!("{line}\n");
            }
        }
        let config = folder(place)?.join("sshd_config");
        scratch(&config, lines.as_bytes())?;
        Self::with(place, config)
    }

    /// Only with what macOS sets by itself.
    fn as_shipped(place: &mut Place) -> Result<Self> {
        let config = folder(place)?.join("sshd_config.shipped");
        scratch(&config, SHIPPED.join("\n").as_bytes())?;
        Self::with(place, config)
    }

    fn with(place: &mut Place, config: PathBuf) -> Result<Self> {
        let host_key = folder(place)?.join("throwaway_key");
        if !exists(&host_key)? {
            let mut command = Command::new(&place.programs.ssh_keygen);
            command.args(["-q", "-t", "ed25519", "-N", "", "-C", "", "-f"]);
            let out = place.run(
                {
                    command.arg(&host_key);
                    command
                },
                LIMIT,
            )?;
            ensure!(out.status.success(), "ssh-keygen failed ({})", out.status);
        }
        Ok(Self { config, host_key })
    }

    fn ask(&self, place: &mut Place, args: &[&str]) -> Result<String> {
        let mut command = Command::new(&place.programs.sshd);
        command
            .args(args)
            .arg("-f")
            .arg(&self.config)
            .arg("-h")
            .arg(&self.host_key);
        let out = place.run(command, LIMIT)?;
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr);
            let said: Vec<_> = said.lines().take(5).map(printable).collect();
            bail!("sshd refuses the settings: {}", said.join("; "));
        }
        String::from_utf8(out.stdout).context("sshd says something that is not text")
    }

    /// Whether sshd takes the file: `sshd -t`.
    pub fn test(&self, place: &mut Place) -> Result<()> {
        self.ask(place, &["-t"]).map(drop)
    }

    /// The settings that count for a login of this account from this address: `sshd -T -C`.
    pub fn settings(&self, place: &mut Place, user: &str, addr: Ipv4Addr) -> Result<Settings> {
        let who = format!("user={user},host={addr},addr={addr}");
        let said = self.ask(place, &["-T", "-C", &who])?;
        let line = |line: &str| {
            let (name, value) = line.split_once(' ').unwrap_or((line, ""));
            (name.to_ascii_lowercase(), value.trim().to_string())
        };
        Ok(Settings(said.lines().map(line).collect()))
    }

    /// Whether the settings are what the rules mean, for an address in each range and for one outside: no
    /// other file and no `Match` changes them.
    ///
    /// This doesn't show that sshd refuses a login. It prints the same for all of these addresses, because the
    /// list of who may log in is applied later. What the ranges hold is checked by [`Rules::hold`] alone.
    pub fn obeys(&self, place: &mut Place, rules: &Rules) -> Result<()> {
        ensure!(
            !rules.hold(OUTSIDE.into()),
            "the ranges hold an address that is not private"
        );
        for addr in rules.samples().into_iter().chain([OUTSIDE]) {
            let settings = self.settings(place, rules.user(), addr)?;
            // The last three are off by default. Who logs in then can only have used a key.
            for (name, wanted) in [
                ("passwordauthentication", "no"),
                ("kbdinteractiveauthentication", "no"),
                ("pubkeyauthentication", "yes"),
                ("hostbasedauthentication", "no"),
                ("gssapiauthentication", "no"),
                ("kerberosauthentication", "no"),
            ] {
                let value = settings.all(name);
                // A version that was built without one of them doesn't name it.
                let fine = value == [wanted]
                    || (value.is_empty() && wanted == "no" && !name.starts_with(['p', 'k']));
                ensure!(
                    fine,
                    "sshd has {name} {} for a login from {addr}",
                    printable(&value.join(" "))
                );
            }
            let mut allowed = settings.all("allowusers");
            allowed.sort_unstable();
            let mut wanted = rules.allowed();
            wanted.sort_unstable();
            ensure!(
                allowed == wanted,
                "sshd has other AllowUsers for a login from {addr}"
            );
        }
        Ok(())
    }
}

/// What macOS has in its two files. Older versions have all of it in the first one.
const SHIPPED: [&str; 4] = [
    "AuthorizedKeysFile .ssh/authorized_keys",
    "UsePAM yes",
    "AcceptEnv LANG LC_*",
    "Subsystem sftp /usr/libexec/sftp-server",
];

fn include(place: &Place) -> String {
    format!("Include {}/*", place.folders.sshd_config_d.display())
}

/// A line without what makes no difference to sshd. Empty for a comment.
fn words(line: &str) -> Vec<String> {
    if line.trim_start().starts_with('#') {
        return Vec::new();
    }
    let mut words: Vec<_> = line.split_whitespace().map(String::from).collect();
    if let Some(first) = words.first_mut() {
        first.make_ascii_lowercase();
    }
    words
}

fn lines_of(path: &Path) -> Result<Vec<String>> {
    let bytes = read(path)?.with_context(|| format!("{} is missing", path.display()))?;
    let text = String::from_utf8(bytes);
    let text = text.with_context(|| format!("{} is not text", path.display()))?;
    Ok(text.lines().map(String::from).collect())
}

/// Everything in the folder of sshd, in order.
fn listed(place: &Place) -> Result<Vec<PathBuf>> {
    let folder = &place.folders.sshd_config_d;
    let read = || format!("cannot list {}", folder.display());
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(folder).with_context(read)? {
        paths.push(entry.with_context(read)?.path());
    }
    paths.sort_unstable();
    Ok(paths)
}

/// The SSH rules that are neither from macOS nor from this setup, each as a line for a person. With one of
/// them, the setup must not touch SSH.
pub fn custom_rules(place: &mut Place, user: &str) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let mut files = vec![place.folders.sshd_config.clone()];
    let mut ours = false;
    for path in listed(place)? {
        let name = path.display().to_string();
        if !path.symlink_metadata()?.is_file() {
            found.push(format!("{name} is not a regular file"));
        } else if path.ends_with(FILE) {
            ours = true;
            let rules =
                read(&path)?.and_then(|bytes| Rules::parse(&String::from_utf8(bytes).ok()?));
            match rules {
                Some(rules) if rules.user() == user => {}
                Some(rules) => found.push(format!("{name} is for the account {}", rules.user())),
                None => found.push(format!("{name} is not as the setup would write it")),
            }
        } else if path.ends_with(APPLES) {
            files.push(path);
        } else {
            found.push(format!("{name} is not from macOS"));
        }
    }

    // What sshd reads first counts, so our file has to come before everything else.
    let include = words(&include(place));
    let mut first = None;
    for path in &files {
        for (at, line) in lines_of(path)?.iter().enumerate() {
            let words = words(line);
            if words.is_empty() {
                continue;
            }
            first.get_or_insert(words.clone());
            let main = *path == place.folders.sshd_config;
            let known = SHIPPED.iter().any(|shipped| self::words(shipped) == words);
            if !known && !(main && words == include) {
                found.push(format!("{} line {}: {line}", path.display(), at + 1));
            }
        }
    }
    if first != Some(include) {
        found.push(format!(
            "{} does not begin with the line that reads the folder {}",
            place.folders.sshd_config.display(),
            place.folders.sshd_config_d.display()
        ));
    }
    if !found.is_empty() {
        return Ok(found);
    }

    // The lines are fine. So this only finds what they don't show, such as a line that is gone.
    let real = Sshd::real(place)?.settings(place, user, OUTSIDE)?;
    let shipped = Sshd::as_shipped(place)?.settings(place, user, OUTSIDE)?;
    let own = [
        "passwordauthentication",
        "kbdinteractiveauthentication",
        "allowusers",
    ];
    let others = |settings: Settings| {
        let lines = settings.0.into_iter();
        let mut lines: Vec<_> = lines
            .filter(|(name, _)| !ours || !own.contains(&name.as_str()))
            .collect();
        lines.sort_unstable();
        lines
    };
    let (real, shipped) = (others(real), others(shipped));
    let differs = real.iter().filter(|line| !shipped.contains(line));
    let differs = differs.chain(shipped.iter().filter(|line| !real.contains(line)));
    let mut names: Vec<_> = differs.map(|(name, _)| name.clone()).collect();
    names.dedup();
    if !names.is_empty() {
        found.push(format!(
            "sshd has other values than macOS sets for: {}",
            names.join(", ")
        ));
    }
    Ok(found)
}

/// The other accounts that may use SSH now, or why this one may not. The setup would lock them out.
pub fn other_accounts(place: &mut Place, user: &str) -> Result<Vec<String>> {
    let groups = dscl(place, &["-list", "/Groups"])?;
    let limited = groups.lines().any(|line| line.trim() == GROUP);
    let shells = dscl(place, &["-list", "/Users", "UserShell"])?;
    let mut found = Vec::new();
    let mut known = false;
    for line in dscl(place, &["-list", "/Users", "UniqueID"])?.lines() {
        let Some((name, uid)) = line.rsplit_once(char::is_whitespace) else {
            bail!("macOS lists the accounts in a way that the setup does not know");
        };
        let name = name.trim();
        let uid: i64 = uid.parse().context("the number of an account")?;
        if uid < i64::from(FIRST_PERSON) {
            continue;
        }
        let shell = shells.lines().find_map(|line| {
            let (other, shell) = line.split_once(char::is_whitespace)?;
            (other == name).then(|| shell.trim())
        });
        if name != user && matches!(shell, Some("/usr/bin/false" | "/sbin/nologin")) {
            continue;
        }
        let may = !limited || is_member(place, name)?;
        if name == user {
            known = true;
            if !may {
                found.push(format!("Your own account {user} may not use SSH"));
            }
        } else if may {
            found.push(format!("The account {name} may use SSH too"));
        }
    }
    ensure!(
        known,
        "macOS does not list the account {user}, so it is not known who may use SSH"
    );
    Ok(found)
}

fn dscl(place: &mut Place, args: &[&str]) -> Result<String> {
    let mut command = Command::new(&place.programs.dscl);
    command.arg(".").args(args);
    let out = place.run(command, LIMIT)?;
    ensure!(
        out.status.success(),
        "macOS does not list its accounts ({})",
        out.status
    );
    String::from_utf8(out.stdout).context("macOS lists accounts that are not text")
}

/// Also through a group in the group.
fn is_member(place: &mut Place, name: &str) -> Result<bool> {
    let mut command = Command::new(&place.programs.dsmemberutil);
    command.args(["checkmembership", "-U", name, "-G", GROUP]);
    let out = place.run(command, LIMIT)?;
    let said = String::from_utf8_lossy(&out.stdout);
    // Its exit code is the same for both.
    match said.trim() {
        "user is a member of the group" if out.status.success() => Ok(true),
        "user is not a member of the group" if out.status.success() => Ok(false),
        _ => bail!("macOS does not say whether {} may use SSH", printable(name)),
    }
}
