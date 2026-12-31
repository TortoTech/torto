#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! Native e-book reader: parser -> reading IR -> page layout -> Vello scene -> egui/wgpu.

mod app;
mod async_task;
mod credentials;
mod diagnostics;
mod feedback;
mod fonts;
mod generated_metadata;
mod generated_toc;
mod highlights;
mod http;
mod instance;
mod library;
mod persistence;
mod platform;
mod plugins;
mod preferences;
mod profile;
mod reader;
mod settings;
mod shelf;
mod smoke;
#[cfg(any(windows, test))]
mod startup_watch;
mod statistics;
mod sync;
mod ui;
mod updater;

use std::env;
#[cfg(any(windows, all(target_os = "macos", not(feature = "mac-app-store"))))]
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use app::DesktopApp;

#[cfg(all(target_os = "windows", feature = "memory-profiling"))]
#[global_allocator]
static ALLOCATOR: rebook_windows_window_background::CountingAllocator =
    rebook_windows_window_background::CountingAllocator;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    platform::capture_activation_token();
    #[cfg(windows)]
    if startup_watch::dispatch() {
        return ExitCode::SUCCESS;
    }
    diagnostics::begin_startup();
    let result = run();
    #[cfg(target_os = "linux")]
    let result = result.and_then(|()| updater::linux::relaunch().map_err(Into::into));
    #[cfg(windows)]
    startup_watch::handled();
    let error = result.as_ref().err().map(ToString::to_string);
    if profile::configured() { diagnostics::log(
        "app.exit",
        &[
            diagnostics::Field::Bool("success", error.is_none()),
            diagnostics::Field::Detail("error", error.as_deref().unwrap_or_default()),
        ],
    ); }
    let smoke_result = smoke::finish(error.as_deref());
    match result.and_then(|()| smoke_result.map_err(Into::into)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("torto failed: {error}");
            let report = diagnostics::StartupReport::for_error(error.as_ref());
            if profile::configured() {
                diagnostics::log("startup.failure", &[diagnostics::Field::Detail("report", report.description())]);
            }
            if smoke::enabled() {
                eprintln!("{}", report.description());
            }
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            if !smoke::enabled() {
                show_startup_error(&error.to_string(), &report);
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn show_startup_error(error_text: &str, report: &diagnostics::StartupReport) {
    #[cfg(target_os = "linux")]
    if env::var_os("DISPLAY").is_none() && env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    let mut message = format!("Torto 无法正常启动 / Startup failed\n\n{error_text}");
    #[cfg(target_os = "linux")]
    if profile::configured() && let Some(paths) = rebook_app_core::environment::paths() {
        message.push_str(&format!("\n\nLogs: {}", paths.data.join("logs").display()));
    }
    message.push_str("\n\n是否将错误摘要、系统信息和本次运行的脱敏日志公开上报至 GitHub Issue？");
    let choice = rfd::MessageDialog::new()
        .set_title("Torto")
        .set_level(rfd::MessageLevel::Error)
        .set_description(message)
        .set_buttons(rfd::MessageButtons::OkCancelCustom(
            "上报问题".into(),
            "关闭".into(),
        ))
        .show();
    if matches!(choice, rfd::MessageDialogResult::Ok)
        || matches!(choice, rfd::MessageDialogResult::Custom(ref label) if label == "上报问题")
    {
        let result_message = match feedback::submit_startup_error(report) {
            Ok(url) => format!("问题已上报，感谢反馈！\n{url}"),
            Err(submit_err) => format!("上报失败：{submit_err}"),
        };
        rfd::MessageDialog::new()
            .set_title("Torto")
            .set_level(rfd::MessageLevel::Info)
            .set_description(result_message)
            .show();
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    diagnostics::startup::event("arguments.parse");
    let (launch, bypass_update_lock) = parse_arguments()?;
    let ipc_request = match &launch {
        LaunchMode::Shelf => instance::InstanceRequest::activate(),
        LaunchMode::Open(path) => instance::InstanceRequest::open_book(path),
    };
    diagnostics::startup::event("profile.initialize");
    let profile = match profile::initialize(ipc_request, bypass_update_lock)? {
        profile::StartupOutcome::Ready(profile) => profile,
        profile::StartupOutcome::Forwarded => return Ok(()),
        profile::StartupOutcome::Updating => {
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            if !smoke::enabled() {
                rfd::MessageDialog::new()
                    .set_title("Torto")
                    .set_level(rfd::MessageLevel::Info)
                    .set_description("Torto 正在更新，完成后会自动打开。")
                    .show();
            }
            return Ok(());
        }
        profile::StartupOutcome::Busy(message) => {
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            if !smoke::enabled() {
                rfd::MessageDialog::new()
                    .set_title("Torto")
                    .set_level(rfd::MessageLevel::Warning)
                    .set_description(message)
                    .show();
            }
            return Ok(());
        }
    };
    diagnostics::startup_step("profile_ms");
    #[cfg(all(target_os = "windows", feature = "memory-profiling"))]
    if let Some(path) = env::var_os("TORTO_MEMORY_PROBE_BOOK") {
        credentials::initialize_core()?;
        return reader::probe_memory(PathBuf::from(path).as_path())
            .map_err(|error| io::Error::other(error.to_string()).into());
    }
    #[cfg(windows)]
    if !bypass_update_lock && !smoke::enabled()
        && let Err(error) = startup_watch::install(&launch)
    {
        diagnostics::log("gpu.observer_failed", &[diagnostics::Field::Detail("error", &error.to_string())]);
    }
    diagnostics::startup_step("observer_ms");
    diagnostics::startup::event("credentials.initialize");
    credentials::initialize_core()?;
    diagnostics::startup_step("credentials_ms");
    diagnostics::install_panic_hook();
    diagnostics::startup_step("logging_ms");
    rebook_formats::set_pdf_timing_sink(|book, stage, page, hit, elapsed_ms| {
        let thread = std::thread::current();
        diagnostics::log(
            "pdf.page",
            &[
                diagnostics::Field::Detail("book", book),
                diagnostics::Field::Detail("thread", thread.name().unwrap_or("unnamed")),
                diagnostics::Field::Text("stage", stage),
                diagnostics::Field::Usize("page", page),
                diagnostics::Field::Bool("cache_hit", hit),
                diagnostics::Field::F32("elapsed_ms", elapsed_ms),
            ],
        );
    });
    if let Ok(root) = fonts::store::directory() {
        fonts::configure_pdf_fallback(root);
    }
    diagnostics::startup_step("pdf_fonts_ms");

    diagnostics::startup::event("library.load");
    let library = crate::library::load_default()
        .map_err(|error| -> Box<dyn std::error::Error> { error })?;
    diagnostics::startup_step("library_ms");
    let mut state = DesktopApp::new(library, Arc::default());
    diagnostics::startup_step("app_ms");
    if let LaunchMode::Open(path) = launch {
        state.open_book(&path);
    }
    diagnostics::startup::event("event_loop.create");
    platform::run(state, &profile)
}

enum LaunchMode {
    Shelf,
    Open(PathBuf),
}

fn parse_arguments() -> Result<(LaunchMode, bool), Box<dyn std::error::Error>> {
    let mut arguments = env::args_os();
    let executable = arguments
        .next()
        .and_then(|value| value.into_string().ok())
        .unwrap_or_else(|| "torto".into());
    let Some(mut first) = arguments.next() else {
        return Ok((LaunchMode::Shelf, false));
    };
    let mut bypass_update_lock = false;
    #[cfg(target_os = "windows")]
    if first == "--torto-portable-health" || first == "--torto-portable-rollback" {
        bypass_update_lock = true;
        let path = arguments.next().ok_or("Missing portable update session")?;
        updater::portable::set_health_job(PathBuf::from(path), first == "--torto-portable-rollback").map_err(io::Error::other)?;
        let Some(next) = arguments.next() else { return Ok((LaunchMode::Shelf, bypass_update_lock)); };
        first = next;
    }
    #[cfg(all(target_os = "macos", not(feature = "mac-app-store")))]
    if first == "--torto-update-health" || first == "--torto-update-rollback" {
        bypass_update_lock = true;
        let path = arguments.next().ok_or("Missing update session path")?;
        if first == "--torto-update-health" {
            updater::macos::set_health_job(PathBuf::from(path)).map_err(io::Error::other)?;
        } else {
            updater::macos::set_rollback_job(PathBuf::from(path)).map_err(io::Error::other)?;
        }
        // Normal relaunch opens the shelf. The existing smoke mode can follow
        // the prefix to verify the first-frame handshake in an isolated profile.
        let Some(next) = arguments.next() else { return Ok((LaunchMode::Shelf, bypass_update_lock)); };
        first = next;
    }
    if first == "--smoke-test"
        || first == "--smoke-test-portable"
        || first == "--smoke-test-open-event"
        || first == "--smoke-test-minimize"
    {
        let expects_open_event = first == "--smoke-test-open-event";
        let output = arguments.next().ok_or("missing smoke output directory")?;
        let book = arguments.next().map(PathBuf::from);
        if arguments.next().is_some() {
            return Err(usage(&executable).into());
        }
        smoke::start(
            PathBuf::from(output),
            expects_open_event || book.is_some(),
            first == "--smoke-test-minimize",
            first == "--smoke-test-portable",
        )?;
        return Ok((book.map_or(LaunchMode::Shelf, LaunchMode::Open), bypass_update_lock));
    }
    let launch = LaunchMode::Open(PathBuf::from(first));
    if arguments.next().is_some() {
        return Err(usage(&executable).into());
    }
    Ok((launch, bypass_update_lock))
}

fn usage(executable: &str) -> String {
    format!("usage: {executable} [book]")
}
