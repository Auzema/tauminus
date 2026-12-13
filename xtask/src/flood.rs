// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `cargo xtask flood`: the output the benchmark feeds a terminal, the same
//! on every platform, since Windows has no `yes` or `cat` of a big file.
//!
//! - `flood text <MiB>` writes MiB mebibytes of 120-column lines of base64
//!   letters, then `flood-done <seconds>`. Like `cat` of a file of that
//!   size, without the disk.
//! - `flood yes <seconds>` writes `y` lines for that long, then
//!   `flood-done`.
//! - `flood report <hex>` decodes hex and writes it to the file named by
//!   `TAUMINUS_BENCH_OUT`. The benchmark page types this to hand its
//!   results out; hex needs no quoting in any shell.
//! - `flood note <hex> [marker]` appends a line to `TAUMINUS_BENCH_OUT.log`
//!   and, when requested, prints a completion marker before the next prompt.
//! - `flood agent <seconds>` emits an OSC 7501 working-state line once a second, `seconds` times.
//!
//! Writes go through one 64 KiB buffer, so the program is never the
//! bottleneck: the terminal's flow control is.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

const LINE: usize = 120;
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn run(args: &[String]) -> Result<()> {
    match args {
        [mode, amount, marker @ ..] if (mode == "text" || mode == "yes") && marker.len() <= 1 => {
            let amount = amount
                .parse()
                .context("flood size or duration must be a number")?;
            let marker = marker.first().map(String::as_str);
            if !marker.is_none_or(valid_marker) {
                bail!("the flood marker must be alphanumeric");
            }
            if mode == "text" {
                text(amount, marker)
            } else {
                yes(Duration::from_secs(amount), marker)
            }
        }
        [mode, seconds] if mode == "agent" => {
            let seconds = seconds
                .parse()
                .context("flood size or duration must be a number")?;
            if seconds == 0 {
                bail!("the agent duration must be at least one second");
            }
            agent(seconds)
        }
        [mode, hex] if mode == "report" => report(hex),
        [mode, hex] if mode == "note" => note(hex),
        [mode, hex, marker] if mode == "note" && valid_marker(marker) => {
            note(hex)?;
            write_done(&mut io::stdout().lock(), Some(marker), None)?;
            Ok(())
        }
        _ => {
            bail!(
                "usage: cargo xtask flood text <MiB> [marker] | yes <seconds> [marker] | agent <seconds> | report <hex> | note <hex> [marker]"
            )
        }
    }
}

fn valid_marker(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn write_done(
    out: &mut impl Write,
    marker: Option<&str>,
    elapsed: Option<Duration>,
) -> io::Result<()> {
    write!(out, "flood-done")?;
    if let Some(id) = marker {
        write!(out, " {id}")?;
    }
    if let Some(elapsed) = elapsed {
        write!(out, " {:.3}", elapsed.as_secs_f64())?;
    }
    writeln!(out)
}

/// One line of `LINE` letters and a newline; line `n` starts at letter `n`,
/// so no two neighbouring lines are the same.
fn line(n: usize, out: &mut [u8; LINE + 1]) {
    for (i, byte) in out[..LINE].iter_mut().enumerate() {
        *byte = ALPHABET[(n + i) % ALPHABET.len()];
    }
    out[LINE] = b'\n';
}

fn text(mebibytes: u64, marker: Option<&str>) -> Result<()> {
    let total = mebibytes * 1024 * 1024;
    let started = Instant::now();
    let stdout = io::stdout();
    let mut out = io::BufWriter::with_capacity(64 * 1024, stdout.lock());
    let mut buffer = [0; LINE + 1];
    let mut written = 0_u64;
    let mut n = 0;
    while written < total {
        line(n, &mut buffer);
        out.write_all(&buffer)?;
        written += buffer.len() as u64;
        n += 1;
    }
    write_done(&mut out, marker, Some(started.elapsed()))?;
    out.flush()?;
    Ok(())
}

fn yes(duration: Duration, marker: Option<&str>) -> Result<()> {
    let started = Instant::now();
    let stdout = io::stdout();
    let mut out = io::BufWriter::with_capacity(64 * 1024, stdout.lock());
    let chunk = b"y\n".repeat(4096);
    while started.elapsed() < duration {
        out.write_all(&chunk)?;
    }
    write_done(&mut out, marker, marker.map(|_| started.elapsed()))?;
    out.flush()?;
    Ok(())
}

fn write_agent_tick(out: &mut impl Write, tick: u64) -> io::Result<()> {
    writeln!(
        out,
        "\x1b]7501;state=working:app=custom\x07mixed agent {tick}"
    )
}

#[expect(
    clippy::disallowed_methods,
    reason = "xtask is a synchronous CLI without an async runtime"
)]
fn agent(seconds: u64) -> Result<()> {
    let mut out = io::stdout().lock();
    for tick in 1..=seconds {
        write_agent_tick(&mut out, tick)?;
        out.flush()?;
        std::thread::sleep(Duration::from_secs(1));
    }
    Ok(())
}

