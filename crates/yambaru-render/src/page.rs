//! A display-local page lives in working light. It never owns a client
//! buffer, presentation history, public capture or display transform.

use std::rc::Rc;

use ash::vk;
use yambaru_color::{Kind, Target};

use crate::image::Source;
use crate::passes::{Audience, Scene};
use crate::scene::Destination;
use crate::window::{edges, intersect};
use crate::{Error, Plan, Renderer, Texture, Window, WindowScene};

// A flattened page is exact over transparent black, *not* over arbitrary
// light. Two nearly opaque black surfaces can round the accumulated FP16
// alpha to one, losing a visible fraction of an HDR backdrop. Account for
// optical bounds as well as draw rectangles (including preceding shadows).
pub(crate) fn validate(
    plan: Plan<'_>,
    windows: &[Window],
    index: usize,
    backdrop: bool,
) -> Result<(), Error> {
    let Some(page) = plan.draws.get(index) else {
        return Err(Error::InvalidLayout);
    };
    if page.overlay {
        return Err(Error::InvalidLayout);
    }
    let Some(rect) = page.clip(plan.size) else {
        return Ok(());
    };
    for &window in windows.iter().take_while(|w| w.first <= index) {
        if window.first + window.count > index || (!backdrop && window.area(rect, false).is_some())
        {
            return Err(Error::InvalidLayout);
        }
    }
    if !backdrop
        && plan.draws[..index]
            .iter()
            .filter_map(|draw| draw.clip(plan.size))
            .any(|prior| intersect(rect, edges(prior)).is_some())
    {
        return Err(Error::InvalidLayout);
    }
    Ok(())
}

// Keep small HDR contributions representable in an FP16 page. An
// individual nonzero 1 - alpha from an FP32 fragment is at least 2^-24.
// A second arbitrary alpha can bring that below half the minimum subnormal.
fn unsafe_overlap(scene: &Scene<'_>) -> bool {
    if scene.len() < 2 {
        return false;
    }
    if scene.len() > 32 {
        return true;
    }
    struct Area {
        full: vk::Rect2D,
        strong: Option<vk::Rect2D>,
        unscaled_unorm: bool,
    }
    let mut areas = Vec::with_capacity(scene.len());
    for run in scene.runs(0..scene.len()) {
        if let Some(w) = run.window.filter(|w| !w.direct()) {
            // Outside the antialiased body only the shadow contributes.
            // With shade below 1/2 its transmittance is strictly above 1/2.
            let [x, y, r, b] = w.bounds;
            let strong = if w.style.shadow_alpha < 128 {
                intersect(
                    run.rect,
                    [
                        x.floor() as i32,
                        y.floor() as i32,
                        r.ceil() as i32,
                        b.ceil() as i32,
                    ],
                )
            } else {
                Some(run.rect)
            };
            areas.push(Area {
                full: run.rect,
                strong,
                unscaled_unorm: false,
            });
        } else {
            for layer in scene.layers(&run) {
                let (full, unscaled_unorm) = match layer {
                    crate::passes::Layer::Sample(draw, rect) => (rect, draw.opacity == 1.),
                    crate::passes::Layer::Black(rect) => (rect, true),
                };
                areas.push(Area {
                    full,
                    strong: Some(full),
                    unscaled_unorm,
                });
            }
        }
    }
    for (i, a) in areas.iter().enumerate() {
        for (j, b) in areas[..i].iter().enumerate() {
            let Some(pair) = intersect(a.full, edges(b.full)) else {
                continue;
            };
            if areas[..j]
                .iter()
                .any(|c| intersect(pair, edges(c.full)).is_some())
            {
                return true;
            }
            // Without extra opacity or window optics, both alphas come
            // from 8-bit or 2-bit channels. (1/255)^2 is still representable.
            if !(a.unscaled_unorm && b.unscaled_unorm)
                && let (Some(x), Some(y)) = (a.strong, b.strong)
                && intersect(x, edges(y)).is_some()
            {
                return true;
            }
        }
    }
    false
}

pub(crate) fn admission(error: Error) -> Error {
    match error {
        Error::NoMemoryType
        | Error::Vulkan(
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
            | vk::Result::ERROR_OUT_OF_HOST_MEMORY
            | vk::Result::ERROR_OUT_OF_POOL_MEMORY
            | vk::Result::ERROR_FRAGMENTED_POOL,
        ) => Error::Busy,
        error => error,
    }
}

impl Renderer {
    /// Compose detached window trees into a transparent RGBA16F page. Draw
    /// the returned texture only on this renderer's display with the same
    /// diffuse white. Set `backdrop` to composite over earlier draws: the
    /// page then stores transmitted light rather than accumulated opacity,
    /// so small HDR contributions survive half-precision rounding.
    /// A subsequent submission can sample it immediately;
    /// the queue, not the caller, orders and retains the GPU work.
    ///
    /// No overlays, readback, cursor, custom window animation, external
    /// leases or capture destinations are admitted. Slot pressure and
    /// allocation failures or unsafe overlap over a backdrop
    /// return [`Error::Busy`] for live composition.
    pub fn page(
        &mut self,
        plan: Plan<'_>,
        target: Target,
        windows: &[Window],
        backdrop: bool,
    ) -> Result<Texture, Error> {
        if target.kind() == Kind::Capture
            || plan.readback
            || plan.cursor.is_some()
            || plan
                .draws
                .iter()
                .any(|d| d.overlay || !d.texture.is_owned())
            || windows.iter().any(|w| w.animation.is_some())
        {
            return Err(Error::InvalidLayout);
        }
        let mut scene = Scene::windows(
            plan,
            Destination::Linear,
            WindowScene {
                windows,
                ..Default::default()
            },
        )?;
        if backdrop && unsafe_overlap(&scene) {
            return Err(Error::Busy);
        }
        scene.audience = Audience::Page {
            white: target.white(),
            backdrop,
        };
        let frame = self.submit_inner(scene).map_err(admission)?;
        Ok(Texture(Rc::new(Source::Page(frame.slot))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_memory_pressure_is_optional_but_device_loss_is_fatal() {
        assert!(matches!(
            admission(Error::Vulkan(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)),
            Error::Busy
        ));
        assert!(admission(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST)).is_device_lost());
    }
}
