//! Single-instance arbitration, update-lock detection, and local IPC forwarding
//! scoped to a library data directory (#226).

use std::collections::{HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(any(target_os = "windows", target_os = "macos"))]
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use winit::event_loop::EventLoopProxy;

use crate::platform::UserEvent;

pub(crate) const INSTANCE_LOCK: &str = ".instance.lock";
pub(crate) const UPDATE_LOCK: &str = ".update.lock";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum InstanceRequest {
    Activate { request_id: String },
    OpenBook { path: PathBuf, request_id: String },
}

impl InstanceRequest {
    pub(crate) fn activate() -> Self {
        Self::Activate {
            request_id: uuid::Uuid::new_v4().to_string(),
        }
    }

    pub(crate) fn open_book(path: &Path) -> Self {
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        };
        Self::OpenBook {
            path: resolved,
            request_id: uuid::Uuid::new_v4().to_string(),
        }
    }

    fn request_id(&self) -> &str {
        match self {
            Self::Activate { request_id } | Self::OpenBook { request_id, .. } => request_id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct InstanceAck {
    pub(crate) ok: bool,
    pub(crate) pid: u32,
}

/// Attempts to acquire a shared OS byte-range lock on `data/.update.lock`.
/// Returns `Some(File)` if no update is in progress (caller should keep the
/// guard alive until `.instance.lock` is acquired so an update cannot race in
/// between). Returns `None` if an update helper currently holds the exclusive
/// update lock.
pub(crate) fn try_acquire_shared_update_lock(data: &Path) -> Option<File> {
    let lock_path = data.join(UPDATE_LOCK);
    let file = match OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
    {
        Ok(file) => file,
        Err(err) => {
            // Windows ERROR_SHARING_VIOLATION (32) indicates an exclusive
            // opener (e.g. legacy update helper) is holding the file.
            #[cfg(target_os = "windows")]
            if err.raw_os_error() == Some(32) {
                return None;
            }
            let _ = err;
            return None;
        }
    };
    match file.try_lock_shared() {
        Ok(()) => Some(file),
        Err(std::fs::TryLockError::WouldBlock) => None,
        Err(std::fs::TryLockError::Error(_)) => None,
    }
}

/// Checks whether an update helper currently holds `.update.lock`.
pub(crate) fn is_update_in_progress(data: &Path) -> bool {
    if !data.join(UPDATE_LOCK).exists() {
        return false;
    }
    try_acquire_shared_update_lock(data).is_none()
}

fn data_dir_hash(data: &Path) -> String {
    #[cfg(target_os = "windows")]
    let identity = rebook_windows_window_background::instance::directory_identity_key(data)
        .unwrap_or_else(|| canonical_fallback_key(data));
    #[cfg(not(target_os = "windows"))]
    let identity = canonical_fallback_key(data);

    let digest = Sha256::digest(identity.as_bytes());
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// Computes a deterministic local IPC pipe name for a library data directory.
/// On Windows, uses volume serial + file index so junctions, 8.3 short paths,
/// and drive aliases resolve to the same instance key.
pub(crate) fn pipe_name_for_data_dir(data: &Path) -> String {
    format!(r"\\.\pipe\torto-instance-{}", data_dir_hash(data))
}

#[cfg(target_os = "macos")]
pub(crate) fn unix_socket_path_for_data_dir(data: &Path) -> PathBuf {
    // Use a fixed short path in `/tmp` scoped to the effective user so it never
    // depends on per-process `TMPDIR` or exceeds `SUN_LEN` (104 bytes).
    let uid = std::fs::metadata(data)
        .map(|m| std::os::unix::fs::MetadataExt::uid(&m))
        .unwrap_or(0);
    let hash = data_dir_hash(data);
    let short = &hash[..16.min(hash.len())];
    PathBuf::from(format!("/tmp/torto-ipc-{uid}-{short}.sock"))
}

fn canonical_fallback_key(data: &Path) -> String {
    let path = fs::canonicalize(data).unwrap_or_else(|_| data.to_path_buf());
    #[cfg(target_os = "windows")]
    {
        path.to_string_lossy().to_ascii_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        path.to_string_lossy().into_owned()
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) enum ForwardOutcome {
    Forwarded,
    NotListening,
    Failed(std::io::Error),
}

#[cfg(target_os = "windows")]
pub(crate) fn try_forward_request(
    data: &Path,
    request: &InstanceRequest,
    timeout: Duration,
) -> ForwardOutcome {
    let pipe_name = pipe_name_for_data_dir(data);
    let Ok(payload) = serde_json::to_vec(request) else {
        return ForwardOutcome::Failed(std::io::Error::other("Failed to serialize IPC request"));
    };
    match rebook_windows_window_background::instance::send_pipe_request(
        &pipe_name, &payload, timeout,
    ) {
        Ok(reply) => match serde_json::from_slice::<InstanceAck>(&reply) {
            Ok(ack) if ack.ok => ForwardOutcome::Forwarded,
            Ok(_) => ForwardOutcome::Failed(std::io::Error::other("Instance rejected IPC request")),
            Err(err) => ForwardOutcome::Failed(std::io::Error::other(err.to_string())),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => ForwardOutcome::NotListening,
        Err(err) => ForwardOutcome::Failed(err),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn try_forward_request(
    data: &Path,
    request: &InstanceRequest,
    timeout: Duration,
) -> ForwardOutcome {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    let socket_path = unix_socket_path_for_data_dir(data);
    let Ok(payload) = serde_json::to_vec(request) else {
        return ForwardOutcome::Failed(std::io::Error::other("Failed to serialize IPC request"));
    };
    let mut stream = match UnixStream::connect(&socket_path) {
        Ok(stream) => stream,
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return ForwardOutcome::NotListening;
        }
        Err(err) => return ForwardOutcome::Failed(err),
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let len = (payload.len() as u32).to_le_bytes();
    if let Err(err) = stream.write_all(&len).and_then(|_| stream.write_all(&payload)) {
        return ForwardOutcome::Failed(err);
    }
    let mut reply_len = [0u8; 4];
    if let Err(err) = stream.read_exact(&mut reply_len) {
        return ForwardOutcome::Failed(err);
    }
    let n = u32::from_le_bytes(reply_len) as usize;
    if n > 64 * 1024 {
        return ForwardOutcome::Failed(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "IPC reply too large",
        ));
    }
    let mut reply = vec![0u8; n];
    if let Err(err) = stream.read_exact(&mut reply) {
        return ForwardOutcome::Failed(err);
    }
    match serde_json::from_slice::<InstanceAck>(&reply) {
        Ok(ack) if ack.ok => ForwardOutcome::Forwarded,
        Ok(_) => ForwardOutcome::Failed(std::io::Error::other("Instance rejected IPC request")),
        Err(err) => ForwardOutcome::Failed(std::io::Error::other(err.to_string())),
    }
}

struct InboxState {
    accepting: bool,
    pending: VecDeque<InstanceRequest>,
    seen_ids: HashSet<String>,
    proxy: Option<EventLoopProxy<UserEvent>>,
}

struct ServerInbox {
    state: Mutex<InboxState>,
}

impl ServerInbox {
    fn new() -> Self {
        Self {
            state: Mutex::new(InboxState {
                accepting: true,
                pending: VecDeque::new(),
                seen_ids: HashSet::new(),
                proxy: None,
            }),
        }
    }

    fn push(&self, request: InstanceRequest) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if !state.accepting {
            return false;
        }
        if state.seen_ids.contains(request.request_id()) {
            return true;
        }
        let delivered = if let Some(proxy) = &state.proxy {
            dispatch_to_proxy(proxy, request.clone())
        } else {
            state.pending.push_back(request.clone());
            true
        };
        if delivered {
            if state.seen_ids.len() > 512 {
                state.seen_ids.clear();
            }
            state.seen_ids.insert(request.request_id().to_owned());
        }
        delivered
    }

    fn attach(&self, proxy: EventLoopProxy<UserEvent>) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        while let Some(request) = state.pending.pop_front() {
            let _ = dispatch_to_proxy(&proxy, request);
        }
        state.proxy = Some(proxy);
    }

    fn stop_accepting(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.accepting = false;
        }
    }
}

fn dispatch_to_proxy(proxy: &EventLoopProxy<UserEvent>, request: InstanceRequest) -> bool {
    let event = match request {
        InstanceRequest::Activate { .. } => UserEvent::ActivateInstance,
        InstanceRequest::OpenBook { path, .. } => UserEvent::OpenBook(path),
    };
    proxy.send_event(event).is_ok()
}

pub(crate) struct InstanceServer {
    #[cfg(target_os = "windows")]
    pipe_name: String,
    #[cfg(target_os = "macos")]
    socket_path: PathBuf,
    stop: Arc<AtomicBool>,
    inbox: Arc<ServerInbox>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl InstanceServer {
    pub(crate) fn start(data: &Path) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let inbox = Arc::new(ServerInbox::new());
        #[cfg(target_os = "windows")]
        let pipe_name = pipe_name_for_data_dir(data);
        #[cfg(target_os = "windows")]
        let thread = {
            let pipe_name = pipe_name.clone();
            let stop = Arc::clone(&stop);
            let inbox = Arc::clone(&inbox);
            std::thread::Builder::new()
                .name("torto-instance-ipc".into())
                .spawn(move || {
                    rebook_windows_window_background::instance::serve_pipe(
                        &pipe_name,
                        stop,
                        move |bytes| {
                            let ok = serde_json::from_slice::<InstanceRequest>(bytes)
                                .map(|req| inbox.push(req))
                                .unwrap_or(false);
                            let ack = InstanceAck {
                                ok,
                                pid: std::process::id(),
                            };
                            serde_json::to_vec(&ack).unwrap_or_default()
                        },
                    );
                })
                .ok()
        };
        #[cfg(target_os = "macos")]
        let socket_path = unix_socket_path_for_data_dir(data);
        #[cfg(target_os = "macos")]
        let thread = {
            let socket_path = socket_path.clone();
            let stop = Arc::clone(&stop);
            let inbox = Arc::clone(&inbox);
            std::thread::Builder::new()
                .name("torto-instance-ipc".into())
                .spawn(move || serve_unix_socket(&socket_path, stop, inbox))
                .ok()
        };
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let thread = {
            let _ = data;
            None
        };
        Self {
            #[cfg(target_os = "windows")]
            pipe_name,
            #[cfg(target_os = "macos")]
            socket_path,
            stop,
            inbox,
            thread,
        }
    }

    pub(crate) fn attach_proxy(&self, proxy: EventLoopProxy<UserEvent>) {
        self.inbox.attach(proxy);
    }

    pub(crate) fn stop_accepting(&self) {
        self.inbox.stop_accepting();
    }
}

#[cfg(target_os = "macos")]
fn serve_unix_socket(socket_path: &Path, stop: Arc<AtomicBool>, inbox: Arc<ServerInbox>) {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    let _ = fs::remove_file(socket_path);
    let Ok(listener) = UnixListener::bind(socket_path) else {
        return;
    };
    let _ = listener.set_nonblocking(true);
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                let mut len_buf = [0u8; 4];
                if stream.read_exact(&mut len_buf).is_ok() {
                    let len = u32::from_le_bytes(len_buf) as usize;
                    if len <= 64 * 1024 {
                        let mut buf = vec![0u8; len];
                        if stream.read_exact(&mut buf).is_ok() {
                            let ok = serde_json::from_slice::<InstanceRequest>(&buf)
                                .map(|req| inbox.push(req))
                                .unwrap_or(false);
                            let ack = InstanceAck {
                                ok,
                                pid: std::process::id(),
                            };
                            if let Ok(reply) = serde_json::to_vec(&ack) {
                                let rlen = (reply.len() as u32).to_le_bytes();
                                let _ = stream.write_all(&rlen);
                                let _ = stream.write_all(&reply);
                            }
                        }
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    let _ = fs::remove_file(socket_path);
}

impl Drop for InstanceServer {
    fn drop(&mut self) {
        self.inbox.stop_accepting();
        self.stop.store(true, Ordering::Release);
        #[cfg(target_os = "windows")]
        rebook_windows_window_background::instance::wake_pipe_for_shutdown(&self.pipe_name);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        #[cfg(target_os = "macos")]
        let _ = fs::remove_file(&self.socket_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_book_request_resolves_relative_paths_and_roundtrips_json() {
        let req = InstanceRequest::open_book(Path::new("sample.epub"));
        let InstanceRequest::OpenBook { path, request_id } = &req else {
            panic!("expected OpenBook");
        };
        assert!(path.is_absolute());
        assert!(!request_id.is_empty());
        let bytes = serde_json::to_vec(&req).unwrap();
        let decoded: InstanceRequest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(decoded, req);
    }

    #[test]
    fn update_lock_detection_reports_true_while_exclusively_locked() {
        let dir = std::env::temp_dir().join(format!("torto-update-lock-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        assert!(!is_update_in_progress(&dir));
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join(UPDATE_LOCK))
            .unwrap();
        lock.try_lock().unwrap();
        assert!(is_update_in_progress(&dir));
        assert!(try_acquire_shared_update_lock(&dir).is_none());
        drop(lock);
        assert!(!is_update_in_progress(&dir));
        assert!(try_acquire_shared_update_lock(&dir).is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pipe_name_is_deterministic_for_same_directory() {
        let dir = std::env::temp_dir().join(format!("torto-pipe-id-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let a = pipe_name_for_data_dir(&dir);
        let b = pipe_name_for_data_dir(&dir);
        assert_eq!(a, b);
        assert!(a.starts_with(r"\\.\pipe\torto-instance-"));
        let _ = fs::remove_dir_all(&dir);
    }
}
