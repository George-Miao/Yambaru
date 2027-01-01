mod desktop;

pub(super) use desktop::{picked, publish};
use yambaru_ipc::native::{
    Acceleration, Backend, DirectReason, DirectScanout, Encoding, Format, Gesture, GestureKind,
    GestureRoute, GestureState, GrabOwner, Keyboard, LayoutMemory, Lock, MAX_MICE, MAX_OUTPUTS,
    MAX_PADS, MirroredFrame, Mouse, Output, Pad, PlacementEffect, PlacementOutput,
    PlacementWorkspace, Report, ResolutionSource, Seat, Setting, Signal, SignalFailure,
    SignalPolicy, Switches, TimingFallback, Vrr, VrrPolicy, VrrReason, Workspace, WorkspaceMode,
};
use yambaru_kms as kms;
use yambaru_wayland::{
    NativeOutput, Session, VrrMode, WorkspaceMode as Mode, WorkspaceStatus, keyboard, native,
};

fn direct_scanout(output: &NativeOutput<'_>) -> DirectScanout {
    use yambaru_wayland::DirectReason as Reason;

    DirectScanout {
        requested: output.direct_scanout,
        allow_tearing: output.allow_tearing,
        active: output.direct_active,
        async_active: output.async_active,
        reason: output.direct_reason.map(|reason| match reason {
            Reason::Disabled => DirectReason::Disabled,
            Reason::Software => DirectReason::Software,
            Reason::Unsettled => DirectReason::Unsettled,
            Reason::Locked => DirectReason::Locked,
            Reason::NotFullscreen => DirectReason::NotFullscreen,
            Reason::Geometry => DirectReason::Geometry,
            Reason::Color => DirectReason::Color,
            Reason::Effects => DirectReason::Effects,
            Reason::Capture => DirectReason::Capture,
            Reason::Cursor => DirectReason::Cursor,
            Reason::Layers => DirectReason::Layers,
            Reason::Private => DirectReason::Private,
            Reason::NoBuffer => DirectReason::NoBuffer,
            Reason::Layout => DirectReason::Layout,
            Reason::Import => DirectReason::Import,
            Reason::Framebuffer => DirectReason::Framebuffer,
            Reason::Test => DirectReason::Test,
            Reason::Commit => DirectReason::Commit,
        }),
    }
}

