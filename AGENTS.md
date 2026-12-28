# Yambaru

Yambaru is a Rust Wayland compositor for Linux.

## Start here

1. Identify the target worktree and base commit. The control checkout can lag the reviewed implementation. Use `git worktree list` to locate it; never assume the newest directory is the approved base.
2. Read the local `docs/HANDOFF.md` for ownership, stage dependencies and exit criteria. It and `docs/references/` may exist only in the control checkout. Use the feature plan for scope, the compositor RFC for design contracts and the Smithay survey for protocol support.
3. Match the task to an item in [docs/TODO.md](docs/TODO.md) on the target branch. Check [README.md](README.md) for its actual user interface and supported test commands. Keep unmet prerequisites visible when working ahead of a gate.

## Work and review

- Keep the control checkout for coordination. Assign one writer per path and a separate branch and worktree per implementation. Agree on shared interfaces and test fixtures before splitting work.
- Review the exact candidate against its assigned base in a detached worktree. Check path ownership, the success case and a meaningful failure case. Return findings to the owner. Integrate approved commits in dependency order and verify the combined tree. Review conflict resolutions as new changes.
- Use one short Conventional Commit subject, without a body or trailers. Keep PR descriptions to one brief sentence.

## Implementation

- Use the pinned Nix dev shell, stable Rust and the project's nightly rustfmt with `Module` import grouping. Declare shared crates once in `[workspace.dependencies]` and inherit them with `workspace = true`; keep feature choices in the consuming crate.
- Keep deterministic policy separate from Wayland and DRM handling. A requested layout or submitted frame is not proof of presentation. Base focus, input and capture decisions on confirmed state, including after cancellation, hotplug and lock.
- Keep test input out of production sessions. Exercise real client-visible behavior with isolated fixtures, not assertions about source text. Synchronize on client events, revisions or completed frames with bounded deadlines, not sleeps.

## Verification and delivery

- Run the narrowest checks covering the changed behavior and its callers. Use `nix develop -c cargo test --locked -p <crate> <filter>` for focused Rust tests. Check that the intended cases actually ran. Use the matching `cargo xtask` target for opt-in headless tests and the named flake check for installed or VM behavior. Run resource-intensive batches through `bg-run` when available.
- Use private runtimes, synthetic content and disposable VKMS guests for unattended work. Never use an existing host runner as a status probe. A trial can switch VTs. Get explicit approval before host login, VT, device or power actions. Notify the operator if fresh VT authorization is needed. Leave an armed runner and the user's settings unchanged unless asked.
- Update [docs/TODO.md](docs/TODO.md) and [CHANGELOG.md](CHANGELOG.md) together under the same stage and item ID. Put usage changes in the README. Mark an item complete only after review, integration and passing checks. Keep stage exits open for missing evidence. Report headless, guest and physical results separately; virtual input cannot prove touchpad feel, panel signaling or hardware recovery.
