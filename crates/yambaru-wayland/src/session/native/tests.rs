use std::io;

use wayland_client::protocol::{wl_callback, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_server::ListeningSocket;

use super::super::tests::{Client, attach};
use super::super::{Target, TestInput};
use super::Session;
use crate::native::Event;

mod contact_focus;
mod density;
mod desktop;
mod icon;
mod restore;
mod touch;
mod workspace;

const HEAD: usize = 0;

fn ms(time: u32) -> std::time::Duration {
    std::time::Duration::from_millis(time.into())
}

#[derive(Default)]
struct Frames(Vec<(u32, u32)>);

impl Dispatch<wl_callback::WlCallback, u32> for Frames {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { callback_data } = event {
            state.0.push((*id, callback_data));
        }
    }
}

#[repr(align(4))]
struct Slot([u8; 400 * 64]);

// Use actual SHM, XDG and callback resources. Drive the presentation boundary
// directly so a test can put commits between submit and flip without DRM.
struct Fixture {
    session: Session,
    conn: Connection,
    frames: EventQueue<Frames>,
    queue: EventQueue<Client>,
    client: Client,
    surface: wl_surface::WlSurface,
    slot: Slot,
    canvas: Option<smithay::reexports::pixman::Image<'static, 'static>>,
    _runtime: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self::with_session(|listener| {
            Session::new(
                listener,
                Target::Virtual {
                    width: 96,
                    height: 64,
                },
                || {},
            )
            .unwrap()
        })
    }

    fn with_session(create: impl FnOnce(ListeningSocket) -> Session) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let listener = ListeningSocket::bind_absolute(dir.path().join("native")).unwrap();
        let mut session = create(listener);
        session.state.native = true;
        let file = tempfile::tempfile().unwrap();
        file.set_len(16384).unwrap();
        let (conn, queue, client, surface) = attach(&mut session, &file);
        if session.state.pointer_inside {
            session.input(TestInput::Motion(20.0, 20.0, 1));
        }
        let frames = conn.new_event_queue();
        Self {
            session,
            conn,
            frames,
            queue,
            client,
            surface,
            slot: Slot([0x5a; 400 * 64]),
            canvas: None,
            _runtime: dir,
        }
    }

    fn dispatch(&mut self) {
        self.conn.flush().unwrap();
        self.session
            .server
            .dispatch(&mut self.session.state)
            .unwrap();
        self.session.server.display.flush_clients().unwrap();
    }

    fn commit(&mut self, id: u32, x: i32) {
        self.session.input(TestInput::Position {
            client: 1,
            surface: self.surface.id().protocol_id(),
            x,
            y: 0,
        });
        self.surface.frame(&self.frames.handle(), id);
        self.surface.commit();
        self.dispatch();
    }

    fn draw(&mut self) {
        let slot = &mut self.slot;
        let state = &mut self.session.state;
        let output = state.space.outputs().next().unwrap().clone();
        let size = output.current_mode().unwrap().size;
        let id = state
            .heads
            .iter()
            .find(|head| head.output == output)
            .unwrap()
            .id;
        super::slot::Slot::new(&mut slot.0, size.w, size.h, 400)
            .unwrap()
            .draw(
                state,
                &mut self.session.renderer,
                id,
                &output,
                &mut self.canvas,
            )
            .unwrap();
        assert!(
            slot.0
                .as_chunks::<400>()
                .0
                .iter()
                .all(|row| row[384..] == [0x5a; 16])
        );
    }

    fn submit(&mut self, generation: u64, frame: u64) {
        self.draw();
        assert!(
            self.session
                .state
                .submitted(HEAD, generation, frame, Ok(true))
                .unwrap()
        );
    }

    fn done(&mut self) -> Vec<u32> {
        self.timestamps().into_iter().map(|(id, _)| id).collect()
    }

    fn timestamps(&mut self) -> Vec<(u32, u32)> {
        // The final sync bounds the callback set even when it is empty.
        self.conn.display().sync(&self.frames.handle(), 0);
        self.dispatch();
        let mut frames = Frames::default();
        self.frames.prepare_read().unwrap().read().unwrap();
        self.frames.dispatch_pending(&mut frames).unwrap();
        assert_eq!(frames.0.pop().map(|(id, _)| id), Some(0));
        frames.0
    }
}

