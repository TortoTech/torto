//! One application environment per process. Hosts supply paths before starting workers.
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppPaths {
    pub data: PathBuf,
    pub roaming: PathBuf,
    pub config: PathBuf,
    pub cache: PathBuf,
}
impl AppPaths {
    pub fn data_dir(&self) -> &Path {
        &self.roaming
    }
    pub fn data_local_dir(&self) -> &Path {
        &self.data
    }
    pub fn config_dir(&self) -> &Path {
        &self.config
    }
    pub fn cache_dir(&self) -> &Path {
        &self.cache
    }
}
static PATHS: OnceLock<AppPaths> = OnceLock::new();
static PORTABLE_MACHINE: OnceLock<String> = OnceLock::new();
/// A host-supplied opaque machine/user hash. Never persisted in cloud payloads.
pub fn initialize_portable_machine(scope: String) -> Result<(), &'static str> {
    if scope.len() != 64 || !scope.bytes().all(|byte| byte.is_ascii_hexdigit()) { return Err("Invalid portable machine scope"); }
    let current = PORTABLE_MACHINE.get_or_init(|| scope.clone());
    if current == &scope { Ok(()) } else { Err("Portable machine already configured") }
}
pub fn portable_machine() -> Option<&'static str> { PORTABLE_MACHINE.get().map(String::as_str) }
pub fn initialize(paths: AppPaths) -> Result<(), &'static str> {
    let current = PATHS.get_or_init(|| paths.clone());
    if current == &paths {
        Ok(())
    } else {
        Err("Core already initialized for a different profile")
    }
}
pub fn paths() -> Option<AppPaths> {
    if let Some(paths) = PATHS.get() {
        return Some(paths.clone());
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        let root = std::env::temp_dir().join(format!("torto-core-tests-{}", std::process::id()));
        return Some(AppPaths {
            data: root.join("data"),
            roaming: root.join("data"),
            config: root.join("config"),
            cache: root.join("cache"),
        });
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        let dirs = directories::ProjectDirs::from("com", "Rebook", "Rebook")?;
        #[cfg(target_os = "linux")]
        let dirs = {
            let current = directories::ProjectDirs::from("org", "TortoTech", "torto")?;
            // Keep an existing profile together. Never move credentials or books implicitly.
            let exists = |d: &directories::ProjectDirs| {
                d.data_local_dir().exists() || d.config_dir().exists()
            };
            if exists(&current) || !exists(&dirs) { current } else { dirs }
        };
        Some(AppPaths {
            data: dirs.data_local_dir().to_owned(),
            roaming: dirs.data_dir().to_owned(),
            config: dirs.config_dir().to_owned(),
            cache: dirs.cache_dir().to_owned(),
        })
    }
}

// The reader and the standalone installer must agree on the portable profile.
pub const MACOS_DATA: &str = "torto-portable-data";
pub const INSTANCE_LOCK: &str = ".instance.lock";
pub const UPDATE_LOCK: &str = ".update.lock";

pub fn is_translocated(app: &Path) -> bool {
    if !app.starts_with("/private/var/folders") && !app.starts_with("/var/folders") {
        return false;
    }
    let components: Vec<_> = app
        .components()
        .map(|component| component.as_os_str())
        .collect();
    components.windows(3).any(|parts| {
        parts[0] == "AppTranslocation"
            && parts[2] == "d"
            && parts[1]
                .to_str()
                .is_some_and(|token| uuid::Uuid::parse_str(token).is_ok())
    })
}

pub fn lock_portable_data(data: &Path) -> std::io::Result<std::fs::File> {
    use std::{fs::OpenOptions, io};
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(data.join(INSTANCE_LOCK))?;
    lock.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => {
            io::Error::other("该便携书库已在另一个 Torto 窗口中打开")
        }
        std::fs::TryLockError::Error(error) => io::Error::new(error.kind(), "无法锁定便携数据目录"),
    })?;
    Ok(lock)
}
