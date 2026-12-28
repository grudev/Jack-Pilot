//! The way back: a job of launchd that belongs to root and brings the old state of SSH back after 5 minutes,
//! unless somebody confirms the change.
//!
//! It doesn't need the wizard, its window or the program `jack-pilot`, and it is there again after a restart.
//! See `way-back.sh` for what it does. That script is the same for everybody. What is different, the time and the
//! old file, lies beside it.

use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};

use super::files::{exists, put, read, sync, Rights};
use super::LIMIT;
use crate::setup::place::shown;
use crate::setup::{tell, Folders, Place};

const LABEL: &str = "dev.jackpilot.ssh-way-back";
const SCRIPT: &str = include_str!("way-back.sh");

/// How long the script waits, for the texts.
pub const MINUTES: u64 = 5;
/// The same as in the script. It is a little less than what a person is told.
const SECONDS: u64 = 285;
/// Entering a password for each command can take long. With less than this left, the change isn't made.
const ENOUGH: u64 = 4 * 60;
/// The same after the change: somebody still has to log in and confirm.
const ENOUGH_TO_CONFIRM: u64 = 2 * 60;
/// How long launchd may take to run the job for the first time, or to forget it.
const PATIENCE: u32 = 20;
/// With which `launchctl print` says that it does not know the label.
const UNKNOWN: i32 = 113;

const SECOND: Duration = Duration::from_secs(1);

struct Files {
    folder: PathBuf,
    plist: PathBuf,
    script: PathBuf,
    /// What was there before, with its owner and rights. None if there was nothing.
    old: PathBuf,
    /// When the time began.
    since: PathBuf,
    /// The script leaves this when it has run and found that there is time left.
    ran: PathBuf,
    /// Only while the script works.
    new: PathBuf,
    /// What the change puts in place, until then. When the time is up, the script removes it first.
    next: PathBuf,
}

/// What the change replaces, and with what.
#[derive(Clone, Copy)]
pub struct Swap<'a> {
    /// The owner and rights of the file that was there before, if there was one.
    pub had: Option<Rights>,
    pub old: Option<&'a [u8]>,
    pub new: &'a [u8],
}

impl Files {
    fn of(folders: &Folders) -> Self {
        let own = |end: &str| folders.ssh_own.join(format!("ssh-way-back.{end}"));
        Self {
            folder: folders.ssh_own.clone(),
            plist: folders.daemons.join(format!("{LABEL}.plist")),
            script: own("sh"),
            old: own("old"),
            since: own("since"),
            ran: own("ran"),
            new: own("new"),
            next: own("next"),
        }
    }

    /// In an order in which a stop leaves nothing that could run without what it needs.
    fn all(&self) -> [&PathBuf; 7] {
        let Self {
            plist,
            script,
            old,
            since,
            ran,
            new,
            next,
            ..
        } = self;
        [next, plist, script, old, since, ran, new]
    }

    fn plist_text(&self, folders: &Folders, launchctl: &Path) -> Result<String> {
        let words = [
            &self.script,
            &self.folder,
            &folders.sshd_config_d.join(super::FILE),
            &self.plist,
        ];
        let mut args = String::new();
        for word in words.into_iter().map(PathBuf::as_path).chain([launchctl]) {
            let word = word.to_str().context("a path of the system is not text")?;
            args += &format!("\t\t<string>{}</string>\n", xml(word));
        }
        // `StartInterval` alone would begin only after the first interval.
        Ok(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
             \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n\
             \t<key>Label</key>\n\t<string>{LABEL}</string>\n\
             \t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/bin/sh</string>\n{args}\t</array>\n\
             \t<key>RunAtLoad</key>\n\t<true/>\n\
             \t<key>StartInterval</key>\n\t<integer>10</integer>\n\
             </dict>\n</plist>\n"
        ))
    }
}

fn xml(text: &str) -> String {
    let text = text.replace('&', "&amp;");
    text.replace('<', "&lt;").replace('>', "&gt;")
}

/// Whether a way back is installed or launchd knows it. It may not be complete.
pub fn is_there(place: &mut Place) -> Result<bool> {
    Ok(is_installed(place)? || is_loaded(place)?)
}

/// As [`is_there`], but without asking launchd: for a look every second.
pub fn is_installed(place: &Place) -> Result<bool> {
    let files = Files::of(&place.folders);
    Ok(exists(&files.plist)? || exists(&files.script)?)
}

/// What the way back would put in place: the old file, or `None` for no file.
pub fn old(place: &Place) -> Result<Option<Vec<u8>>> {
    read(&Files::of(&place.folders).old)
}

/// Whether the change of this way back is still to come.
pub fn is_before_the_change(place: &Place) -> Result<bool> {
    exists(&Files::of(&place.folders).next)
}

