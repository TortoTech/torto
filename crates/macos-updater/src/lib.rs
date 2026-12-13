//! Private session format and validation shared by Torto and TortoUpdater.
#![cfg(target_os = "macos")]
use rebook_app_core::updates::DownloadedUpdate;
use serde::{Deserialize, Serialize};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};
pub const HELPER: &str = "TortoUpdater";
const ID: &str = "org.tortotech.torto";
#[derive(Serialize, Deserialize)]
pub struct Job {
    pub target: PathBuf,
    pub update: DownloadedUpdate,
    pub parent: u32,
    pub token: String,
}
pub fn private_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temp = path.with_extension("tmp");
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    f.write_all(bytes)
        .and_then(|_| f.sync_all())
        .map_err(|e| e.to_string())?;
    fs::rename(temp, path).map_err(|e| e.to_string())
}
pub fn state(dir: &Path, stage: &str, detail: &str) -> Result<(), String> {
    private_write(
        &dir.join("state.json"),
        &serde_json::to_vec(
            &serde_json::json!({"stage":stage,"detail":detail,"pid":std::process::id()}),
        )
        .map_err(|e| e.to_string())?,
    )
}
pub fn read_job(dir: &Path) -> Result<Job, String> {
    let meta = fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    // An installed app can be root-owned while the updater runs as the user.
    // Authenticate the job against the effective user, not the binary's owner.
    let owner: u32 = output("/usr/bin/id", &["-u".as_ref()])?
        .parse()
        .map_err(|_| "Could not determine the update user")?;
    if !meta.is_dir()
        || meta.file_type().is_symlink()
        || meta.uid() != owner
        || meta.mode() & 0o077 != 0
    {
        return Err("Update job is not a private owned directory".into());
    }
    let file = dir.join("request.json");
    let m = fs::symlink_metadata(&file).map_err(|e| e.to_string())?;
    if !m.is_file()
        || m.file_type().is_symlink()
        || m.uid() != owner
        || m.len() > 16 * 1024
        || m.mode() & 0o077 != 0
    {
        return Err("Invalid update request file".into());
    }
    let job: Job = serde_json::from_slice(&fs::read(file).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    if uuid::Uuid::parse_str(&job.token).is_err()
        || dir
            .file_name()
            .is_none_or(|name| name != job.token.as_str())
        || job.parent <= 1
        || Path::new(&job.update.release.asset.name)
            .file_name()
            .is_none_or(|name| name != job.update.release.asset.name.as_str())
        || job.update.installer_path != dir.join(&job.update.release.asset.name)
    {
        return Err("Invalid update session".into());
    }
    Ok(job)
}
pub fn output(tool: &str, args: &[&std::ffi::OsStr]) -> Result<String, String> {
    let result = Command::new(tool)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err(format!(
            "{} failed: {}",
            tool,
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&result.stdout).trim().to_string())
}
fn plist(app: &Path, key: &str) -> Result<String, String> {
    output(
        "/usr/libexec/PlistBuddy",
        &[
            "-c".as_ref(),
            format!("Print :{key}").as_ref(),
            app.join("Contents/Info.plist").as_os_str(),
        ],
    )
}
pub fn bundle_version(app: &Path) -> Result<String, String> {
    plist(app, "TortoVersion").or_else(|_| plist(app, "CFBundleShortVersionString"))
}

pub fn verify_bundle(app: &Path, version: Option<&str>) -> Result<(), String> {
    if plist(app, "CFBundleIdentifier")? != ID || plist(app, "CFBundleExecutable")? != "torto" {
        return Err("The update is not a Torto application".into());
    }
    if let Some(v) = version {
        if bundle_version(app)? != v {
            return Err("Update bundle version mismatch".into());
        }
    }
    output(
        "/usr/bin/codesign",
        &[
            "--verify".as_ref(),
            "--deep".as_ref(),
            "--strict".as_ref(),
            // Both channels share the bundle ID. The GitHub updater only handles direct builds.
            "-R".as_ref(),
            r#"=! entitlement["com.apple.security.app-sandbox"] exists"#.as_ref(),
            app.as_os_str(),
        ],
    )?;
    Ok(())
}
pub fn team(app: &Path) -> Result<Option<String>, String> {
    let out = Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=4"])
        .arg(app)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("Could not read the Apple signing identity".into());
    }
    Ok(String::from_utf8_lossy(&out.stderr).lines().find_map(|l| {
        l.strip_prefix("TeamIdentifier=")
            .filter(|s| *s != "not set")
            .map(str::to_string)
    }))
}
pub fn validate_target(app: &Path) -> Result<(), String> {
    if fs::symlink_metadata(app)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
        || fs::canonicalize(app).map_err(|e| e.to_string())? != app
    {
        return Err("The installed application path must not contain symbolic links".into());
    }
    if app.starts_with("/System") || rebook_app_core::environment::is_translocated(app) {
        return Err("请用 Finder 将应用移至最终可写目录后重新打开".into());
    }
    verify_bundle(app, None)
}

/// The main executable's signature depends on Info.plist. Only the separately
/// sealed CLI tool can be launched outside the already verified app bundle.
pub fn copy_helper(app: &Path, dir: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    let source = app.join("Contents/MacOS").join(HELPER);
    if !fs::symlink_metadata(&source).is_ok_and(|m| m.is_file()) {
        return Err("TortoUpdater is missing. Please reinstall Torto from the DMG.".into());
    }
    let helper = dir.join(HELPER);
    fs::copy(source, &helper).map_err(|e| format!("Could not copy TortoUpdater: {e}"))?;
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o500)).map_err(|e| e.to_string())?;
    output(
        "/usr/bin/codesign",
        &[
            "--verify".as_ref(),
            "--strict".as_ref(),
            "-R".as_ref(),
            r#"=identifier "org.tortotech.torto.updater""#.as_ref(),
            helper.as_os_str(),
        ],
    )
    .map_err(|e| format!("TortoUpdater signature verification failed: {e}"))?;
    if team(app)? != team(&helper)? {
        return Err("TortoUpdater and Torto have different Apple signing teams".into());
    }
    Ok(helper)
}
