# Gitee release mirror

`Sync releases to Gitee` copies published stable and RC builds from GitHub
`TortoTech/torto` to Gitee `TortoTech/torto`. It runs after successful Windows,
macOS or Android tag builds and on published/edited release events. Manual macOS
and Android rebuilds call the same workflow under the same concurrency group.
Beta releases stay on GitHub. The workflow skips beta tags on publication, edits,
and manual rebuilds. The script also excludes them when resolving a build commit,
before any uploads, tag pushes or retention cleanup. Ordinary branch builds
without a matching release are skipped. The workflow must be on GitHub `main`
before automatic triggers or manual dispatch become available.

Configure GitHub Actions repository secret `GITEE_TOKEN` with a Gitee personal
token that can manage release attachments, including deletion. No token is shipped in
Torto. The workflow uses GitHub's built-in read-only token for source metadata.

Before any Gitee writes, the script requires the MSI, both macOS DMGs and their
SHA-256 files. Automatic runs skip incomplete releases; a later successful build
triggers another check. Manual runs fail if attachments are incomplete.

The exact GitHub tag is pushed without force (an existing tag must reference the
same commit). Release title and body are copied without rewriting their links.
Linux preview packages and checksums (`Torto-<version>-linux-*`) stay on GitHub.
The mirror skips these files before download and verification. All other release
attachments are mirrored, including any additional files.
Existing matching attachments are reused and verified by size and SHA-256;
missing ones are uploaded. Three attempts reconcile remote state after failures,
including lost upload responses. Conflicting attachment names/sizes or tag
commits fail explicitly.
Gitee can expose a partial release while files upload; clients must not assume
`latest` has all files until synchronization finishes.
After all source attachments pass verification, `torto-update.json` is published
as the completion marker with the Windows installer's version, size and SHA-256.
Clients reject mirrors without this marker or whose marker does not match the
release tag and installer name. The manifest contains no credentials.

## Attachment retention

The workflow passes `--keep-releases 3`. Among mirrored releases and the incoming
tag, the three most recently published on GitHub share one window across stable,
RC and historically mirrored Beta builds. An edit or rebuild of an older tag
cannot push a newer release out of the window. A sync targeting a tag outside the window is skipped.

Before uploading, the script verifies missing inputs, then removes expired Gitee
attachments starting with the oldest release. It removes generated update
manifests before installers and checks the remaining file list after deletion.
Only known Torto packages, signatures and checksums with matching GitHub names,
sizes and recorded SHA-256 digests are eligible alongside those manifests.
Custom uploads and unmatched files are preserved. The workflow keeps release
records, notes, tags, generated source archives and all GitHub assets.
Cleanup can free space even if a later upload fails. Retrying rechecks the
remote files and resumes. A denied deletion fails the sync.

Use the manual workflow's `dry_run` option to preview the retained tags, file
names and byte counts without writes. The CLI only enables retention when
`--keep-releases` is supplied. A count limit does not guarantee a particular
amount of free space.

The Windows updater downloads GitHub installers through the Release Asset API
using the numeric asset ID from the existing update-check response and
`Accept: application/octet-stream`. No extra metadata lookup or client token is
needed. Failed or invalid downloads fall back to the ordinary GitHub release
URL, then to the same version and filename on Gitee. Every source must match
the selected installer's size and SHA-256. If only Gitee's release check
succeeds, its verified attachment remains the primary source, with the ordinary
GitHub release URL as fallback; no GitHub asset ID is guessed.

To retry a recent stable or RC version, use Actions → Sync releases to Gitee
→ Run workflow and enter its tag or `latest` for the latest stable version.

Local read-only validation (Node.js 22+):

```sh
node --test scripts/sync-gitee-release.test.mjs
node scripts/sync-gitee-release.mjs --tag latest --keep-releases 3 --dry-run
```

The script does not modify the desktop updater; Gitee update-source fallback is a
separate change. Gitee upload permissions/quotas and public visibility still
apply. Logs omit authentication headers and API response bodies.
