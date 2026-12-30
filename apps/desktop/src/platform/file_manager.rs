use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(crate) enum RevealError {
    Missing,
    Unavailable(io::Error),
}

/// Check the managed file on a worker. Finder needs the application thread
/// to reliably bring its selection forward, even when NSWorkspace returns true.
pub(crate) struct FileReveal {
    pub path: PathBuf,
    checked_path: Result<PathBuf, RevealError>,
}

impl FileReveal {
    pub fn run(path: PathBuf) -> Self {
        let checked_path = check_and_reveal(&path);
        Self { path, checked_path }
    }

    pub fn finish(self) -> Result<(), RevealError> {
        #[cfg(target_os = "macos")]
        return rebook_macos_open_file::reveal_in_finder(&self.checked_path?)
            .map_err(RevealError::Unavailable);
        #[cfg(not(target_os = "macos"))]
        self.checked_path.map(|_| ())
    }
}

fn check_and_reveal(path: &Path) -> Result<PathBuf, RevealError> {
    let path = std::path::absolute(path).map_err(RevealError::Unavailable)?;
    match path.metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(RevealError::Missing),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(RevealError::Missing),
        Err(e) => return Err(RevealError::Unavailable(e)),
    }
    #[cfg(not(target_os = "macos"))]
    reveal(&path).map_err(RevealError::Unavailable)?;
    Ok(path)
}

#[cfg(target_os = "windows")]
use rebook_windows_window_background::reveal_in_explorer as reveal;

#[cfg(target_os = "linux")]
fn reveal(path: &Path) -> io::Result<()> {
    use std::process::{Command, Stdio};

    // FileManager1 expects an array of URIs. Escape the GVariant delimiter
    // separately, since an apostrophe is valid in a file URL.
    let uri = reqwest::Url::from_file_path(path).map_err(|_| io::ErrorKind::InvalidInput)?;
    let selected = Command::new("/usr/bin/gdbus")
        .args([
            "call",
            "--session",
            "--timeout",
            "5",
            "--dest",
            "org.freedesktop.FileManager1",
            "--object-path",
            "/org/freedesktop/FileManager1",
            "--method",
            "org.freedesktop.FileManager1.ShowItems",
        ])
        .arg(format!("['{}']", uri.as_str().replace('\'', "%27")))
        .arg("")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if selected {
        return Ok(());
    }
    // Never pass the book to a generic opener: Torto may be its handler.
    open_external(path.parent().ok_or(io::ErrorKind::InvalidInput)?).map_err(io::Error::other)
}

#[cfg(target_os = "linux")]
pub(crate) fn open_external(path: &Path) -> Result<(), String> {
    use std::process::Command;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_non_file_never_launches_a_file_manager() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("不存在 #1.epub");
        for path in [missing.as_path(), dir.path()] {
            assert!(matches!(
                FileReveal::run(path.to_owned()).finish(),
                Err(RevealError::Missing)
            ));
        }
    }
}