/// Whether launchd still has something to run: then a way back whose change never came removes itself. Its script
/// alone does nothing.
pub fn removes_itself(place: &Place) -> Result<bool> {
    let files = Files::of(&place.folders);
    Ok(exists(&files.plist)? && exists(&files.script)?)
}

/// Whether this Mac tells the time that the way back needs. Without it, the script would take each change back at
/// once.
pub fn has_clock(place: &mut Place) -> Result<bool> {
    Ok(ask_time(place)?.is_some())
}

/// When its time began. No two ways back have the same line here.
pub fn since(place: &Place) -> Result<Option<Vec<u8>>> {
    read(&Files::of(&place.folders).since)
}

/// Puts the way back in place, starts it and waits until it has run once. After an error nothing may be changed.
pub fn set_up(place: &mut Place, swap: Swap) -> Result<()> {
    let files = Files::of(&place.folders);
    let conf = place.folders.sshd_config_d.join(super::FILE);
    let install = place.programs.install.clone();
    let launchctl = place.programs.launchctl.clone();

    let root = ["-d", "-o", "root", "-g", "wheel", "-m", "755"].map(PathBuf::from);
    place.sudo(
        &install,
        &[&root[..], std::slice::from_ref(&files.folder)].concat(),
    )?;
    if let Some(had) = swap.had {
        // From the file itself, and with its times: the copy is what comes back.
        let args = had.install_args().into_iter().chain(["-p".into()]);
        let args: Vec<PathBuf> = args
            .map(PathBuf::from)
            .chain([conf.clone(), files.old.clone()])
            .collect();
        place.sudo(&install, &args)?;
    }
    let plist = files.plist_text(&place.folders, &launchctl)?;
    put(place, SCRIPT.as_bytes(), &files.script, Rights::ROOT)?;
    put(place, plist.as_bytes(), &files.plist, Rights::ROOT)?;
    // As late as possible: the time runs from here.
    let since = now(place)?.line();
    put(place, since.as_bytes(), &files.since, Rights::ROOT)?;

    // Before anything of it runs.
    check_files(place, &files, &plist, &since, swap, false)?;
    // Or a power cut could leave the change and take its way back.
    for path in files.all() {
        if exists(path)? {
            sync(path)?;
        }
    }
    sync(&files.folder)?;
    sync(&place.folders.daemons)?;
    place.point("the way back is on the disk");

    let domain = PathBuf::from("system");
    place.sudo(
        &launchctl,
        &["bootstrap".into(), domain, files.plist.clone()],
    )?;
    // This shows more than a look at launchd could: that it runs the script as it should, that the script can
    // tell the time, and that it finds the folder of sshd.
    for _ in 0..PATIENCE {
        if read(&files.ran)?.as_deref() == Some(since.as_bytes()) {
            // Not earlier: a command that an ended setup left behind can move this file as soon as it is there,
            // and then the way back has to run already.
            put(place, swap.new, &files.next, Rights::ROOT)?;
            sync(&files.next)?;
            sync(&files.folder)?;
            return check(place, swap);
        }
        place.wait(SECOND);
    }
    bail!("macOS does not run the way back, so nothing was changed")
}

/// Whether everything of it is in place, launchd has it, and there is enough time left. Asked again right before
/// the change.
pub fn check(place: &mut Place, swap: Swap) -> Result<()> {
    ensure!(
        left(place, swap, true)? >= ENOUGH,
        "this took too long, so nothing was changed: too little of the {MINUTES} minutes is left. Run the setup \
         again when the way back has removed itself, in a few minutes"
    );
    Ok(())
}

/// After this, the command of a change that an ended setup left behind can only fail: the file that it would move is
/// gone. So only now does a look at our file say what stays.
pub fn disarm(place: &mut Place) -> Result<()> {
    let next = Files::of(&place.folders).next;
    if exists(&next)? {
        tell(
            place,
            "First the file goes that the change would put in place:",
        )?;
        let rm = place.programs.rm.clone();
        place.sudo(&rm, &["-f".into(), next.clone()])?;
    }
    ensure!(!exists(&next)?, "{} is still there", next.display());
    Ok(())
}

/// The change itself, in one step. It moves a file of the way back, and the way back removes that file before it
/// restores anything. So this can't come after it, however long `sudo` waits for the password.
pub fn change(place: &mut Place, swap: Swap) -> Result<()> {
    let files = Files::of(&place.folders);
    let conf = place.folders.sshd_config_d.join(super::FILE);
    let mv = place.programs.mv.clone();
    let moved = place.sudo(&mv, &["-f".into(), files.next.clone(), conf.clone()]);
    let is_new = read(&conf)?.as_deref() == Some(swap.new);
    if moved.is_err() && !is_new && !exists(&files.next)? {
        bail!("the time was up before the command of the change ran. Run the setup again");
    }
    moved?;
    ensure!(is_new, "{} is not what the setup wrote", conf.display());
    Ok(())
}

