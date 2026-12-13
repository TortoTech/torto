//! macOS installation requests and startup confirmation.
use super::*;
use rebook_macos_updater::{
    HELPER, Job, copy_helper, output, private_write, read_job, state, validate_target,
};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
static HEALTH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
static ROLLBACK: std::sync::OnceLock<()> = std::sync::OnceLock::new();
static HEALTH_SENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FRAME_PRESENTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn current_bundle() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let app = crate::profile::macos_bundle(&exe).ok_or("请从 Torto 应用包运行自动更新")?;
    validate_target(&app)?;
    Ok(app)
}
fn session_root(update: &DownloadedUpdate, portable: bool) -> Result<PathBuf, String> {
    if portable {
        // Private job metadata/executables need ownership and mode checks even
        // when the portable library is on a filesystem such as exFAT.
        let root = std::env::temp_dir().join("torto-macos-update-sessions");
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        let metadata = fs::symlink_metadata(&root).map_err(|e| e.to_string())?;
        let uid: u32 = output("/usr/bin/id", &["-u".as_ref()])?
            .parse()
            .map_err(|_| "Unable to determine update user")?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() || metadata.uid() != uid {
            return Err("Invalid private portable update directory".into());
        }
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
        return fs::canonicalize(root).map_err(|e| e.to_string());
    }
    Ok(update
        .installer_path
        .parent()
        .ok_or("No update cache directory")?
        .join("sessions"))
}
pub(crate) fn prepare(
    update: &DownloadedUpdate,
    save: Box<dyn FnOnce() -> Result<(), String> + Send>,
) -> Result<(), String> {
    verify_installer_file(update)?;
    let target = current_bundle()?;
    let root = session_root(update, crate::profile::is_portable())?;
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    // Completed sessions only; do not delete an installer that is still active.
    let mut old: Vec<_> = fs::read_dir(&root)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter(|e| e.path().join("state.json").exists())
        .collect();
    old.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
    for e in old.iter().take(old.len().saturating_sub(2)) {
        if let Ok(bytes) = fs::read(e.path().join("state.json")) {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if matches!(v["stage"].as_str(), Some("complete" | "failed")) {
                    let _ = fs::remove_dir_all(e.path());
                }
            }
        }
    }
    let token = uuid::Uuid::new_v4().to_string();
    let dir = root.join(&token);
    fs::create_dir(&dir).map_err(|e| e.to_string())?;
    let started = (|| -> Result<_, String> {
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
        let mut copy = update.clone();
        copy.release.notes.clear(); // Installation jobs do not need potentially long release notes.
        copy.installer_path = dir.join(&update.release.asset.name);
        fs::copy(&update.installer_path, &copy.installer_path).map_err(|e| e.to_string())?;
        let job = Job {
            target,
            update: copy,
            parent: std::process::id(),
            token,
        };
        private_write(
            &dir.join("request.json"),
            &serde_json::to_vec(&job).map_err(|e| e.to_string())?,
        )?;
        let helper = copy_helper(&job.target, &dir)?;
        save()?;
        let child = Command::new(helper)
            .arg("--torto-update-helper")
            .arg(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Could not start TortoUpdater: {e}"))?;
        Ok((job, child))
    })();
    let (job, mut child) = started.inspect_err(|_| {
        let _ = fs::remove_dir_all(&dir);
    })?;
    let deadline = Instant::now() + Duration::from_secs(60);
    let failure = loop {
        // Check the final state *after* observing exit, so a fast failure
        // cannot hide its diagnostic between a state read and try_wait.
        let exited = child.try_wait().map_err(|e| e.to_string())?;
        if let Ok(bytes) = fs::read(dir.join("state.json"))
            && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes)
        {
            if v["stage"] == "waiting" && exited.is_none() {
                return Ok(());
            }
            if v["stage"] == "failed" {
                return Err(v["detail"]
                    .as_str()
                    .unwrap_or("Update preparation failed")
                    .into());
            }
        }
        if let Some(status) = exited {
            break format!("TortoUpdater exited before it was ready ({status})");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break "Update preparation timed out; application remains open".to_string();
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let staging = job
        .target
        .parent()
        .ok_or("No installation directory")?
        .join(format!(".torto-update-{}", job.token));
    if !staging.join("previous.app").exists() {
        let _ = fs::remove_dir_all(staging);
    }
    let _ = state(&dir, "failed", &failure);
    let _ = fs::remove_file(&job.update.installer_path);
    let _ = fs::remove_file(dir.join(HELPER));
    Err(failure)
}
pub(crate) fn set_health_job(dir: PathBuf) -> Result<(), String> {
    let job = read_job(&dir)?;
    macos_auth::verify_release(&job.update.release)?;
    if job.update.release.version != env!("CARGO_PKG_VERSION") {
        return Err("Update startup version mismatch".into());
    }
    HEALTH
        .set(dir)
        .map_err(|_| "Duplicate update startup request".into())
}
pub(crate) fn set_rollback_job(dir: PathBuf) -> Result<(), String> {
    let job = read_job(&dir)?;
    macos_auth::verify_release(&job.update.release)?;
    ROLLBACK
        .set(())
        .map_err(|_| "Duplicate rollback notice".into())
}
pub(crate) fn was_rolled_back() -> bool {
    ROLLBACK.get().is_some()
}
pub(crate) fn frame_presented() {
    FRAME_PRESENTED.store(true, std::sync::atomic::Ordering::Relaxed);
}
pub(crate) fn confirm_health(runtime: &tokio::runtime::Runtime) {
    if !FRAME_PRESENTED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if let Some(dir) = HEALTH.get() {
        if !HEALTH_SENT.swap(true, std::sync::atomic::Ordering::Relaxed) {
            let dir = dir.clone();
            runtime.spawn_blocking(move || {
                if let Ok(job) = read_job(&dir) {
                    let _ = private_write(&dir.join("healthy"), job.token.as_bytes());
                }
            });
        }
    }
}

#[cfg(test)]
mod portable_tests {
    use super::*;
    #[test]
    fn portable_update_sessions_are_private_and_independent_of_library_location() {
        let release = release_from_github(
            crate::updater::tests::github_release(
                "v0.2.12",
                Some(&format!("sha256:{}", "a".repeat(64))),
            ),
            "0.2.11",
        )
        .unwrap()
        .unwrap();
        let update = DownloadedUpdate {
            release,
            installer_path: "/Volumes/Portable/torto-portable-data/cache/updates/fixture.zip"
                .into(),
        };
        let root = session_root(&update, true).unwrap();
        assert!(!root.starts_with("/Volumes/Portable"));
        assert_eq!(fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
        assert_eq!(
            session_root(&update, false).unwrap(),
            update.installer_path.parent().unwrap().join("sessions")
        );
    }
}
