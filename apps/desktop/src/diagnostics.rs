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
    startup::begin();
    STARTUP.with_borrow_mut(|timing| timing.last = Some(std::time::Instant::now()));
}

pub(crate) fn startup_step(name: &'static str) {
    STARTUP.with_borrow_mut(|timing| {
        if let Some(last) = timing.last.as_mut() {
            let now = std::time::Instant::now();
            startup::event(name.strip_suffix("_ms").unwrap_or(name));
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

/// Only a typed, public-safe summary can reach the feedback transport. Raw
/// messages (including parser input, paths and driver dumps) stay local.
pub(crate) struct StartupReport(String);

impl StartupReport {
    pub(crate) fn for_error(error: &(dyn std::error::Error + 'static)) -> Self {
        let mut cause = Some(error);
        while let Some(current) = cause {
            if let Some(io) = current.downcast_ref::<std::io::Error>() {
                let reason = match io.raw_os_error() {
                    Some(code) => format!("{:?} (os error {code})", io.kind()),
                    None => format!("{:?}", io.kind()),
                };
                return Self::build(&reason);
            }
            if let Some(json) = current.downcast_ref::<serde_json::Error>() {
                return Self::build(&format!(
                    "JSON {:?} at line {} column {}",
                    json.classify(),
                    json.line(),
                    json.column()
                ));
            }
            cause = current.source();
        }
        // Some windowing errors are flattened to strings by the event loop.
        // Extract only recognizable error codes, never arbitrary error text.
        let text = error.to_string();
        let code = regex::Regex::new(r"\b(?:os error -?[0-9]{1,10}|0x[0-9A-Fa-f]{8})\b")
            .unwrap()
            .find(&text);
        Self::build(code.map_or("initialization failed", |m| m.as_str()))
    }

    #[cfg(any(windows, test))]
    pub(crate) fn access_violation(code: u32) -> Self {
        Self::build(&format!("Windows access violation 0x{code:08X}"))
    }

    fn build(reason: &str) -> Self {
        let (stage, trace) = startup::finish();
        Self(format!(
            "Startup failure: {stage} · {reason}\n\n本次运行日志（已脱敏）\n```text\n{trace}\n```"
        ))
    }

    pub(crate) fn description(&self) -> &str {
        &self.0
    }
}
