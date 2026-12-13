use rebook_app_core::{
    environment,
    updates::{AppVersion, Platform, verify_installer_file},
};
use rebook_macos_updater::{
    HELPER, Job, bundle_version, output, read_job, state, team, validate_target, verify_bundle,
};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::{
    fs,
    io::Read,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
const MAX_EXPANDED: u64 = 512 * 1024 * 1024;
fn verify_architecture(executable: &Path, arch: &str) -> Result<(), String> {
    // Apple's lipo consumes every argument after -verify_arch as an
    // architecture. Keep the input before the operation (including on macOS 15).
    output(
        "/usr/bin/lipo",
        &[
            executable.as_os_str(),
            "-verify_arch".as_ref(),
            arch.as_ref(),
        ],
    )
    .map(|_| ())
}
fn alive(pid: u32) -> bool {
    Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}
fn other_instance(job: &Job) -> Result<bool, String> {
    let executable = job.target.join("Contents/MacOS/torto");
    let processes = output("/bin/ps", &["-axo".as_ref(), "pid=,comm=".as_ref()])?;
    Ok(processes.lines().any(|line| {
        let line = line.trim();
        let Some((pid, command)) = line.split_once(char::is_whitespace) else {
            return false;
        };
        pid.parse::<u32>()
            .is_ok_and(|pid| pid != job.parent && Path::new(command.trim()) == executable)
    }))
}
fn extract(zip: &Path, to: &Path) -> Result<(), String> {
    let mut archive = zip::ZipArchive::new(fs::File::open(zip).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    if archive.len() > 16384 {
        return Err("Too many files in update".into());
    }
    let mut total = 0u64;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| e.to_string())?;
        let name = file.name().map_err(|e| e.to_string())?.into_owned();
        let path = Path::new(&name);
        if name.contains('\\')
            || path
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
            || !path.starts_with("Torto.app")
            || file.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000)
        {
            return Err("Unsafe path or symbolic link in update archive".into());
        }
        total = total
            .checked_add(file.size())
            .filter(|n| *n <= MAX_EXPANDED)
            .ok_or("Expanded update exceeds 512 MiB")?;
        let dest = to.join(path);
        if file.is_dir() {
            fs::create_dir_all(dest).map_err(|e| e.to_string())?;
            continue;
        }
        fs::create_dir_all(dest.parent().ok_or("Invalid archive path")?)
            .map_err(|e| e.to_string())?;
        let expected = file.size();
        let mode = if file.unix_mode().unwrap_or(0) & 0o111 != 0 {
            0o755
        } else {
            0o644
        };
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&dest)
            .map_err(|e| e.to_string())?;
        let count = std::io::copy(&mut (&mut file).take(expected + 1), &mut out)
            .map_err(|e| e.to_string())?;
        if count != expected {
            return Err("Incomplete archive member".into());
        }
    }
    Ok(())
}
fn launch(app: &Path, job: Option<(&str, &Path)>) -> Result<Child, String> {
    let mut cmd = Command::new(app.join("Contents/MacOS/torto"));
    if let Some((flag, dir)) = job {
        cmd.arg(flag).arg(dir);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())
}
fn lock_portable_profile(app: &Path) -> Result<Option<fs::File>, String> {
    let data = app
        .parent()
        .ok_or("Missing application parent")?
        .join(environment::MACOS_DATA);
    match fs::symlink_metadata(&data) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            environment::lock_portable_data(&data)
                .map(Some)
                .map_err(|e| e.to_string())
        }
        _ => Err("Invalid portable profile directory".into()),
    }
}
pub(crate) fn helper(dir: &Path) -> Result<(), String> {
    let job = read_job(dir)?;
    let staging = job
        .target
        .parent()
        .ok_or("No installation directory")?
        .join(format!(".torto-update-{}", job.token));
    let mut parent_exited = false;
    let mut _update_lock: Option<fs::File> = None;
    let result: Result<(), String> = (|| {
        verify_installer_file(&job.update)?;
        validate_target(&job.target)?;
        let old_version = bundle_version(&job.target)?;
        if AppVersion::parse(&job.update.release.version)? <= AppVersion::parse(&old_version)? {
            return Err("Refusing an update downgrade".into());
        }
        fs::create_dir(&staging)
            .map_err(|_| "当前应用所在目录不可写；请移到可写目录后更新，或手动替换应用")?;
        fs::set_permissions(&staging, fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        let source = staging.join("Torto.app");
        extract(&job.update.installer_path, &staging)?;
        verify_bundle(&source, Some(&job.update.release.version))?;
        if let Some(old) = team(&job.target)? {
            if team(&source)?.as_ref() != Some(&old) {
                return Err("The Apple signing team changed".into());
            }
        }
        let arch = if cfg!(target_arch = "aarch64") {
            Platform::MacosArm64
        } else {
            Platform::MacosX64
        };
        if job.update.release.asset.name != arch.name(&job.update.release.version) {
            return Err("Update architecture mismatch".into());
        }
        let arch_name = if arch == Platform::MacosArm64 {
            "arm64"
        } else {
            "x86_64"
        };
        verify_architecture(&source.join("Contents/MacOS/torto"), arch_name)?;
        if other_instance(&job)? {
            return Err("请先关闭同一安装目录中运行的其他 Torto 窗口，再重试更新".into());
        }
        if let Some(data) = job
            .target
            .parent()
            .map(|root| root.join(environment::MACOS_DATA))
            .filter(|data| data.is_dir())
        {
            let file = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(data.join(environment::UPDATE_LOCK))
                .map_err(|e| format!("无法打开便携书库更新锁：{e}"))?;
            file.try_lock()
                .map_err(|_| "另一个更新进程正在更新此便携书库".to_string())?;
            _update_lock = Some(file);
        }
        state(dir, "waiting", "")?;
        let deadline = Instant::now() + Duration::from_secs(30);
        while alive(job.parent) {
            if Instant::now() >= deadline {
                return Err("The current application did not exit".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        parent_exited = true;
        if other_instance(&job)? {
            parent_exited = false; // Another instance already keeps the old app open.
            return Err("Another instance opened while preparing the update".into());
        }
        let profile_lock = lock_portable_profile(&job.target).map_err(|error| {
            parent_exited = false; // A differently named app may be using this same portable library.
            error
        })?;
        state(dir, "installing", "")?;
        let backup = staging.join("previous.app");
        fs::rename(&job.target, &backup).map_err(|e| e.to_string())?;
        let install: Result<(), String> = (|| {
            fs::rename(&source, &job.target).map_err(|e| e.to_string())?;
            verify_bundle(&job.target, Some(&job.update.release.version))?;
            drop(profile_lock); // The relaunched reader acquires the same profile lock.
            let mut child = launch(&job.target, Some(("--torto-update-health", dir)))?;
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                if fs::read_to_string(dir.join("healthy")).is_ok_and(|s| s == job.token) {
                    return Ok(());
                }
                if child.try_wait().map_err(|e| e.to_string())?.is_some() {
                    return Err("The new application exited during startup".into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            let _ = child.wait();
            Err("The new application did not confirm startup".into())
        })();
        if let Err(error) = install {
            if job.target.exists() {
                fs::rename(&job.target, staging.join("failed.app")).map_err(|e| {
                    format!(
                        "{error}; previous app preserved at {}: {e}",
                        backup.display()
                    )
                })?;
            }
            fs::rename(&backup, &job.target).map_err(|e| {
                format!(
                    "{error}; previous app preserved at {}: {e}",
                    backup.display()
                )
            })?;
            return Err(error);
        }
        parent_exited = false; // The replacement has confirmed its first frame.
        state(dir, "complete", "")?;
        Ok(())
    })();
    if let Err(error) = &result {
        let _ = state(dir, "failed", error);
        if parent_exited && !staging.join("previous.app").exists() && job.target.exists() {
            let _ = launch(&job.target, Some(("--torto-update-rollback", dir)));
        }
    }
    // Never delete the only remaining old installation if rollback itself failed.
    if !staging.join("previous.app").exists() {
        let _ = fs::remove_dir_all(&staging);
    } else if result.is_ok() {
        let _ = fs::remove_dir_all(&staging);
    }
    // Keep small diagnostics, rather than another ZIP and executable per update.
    let _ = fs::remove_file(&job.update.installer_path);
    let _ = fs::remove_file(dir.join(HELPER));
    result
}
#[cfg(test)]
mod portable_tests {
    use super::*;
    #[test]
    fn architecture_check_accepts_native_macho_and_rejects_another_architecture() {
        let executable = std::env::current_exe().unwrap();
        let (native, other) = if cfg!(target_arch = "aarch64") {
            ("arm64", "x86_64")
        } else {
            ("x86_64", "arm64")
        };
        verify_architecture(&executable, native).unwrap();
        assert!(verify_architecture(&executable, other).is_err());
    }
    #[test]
    fn portable_update_respects_the_shared_data_lock_even_for_another_app_name() {
        let root = std::env::temp_dir().join(format!("torto-update-lock-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        assert!(
            lock_portable_profile(&root.join("Torto.app"))
                .unwrap()
                .is_none()
        );
        fs::create_dir(root.join(environment::MACOS_DATA)).unwrap();
        let guard = lock_portable_profile(&root.join("Other Reader.app"))
            .unwrap()
            .unwrap();
        assert!(lock_portable_profile(&root.join("Torto.app")).is_err());
        drop(guard);
        drop(lock_portable_profile(&root.join("Torto.app")).unwrap());
        fs::remove_dir_all(root).unwrap();
    }
}