#[test]
fn refused_software_frame_waits_one_refresh_without_blocking_its_peer() {
    let mut f = Fixture::new();
    f.commit(1, 48);
    f.draw();
    let state = &mut f.session.state;
    state.output(1, (96, 0).into(), 1.0, (96, 64));
    let start = std::time::Instant::now();
    assert!(!state.submitted(HEAD, 1, 1, Ok(false)).unwrap());
    let retry = state.software_wake(HEAD);
    assert!(retry >= start + std::time::Duration::from_nanos(1_000_000_000 / 60));
    assert!(state.software_wake(1) <= start);
    assert!(state.submitted(1, 2, 1, Ok(true)).unwrap());
    assert!(state.flipped(2, 1, ms(1)));
    assert_eq!(state.software_wake(HEAD), retry);
    assert_eq!(f.done(), []);
    f.submit(1, 1);
    assert!(f.session.state.flipped(1, 1, ms(2)));
    assert!(f.session.state.software_wake(HEAD) <= start);
    assert_eq!(f.done(), [1]);
}

#[test]
fn failed_submission_and_late_commit_preserve_the_presented_scene() {
    let mut f = Fixture::new();
    f.commit(1, 48);
    f.draw();
    assert!(!f.session.state.submitted(HEAD, 1, 1, Ok(false)).unwrap());
    f.draw();
    let error = f
        .session
        .state
        .submitted(HEAD, 1, 1, Err(io::ErrorKind::BrokenPipe.into()))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert!(f.session.state.dirty);
    assert!(f.session.state.pointer.current_focus().is_some());
    assert_eq!(f.done(), []);

    f.submit(1, 1);
    f.commit(2, 0);
    assert!(!f.session.state.flipped(2, 1, ms(1)));
    assert!(!f.session.state.flipped(1, 2, ms(2)));
    assert!(f.session.state.pointer.current_focus().is_some());
    assert_eq!(f.done(), []);
    assert!(f.session.state.flipped(1, 1, ms(1)));
    assert!(f.session.state.pointer.current_focus().is_none());
    assert!(f.session.state.dirty);
    assert_eq!(f.done(), [1]);
    f.submit(1, 2);
    assert!(f.session.state.flipped(1, 2, ms(2)));
    assert!(f.session.state.pointer.current_focus().is_some());
    assert_eq!(f.done(), [2]);
}

#[test]
fn rejected_software_flip_keeps_visible_input_and_releases_callbacks_only_on_replug() {
    let mut f = Fixture::new();
    f.commit(1, 0);
    f.submit(1, 10);
    assert!(f.session.state.flipped(1, 10, ms(10)));
    assert_eq!(f.done(), [1]);
    f.commit(2, 48);
    f.submit(1, 11);
    let state = &mut f.session.state;
    state.output(1, (96, 0).into(), 1.0, (96, 64));
    state.submitted(1, 2, 12, Ok(true)).unwrap();
    assert!(!state.discard_scanout(1, 10));
    assert!(!state.discard_scanout(2, 11));
    assert!(state.discard_scanout(1, 11));
    assert!(!state.discard_scanout(1, 11));
    assert!(state.head(HEAD).queued.key.is_none());
    assert!(state.head(HEAD).queued.layers.is_empty());
    assert!(!state.flipped(1, 11, ms(11)));
    assert!(state.flipped(2, 12, ms(12)));
    assert!(state.pointer.current_focus().is_some());
    assert_eq!(f.done(), []);

    f.session.state.remove_output(1);
    f.session.state.retire_scanout(HEAD);
    f.session.state.output(HEAD, (0, 0).into(), 1.0, (96, 64));
    f.submit(3, 13);
    assert!(!f.session.state.discard_scanout(1, 11));
    assert!(f.session.state.flipped(3, 13, ms(13)));
    f.session.state.enter_scanout();
    assert!(f.session.state.pointer.current_focus().is_none());
    assert_eq!(f.done(), [2]);
}

