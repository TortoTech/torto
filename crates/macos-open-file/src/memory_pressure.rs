//! macOS does not deliver winit's mobile memory_warning callback.
use std::ffi::{c_ulong, c_void};
use std::ptr::{self, NonNull};

type Handler = extern "C" fn(*mut c_void);

// From dispatch/source.h. A null target queue selects the default global queue.
const WARN: c_ulong = 0x02;
const CRITICAL: c_ulong = 0x04;

unsafe extern "C" {
    static _dispatch_source_type_memorypressure: u8;
    fn dispatch_source_create(
        kind: *const u8,
        handle: usize,
        mask: c_ulong,
        queue: *mut c_void,
    ) -> *mut c_void;
    fn dispatch_set_context(source: *mut c_void, context: *mut c_void);
    fn dispatch_set_finalizer_f(source: *mut c_void, finalizer: Handler);
    fn dispatch_source_set_event_handler_f(source: *mut c_void, handler: Handler);
    fn dispatch_activate(source: *mut c_void);
    fn dispatch_source_cancel(source: *mut c_void);
    fn dispatch_release(source: *mut c_void);
}

/// Keep the source alive for the event loop's lifetime. Callbacks only post
/// events, so cancellation never needs to wait on the UI thread.
pub struct MemoryPressureMonitor(NonNull<c_void>);

impl MemoryPressureMonitor {
    pub fn new<F: Fn() + Send + Sync + 'static>(notify: F) -> Option<Self> {
        extern "C" fn event<F: Fn()>(context: *mut c_void) {
            // SAFETY: The source owns the callback until its finalizer runs.
            let notify = unsafe { &*context.cast::<F>() };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(notify));
        }

        extern "C" fn finalize<F>(context: *mut c_void) {
            // SAFETY: libdispatch finalizes once, after pending handlers finish.
            unsafe { drop(Box::from_raw(context.cast::<F>())) };
        }

        // SAFETY: The source type is a system singleton. Set the matching
        // context, handler and finalizer before activating this owned source.
        unsafe {
            let source = NonNull::new(dispatch_source_create(
                &raw const _dispatch_source_type_memorypressure,
                0,
                WARN | CRITICAL,
                ptr::null_mut(),
            ))?;
            dispatch_set_context(source.as_ptr(), Box::into_raw(Box::new(notify)).cast());
            dispatch_set_finalizer_f(source.as_ptr(), finalize::<F>);
            dispatch_source_set_event_handler_f(source.as_ptr(), event::<F>);
            dispatch_activate(source.as_ptr());
            Some(Self(source))
        }
    }
}

impl Drop for MemoryPressureMonitor {
    fn drop(&mut self) {
        // SAFETY: We own the create reference. Dispatch retains the source
        // through any callback already running on its queue.
        unsafe {
            dispatch_source_cancel(self.0.as_ptr());
            dispatch_release(self.0.as_ptr());
        }
    }
}
