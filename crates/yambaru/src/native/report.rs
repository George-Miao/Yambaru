use yambaru_ipc::native::{Acceleration, MAX_OUTPUTS, Output, Pad, Report, ResolutionSource, Seat};
use yambaru_wayland::{Session, native};

pub(super) fn sample(session: &Session) -> Report {
    let status = session.native_status().expect("bound native session");
    let stats = status.stats;
    Report {
        active: status.active,
        // Keep one overflow item so IPC rejects rather than truncates the report.
        outputs: status
            .outputs()
            .take(MAX_OUTPUTS + 1)
            .map(|out| Output {
                generation: out.generation,
                driver: out.driver.to_owned(),
                connector: out.connector.to_owned(),
                width: out.width,
                height: out.height,
                refresh_mhz: out.refresh_mhz,
                scale: out.scale,
                presented_frame: out.presented_frame,
            })
            .collect(),
        pads: status.pads().take(65).map(pad).collect(),
        seat: Seat {
            pointer: status.pointer,
            focus: status.focus,
            buttons_down: status.buttons_down,
            keys_down: status.keys_down,
            grabbed: status.grabbed,
            drag: status.drag,
            motions: stats.motions,
            pad_motions: stats.pad_motions,
            gain_applications: stats.gain_applications,
            presses: stats.presses,
            releases: stats.releases,
            swipes_3: stats.swipes_3,
            swipes_4: stats.swipes_4,
            last_press_us: stats.last_press_us,
            first_motion_after_press_us: stats.first_motion_after_press_us,
        },
    }
}

fn pad(pad: &native::Pad) -> Pad {
    Pad {
        id: pad.id,
        name: pad.name.clone(),
        drag_requested: pad.drag_requested,
        native_drag: pad.native_drag,
        tap_requested: pad.tap_requested,
        tap: pad.tap,
        tap_drag: pad.tap_drag,
        drag_lock: pad.drag_lock,
        acceleration: match pad.acceleration {
            native::Acceleration::Yambaru => Acceleration::Yambaru,
            native::Acceleration::Libinput => Acceleration::Libinput,
        },
        speed: pad.speed,
        resolution_x: pad.resolution_x,
        resolution_source: match pad.resolution_source {
            native::ResolutionSource::Device => ResolutionSource::Device,
            native::ResolutionSource::Override => ResolutionSource::Override,
            native::ResolutionSource::Unavailable => ResolutionSource::Unavailable,
        },
        fallback_reason: pad.fallback_reason.map(str::to_owned),
    }
}
