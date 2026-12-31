//! Writes to the log when the UI thread stops answering, which leaves no panic behind.

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use futures::channel::mpsc::{unbounded, UnboundedSender};
use futures::StreamExt;
use gpui::App;

const PING_INTERVAL: Duration = Duration::from_secs(1);
const HANG_THRESHOLD: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq, Eq)]
enum Hang {
    Started,
    Ended(Duration),
}

/// Watches the UI thread, which has to be the one calling this.
pub fn start(cx: &mut App) {
    let (ping, mut pings) = unbounded();
    let (pong, pongs) = channel();
    cx.spawn(async move |_| {
        while pings.next().await.is_some() {
            if pong.send(()).is_err() {
                break;
            }
        }
    })
    .detach();

    let spawned = thread::Builder::new()
        .name("kwati-watchdog".into())
        .spawn(move || {
            watch(
                &ping,
                &pongs,
                HANG_THRESHOLD,
                PING_INTERVAL,
                |hang| match hang {
                    Hang::Started => log::warn!(
                        "the interface has not answered for {HANG_THRESHOLD:?}{}",
                        main_thread_state().unwrap_or_default()
                    ),
                    Hang::Ended(length) => {
                        log::warn!("the interface answered again after {length:.1?}")
                    }
                },
            )
        });
    if let Err(err) = spawned {
        log::warn!("cannot watch for hangs: {err}");
    }
}

/// Returns once the UI thread is gone.
fn watch(
    ping: &UnboundedSender<()>,
    pongs: &Receiver<()>,
    threshold: Duration,
    interval: Duration,
    mut report: impl FnMut(Hang),
) {
    loop {
        let asked = Instant::now();
        if ping.unbounded_send(()).is_err() {
            return;
        }
        match pongs.recv_timeout(threshold) {
            Ok(()) => {}
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                report(Hang::Started);
                if pongs.recv().is_err() {
                    return;
                }
                report(Hang::Ended(asked.elapsed()));
            }
        }
        thread::sleep(interval);
    }
}

/// Tells a thread that is computing from one that waits on a disk or a dead mount.
#[cfg(target_os = "linux")]
fn main_thread_state() -> Option<String> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let state = match stat.rsplit_once(')')?.1.trim_start().chars().next()? {
        'R' => "running",
        'D' => "waiting on a disk or network mount",
        'S' => "sleeping",
        _ => return None,
    };
    Some(format!(" (main thread {state})"))
}

#[cfg(not(target_os = "linux"))]
fn main_thread_state() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_late_answer_is_a_hang() {
        let (ping, mut pings) = unbounded();
        let (pong, pongs) = channel();
        let stall = Duration::from_millis(600);
        let ui = thread::spawn(move || {
            for delay in [Duration::ZERO, stall, Duration::ZERO] {
                futures::executor::block_on(pings.next()).unwrap();
                thread::sleep(delay);
                pong.send(()).unwrap();
            }
        });

        let mut hangs = Vec::new();
        watch(
            &ping,
            &pongs,
            Duration::from_millis(300),
            Duration::ZERO,
            |hang| hangs.push(hang),
        );
        ui.join().unwrap();

        assert_eq!(hangs.len(), 2, "{hangs:?}");
        assert_eq!(hangs[0], Hang::Started);
        assert!(
            matches!(hangs[1], Hang::Ended(length) if length >= stall),
            "{hangs:?}"
        );
    }
}
