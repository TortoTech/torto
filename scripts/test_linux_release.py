"""Validate both Linux package groups and simulated GitHub uploads offline."""
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from publish_linux_release import publication_plan
from release_assets import publish


class LinuxRelease(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directory = Path(tmp.name)

    def packages(self, version='0.12.0'):
        tag = 'v' + version
        for arch in ('amd64', 'arm64'):
            base = self.directory / f'Torto-{version}-linux-{arch}'
            lines = []
            for extension in ('deb', 'rpm', 'AppImage', 'flatpak', 'tar.gz'):
                file = Path(f'{base}.{extension}')
                data = file.name.encode()
                file.write_bytes(data)
                lines.append(f'{hashlib.sha256(data).hexdigest()}  {file.name}\n')
            Path(f'{base}.sha256').write_text(''.join(lines))
        return {'name': tag, 'tag_name': tag, 'prerelease': '-' in version,
                'draft': False, 'assets': [{'name': 'unrelated.zip'}]}

    @staticmethod
    def asset(file):
        return {'name': file.name, 'size': file.stat().st_size,
                'digest': 'sha256:' + hashlib.sha256(file.read_bytes()).hexdigest()}

    def test_beta_and_rc_preserve_the_full_version(self):
        for stage in ('beta', 'rc'):
            release = self.packages('0.12.0-' + stage + '.2')
            tag = release['tag_name']
            files = publication_plan(release, tag, self.directory)
            self.assertEqual(len(files), 12)
            self.assertTrue(all(tag[1:] in file.name for file in files))
            with self.assertRaises(ValueError):
                publication_plan(dict(release, prerelease=False), tag, self.directory)
            for file in files:
                file.unlink()

    def test_no_partial_or_unexpected_set(self):
        release = self.packages()
        extra = self.directory / 'PKGBUILD'
        extra.write_bytes(b'Arch recipe')
        with self.assertRaises(ValueError):
            publication_plan(release, release['tag_name'], self.directory)
        extra.unlink()
        for file in self.directory.glob('*-arm64.*'):
            file.unlink()
        with self.assertRaises(ValueError):
            publication_plan(release, release['tag_name'], self.directory)

    def test_corruption_or_conflicting_assets_block_every_upload(self):
        release = self.packages()
        tag = release['tag_name']
        package = self.directory / 'Torto-0.12.0-linux-arm64.tar.gz'
        release['assets'].append(dict(self.asset(package), digest='sha256:' + '0' * 64))
        with self.assertRaisesRegex(ValueError, 'differs'):
            publication_plan(release, tag, self.directory)
        package.write_bytes(b'broken')
        with self.assertRaisesRegex(ValueError, 'checksum mismatch'):
            publication_plan(release, tag, self.directory)

    def test_interrupted_release_resumes_and_verifies_before_returning(self):
        release = self.packages()
        tag = release['tag_name']
        files = publication_plan(release, tag, self.directory)
        self.assertTrue(all(p.suffix == '.sha256' for p in files[-2:]))
        release['assets'].extend(self.asset(file) for file in files[:8])
        pending = files[8:]
        uploaded = []

        def run(args, **kwargs):
            if args[1] == 'api':
                return subprocess.CompletedProcess(args, 0, json.dumps(release))
            self.assertEqual(args[:4], ['gh', 'release', 'upload', tag])
            self.assertNotIn('--clobber', args)
            file = Path(args[4])
            uploaded.append(file)
            release['assets'].append(self.asset(file))

        with patch('subprocess.run', side_effect=run), patch('subprocess.check_output',
                side_effect=lambda _: json.dumps(release)) as verify:
            publish(tag, self.directory, publication_plan)
            verify.assert_called_once()
            publish(tag, self.directory, publication_plan)
        self.assertEqual(uploaded, pending)


if __name__ == '__main__':
    unittest.main()
