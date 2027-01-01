# Yambaru

> **Experimental.** Keep a known working session available for recovery.

Yambaru is a tiling Wayland compositor for Linux, written in Rust. It runs
natively, nested inside another Wayland session, or headless.

- Dynamic workspaces per display, shared windows, scrolling columns,
  master-stack, deck, grids, recursive splits and floating windows.
- Three-finger drag, four-finger navigation and a live workspace overview.
- Vulkan rendering, per-display fractional scaling, optional HDR and SDR capture.
- Configurable shortcuts and window rules, `yam` IPC and optional XWayland.

Yambaru requires `io_uring` at runtime. There is no polling fallback.

## Build

On x86_64 Linux with Nix's `nix-command` and `flakes` features enabled,
run from the repository root:

```sh
nix build .#yambaru
```

The build produces `result/bin/yambaru` (the compositor) and
`result/bin/yam` (its command-line client).

## License

Licensed under either the [MIT License](https://opensource.org/license/mit) or the
[Apache License 2.0](https://www.apache.org/licenses/LICENSE-2.0), at your option.
