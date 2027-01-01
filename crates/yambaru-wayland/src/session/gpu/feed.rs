//! The daemon one-shot and the portal each own a bounded readback queue.
//! Display and one-shot submission run first. A busy renderer costs at most
//! one retry per refresh, never a spin or a wait on the other queue's owner.

use std::io;

use yambaru_render::Error;

use super::export::{Job, pixels};
use super::plan::Evidence;
use super::{Head, Pipeline, State, Texture};
use crate::session::cast::Ticket;

pub(super) struct Feed {
    pub(super) job: Job,
    ticket: Ticket,
    evidence: Option<Evidence>,
}

impl Feed {
    // Hand a submitted resolve back to the real delivery path without
    // polling it first. A software driver can finish within one dispatch.
    #[cfg(all(test, feature = "test-input"))]
    pub(super) fn submitted(job: Job, ticket: Ticket, evidence: Evidence) -> Self {
        Self {
            job,
            ticket,
            evidence: Some(evidence),
        }
    }

    fn advance(
        &mut self,
        state: &mut State,
        heads: &[Head],
        cursor: &Texture,
        cli_waiting: bool,
    ) -> io::Result<bool> {
        if !state.cast_current(&self.ticket) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let head = heads
            .iter()
            .find(|head| head.id == self.ticket.head() && !head.stopped)
            .ok_or(io::ErrorKind::NotFound)?;
        let ready =
            self.job
                .dispatch(head.refresh, head.primary_in_use(), |target, deadline| {
                    // Once the one-shot lost admission, leave the next free
                    // slot for it, including between its refresh-paced retry
                    // deadlines.
                    if cli_waiting {
                        return Err(Error::Busy);
                    }
                    let (frame, evidence) =
                        head.capture_cast(state, target, deadline, cursor, &self.ticket)?;
                    self.evidence = Some(evidence);
                    Ok(frame)
                })?;
        let Some(frame) = ready else { return Ok(false) };
        let evidence = self.evidence.as_ref().expect("submitted cast frame");
        if frame.size() != self.ticket.size()
            || frame.target.generation != head.generation
            || !state.cast_current(&self.ticket)
            || !evidence.current(head, state, &self.ticket)
        {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(true)
    }
}

impl Pipeline {
    pub(super) fn detach_feed(&mut self, id: usize) {
        if let Some(feed) = self.feed.take_if(|feed| feed.ticket.head() == id) {
            self.disconnect(feed.job.queue);
        }
    }

    pub(in crate::session) fn dispatch_cast(&mut self, state: &mut State) -> io::Result<()> {
        let mut feed = if let Some(feed) = self.feed.take() {
            feed
        } else if let Some(ticket) = state.next_cast() {
            let Ok(job) = self.job(ticket.head(), None) else {
                state.fail_cast(ticket);
                return Ok(());
            };
            Box::new(Feed {
                job,
                ticket,
                evidence: None,
            })
        } else {
            return Ok(());
        };
        let result = feed.advance(
            state,
            &self.heads,
            &self.cursor,
            self.capture.waiting_for_slot(),
        );
        if matches!(result, Ok(false)) {
            self.feed = Some(feed);
            return Ok(());
        }
        let Feed {
            job,
            ticket,
            evidence,
        } = *feed;
        // Keep the resolve pinned until the guarded SHM write completes.
        // The portal never consumes, copies or releases the CLI result.
        let image = result.and_then(|_| pixels(job.queue.submitted_frame().unwrap()));
        let lost = match image {
            Ok(bytes) => {
                state.publish_cast(ticket, bytes, evidence.unwrap().presented);
                false
            }
            Err(error) => {
                state.fail_cast(ticket);
                error
                    .get_ref()
                    .and_then(|e| e.downcast_ref::<Error>())
                    .is_some_and(Error::is_device_lost)
            }
        };
        self.disconnect(job.queue);
        state
            .buffers
            .renderer()
            .retire()
            .map_err(io::Error::other)?;
        if lost {
            return Err(io::Error::other("device lost during monitor capture"));
        }
        Ok(())
    }
}
