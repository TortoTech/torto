#!/usr/bin/env python3
"""Attach the signed Android split set to a published release."""
import argparse
from pathlib import Path
import release_assets
from release_version import release_version


def publication_plan(release, tag, directory):
    version = release_version(tag)
    names = [f'Torto-{version}-android-{abi}.apk' for abi in ('arm64-v8a', 'x86_64')]
    checksums = {name + '.sha256': [name] for name in names}
    pending = release_assets.publication_plan(release, tag, directory, checksums)
    # Checksums first; the Gitee mirror waits for the entire set in either case.
    return sorted(pending, key=lambda file: (not file.name.endswith('.sha256'), file.name))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tag')
    parser.add_argument('--directory', type=Path, default=Path('dist/android'))
    args = parser.parse_args()
    release_assets.publish(args.tag, args.directory, publication_plan)


if __name__ == '__main__':
    main()
