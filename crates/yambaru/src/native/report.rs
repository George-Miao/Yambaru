use yambaru_ipc::native::{
    Acceleration, Encoding, Format, MAX_OUTPUTS, Output, Pad, Report, ResolutionSource, Seat,
    Signal, SignalFailure, SignalPolicy,
};
use yambaru_kms as kms;
use yambaru_wayland::{Session, native};

fn signal(state: kms::SignalState, sdr_white_nits: u16) -> Signal {
    let encoding = |value| match value {
        kms::Encoding::Sdr => Encoding::Sdr,
        kms::Encoding::Pq => Encoding::Pq,
    };
    Signal {
        requested: match state.policy {
            kms::SignalPolicy::Sdr => SignalPolicy::Sdr,
            kms::SignalPolicy::Auto => SignalPolicy::Auto,
            kms::SignalPolicy::Hdr => SignalPolicy::Hdr,
        },
        target: encoding(state.target),
        presented: state.presented.map(encoding),
        format: state.presented.map(|value| match value {
            kms::Encoding::Sdr => Format::Xr24,
            kms::Encoding::Pq => Format::Xr30,
        }),
        sdr_white_nits,
        peak_nits: state.peak_nits,
        link_bpc: state.link_bpc,
        fallback_reason: state.failure.map(failure),
        errno: state.errno,
    }
}

fn failure(reason: kms::SignalFailure) -> SignalFailure {
    use kms::SignalFailure as Kms;
    match reason {
        Kms::Edid => SignalFailure::Edid,
        Kms::Pq => SignalFailure::Pq,
        Kms::Metadata => SignalFailure::Metadata,
        Kms::Colorimetry => SignalFailure::Colorimetry,
        Kms::Luminance => SignalFailure::Luminance,
        Kms::Renderer => SignalFailure::Renderer,
        Kms::Plane => SignalFailure::Plane,
        Kms::Colorspace => SignalFailure::Colorspace,
        Kms::HdrMetadata => SignalFailure::HdrMetadata,
        Kms::MaxBpc => SignalFailure::MaxBpc,
        Kms::Allocation => SignalFailure::Allocation,
        Kms::Test => SignalFailure::Test,
        Kms::Commit => SignalFailure::Commit,
        Kms::Verification => SignalFailure::Verification,
        Kms::Restore => SignalFailure::Restore,
    }
}

pub(super) fn sample(session: &Session) -> Report {
    let status = session.native_status().expect("bound native session");
    let stats = status.stats;
    Report {
        active: status.active,
        // Keep one overflow item so IPC rejects rather than truncates the
        // report.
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
                signal: signal(out.signal, out.white_nits),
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
