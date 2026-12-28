//! Two independently paced clients, a translated PQ strip and an unread
//! subscription. Only setup inspects display resolves; the measured pixels
//! come from a separate SDR destination after confirmed presentations.

use std::path::Path;
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use yambaru_color::Kind;
use yambaru_core::control::Transfer;
use yambaru_core::{WindowId, WorkspaceId};
use yambaru_wayland::TestInput::Motion;
use yambaru_wayland::{SceneProfile, Style, Timing};

use super::client::TIMEOUT;
use super::{
    BLUE, Client, Event, GOLD, GREEN, Host, RED, Stamp, Window, WindowTest, matches_color, now_ms,
    slow,
};

const WARMUP: u32 = 4;
pub(super) const ROUNDS: u32 = 100;
const REFRESH_MHZ: [i32; 2] = [120_000, 60_000];

pub(super) fn exercise(socket: &Path, host: &mut Host) {
    let workspace = host.session(|s| {
        s.set_workspace_scene(SceneProfile {
            timing: Timing::REDUCED,
            style: Style {
                inactive_dim: 0,
                ..Style::default()
            },
        })
        .unwrap();
        s.workspace_open_on(0).unwrap();
        s.workspace_scene()
            .unwrap()
            .desktop()
            .active(s.workspace_output(0).unwrap())
            .unwrap()
    });
    let mut paper = Client::configured(socket, "Paper", None).unwrap();
    assert!(paper.window.ack_configure());
    paper.window.commit_acked(320, 480, [255; 3]).unwrap();
    paper.sync();
    host.drain();
    let mut video = Client::configured(socket, "Video", Some("org.example.Video")).unwrap();
    let tags = video.tags();
    assert!(video.window.ack_configure());
    let patches = video.patches(1, [520, 594, 0, 769]);
    tags.pq();
    video.commit(&patches, 1);
    video.sync();
    host.drain();
    video.expect(Event::Release(1));
    video.take(|e| {
        matches!(
            e,
            Event::Displayed {
                id: 1,
                refresh: 8_333_333,
                ..
            }
        )
    });

    // A new column is inserted beside the strip's focus, not necessarily
    // at the end of membership order. Establish Video as the insertion anchor.
    let anchor = host.session(move |s| {
        let scene = s.workspace_scene().unwrap();
        let id = scene.desktop().eligible(workspace).nth(1).unwrap();
        let target = scene
            .views(s.workspace_output(0).unwrap())
            .find(|v| v.target.placement.window == id)
            .unwrap()
            .target;
        assert_eq!(s.workspace_focus(target).unwrap(), Transfer::Applied);
        id
    });
    video.commit(&patches, 2);
    video.sync();
    host.drain();
    video.expect(Event::Release(1));
    video.take(|e| {
        matches!(
            e,
            Event::Displayed {
                id: 2,
                refresh: 8_333_333,
                ..
            }
        )
    });
    host.session(move |s| {
        assert_eq!(
            s.workspace_scene().unwrap().desktop().focused(workspace),
            Some(anchor)
        );
    });

    let mut left = WindowTest::shm(socket, "Notes", 0);
    left.client.check_clock();
    host.drain();
    // Confirm Notes' tracked color before redirecting new clients.
    left.commit(0, RED);
    left.client.sync();
    let (target, _) = host.resolve(0, Kind::Hdr10);
    left.pending(0);
    let stamp = host.flip(target);
    assert_eq!(left.receipt_at(0, 8_333_333), stamp);
    host.drain();
    host.session(|s| s.workspace_open_on(1).unwrap());
    let mut right = WindowTest::shm(socket, "Editor", 1);
    right.client.sync();
    right.client.check_clock();
    host.drain();
    // Calibrate against the solved anchor, never against sampled pixels.
    let columns = host.session(move |s| {
        let output = s.workspace_output(0).unwrap();
        let scene = s.workspace_scene().unwrap();
        let ids: [WindowId; 3] = {
            let mut eligible = scene.desktop().eligible(workspace);
            let ids = std::array::from_fn(|_| eligible.next().unwrap());
            assert_eq!(eligible.next(), None);
            ids
        };
        assert_eq!(ids[1], anchor);
        let x = scene
            .views(output)
            .find(|v| v.target.placement.window == anchor)
            .unwrap()
            .slot
            .origin
            .x;
        s.workspace_pan(workspace, x - 80).unwrap();
        ids
    });
    let (target, pq) = host.resolve(0, Kind::Hdr10);
    host.session(move |s| {
        let scene = s.workspace_scene().unwrap();
        let output = s.workspace_output(0).unwrap();
        assert_eq!(scene.views(output).count(), 3);
        for (id, x) in columns.into_iter().zip([-240, 80, 400]) {
            let slot = scene
                .views(output)
                .find(|v| v.target.placement.window == id)
                .unwrap()
                .slot;
            assert_eq!((slot.origin.x, slot.size.width()), (x, 320));
        }
    });
    assert_eq!(pq.len(), 640 * 480 * 4);
    for (x, expected) in [(40, 594u32), (120, 520), (200, 594), (280, 0)] {
        let i = 4 * (640 * 240 + x);
        let packed = u32::from_le_bytes(pq[i..i + 4].try_into().unwrap());
        assert_eq!(packed >> 30, 3);
        for shift in [0, 10, 20] {
            let code = (packed >> shift) & 1023;
            assert!(
                code.abs_diff(expected) <= 1,
                "PQ10 x={x}: {code} != {expected}"
            );
        }
    }
    host.flip(target);
    host.drain();
    host.session(move |s| {
        let output = s.workspace_output(0).unwrap();
        let fit = s
            .workspace_surface(anchor)
            .unwrap()
            .displayed(output)
            .unwrap()
            .fit();
        assert_eq!(fit.bounds(), [80., 80., 400., 400.]);
    });
    right.commit(0, GOLD);
    right.client.sync();
    let (target, sdr) = host.resolve(1, Kind::Sdr);
    assert_eq!(sdr.len(), 960 * 720 * 4);
    let i = 4 * (960 * 360 + 240);
    assert!(matches_color(sdr[i..i + 4].try_into().unwrap(), GOLD));
    right.displayed(0, host.flip(target));
    host.drain();
    assert!(host.session(|s| s.metrics_ready()));
    capture(host, false);

    host.automatic();
    let mut heads = [Head::new(left), Head::new(right)];
    run(host, workspace, &mut heads, WARMUP, None);
    assert_ne!(heads[0].window.global, heads[1].window.global);
    let rates = heads.each_ref().map(Head::rate);
    let mut subscriber = slow::subscribe(socket);
    host.reset();
    let (scrolls, captures) = run(
        host,
        workspace,
        &mut heads,
        WARMUP + ROUNDS,
        Some(&mut subscriber),
    );
    let metrics = host.finish();
    let recovery = subscriber.finish(host);
    assert_eq!(scrolls, ROUNDS);
    assert!(captures >= 2);
    for head in heads {
        head.window.close();
    }
    drop(tags);
    video.close();
    paper.close();
    eprintln!();
    for (head, result) in metrics.into_iter().enumerate() {
        assert_eq!(result.input_samples, ROUNDS as usize);
        assert!(result.samples >= u64::from(ROUNDS));
        assert_eq!(result.gpu_samples as u64, result.samples);
        let gpu_us = result.gpu_us.expect("Lavapipe GPU timestamps");
        eprintln!(
            "mixed synthetic head={head} refresh_mhz={} frame_n={} input_n={} gpu_n={} missed={} \
             input_delay_us={:?} prepare_us={:?} record_us={:?} submit_us={:?} gpu_us={gpu_us:?}",
            rates[head],
            result.samples,
            result.input_samples,
            result.gpu_samples,
            result.missed,
            result.input_delay_us,
            result.prepare_us,
            result.record_us,
            result.submit_us
        );
    }
    eprintln!(
        "mixed workload scroll_n={scrolls} capture_n={captures} snapshot_n={} delta_n={}",
        recovery.snapshots, recovery.deltas
    );
}

