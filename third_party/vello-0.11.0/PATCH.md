# wgpu 31 compatibility for Torto #231

Source: crates.io vello-0.11.0, upstream commit `f3000c8d9e7a9c7e6abb09b9587238bf8b4860ff`.
Archive SHA-256: `913abde56cab6131b62c0cc69b1a93b671d3c34b3097beb3714fd1dc93be8115`. Cargo.toml.orig is unmodified.

Use wgpu 31.0.1 to include gfx-rs/wgpu#10124 on older Intel Vulkan drivers.
The application, egui and Vello must share one wgpu Device. Keep default
texture binding dimensions and identity swizzles, and use the renamed sRGB
query where applicable. Remove the local override when a compatible upstream
release supports the same wgpu version. Check the desktop dependency tree
and rerun the native alpha and layer tests before removing it.