/// As [`check`], but after the change: the time can have ended meanwhile, or somebody took the way back out.
pub fn check_after_the_change(place: &mut Place, swap: Swap) -> Result<()> {
    let left = left(place, swap, false).context("the way back is not there as it should be")?;
    ensure!(
        left >= ENOUGH_TO_CONFIRM,
        "this took too long: too little of the {MINUTES} minutes is left for the confirmation. Run the setup again"
    );
    Ok(())
}

/// The seconds that are left, if everything else of the way back is right.
fn left(place: &mut Place, swap: Swap, before: bool) -> Result<u64> {
    let files = Files::of(&place.folders);
    let plist = files.plist_text(&place.folders, &place.programs.launchctl)?;
    let since = read(&files.since)?.context("the time of the way back is missing")?;
    let since = String::from_utf8(since).context("the time of the way back")?;
    check_files(place, &files, &plist, &since, swap, before)?;
    ensure!(is_loaded(place)?, "launchd does not have the way back");
    let gone = now(place)?.since(&since);
    let gone = gone.context("the time of the way back can't be read")?;
    Ok(SECONDS.saturating_sub(gone))
}

/// `staged` is whether the file that the change moves has to be there. Otherwise it must not be.
fn check_files(
    place: &Place,
    files: &Files,
    plist: &str,
    since: &str,
    swap: Swap,
    staged: bool,
) -> Result<()> {
    // Root, on a real Mac.
    let sshd = std::fs::metadata(&place.folders.sshd_config_d)?;
    let owner = sshd.uid();
    let ours = Rights::ROOT.mode;
    for (path, bytes, mode) in [
        (&files.script, Some(SCRIPT.as_bytes()), ours),
        (&files.plist, Some(plist.as_bytes()), ours),
        (&files.since, Some(since.as_bytes()), ours),
        (&files.old, swap.old, swap.had.map_or(0, |had| had.mode)),
        (&files.next, staged.then_some(swap.new), ours),
    ] {
        let name = path.display();
        ensure!(
            read(path)?.as_deref() == bytes,
            "{name} is not as it should be"
        );
        if bytes.is_none() {
            continue;
        }
        let meta = std::fs::symlink_metadata(path)?;
        let fine = meta.is_file() && meta.permissions().mode() & 0o7777 == mode;
        // The old file keeps its own owner.
        let fine = fine && (path == &files.old || meta.uid() == owner);
        ensure!(fine, "{name} has the wrong owner or rights");
    }
    let meta = std::fs::symlink_metadata(&files.folder)?;
    ensure!(
        meta.is_dir() && meta.uid() == owner && meta.permissions().mode() & 0o022 == 0,
        "{} can be changed by others",
        files.folder.display()
    );
    // Or `mv` would copy, which is more than one step.
    ensure!(
        meta.dev() == sshd.dev(),
        "{} is on another volume than the settings of SSH",
        files.folder.display()
    );
    Ok(())
}

