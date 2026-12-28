//! Opt-in startup checks using the normal window, event loop and GPU renderer.
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static CHECK: OnceLock<Check> = OnceLock::new();
struct Check {
    output: PathBuf,
    started: Instant,
    expects_book: bool,
    exercise_minimize: bool,
    exercise_resize: bool,
    portable: bool,
    state: Mutex<State>,
}
#[derive(Default)]
struct State {
    ready_at: Option<Instant>,
    last_frame: Option<Instant>,
    frames: u64,
    completed: bool,
    gpu_error: Option<String>,
    minimized_at: Option<Instant>,
    restored: bool,
    resize_step: usize,
    resize_at: Option<Instant>,
    presentation_checks: u64,
}

impl State {
    fn record_frame(&mut self, now: Instant, ready: bool) {
        if !ready
            || self
                .last_frame
                .is_some_and(|last| now.duration_since(last) > Duration::from_secs(2))
        {
            self.ready_at = None;
            self.frames = 0;
            self.completed = false;
        }
        self.last_frame = Some(now);
        if !ready {
            return;
        }
        let ready_at = *self.ready_at.get_or_insert(now);
        self.frames += 1;
        self.completed = self.frames >= 3 && now.duration_since(ready_at) >= Duration::from_secs(5);
    }
}

pub(crate) fn start(
    output: PathBuf,
    expects_book: bool,
    exercise_minimize: bool,
    portable: bool,
) -> Result<(), String> {
    if !output.is_absolute() {
        return Err("smoke output directory must be absolute".into());
    }
    std::fs::create_dir_all(&output).map_err(|e| e.to_string())?;
    // Refuse reused profiles: a fresh install is part of the test contract.
    std::fs::create_dir(output.join("profile")).map_err(|e| e.to_string())?;
    CHECK
        .set(Check {
            output,
            started: Instant::now(),
            expects_book,
            exercise_minimize,
            exercise_resize: std::env::var_os("TORTO_SMOKE_RESIZE").is_some(),
            portable,
            state: Mutex::new(State::default()),
        })
        .map_err(|_| "smoke check already initialized")?;
    std::fs::write(
        CHECK.get().unwrap().output.join("pid.json"),
        serde_json::json!({"pid":std::process::id()}).to_string(),
    )
    .map_err(|e| e.to_string())?;
    stage("startup");
    Ok(())
}

pub(crate) fn expects_book() -> bool {
    CHECK.get().is_some_and(|check| check.expects_book)
}

pub(crate) fn enabled() -> bool {
    CHECK.get().is_some()
}
pub(crate) fn portable() -> bool { CHECK.get().is_some_and(|check| check.portable) }
pub(crate) fn validate_portable_directory(root: &std::path::Path) -> Result<(), String> {
    let Some(check) = CHECK.get().filter(|check| check.portable) else { return Ok(()); };
    // This explicit test mode is restricted to an app/data folder alongside
    // its freshly created report directory. Ordinary smoke tests stay isolated.
    let expected = check.output.parent().ok_or("Missing portable fixture directory")?;
    if std::fs::canonicalize(root).map_err(|e| e.to_string())? != std::fs::canonicalize(expected).map_err(|e| e.to_string())? {
        return Err("Portable smoke report must be beside the fixture app and data directory".into());
    }
    Ok(())
}

