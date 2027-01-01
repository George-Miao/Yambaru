use std::{
    fs::File,
    io,
    os::{fd::AsFd, unix::fs::FileExt},
    path::Path,
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{MemfdFlags, memfd_create},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::WaylandError,
    delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_subcompositor,
        wl_subsurface, wl_surface,
    },
};
use wayland_protocols::{
    wp::{
        linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        linux_explicit_synchronization::zv1::client::zwp_linux_explicit_synchronization_v1::ZwpLinuxExplicitSynchronizationV1,
        presentation_time::client::{wp_presentation, wp_presentation_feedback},
        tearing_control::v1::client::{
            wp_tearing_control_manager_v1::WpTearingControlManagerV1,
            wp_tearing_control_v1::WpTearingControlV1,
        },
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel},
};
use yambaru_harness::{ClientEvent, XdgClient};

pub mod color;
mod dmabuf;
mod fence;
pub mod patches;

pub use dmabuf::DmaBuffer;

pub const TIMEOUT: Duration = Duration::from_secs(8);
const SIDE: i32 = 128;
const SMALL: [u32; 2] = [SIDE as u32; 2];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    Window(ClientEvent),
    Release(u32),
    Immediate(u32),
    Frame(u32, u32),
    Output(u32, u32),
    Displayed {
        id: u32,
        time: Duration,
        sequence: u64,
        refresh: u32,
        flags: u32,
    },
    Discarded(u32),
    ImportFailed,
    Description(u32, Option<u32>),
    Configured(u32),
}

#[derive(Default)]
struct State {
    events: Vec<Event>,
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    colors: color::Capabilities,
    presentation: Option<wp_presentation::WpPresentation>,
    tearing: Option<WpTearingControlManagerV1>,
    clock: Option<u32>,
    dma: Option<ZwpLinuxDmabufV1>,
    explicit: Option<ZwpLinuxExplicitSynchronizationV1>,
    linear_rgb: bool,
    linear_argb: bool,
    syncobj: bool,
}

pub struct Client {
    pub(crate) window: XdgClient,
    queue: EventQueue<State>,
    state: State,
}

struct Layout {
    offset: u32,
    width: i32,
    height: i32,
    stride: i32,
    bytes: i32,
}

impl Layout {
    fn new([width, height]: [u32; 2]) -> Self {
        assert!(width > 0 && height > 0);
        let width = i32::try_from(width).unwrap();
        let height = i32::try_from(height).unwrap();
        let stride = width.checked_mul(4).expect("row exceeds Wayland stride");
        let bytes = stride.checked_mul(height).expect("image exceeds SHM pool");
        Self {
            offset: 0,
            width,
            height,
            stride,
            bytes,
        }
    }
}

pub struct Buffer {
    proxy: wl_buffer::WlBuffer,
    file: File,
    layout: Layout,
}

impl Buffer {
    pub fn paint(&self, bgra: [u8; 4]) {
        self.repeat(&[bgra; 1024]);
    }

    pub fn mark(&self, [x, y]: [i32; 2], bgra: [u8; 4]) {
        assert!((0..self.layout.width).contains(&x) && (0..self.layout.height).contains(&y));
        let offset = (y * self.layout.stride + x * 4) as u64;
        self.file
            .write_all_at(&bgra, u64::from(self.layout.offset) + offset)
            .unwrap();
    }

    /// Make the origin, row pitch and channel order visible to a display CRC.
    pub fn mark_corners(&self) {
        let right = self.layout.width - 1;
        let bottom = self.layout.height - 1;
        self.mark([0, 0], [31, 127, 251, 255]);
        self.mark([right, 0], [240, 16, 96, 255]);
        self.mark([0, bottom], [127, 255, 19, 255]);
        self.mark([right, bottom], [32, 173, 66, 255]);
    }

    fn rows(&self, row: [[u8; 4]; SIDE as usize]) {
        self.repeat(&row);
    }

