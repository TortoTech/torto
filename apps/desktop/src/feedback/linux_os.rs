//! Linux feedback metadata, gathered on the draft preparation worker.
use super::clipped;

#[cfg(target_os = "linux")]
pub(super) fn collect_version() -> String {
    use std::{fs, path::Path};
    // A Flatpak's /etc describes its runtime, not the host distribution.
    let release = [
        Path::new("/.flatpak-info")
            .exists()
            .then_some("/run/host/os-release"),
        Some("/etc/os-release"),
        Some("/usr/lib/os-release"),
    ]
    .into_iter()
    .flatten()
    .find_map(|path| distribution(&fs::read_to_string(path).ok()?));
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    version(release, &kernel, crate::platform::display_protocol())
}

fn distribution(release: &str) -> Option<String> {
    // Read only display fields. Never execute os-release as a shell script.
    let field = |key: &str| {
        release.lines().find_map(|line| {
            let (k, raw) = line.split_once('=')?;
            if k.trim() != key {
                return None;
            }
            let raw = raw.trim();
            let value = raw
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| raw.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(raw)
                .trim();
            (!value.is_empty() && !value.chars().any(char::is_control)).then_some(value)
        })
    };
    if let Some(pretty) = field("PRETTY_NAME") {
        return Some(pretty.to_owned());
    }
    let name = field("NAME").or_else(|| field("ID"))?;
    let version = field("VERSION_ID")
        .or_else(|| field("VERSION"))
        .or_else(|| field("BUILD_ID"));
    Some(match version {
        Some(v) => format!("{name} {v}"),
        None => name.to_owned(),
    })
}

fn version(distro: Option<String>, kernel: &str, protocol: Option<&str>) -> String {
    let mut fields = Vec::new();
    if let Some(name) = distro {
        fields.push(clipped(&name, 60));
    }
    // Keep just the upstream version, excluding local build/host suffixes.
    let kernel = kernel
        .trim()
        .split(|c: char| c != '.' && !c.is_ascii_digit())
        .next()
        .unwrap_or_default();
    let parts: Vec<_> = kernel
        .split('.')
        .take(3)
        .map_while(|n| n.parse::<u16>().ok())
        .collect();
    if let [major, minor, patch @ ..] = parts.as_slice() {
        let mut label = format!("Kernel {major}.{minor}");
        if let Some(patch) = patch.first() {
            label.push_str(&format!(".{patch}"));
        }
        fields.push(label);
    }
    if let Some(protocol) = protocol {
        fields.push(protocol.to_owned());
    }
    if fields.is_empty() {
        "unknown".into()
    } else {
        fields.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_with_and_without_version_id() {
        let ubuntu =
            distribution("NAME=Ubuntu\nVERSION_ID=24.04\nPRETTY_NAME=\"Ubuntu 24.04 LTS\"");
        assert_eq!(
            version(ubuntu, "6.8.0-101-generic\n", Some("Wayland")),
            "Ubuntu 24.04 LTS · Kernel 6.8.0 · Wayland"
        );
        let arch = distribution("PRETTY_NAME='Arch Linux'\nID=arch\nBUILD_ID=rolling");
        assert_eq!(
            version(arch, "6.18.3-arch1-1", Some("X11")),
            "Arch Linux · Kernel 6.18.3 · X11"
        );
    }

    #[test]
    fn incomplete_release_and_missing_fields() {
        assert_eq!(
            distribution("PRETTY_NAME=\"\"\nNAME=Debian\nVERSION_ID=\"13\"").as_deref(),
            Some("Debian 13")
        );
        assert_eq!(
            distribution("ID=arch\nBUILD_ID=rolling").as_deref(),
            Some("arch rolling")
        );
        assert_eq!(distribution("# no distribution"), None);
        assert_eq!(version(None, "6.12-custom", None), "Kernel 6.12");
        assert_eq!(version(None, "", Some("X11")), "X11");
        assert!(
            version(Some("长".repeat(150)), "6.12.1", Some("Wayland"))
                .encode_utf16()
                .count()
                <= 100
        );
    }
}
