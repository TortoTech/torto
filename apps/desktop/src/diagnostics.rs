pub(crate) use rebook_app_core::diagnostics::*;
#[cfg(all(target_os = "windows", feature = "memory-profiling"))]
pub(crate) fn memory_checkpoint(stage: &'static str) {
    let (working, private) = process_memory();
    let (live, peak) = rebook_windows_window_background::rust_allocation_bytes();
    log(
        "memory.probe",
        &[
            Field::Text("stage", stage),
            Field::Usize("working_set_bytes", working),
            Field::Usize("private_bytes", private),
            Field::Usize("rust_live_bytes", live),
            Field::Usize("rust_peak_bytes", peak),
        ],
    );
    println!(
        "{stage}: working={:.2} MiB private={:.2} MiB rust_live={:.2} MiB rust_peak={:.2} MiB",
        working as f64 / 1_048_576.0,
        private as f64 / 1_048_576.0,
        live as f64 / 1_048_576.0,
        peak as f64 / 1_048_576.0
    );
}

/// Process counters stay separate from estimated cache/GPU allocations.
#[cfg(target_os = "windows")]
pub(crate) fn process_memory() -> (usize, usize) {
    rebook_windows_window_background::process_memory().unwrap_or_default()
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn process_memory() -> (usize, usize) {
    (0, 0)
}

/// Collect startup intervals on the event-loop thread. The existing GPU log
/// worker writes the batch, so measurements don't add synchronous disk access.
#[derive(Default)]
struct StartupTiming {
    last: Option<std::time::Instant>,
    intervals: Vec<Field<'static>>,
}

thread_local! {
    static STARTUP: std::cell::RefCell<StartupTiming> = Default::default();
}

pub(crate) fn begin_startup() {
    STARTUP.with_borrow_mut(|timing| timing.last = Some(std::time::Instant::now()));
}

pub(crate) fn startup_step(name: &'static str) {
    STARTUP.with_borrow_mut(|timing| {
        if let Some(last) = timing.last.as_mut() {
            let now = std::time::Instant::now();
            timing
                .intervals
                .push(Field::U64(name, (now - *last).as_millis() as u64));
            *last = now;
        }
    });
}

pub(crate) fn take_startup_timings() -> Vec<Field<'static>> {
    STARTUP.take().intervals
}
