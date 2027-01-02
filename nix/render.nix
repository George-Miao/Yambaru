{
  pkgs,
  deps,
  common,
  daemon,
}:
let
  # Builders have no display, seat or DMA-BUF devices. Compile once, without
  # executing any of the privileged-environment tests outside their guests.
  fixtures = pkgs.rustPlatform.buildRustPackage (
    common
    // {
      pname = "yambaru-render-fixtures";
      env.YAMBARU_LABEL_ATLAS = "${deps.labelAtlas}";
      nativeBuildInputs = deps.buildTools ++ [ pkgs.jq ];
      buildPhase = ''
        runHook preBuild
        export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS="$NIX_BUILD_CORES"
        cargo build --release --locked -p xtask
        cargo test --release --locked -p yambaru-render -p yambaru-wayland \
          -p yambaru-render-tests -p yambaru-color -p yambaru-color-tests \
          --tests --no-run --message-format=json-render-diagnostics > suites.json
        # Use exactly the operator's client, without the test server's features.
        cargo build --release --locked -p yambaru-render-tests --bin yambaru-patches
        runHook postBuild
      '';
      doCheck = false;
      installPhase = ''
        install -Dm755 target/release/xtask "$out/bin/xtask"
        install -Dm755 target/release/yambaru-patches "$out/libexec/yambaru-patches"
        jq -r 'select(.profile.test and .executable != null and .target.kind != ["bin"]) | [.target.name, .executable] | @tsv' suites.json |
          while read -r name executable; do
            install -Dm755 "$executable" "$out/libexec/$name"
          done
      '';
    }
  );
  tests = "${fixtures}/libexec";
  westonClient = pkgs.writeShellScript "test-weston-presentation" ''
    set -eu
    ${tests}/weston --ignored --exact feedback --nocapture > "$XDG_RUNTIME_DIR/feedback" 2>&1
  '';
  validation = ''
    validated() {
      "$@" --nocapture --test-threads=1 > results 2>&1 || { cat results; exit 1; }
      cat results
      grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed; 0 ignored' results
      grep -Fq 'Inserted device layer "VK_LAYER_KHRONOS_validation"' results
      if grep -E 'Validation Error|VUID-|SYNC-HAZARD|ERROR: \[Loader' results; then exit 1; fi
    }
  '';
  wire = pkgs.writeShellScript "test-wire" ''
    set -eu
    XDG_RUNTIME_DIR=$(mktemp -d)
    export XDG_RUNTIME_DIR XDG_CACHE_HOME="$XDG_RUNTIME_DIR"
    export FONTCONFIG_FILE=${deps.testFonts}
    mkdir "$XDG_CACHE_HOME/yambaru-test-fonts"
    ${pkgs.weston}/bin/weston --backend=headless --renderer=pixman --no-config \
      --idle-time=0 --socket=wire-host -- ${westonClient}
    cat "$XDG_RUNTIME_DIR/feedback"
    grep -Fq 'test result: ok. 1 passed;' "$XDG_RUNTIME_DIR/feedback"

    ${validation}
    validated ${tests}/yambaru_wayland session::presentation::tests::fenced:: --ignored
    grep -Fq 'test result: ok. 5 passed; 0 failed; 0 ignored;' results
    validated ${tests}/yambaru_wayland session::buffer::tests:: \
      session::gpu::tests::workspace::transitions::fullscreen_waits_for_the_acquire_fence_after_the_layout_deadline --include-ignored
    grep -Fq 'session::gpu::tests::workspace::transitions::fullscreen_waits_for_the_acquire_fence_after_the_layout_deadline ... ok' results
    grep -Fq 'explicit_points_cross_independent_drm_handles' results
    grep -Fq 'abandoned_planes_never_signal_a_listener_buffer_or_timeline' results
    grep -Fq 'newer_release_never_signals_through_a_held_or_abandoned_plane' results
    grep -Fq 'plane_retains_the_original_dma_layout_and_release_independently_of_the_texture' results
    grep -Fq 'recommit_during_copy_reuses_the_texture_but_not_the_plane' results
    validated ${tests}/wire --ignored --exact presentation
    grep -Fq 'guest LINEAR DMA-BUF: delayed producer, released twice across two uses' results
    grep -Fq 'guest sync_file: independent acquire and release verified' results
    validated ${tests}/wire --ignored --exact baseline
    samples='[1-9][0-9]{2,}'
    pair='\[[0-9]+, [0-9]+\]'
    counts="frame_n=$samples input_n=$samples gpu_n=$samples missed=[0-9]+"
    timings="input_delay_us=$pair prepare_us=$pair record_us=$pair submit_us=$pair gpu_us=$pair"
    test "$(grep -c '^steady synthetic head=' results)" -eq 2
    for head in 0 1; do
      grep -Exq "steady synthetic head=$head $counts $timings" results
    done

    validated ${tests}/wire --ignored --exact mixed_load
    grep -Fq 'test result: ok. 1 passed; 0 failed; 0 ignored;' results
    mixed="frame_n=($samples) input_n=100 gpu_n=\1 missed=[0-9]+"
    test "$(grep -c '^mixed synthetic head=' results)" -eq 2
    grep -Exq "mixed synthetic head=0 refresh_mhz=120000 $mixed $timings" results
    grep -Exq "mixed synthetic head=1 refresh_mhz=60000 $mixed $timings" results
    repeated='([2-9]|[1-9][0-9]+)'
    test "$(grep -c '^mixed workload ' results)" -eq 1
    grep -Exq "mixed workload scroll_n=$repeated capture_n=$repeated snapshot_n=$repeated delta_n=[1-9][0-9]*" results
  '';
