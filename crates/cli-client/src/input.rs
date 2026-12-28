//! Standard input, line by line, and where in it each line began.
//!
//! The place tells what somebody typed before a question was on the screen, also if this program reads it only
//! later. Such a line is no answer to that question.

use std::fs::File;
use std::io::{self, ErrorKind, IsTerminal, Read};
use std::os::fd::AsFd;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use jack_pilot_proto::MAX_CLIENT_FRAME;
use tokio::sync::mpsc;

pub(crate) enum Text {
    Whole(Vec<u8>),
    /// The input ended before Enter.
    Unfinished(Vec<u8>),
    TooLong,
}

pub(crate) struct Line {
    /// How many bytes of the input came before it.
    pub start: u64,
    pub text: Text,
}

pub(crate) struct Input {
    lines: mpsc::Receiver<Line>,
    read: Bytes,
}

/// How many bytes were read so far. Held while some are read, so that none is counted twice or not at all.
#[derive(Clone, Default)]
struct Bytes(Arc<Mutex<u64>>);

impl Bytes {
    fn lock(&self) -> MutexGuard<'_, u64> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Input {
    /// Reads in a thread of its own, because nothing can interrupt a read. It ends with the process.
    pub fn open() -> io::Result<Self> {
        let from = File::from(io::stdin().as_fd().try_clone_to_owned()?);
        let (tell, lines) = mpsc::channel(1);
        let read = Bytes::default();
        let bytes = read.clone();
        thread::spawn(move || pass_on(from, &bytes, &tell));
        Ok(Self { lines, read })
    }

    /// `None` when the input is over.
    pub async fn next(&mut self) -> Option<Line> {
        self.lines.recv().await
    }

    /// The place of what is typed from now on. A terminal also forgets what was typed and not read yet, because
    /// it does not tell about a line without its Enter.
    pub fn now(&self) -> u64 {
        let read = self.read.lock();
        if io::stdin().is_terminal() {
            // SAFETY: it only takes numbers.
            if unsafe { libc::tcflush(0, libc::TCIFLUSH) } == 0 {
                return *read;
            }
        }
        let mut waiting: libc::c_int = 0;
        // SAFETY: the place is valid for the number that this writes.
        let known = unsafe { libc::ioctl(0, libc::FIONREAD, &raw mut waiting) } == 0;
        match u64::try_from(waiting) {
            Ok(waiting) if known => *read + waiting,
            // Then nothing in this input counts as typed later.
            _ => u64::MAX,
        }
    }
}

/// Whether a read returns at once. Not `poll`, which macOS refuses for some devices.
fn is_readable(wait: bool) -> io::Result<bool> {
    let mut now = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let limit = if wait {
        std::ptr::null_mut()
    } else {
        &raw mut now
    };
    let none = std::ptr::null_mut();
    // SAFETY: the set has only numbers, for which zero is valid, and 0 fits into it. All places are valid
    // during the call, and the others may be null.
    let ready = unsafe {
        let mut set: libc::fd_set = std::mem::zeroed();
        libc::FD_SET(0, &mut set);
        libc::select(1, &mut set, none, none, limit)
    };
    match ready {
        0.. => Ok(ready > 0),
        _ => match io::Error::last_os_error() {
            // A signal. The caller asks again.
            e if e.kind() == ErrorKind::Interrupted => Ok(false),
            e => Err(e),
        },
    }
}

fn pass_on(mut from: File, bytes: &Bytes, tell: &mpsc::Sender<Line>) {
    let mut some = [0; 16 << 10];
    let (mut start, mut length) = (0, 0);
    let mut line = Vec::new();
    loop {
        let waited = is_readable(true);
        let count = {
            let mut read = bytes.lock();
            // A terminal can have forgotten it since.
            let ready = waited.and_then(|_| is_readable(false));
            match ready.and_then(|ready| {
                if ready {
                    from.read(&mut some)
                } else {
                    Err(ErrorKind::Interrupted.into())
                }
            }) {
                Ok(count) => {
                    *read += count as u64;
                    count
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => 0,
            }
        };
        for part in some[..count].split_inclusive(|b| *b == b'\n') {
            length += part.len();
            if length <= MAX_CLIENT_FRAME {
                line.extend_from_slice(part);
            }
            if !part.ends_with(b"\n") {
                continue;
            }
            let text = match std::mem::take(&mut line) {
                _ if length > MAX_CLIENT_FRAME => Text::TooLong,
                line => Text::Whole(line),
            };
            if tell.blocking_send(Line { start, text }).is_err() {
                return;
            }
            start += length as u64;
            length = 0;
        }
        if count == 0 {
            if length > 0 {
                let text = match length {
                    ..=MAX_CLIENT_FRAME => Text::Unfinished(line),
                    _ => Text::TooLong,
                };
                let _ = tell.blocking_send(Line { start, text });
            }
            return;
        }
    }
}
