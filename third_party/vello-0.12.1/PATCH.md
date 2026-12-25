# wgpu 31 compatibility for Torto #231

Source: crates.io vello-0.12.1, upstream commit `628e75b681b5b5710432fe6b474c252807ec7c19`.
Archive SHA-256: `84afccdc4b167bcaceb71833070c7429d6903773bab2d05735506efdff77152d`. Cargo.toml.orig is unmodified.

Use wgpu 31.0.1 to include gfx-rs/wgpu#10124 on older Intel Vulkan drivers.
The application, egui and Vello must share one wgpu Device. Keep default
texture binding dimensions and identity swizzles, and use the renamed sRGB
query where applicable. Remove this compatibility patch when upstream supports
the application's wgpu version.

Keep the renderer's buffer-pool trim and clear methods until the application
can release idle buffers through upstream APIs. These methods only evict
unused buffers. They do not invalidate cached scenes or uploaded images.
Run the native alpha, retained layer, and image replay pixel tests when
updating either patch.
