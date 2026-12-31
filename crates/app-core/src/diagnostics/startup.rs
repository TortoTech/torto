//! A bounded copy of this launch's runtime events. It starts before paths or
//! logging are available, and never reads a previous launch's log from disk.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::Path;
use std::time::Instant;

thread_local! {
    static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) };
}

struct Trace {
    start: Instant,
    entries: VecDeque<String>,
    stage: &'static str,
}

pub fn begin() {
    TRACE.set(Some(Trace {
        start: Instant::now(),
        entries: VecDeque::new(),
        stage: "startup",
    }));
    event("startup");
}

fn record(stage: &'static str, detail: impl FnOnce() -> String) {
    TRACE.with_borrow_mut(|trace| {
        let Some(trace) = trace else { return };
        trace.stage = stage;
        if trace.entries.len() == 48 {
            trace.entries.pop_front();
        }
        trace.entries.push_back(format!(
            "[+{}ms] {stage}{}",
            trace.start.elapsed().as_millis(),
            detail()
        ));
    });
}

pub fn event(stage: &'static str) {
    record(stage, String::new);
}

pub fn adapter(backend: &'static str, vendor: u32, device: u32) {
    record("gpu.adapter_info", || {
        format!(" backend={backend} vendor={vendor:#x} device={device:#x}")
    });
}

/// Only inspect the affected file on an actual failure. Path names never
/// enter the trace, including when the path itself is inaccessible.
pub fn file_error(stage: &'static str, path: &Path) {
    record(stage, || match path.symlink_metadata() {
        Ok(meta) => {
            let kind = if meta.is_symlink() {
                "symlink"
            } else if meta.is_dir() {
                "directory"
            } else if meta.is_file() {
                "file"
            } else {
                "other"
            };
            format!(" type={kind} readonly={}", meta.permissions().readonly())
        }
        Err(error) => format!(" metadata={:?}", error.kind()),
    });
}

pub fn finish() -> (&'static str, String) {
    let Some(mut trace) = TRACE.take() else {
        return ("startup", String::new());
    };
    trace.entries.push_back(format!(
        "[+{}ms] app.exit success=false",
        trace.start.elapsed().as_millis()
    ));
    (trace.stage, trace.entries.make_contiguous().join("\n"))
}
