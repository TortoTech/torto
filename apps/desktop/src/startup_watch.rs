//! A native access violation terminates the process without returning a Rust error.
//! The observer has no profile, updater, single-instance lock, window or GPU.
use crate::platform::gpu_startup::{Backend, Stage};
use std::io::{BufRead, Read};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const ACCESS_VIOLATION: u32 = 0xC000_0005;
#[cfg(windows)]
const STARTUP_LIMIT: Duration = Duration::from_secs(60);
const AFTER_PRESENT_MS: u32 = 3000;

#[derive(Debug, Default)]
struct Progress {
    last: Option<Stage>,
    adapter: String,
}

impl Progress {
    fn update(&mut self, stage: Stage, detail: String) {
        if stage == Stage::Adapter {
            self.adapter.clear();
        } else if stage == Stage::Selected {
            self.adapter = detail;
        }
        self.last = Some(stage);
    }

    fn retry_allowed(&self, backend: Backend) -> bool {
        self.last.is_some()
            && backend != Backend::Dx12
            && !self.adapter.starts_with("backend=Dx12 ")
    }

    fn describe(&self) -> String {
        let stage = self.last.map_or("启动准备", Stage::event);
        format!(
            "Torto {} · Windows {}\n访问冲突 0x{ACCESS_VIOLATION:08X}\n最后记录的阶段：{stage}\n{}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::ARCH,
            self.adapter
        )
    }
}

// A private, single-use pipe carries a process reference followed by a bounded
// number of milestones. No environment dump, file paths or book data in reports.
#[derive(serde::Serialize, serde::Deserialize)]
enum Message {
    Parent { handle: usize, pid: u32 },
    Stage(Stage, String),
    Handled,
}

fn read_messages(input: impl Read, send: mpsc::Sender<Message>) {
    for line in std::io::BufReader::new(input.take(4096)).lines().take(16) {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str(&line) else {
            break;
        };
        if send.send(message).is_err() {
            break;
        }
    }
}

fn observe(
    rx: &mpsc::Receiver<Message>,
    limit: Duration,
    exit_code: impl FnOnce(usize, u32, u32) -> Option<u32>,
) -> Option<Progress> {
    let deadline = Instant::now() + limit;
    let next = || rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    let Message::Parent { handle, pid } = next().ok()? else {
        return None;
    };
    let mut progress = Progress::default();
    loop {
        match next() {
            Ok(Message::Stage(stage, detail)) => {
                progress.update(stage, detail);
                if stage == Stage::FirstPresent {
                    break;
                }
            }
            // A crash closes the pipe. Check the actual process status, since
            // ordinary window closure and shutdown can also produce EOF.
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            _ => return None,
        }
    }
    (exit_code(handle, pid, AFTER_PRESENT_MS) == Some(ACCESS_VIOLATION)).then_some(progress)
}