in
{
  yambaru-color =
    pkgs.runCommand "yambaru-color"
      {
        YAMBARU_LAVAPIPE = deps.lavapipe;
        YAMBARU_VALIDATION = deps.validation;
        VK_DRIVER_FILES = deps.lavapipe;
        VK_LAYER_PATH = deps.validation;
        VK_INSTANCE_LAYERS = "VK_LAYER_KHRONOS_validation";
        VK_LAYER_VALIDATE_SYNC = "1";
        VK_LOADER_DEBUG = "layer";
      }
      ''
        ${validation}
        export XDG_RUNTIME_DIR=$(mktemp -d)
        ${tests}/calibration
        validated ${tests}/optical --include-ignored
        for probe in rounded_window_in_linear_light window_hook_and_replacement \
          permitted_backdrop history_matches_full_redraw; do
          grep -Fq "test gpu::scene::$probe ... " results
        done
        for probe in a_constant_toe_preserves_black_at_every_bayer_rank \
          plateau_in_the_monitor_response_keeps_its_code_jump \
          two_monitors_encode_mapped_and_tinted_light_once \
          capture_and_hdr_ignore_the_sdr_profile_byte_for_byte \
          replacing_and_removing_profiles_preserves_undamaged_history; do
          grep -Fq "test gpu::calibration::$probe ... " results
        done
        validated ${tests}/wire --ignored --exact mixed_color
        grep -Fq 'mixed color: tagged, captured and restored' results
        grep -Fq 'live white 203 -> 400 -> 203: PQ10 editor 594 -> 668 -> 594' results
        validated ${tests}/wire --ignored --exact workspace_scene
        grep -Fq 'workspace scene: displayed motion and input verified' results
        # Keep --exact from silently skipping a renamed or mistyped case.
        set -- \
          session::gpu::tests::workspace::pages::styled_slide_reuses_both_pages_until_a_live_commit_changes_one \
          session::gpu::tests::workspace::pages::fractional_stripes_keep_their_grid_through_every_slide_phase \
          session::gpu::tests::workspace::transitions::a_flush_contour_reaches_the_rounded_page_edge \
          session::gpu::tests::workspace::transitions::a_magnified_texel_keeps_its_phase_when_a_sliding_page_repaints \
          session::gpu::tests::workspace::transitions::fractional_swipe_and_release_share_the_confirmed_seam \
          session::gpu::tests::workspace::pages::styled_slide_reuses_static_tiles_beside_a_live_tree_under_an_exclusive_panel \
          session::gpu::tests::workspace::flight::a_moving_tile_remaps_the_stationary_pointer_without_replacing_its_successor \
          session::gpu::tests::workspace::flight::a_keyboard_move_arms_the_next_pose_without_an_unrelated_commit \
          session::gpu::tests::workspace::flight::a_late_native_flip_replaces_only_the_elapsed_motion_sample \
          session::gpu::tests::workspace::fps::a_profile_reload_cannot_reclassify_an_in_flight_motion_frame \
          session::gpu::tests::workspace::routing::moving_away_preserves_the_prepared_cursor_erase_on_the_old_output \
          session::gpu::tests::workspace::routing::a_cursor_child_can_enter_and_leave_a_peer_without_its_hotspot \
          session::gpu::tests::workspace::routing::local_root_and_child_updates_preserve_poses_but_new_size_limits_replace_them \
          session::gpu::tests::workspace::routing::repeated_swipe_offsets_leave_a_slow_peer_asleep \
          session::gpu::tests::workspace::routing::a_live_effect_tick_is_not_an_idle_measurement_boundary \
          session::gpu::tests::workspace::routing::a_bufferless_size_limit_updates_the_provisional_configure \
          session::gpu::tests::workspace::routing::a_stationary_share_ghost_tracks_new_pixels_on_its_destination \
          session::gpu::tests::workspace::routing::an_accepted_child_can_pace_a_frame_while_the_other_display_swipes \
          session::gpu::tests::workspace::flight::streaming_child_paces_on_its_own_image_without_starving_the_next_flip \
          session::gpu::tests::workspace::flight::scrolling_preserves_a_newly_visible_child_until_its_input_changes \
          session::gpu::tests::workspace::flight::two_live_callback_prefixes_and_feedback_follow_their_own_flips \
          session::gpu::tests::workspace::flight::a_new_revision_cancels_only_the_successor_and_a_failed_flip_cancels_both \
          session::gpu::tests::workspace::transitions::growing_to_the_work_area_keeps_both_horizontal_edges \
          session::gpu::tests::workspace::transitions::a_late_square_reply_after_a_rejected_landing_uses_its_real_fit \
          session::gpu::tests::workspace::transitions::interrupting_an_unanswered_resize_with_a_move_restores_the_letterbox \
          session::gpu::tests::workspace::transitions::fullscreen_never_squeezes_a_fixed_width_stripe \
          session::gpu::tests::workspace::transitions::adjacent_workspaces_slide_together_in_both_directions \
          session::gpu::tests::workspace::transitions::strip_reversal_keeps_the_last_presented_crop \
          session::gpu::tests::workspace::transitions::fullscreen_reply_on_a_departing_page_survives_reversal \
          session::gpu::tests::workspace::unanswered_resize_gates_only_the_affected_head \
          session::gpu::tests::workspace::passive_receipts_follow_only_visible_or_authority_changes \
          session::gpu::tests::workspace::damage::a_refresh_transition_can_flip_without_redrawing_an_idle_workspace \
          session::gpu::tests::workspace::damage::subtexel_source_expands_rounding_error_with_the_viewport \
          session::gpu::tests::workspace::damage::patches_match_a_full_repaint_in_surface_and_buffer_coordinates \
          session::gpu::tests::workspace::damage::separate_frame_requests_keep_the_next_buffer_damage_local \
          session::gpu::tests::workspace::damage::unshown_transforms_cannot_rebase_surface_damage \
          session::gpu::tests::workspace::damage::a_failed_upload_cannot_relabel_the_last_good_pixels \
          session::gpu::tests::workspace::damage::rejected_patch_must_be_repaired_even_if_the_next_commit_damages_elsewhere \
          session::gpu::tests::workspace::damage::destroying_a_child_refits_the_root_without_committing_its_app_id_or_configure \
          session::gpu::tests::layer::fullscreen_refresh_rechecks_occlusion_clipping_and_stale_overlays \
          session::gpu::tests::layer::a_departed_pin_cannot_reveal_fullscreen_before_the_replacement_flips \
          session::gpu::tests::cast::a_preapproval_flip_cannot_start_the_stream_or_revoke_the_waiting_grant \
          session::presentation::tests::primary::refusal_composes_the_same_plan_without_zero_copy_feedback \
          session::gpu::tests::layer::fullscreen_restores_the_latest_panel_only_on_a_confirmed_flip \
          session::gpu::tests::layer::failed_panel_upload_keeps_its_origin_but_publishes_a_synchronized_grandchild \
          session::gpu::tests::export::export_uses_a_fresh_permitted_scene_and_does_not_publish_a_flip \
          session::gpu::tests::cast::a_late_neutral_flip_cannot_reuse_old_display_pixels_or_retint_a_stream \
          session::gpu::tests::cast::a_late_flip_and_a_rejected_calibration_keep_the_share_and_resolve_again \
          session::gpu::tests::cast::a_profile_configured_before_hotplug_stays_on_its_connector_after_replug \
          session::gpu::tests::cast::hdr_desktop_rerenders_sdr_stills_and_streams_and_revokes_on_fallback \
          session::gpu::tests::export::workspace_export_and_damage_follow_only_the_confirmed_generation \
          session::gpu::tests::export::export_keeps_private_pixels_out_of_panel_blur_until_a_public_root_commit \
          session::gpu::tests::export::workspace_export_cannot_regain_permission_before_or_after_take \
          session::gpu::tests::export::raw_export_tracks_the_sampled_root_not_its_masked_replacement \
          session::gpu::tests::export::coverage::raw_export_excludes_only_provably_covered_windows \
          session::gpu::tests::export::overlay::destroying_a_cursor_subsurface_role_revokes_a_taken_export \
          session::gpu::tests::export::overlay::destroying_a_clipped_cursor_root_revokes_a_taken_export \
          session::gpu::tests::export::overlay::a_transient_private_toplevel_revokes_a_same_client_cursor_export \
          session::gpu::tests::export::overlay::unmapping_and_reattaching_a_cursor_in_one_turn_cannot_restore_permission \
          session::gpu::tests::export::overlay::a_solid_cursor_excludes_the_fully_covered_window_from_the_file \
          session::gpu::tests::export::masked::workspace_export_revokes_only_for_pixels_exposed_beyond_a_private_mask \
          session::gpu::tests::export::panel::raw_export_tracks_cursor_covered_windows_only_within_panel_taps \
          session::gpu::tests::export::overlay::preview_drops_the_old_cursor_and_exit_restores_the_remapped_tree \
          session::gpu::tests::export::masked::full_backdrop_dim_occludes_even_under_a_transparent_client \
          session::gpu::tests::cast::moving_private_root_needs_a_presented_public_commit_to_unmask \
          session::gpu::tests::cast::failed_public_root_upload_keeps_retained_pixels_private \
          session::gpu::tests::cast::permission::a_window_stream_survives_when_only_its_subsurface_is_visible \
          session::gpu::tests::cast::permission::a_window_stream_masks_the_public_tile_and_follows_only_its_own_permission \
          session::gpu::tests::cast::permission::a_briefly_private_app_id_revokes_a_resolved_monitor_frame \
          session::gpu::tests::cast::permission::a_brief_parent_assignment_revokes_a_resolved_monitor_frame \
          session::gpu::tests::cast::permission::a_private_sibling_revokes_only_monitor_frames_with_the_client_cursor \
          session::gpu::tests::cast::permission::a_cropped_file_observes_only_windows_inside_the_selected_pixels \
          session::gpu::tests::cast::permission::the_frozen_picker_crosshair_excludes_only_pixels_it_overwrites \
          session::gpu::tests::cast::corners::a_rounded_crop_revokes_only_for_client_coverage_not_the_ring \
          session::gpu::tests::cast::ring::an_opaque_float_ring_excludes_the_tile_beneath_it_from_screenshot_permissions \
          session::gpu::tests::cast::desktop_screenshot_masks_private_pixels_and_excludes_the_cursor \
          session::gpu::tests::cast::window_screenshot_redacts_the_backdrop_before_blending \
          session::gpu::tests::cast::screenshot_picker_requires_a_visible_prompt_but_never_copies_it \
          session::gpu::tests::cast::sample::color_pick_needs_fresh_consent_after_a_rejected_preview \
          session::gpu::tests::cast::sample::color_pick_revokes_a_shown_sample_when_the_underlay_briefly_becomes_private \
          session::gpu::tests::cast::sample::color_pick_revokes_a_stale_preview_and_matches_masked_srgb_on_hdr
        validated ${tests}/yambaru_wayland --ignored --exact "$@"
        grep -Fq "test result: ok. $# passed; 0 failed; 0 ignored;" results
        touch "$out"
      '';
  yambaru-export = import ./export.nix {
    inherit pkgs deps daemon;
    client = "${tests}/export";
    patches = "${tests}/yambaru-patches";
  };
  yambaru-offscreen = import ./offscreen.nix { inherit pkgs deps fixtures; };
  yambaru-wire = import ./wire.nix {
    inherit pkgs deps;
    runner = wire;
  };
  yambaru-multihead = import ./multihead.nix {
    inherit pkgs deps;
    suite = "${tests}/kms";
  };
}
