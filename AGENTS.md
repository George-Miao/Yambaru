# Yambaru

Yambaru is a Rust Wayland compositor for Linux.

## Start here

1. **This checkout on `main` is the source of truth.** Work here, including uncommitted changes. Check the branch and existing edits before starting. Do not maintain a parallel implementation, verification branch or copy of the trackers.
2. Read [docs/HANDOFF.md](docs/HANDOFF.md) for ownership, dependencies and exit criteria. Its references cover feature scope, design contracts and Smithay support.
3. Match the task to an item in [docs/TODO.md](docs/TODO.md). Check [README.md](README.md) for the interface and supported test commands. Keep unmet prerequisites visible when working ahead of a gate.

## Work and review

- Assign one writer per path in this checkout. Agree on shared interfaces and test fixtures before splitting work. Preserve other edits and commit only the intended paths and hunks.
- Review the actual changes here. Check the success case and a meaningful failure case. Test the combined files, including new files, and repeat affected checks after corrections. Temporary build inputs are disposable, never a development base.
- **Commit each logical change separately as soon as its checks pass.** Include its tests and relevant documentation. Leave unrelated edits untouched.
- Use one short Conventional Commit subject without a body or trailers. Development commits may be unsigned. Keep PR descriptions to one brief sentence.

## Implementation

- Use the pinned Nix dev shell, stable Rust and the project's nightly rustfmt with `Module` import grouping. Declare shared crates once in `[workspace.dependencies]` and inherit them with `workspace = true`; keep feature choices in the consuming crate.
- Keep deterministic policy separate from Wayland and DRM handling. A requested layout or submitted frame is not proof of presentation. Base focus, input and capture decisions on confirmed state, including after cancellation, hotplug and lock.
- Keep test input out of production sessions. Exercise real client-visible behavior with isolated fixtures, not assertions about source text. Synchronize on client events, revisions or completed frames with bounded deadlines, not sleeps.

## Verification and delivery

- Run the narrowest checks covering the changed behavior and its callers. Use `nix develop -c cargo test --locked -p <crate> <filter>` for focused Rust tests. Check that the intended cases actually ran. Use the matching `cargo xtask` target for opt-in headless tests and the named flake check for installed or VM behavior. Run resource-intensive batches through `bg-run` when available.
- Use private runtimes, synthetic content and disposable VKMS guests for unattended work. Never use an existing host runner as a status probe. A trial can switch VTs. Get explicit approval before host login, VT, device or power actions. Notify the operator if fresh VT authorization is needed. Leave an armed runner and the user's settings unchanged unless asked.
- Track active work in [docs/TODO.md](docs/TODO.md) as it starts. Update it and [CHANGELOG.md](CHANGELOG.md) here at each verified milestone under the same stage and item ID. Put usage changes in the README. Mark an item complete only after review and passing checks. Keep stage exits open for missing evidence. Report headless, guest and physical results separately; virtual input cannot prove touchpad feel, panel signaling or hardware recovery.
