use crate::Error;

macro_rules! identity {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub struct $name {
            epoch: u64,
            slot: u32,
            generation: u32,
        }

        impl $name {
            /// Reconstruct a handle, not a proof of liveness.
            pub const fn new(epoch: u64, slot: u32, generation: u32) -> Self {
                Self {
                    epoch,
                    slot,
                    generation,
                }
            }

            pub const fn epoch(self) -> u64 {
                self.epoch
            }

            pub const fn slot(self) -> u32 {
                self.slot
            }

            pub const fn generation(self) -> u32 {
                self.generation
            }
        }

        impl Ids<$name> {
            pub fn issue(&mut self) -> $name {
                self.recycled.pop().unwrap_or_else(|| {
                    let slot = u32::try_from(self.next).expect("reserved an available slot");
                    self.next += 1;
                    $name::new(self.epoch, slot, 1)
                })
            }

            pub fn release(&mut self, id: $name) {
                // Retire the slot rather than letting an old handle become valid again.
                if let Some(generation) = id.generation.checked_add(1) {
                    self.recycled.push($name { generation, ..id });
                }
            }
        }
    };
}

identity!(WindowId);
identity!(WorkspaceId);
identity!(OutputId);

/// A window's local identity survives changes in the reasons for membership.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Placement {
    pub window: WindowId,
    pub workspace: WorkspaceId,
}

#[derive(Debug)]
pub(crate) struct Ids<I> {
    epoch: u64,
    next: u64,
    recycled: Vec<I>,
}

impl<I> Ids<I> {
    pub fn new(epoch: u64) -> Self {
        Self {
            epoch,
            next: 0,
            recycled: Vec::new(),
        }
    }

    // Check every pool an action needs before consuming any IDs.
    pub fn check(&self) -> Result<(), Error> {
        if self.recycled.is_empty() && self.next > u64::from(u32::MAX) {
            return Err(Error::Exhausted);
        }
        Ok(())
    }
}
