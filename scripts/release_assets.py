"""Check and publish a complete platform's installers without replacing existing downloads."""
import hashlib
import json
import subprocess
from release_version import ROOT, release_version

REPOSITORY = 'TortoTech/torto'


def sha256(file):
    digest = hashlib.sha256()
    with file.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
    return digest.hexdigest()


def publication_plan(release, tag, directory, checksums):
    """Each checksum file lists the installers in its group, in packaging order."""
    prerelease = '-' in release_version(tag)
    if (release.get('tag_name') != tag or release.get('name') != tag or
            release.get('draft') is not False or release.get('prerelease') is not prerelease):
        raise ValueError('Expected a published release named after its tag with the matching prerelease flag')
    names = [name for group in checksums.values() for name in group] + list(checksums)
    if {file.name for file in directory.iterdir()} != set(names):
        raise ValueError('Expected exactly the installers and checksums for ' + tag)
    digests = {}
    for name in names:
        file = directory / name
        if file.is_symlink() or not file.is_file() or not file.stat().st_size:
            raise ValueError('Invalid release attachment: ' + name)
        digests[name] = sha256(file)
    for manifest, group in checksums.items():
        expected = ''.join(f'{digests[name]}  {name}\n' for name in group)
        if (directory / manifest).read_text(encoding='utf-8') != expected:
            raise ValueError('Installer checksum mismatch: ' + manifest)

    # Detect all conflicts before the first upload. An interrupted operation can
    # resume with the same files, but must not replace a cached installer.
    pending = []
    for name in names:
        file = directory / name
        matches = [asset for asset in release['assets'] if asset['name'] == name]
        if not matches:
            pending.append(file)
        elif (len(matches) != 1 or matches[0].get('digest') != 'sha256:' + digests[name] or
              matches[0].get('size') != file.stat().st_size):
            raise ValueError('Existing release attachment differs; publish a new version: ' + name)
    return pending


def publish(tag, directory, plan, *, create_from_notes=False):
    version = release_version(tag)
    command = ['gh', 'api', f'repos/{REPOSITORY}/releases/tags/{tag}']
    existing = subprocess.run(command, text=True, capture_output=True)
    if existing.returncode and '(HTTP 404)' in existing.stderr:
        notes = ROOT / 'docs' / 'releases' / f'{tag}.md'
        if '-' in version or (create_from_notes and notes.is_file()):
            options = ['--notes-file', str(notes)] if notes.is_file() else ['--notes', '']
            if '-' in version:
                options += ['--prerelease', '--latest=false']
            # Another platform can create the same release while this one builds.
            subprocess.run(['gh', 'release', 'create', tag, '--repo', REPOSITORY,
                            '--verify-tag', '--title', tag, *options], check=False)
            existing = subprocess.run(command, text=True, capture_output=True)
    existing.check_returncode()
    pending = plan(json.loads(existing.stdout), tag, directory)
    for file in pending:
        subprocess.run(['gh', 'release', 'upload', tag, str(file), '--repo', REPOSITORY], check=True)
    if pending and plan(json.loads(subprocess.check_output(command)), tag, directory):
        raise ValueError('Incomplete release attachments after upload')
    print(f'Release attachments verified for {tag}, uploaded {len(pending)} missing files')