#[test]
fn unplug_cancels_grabs_and_replug_retires_callbacks_on_the_new_flip() {
    let mut f = Fixture::new();
    let focus = f.session.state.focus_id().unwrap();
    f.session.input(TestInput::Button(0x110, true, 2));
    assert!(f.session.state.grabbed());
    f.commit(1, 0);
    f.submit(3, 41);
    f.session.state.retire_scanout(HEAD);
    assert!(!f.session.state.grabbed());
    assert_eq!(f.session.state.focus_id(), None);
    assert!(f.session.state.pointer.current_focus().is_none());
    assert!(!f.session.state.flipped(3, 41, ms(41)));
    assert_eq!(f.done(), []);

    let original = f.session.state.pointer.current_location();
    f.session.state.native_event(Event::Motion {
        delta: (10.0, 8.0),
        raw: (3.0, 2.0),
        time_us: 5000,
    });
    f.session.state.native_event(Event::Button {
        device: 1,
        code: 0x110,
        down: true,
        time: 6,
        cancelled: false,
    });
    assert_eq!(f.session.state.pointer.current_location(), original);
    assert!(!f.session.state.grabbed());
    f.session.state.output(HEAD, (0, 0).into(), 1.0, (96, 64));
    f.submit(4, 42);
    assert!(!f.session.state.flipped(3, 41, ms(41)));
    assert_eq!(f.done(), []);
    assert!(f.session.state.flipped(4, 42, ms(42)));
    f.session.state.enter_scanout();
    assert_eq!(f.session.state.focus_id(), Some(focus));
    assert!(f.session.state.pointer.current_focus().is_some());
    assert_eq!(f.done(), [1]);
}

#[test]
fn outputless_start_and_loss_before_first_flip_keep_client_input_inactive() {
    let mut f = Fixture::with_session(|listener| {
        let mut session = Session::create(listener, "seat0", || {}).unwrap();
        session.state.pointer_inside = false;
        session.state.keyboard_active = false;
        session
    });
    f.commit(1, 0);
    assert_eq!(f.session.deadline(), None);
    assert_eq!(f.session.state.focus_id(), None);
    assert_eq!(f.done(), []);

    f.session.state.output(HEAD, (0, 0).into(), 1.0, (96, 64));
    f.submit(1, 1);
    f.session.state.retire_scanout(HEAD);
    f.session.state.native_event(Event::Key {
        device: 1,
        cancelled: false,
        code: 30,
        down: true,
        time: 20,
    });
    assert!(f.session.state.keyboard.pressed_keys().is_empty());
    assert!(!f.session.state.flipped(1, 1, ms(1)));
    assert_eq!(f.done(), []);

    f.session.state.output(HEAD, (0, 0).into(), 1.0, (96, 64));
    f.submit(2, 2);
    assert_eq!(f.session.state.focus_id(), None);
    assert!(f.session.state.flipped(2, 2, ms(2)));
    f.session.state.enter_scanout();
    assert!(f.session.state.focus_id().is_some());
    assert!(f.session.state.pointer.current_focus().is_some());
    assert_eq!(f.done(), [1]);
}

#[test]
fn replug_recovers_only_unreachable_windows_and_keeps_their_new_origins() {
    let mut f = Fixture::new();
    let focus = f.session.state.focus_id().unwrap();
    f.commit(1, 64);
    f.submit(1, 1);
    assert!(f.session.state.flipped(1, 1, ms(1)));
    assert!(f.session.state.layer_at((72.0, 8.0).into()).is_some());
    assert_eq!(f.done(), [1]);

    for (generation, width, expected) in [(2, 48, 0), (3, 96, 0), (4, 48, 40)] {
        if generation == 4 {
            f.session.input(TestInput::Position {
                client: 1,
                surface: f.surface.id().protocol_id(),
                x: 40,
                y: 0,
            });
        }
        f.session.input(TestInput::Motion(92.0, 12.0, 4));
        f.session.state.retire_scanout(HEAD);
        f.surface.frame(&f.frames.handle(), generation);
        f.surface.commit();
        f.dispatch();
        f.session
            .state
            .output(HEAD, (0, 0).into(), 1.0, (width, 64));
        let id = u64::from(generation);
        f.submit(id, id);
        assert_eq!(f.session.state.focus_id(), None);
        assert!(f.session.state.pointer.current_focus().is_none());
        assert!(f.session.state.flipped(id, id, ms(generation)));
        f.session.state.enter_scanout();
        assert_eq!(f.session.state.focus_id(), Some(focus));
        assert!(f.session.state.pointer.current_location().x < f64::from(width));
        assert_eq!(f.session.state.layers[0].bounds.loc.x, expected);
        assert_eq!(f.done(), [generation]);
    }
}

#[test]
fn unmapping_while_a_flip_is_pending_does_not_restore_the_target() {
    let mut f = Fixture::new();
    f.commit(1, 0);
    f.submit(1, 1);
    f.surface.attach(None, 0, 0);
    f.surface.commit();
    f.dispatch();
    assert!(f.session.state.flipped(1, 1, ms(1)));
    assert_eq!(f.session.state.focus_id(), None);
    assert!(f.session.state.layer_at((20.0, 20.0).into()).is_none());
    assert_eq!(f.done(), []);
}
