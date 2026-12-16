# Tuned GPUI build

Normal Cargo builds use the upstream revision in `Cargo.toml`. On Linux, run:

```sh
scripts/tuned-gpui.sh check -p sonora
scripts/tuned-gpui.sh run -p sonora --release
```

The Arch local package uses this renderer by default. The wrapper extracts the
pinned revision from `vendor/gpui` or Cargo’s Git checkout, or clones the
upstream repository, applies `scripts/gpui-renderer.patch` to a temporary
copy, and uses a private manifest and lockfile. Cargo keeps build artifacts
in `target` or `$CARGO_TARGET_DIR`. The first argument is the Cargo command.
The temporary lockfile needs to resolve local GPUI paths, so omit `--locked`.

The patch delays pipeline creation and font fallback discovery, reuses font
mappings, tries Vulkan before GL and limits scratch textures for blurred
layers. Both dual-source and two-pass backdrop composition sample the same
half-resolution pyramid. Active and inactive frame limits are independent.

Keep GPUI's default frame latency at every window size. Reducing it from
two to one above 24 MiB per image left only two swapchain images on
NVIDIA Wayland. On Niri, the window could briefly disappear when the
scrollbar faded out.

To refresh after a GPUI update, rebase the renderer changes in `vendor/gpui`
onto the new pinned revision, run `cargo fmt --all --check`, `cargo clippy`
and `cargo test -p gpui_renderer_wgpu` there, then update `rev` in the
wrapper and regenerate the patch from the Sonora root:

```sh
git -C vendor/gpui diff <pinned-revision> HEAD -- crates > scripts/gpui-renderer.patch
```
