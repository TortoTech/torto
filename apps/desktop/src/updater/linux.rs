//! Linux package selection and installation. Never overwrite a package manager's files.
use rebook_app_core::updates::{
    DownloadedUpdate, LinuxPackage, MAX_INSTALLER_BYTES, Platform, validate_asset,
    verify_installer_file,
};
use std::fs;
use std::io::{self, Read, Seek};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

static RESTART: OnceLock<PathBuf> = OnceLock::new();

#[derive(Debug, PartialEq)]
enum Install {
    System(LinuxPackage),
    Replace(LinuxPackage, PathBuf),
    External(LinuxPackage),
}

impl Install {
    fn package(&self) -> LinuxPackage {
        match self {
            Self::System(p) | Self::Replace(p, _) | Self::External(p) => *p,
        }
    }
}

fn detect(exe: &Path, kind: &str, appdir: Option<&Path>, image: Option<&Path>) -> Install {
    use LinuxPackage::*;
    match kind {
        "deb" if exe == Path::new("/usr/bin/torto") => Install::System(Deb),
        "rpm" if exe == Path::new("/usr/bin/torto") => Install::System(Rpm),
        "flatpak" => Install::External(Flatpak),
        "appimage" => {
            if let (Some(root), Some(image)) = (appdir, image)
                && image.is_absolute()
                && root.is_absolute()
                && root.join("usr/bin/torto") == exe
            {
                return Install::Replace(AppImage, image.to_owned());
            }
            Install::External(AppImage)
        }
        "archive" if exe.ends_with("bin/torto") && !exe.starts_with("/usr") => {
            Install::Replace(Archive, exe.to_owned())
        }
        // A distribution build, an Arch package or an unmarked development
        // build must never replace its running executable behind the OS's back.
        _ => Install::External(Archive),
    }
}

fn installation() -> Result<Install, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let prefix = exe
        .parent()
        .and_then(Path::parent)
        .ok_or("Missing installation directory")?;
    let marker =
        fs::read_to_string(prefix.join("share/doc/torto/package-format")).unwrap_or_default();
    Ok(detect(
        &exe,
        marker.trim(),
        std::env::var_os("APPDIR").as_deref().map(Path::new),
        std::env::var_os("APPIMAGE").as_deref().map(Path::new),
    ))
}

fn target(package: LinuxPackage) -> Result<Platform, String> {
    match std::env::consts::ARCH {
        "x86_64" => Ok(Platform::LinuxX64(package)),
        "aarch64" => Ok(Platform::LinuxArm64(package)),
        _ => Err("Unsupported Linux architecture".into()),
    }
}

pub(super) fn platform() -> Result<Platform, String> {
    target(installation()?.package())
}

fn check_executable(file: &mut fs::File, image: bool) -> io::Result<()> {
    file.rewind()?;
    let mut header = [0; 20];
    file.read_exact(&mut header)?;
    let machine = u16::from_le_bytes([header[18], header[19]]);
    if &header[..6] != b"\x7fELF\x02\x01"
        || machine
            != if cfg!(target_arch = "aarch64") {
                183
            } else {
                62
            }
        || (image && &header[8..11] != b"AI\x02")
    {
        return Err(io::Error::other(
            "Unexpected Linux executable format or architecture",
        ));
    }
    Ok(())
}