#[cfg(windows)]
pub(crate) use windows::{dispatch, handled, install, record};

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::LaunchMode;
    use rebook_windows_window_background::startup::{self, CrashAction};
    use std::{
        cell::RefCell,
        io::{self, Write},
        path::{Path, PathBuf},
        process::{ChildStdin, Command, Stdio},
    };

    const OBSERVER: &str = "--torto-startup-observer";
    thread_local! {
        // winit initializes the GPU and presents on the main thread. Release
        // the write end immediately after the last startup milestone.
        static PIPE: RefCell<Option<ChildStdin>> = const { RefCell::new(None) };
    }

    fn write(pipe: &mut ChildStdin, message: &Message) -> io::Result<()> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        pipe.write_all(&line)
    }

    pub(crate) fn install(launch: &LaunchMode) -> io::Result<()> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg(OBSERVER)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let LaunchMode::Open(path) = launch {
            command.arg(std::path::absolute(path)?);
        }
        attach(command.spawn()?)
    }

    pub(super) fn attach(mut child: std::process::Child) -> io::Result<()> {
        let handle = startup::duplicate_for_observer(&child)?;
        let mut pipe = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing observer pipe"))?;
        write(
            &mut pipe,
            &Message::Parent {
                handle,
                pid: std::process::id(),
            },
        )?;
        PIPE.set(Some(pipe));
        Ok(())
    }

    pub(crate) fn record(stage: Stage, detail: &str) {
        PIPE.with_borrow_mut(|slot| {
            let Some(pipe) = slot else { return };
            // Two attempts at most. Keep the entire stream below the anonymous
            // pipe buffer even if the observer hasn't started reading yet.
            let text = if stage == Stage::Selected {
                detail
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(200)
                    .collect()
            } else {
                String::new()
            };
            if write(pipe, &Message::Stage(stage, text)).is_err() || stage == Stage::FirstPresent {
                *slot = None;
            }
        });
    }

    pub(crate) fn handled() {
        if let Some(mut pipe) = PIPE.take() {
            let _ = write(&mut pipe, &Message::Handled);
        }
    }

    pub(crate) fn dispatch() -> bool {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() != Some(std::ffi::OsStr::new(OBSERVER)) {
            return false;
        }
        let book = args.next().map(PathBuf::from);
        if args.next().is_some() || book.as_ref().is_some_and(|path| !path.is_absolute()) {
            return true;
        }
        let (tx, rx) = mpsc::channel();
        // A silent or missing pipe must never keep an orphaned helper alive.
        let _ = std::thread::Builder::new()
            .name("startup-pipe".into())
            .spawn(move || read_messages(io::stdin(), tx));
        if let Some(progress) = observe(&rx, STARTUP_LIMIT, startup::observed_exit_code) {
            show(&progress, book.as_deref());
        }
        true
    }

    fn notice(text: &str) {
        rfd::MessageDialog::new()
            .set_title("Torto")
            .set_description(text)
            .show();
    }

    fn show(progress: &Progress, book: Option<&Path>) {
        let report = progress.describe();
        let mut retry = Backend::configured().is_ok_and(|backend| progress.retry_allowed(backend));
        let mut description = report.clone();
        if retry {
            description.push_str("\n\n可能与显卡驱动有关。可尝试使用 DX12 启动一次。");
        }
        loop {
            match startup::crash_dialog(&description, retry) {
                Ok(CrashAction::Retry) if retry => {
                    retry = false;
                    let result = std::env::current_exe().and_then(|exe| {
                        let mut command = Command::new(exe);
                        command
                            .env("TORTO_GPU_BACKEND", "dx12")
                            .stdin(Stdio::null());
                        if let Some(path) = book {
                            command.arg(path);
                        }
                        command.spawn()
                    });
                    match result {
                        Ok(_) => break,
                        Err(err) => description = format!("{report}\n无法重试：{err}"),
                    }
                }
                Ok(CrashAction::Copy) => {
                    match arboard::Clipboard::new().and_then(|mut c| c.set_text(report.clone())) {
                        Ok(()) => notice("诊断信息已复制。"),
                        Err(err) => notice(&format!("复制失败：{err}")),
                    }
                }
                Ok(CrashAction::Report) => {
                    let confirm = rfd::MessageDialog::new()
                        .set_title("Torto")
                        .set_description(format!(
                            "将以下诊断信息提交到公开的 GitHub Issue？\n\n{report}"
                        ))
                        .set_buttons(rfd::MessageButtons::YesNo)
                        .show();
                    if confirm == rfd::MessageDialogResult::Yes {
                        match crate::feedback::submit_startup_error(&report) {
                            Ok(url) => {
                                notice(&format!("问题已上报：{url}"));
                                break;
                            }
                            Err(error) => notice(&format!("上报失败：{error}")),
                        }
                    }
                }
                Err(_) => {
                    notice(&description);
                    break;
                }
                _ => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simulate(events: Vec<Message>, code: Option<u32>) -> Option<Progress> {
        let header = Message::Parent {
            handle: 84,
            pid: 105,
        };
        let mut bytes = vec![];
        for event in std::iter::once(header).chain(events) {
            serde_json::to_writer(&mut bytes, &event).unwrap();
            bytes.push(b'\n');
        }
        let (tx, rx) = mpsc::channel();
        read_messages(bytes.as_slice(), tx);
        observe(&rx, Duration::from_secs(1), |handle, pid, timeout| {
            assert_eq!((handle, pid, timeout), (84, 105, 3000));
            code
        })
    }

    #[test]
    fn device_crash_preserves_adapter_but_does_not_send_book_or_launch_details() {
        let progress = simulate(
            vec![
                Message::Stage(Stage::Instance, "private-book.epub".into()),
                Message::Stage(Stage::Selected, "backend=Vulkan adapter=Intel".into()),
                Message::Stage(Stage::Device, String::new()),
            ],
            Some(ACCESS_VIOLATION),
        )
        .unwrap();
        let report = progress.describe();
        assert!(report.contains("0xC0000005") && report.contains("gpu.device"));
        assert!(report.contains("Intel") && !report.contains("private-book"));
        assert!(progress.retry_allowed(Backend::Auto));
        assert!(!progress.retry_allowed(Backend::Dx12));
    }

    #[test]
    fn fallback_clears_stale_device_and_post_present_grace_covers_delayed_faults() {
        let progress = simulate(
            vec![
                Message::Stage(Stage::Selected, "backend=Vulkan adapter=old".into()),
                Message::Stage(Stage::Adapter, String::new()),
                Message::Stage(Stage::Selected, "backend=Dx12 adapter=new".into()),
                Message::Stage(Stage::FirstPresent, String::new()),
            ],
            Some(ACCESS_VIOLATION),
        )
        .unwrap();
        assert_eq!(progress.last, Some(Stage::FirstPresent));
        assert!(!progress.describe().contains("old"));
        assert!(!progress.retry_allowed(Backend::Auto));
        assert!(
            !simulate(vec![], Some(ACCESS_VIOLATION))
                .unwrap()
                .retry_allowed(Backend::Auto)
        );
    }

    #[test]
    fn timeout_normal_exit_and_handled_errors_never_prompt() {
        for code in [None, Some(0), Some(1), Some(0xC000013A)] {
            assert!(simulate(vec![], code).is_none());
        }
        assert!(simulate(vec![Message::Handled], Some(ACCESS_VIOLATION)).is_none());
        let (tx, rx) = mpsc::channel();
        tx.send(Message::Parent { handle: 1, pid: 2 }).unwrap();
        assert!(
            observe(&rx, Duration::ZERO, |_, _, _| panic!(
                "must not wait on a slow startup"
            ))
            .is_none()
        );
    }

    // A fresh test process plays the parent so it can exit with the real
    // Windows status without injecting any crash path into the product.
    #[cfg(windows)]
    #[test]
    fn observer_process_roundtrip() {
        use std::process::{Command, Stdio};
        const ROLE: &str = "TORTO_TEST_OBSERVER_ROLE";
        let fixture = |role: &str| {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "startup_watch::tests::observer_process_roundtrip",
                    "--nocapture",
                ])
                .env(ROLE, role);
            command
        };
        match std::env::var(ROLE).as_deref() {
            Ok("parent") => {
                windows::attach(fixture("observer").stdin(Stdio::piped()).spawn().unwrap())
                    .unwrap();
                record(Stage::Device, "");
                std::process::exit(ACCESS_VIOLATION as i32);
            }
            Ok("observer") => {
                let (tx, rx) = mpsc::channel();
                std::thread::spawn(move || read_messages(std::io::stdin(), tx));
                let progress = observe(
                    &rx,
                    Duration::from_secs(10),
                    rebook_windows_window_background::startup::observed_exit_code,
                )
                .unwrap();
                assert_eq!(progress.last, Some(Stage::Device));
                println!("observer-confirmed-device-exit");
            }
            _ => {
                let output = fixture("parent").output().unwrap();
                assert_eq!(output.status.code(), Some(ACCESS_VIOLATION as i32));
                assert!(
                    String::from_utf8_lossy(&output.stdout)
                        .contains("observer-confirmed-device-exit"),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
    }
}
