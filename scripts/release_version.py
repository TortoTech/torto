"""Translate a workspace release version into each platform's package metadata."""

import argparse
from pathlib import Path
import plistlib
import re

ROOT = Path(__file__).resolve().parents[1]
NUMBER = r"(?:0|[1-9][0-9]*)"
VERSION = re.compile(
    rf"({NUMBER})\.({NUMBER})\.({NUMBER})(?:-(beta|rc)\.([1-9][0-9]*))?"
)


def workspace_version(root=ROOT):
    metadata = (root / "Cargo.toml").read_text(encoding="utf-8").split("[workspace.package]", 1)[1]
    return re.search(r'^version = "([^"]+)"', metadata, re.M).group(1)


def version_parts(version):
    match = VERSION.fullmatch(version)
    if not match:
        raise ValueError("Expected MAJOR.MINOR.PATCH, optionally followed by -beta.N or -rc.N")
    major, minor, patch = map(int, match.groups()[:3])
    channel, sequence = match.groups()[3:]
    if channel is None:
        stage = 99
    else:
        number = int(sequence)
        if number > 49:
            raise ValueError("Pre-release packaging supports sequence numbers from 1 to 49")
        stage = number + (49 if channel == "rc" else 0)
    return major, minor, patch, stage


def release_version(tag):
    if not tag.startswith("v"):
        raise ValueError("The release tag must start with v")
    version_parts(tag[1:])
    return tag[1:]


def android_version_code(version):
    major, minor, patch, stage = version_parts(version)
    code = (major * 1_000_000 + minor * 1000 + patch) * 100 + stage
    if minor >= 1000 or patch >= 1000 or code > 2_100_000_000:
        raise ValueError("Version cannot be represented as an Android versionCode")
    return code


def fdroid_properties(properties, version):
    """Expose a literal code for fdroid checkupdates without executing upstream code."""
    updated, count = re.subn(r"^fdroidVersionCode=[0-9]+$",
                             f"fdroidVersionCode={android_version_code(version)}",
                             properties, flags=re.M)
    if count != 1:
        raise ValueError("Expected one fdroidVersionCode in apps/android/gradle.properties")
    return updated


def msi_version(version):
    major, minor, patch, stage = version_parts(version)
    build = patch * 100 + stage
    if major > 255 or minor > 255 or build > 65535:
        raise ValueError("Version cannot be represented as an MSI ProductVersion")
    return f"{major}.{minor}.{build}"


def msix_version(version):
    major, minor, patch, stage = version_parts(version)
    # Preserve the fourth component for the Store. Direct-download previews
    # use MSI/portable, so Store releases remain on the established scheme.
    if stage != 99:
        raise ValueError("Microsoft Store packages are built for stable releases only")
    build = minor * 1000 + patch
    if major >= 65535 or minor >= 1000 or patch >= 1000 or build > 65535:
        raise ValueError("Version cannot be represented as an MSIX identity version")
    return f"1.{major}.{build}.0"


def set_macos_version(info_plist, version):
    major, minor, patch, _ = version_parts(version)
    base = f"{major}.{minor}.{patch}"
    metadata = plistlib.loads(info_plist.read_bytes())
    metadata.update(CFBundleShortVersionString=base, CFBundleVersion=base, TortoVersion=version)
    info_plist.write_bytes(plistlib.dumps(metadata))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("field", choices=["version", "android", "fdroid", "msi", "msix", "macos"])
    parser.add_argument("--tag")
    parser.add_argument("--plist", type=Path)
    args = parser.parse_args()
    try:
        version = workspace_version()
        version_parts(version)
        if args.tag and release_version(args.tag) != version:
            raise ValueError(f"Tag {args.tag} must match workspace version v{version}")
        if args.field == "fdroid":
            path = ROOT / "apps/android/gradle.properties"
            path.write_text(fdroid_properties(path.read_text(encoding="utf-8"), version), encoding="utf-8")
        elif args.field == "macos":
            if args.plist is None:
                raise ValueError("Expected --plist for macOS bundle metadata")
            set_macos_version(args.plist, version)
        else:
            readers = {"version": str, "android": android_version_code,
                       "msi": msi_version, "msix": msix_version}
            print(readers[args.field](version))
    except ValueError as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
