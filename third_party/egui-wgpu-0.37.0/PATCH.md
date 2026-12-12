# wgpu 31 compatibility for Torto #231

Source: crates.io egui-wgpu-0.37.0, upstream commit `7c0b40402271e8d40cda69f87cf3c2617c2e4382`.
Archive SHA-256: `0309cbe1febed48af5b974e4bcc424b35e9664863a4d402697147b57a488c864`. Cargo.toml.orig is unmodified.

Use wgpu 31.0.1 to include gfx-rs/wgpu#10124 on older Intel Vulkan drivers.
The application, egui and Vello must share one wgpu Device. Keep default
texture binding dimensions and identity swizzles, and use the renamed sRGB
query where applicable. Remove the local override when a compatible upstream
release supports the same wgpu version. Check the desktop dependency tree
and rerun the native alpha and layer tests before removing it.
