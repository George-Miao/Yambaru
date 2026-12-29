use std::io::{self, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde::Serialize;

use self::buffers::Frame;
use self::gbm::RenderNode;
use self::wire::Client;

mod buffers;
mod gbm;
mod wire;

const TIMEOUT: Duration = Duration::from_secs(13);
const WARMUP: usize = 4;
const SAMPLES: usize = 48;
const MIN_SAMPLES: usize = 16;
const CASE_BUDGET: Duration = Duration::from_secs(5);

pub(super) fn run(socket: &Path, node: Option<&Path>, wait_ack: bool) -> io::Result<()> {
    let node = node.map(RenderNode::new).transpose()?;
    let transport = if node.is_some() { "dmabuf" } else { "shm" };
    let mut client = Client::connect(socket, node, Instant::now() + TIMEOUT)?;
    let source = client.source();
    let mut last = client.present(Frame::Base)?;
    let small = measure(&mut client, &mut last, Frame::Small)?;
    let full = measure(&mut client, &mut last, Frame::Full)?;
    let mut out = io::stdout().lock();
    serde_json::to_writer(
        &mut out,
        &Report {
            transport,
            source,
            small,
            full,
        },
    )?;
    writeln!(out)?;
    if wait_ack {
        // Keep the final surface mapped without posting more frames while the
        // operator joins the native and desktop receipts.
        out.flush()?;
        let deadline = Instant::now() + Duration::from_secs(6);
        await_receipt(&io::stdin(), deadline, || {
            client.refresh_interval(deadline)?;
            writeln!(out, "R")?;
            out.flush()
        })?;
    }
    Ok(())
}

fn await_receipt(
    input: &impl AsFd,
    deadline: Instant,
    refresh: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let mut refresh = Some(refresh);
    let mut fds = [PollFd::new(input, PollFlags::IN)];
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?;
        let timeout = Timespec::try_from(remaining).map_err(io::Error::other)?;
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => return Err(io::ErrorKind::TimedOut.into()),
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        let mut request = [0];
        if rustix::io::read(input, &mut request)? != 1 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        match request[0] {
            b'1' => return Ok(()),
            b'R' => {
                let recover = refresh
                    .take()
                    .ok_or_else(|| io::Error::other("duplicate interval refresh"))?;
                recover()?;
            }
            _ => return Err(io::Error::other("invalid cadence acknowledgement")),
        }
    }
}

#[derive(Serialize)]
struct Report {
    transport: &'static str,
    source: &'static str,
    small: Summary,
    full: Summary,
}

#[derive(Serialize)]
struct Summary {
    samples: usize,
    elapsed_us: u64,
    median_us: u64,
    p99_us: u64,
    missed: usize,
    refresh_ns: u32,
}

#[derive(Clone, Copy)]
struct Stamp {
    time: Duration,
    refresh_ns: u32,
}

impl Stamp {
    fn interval(self, next: Self) -> io::Result<u64> {
        let elapsed = next.time.checked_sub(self.time).unwrap_or_default();
        if self.refresh_ns != next.refresh_ns || elapsed.as_micros() == 0 || elapsed > TIMEOUT {
            return Err(io::Error::other(
                "invalid presentation interval or refresh change",
            ));
        }
        Ok(elapsed.as_nanos() as u64)
    }
}

fn measure(client: &mut Client, last: &mut Stamp, change: Frame) -> io::Result<Summary> {
    let start = last.time;
    let mut intervals = [0; SAMPLES];
    let mut samples = 0;
    for i in 0..WARMUP + SAMPLES {
        let next = client.present(if i % 2 == 0 { change } else { Frame::Base })?;
        let ns = last.interval(next)?;
        *last = next;
        if i >= WARMUP {
            intervals[samples] = ns;
            samples += 1;
            // Leave room for both workloads even on a slow display path.
            if samples >= MIN_SAMPLES && last.time - start >= CASE_BUDGET {
                break;
            }
        }
    }
    Ok(summarize(&mut intervals[..samples], last.refresh_ns))
}

fn summarize(ns: &mut [u64], refresh_ns: u32) -> Summary {
    ns.sort_unstable();
    let samples = ns.len();
    let middle = ns[(samples - 1) / 2] + ns[samples / 2];
    let limit = 3 * u64::from(refresh_ns) / 2;
    Summary {
        samples,
        elapsed_us: ns.iter().sum::<u64>() / 1000,
        median_us: middle / 2000,
        p99_us: ns[(99 * samples).div_ceil(100) - 1] / 1000,
        missed: samples - ns.partition_point(|&interval| interval <= limit),
        refresh_ns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_or_disconnected_operator_cannot_confirm_a_receipt() {
        let (input, output) = rustix::pipe::pipe().unwrap();
        assert_eq!(
            await_receipt(&input, Instant::now(), || unreachable!())
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        rustix::io::write(&output, b"0").unwrap();
        assert!(await_receipt(&input, deadline, || unreachable!()).is_err());
        rustix::io::write(&output, b"RR").unwrap();
        assert!(await_receipt(&input, deadline, || Ok(())).is_err());
        rustix::io::write(&output, b"R1").unwrap();
        drop(output);
        await_receipt(&input, deadline, || Ok(())).unwrap();
        assert!(await_receipt(&input, deadline, || unreachable!()).is_err());
    }

    #[test]
    fn round_only_after_accumulating_and_classifying_intervals() {
        let mut ns = [15_000_001, 9_999_999, 15_000_000, 10_000_000];
        let summary = summarize(&mut ns, 10_000_000);
        assert_eq!(summary.elapsed_us, 50_000);
        assert_eq!(summary.median_us, 12_500);
        assert_eq!(summary.p99_us, 15_000);
        assert_eq!(summary.missed, 1);
    }

    #[test]
    fn reject_replayed_timestamps_and_mode_changes() {
        let stamp = Stamp {
            time: Duration::from_secs(7),
            refresh_ns: 8_333_333,
        };
        let mut later = stamp;
        later.time += Duration::from_nanos(8_333_333);
        assert_eq!(stamp.interval(later).unwrap(), 8_333_333);
        assert!(later.interval(stamp).is_err());
        assert!(stamp.interval(stamp).is_err());
        later.refresh_ns *= 2;
        assert!(stamp.interval(later).is_err());
    }
}