// Stage on the same filesystem so a failed write or extraction leaves the old
// program intact. Extract a single known member and never unpack paths to disk.
fn replace(update: &DownloadedUpdate, dest: &Path, kind: LinuxPackage) -> io::Result<()> {
    let image = kind == LinuxPackage::AppImage;
    let meta = dest.symlink_metadata()?;
    if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        return Err(io::Error::other("Expected an executable regular file"));
    }
    check_executable(&mut fs::File::open(dest)?, image)?;
    let mut temp = tempfile::NamedTempFile::new_in(
        dest.parent()
            .ok_or_else(|| io::Error::other("Missing parent"))?,
    )?;
    // Take a private snapshot before parsing. Feed tar the exact file whose
    // digest we verified, even if another process replaces the cache entry.
    let mut archive;
    let snapshot = if image {
        &mut temp
    } else {
        archive = tempfile::NamedTempFile::new()?;
        &mut archive
    };
    io::copy(
        &mut fs::File::open(&update.installer_path)?.take(MAX_INSTALLER_BYTES + 1),
        snapshot.as_file_mut(),
    )?;
    verify_installer_file(&DownloadedUpdate {
        release: update.release.clone(),
        installer_path: snapshot.path().to_owned(),
    })
    .map_err(io::Error::other)?;
    if !image {
        let input = snapshot.reopen()?;
        let root = update
            .release
            .asset
            .name
            .strip_suffix(".tar.gz")
            .ok_or_else(|| io::Error::other("Expected tar.gz"))?;
        let mut tar = Command::new("/usr/bin/tar")
            .env_remove("TAR_OPTIONS")
            .env_remove("GZIP")
            .arg("-xOzf")
            .arg("-")
            .stdin(input)
            .arg("--")
            .arg(format!("{root}/bin/torto"))
            .stdout(Stdio::piped())
            .spawn()?;
        let limit = MAX_INSTALLER_BYTES;
        let bytes = io::copy(
            &mut tar.stdout.take().unwrap().take(limit + 1),
            temp.as_file_mut(),
        );
        let status = tar.wait()?;
        if bytes? > limit || !status.success() {
            return Err(io::Error::other("Unable to extract the Torto executable"));
        }
    }
    check_executable(temp.as_file_mut(), image)?;
    temp.as_file().set_permissions(fs::Permissions::from_mode(
        meta.permissions().mode() & 0o777,
    ))?;
    temp.as_file().sync_all()?;
    temp.persist(dest).map_err(|e| e.error)?;
    Ok(())
}

fn open_external(path: &Path) -> Result<(), String> {
    // Inside Flatpak, GIO forwards the file through the desktop portal.
    let mut open = if Path::new("/usr/bin/gio").exists() {
        let mut gio = Command::new("/usr/bin/gio");
        gio.arg("open");
        if Path::new("/.flatpak-info").exists() {
            gio.env("GIO_USE_PORTALS", "1");
        }
        gio
    } else {
        Command::new("/usr/bin/xdg-open")
    };
    let status = open.arg(path).status().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("Unable to open {}", path.display()))
    }
}

pub(crate) enum Outcome {
    Restart,
    External,
}

pub(crate) fn install(update: &DownloadedUpdate) -> Result<Outcome, String> {
    let install = installation()?;
    let release = &update.release;
    let expected = target(install.package())?.name(&release.version);
    if expected != release.asset.name
        || update.installer_path.file_name() != Some(expected.as_ref())
        || !update.installer_path.is_absolute()
    {
        return Err("Installer does not match this Linux installation".into());
    }
    validate_asset(&release.asset)?;
    if !matches!(install, Install::Replace(..)) {
        verify_installer_file(update)?;
    }
    let restart = match install {
        Install::System(kind) => {
            let (program, flag) = match kind {
                LinuxPackage::Deb => ("/usr/bin/dpkg", "--install"),
                LinuxPackage::Rpm => ("/usr/bin/rpm", "--upgrade"),
                _ => return Err("Unsupported system package".into()),
            };
            if !Path::new("/usr/bin/pkexec").exists() || !Path::new(program).exists() {
                open_external(&update.installer_path)?;
                return Ok(Outcome::External);
            }
            // Only the system package manager requests authorization. Torto
            // and the relaunched reader stay in the user's session.
            let status = Command::new("/usr/bin/pkexec")
                .arg(program)
                .arg(flag)
                .arg(&update.installer_path)
                .status()
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err(format!("Installation cancelled or failed ({status})"));
            }
            PathBuf::from("/usr/bin/torto")
        }
        Install::Replace(kind, dest) => {
            replace(update, &dest, kind).map_err(|e| e.to_string())?;
            dest
        }
        Install::External(kind) => {
            let path = if kind == LinuxPackage::Flatpak {
                &update.installer_path
            } else {
                update
                    .installer_path
                    .parent()
                    .ok_or("Missing download directory")?
            };
            open_external(path)?;
            return Ok(Outcome::External);
        }
    };
    RESTART
        .set(restart)
        .map_err(|_| "Restart already scheduled")?;
    Ok(Outcome::Restart)
}

