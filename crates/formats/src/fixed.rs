//! Format adapters resolve presentation metadata. The reader only sees canvas
//! placement and pairs, keeping source order stable for bookmarks and search.
use rebook_publication::{
    FIXED_CANVAS_CENTER, FIXED_CANVAS_LEFT, FIXED_CANVAS_PAIR, FIXED_CANVAS_PROPERTY,
    FIXED_CANVAS_RIGHT, FIXED_CANVAS_RTL, FIXED_CANVAS_SECOND, SpineItem,
};

/// Defaults for publications where every chapter represents one page.
#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct CanvasOptions {
    pub rtl: bool,
    pub size: Option<[u32; 2]>,
    pub ignore_body_margins: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Placement {
    Auto,
    Left,
    Right,
    Center,
}

/// A flow section breaks a spread. Nonlinear pages can be opened individually
/// but never consume a slot in the main sequence.
pub(crate) fn annotate(
    items: &mut [SpineItem],
    rtl: bool,
    classify: impl Fn(&SpineItem, bool) -> Option<Placement>,
) {
    let mut pending: Option<usize> = None;
    let mut first = true;
    for i in 0..items.len() {
        let page = &mut items[i];
        let placement = classify(page, first && page.linear);
        if page.linear {
            first = false;
        }
        let Some(placement) = placement else {
            if page.linear {
                pending = None;
            }
            continue;
        };
        page.properties.push(FIXED_CANVAS_PROPERTY.into());
        if rtl {
            page.properties.push(FIXED_CANVAS_RTL.into());
        }
        let right = match placement {
            Placement::Center => {
                page.properties.push(FIXED_CANVAS_CENTER.into());
                if page.linear {
                    pending = None;
                }
                continue;
            }
            Placement::Left => {
                page.properties.push(FIXED_CANVAS_LEFT.into());
                Some(false)
            }
            Placement::Right => {
                page.properties.push(FIXED_CANVAS_RIGHT.into());
                Some(true)
            }
            Placement::Auto => None,
        };
        if !page.linear {
            continue;
        }
        // Two forced starts leave the earlier slot unpaired. A forced end
        // without a preceding start stays alone on its authored side.
        if right == Some(rtl) {
            pending = Some(i);
        } else if let Some(start) = pending.take() {
            page.properties.push(FIXED_CANVAS_SECOND.into());
            items[start].properties.push(FIXED_CANVAS_PAIR.into());
        } else if right.is_none() {
            pending = Some(i);
        }
    }
}
