//! Cursor position backends.
//!
//! Both backends run in a background thread and stream `(x, y)` positions
//! (logical px) over a channel:
//!
//! - `hyprctl`: poll `hyprctl cursorpos` at a fixed rate. Hyprland-only, no
//!   side effects, continuous updates even with a stationary cursor.
//! - `wl-find-cursor`: repeatedly spawn `wl-find-cursor -p`, which creates a
//!   fullscreen overlay layer surface and prints the cursor position when the
//!   pointer "enters" it. The enter only fires while the cursor is actually
//!   moving (verified on Hyprland 0.55), so updates are motion-gated — which
//!   suits the parallax effect anyway. Each spawn's surface lives ~2 ms; we
//!   kill a spawn that produced nothing within ~600 ms so a stationary cursor
//!   does not leave an idle overlay behind.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Auto,
    Hyprctl,
    WlFindCursor,
}

pub fn spawn_poller(
    backend: Backend,
    wl_find_cursor_path: &PathBuf,
    poll_hz: u32,
    tx: Sender<(f64, f64)>,
) -> String {
    let backend = match backend {
        Backend::Auto => {
            if Command::new("hyprctl").arg("cursorpos").output().is_ok() {
                Backend::Hyprctl
            } else {
                Backend::WlFindCursor
            }
        }
        b => b,
    };

    match backend {
        Backend::Hyprctl => {
            let period = Duration::from_micros(1_000_000 / poll_hz.max(1) as u64);
            thread::spawn(move || hyprctl_loop(period, tx));
            "hyprctl".into()
        }
        Backend::WlFindCursor => {
            let path = wl_find_cursor_path.clone();
            thread::spawn(move || wfc_loop(path, tx));
            "wl-find-cursor".into()
        }
        Backend::Auto => unreachable!(),
    }
}

fn hyprctl_loop(period: Duration, tx: Sender<(f64, f64)>) {
    loop {
        let t0 = std::time::Instant::now();
        if let Ok(out) = Command::new("hyprctl").arg("cursorpos").output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                if let Some((x, y)) = parse_xy(&s, ",") {
                    let _ = tx.send((x, y));
                }
            }
        }
        let elapsed = t0.elapsed();
        if elapsed < period {
            thread::sleep(period - elapsed);
        }
    }
}

/// One-shot spawn of `wl-find-cursor -p`; returns the position it reports, or
/// `None` if the spawn produced nothing within `timeout`.
fn wfc_once(path: &PathBuf, timeout: Duration) -> Option<(f64, f64)> {
    let mut child = match Command::new(path)
        .arg("-p")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return None,
    };
    let stdout = child.stdout.take()?;

    let (rtx, rrx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let mut reader = BufReader::new(stdout);
        if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
            let _ = rtx.send(line);
        }
    });

    let result = rrx.recv_timeout(timeout).ok().and_then(|line| parse_xy(&line, " "));
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn wfc_loop(path: PathBuf, tx: Sender<(f64, f64)>) {
    let timeout = Duration::from_millis(600);
    loop {
        if let Some(pos) = wfc_once(&path, timeout) {
            let _ = tx.send(pos);
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Parse "x, y" or "x y" (whitespace tolerant) into floats.
pub fn parse_xy(s: &str, sep: &str) -> Option<(f64, f64)> {
    let mut parts = s.trim().split(sep);
    let x: f64 = parts.next()?.trim().parse().ok()?;
    let y: f64 = parts.next()?.trim().parse().ok()?;
    Some((x, y))
}
