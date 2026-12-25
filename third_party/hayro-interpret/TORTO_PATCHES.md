# Local hayro-interpret 0.10.0 patch

Based on the crates.io release at 3edadef18b22fa36c9e836306beac99282fa1ff7 (Apache-2.0 OR MIT). The crate retains both license files. Embedded fonts are supplied by the upstream hayro-font dependency.

In `src/x_object/form.rs`, preserve the backdrop when a transparency group is non-isolated and non-knockout, with normal blending, full opacity and no soft mask at the group boundary. Painting its children directly under the existing transform and clip lets Multiply highlights blend with the underlying page. Other groups retain the upstream layer path.

Regression coverage lives in `crates/formats/src/pdf/feedback.rs`.
