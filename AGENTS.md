# Yambaru

Yambaru is a Rust Wayland compositor for Linux.

## Start here

1. **This checkout on `main` is the source of truth.** Check the branch and existing edits before starting. Keep the live trackers, integration checks and commits here. Do not maintain a separate verification branch.
2. Match the task to an item in [docs/TODO.md](docs/TODO.md). Read the stage requirements and exit criteria before editing. Check the [delivery map](docs/TODO.md#delivery-map) for dependencies. Keep unmet prerequisites visible when working ahead of a gate.
3. Use [README.md](README.md) for build instructions. Find integration and replay checks in [xtask](xtask/src/main.rs) and guest checks in [flake.nix](flake.nix).

## Ownership

Split independent changes among subagents in temporary Git worktrees under `../yambaru-worktrees/` relative to the main checkout. Leave other projects untouched. Agree on interfaces and fixtures first. Assign one writer per path and coordinate exceptions with the owner. Return each change to `main` for verification against the combined working files. Subagents leave the trackers and commits to the integrator.

Some paths below are reserved for future work, not required crates.

| Implementor | Exclusive paths | Responsibility |
|---|---|---|
| Integration | `flake.nix`, lockfiles, root manifests, CI, `nix/`, `xtask/`, `crates/yambaru/`, `README.md` | Dependencies, wiring, packaging, integration |
| Policy | `crates/yambaru-core/` | State, focus, rules and layouts |
| Session | `crates/yambaru-wayland/`, `crates/compio-calloop/` | Protocols, seats, trackpad acceleration and gestures, compatibility |
| Display | `crates/yambaru-kms/` | Device session, outputs, commits and flips |
| Graphics | `crates/yambaru-render/`, `crates/yambaru-color/` | Vulkan, HDR, effects and capture |
| Services | `crates/yambaru-ipc/`, `crates/yambaru-io/`, `crates/yam/` | IPC, CLI, configuration and portals |
| Compatibility | `crates/yambaru-xwayland/` | XWM and X11 integration |
| Test infrastructure | `tests/` | Wayland clients, trace replay, NixOS VM and hardware fixtures |

## Work and review

- Lead: coordinate dependencies, paths and exit checks. Select the next eligible item using the review verdict. For example, assign trackpad acceleration to Session in `crates/yambaru-wayland/` with independent review of slow motion and both gain transitions against the reference.
- Implement: read the relevant code and tests in the assigned checkout. Report affected paths, focused checks and remaining gaps.
- Review: inspect the assigned changes here without editing. Check ownership, the success case, a meaningful failure case and the stage exit. Report `approve` or `changes requested` with actionable findings. Review corrections against the current files.
- Integrate: verify the combined working files, including new files. Repeat affected checks after corrections. Temporary test inputs are disposable, never a development base. Preserve unrelated edits and commit only intended paths and hunks.
- **Commit each logical change separately as soon as its checks pass.** Include its tests and relevant documentation. Leave unrelated edits untouched.
- Use one short Conventional Commit subject without a body or trailers. Development commits may be unsigned. Keep PR descriptions to one brief sentence.

## Implementation

- Organize code, tests, paths, commands and CI by feature or subsystem. Keep delivery IDs and milestone groupings in `docs/TODO.md` and `CHANGELOG.md` only.
- **No extra UI unless configuration verification fails.** The only opt-in diagnostic overlay is the FPS counter, enabled explicitly with `desktop.show_fps = true`. It stays off by default, out of captures and off the lock screen. Keep all other status and diagnostics in IPC and logs, including in test sessions.
- Use the pinned Nix dev shell, stable Rust and the project's nightly rustfmt with `Module` import grouping. Declare shared crates once in `[workspace.dependencies]` and inherit them with `workspace = true`; keep feature choices in the consuming crate.
- Keep deterministic policy separate from Wayland and DRM handling. A requested layout or submitted frame is not proof of presentation. Base focus, input and capture decisions on confirmed state, including after cancellation, hotplug and lock.
- Keep test input out of production sessions. Exercise real client-visible behavior with isolated fixtures, not assertions about source text. Synchronize on client events, revisions or completed frames with bounded deadlines, not sleeps.

## Verification and delivery

- Run the narrowest checks covering the changed behavior and its callers. Use `nix develop -c cargo test --locked -p <crate> <filter>` for focused Rust tests. Check that the intended cases actually ran. Use the matching `cargo xtask` target for opt-in headless tests and the named flake check for installed or VM behavior. Run resource-intensive batches through `bg-run` when available.
- Use private runtimes, synthetic content and disposable VKMS guests for unattended work. Never use an existing host runner as a status probe. A trial can switch VTs. Get explicit approval before host login, VT, device or power actions. Notify the operator if fresh VT authorization is needed. Leave an armed runner and the user's settings unchanged unless asked.
- Track active work in [docs/TODO.md](docs/TODO.md) as it starts. Update it and [CHANGELOG.md](CHANGELOG.md) here at each verified milestone under the same stage and item ID. Keep the checklist focused on scope, dependencies and exit criteria, and the changelog on changes. Mark an item complete only after review and passing checks. Keep stage exits open for missing evidence. Report headless, guest and physical results separately; virtual input cannot prove touchpad feel, panel signaling or hardware recovery.
- Limit the README to the project and its features, experimental warning, build and license. Keep contracts beside code and regressions in tests. Report the task, paths, checks, evidence, outstanding edits, review verdict when applicable and next action. Mark missing results pending. Native evidence includes kernel, driver, device model, mode, scale and signal depth when measured.
- Keep machine-specific profiles, traces and measurements outside the checkout. Report native evidence privately. Set frame pacing goals relative to each display's refresh interval.
