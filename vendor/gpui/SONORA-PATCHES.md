# Sonora GPUI patches

Source: https://github.com/sonorahq/gpui at c208660a094818e9c0e9aca8c9611568fc939ad3.
The source workspace, assets and Apache license are vendored here. The root Cargo
manifest patches this git source to local crates; gpui and gpui_platform retain
the same pinned revision. No Cargo registry or git checkout is modified.

- gpui_renderer_wgpu: initialize Vulkan alone, test adapter/device/surface configuration,
  then initialize GL only if Vulkan fails. Device recovery uses the same sequence.
  Shared windows reuse their existing instance and device.
- gpui: apply frame_interval only while active. Sonora configures the inactive
  limit independently. Mandatory presentations still bypass both limits.
- Rust 1.98.1 compatibility: use scopeguard for entity leases and strip_prefix
  in the inspector macro and Linux platform. Upstream targets Rust 1.100.
- Text decoration allocation, staged uploads, bind group reuse and retained frames
  use the upstream implementations.
- gpui_renderer_wgpu: keep pyramid backdrop blurs at half resolution and run the
  last four-tap upsample in the glass composite. The cache keeps that same level
  with the sampling margin. Layer blurs still finish at full size.
- gpui_renderer_wgpu: keep the allocation block at 4 MiB so a slightly larger
  render target gets its own allocation. When each target exceeds that size,
  lift one set of non-overlapping layers and draw overlapping groups in place.
  At 24 MiB per target, draw all layers in place and request one queued frame
  on Linux mailbox surfaces. Resizing reevaluates the swapchain budget.
- gpui: schedule idle GPU cleanup for three seconds after the last presentation,
  including when more frames arrived while the cleanup timer was sleeping.
- System fonts: reuse an existing mapping when another family in the same
  font collection is activated later. This preserves fallback order and face indices.
- Cosmic text: resolve a face's fallback families on a missing glyph or an
  explicit prewarm, before the system font coverage check.
- wgpu: create built-in render pipelines on first use. Gaussian passes share a
  growing tile for the clipped area and its kernel margin. Carry its origin
  through the vertical pass, folded composite and layer cache copies.
- Linux: release the shared GPU context when the last window closes. A window
  opened from the tray negotiates its own device again.
