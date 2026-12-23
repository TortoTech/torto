//! Single-instance arbitration, update-lock detection, and local IPC forwarding
//! scoped to a library data directory (#226).

use std::collections::{HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use winit::event_loop::EventLoopProxy;

use crate::platform::UserEvent;

pub(crate) use rebook_app_core::environment::{INSTANCE_LOCK, UPDATE_LOCK};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum InstanceRequest {
    Activate {
        request_id: String,
    },
    OpenBook {
        #[cfg_attr(target_os = "linux", serde(with = "linux_path"))]
        path: PathBuf,
        request_id: String,
    },
}

// Linux file names need not be UTF-8. Preserve the exact bytes from args_os.
#[cfg(target_os = "linux")]
mod linux_path {
    use super::*;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    pub(super) fn serialize<S: serde::Serializer>(path: &Path, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(path.as_os_str().as_bytes())
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<PathBuf, D::Error> {
        Vec::<u8>::deserialize(d).map(|bytes| std::ffi::OsString::from_vec(bytes).into())
    }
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
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    let identity = canonical_fallback_key(data);
    #[cfg(target_os = "linux")]
    let identity = fs::canonicalize(data)
        .unwrap_or_else(|_| data.to_owned())
        .into_os_string();
    #[cfg(target_os = "linux")]
    use std::os::unix::ffi::OsStrExt;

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
pub(crate) fn unix_socket_path_for_data_dir(data: &Path) -> std::io::Result<PathBuf> {
    // Use a fixed short path in `/tmp` scoped to the effective user so it never
    // depends on per-process `TMPDIR` or exceeds `SUN_LEN` (104 bytes).
    let uid = std::fs::metadata(data)
        .map(|m| std::os::unix::fs::MetadataExt::uid(&m))
        .unwrap_or(0);
    let hash = data_dir_hash(data);
    let short = &hash[..16.min(hash.len())];
    Ok(PathBuf::from(format!("/tmp/torto-ipc-{uid}-{short}.sock")))
}

#[cfg(target_os = "linux")]
fn unix_socket_path_for_data_dir(data: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let uid = rustix::process::geteuid().as_raw();
    let private = |dir: &Path| {
        dir.symlink_metadata()
            .is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0)
    };
    let name = format!("{}.sock", data_dir_hash(data));
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute() && private(root))
        .map(|root| root.join("torto"))
        .filter(|dir| dir.join(&name).as_os_str().len() < 108)
        .unwrap_or_else(|| PathBuf::from(format!("/tmp/torto-ipc-{uid}")));
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    if !private(&dir) {
        return Err(std::io::Error::other(
            "Torto IPC directory must be private and owned by the current user",
        ));
    }
    Ok(dir.join(name))
}

#[cfg(not(target_os = "linux"))]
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

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn try_forward_request(
    data: &Path,
    request: &InstanceRequest,
    timeout: Duration,
) -> ForwardOutcome {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    let socket_path = match unix_socket_path_for_data_dir(data) {
        Ok(path) => path,
        Err(e) => return ForwardOutcome::Failed(e),
    };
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
    if let Err(err) = stream
        .write_all(&len)
        .and_then(|_| stream.write_all(&payload))
    {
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
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    socket_path: PathBuf,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    wakeup: std::os::unix::net::UnixStream,
    stop: Arc<AtomicBool>,
    inbox: Arc<ServerInbox>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl InstanceServer {
    pub(crate) fn start(data: &Path) -> std::io::Result<Self> {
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
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let socket_path = unix_socket_path_for_data_dir(data)?;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let (wakeup, shutdown) = std::os::unix::net::UnixStream::pair()?;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let thread = {
            use std::os::unix::fs::FileTypeExt;
            // Only the holder of the library lock may remove a stale socket.
            if socket_path
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_socket())
            {
                fs::remove_file(&socket_path)?;
            }
            let listener = std::os::unix::net::UnixListener::bind(&socket_path)?;
            listener.set_nonblocking(true)?;
            let stop = Arc::clone(&stop);
            let inbox = Arc::clone(&inbox);
            Some(
                std::thread::Builder::new()
                    .name("torto-instance-ipc".into())
                    .spawn(move || serve_unix_socket(listener, shutdown, stop, inbox))?,
            )
        };
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        let thread = {
            let _ = data;
            None
        };
        Ok(Self {
            #[cfg(target_os = "windows")]
            pipe_name,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            socket_path,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            wakeup,
            stop,
            inbox,
            thread,
        })
    }

    pub(crate) fn attach_proxy(&self, proxy: EventLoopProxy<UserEvent>) {
        self.inbox.attach(proxy);
    }

    pub(crate) fn stop_accepting(&self) {
        self.inbox.stop_accepting();
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn serve_unix_socket(
    listener: std::os::unix::net::UnixListener,
    shutdown: std::os::unix::net::UnixStream,
    stop: Arc<AtomicBool>,
    inbox: Arc<ServerInbox>,
) {
    use rustix::event::{PollFd, PollFlags, poll};
    use std::io::{Read, Write};
    // A private wakeup fd works even if the session's runtime directory
    // disappears at logout. No timer, and no blocking connect during shutdown.
    let mut fds = [
        PollFd::new(&listener, PollFlags::IN),
        PollFd::new(&shutdown, PollFlags::IN),
    ];
    while !stop.load(Ordering::Acquire) {
        match poll(&mut fds, None) {
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => break,
            Ok(_) if !fds[1].revents().is_empty() => break,
            Ok(_) => {}
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                if stop.load(Ordering::Acquire) {
                    break;
                }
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
            Err(_) => {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

impl Drop for InstanceServer {
    fn drop(&mut self) {
        self.inbox.stop_accepting();
        self.stop.store(true, Ordering::Release);
        #[cfg(target_os = "windows")]
        rebook_windows_window_background::instance::wake_pipe_for_shutdown(&self.pipe_name);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let _ = self.wakeup.shutdown(std::net::Shutdown::Both);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            use std::os::unix::fs::FileTypeExt;
            if self
                .socket_path
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_socket())
            {
                let _ = fs::remove_file(&self.socket_path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_private_socket_recovers_and_forwards_exact_paths_once() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        let dir = std::env::temp_dir().join(format!("torto-ipc-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = unix_socket_path_for_data_dir(&dir).unwrap();
        assert_eq!(
            path.parent().unwrap().metadata().unwrap().mode() & 0o777,
            0o700
        );
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        let server = InstanceServer::start(&dir).unwrap();
        let file = dir.join(std::ffi::OsStr::from_bytes(b"test \xff.epub"));
        let request = InstanceRequest::open_book(&file);
        for _ in 0..2 {
            assert!(matches!(
                try_forward_request(&dir, &request, Duration::from_secs(1)),
                ForwardOutcome::Forwarded
            ));
        }
        assert_eq!(server.inbox.state.lock().unwrap().pending, [request]);
        drop(server);
        assert!(!path.exists());
        let server = InstanceServer::start(&dir).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"keep").unwrap();
        drop(server);
        assert!(InstanceServer::start(&dir).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        fs::remove_file(path).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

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