fn report(hex: &str) -> Result<()> {
    let path = std::env::var_os("TAUMINUS_BENCH_OUT").context("TAUMINUS_BENCH_OUT is not set")?;
    std::fs::write(&path, decode_hex(hex)?).context("cannot write the report")?;
    Ok(())
}

fn note(hex: &str) -> Result<()> {
    let mut path =
        std::env::var_os("TAUMINUS_BENCH_OUT").context("TAUMINUS_BENCH_OUT is not set")?;
    path.push(".log");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .context("cannot open the note log")?;
    file.write_all(&decode_hex(hex)?)?;
    file.write_all(b"\n")?;
    Ok(())
}

fn decode_hex(hex: &str) -> Result<Vec<u8>> {
    let digits = hex.trim().as_bytes();
    if !digits.len().is_multiple_of(2) {
        bail!("hex has an odd length");
    }
    let (pairs, _) = digits.as_chunks::<2>();
    pairs
        .iter()
        .map(|pair| {
            let text = std::str::from_utf8(pair)?;
            Ok(u8::from_str_radix(text, 16)?)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_are_nonempty_ascii_letters_and_digits() {
        assert!(valid_marker("round3A"));
        for id in ["", "round-3", "round 3", "é"] {
            assert!(!valid_marker(id), "{id:?}");
        }
    }

    #[test]
    fn completion_lines_match_the_benchmark_and_unmarked_commands() {
        let elapsed = Some(Duration::from_millis(1230));
        let mut out = Vec::new();
        write_done(&mut out, Some("round3A"), elapsed).unwrap();
        write_done(&mut out, None, elapsed).unwrap();
        write_done(&mut out, None, None).unwrap();
        write_done(&mut out, Some("note1"), None).unwrap();
        assert_eq!(
            out,
            b"flood-done round3A 1.230\nflood-done 1.230\nflood-done\nflood-done note1\n"
        );
    }

    #[test]
    fn agent_ticks_match_the_osc_7501_working_line() {
        let mut out = Vec::new();
        write_agent_tick(&mut out, 3).unwrap();
        assert_eq!(
            out,
            b"\x1b]7501;state=working:app=custom\x07mixed agent 3\n"
        );
    }

    #[test]
    fn agent_rejects_zero_and_non_numeric_durations() {
        assert!(run(&["agent".into(), "0".into()]).is_err());
        assert!(run(&["agent".into(), "abc".into()]).is_err());
    }

    #[test]
    fn lines_are_fixed_width_and_shift_by_one_letter() {
        let mut first = [0; LINE + 1];
        let mut second = [0; LINE + 1];
        line(0, &mut first);
        line(1, &mut second);
        assert_eq!(first[LINE], b'\n');
        assert_eq!(&first[1..LINE], &second[..LINE - 1]);
        assert!(first[..LINE].iter().all(|b| ALPHABET.contains(b)));
    }

    #[test]
    fn hex_round_trips_and_rejects_bad_input() {
        assert_eq!(decode_hex("7b7d0a").unwrap(), b"{}\n");
        assert!(decode_hex("abc").is_err());
        assert!(decode_hex("zz").is_err());
    }
}