// The same two points cross patch boundaries when the 320-wide video moves
// between x=80 and x=160. The SDR export maps 100 and 203 nits to 179 and 245
// with highlight headroom; the 1000 nit patch reaches white.
fn capture(host: &Host, shifted: bool) {
    let image = host.capture();
    let anchors = if shifted {
        [245, 179, 245, 0]
    } else {
        [179, 245, 0, 255]
    };
    for (x, value) in [120, 200, 280, 360].into_iter().zip(anchors) {
        let i = 4 * (640 * 240 + x);
        let pixel = &image[i..i + 4];
        assert_eq!(pixel[3], 255);
        assert!(
            pixel[..3].iter().all(|v| v.abs_diff(value) <= 1),
            "SDR capture x={x}: {pixel:?} != {value}"
        );
    }
}

struct Head {
    window: WindowTest,
    id: u32,
    last: Option<Stamp>,
}

impl Head {
    fn new(window: WindowTest) -> Self {
        Self {
            window,
            id: 0,
            last: None,
        }
    }

    fn rate(&self) -> i32 {
        let head = self.window.output;
        let mode = self.window.client.window.outputs()[&self.window.global];
        assert_eq!(mode.mode, Some([(640, 480), (960, 720)][head]));
        assert_eq!(mode.scale, Some([1, 2][head]));
        let mhz = mode.refresh_mhz.unwrap();
        assert_eq!(mhz, REFRESH_MHZ[head]);
        mhz
    }

