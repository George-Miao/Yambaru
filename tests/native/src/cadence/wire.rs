use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{wl_buffer, wl_callback, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1 as params, zwp_linux_dmabuf_v1 as dma,
};
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use yambaru_harness::{ClientEvent, XdgClient};

use super::Stamp;
use super::buffers::{Buffers, Frame, Pattern};
use super::gbm::{RenderNode, XRGB8888};

pub(super) struct Client {
    xdg: XdgClient,
    queue: EventQueue<State>,
    state: State,
    callbacks: Callbacks,
    size: Size,
    buffers: Buffers,
    deadline: Instant,
}

#[derive(Default)]
pub(super) struct State {
    shm: Option<wl_shm::WlShm>,
    dma: Option<dma::ZwpLinuxDmabufV1>,
    linear_xrgb: bool,
    import_failed: bool,
    viewporter: Option<wp_viewporter::WpViewporter>,
    presentation: Option<wp_presentation::WpPresentation>,
    clock: bool,
    busy: [bool; 3],
    framed: Option<u32>,
    feedback: Option<io::Result<Stamp>>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Size {
    width: i32,
    height: i32,
    scale: u32,
}

impl Size {
    fn update(&mut self, events: &[ClientEvent]) -> io::Result<()> {
        for &event in events {
            match event {
                ClientEvent::Configure { width, height, .. } => {
                    // Zero leaves that axis up to the client.
                    if width != 0 {
                        self.width = width;
                    }
                    if height != 0 {
                        self.height = height;
                    }
                }
                ClientEvent::PreferredScale(scale) => self.scale = scale,
                ClientEvent::Close => return Err(io::Error::other("unexpected XDG close")),
                _ => {}
            }
        }
        Ok(())
    }

    fn pixels(self, logical: i32) -> io::Result<i32> {
        i32::try_from((i64::from(logical) * i64::from(self.scale) + 60) / 120)
            .map_err(io::Error::other)
    }
}

impl Client {
    pub fn connect(
        socket: &Path,
        node: Option<RenderNode<'_>>,
        deadline: Instant,
    ) -> io::Result<Self> {
        let mut xdg = XdgClient::connect(socket, "Cadence")?;
        if xdg.surface().version() < 4 {
            return Err(io::Error::other("cadence requires wl_surface v4"));
        }
        xdg.set_app_id("yambaru-cadence");
        let mut queue = xdg.connection().new_event_queue();
        let qh = queue.handle();
        xdg.connection().display().get_registry(&qh, node.is_some());
        let mut size = Size {
            width: 800,
            height: 480,
            scale: 0,
        };
        size.update(xdg.roundtrip()?)?;
        let mut state = State::default();
        queue
            .dispatch_pending(&mut state)
            .map_err(io::Error::other)?;
        let viewporter = state
            .viewporter
            .take()
            .ok_or_else(|| io::Error::other("missing wp_viewporter"))?;
        while xdg.pending_configure().is_none() {
            size.update(xdg.dispatch_until(deadline)?)?;
        }
        // Placement and preferred scale may only settle on the first map.
        // Exclude that frame from both workloads.
        let initial = xdg.commit(size.width, size.height)?;
        let mut mapped = false;
        while !mapped || size.scale == 0 {
            let events = xdg.dispatch_until(deadline)?;
            mapped |= events.contains(&ClientEvent::Frame(initial));
            size.update(events)?;
        }
        queue
            .dispatch_pending(&mut state)
            .map_err(io::Error::other)?;
        let viewport = viewporter.get_viewport(xdg.surface(), &qh, ());
        viewport.set_destination(size.width, size.height);
        let pattern = Pattern::new(size.pixels(size.width)?, size.pixels(size.height)?)?;
        let buffers = if let Some(node) = node {
            // The registry binds precede the initial map, so its frame callback
            // orders all v3 modifier events before this check.
            let dma = state
                .dma
                .take()
                .ok_or_else(|| io::Error::other("missing zwp_linux_dmabuf_v1 v3"))?;
            if !state.linear_xrgb {
                return Err(io::Error::other("missing explicit LINEAR XR24 support"));
            }
            let buffers = pattern.dmabuf(&dma, &qh, node, deadline)?;
            dma.destroy();
            buffers
        } else {
            let shm = state
                .shm
                .take()
                .ok_or_else(|| io::Error::other("missing wl_shm"))?;
            pattern.shm(&shm, &qh)?
        };
        Ok(Self {
            xdg,
            queue,
            state,
            callbacks: Callbacks::default(),
            size,
            buffers,
            deadline,
        })
    }

    pub fn source(&self) -> &'static str {
        if self.state.presentation.is_some() {
            "wp_presentation"
        } else {
            "wl_callback"
        }
    }

    // Only after the report is frozen. A stale live counter needs two new
    // flips; neither belongs to the measured presentation intervals.
    pub fn refresh_interval(&mut self, deadline: Instant) -> io::Result<()> {
        self.deadline = deadline;
        self.present(Frame::Small)?;
        self.present(Frame::Base)?;
        Ok(())
    }

