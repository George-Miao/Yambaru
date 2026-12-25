#!/usr/bin/env bash
set -euo pipefail

module=${1:?expected a path to libyambaru_wlcs.so}
umask 077
runtime=$(mktemp -d --tmpdir yambaru-wlcs.XXXXXXXX)
trap 'rm -rf -- "$runtime"' EXIT
unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET
# Never inherit a caller's sharding, repeat count, filter or output mode.
unset "${!GTEST_@}"
export XDG_RUNTIME_DIR=$runtime

# WLCS 1.8.1 also instantiates old shells, touch devices and window management
# policies that aren't part of S01. Only request the headless contracts here.
cases=(
    'SelfTest.given_second_client_when_both_create_a_surface_nothing_bad_happens'
    'WlOutputTest.*'
    'XdgOutputV1Test.*'
    'FrameSubmission.*'
    'BadBufferTest.*'
    'ClientSurfaceEventsTest.*'
    'XdgSurfaceStableTest.supports_xdg_shell_stable_protocol'
    'XdgSurfaceStableTest.gets_configure_event'
    'XdgToplevelStableTest.pointer_respects_window_geom_offset'
    'XdgToplevelStableTest.*parent_can_be_set'
    'XdgToplevelStableTest.when_parent_is_set_to_*_error_is_raised'
    'XdgToplevelStableConfigurationTest.activated_state_follows_pointer'
    'XdgPopupStable/XdgPopupTest.popup_configure_is_valid/*'
    'XdgPopupStable/XdgPopupTest.pointer_focus_goes_to_popup/*'
    'XdgPopupStable/XdgPopupTest.popup_gives_up_pointer_focus_when_gone/*'
    'XdgPopupStable/XdgPopupTest.non_grabbed_popup_does_not_get_keyboard_focus/*'
    'Default/XdgPopupPositionerTest.xdg_shell_stable_popup_placed_correctly/*'
    'Anchor/XdgPopupPositionerTest.xdg_shell_stable_popup_placed_correctly/*'
    'Gravity/XdgPopupPositionerTest.xdg_shell_stable_popup_placed_correctly/*'
    'XdgShellStableSubsurfaces/SubsurfaceTest.*'
    'XdgShellStableSubsurfaces/SubsurfaceMultilevelTest.*'
    'PointerCrossingSurfaceCorner/SurfacePointerMotionTest.*'
    'PointerCrossingSurfaceEdge/SurfacePointerMotionTest.*'
    'RelativePointer.*'
    'PointerConstraints.*'
)

case ${2:-} in
    '') ;;
    --diagnostics)
        # Run these probes separately and propagate any failures.
        cases=(
            # Smithay 0.7.1: role and buffer checks missing before the initial
            # commit; xdg_positioner.set_anchor_rect rejects zero, not just negatives.
            'XdgSurfaceStableTest.creating_xdg_surface_from_wl_surface_with_existing_role_is_an_error'
            'XdgSurfaceStableTest.creating_xdg_surface_from_wl_surface_with_attached_buffer_is_an_error'
            'XdgSurfaceStableTest.creating_xdg_surface_from_wl_surface_with_committed_buffer_is_an_error'
            'XdgSurfaceStableTest.attaching_buffer_to_unconfigured_xdg_surface_is_an_error'
            'XdgPopupTest.zero_size_anchor_rect_stable'

            # WLCS 1.8.1 expects capabilities before initial commit, a new
            # position before committing the reposition ACK, and grabs with
            # the release serial rather than the initiating press serial.
            'XdgToplevelStableTest.wm_capabilities_are_sent'
            'XdgPopupTest.popup_can_be_repositioned'
            'XdgPopupStable/XdgPopupTest.grabbed_popup_gets_keyboard_focus/*'
            'XdgPopupStable/XdgPopupTest.grabbed_popup_gets_done_event_when_new_toplevel_created/*'
            'XdgPopupStable/XdgPopupTest.grabbed_popups_get_done_events_in_correct_order/*'
        )
        ;;
    *) printf 'Unknown WLCS mode: %s\n' "$2" >&2; exit 2 ;;
esac

filter=$(IFS=:; echo "${cases[*]}")
if ! timeout --kill-after=2s 45s wlcs "$module" \
    --gtest_brief=0 --gtest_color=no --gtest_filter="$filter" \
    > "$runtime/results" 2>&1; then
    cat "$runtime/results" >&2
    exit 1
fi

# WLCS exits successfully on unmatched filters and missing extensions. Its Rust
# binding also catches callback panics at the ABI boundary. None are passes.
while IFS= read -r line; do
    case $line in
        *'panic in '*|*'panicked at '*|*'[     SKIP ]'*)
            cat "$runtime/results" >&2
            exit 1
            ;;
        '[  PASSED  ] '*) summary=$line ;;
        '[       OK ] '*)
            name=${line#'[       OK ] '}
            for i in "${!cases[@]}"; do
                if [[ ${name%% *} == ${cases[i]} ]]; then
                    unset 'cases[i]'
                fi
            done
            ;;
    esac
done < "$runtime/results"
if (( ${#cases[@]} )); then
    printf 'Missing WLCS coverage: %s\n' "${cases[@]}" >&2
    exit 1
fi
printf 'WLCS %s\n' "$summary"