// Called after the event loop, readers and single-instance server have closed.
pub(crate) fn relaunch() -> io::Result<()> {
    if let Some(exe) = RESTART.get() {
        Command::new(exe)
            .env_remove("APPIMAGE")
            .env_remove("APPDIR")
            .spawn()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rebook_app_core::updates::{UpdateAsset, UpdateRelease};
    use sha2::{Digest, Sha256};

    #[test]
    fn format_marker_and_location_must_agree() {
        use LinuxPackage::*;
        let system = Path::new("/usr/bin/torto");
        let local = Path::new("/home/me/Torto/bin/torto");
        assert_eq!(detect(system, "deb", None, None), Install::System(Deb));
        assert_eq!(detect(system, "rpm", None, None), Install::System(Rpm));
        assert_eq!(
            detect(local, "archive", None, None),
            Install::Replace(Archive, local.into())
        );
        for kind in ["archive", "arch", "", "unknown"] {
            assert_eq!(detect(system, kind, None, None), Install::External(Archive));
        }
        assert_eq!(detect(local, "deb", None, None), Install::External(Archive));
        assert_eq!(
            detect(Path::new("/app/bin/torto"), "flatpak", None, None),
            Install::External(Flatpak)
        );
        let root = Path::new("/tmp/mount");
        let app = Path::new("/home/me/Torto.AppImage");
        for exe in [system, local] {
            assert_eq!(
                detect(exe, "appimage", Some(root), Some(app)),
                Install::External(AppImage)
            );
        }
        assert_eq!(
            detect(
                &root.join("usr/bin/torto"),
                "appimage",
                Some(root),
                Some(app)
            ),
            Install::Replace(AppImage, app.into())
        );
    }

    fn elf(image: bool, version: u8) -> Vec<u8> {
        let mut bytes = vec![0; 64];
        bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
        if image {
            bytes[8..11].copy_from_slice(b"AI\x02");
        }
        bytes[18] = if cfg!(target_arch = "aarch64") {
            183
        } else {
            62
        };
        bytes[63] = version;
        bytes
    }

    fn installer(dir: &Path, kind: LinuxPackage, data: &[u8]) -> DownloadedUpdate {
        let name = target(kind).unwrap().name("1.0.1");
        let path = dir.join(&name);
        fs::write(&path, data).unwrap();
        DownloadedUpdate {
            release: UpdateRelease {
                version: "1.0.1".into(),
                notes: String::new(),
                macos_signature: None,
                asset: UpdateAsset {
                    url: format!(
                        "https://github.com/TortoTech/torto/releases/download/v1.0.1/{name}"
                    ),
                    name,
                    github_asset_id: Some(1),
                    sha256: format!("{:x}", Sha256::digest(data)),
                    size: data.len() as u64,
                },
            },
            installer_path: path,
        }
    }

    #[test]
    fn appimage_upgrade_requires_checksum_type_and_correct_cpu_before_replace() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("Torto Reader.AppImage");
        fs::write(&dest, elf(true, 1)).unwrap();
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o750)).unwrap();
        let kind = LinuxPackage::AppImage;
        let mut wrong_cpu = elf(true, 2);
        wrong_cpu[18] = 0;
        for bad in [wrong_cpu, elf(false, 2)] {
            let update = installer(dir.path(), kind, &bad);
            assert!(replace(&update, &dest, kind).is_err());
            assert_eq!(fs::read(&dest).unwrap(), elf(true, 1));
        }
        let update = installer(dir.path(), kind, &elf(true, 2));
        fs::write(&update.installer_path, elf(true, 3)).unwrap();
        assert!(replace(&update, &dest, kind).is_err());
        assert_eq!(fs::read(&dest).unwrap(), elf(true, 1));
        fs::write(&update.installer_path, elf(true, 2)).unwrap();
        replace(&update, &dest, kind).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), elf(true, 2));
        assert_eq!(dest.metadata().unwrap().permissions().mode() & 0o777, 0o750);
    }

    #[test]
    fn archive_updates_only_the_expected_executable_and_rejects_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("torto");
        fs::write(&dest, elf(false, 1)).unwrap();
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).unwrap();
        let kind = LinuxPackage::Archive;
        let name = target(kind).unwrap().name("1.0.1");
        let root = name.strip_suffix(".tar.gz").unwrap();
        let src = dir.path().join(root);
        fs::create_dir_all(src.join("bin")).unwrap();
        fs::write(src.join("bin/torto"), elf(false, 2)).unwrap();
        fs::write(src.join("other"), b"extra").unwrap();
        let tar = Command::new("/usr/bin/tar")
            .current_dir(dir.path())
            .args(["-czf", "-", root])
            .output()
            .unwrap();
        assert!(tar.status.success());
        let update = installer(dir.path(), kind, &tar.stdout);
        fs::remove_dir_all(src).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&dest, &link).unwrap();
        assert!(replace(&update, &link, kind).is_err());
        replace(&update, &dest, kind).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), elf(false, 2));
        assert!(!dir.path().join(root).exists());
        assert!(!dir.path().join("other").exists());
    }
}