/// Exercise the same viewport command as the caption button, then restore the
/// native window without needing a rendered frame while it is minimized.
pub(crate) fn window_tick(
    ctx: &egui::Context,
    window: &winit::window::Window,
) -> Result<(), String> {
    let Some(check) = CHECK.get() else {
        return Ok(());
    };
    if check.exercise_resize {
        let step = {
            let mut state = check.state.lock().unwrap();
            if state.frames >= 2
                && state.resize_step < 14
                && state
                    .resize_at
                    .is_none_or(|at| at.elapsed() >= Duration::from_millis(100))
            {
                let step = state.resize_step;
                state.resize_step += 1;
                state.resize_at = Some(Instant::now());
                Some(step)
            } else {
                None
            }
        };
        if let Some(step) = step {
            stage(&format!("resize-step-{step}"));
            match step {
                8 => window.set_maximized(true),
                9 => window.set_maximized(false),
                10 => ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true)),
                11 => ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false)),
                _ => {
                    let sizes = [
                        (1200, 800),
                        (1250, 820),
                        (1300, 840),
                        (1250, 820),
                        (1100, 760),
                        (1000, 700),
                        (1050, 720),
                        (1200, 800),
                        (1200, 800),
                        (1200, 800),
                        (1200, 800),
                        (1200, 800),
                        (900, 650),
                        (1200, 800),
                    ];
                    let (width, height) = sizes[step];
                    let _ = window.request_inner_size(winit::dpi::LogicalSize::new(width, height));
                }
            }
            window.request_redraw();
        }
    }
    if !check.exercise_minimize {
        return Ok(());
    }
    let action = {
        let mut state = check.state.lock().unwrap();
        if state.minimized_at.is_none() && state.frames >= 2 {
            state.minimized_at = Some(Instant::now());
            state.ready_at = None;
            state.frames = 0;
            state.completed = false;
            Some(true)
        } else if !state.restored
            && state
                .minimized_at
                .is_some_and(|at| at.elapsed() >= Duration::from_secs(1))
        {
            state.restored = true;
            Some(false)
        } else {
            None
        }
    };
    match action {
        Some(true) => {
            stage("minimize-requested");
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            window.request_redraw();
        }
        Some(false) => {
            if window.is_minimized() != Some(true) {
                return Err("smoke window did not minimize".into());
            }
            stage("restore-requested");
            window.set_minimized(false);
            window.request_redraw();
        }
        None => {}
    }
    Ok(())
}

pub(crate) fn project_dirs() -> Option<rebook_app_core::environment::AppPaths> {
    if portable() { return rebook_app_core::environment::paths(); }
    if let Some(check) = CHECK.get() {
        directories::ProjectDirs::from_path(check.output.join("profile")).map(|dirs| rebook_app_core::environment::AppPaths {
            data: dirs.data_local_dir().into(), roaming: dirs.data_dir().into(),
            config: dirs.config_dir().into(), cache: dirs.cache_dir().into(),
        })
    } else {
        rebook_app_core::environment::paths()
    }
}

pub(crate) fn stage(stage: &str) {
    if let Some(check) = CHECK.get() {
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), "TORTO_SMOKE {stage}");
        let _ = std::fs::write(check.output.join("stage.txt"), stage);
    }
}

pub(crate) fn gpu_error(error: String) {
    if let Some(check) = CHECK.get() {
        check.state.lock().unwrap().gpu_error = Some(error);
    }
}

/// Validate the actual native extent and acquired texture at presentation time,
/// including maximize/restore commands issued by egui within a rendered frame.
pub(crate) fn validate_presentation(
    native: [u32; 2],
    surface: [u32; 2],
    texture: [u32; 2],
) -> Result<(), String> {
    let Some(check) = CHECK.get() else {
        return Ok(());
    };
    if native != surface || native != texture {
        return Err(format!(
            "stale window frame: native={native:?}, surface={surface:?}, texture={texture:?}"
        ));
    }
    check.state.lock().unwrap().presentation_checks += 1;
    Ok(())
}

