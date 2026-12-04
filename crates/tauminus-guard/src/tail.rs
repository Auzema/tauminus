// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `tauminus-guard journal [--generation <n> --offset <n>]`: what the
//! desktop runs over one exec channel per host to read the hook journal
//! (ADR 0037, D47).
//!
//! On start, under `journal.lock` exclusive, it repairs a missing journal.
//! It then prints one start line, `{"start":"continue"}` or
//! `{"start":"restart"}`, followed by the journal's bytes from the stored
//! position on, and follows the file as hooks append to it:
//!
//! - The same generation continues at its offset. One generation behind
//!   prints the rest of the previous file, then the current file from its
//!   header. Anything else restarts: both files from their start, and the
//!   host's sessions are stale until their next event.
//! - A journal over 8 MiB rotates on start if there is no previous file to
//!   preserve, or when the stored position is
//!   in the current file, which then becomes the previous one. When the
//!   position needs the previous file, the rotation waits until the stream
//!   has read the current file, so no unread generation is moved out.
//! - A rotation while it follows, its own at 8 MiB or another device's,
//!   prints the rest of the old file and then the next generation from its
//!   header. When two rotations passed, the skipped generation is still the
//!   previous file and is printed first. When it is gone too, the stream
//!   prints `{"start":"restart"}` again and both files from their start.
//! - Once it reaches the end of the current file, it prints
//!   `{"caught_up":true}`: the lines since the stored position are read.
//!   It prints it once, and once more after a restart while following.
//! - Between two files it prints a newline if the first did not end with
//!   one, so a torn last line never runs into the next header.
//!
//! The reader tracks its position from the header lines and the line
//! lengths. It stops when stdin closes or stdout fails.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use tauminus_domain::agent_journal::{
    CAUGHT_UP, Position, ROTATE_AT, ReadFrom, START_CONTINUE, START_RESTART,
};

use crate::journal::{Journal, LOCK_WAIT, Refused, now_ms, read_header};

/// How often a quiet journal is checked for new lines and rotation.
pub(crate) const POLL: Duration = Duration::from_millis(100);
/// The read buffer.
const CHUNK: usize = 64 * 1024;

/// Why the stream ended.
#[derive(Debug)]
pub(crate) enum Ended {
    /// Stdin closed, or stdout failed: the desktop went away.
    Closed,
    /// `journal.lock` stayed held past the wait on start.
    Busy,
    Refused(Refused),
}

impl From<Refused> for Ended {
    fn from(refused: Refused) -> Self {
        Self::Refused(refused)
    }
}

/// The open file being printed, and what was printed of it.
struct Reading {
    file: File,
    inode: u64,
    /// The generation its header names.
    generation: u64,
    /// The last byte printed, to end a torn line before the next file.
    last: Option<u8>,
    /// The read buffer, kept across polls.
    buffer: Vec<u8>,
}

impl Reading {
    /// Reads the header of `file`, then places it at `offset`.
    fn open(mut file: File, offset: u64) -> Result<Self, Refused> {
        let generation = read_header(&mut file)?.generation;
        file.seek(SeekFrom::Start(offset))?;
        Ok(Self {
            inode: file.metadata()?.ino(),
            file,
            generation,
            last: None,
            buffer: vec![0_u8; CHUNK],
        })
    }

    /// Prints from the file's position to its end. Returns the bytes
    /// printed. O(bytes).
    fn drain(&mut self, out: &mut impl Write) -> Result<usize, Ended> {
        let mut total = 0;
        loop {
            let read = self.file.read(&mut self.buffer).map_err(Refused::Io)?;
            if read == 0 {
                return Ok(total);
            }
            out.write_all(&self.buffer[..read])
                .map_err(|_| Ended::Closed)?;
            self.last = Some(self.buffer[read - 1]);
            total += read;
        }
    }

    /// Ends a torn last line, so the next file's header starts a line. Only
    /// once: a retry after a busy lock prints no blank line.
    fn finish(&mut self, out: &mut impl Write) -> Result<(), Ended> {
        if self.last.is_some_and(|b| b != b'\n') {
            out.write_all(b"\n").map_err(|_| Ended::Closed)?;
            self.last = Some(b'\n');
        }
        Ok(())
    }

    /// Prints the rest of the file and ends its last line.
    fn print_rest(&mut self, out: &mut impl Write) -> Result<(), Ended> {
        self.drain(out)?;
        self.finish(out)
    }
}