    fn repeat(&self, pixels: &[[u8; 4]]) {
        let block = pixels.as_flattened();
        let len = self.layout.bytes as usize;
        for offset in (0..len).step_by(block.len()) {
            let count = block.len().min(len - offset);
            self.file
                .write_all_at(
                    &block[..count],
                    u64::from(self.layout.offset) + offset as u64,
                )
                .unwrap();
        }
    }

    fn attach(&self, surface: &wl_surface::WlSurface) {
        surface.attach(Some(&self.proxy), 0, 0);
        surface.damage(0, 0, self.layout.width, self.layout.height);
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.proxy.destroy();
    }
}

pub struct Transient {
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    role: xdg_toplevel::XdgToplevel,
}

impl Transient {
    pub fn surface_id(&self) -> u32 {
        self.surface.id().protocol_id()
    }

    pub fn set_parent(&self, parent: Option<&Self>) {
        self.role.set_parent(parent.map(|p| &p.role));
    }

    pub fn unmap(&self) {
        self.surface.attach(None, 0, 0);
        self.surface.commit();
    }
}

impl Drop for Transient {
    fn drop(&mut self) {
        self.role.destroy();
        self.xdg.destroy();
        self.surface.destroy();
    }
}

pub struct Child {
    surface: wl_surface::WlSurface,
    role: wl_subsurface::WlSubsurface,
}

impl Child {
    /// Synchronized subsurface: these pixels latch at the parent's next commit.
    pub fn attach(&self, buffer: &Buffer) {
        buffer.attach(&self.surface);
        self.surface.commit();
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.role.destroy();
        self.surface.destroy();
    }
}

impl Client {
    pub fn connect(socket: &Path, name: &str) -> Self {
        Self::open(socket, name, None)
    }

    pub fn connect_app(socket: &Path, name: &str, app: &str) -> Self {
        Self::open(socket, name, Some(app))
    }

    fn open(socket: &Path, name: &str, app: Option<&str>) -> Self {
        let mut client = Self::configured(socket, name, app).unwrap();
        client.window.commit(SIDE, SIDE).unwrap();
        client
    }

    pub(crate) fn configured(socket: &Path, name: &str, app: Option<&str>) -> io::Result<Self> {
        let window = XdgClient::connect(socket, name)?;
        if let Some(id) = app {
            window.set_app_id(id);
        }
        let queue = window.connection().new_event_queue();
        window
            .connection()
            .display()
            .get_registry(&queue.handle(), ());
        let mut client = Self {
            window,
            queue,
            state: State::default(),
        };
        client.roundtrip()?;
        client.wait_for(|e| matches!(e, Event::Window(ClientEvent::Configure { .. })))?;
        client.roundtrip()?;
        if client.state.presentation.is_none() || client.state.clock.is_none() {
            return Err(io::Error::other("missing wp_presentation or clock"));
        }
        Ok(client)
    }

    pub(crate) fn check_clock(&self) {
        assert_eq!(self.state.clock, Some(libc::CLOCK_MONOTONIC as u32));
    }

    pub fn check_software_globals(&self) {
        self.check_clock();
        assert!(
            self.state.explicit.is_some(),
            "missing Linux explicit synchronization"
        );
        assert!(
            !self.state.syncobj,
            "software output advertised DRM syncobj"
        );
        assert!(
            self.state.linear_rgb,
            "missing LINEAR XRGB8888 DMA-BUF modifier"
        );
        assert!(
            self.state.linear_argb,
            "missing LINEAR ARGB8888 DMA-BUF modifier"
        );
    }

    pub fn surface_id(&self) -> u32 {
        self.window.surface().id().protocol_id()
    }

    pub fn tearing_control(&self) -> WpTearingControlV1 {
        self.state
            .tearing
            .as_ref()
            .expect("missing wp_tearing_control_manager_v1")
            .get_tearing_control(self.window.surface(), &self.queue.handle(), ())
    }

    pub fn set_app_id(&self, id: &str) {
        self.window.set_app_id(id);
    }