#[cfg(windows)]
pub(crate) fn check_cpu_frame(pixels: &[u32], width: u32, height: u32) -> Result<(), String> {
    let Some(check) = CHECK.get() else { return Ok(()) };
    // After startup, ensure a reported CPU presentation actually contains
    // composited content. A blank frame must never satisfy a smoke check.
    if check.state.lock().unwrap().frames != 2 {
        return Ok(());
    }
    if pixels.first().is_none_or(|first| pixels.iter().all(|pixel| pixel == first)) {
        return Err("empty software frame".into());
    }
    if std::env::var_os("TORTO_SMOKE_CPU_CAPTURE").is_some() {
        let rgba: Vec<u8> = pixels.iter().flat_map(|pixel| {
            let [b, g, r, _] = pixel.to_le_bytes();
            [r, g, b, 255]
        }).collect();
        use image::ImageEncoder as _;
        let file = std::fs::File::create(check.output.join("cpu.png")).map_err(|e| e.to_string())?;
        image::codecs::png::PngEncoder::new(std::io::BufWriter::new(file))
            .write_image(&rgba, width, height, image::ExtendedColorType::Rgba8)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) fn presented(reader_ready: bool, error: Option<&str>) -> Result<(), String> {
    let Some(check) = CHECK.get() else {
        return Ok(());
    };
    let mut state = check.state.lock().unwrap();
    if let Some(error) = error.or(state.gpu_error.as_deref()) {
        return Err(error.into());
    }
    let now = Instant::now();
    let ready = !check.expects_book || reader_ready;
    if ready && state.ready_at.is_none() {
        stage("content-presented");
    }
    state.record_frame(now, ready);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_requires_ready_content_and_sustained_frames() {
        let start = Instant::now();
        let mut state = State::default();
        state.record_frame(start, false);
        state.record_frame(start + Duration::from_secs(8), false);
        assert!(!state.completed);
        state.record_frame(start + Duration::from_secs(9), true);
        state.record_frame(start + Duration::from_secs(10), true);
        assert!(!state.completed);
        for tick in 0..=50 {
            state.record_frame(
                start + Duration::from_secs(10) + Duration::from_millis(tick * 100),
                true,
            );
        }
        assert!(state.completed);
        state.record_frame(start + Duration::from_secs(20), true);
        assert!(
            !state.completed,
            "a long event-loop stall resets the observation window"
        );
        state.record_frame(start + Duration::from_secs(21), false);
        assert!(!state.completed);
        assert_eq!(state.frames, 0);
    }

    #[test]
    fn smoke_profile_paths_stay_inside_explicit_directory() {
        let root = std::env::temp_dir().join("torto-smoke-path-test");
        let dirs = directories::ProjectDirs::from_path(root.clone()).unwrap();
        for path in [
            dirs.config_dir(),
            dirs.data_dir(),
            dirs.data_local_dir(),
            dirs.cache_dir(),
        ] {
            assert!(
                path.starts_with(&root),
                "{} escaped {}",
                path.display(),
                root.display()
            );
        }
    }

    #[test]
    fn generated_publications_parse_and_layout() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let temp = std::env::temp_dir().join(format!("torto-fixture-{}", uuid::Uuid::new_v4()));
        let status = std::process::Command::new("node")
            .arg(root.join("scripts/smoke/fixtures.mjs"))
            .arg(&temp)
            .status()
            .unwrap();
        assert!(status.success());
        for name in ["startup.epub", "startup.pdf"] {
            let book = rebook_formats::open_file(temp.join(name)).unwrap();
            let source = book.source();
            let section = source.parse_section(0).unwrap();
            let layout = rebook_layout::LayoutEngine::new()
                .layout_section(
                    source.as_ref(),
                    &section,
                    rebook_layout::LayoutViewport::new(800, 700).unwrap(),
                    &rebook_layout::ReaderStyle::default(),
                )
                .unwrap();
            assert!(!layout.pages.is_empty());
            assert!(layout.pages.iter().any(|page| !page.items.is_empty()));
        }
        std::fs::remove_dir_all(temp).unwrap();
    }
}

pub(crate) fn should_exit() -> Result<bool, String> {
    let Some(check) = CHECK.get() else {
        return Ok(false);
    };
    let state = check.state.lock().unwrap();
    if let Some(error) = &state.gpu_error {
        return Err(error.clone());
    }
    if check.started.elapsed() > Duration::from_secs(60) {
        return Err("startup check timed out".into());
    }
    Ok(state.completed)
}

// Called after the event loop has returned; an early clean exit is still failure.
pub(crate) fn finish(error: Option<&str>) -> Result<(), String> {
    let Some(check) = CHECK.get() else {
        return Ok(());
    };
    let state = check.state.lock().unwrap();
    let error = error
        .or(state.gpu_error.as_deref())
        .or_else(|| {
            (check.exercise_minimize && !state.restored)
                .then_some("minimize/restore check did not complete")
        })
        .or_else(|| {
            (check.exercise_resize && state.resize_step != 14)
                .then_some("resize/maximize/restore check did not complete")
        })
        .or_else(|| (!state.completed).then_some("exited before startup check completed"));
    let report = serde_json::json!({
        "success": error.is_none(), "error": error, "pid": std::process::id(),
        "arch": std::env::consts::ARCH, "os": std::env::consts::OS,
        "book": check.expects_book, "frames": state.frames,
        "minimize_check": check.exercise_minimize, "minimize_restored": state.restored,
        "resize_check": check.exercise_resize, "resize_steps": state.resize_step,
        "presentation_checks": state.presentation_checks,
        "portable_profile": crate::profile::is_portable(),
        "data_directory": check.portable.then(rebook_app_core::environment::paths).flatten().map(|paths| paths.data),
        "elapsed_ms": check.started.elapsed().as_millis(),
    });
    std::fs::write(
        check.output.join("result.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    error.map_or(Ok(()), |error| Err(error.into()))
}
