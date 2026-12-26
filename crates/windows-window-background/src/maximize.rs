//! WM_GETMINMAXINFO uses monitor-relative positions and physical sizes.
//! The outer rect and the client of our captionless maximized window must
//! coincide. Otherwise taskbar Peek shows the invisible resize border as an
//! inset and the content jumps up and left when Windows activates the HWND.
pub(super) fn bounds(monitor: [i32; 4], work: [i32; 4]) -> Option<[i32; 4]> {
    let [left, top, right, bottom] = work;
    if left < monitor[0]
        || top < monitor[1]
        || right > monitor[2]
        || bottom > monitor[3]
        || left >= right
        || top >= bottom
    {
        return None;
    }
    Some([
        left - monitor[0],
        top - monitor[1],
        right - left,
        bottom - top,
    ])
}

#[cfg(test)]
mod tests {
    use super::bounds;

    #[test]
    fn peek_and_client_have_no_invisible_frame_offset() {
        let display = [0, 0, 2880, 1800];
        assert_eq!(
            bounds(display, [0, 0, 2880, 1716]),
            Some([0, 0, 2880, 1716])
        );
        assert_eq!(bounds(display, display), Some([0, 0, 2880, 1800]));
    }

    #[test]
    fn monitor_origin_and_taskbar_edge_are_respected_without_dpi_rescaling() {
        let left = [-2560, -320, 0, 1120];
        assert_eq!(
            bounds(left, [-2496, -320, 0, 1120]),
            Some([64, 0, 2496, 1440])
        );
        assert_eq!(
            bounds(left, [-2560, -272, 0, 1120]),
            Some([0, 48, 2560, 1392])
        );
        assert_eq!(
            bounds(left, [-2560, -320, -60, 1120]),
            Some([0, 0, 2500, 1440])
        );
        assert_eq!(bounds(left, [0; 4]), None);
    }
}
