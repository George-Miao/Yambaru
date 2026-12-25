use std::io;
use std::time::Instant;

use wayland_client::protocol::wl_data_source::Event as Notification;

use super::transfer::send;
use crate::trace::Event;

#[derive(Default)]
pub(super) enum Source<T> {
    #[default]
    Idle,
    Active {
        source: T,
        deadline: Option<Instant>,
    },
    Cancelled(T),
}

impl<T: Eq + Clone> Source<T> {
    pub fn handle(
        &mut self,
        source: &T,
        event: Notification,
    ) -> io::Result<Option<Event<'static>>> {
        match self {
            Self::Active {
                source: current, ..
            } if current == source => {}
            // Weston can send cancellation twice before it sees destroy. Only
            // that terminal notification is idempotent, on that exact proxy.
            Self::Cancelled(retired)
                if retired == source && matches!(event, Notification::Cancelled) =>
            {
                return Ok(None);
            }
            _ => return Err(io::Error::other("event for inactive data source")),
        }
        Ok(Some(match event {
            Notification::Send { mime_type, fd } => {
                send(&mime_type, fd)?;
                Event::Sent
            }
            Notification::DndDropPerformed => Event::DropPerformed,
            Notification::DndFinished => {
                *self = Self::Idle;
                Event::Finished
            }
            Notification::Cancelled => {
                *self = Self::Cancelled(source.clone());
                Event::Cancelled
            }
            _ => return Ok(None),
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Read;

    use rustix::pipe::pipe;

    use super::*;
    use crate::drag::transfer::MIME;

    #[test]
    fn duplicate_cancellation_is_scoped_to_the_retired_source() -> io::Result<()> {
        let mut state = Source::Active {
            source: 20,
            deadline: Some(Instant::now()),
        };
        assert!(state.handle(&21, Notification::Cancelled).is_err());
        assert!(matches!(
            state.handle(&20, Notification::Cancelled)?,
            Some(Event::Cancelled)
        ));
        assert!(state.handle(&20, Notification::Cancelled)?.is_none());
        assert!(state.handle(&21, Notification::Cancelled).is_err());
        assert!(state.handle(&20, Notification::DndDropPerformed).is_err());
        assert!(state.handle(&20, Notification::DndFinished).is_err());

        let (reader, fd) = pipe()?;
        let late = Notification::Send {
            mime_type: MIME.into(),
            fd,
        };
        assert!(state.handle(&20, late).is_err());
        assert_eq!(File::from(reader).read(&mut [0])?, 0);
        Ok(())
    }

    #[test]
    fn finished_drag_cannot_be_cancelled() -> io::Result<()> {
        let mut state = Source::Active {
            source: 20,
            deadline: Some(Instant::now()),
        };
        assert!(matches!(
            state.handle(&20, Notification::DndFinished)?,
            Some(Event::Finished)
        ));
        assert!(state.handle(&20, Notification::Cancelled).is_err());
        Ok(())
    }
}
