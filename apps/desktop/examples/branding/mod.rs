use std::error::Error;
use std::fs;
use std::path::Path;

use image::{ImageBuffer, RgbaImage};
use resvg::{tiny_skia, usvg};

pub struct Source {
    tree: usvg::Tree,
}

impl Source {
    pub fn load(root: &Path) -> Result<Self, Box<dyn Error>> {
        let svg = fs::read(root.join("assets/logo.svg"))?;
        let tree = usvg::Tree::from_data(&svg, &usvg::Options::default())?;
        Ok(Self { tree })
    }

    #[allow(dead_code)]
    pub fn render(&self, size: u32) -> Result<RgbaImage, Box<dyn Error>> {
        let scale = size as f32 / self.tree.size().width();
        self.render_with_transform(size, tiny_skia::Transform::from_scale(scale, scale))
    }

    pub fn render_tile(&self, size: u32) -> Result<RgbaImage, Box<dyn Error>> {
        // Crop the 64px outer margin in assets/logo.svg so the 896x896 rounded
        // tile fills the icon canvas cleanly on Windows taskbar and desktop.
        const TILE_INSET: f32 = 64.0;
        let tile_width = self.tree.size().width() - TILE_INSET * 2.0;
        let scale = size as f32 / tile_width;
        let transform = tiny_skia::Transform::from_translate(-TILE_INSET, -TILE_INSET)
            .post_scale(scale, scale);
        self.render_with_transform(size, transform)
    }

    fn render_with_transform(
        &self,
        size: u32,
        transform: tiny_skia::Transform,
    ) -> Result<RgbaImage, Box<dyn Error>> {
        // Render the vector at each target size, avoiding resampling fringes
        // around the transparent tile and retaining the small facial details.
        let mut pixels =
            tiny_skia::Pixmap::new(size, size).ok_or("could not allocate logo pixels")?;
        resvg::render(&self.tree, transform, &mut pixels.as_mut());
        // tiny-skia stores premultiplied RGBA; PNG/image use straight alpha.
        // Unpremultiply edges to avoid dark fringes on light backgrounds.
        let rgba: Vec<u8> = pixels
            .pixels()
            .iter()
            .flat_map(|pixel| {
                let color = pixel.demultiply();
                [color.red(), color.green(), color.blue(), color.alpha()]
            })
            .collect();
        let image =
            ImageBuffer::from_raw(size, size, rgba).ok_or("invalid logo pixel dimensions")?;
        Ok(image)
    }
}
