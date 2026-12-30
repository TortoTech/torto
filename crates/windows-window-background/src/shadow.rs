//! Physical-pixel geometry for the Windows 10 frame. The four surfaces meet
//! without overlap, including under the transparent corners of the client.
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub(super) use windows::{Shadow, needs_custom_frame};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Shape {
    width: i32,
    height: i32,
    radius: i32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Strip {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl Shape {
    fn new(width: i32, height: i32, dpi: u32) -> Option<Self> {
        let radius = ((dpi.clamp(96, 768) + 6) / 12) as i32; // 8 logical pixels
        (width > 2 * radius && height > 2 * radius).then_some(Self {
            width,
            height,
            radius,
        })
    }

    fn strips(self) -> [Strip; 4] {
        let r = self.radius;
        let pad = 4 * r;
        let top = Strip {
            x: -pad,
            y: -pad,
            width: self.width + 2 * pad,
            height: pad + r,
        };
        let left = Strip {
            x: -pad,
            y: r,
            width: pad + r,
            height: self.height - 2 * r,
        };
        [
            top,
            Strip {
                y: self.height - r,
                ..top
            },
            left,
            Strip {
                x: self.width - r,
                ..left
            },
        ]
    }
}

// Cache just the two corner masks and the profile of a straight edge per
// window. Resizing stretches the flat spans, moving reuses the layered HWNDs.
struct Mask {
    radius: i32,
    top: Vec<u32>,
    bottom: Vec<u32>,
    side: Vec<u32>,
}

impl Mask {
    fn new(radius: i32) -> Self {
        let span = 5 * radius;
        let scale = 8.0 / radius as f32;
        let pixel = |x: f32, y: f32| {
            let d = (x.hypot(y) * scale - 8.0).max(0.0);
            // A tight contact shadow plus a wider, softer falloff. Pixels
            // are premultiplied black, with focus applied at composition.
            let a = 39.0 * (-d * d / 115.0).exp() + 22.0 * (-d / 2.0).exp();
            (a.round() as u32) << 24
        };
        let distance = |i: i32| (span - i) as f32 - 0.5;
        let corner = |offset: f32| {
            let mut pixels = Vec::with_capacity((span * (span + 1)) as usize);
            for y in 0..span {
                let dy = (distance(y) + offset).max(0.0);
                for x in 0..span {
                    pixels.push(pixel(distance(x), dy));
                }
                pixels.push(pixel(0.0, dy));
            }
            pixels
        };
        Self {
            radius,
            top: corner(1.0 / scale),
            bottom: corner(-1.0 / scale),
            side: (0..span).map(|i| pixel(distance(i), 0.0)).collect(),
        }
    }

    fn paint(&self, strip: Strip, pixels: &mut [u32]) {
        let span = self.side.len();
        let mut rows = pixels.chunks_exact_mut(strip.width as usize);
        if strip.y == self.radius {
            let row = rows.next().unwrap();
            row.copy_from_slice(&self.side);
            if strip.x > 0 {
                row.reverse();
            }
            for dest in rows {
                dest.copy_from_slice(row);
            }
            return;
        }
        let top = strip.y < 0;
        let mask = if top { &self.top } else { &self.bottom };
        for (y, row) in rows.enumerate() {
            let start = if top { y } else { span - 1 - y } * (span + 1);
            let (left, rest) = row.split_at_mut(span);
            let (center, right) = rest.split_at_mut(rest.len() - span);
            left.copy_from_slice(&mask[start..start + span]);
            center.fill(mask[start + span]);
            right.copy_from_slice(left);
            right.reverse();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_meet_without_overlap_and_cover_the_corner_cutouts() {
        for (dpi, radius) in [(96, 8), (120, 10), (144, 12), (192, 16), (288, 24)] {
            let shape = Shape::new(961, 599, dpi).unwrap();
            assert_eq!(shape.radius, radius);
            let [top, bottom, left, right] = shape.strips();
            assert_eq!(top.x, left.x);
            assert_eq!(top.y + top.height, radius);
            assert_eq!(bottom.y, shape.height - radius);
            for side in [left, right] {
                assert_eq!(side.y, top.y + top.height);
                assert_eq!(side.y + side.height, bottom.y);
            }
            assert_eq!(left.x + left.width, radius);
            assert_eq!(right.x, shape.width - radius);
            assert_eq!(right.x + right.width, bottom.x + bottom.width);
            assert_eq!(top.width, bottom.width);
            assert!(Shape::new(2 * radius, 599, dpi).is_none());
        }
    }

    #[test]
    fn same_mask_can_resize_without_mirroring_the_vertical_offset() {
        let mask = Mask::new(8);
        for (width, height) in [(17, 17), (960, 598), (1193, 705)] {
            let [top, bottom, left, right] =
                Shape::new(width, height, 96).unwrap().strips().map(|s| {
                    let mut pixels = vec![u32::MAX; (s.width * s.height) as usize];
                    mask.paint(s, &mut pixels);
                    assert!(pixels.iter().all(|p| p & 0x00ff_ffff == 0));
                    pixels
                });
            assert!(left.iter().rev().eq(right.iter()));
            assert!(left[..40].is_sorted());
            assert_eq!(left[0], 0);
            assert!(left[32] > 0);
            let stride = width as usize + 64;
            let upper = &top[27 * stride..28 * stride];
            let lower = &bottom[12 * stride..13 * stride];
            assert!(upper.iter().eq(upper.iter().rev()));
            assert!(upper[0] < upper[32] && upper[32] < upper[40]);
            assert!(upper[40] < lower[40]);
            assert_eq!(upper[40], upper[stride / 2]);
        }
    }
}
