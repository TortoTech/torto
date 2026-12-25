# Local hayro-interpret 0.8.0 patch

Based on the crates.io release at ea9c81dc70cde40c64205986fdcfcd481fe934d8 (Apache-2.0 OR MIT). Both license files and embedded asset notices are included.

In `src/x_object/form.rs`, preserve the backdrop when a transparency group is non-isolated and non-knockout, with normal blending, full opacity and no soft mask at the group boundary. Painting its children directly under the existing transform and clip lets Multiply highlights blend with the underlying page. Other groups retain the upstream layer path.

Regression coverage lives in `crates/formats/src/pdf/feedback.rs`.