fn vrr(output: &NativeOutput<'_>, locked: bool) -> Vrr {
    let state = output.vrr;
    let requested = match output.vrr_mode {
        VrrMode::Off => VrrPolicy::Off,
        VrrMode::Always => VrrPolicy::Always,
        VrrMode::Fullscreen => VrrPolicy::Fullscreen,
    };
    let inactive_reason = if let Some(failure) = state.failure {
        Some(match failure {
            kms::VrrFailure::Test => VrrReason::Test,
            kms::VrrFailure::Commit => VrrReason::Commit,
            kms::VrrFailure::Verification => VrrReason::Verification,
            kms::VrrFailure::Restore => VrrReason::Restore,
        })
    } else if state.active {
        None
    } else if state.pending {
        Some(VrrReason::Pending)
    } else {
        Some(match requested {
            VrrPolicy::Off => VrrReason::Disabled,
            _ if !state.capable => VrrReason::Unsupported,
            _ if locked => VrrReason::Locked,
            _ if !output.signal.settled || output.presented_frame.is_none() => VrrReason::Unsettled,
            VrrPolicy::Fullscreen if !output.vrr_eligible => VrrReason::NoFullscreen,
            _ => VrrReason::Pending,
        })
    };
    Vrr {
        requested,
        capable: state.capable,
        active: state.active,
        pending: state.pending,
        inactive_reason,
    }
}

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
                drm_render: out.drm_render,
                cross_device: out.cross_device,
                connector: out.connector.to_owned(),
                mirror_of: out.mirror_of.map(str::to_owned),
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
                icc_configured: Some(out.icc_configured),
                vrr: Some(vrr(&out, locked)),
                direct_scanout: Some(direct_scanout(&out)),
                presented_frame: out.presented_frame,
                mirrored_frame: out
                    .mirrored_frame
                    .filter(|_| status.active)
                    .map(|(generation, frame)| MirroredFrame { generation, frame }),
                fps: out.fps,
                last_frame_us: out.last_frame_us,
                timing: out
                    .timing
                    .as_ref()
                    .map(|t| yambaru_ipc::native::FrameTiming {
                        flip_intervals_us: t.flip_intervals_us().to_vec(),
                        gbm: t.cost.gbm,
                        gpu_us: t.cost.gpu_us,
                        readback_us: t.cost.readback_us,
                        scanout_copy_us: t.cost.scanout_copy_us,
                    }),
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
                vt_keys: Some(status.keyboard_vt_keys()),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn output() -> NativeOutput<'static> {
        NativeOutput {
            driver: "vkms",
            drm_primary: (226, 0),
            drm_render: None,
            cross_device: false,
            connector: "Virtual-1",
            mirror_of: None,
            generation: 1,
            width: 1280,
            height: 720,
            rotation: 0,
            scale: 1.,
            refresh_mhz: 60_000,
            timing_fallback: None,
            signal: kms::SignalState::default(),
            white_nits: 203,
            temperature_kelvin: 6500,
            icc_configured: false,
            vrr_mode: VrrMode::Fullscreen,
            vrr_eligible: false,
            vrr: kms::VrrState {
                capable: true,
                ..Default::default()
            },
            direct_scanout: false,
            allow_tearing: false,
            direct_active: false,
            async_active: false,
            direct_reason: Some(yambaru_wayland::DirectReason::Disabled),
            presented_frame: None,
            mirrored_frame: None,
            fps: None,
            last_frame_us: None,
            timing: None,
            workspace: None,
        }
    }

    #[test]
    fn direct_scanout_reports_async_flips_independently_of_permission() {
        let mut head = output();
        head.signal.settled = true;
        head.vrr_mode = VrrMode::Off;
        head.direct_scanout = true;
        head.allow_tearing = true;
        head.direct_reason = None;
        head.direct_active = true;
        head.presented_frame = Some(96);
        let synced = direct_scanout(&head);
        assert!(synced.allow_tearing && synced.active && !synced.async_active);

        head.presented_frame = Some(97);
        head.async_active = true;
        assert!(direct_scanout(&head).async_active);

        head.allow_tearing = false;
        let revoked = direct_scanout(&head);
        assert!(!revoked.allow_tearing && revoked.active && revoked.async_active);

        head.presented_frame = Some(98);
        head.async_active = false;
        let replaced = direct_scanout(&head);
        assert!(replaced.active && !replaced.async_active);
    }

    #[test]
    fn direct_scanout_keeps_the_last_flip_while_composition_is_pending() {
        let mut head = output();
        head.signal.settled = true;
        head.presented_frame = Some(96);
        head.direct_active = true;
        head.direct_scanout = true;
        head.direct_reason = Some(yambaru_wayland::DirectReason::Capture);
        let capture = direct_scanout(&head);
        assert!(capture.active && capture.requested);
        assert_eq!(capture.reason, Some(DirectReason::Capture));

        head.direct_scanout = false;
        head.direct_reason = Some(yambaru_wayland::DirectReason::Disabled);
        let disabled = direct_scanout(&head);
        assert!(disabled.active && !disabled.requested);
        assert_eq!(disabled.reason, Some(DirectReason::Disabled));
    }

    #[test]
    fn refresh_reports_waiting_for_content_separately_from_failed_hardware_changes() {
        let mut output = output();
        let reason = |head: &NativeOutput<'_>| vrr(head, false).inactive_reason;
        output.signal.settled = true;
        assert_eq!(reason(&output), Some(VrrReason::Unsettled));
        output.presented_frame = Some(96);
        assert_eq!(reason(&output), Some(VrrReason::NoFullscreen));
        assert_eq!(vrr(&output, true).inactive_reason, Some(VrrReason::Locked));
        output.vrr.pending = true;
        assert_eq!(reason(&output), Some(VrrReason::Pending));
        output.vrr.active = true;
        output.vrr.pending = false;
        output.vrr.failure = Some(kms::VrrFailure::Restore);
        let failed = vrr(&output, false);
        assert!(failed.active);
        assert_eq!(failed.inactive_reason, Some(VrrReason::Restore));
    }
}