/// Ends the way back and removes everything of it, also what is left of one that was stopped halfway. Nothing
/// of it runs any more when this returns.
///
/// If our file has to have the old state after this, [`disarm`] comes first and then a look at it.
///
/// First it ends, and then it goes. A stop in between leaves files that start it again at the next start of
/// the Mac, and it brings the old state back then.
pub fn take_out(place: &mut Place) -> Result<()> {
    let files = Files::of(&place.folders);
    if is_loaded(place)? {
        let launchctl = place.programs.launchctl.clone();
        let ended = place.sudo(
            &launchctl,
            &["bootout".to_string(), format!("system/{LABEL}")],
        );
        // It may just have ended by itself. launchd can also need a moment.
        let mut left = PATIENCE;
        while is_loaded(place)? {
            if left == 0 || ended.is_err() {
                ended?;
                bail!("launchd does not let go of the way back");
            }
            left -= 1;
            place.wait(SECOND);
        }
    }
    let mut there = Vec::new();
    for path in files.all() {
        if exists(path)? {
            there.push(path.clone());
        }
    }
    let mut only_ours = false;
    match std::fs::read_dir(&files.folder) {
        Ok(entries) => {
            only_ours = true;
            for entry in entries {
                only_ours &= there.contains(&entry?.path());
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("cannot list {}", files.folder.display())),
    }
    if only_ours {
        there.push(files.folder.clone());
    }
    if there.is_empty() {
        return Ok(());
    }
    // `-d` also takes an empty folder, and only that.
    let args = [PathBuf::from("-d"), "-f".into()].into_iter().chain(there);
    let rm = place.programs.rm.clone();
    place.sudo(&rm, &args.collect::<Vec<_>>())?;
    ensure!(!is_installed(place)?, "the way back is still there");
    Ok(())
}

/// Tells the person which files of a way back are there after an undo, and how to delete them. Returns what to call
/// them, or nothing if there are none.
///
/// Each way back has the same names. So a command that somebody keeps for later could take the next one away while
/// its change waits. It is only shown if nothing can wait now, and nothing here runs it.
pub fn name_what_is_left(place: &mut Place, conf: PathBuf) -> Result<Vec<String>> {
    let files = Files::of(&place.folders);
    let mut there = Vec::new();
    for path in files.all() {
        if exists(path)? {
            there.push(path.clone());
        }
    }
    // With something else in it, it isn't only ours.
    let only_ours = std::fs::read_dir(&files.folder).map(|mut entries| {
        entries.all(|entry| entry.is_ok_and(|entry| there.contains(&entry.path())))
    });
    if exists(&files.folder)? && only_ours.unwrap_or(true) {
        there.push(files.folder.clone());
    }
    if there.is_empty() {
        return Ok(Vec::new());
    }

    let loaded = is_loaded(place);
    if matches!(loaded, Ok(true)) {
        tell(
            place,
            "\nThe way back of SSH is still there, and it removes itself when macOS runs it.",
        )?;
        return Ok(vec!["way back of SSH, which removes itself".into()]);
    }
    tell(
        place,
        "\nThese files are left of a way back of SSH, and only an administrator can delete them:",
    )?;
    for path in &there {
        place.say(&format!("  {}", path.display()))?;
    }
    let left = Ok(vec!["files of the way back of SSH".into()]);
    if let Err(e) = loaded {
        tell(
            place,
            &format!("The setup shows no command for that, because a change to SSH may still wait: {e:#}."),
        )?;
        return left;
    }
    let goes_by_itself = removes_itself(place)?;
    // Without these two, nothing can wait. And then there may be no old file to compare with.
    let is_old = read(&conf).and_then(|now| Ok(now == old(place)?));
    if is_installed(place)? && !is_old.is_ok_and(|is_old| is_old) {
        let what = if goes_by_itself {
            "A restart of the Mac brings the old one back and removes these files."
        } else {
            "Look at that file first."
        };
        tell(
            place,
            &format!(
                "The setup shows no command for that, because {} is not known to be the one from before the \
                 change. {what}",
                conf.display()
            ),
        )?;
        return left;
    }
    tell(
        place,
        "Run this now, and not after another start of the setup: the files of a new way back have the same names, \
         and without them a change to SSH would stay that nobody confirmed.",
    )?;
    let words = ["-d", "-f"].map(PathBuf::from).into_iter();
    let words = words.chain(files.all().map(Clone::clone));
    let words: Vec<_> = words.chain([files.folder.clone()]).collect();
    let command = place.as_administrator(&place.programs.rm, &words);
    place.say(&format!("  {}", shown(&command)))?;
    if goes_by_itself {
        tell(
            place,
            "Or restart the Mac: then macOS runs the way back, and it removes itself.",
        )?;
    }
    left
}

fn is_loaded(place: &mut Place) -> Result<bool> {
    let mut command = Command::new(&place.programs.launchctl);
    command.args(["print", &format!("system/{LABEL}")]);
    let out = place.run(command, LIMIT)?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(UNKNOWN) => Ok(false),
        _ => bail!(
            "launchd does not say whether it has the way back ({})",
            out.status
        ),
    }
}

/// A moment by a clock that goes on while the Mac sleeps and that nobody can set.
struct Moment {
    /// Another one after each restart.
    boot: String,
    second: u64,
}

impl Moment {
    /// As the script reads it.
    fn line(&self) -> String {
        format!("{} {}\n", self.boot, self.second)
    }

    /// The seconds since that line. `None` if it is of another run of the system or makes no sense.
    fn since(&self, line: &str) -> Option<u64> {
        let (boot, second) = line.strip_suffix('\n')?.split_once(' ')?;
        let second = second.parse().ok()?;
        (boot == self.boot).then(|| self.second.checked_sub(second))?
    }
}

fn now(place: &mut Place) -> Result<Moment> {
    ask_time(place)?.context("this Mac does not tell the time that the way back needs")
}

/// `None` if the answer can't be read. An error if there is none, because `sysctl` can't be started or hangs.
fn ask_time(place: &mut Place) -> Result<Option<Moment>> {
    let mut command = Command::new(&place.programs.sysctl);
    command.args(["-n", "kern.bootsessionuuid", "kern.monotonicclock"]);
    let out = place.run(command, LIMIT)?;
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = said.lines();
    Ok(match (lines.next(), lines.next(), lines.next()) {
        (Some(boot), Some(second), None) if out.status.success() => {
            let plain =
                !boot.is_empty() && boot.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
            let second = second.parse().ok().filter(|_| plain);
            second.map(|second| Moment {
                boot: boot.into(),
                second,
            })
        }
        _ => None,
    })
}