    pub fn transient(&mut self, app: &str) -> Transient {
        let qh = self.queue.handle();
        let (shell, parent) = self.window.shell();
        let surface = self
            .state
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let xdg = shell.get_xdg_surface(&surface, &qh, ());
        let role = xdg.get_toplevel(&qh, ());
        role.set_parent(Some(parent));
        let dialog = Transient { surface, xdg, role };
        self.configure_transient(&dialog, app);
        dialog
    }

    pub fn configure_transient(&mut self, dialog: &Transient, app: &str) {
        let event = Event::Configured(dialog.xdg.id().protocol_id());
        // A mapped dialog may have received additional (already acknowledged)
        // configures before unmapping. Wait for the new initial configure.
        self.state.events.retain(|e| *e != event);
        dialog.role.set_app_id(app.to_owned());
        dialog.surface.commit();
        self.queue.flush().unwrap();
        self.expect(event);
    }

    pub fn child(&self, x: i32, y: i32) -> Child {
        let qh = self.queue.handle();
        let surface = self
            .state
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let role = self.state.subcompositor.as_ref().unwrap().get_subsurface(
            &surface,
            self.window.surface(),
            &qh,
            (),
        );
        role.set_position(x, y);
        Child { surface, role }
    }

    pub fn shm(&self, id: u32) -> Buffer {
        self.shm_format(id, wl_shm::Format::Xrgb8888)
    }

    pub fn shm_plane(&self, id: u32, size: [u32; 2], bgra: [u8; 4]) -> Buffer {
        let buffer = self.shm_buffer(id, size, wl_shm::Format::Xrgb8888);
        buffer.paint(bgra);
        buffer
    }

    fn shm_format(&self, id: u32, format: wl_shm::Format) -> Buffer {
        self.shm_buffer(id, SMALL, format)
    }

    fn shm_buffer(&self, id: u32, size: [u32; 2], format: wl_shm::Format) -> Buffer {
        let layout = Layout::new(size);
        let file = storage(layout.bytes as u64);
        let qh = self.queue.handle();
        let pool =
            self.state
                .shm
                .as_ref()
                .unwrap()
                .create_pool(file.as_fd(), layout.bytes, &qh, ());
        let proxy = pool.create_buffer(
            0,
            layout.width,
            layout.height,
            layout.stride,
            format,
            &qh,
            id,
        );
        pool.destroy();
        Buffer {
            proxy,
            file,
            layout,
        }
    }

    pub fn commit(&mut self, buffer: &Buffer, id: u32) {
        self.commit_surface(self.window.surface(), buffer, id)
            .unwrap();
    }

    pub fn commit_transient(&self, transient: &Transient, buffer: &Buffer, id: u32) {
        self.commit_surface(&transient.surface, buffer, id).unwrap();
    }

    fn commit_surface(
        &self,
        surface: &wl_surface::WlSurface,
        buffer: &Buffer,
        id: u32,
    ) -> io::Result<()> {
        let qh = self.queue.handle();
        buffer.attach(surface);
        surface.frame(&qh, id);
        self.state
            .presentation
            .as_ref()
            .unwrap()
            .feedback(surface, &qh, id);
        surface.commit();
        self.queue.flush().map_err(io::Error::other)
    }

    pub fn unmap(&mut self) {
        let surface = self.window.surface();
        surface.attach(None, 0, 0);
        surface.commit();
        self.sync();
    }

    pub fn sync(&mut self) {
        self.roundtrip().unwrap();
    }

    fn roundtrip(&mut self) -> io::Result<()> {
        self.state
            .events
            .extend(self.window.roundtrip()?.iter().copied().map(Event::Window));
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(io::Error::other)?;
        self.queue.flush().map_err(io::Error::other)
    }

    pub fn events(&self) -> &[Event] {
        &self.state.events
    }

    pub fn expect(&mut self, expected: Event) {
        self.take(|event| event == expected);
    }

    pub fn take(&mut self, matches: impl Fn(Event) -> bool) -> Event {
        self.wait_for(matches).unwrap()
    }

