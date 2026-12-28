use ash::vk;
use yambaru_color::{Kind, Target};

use crate::effects::{self, Panel};
use crate::scene::{Destination, clip};
use crate::{Draw, Error, Plan};

/// Privacy is resolved once, before inspecting, retaining or recording any
/// source. A redacted placement has geometry but no texture or metadata.
pub(crate) enum Layer<'a> {
    Black(Option<vk::Rect2D>),
    Sample(Draw<'a>),
}

pub(crate) struct Glass {
    pub rect: vk::Rect2D,
    pub constants: [f32; 8],
    pub split: usize,
}

pub(crate) struct Scene<'a> {
    pub plan: Plan<'a>,
    pub dest: Option<Destination>,
    pub glass: Option<Glass>,
    denied: Vec<bool>,
}

impl<'a> Scene<'a> {
    pub fn new(
        plan: Plan<'a>,
        dest: Option<Destination>,
        panel: Option<Panel>,
    ) -> Result<Self, Error> {
        let target = dest.map_or(Target::SDR, |d| d.target);
        let denied = if target.kind() == Kind::Capture {
            effects::redactions(plan.draws, plan.cursor)
        } else {
            Vec::new()
        };
        let glass = if let Some(panel) = panel {
            let split = plan.draws.iter().take_while(|d| !d.overlay).count();
            if plan.draws[split..].iter().any(|d| !d.overlay) {
                return Err(Error::InvalidLayout);
            }
            let constants = panel
                .constants(f32::from(target.white()) * 0.01)
                .ok_or(Error::InvalidLayout)?;
            clip(panel.origin, panel.size, plan.size).map(|rect| Glass {
                rect,
                constants,
                split,
            })
        } else {
            None
        };
        Ok(Self {
            plan,
            dest,
            glass,
            denied,
        })
    }

    pub fn capture(&self) -> bool {
        self.dest.is_some_and(|d| d.target.kind() == Kind::Capture)
    }

    pub fn layers(&self) -> impl Iterator<Item = Layer<'a>> {
        let plan = self.plan;
        plan.draws
            .iter()
            .copied()
            .chain(plan.cursor)
            .enumerate()
            .map(move |(index, draw)| {
                if self.denied.get(index) == Some(&true) {
                    Layer::Black(clip(draw.origin, draw.size, plan.size))
                } else {
                    Layer::Sample(draw)
                }
            })
    }
}
