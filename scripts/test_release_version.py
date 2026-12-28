import plistlib
import tempfile
import unittest
from pathlib import Path

import release_version as release


class ReleaseVersionTest(unittest.TestCase):
    def test_numeric_packages_order_prereleases_and_upgrade_legacy_stable(self):
        versions = ['0.11.0', '0.11.1-beta.1', '0.11.1-beta.2',
                    '0.11.1-rc.1', '0.11.1', '0.12.0-beta.1', '1.0.0-beta.1']
        android = [release.android_version_code(version) for version in versions]
        msi = [tuple(map(int, release.msi_version(version).split('.'))) for version in versions]
        self.assertEqual(sorted(set(android)), android)
        self.assertEqual(sorted(set(msi)), msi)
        self.assertGreater(android[1], 11000)
        self.assertGreater(msi[1], (0, 11, 0))

    def test_fdroid_stable_tag_matches_gradle_code(self):
        version = release.workspace_version()
        if release.version_parts(version)[-1] == 99:
            text = (release.ROOT / 'apps/android/gradle.properties').read_text(encoding='utf-8')
            self.assertEqual(text, release.fdroid_properties(text, version),
                             "Run python3 scripts/release_version.py fdroid before tagging")
        sample = 'other=value\nfdroidVersionCode=1200099\n'
        self.assertEqual(release.fdroid_properties(sample, '0.12.1'),
                         'other=value\nfdroidVersionCode=1200199\n')
        for bad in ('', sample * 2):
            with self.assertRaises(ValueError):
                release.fdroid_properties(bad, '0.12.1')

    def test_macos_bundle_keeps_numeric_metadata_and_exact_prerelease(self):
        with tempfile.TemporaryDirectory() as temp:
            info = Path(temp) / 'Info.plist'
            info.write_bytes(plistlib.dumps({'CFBundleIdentifier': 'org.tortotech.torto'}))
            release.set_macos_version(info, '0.11.0-beta.1')
            metadata = plistlib.loads(info.read_bytes())
            self.assertEqual(metadata['TortoVersion'], '0.11.0-beta.1')
            self.assertEqual(metadata['CFBundleShortVersionString'], '0.11.0')
            self.assertEqual(metadata['CFBundleVersion'], '0.11.0')

    def test_tag_and_store_validation(self):
        self.assertEqual(release.release_version('v0.11.0-beta.1'), '0.11.0-beta.1')
        for tag in ['0.11.0-beta.1', 'v0.11.0-beta', 'v0.11.0-beta.01', 'v0.11.0-beta.50']:
            with self.assertRaises(ValueError):
                release.release_version(tag)
        self.assertEqual(release.msix_version('0.11.0'), '1.0.11000.0')
        with self.assertRaises(ValueError):
            release.msix_version('0.11.0-beta.1')
