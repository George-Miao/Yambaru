//! Image-copy v1 uses one frame object until its destruction, even after a
//! failed or completed capture. Only a validated capture occupies the single
//! compositor request slot. Inert sessions still obey the wire state machine.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use wayland_protocols::ext::image_capture_source::v1::server::ext_image_capture_source_v1::ExtImageCaptureSourceV1 as Image;
use wayland_protocols::ext::image_capture_source::v1::server::ext_output_image_capture_source_manager_v1 as outputs;
use wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_cursor_session_v1::{self as cursor, ExtImageCopyCaptureCursorSessionV1 as Cursor};
use wayland_protocols::ext::image_copy_capture::v1::server::{ext_image_copy_capture_frame_v1 as frame, ext_image_copy_capture_manager_v1 as manager, ext_image_copy_capture_session_v1 as stream};
use wayland_server::backend::ClientId;
use wayland_server::protocol::wl_buffer::WlBuffer;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum};

use super::{Capture, FailureReason, Manager, Outputs, Pending, Source, State, Stream, TIMEOUT, server};

impl GlobalDispatch<Outputs, ()> for State {
    fn can_view(client: Client, _: &()) -> bool {
        server::is_portal(&client)
    }

    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<Outputs>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl Dispatch<Outputs, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &Outputs,
        request: outputs::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let outputs::Request::CreateSource { source, output } = request {
            init.init(source, state.cast_source(client, &output));
        }
    }
}

impl Dispatch<Image, Option<Source>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Image,
        _: <Image as Resource>::Request,
        _: &Option<Source>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<Manager, ()> for State {
    fn can_view(client: Client, _: &()) -> bool {
        server::is_portal(&client)
    }

    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl Dispatch<Manager, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        manager: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::CreateSession {
                session,
                source,
                options,
            } => {
                let stream = init.init(session, AtomicBool::new(false));
                let WEnum::Value(options) = options else {
                    manager.post_error(manager::Error::InvalidOption, "invalid image copy option");
                    return;
                };
                let source = source.data::<Option<Source>>().and_then(Option::as_ref);
                state.start_cast(
                    client,
                    source,
                    stream,
                    options.contains(manager::Options::PaintCursors),
                );
            }
            manager::Request::CreatePointerCursorSession { session, .. } => {
                // No independent cursor or pointer metadata permission.
                init.init(session, AtomicBool::new(false));
            }
            _ => {}
        }
    }
}

impl Dispatch<Cursor, AtomicBool> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        cursor: &Cursor,
        request: cursor::Request,
        taken: &AtomicBool,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let cursor::Request::GetCaptureSession { session } = request {
            let stream = init.init(session, AtomicBool::new(false));
            if taken.swap(true, Ordering::Relaxed) {
                cursor.post_error(
                    cursor::Error::DuplicateSession,
                    "cursor session already requested",
                );
            } else {
                stream.stopped();
            }
        }
    }
}

struct Request {
    stream: Stream,
    attachment: Mutex<Attachment>,
}

enum Attachment {
    Open(Option<WlBuffer>),
    Captured,
}

impl Dispatch<Stream, AtomicBool> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        stream: &Stream,
        request: stream::Request,
        occupied: &AtomicBool,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let stream::Request::CreateFrame { frame } = request {
            init.init(
                frame,
                Request {
                    stream: stream.clone(),
                    attachment: Mutex::new(Attachment::Open(None)),
                },
            );
            if occupied.swap(true, Ordering::Relaxed) {
                stream.post_error(
                    stream::Error::DuplicateFrame,
                    "destroy the previous frame first",
                );
            }
        } else if matches!(request, stream::Request::Destroy)
            && let Some(grant) = state
                .cast
                .grant
                .as_ref()
                .filter(|grant| grant.stream == *stream)
            && let Some(head) = state
                .heads
                .iter_mut()
                .find(|head| head.id == grant.source.frame.head)
            && head.queued.key.is_some()
            && head.queued.cast == Some(super::Indicator::Active(grant.source.frame))
        {
            // Only the exact accepted submission may retire as an ordinary
            // receipt. Never redeem a revoked or still-rendering frame.
            head.queued.cast = Some(super::Indicator::Closed {
                epoch: state.cast.epoch,
            });
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, stream: &Stream, _: &AtomicBool) {
        if state
            .cast
            .grant
            .as_ref()
            .is_some_and(|grant| grant.stream == *stream)
        {
            state.end_cast();
        }
    }
}

impl Dispatch<Capture, Request> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        frame: &Capture,
        request: frame::Request,
        data: &Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, frame::Request::Destroy) {
            // Explicit destruction releases this buffer immediately. A peer
            // disconnect instead leaves it pending for the revocation wipe.
            if let Some(grant) = &mut state.cast.grant
                && grant
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.resource == *frame)
            {
                grant.pending = None;
                state.cast.paint = None;
            }
            return;
        }
        let mut attachment = data.attachment.lock().unwrap();
        let Attachment::Open(slot) = &mut *attachment else {
            frame.post_error(frame::Error::AlreadyCaptured, "capture already requested");
            return;
        };
        match request {
            frame::Request::AttachBuffer { buffer } => *slot = Some(buffer),
            frame::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                // We always overwrite and report the whole image. The v1
                // rectangle may extend beyond it; never sum untrusted edges.
                if x < 0 || y < 0 || width <= 0 || height <= 0 {
                    frame.post_error(
                        frame::Error::InvalidBufferDamage,
                        "invalid damage rectangle",
                    );
                }
            }
            frame::Request::Capture => {
                let Some(buffer) = slot.take() else {
                    frame.post_error(
                        frame::Error::NoBuffer,
                        "capture requires an attached buffer",
                    );
                    return;
                };
                *attachment = Attachment::Captured;
                drop(attachment);
                let Some(grant) = state
                    .cast
                    .grant
                    .as_mut()
                    .filter(|grant| grant.stream == data.stream)
                else {
                    frame.failed(FailureReason::Stopped);
                    return;
                };
                if !grant.source.size.accepts(&buffer) {
                    frame.failed(FailureReason::BufferConstraints);
                    return;
                }
                grant.pending = Some(Pending {
                    resource: frame.clone(),
                    buffer,
                    expires: Instant::now() + TIMEOUT,
                    rendering: false,
                });
            }
            _ => unreachable!("only version 1 is advertised"),
        }
    }

    fn destroyed(_: &mut Self, _: ClientId, _: &Capture, data: &Request) {
        data.stream
            .data::<AtomicBool>()
            .expect("image copy session")
            .store(false, Ordering::Relaxed);
    }
}
