#![cfg(target_os = "macos")]

use rebook_macos_updater::{HELPER, copy_helper, validate_target};
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn only_the_independently_signed_tool_can_leave_the_bundle() {
    let root = std::env::temp_dir().join(format!("torto-helper-{}", uuid::Uuid::new_v4()));
    let app = root.join("Renamed Reader.app");
    let binaries = app.join("Contents/MacOS");
    let session = root.join("session");
    fs::create_dir_all(&binaries).unwrap();
    fs::create_dir(&session).unwrap();
    fs::set_permissions(&session, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        app.join("Contents/Info.plist"),
        r#"<plist version="1.0"><dict>
        <key>CFBundleIdentifier</key><string>org.tortotech.torto</string>
        <key>CFBundleExecutable</key><string>torto</string>
        <key>CFBundlePackageType</key><string>APPL</string>
        </dict></plist>"#,
    )
    .unwrap();
    let reader = binaries.join("torto");
    let tool = binaries.join(HELPER);
    fs::copy(env!("CARGO_BIN_EXE_TortoUpdater"), &reader).unwrap();
    assert!(copy_helper(&app, &session).is_err());
    fs::copy(env!("CARGO_BIN_EXE_TortoUpdater"), &tool).unwrap();
    for (path, identifier) in [
        (&tool, "org.tortotech.torto.updater"),
        (&app, "org.tortotech.torto"),
    ] {
        assert!(
            Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-", "--identifier", identifier])
                .arg(path)
                .status()
                .unwrap()
                .success()
        );
    }
    validate_target(&app.canonicalize().unwrap()).unwrap();
    let detached = copy_helper(&app, &session).unwrap();
    fs::create_dir(session.join("request.json")).unwrap();
    let result = Command::new(&detached)
        .arg("--torto-update-helper")
        .arg(&session)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("Invalid update request file"));
    fs::remove_file(detached).unwrap();

    // Reproduce the old packaging mistake with a bundle-bound main executable.
    fs::remove_file(&tool).unwrap();
    fs::copy(&reader, &tool).unwrap();
    assert!(
        copy_helper(&app, &session)
            .unwrap_err()
            .contains("signature verification failed")
    );
    fs::remove_dir_all(root).unwrap();
}
