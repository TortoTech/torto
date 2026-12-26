#!/usr/bin/env python3
"""Attach the tested Linux preview packages to their GitHub release."""
import argparse
import os
from pathlib import Path
import release_assets
from release_version import release_version


def publication_plan(release, tag, directory):
    version = release_version(tag)
    checksums = {}
    for arch in ('amd64', 'arm64'):
        base = f'Torto-{version}-linux-{arch}'
        checksums[base + '.sha256'] = [
            base + '.' + ext for ext in ('deb', 'rpm', 'AppImage', 'flatpak', 'tar.gz')
        ]
    return release_assets.publication_plan(release, tag, directory, checksums)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tag')
    parser.add_argument('--directory', type=Path, default=Path('dist/linux'))
    args = parser.parse_args()
    release_assets.publish(args.tag, args.directory, publication_plan,
                           create_from_notes=os.environ.get('GITHUB_EVENT_NAME') == 'push')
