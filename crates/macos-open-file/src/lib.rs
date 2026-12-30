#![deny(unsafe_code)]

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
    use objc2::sel;
    use objc2_app_kit::{NSApplication, NSWindowStyleMask};
    use objc2_foundation::{MainThreadMarker, NSArray, NSPoint, NSRect, NSURL};
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;

    const TRAFFIC_LIGHT_LEFT_MARGIN: f64 = 14.0;
    const TRAFFIC_LIGHT_CONTROLS_GAP: f64 = 16.0;

    /// Select one file in Finder's main viewer. Unlike activateFileViewerSelectingURLs,
    /// this NSWorkspace method reports whether Finder accepted the request.
    pub fn reveal_in_finder(path: &std::path::Path) -> std::io::Result<()> {
        use objc2_app_kit::NSWorkspace;
        use objc2_foundation::NSString;
        let _main = MainThreadMarker::new()
            .ok_or_else(|| std::io::Error::other("Finder selection requires the main thread"))?;
        let path = path.to_str().ok_or(std::io::ErrorKind::InvalidInput)?;
        objc2::rc::autoreleasepool(|_| {
            let file = NSString::from_str(path);
            let root = NSString::from_str("");
            // SAFETY: Both strings live for the entire synchronous call. An empty
            // root tells Finder to select the full path in its main viewer.
            let selected = unsafe {
                NSWorkspace::sharedWorkspace()
                    .selectFile_inFileViewerRootedAtPath(Some(&file), &root)
            };
            if selected {
                Ok(())
            } else {
                Err(std::io::Error::other("Finder could not reveal the file"))
            }
        })
    }

    /// Align the existing traffic lights with the custom header and return the
    /// horizontal inset in logical content coordinates. AppKit owns fullscreen
    /// layout; only windowed full-size content windows are adjusted.
    pub fn layout_titlebar_buttons(window_id: u64, header_height: f32) -> Option<f32> {
        if !header_height.is_finite() || header_height <= 0.0 {
            return None;
        }
        let marker = MainThreadMarker::new()?;
        let application = NSApplication::sharedApplication(marker);
        // SAFETY: AppKit owns all queried objects for this synchronous main-thread
        // operation. Only public NSWindow/NSView methods are used, with no retained
        // raw references, delegate changes, replacement buttons or reparenting.
        unsafe {
            // winit 0.30 uses the NSWindow address as its opaque ID. Match
            // against live AppKit objects; never dereference the supplied ID.
            let windows = application.windows();
            let window = windows.iter().find(|w| (&**w as *const _ as usize as u64) == window_id)
                .map_or(std::ptr::null_mut(), |w| &*w as *const _ as *mut AnyObject);
            if window.is_null() { return None; }
            let style: NSWindowStyleMask = objc2::msg_send![window, styleMask];
            if !style.contains(NSWindowStyleMask::FullSizeContentView)
                || style.contains(NSWindowStyleMask::FullScreen) {
                return None;
            }
            let content: *mut AnyObject = objc2::msg_send![window, contentView];
            if content.is_null() { return None; }
            let bounds: NSRect = objc2::msg_send![content, bounds];
            if bounds.size.height < f64::from(header_height) { return None; }
            let flipped: Bool = objc2::msg_send![content, isFlipped];
            let center_y = bounds.origin.y + if flipped.as_bool() {
                f64::from(header_height) * 0.5
            } else {
                bounds.size.height - f64::from(header_height) * 0.5
            };
            // Measure in content coordinates since AppKit's title bar views
            // can use a different origin or orientation from the content view.
            let mut buttons: [_; 3] = std::array::from_fn(|kind| {
                let button: *mut AnyObject = objc2::msg_send![window, standardWindowButton: kind];
                if button.is_null() {
                    return None;
                }
                let parent: *mut AnyObject = objc2::msg_send![button, superview];
                if parent.is_null() {
                    return None;
                }
                let frame: NSRect = objc2::msg_send![button, frame];
                let rect: NSRect = objc2::msg_send![parent, convertRect: frame toView: content];
                Some((button, parent, frame, rect))
            });
            let left = buttons.iter().flatten()
                .map(|(_, _, _, rect)| rect.origin.x)
                .reduce(f64::min)?;
            // Move the cluster together to keep AppKit's spacing between buttons.
            let delta_x = bounds.origin.x + TRAFFIC_LIGHT_LEFT_MARGIN - left;
            if delta_x.abs() > 0.25 || buttons.iter().flatten()
                .any(|(_, _, _, rect)| (rect.origin.y + rect.size.height * 0.5 - center_y).abs() > 0.25)
            {
                let ca_tx = AnyClass::get("CATransaction");
                if let Some(cls) = ca_tx {
                    let _: () = objc2::msg_send![cls, begin];
                    let _: () = objc2::msg_send![cls, setDisableActions: Bool::YES];
                }
                for &(button, parent, frame, rect) in buttons.iter().flatten() {
                    let target = NSPoint::new(
                        rect.origin.x + rect.size.width * 0.5 + delta_x,
                        center_y,
                    );
                    let target: NSPoint = objc2::msg_send![parent, convertPoint: target fromView: content];
                    let origin = NSPoint::new(
                        target.x - frame.size.width * 0.5,
                        target.y - frame.size.height * 0.5,
                    );
                    let _: () = objc2::msg_send![button, setFrameOrigin: origin];
                }
                if let Some(cls) = ca_tx {
                    let _: () = objc2::msg_send![cls, commit];
                }
                for (button, parent, _, rect) in buttons.iter_mut().flatten() {
                    let frame: NSRect = objc2::msg_send![*button, frame];
                    *rect = objc2::msg_send![*parent, convertRect: frame toView: content];
                }
            }
            let right = buttons.iter().flatten()
                .map(|(_, _, _, rect)| rect.origin.x + rect.size.width - bounds.origin.x)
                .reduce(f64::max)?;
            Some((right + TRAFFIC_LIGHT_CONTROLS_GAP) as f32)
        }
    }

    /// Synchronize the native macOS traffic-light buttons' opacity and visibility
    /// with the custom reader header fade.
    pub fn set_titlebar_buttons_visibility(window_id: u64, visibility: f32, interactive: bool) {
        let Some(marker) = MainThreadMarker::new() else {
            return;
        };
        let application = NSApplication::sharedApplication(marker);
        let alpha = visibility.clamp(0.0, 1.0);
        // SAFETY: synchronous main-thread AppKit/Core Animation property update on
        // the existing standard window buttons; no retained pointers or delegate changes.
        unsafe {
            // winit 0.30 uses the NSWindow address as its opaque ID. Match
            // against live AppKit objects; never dereference the supplied ID.
            let windows = application.windows();
            let window = windows.iter().find(|w| (&**w as *const _ as usize as u64) == window_id)
                .map_or(std::ptr::null_mut(), |w| &*w as *const _ as *mut AnyObject);
            if window.is_null() {
                return;
            }
            let style: NSWindowStyleMask = objc2::msg_send![window, styleMask];
            if !style.contains(NSWindowStyleMask::FullSizeContentView) {
                return;
            }
            let fullscreen = style.contains(NSWindowStyleMask::FullScreen);
            let target_opacity = if fullscreen { 1.0_f32 } else { alpha };
            let target_enabled = Bool::new(interactive && (fullscreen || alpha > 0.01));
            let ca_tx = AnyClass::get("CATransaction");
            if let Some(cls) = ca_tx {
                let _: () = objc2::msg_send![cls, begin];
                let _: () = objc2::msg_send![cls, setDisableActions: Bool::YES];
            }
            for kind in 0_usize..3 {
                let button: *mut AnyObject = objc2::msg_send![window, standardWindowButton: kind];
                if button.is_null() {
                    continue;
                }
                let layer: *mut AnyObject = objc2::msg_send![button, layer];
                if !layer.is_null() {
                    let _: () = objc2::msg_send![layer, setOpacity: target_opacity];
                } else {
                    let _: () = objc2::msg_send![button, setAlphaValue: f64::from(target_opacity)];
                }
                let was_enabled: Bool = objc2::msg_send![button, isEnabled];
                if was_enabled.as_bool() != target_enabled.as_bool() {
                    let _: () = objc2::msg_send![button, setEnabled: target_enabled];
                }
                let was_hidden: Bool = objc2::msg_send![button, isHidden];
                if was_hidden.as_bool() {
                    let _: () = objc2::msg_send![button, setHidden: Bool::NO];
                }
            }
            if let Some(cls) = ca_tx {
                let _: () = objc2::msg_send![cls, commit];
            }
        }
    }

    pub enum AppRequest {
        Open(PathBuf),
        Reopen,
        Quit,
    }
    type Callback = Rc<dyn Fn(AppRequest)>;
    thread_local! {
        static CALLBACK: RefCell<Option<Callback>> = const { RefCell::new(None) };
    }
    unsafe extern "C" {
        fn class_addMethod(
            class: *const AnyClass,
            selector: Sel,
            implementation: Imp,
            types: *const std::ffi::c_char,
        ) -> Bool;
    }

    // AppKit invokes this on its existing delegate. No ivars, object class,
    // delegate identity or lifecycle methods are changed.
    unsafe extern "C" fn open_urls(
        _delegate: &AnyObject,
        _selector: Sel,
        _application: &NSApplication,
        urls: &NSArray<NSURL>,
    ) {
        let callback = CALLBACK.with(|slot| slot.borrow().clone());
        let Some(callback) = callback else {
            return;
        };
        for url in urls {
            if !unsafe { url.isFileURL() } {
                continue;
            }
            if let Some(path) = unsafe { url.path() } {
                callback(AppRequest::Open(path.to_string().into()));
            }
        }
    }

    unsafe extern "C" fn reopen(_: &AnyObject, _: Sel, _: &NSApplication, _: Bool) -> Bool {
        if let Some(callback) = CALLBACK.with(|slot| slot.borrow().clone()) {
            callback(AppRequest::Reopen);
            return Bool::NO;
        }
        Bool::YES
    }

    unsafe extern "C" fn should_terminate(_: &AnyObject, _: Sel, _: &NSApplication) -> usize {
        if let Some(callback) = CALLBACK.with(|slot| slot.borrow().clone()) {
            // Defer termination to the normal save-and-exit path. AppKit's
            // immediate termination would skip saving background readers.
            callback(AppRequest::Quit);
            return 0; // NSTerminateCancel
        }
        1 // NSTerminateNow
    }

    /// Keeps the file-open callback alive on AppKit's main thread.
    pub struct OpenFileHandler {
        _main_thread: MainThreadMarker,
    }
    impl Drop for OpenFileHandler {
        fn drop(&mut self) {
            CALLBACK.with(|slot| slot.borrow_mut().take());
        }
    }

    /// Extends winit 0.30's delegate without replacing it. Call after building
    /// the event loop and before entering it.
    pub fn install(on_open: impl Fn(AppRequest) + 'static) -> Result<OpenFileHandler, std::io::Error> {
        let mtm = MainThreadMarker::new().ok_or_else(|| {
            std::io::Error::other("macOS application must start on the main thread")
        })?;
        if CALLBACK.with(|slot| slot.borrow().is_some()) {
            return Err(std::io::Error::other(
                "file-open callback is already installed",
            ));
        }
        let application = NSApplication::sharedApplication(mtm);
        // SAFETY: the main-thread marker above guarantees AppKit access here.
        let delegate = unsafe { application.delegate() }.ok_or_else(|| {
            std::io::Error::other(
                "create the window event loop before installing file-open handling",
            )
        })?;
        // SAFETY: every protocol object is an Objective-C object. Erasing the
        // protocol bound leaves its identity, ownership and runtime class intact.
        let delegate: objc2::rc::Retained<AnyObject> =
            unsafe { objc2::rc::Retained::cast(delegate) };
        let class = delegate.class();
        let selector = sel!(application:openURLs:);
        // SAFETY: void(id, SEL, NSApplication*, NSArray*) matches v@:@@ and the
        // AppKit protocol. The erased IMP is called only through that selector.
        let implementation: Imp = unsafe {
            std::mem::transmute::<
                unsafe extern "C" fn(&AnyObject, Sel, &NSApplication, &NSArray<NSURL>),
                Imp,
            >(open_urls)
        };
        if let Some(method) = class.instance_method(selector) {
            if !std::ptr::fn_addr_eq(method.implementation(), implementation) {
                return Err(std::io::Error::other(
                    "application delegate already handles file URLs",
                ));
            }
        } else {
            // SAFETY: main-thread registration of an absent method; never
            // replaces winit's delegate or any of its existing methods.
            let added =
                unsafe { class_addMethod(class, selector, implementation, c"v@:@@".as_ptr()) };
            if !added.as_bool() {
                return Err(std::io::Error::other(
                    "could not register file-open handling",
                ));
            }
        }
        // SAFETY: signatures are the NSApplicationDelegate methods, with
        // NSUInteger for NSApplicationTerminateReply and a target-specific BOOL.
        // Only fill absent methods on winit's existing delegate.
        unsafe {
            let reopen_imp = std::mem::transmute::<
                unsafe extern "C" fn(&AnyObject, Sel, &NSApplication, Bool) -> Bool, Imp
            >(reopen);
            let quit_imp = std::mem::transmute::<
                unsafe extern "C" fn(&AnyObject, Sel, &NSApplication) -> usize, Imp
            >(should_terminate);
            let boolean = if cfg!(target_arch = "aarch64") {c"B@:@B"} else {c"c@:@c"};
            for (sel, imp, signature) in [
                (sel!(applicationShouldHandleReopen:hasVisibleWindows:), reopen_imp, boolean),
                (sel!(applicationShouldTerminate:), quit_imp, c"Q@:@"),
            ] {
                if class.instance_method(sel).is_none()
                    && !class_addMethod(class, sel, imp, signature.as_ptr()).as_bool()
                {
                    return Err(std::io::Error::other("could not register window lifecycle handling"));
                }
            }
        }
        CALLBACK.with(|slot| *slot.borrow_mut() = Some(Rc::new(on_open)));
        Ok(OpenFileHandler { _main_thread: mtm })
    }
}

#[cfg(target_os = "macos")]
pub use macos::{AppRequest, OpenFileHandler, install, reveal_in_finder};

#[cfg(target_os = "macos")]
pub use macos::{layout_titlebar_buttons, set_titlebar_buttons_visibility};

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod memory_pressure;
#[cfg(target_os = "macos")]
pub use memory_pressure::MemoryPressureMonitor;
