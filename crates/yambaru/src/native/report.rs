mod desktop;

pub(super) use desktop::{picked, publish};
use yambaru_ipc::native::{
    Acceleration, Backend, Encoding, Format, Gesture, GestureKind, GestureRoute, GestureState,
    GrabOwner, Keyboard, LayoutMemory, Lock, MAX_MICE, MAX_OUTPUTS, MAX_PADS, Mouse, Output, Pad,
    PlacementEffect, PlacementOutput, PlacementWorkspace, Report, ResolutionSource, Seat, Setting,
    Signal, SignalFailure, SignalPolicy, Switches, TimingFallback, Workspace, WorkspaceMode,
};
use yambaru_kms as kms;
use yambaru_wayland::{Session, WorkspaceMode as Mode, WorkspaceStatus, keyboard, native};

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
        settled: Some(state.settled),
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

fn workspace(status: WorkspaceStatus) -> Workspace {
    Workspace {
        slot: status.slot,
        generation: status.generation,
        switches: status.switches,
        mode: match status.mode {
            Mode::Idle => WorkspaceMode::Idle,
            Mode::Pan => WorkspaceMode::Pan,
            Mode::Switch => WorkspaceMode::Switch,
            Mode::Overview => WorkspaceMode::Overview,
            Mode::Help => WorkspaceMode::Help,
            Mode::KeyMode => WorkspaceMode::KeyMode,
        },
        offset: status.offset,
        overview_number: status.overview_number,
    }
}

fn placement(effect: yambaru_wayland::PlacementEffect) -> PlacementEffect {
    use yambaru_wayland::{PlacementOutput as Output, PlacementWorkspace as Workspace};

    PlacementEffect {
        output: match effect.output {
            Output::Default => PlacementOutput::Default,
            Output::Matched => PlacementOutput::Matched,
            Output::Unavailable => PlacementOutput::Unavailable,
        },
        workspace: match effect.workspace {
            Workspace::Current => PlacementWorkspace::Current,
            Workspace::ReusedEmpty => PlacementWorkspace::ReusedEmpty,
            Workspace::New => PlacementWorkspace::New,
        },
        floating: effect.floating,
    }
}

fn gesture(info: native::GestureInfo) -> Gesture {
    Gesture {
        kind: match info.kind {
            native::Gesture::Swipe => GestureKind::Swipe,
            native::Gesture::Pinch => GestureKind::Pinch,
            native::Gesture::Hold => GestureKind::Hold,
        },
        fingers: info.fingers,
        route: match info.owner {
            Some(native::Owner::Navigation) => GestureRoute::Navigation,
            Some(native::Owner::Client) => GestureRoute::Client,
            None => GestureRoute::Reserved,
        },
        state: match info.state {
            native::GestureState::Active => GestureState::Active,
            native::GestureState::Ended => GestureState::Ended,
            native::GestureState::Cancelled => GestureState::Cancelled,
        },
    }
}

fn grab(owner: yambaru_wayland::GrabOwner) -> GrabOwner {
    use yambaru_wayland::GrabOwner as Owner;

    match owner {
        Owner::Implicit => GrabOwner::Implicit,
        Owner::Popup => GrabOwner::Popup,
        Owner::DataDevice => GrabOwner::DataDevice,
        Owner::Window => GrabOwner::Window,
        Owner::Workspace => GrabOwner::Workspace,
        Owner::Draining => GrabOwner::Draining,
    }
}

pub(super) fn sample(session: &Session) -> Report {
    let status = session.native_status().expect("bound native session");
    let backend = if status.vulkan {
        Backend::Vulkan
    } else {
        Backend::Pixman
    };
    let stats = status.stats;
    let switches = status.switches();
    let locked = session.locked();
    let mut report = Report {
        active: status.active,
        lock: None,
        // Keep one overflow item so IPC rejects rather than truncates the
        // report.
        outputs: status
            .outputs()
            .take(MAX_OUTPUTS + 1)
            .map(|out| Output {
                generation: out.generation,
                driver: out.driver.to_owned(),
                drm_primary: Some(out.drm_primary),
                connector: out.connector.to_owned(),
                width: out.width,
                height: out.height,
                refresh_mhz: out.refresh_mhz,
                rotation: out.rotation,
                timing_fallback: out.timing_fallback.map(|failure| match failure {
                    kms::TimingFallback::Unavailable => TimingFallback::Unavailable,
                    kms::TimingFallback::Rejected => TimingFallback::Rejected,
                    kms::TimingFallback::Presentation => TimingFallback::Presentation,
                }),
                scale: out.scale,
                temperature_kelvin: Some(out.temperature_kelvin),
                presented_frame: out.presented_frame,
                fps: out.fps,
                last_frame_us: out.last_frame_us,
                backend: Some(backend),
                workspace: out.workspace.map(workspace),
                signal: signal(out.signal, out.white_nits),
            })
            .collect(),
        pads: status.pads().take(MAX_PADS + 1).map(pad).collect(),
        mice: Some(status.mice().take(MAX_MICE + 1).map(mouse).collect()),
        switches: Some(Switches {
            lid_closed: switches.lid_closed,
            tablet_mode: switches.tablet_mode,
        }),
        keyboard: (!locked).then(|| {
            let keyboard = status.keyboard();
            Keyboard {
                group: keyboard.group,
                layout: keyboard.name.to_owned(),
                memory: match keyboard.memory {
                    keyboard::Memory::Global => LayoutMemory::Global,
                    keyboard::Memory::PerWindow => LayoutMemory::PerWindow,
                },
                repeat_delay_ms: keyboard.repeat_delay_ms,
                repeat_rate_hz: keyboard.repeat_rate_hz,
                sources: Some(status.keyboard_sources()),
                settled: Some(status.keyboard_settled()),
            }
        }),
        seat: Seat {
            pointer: status.pointer,
            focus: status.focus,
            initial_placement: if status.active {
                session.focused_initial_placement().map(placement)
            } else {
                None
            },
            buttons_down: status.buttons_down,
            keys_down: status.keys_down,
            grabbed: status.grabbed,
            grab_owner: status.grab_owner().map(grab),
            drag: status.drag,
            motions: stats.motions,
            pad_motions: stats.pad_motions,
            gain_applications: stats.gain_applications,
            presses: stats.presses,
            releases: stats.releases,
            swipes_3: stats.swipes_3,
            swipes_4: stats.swipes_4,
            last_gesture: stats.last_gesture.filter(|_| status.active).map(gesture),
            last_press_us: stats.last_press_us,
            first_motion_after_press_us: stats.first_motion_after_press_us,
        },
    };
    if locked {
        report.redact(if session.locker_ready() {
            Lock::Ready
        } else {
            Lock::Covering
        });
    }
    report
}

fn setting(setting: native::Setting) -> Setting {
    Setting {
        requested: setting.requested,
        effective: setting.effective,
    }
}

fn mouse(mouse: &native::Mouse) -> Mouse {
    Mouse {
        id: mouse.id,
        name: mouse.name.clone(),
        natural_scroll: setting(mouse.natural_scroll),
        left_handed: setting(mouse.left_handed),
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
        disable_while_typing: Some(setting(pad.disable_while_typing)),
        natural_scroll: Some(setting(pad.natural_scroll)),
        left_handed: Some(setting(pad.left_handed)),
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
