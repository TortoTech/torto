//! Standalone, separately signed tool. Never initialize a reader or a user profile.
#[cfg(target_os = "macos")]
mod install;

#[cfg(target_os = "macos")]
fn main() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    match (args.next().as_deref(), args.next(), args.next()) {
        (Some(flag), Some(dir), None) if flag == "--torto-update-helper" => {
            install::helper(std::path::Path::new(&dir))
        }
        _ => Err("Expected --torto-update-helper <session>".into()),
    }
}

#[cfg(not(target_os = "macos"))]
fn main() -> Result<(), String> {
    Err("TortoUpdater requires macOS".into())
}