    fn submit(&mut self, host: &Host, workspace: WorkspaceId) {
        self.id += 1;
        let shifted = self.id % 2 == 1;
        let left = self.window.output == 0;
        let x = if left { 535. } else { 800. };
        // Inject against the last displayed pose, then move the strip.
        host.input(Motion(x, 110. + 2.5 * f64::from(self.id), now_ms()));
        if left {
            host.session(move |s| {
                s.workspace_pan(workspace, if shifted { -80 } else { 80 })
                    .unwrap()
            });
        }
        let colors = if left { [BLUE, RED] } else { [GREEN, GOLD] };
        self.window.commit(self.id, colors[usize::from(shifted)]);
    }

    fn presented(&mut self) -> bool {
        let id = self.id;
        let client = &mut self.window.client;
        let events = client.events();
        assert!(
            !events.contains(&Event::Discarded(id)),
            "discarded commit {id}"
        );
        if !events
            .iter()
            .any(|e| matches!(e, Event::Displayed { id: n, .. } if *n == id))
            || !events
                .iter()
                .any(|e| matches!(e, Event::Frame(n, _) if *n == id))
            || !events
                .iter()
                .any(|e| matches!(e, Event::Output(n, _) if *n == id))
            || !events.contains(&Event::Release(1))
        {
            return false;
        }
        // A fitted 128-square client fills x=[400,720) or [480,800)
        // before clipping on head 0, and [640,960) on head 1. Its top is 80.
        let head = self.window.output;
        let local = if head == 1 {
            64.
        } else if id % 2 == 1 {
            54.
        } else {
            22.
        };
        client.take(|e| {
            matches!(e,
            Event::Window(Window::PointerEnter { x, y } | Window::Motion { x, y })
                if x == local && y == 12. + f64::from(id))
        });
        let stamp = self.window.receipt_at(id, [8_333_333, 16_666_666][head]);
        if let Some(last) = self.last.replace(stamp) {
            assert!(stamp.sequence > last.sequence && stamp.time > last.time);
        }
        true
    }
}

// Keep one commit outstanding per head. A fast producer may finish and
// refill its slot while the other connection is still waiting on its fence.
fn run(
    host: &Host,
    workspace: WorkspaceId,
    heads: &mut [Head; 2],
    end: u32,
    mut subscriber: Option<&mut slow::Subscriber>,
) -> (u32, u32) {
    let mut scrolls = 0u32;
    let mut captures = 0;
    let mut done = [false; 2];
    for head in heads.iter_mut() {
        head.submit(host, workspace);
    }
    let mut deadline = Instant::now() + TIMEOUT;
    while done != [true; 2] {
        let mut fds = heads
            .each_ref()
            .map(|head| PollFd::new(head.window.client.window.connection(), PollFlags::IN));
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero()
                && poll(&mut fds, Some(&Timespec::try_from(remaining).unwrap())).unwrap() > 0,
            "no presentation progress"
        );
        for (i, ready) in fds
            .map(|fd| !fd.revents().is_empty())
            .into_iter()
            .enumerate()
        {
            if !ready {
                continue;
            }
            let head = &mut heads[i];
            head.window.client.receive().unwrap();
            if done[i] || !head.presented() {
                continue;
            }
            deadline = Instant::now() + TIMEOUT;
            if i == 0
                && let Some(subscriber) = subscriber.as_mut()
            {
                subscriber.pulse(host);
                scrolls += 1;
                if scrolls.is_multiple_of(11) {
                    capture(host, head.id % 2 == 1);
                    captures += 1;
                }
            }
            done[i] = head.id == end;
            if !done[i] {
                head.submit(host, workspace);
            }
        }
    }
    (scrolls, captures)
}