/// Streams the journal to `out` from `from` until `stop` is set or `out`
/// fails.
pub(crate) fn run(
    journal: &Journal,
    from: Option<Position>,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Result<(), Ended> {
    journal.prepare()?;
    let lock = journal
        .lock_exclusive(Instant::now() + LOCK_WAIT)
        .ok_or(Ended::Busy)?;
    journal.repair(now_ms())?;
    let (mut current, mut previous, mut plan) = start_plan(journal, from)?;
    // Rotating moves the current file over the previous one, so it runs here
    // only when the position does not need the previous file.
    if (matches!(plan, ReadFrom::Current { .. })
        || (plan == ReadFrom::Restart && previous.is_none()))
        && current.metadata().map_err(Refused::Io)?.len() > ROTATE_AT
    {
        journal.rotate(now_ms())?;
        (current, previous, plan) = start_plan(journal, from)?;
    }
    drop(lock);

    let start = if plan == ReadFrom::Restart {
        START_RESTART
    } else {
        START_CONTINUE
    };
    out.write_all(start).map_err(|_| Ended::Closed)?;
    let mut reading = match plan {
        ReadFrom::Current { offset } => Reading::open(current, offset)?,
        ReadFrom::Previous { offset } => {
            let previous = previous.ok_or(Refused::NoHeader)?;
            Reading::open(previous, offset)?.print_rest(out)?;
            Reading::open(current, 0)?
        }
        ReadFrom::Restart => {
            if let Some(Ok(mut old)) = previous.map(|file| Reading::open(file, 0)) {
                old.print_rest(out)?;
            }
            Reading::open(current, 0)?
        }
    };
    follow(journal, &mut reading, out, stop)
}

/// The current and previous files and where `from` reads them, with
/// `journal.lock` held.
fn start_plan(
    journal: &Journal,
    from: Option<Position>,
) -> Result<(File, Option<File>, ReadFrom), Refused> {
    let mut current = open(journal)?;
    let generation = read_header(&mut current)?.generation;
    let previous = journal.open_read(&journal.previous())?;
    let plan = checked(
        ReadFrom::plan(from, generation),
        &mut current,
        previous.as_ref(),
    );
    Ok((current, previous, plan))
}

/// Prints what hooks append, and moves to the next generation after a
/// rotation.
fn follow(
    journal: &Journal,
    reading: &mut Reading,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Result<(), Ended> {
    let mut caught_up = false;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(Ended::Closed);
        }
        if reading.drain(out)? > 0 {
            out.flush().map_err(|_| Ended::Closed)?;
            continue;
        }
        // At the end of the file, and never after a torn line: the marker
        // must start a line of its own.
        if !caught_up && reading.last.is_none_or(|b| b == b'\n') {
            out.write_all(CAUGHT_UP).map_err(|_| Ended::Closed)?;
            out.flush().map_err(|_| Ended::Closed)?;
            caught_up = true;
        }
        let path_inode = std::fs::symlink_metadata(journal.current())
            .ok()
            .map(|meta| meta.ino());
        if path_inode != Some(reading.inode) {
            // Rotated, or cut between the two renames of a rotation.
            reading.print_rest(out)?;
            let Some(lock) = journal.lock_exclusive(Instant::now() + LOCK_WAIT) else {
                pause();
                continue;
            };
            journal.repair(now_ms())?;
            let current = open(journal)?;
            let previous = journal.open_read(&journal.previous())?;
            drop(lock);
            if next_generation(reading.generation, current, previous, reading, out)? {
                caught_up = false;
            }
            continue;
        }
        let size = reading.file.metadata().map_err(Refused::Io)?.len();
        if size > ROTATE_AT
            && let Some(lock) = journal.lock_exclusive(Instant::now() + LOCK_WAIT)
        {
            // Another device may have rotated while this one waited.
            let same = std::fs::symlink_metadata(journal.current())
                .is_ok_and(|meta| meta.ino() == reading.inode);
            if same {
                journal.rotate(now_ms())?;
            }
            drop(lock);
            continue;
        }
        out.flush().map_err(|_| Ended::Closed)?;
        pause();
    }
}

/// After the file of generation `done` was printed to its end: prints the
/// generation after it if a second rotation left it in the previous file,
/// and makes `reading` the current file from its header. When the next
/// generation is gone, prints a restart line and both files from their
/// start instead. Returns whether it restarted.
fn next_generation(
    done: u64,
    current: File,
    previous: Option<File>,
    reading: &mut Reading,
    out: &mut impl Write,
) -> Result<bool, Ended> {
    let next = Reading::open(current, 0)?;
    let wanted = done.saturating_add(1);
    let mut restarted = false;
    if next.generation != wanted {
        let previous = previous.and_then(|file| Reading::open(file, 0).ok());
        match previous {
            Some(mut skipped) if skipped.generation == wanted => skipped.print_rest(out)?,
            previous => {
                out.write_all(START_RESTART).map_err(|_| Ended::Closed)?;
                if let Some(mut old) = previous {
                    old.print_rest(out)?;
                }
                restarted = true;
            }
        }
    }
    *reading = next;
    Ok(restarted)
}

/// The plan, or a restart when the stored offset does not fit the file it
/// names: past its end, or inside its header.
fn checked(plan: ReadFrom, current: &mut File, previous: Option<&File>) -> ReadFrom {
    let fits = |file: &File, offset: u64, generation: Option<u64>| -> bool {
        let Ok(mut file) = file.try_clone() else {
            return false;
        };
        let Ok(header) = read_header(&mut file) else {
            return false;
        };
        let Ok(start) = file.stream_position() else {
            return false;
        };
        let Ok(meta) = file.metadata() else {
            return false;
        };
        generation.is_none_or(|g| g == header.generation) && offset >= start && offset <= meta.len()
    };
    match plan {
        ReadFrom::Current { offset } if fits(current, offset, None) => plan,
        ReadFrom::Previous { offset } => {
            let generation = header_generation(current).and_then(|g| g.checked_sub(1));
            match (previous, generation) {
                (Some(file), Some(g)) if fits(file, offset, Some(g)) => plan,
                _ => ReadFrom::Restart,
            }
        }
        _ => ReadFrom::Restart,
    }
}

fn header_generation(file: &File) -> Option<u64> {
    let mut file = file.try_clone().ok()?;
    read_header(&mut file).ok().map(|header| header.generation)
}

fn open(journal: &Journal) -> Result<File, Refused> {
    journal
        .open_read(&journal.current())?
        .ok_or(Refused::NoHeader)
}

fn pause() {
    // The helper has no async runtime; this thread only waits.
    #[expect(clippy::disallowed_methods, reason = "no async runtime in the helper")]
    thread::sleep(POLL);
}

#[cfg(test)]
mod tests;
