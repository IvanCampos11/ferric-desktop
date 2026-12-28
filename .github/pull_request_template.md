## What this changes

<!-- For reviewers: what and why. Not shown in the release notes. -->

## Release notes

<!--
What users will read in the release. Write it for someone using Ferric Desktop,
not for a reviewer: what they can do now, or what stopped going wrong.
One or two sentences, optionally followed by a few bullets. Screenshots welcome.
Leave empty to use the PR title instead.

Labels decide where it goes:
  semver-major / semver-minor / semver-patch  -> version bump (exactly one, or none for no release)
  highlight      -> shown in full near the top of the release
  feature, bug, security, performance, docs   -> section in the notes
  chore, dependencies, refactor, ci, test     -> folded into "Maintenance"
  skip-changelog -> left out entirely
-->

## Upgrade notes

<!-- Anything people must do when upgrading: renamed settings, migrations, breaking changes. Leave empty if none. -->

## Checklist

<!-- Delete lines that don't apply. See docs/ARCHITECTURE.md. -->

- [ ] Refactors and features are in separate PRs; a refactor says "no behaviour change"
- [ ] No file grows past ~600 lines (split first, in its own PR)
- [ ] New commands are in `lib.rs` and `src/lib/ipc.ts`, and `src/lib/generated` is current
- [ ] Features that need the server check a capability first, with a fixture in `src-tauri/fixtures/api/`
- [ ] New game runners implement `Runner`; new settings have defaults
- [ ] Tests added or updated
