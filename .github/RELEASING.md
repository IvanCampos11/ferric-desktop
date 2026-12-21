# Releasing Ferric Desktop

Releases are automatic. You pick the version bump with a PR label and write
the release notes in the PR description; CI does the rest.

## The flow

```
feature PR ──merge──▶ dev ──▶ v0.2.0-rc.1   pre-release
feature PR ──merge──▶ dev ──▶ v0.2.0-rc.2
dev ──────── merge ─▶ main ─▶ v0.2.0        stable release
```

1. **Branch from `dev` and open a PR into `dev`** with one version label:
   `semver-major`, `semver-minor` or `semver-patch`. No label means merging
   won't cut a release (fine for chores, CI and docs).
2. **Fill in "Release notes"** in the PR description. The *PR release notes*
   check previews how the entry will look.
3. **Merge.** A pre-release tag `vX.Y.Z-rc.N` is created and the Release
   workflow builds the installers and a GitHub pre-release.
4. **When dev is ready, open a PR from `dev` into `main`** (no label needed)
   and merge it. The pending version is released as stable `vX.Y.Z`. That
   PR's "Release notes" become the release's introduction.

Hotfix: a PR straight into `main` with `semver-patch` releases `vX.Y.(Z+1)`.
Merge `main` back into `dev` afterwards.

## Labels that shape the notes

| Label | Effect |
| --- | --- |
| `highlight` | Shown in full under **Highlights** at the top. |
| `breaking` / major | **Breaking changes** |
| `feature`, `enhancement` / minor | **New** |
| `bug`, `fix` / patch | **Fixes** |
| `security`, `performance`, `documentation` | Their own sections |
| `chore`, `dependencies`, `refactor`, `test`, `ci`, `build` | Folded into **Maintenance** |
| `skip-changelog` | Left out |

Anything in a PR's **Upgrade notes** section is collected under
**Before you upgrade** at the top of the release.

## What each release publishes

A GitHub release with generated notes, `SHA256SUMS` and:

- **Linux** (built on Ubuntu 22.04 for wide glibc compatibility): `.deb`,
  `.rpm` and `.AppImage`. All three are signed, and `latest.json` lists each
  under its own key (`linux-x86_64-deb`, `-rpm`, `-appimage`) so an install
  only updates to its own kind of file. `.github/scripts/updater_manifest.py`
  writes it (tested in CI).
- **Windows:** an NSIS installer (`*-setup.exe`). MSI is skipped because WiX
  rejects pre-release versions like `-rc.1`.
- **Arch / CachyOS:** not built by CI; use `packaging/arch/PKGBUILD`
  (`FERRIC_GIT=1 makepkg -si` builds the tagged release).

macOS isn't built: macOS runners cost 10x the Actions minutes on a private
repo and the app would need signing. Add a `macos-latest` row to the matrix
in `release.yml` to turn it on.

The app's version comes from the tag: release builds stamp it into
`package.json`, `src-tauri/tauri.conf.json` and `src-tauri/Cargo.toml`
first. The committed versions are only used for local builds.

## How it's wired

- `auto-tag-release.yml` runs on every push to `dev`/`main`, finds the merged
  PR, works out the next tag (`.github/scripts/next_version.py`), pushes it
  and starts `release.yml`. No personal access token is needed.
- Branches are deleted automatically after their PR is merged.
- Dependabot only opens **security** PRs (Rust and npm) (labelled `security` +
  `semver-patch`). Routine version updates are off.

## Trying the notes locally

```sh
python3 .github/scripts/release_notes.py --repo <owner>/ferric-desktop --tag v0.2.0
python3 .github/scripts/release_notes.py --repo <owner>/ferric-desktop --pr 12
```
