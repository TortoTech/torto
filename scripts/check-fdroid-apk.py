"""Verify the F-Droid channel, version mapping and native payload in a release build."""
import argparse
import os
from pathlib import Path
import subprocess
import sys
import zipfile

from release_version import android_version_code, workspace_version

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('apk', type=Path)
parser.add_argument('--abi', required=True, choices=['arm64-v8a', 'x86_64'])
args = parser.parse_args()
tools = Path(os.environ['ANDROID_HOME']) / 'build-tools/36.0.0'
badging = subprocess.check_output([tools / 'aapt', 'dump', 'badging', args.apk], text=True)
version = workspace_version()
code = android_version_code(version) - int(args.abi == 'x86_64')
package = f"package: name='org.tortotech.torto' versionCode='{code}' versionName='{version}'"
if '-' in version or not badging.startswith(package):
    raise SystemExit(f"Expected stable {package}, got {badging.splitlines()[0]}")
if 'REQUEST_INSTALL_PACKAGES' in badging or 'application-debuggable' in badging:
    raise SystemExit('F-Droid builds must be non-debuggable and must not request APK installs')
with zipfile.ZipFile(args.apk) as apk:
    if f'lib/{args.abi}/libtorto_android.so' not in apk.namelist():
        raise SystemExit('Missing Torto native library')
    if not any(b'Updates are managed by F-Droid' in apk.read(name)
               for name in apk.namelist() if name.endswith('.dex')):
        raise SystemExit('Missing F-Droid update notice')
subprocess.run([sys.executable, str(Path(__file__).with_name('check-android-alignment.py')),
                args.apk, '--abi', args.abi], check=True)
print(f"Verified {package} for {args.abi}")