    pub fn present(&mut self, frame: Frame) -> io::Result<Stamp> {
        // Wait only for the buffer being reused, never for the current one.
        while self.state.busy[frame as usize] {
            self.dispatch()?;
        }
        self.xdg.ack_configure();
        let surface = self.xdg.surface();
        let qh = self.queue.handle();
        self.buffers.attach(surface, frame);
        self.state.busy[frame as usize] = true;
        self.state.framed = None;
        surface.frame(&qh, ());
        if let Some(presentation) = &self.state.presentation {
            presentation.feedback(surface, &qh, ());
        }
        surface.commit();
        self.queue.flush().map_err(io::Error::other)?;
        // Never substitute a callback for lost or discarded feedback.
        if self.state.presentation.is_some() {
            while self.state.feedback.is_none() || self.state.framed.is_none() {
                self.dispatch()?;
                if let Some(Err(_)) = self.state.feedback {
                    break;
                }
            }
            return self.state.feedback.take().expect("completed feedback");
        }
        while self.state.framed.is_none() {
            self.dispatch()?;
        }
        let mut outputs = self.xdg.outputs().values();
        let Some(refresh) = outputs.next().and_then(|out| out.refresh_mhz) else {
            return Err(io::Error::other("missing native refresh"));
        };
        if outputs.next().is_some() || refresh <= 0 {
            return Err(io::Error::other("expected a single fixed-rate output"));
        }
        let refresh_ns =
            u32::try_from(1_000_000_000_000 / refresh as u64).map_err(io::Error::other)?;
        Ok(Stamp {
            time: self.callbacks.advance(self.state.framed.unwrap()),
            refresh_ns,
        })
    }

    fn dispatch(&mut self) -> io::Result<()> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?;
        if let Some(guard) = self.queue.prepare_read() {
            let mut fds = [PollFd::from_borrowed_fd(
                guard.connection_fd(),
                PollFlags::IN,
            )];
            let timeout = Timespec::try_from(remaining).map_err(io::Error::other)?;
            match poll(&mut fds, Some(&timeout)) {
                Ok(0) => return Err(io::ErrorKind::TimedOut.into()),
                Err(rustix::io::Errno::INTR) => return Ok(()),
                Err(error) => return Err(error.into()),
                Ok(_) => {}
            }
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(io::Error::other)?;
        if self.state.import_failed {
            return Err(io::Error::other("cadence DMA-BUF import failed"));
        }
        let mut size = self.size;
        size.update(self.xdg.dispatch_pending()?)?;
        if size != self.size {
            return Err(io::Error::other(
                "cadence surface resized during measurement",
            ));
        }
        Ok(())
    }
}

delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: wl_shm_pool::WlShmPool);
delegate_noop!(State: wp_viewporter::WpViewporter);
delegate_noop!(State: wp_viewport::WpViewport);

impl Dispatch<wl_registry::WlRegistry, bool> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        &dmabuf: &bool,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_shm" if !dmabuf => state.shm = Some(registry.bind(name, 1, qh, ())),
            "zwp_linux_dmabuf_v1" if dmabuf && version >= 3 && state.dma.is_none() => {
                state.dma = Some(registry.bind(name, 3, qh, ()))
            }
            "wp_viewporter" => state.viewporter = Some(registry.bind(name, 1, qh, ())),
            "wp_presentation" => state.presentation = Some(registry.bind(name, 1, qh, ())),
            _ => {}
        }
    }
}

impl Dispatch<dma::ZwpLinuxDmabufV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &dma::ZwpLinuxDmabufV1,
        event: dma::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let dma::Event::Modifier {
            format: XRGB8888,
            modifier_hi: 0,
            modifier_lo: 0,
        } = event
        {
            state.linear_xrgb = true;
        }
    }
}

impl Dispatch<params::ZwpLinuxBufferParamsV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &params::ZwpLinuxBufferParamsV1,
        event: params::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let params::Event::Failed = event {
            state.import_failed = true;
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, Frame> for State {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        &frame: &Frame,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.busy[frame as usize] = false;
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { callback_data } = event {
            state.framed = Some(callback_data);
        }
    }
}

impl Dispatch<wp_presentation::WpPresentation, ()> for State {
    fn event(
        state: &mut Self,
        _: &wp_presentation::WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { .. } = event {
            state.clock = true;
        }
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wp_presentation_feedback::Event;
        state.feedback = Some(match event {
            Event::Discarded => Err(io::Error::other("cadence frame discarded")),
            Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                ..
            } => {
                let sec = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                if !state.clock
                    || refresh == 0
                    || tv_nsec >= 1_000_000_000
                    || (sec == 0 && tv_nsec == 0)
                {
                    Err(io::Error::other("missing or invalid presentation timing"))
                } else {
                    Ok(Stamp {
                        time: Duration::new(sec, tv_nsec),
                        refresh_ns: refresh,
                    })
                }
            }
            _ => return,
        });
    }
}

// Yambaru's native Pixman workspace timestamps the visible, focused client's
// callbacks at the matching KMS flip, in wrapping milliseconds. The host
// checks the renderer and confirmed flips; this is not a general Wayland clock.
#[derive(Default)]
struct Callbacks {
    previous: Option<u32>,
    elapsed: Duration,
}

impl Callbacks {
    fn advance(&mut self, now: u32) -> Duration {
        if let Some(last) = self.previous.replace(now) {
            self.elapsed += Duration::from_millis(now.wrapping_sub(last).into());
        }
        self.elapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn millisecond_rollover_preserves_an_interval() {
        let mut clock = Callbacks::default();
        let before = clock.advance(u32::MAX - 6);
        assert_eq!(clock.advance(10) - before, Duration::from_millis(17));
    }
}