    fn wait_for(&mut self, matches: impl Fn(Event) -> bool) -> io::Result<Event> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(index) = self.state.events.iter().copied().position(&matches) {
                return Ok(self.state.events.remove(index));
            }
            let mut fds = [PollFd::new(self.window.connection(), PollFlags::IN)];
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero()
                || poll(&mut fds, Some(&Timespec::try_from(remaining).unwrap()))? == 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("wire event timeout: {:?}", self.events()),
                ));
            }
            self.receive()?;
        }
    }

    /// Consume everything already flushed without asking the server to
    /// process another event. Used at a real accepted-but-not-retired flip.
    pub fn drain_available(&mut self) {
        loop {
            self.receive().unwrap();
            let mut fds = [PollFd::new(self.window.connection(), PollFlags::IN)];
            if poll(&mut fds, Some(&Timespec::default())).unwrap() == 0 {
                return;
            }
            assert_eq!(fds[0].revents(), PollFlags::IN);
        }
    }

    pub(crate) fn receive(&mut self) -> io::Result<()> {
        if let Some(guard) = self.queue.prepare_read() {
            // Backend-only messages (such as delete_id) can leave the
            // nonblocking read with no application event despite POLLIN.
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(io::Error::other)?;
        self.state.events.extend(
            self.window
                .dispatch_pending()?
                .iter()
                .copied()
                .map(Event::Window),
        );
        Ok(())
    }

    pub fn close(self) -> Vec<Event> {
        let Self {
            window,
            mut queue,
            mut state,
        } = self;
        window.close().unwrap();
        queue.dispatch_pending(&mut state).unwrap();
        state.events
    }
}

fn storage(bytes: u64) -> File {
    let file = File::from(
        memfd_create(
            "wire-buffer",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .unwrap(),
    );
    file.set_len(bytes).unwrap();
    file
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, 1, qh, ())),
                "wl_subcompositor" => state.subcompositor = Some(registry.bind(name, 1, qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "wp_presentation" => {
                    state.presentation = Some(registry.bind(name, version.min(2), qh, ()))
                }
                "wp_tearing_control_manager_v1" => {
                    state.tearing = Some(registry.bind(name, 1, qh, ()))
                }
                "zwp_linux_dmabuf_v1" if version >= 3 => {
                    state.dma = Some(registry.bind(name, 3, qh, ()))
                }
                "zwp_linux_explicit_synchronization_v1" => {
                    state.explicit = Some(registry.bind(name, 1, qh, ()))
                }
                "wp_linux_drm_syncobj_manager_v1" => state.syncobj = true,
                "wp_color_manager_v1" => {
                    state.colors.manager = Some(registry.bind(name, 1, qh, ()))
                }
                "wp_color_representation_manager_v1" => {
                    state.colors.representation = Some(registry.bind(name, 1, qh, ()))
                }
                _ => (),
            }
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
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.clock = Some(clk_id);
        }
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, u32> for State {
    fn event(
        state: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        &id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wp_presentation_feedback::Event as Feedback;
        state.events.push(match event {
            Feedback::SyncOutput { output } => Event::Output(id, *output.data::<u32>().unwrap()),
            Feedback::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                seq_hi,
                seq_lo,
                flags,
            } => {
                assert!(tv_nsec < 1_000_000_000);
                Event::Displayed {
                    id,
                    time: Duration::new(join(tv_sec_hi, tv_sec_lo), tv_nsec),
                    sequence: join(seq_hi, seq_lo),
                    refresh,
                    flags: flags.into(),
                }
            }
            Feedback::Discarded => Event::Discarded(id),
            _ => return,
        });
    }
}

fn join(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

impl Dispatch<wl_callback::WlCallback, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        &id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { callback_data } = event {
            state.events.push(Event::Frame(id, callback_data));
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        &id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.events.push(Event::Release(id));
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(
        state: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            state.events.push(Event::Configured(xdg.id().protocol_id()));
        }
    }
}

delegate_noop!(State: WpTearingControlManagerV1);
delegate_noop!(State: WpTearingControlV1);
delegate_noop!(State: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(State: wl_compositor::WlCompositor);
delegate_noop!(State: wl_subcompositor::WlSubcompositor);
delegate_noop!(State: wl_subsurface::WlSubsurface);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
