#!/usr/bin/env bash
set -euo pipefail

module=${1:?expected a path to libyambaru_wlcs.so}
if (( $# != 1 )); then
    printf 'Usage: %s <libyambaru_wlcs.so>\n' "$0" >&2
    exit 2
fi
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
    'XdgSurfaceStableTest.*'
    'XdgToplevelStableTest.wm_capabilities_are_sent'
    'XdgToplevelStableTest.pointer_respects_window_geom_offset'
    'XdgToplevelStableTest.*parent_can_be_set'
    'XdgToplevelStableTest.when_parent_is_set_to_*_error_is_raised'
    'XdgToplevelStableConfigurationTest.activated_state_follows_pointer'
    'XdgPopupTest.zero_size_anchor_rect_stable'
    'XdgPopupTest.popup_can_be_repositioned'
    'XdgPopupStable/XdgPopupTest.*'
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
