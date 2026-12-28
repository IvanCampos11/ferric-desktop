# Architecture

Ferric Desktop is a Tauri 2 app: a Rust backend does all the work and a small
Svelte UI draws it. The server it talks to is
[Ferric](https://github.com/IvanCampos11/ferric). This page says where things
live and how to add to them without growing the core files. Read it before
opening a feature PR.

## Layout

| Path | Owns |
| --- | --- |
| `src-tauri/src/lib.rs` | Builds the app: plugins, state, tray, the list of commands. |
| `src-tauri/src/commands.rs`, `commands/` | Every function the UI can call (see "IPC rules"). |
| `src-tauri/src/state.rs` | `AppState`: what commands share (paths, settings, API client, installs, downloads). |
| `src-tauri/src/error.rs` | The one `Error` type that crosses to the UI. |
| `src-tauri/src/api/` | The server client: types, `ApiClient`, `/info` and capabilities (`serverinfo.rs`), problem reports. `contract_tests.rs` checks the types against `fixtures/api/`. |
| `src-tauri/src/auth.rs`, `pairing.rs` | Device pairing and the token in the OS keychain. |
| `src-tauri/src/library.rs`, `installs.rs` | Cached library and the local record of installed games. |
| `src-tauri/src/downloads/` | Queue, engine, chunk transfer, journal for resuming, free-space checks. |
| `src-tauri/src/lan/` | Getting chunks from other PCs on the network. |
| `src-tauri/src/launcher.rs`, `launcher/` | Starting and tracking games. `launcher/runner.rs` has the `Runner` trait. |
| `src-tauri/src/compat.rs`, `emulators/` | Wine/Proton detection, prefixes, emulator definitions and save paths. |
| `src-tauri/src/cloudsaves/`, `saves.rs` | Cloud save sync, conflicts, local backups, save locations. |
| `src-tauri/src/uploads/` | Admin uploads of new versions. |
| `src-tauri/src/import/`, `moves.rs`, `usage.rs`, `disk.rs` | Importing existing installs, moving installs, disk usage and free space. |
| `src-tauri/src/problems/` | Problem reports: redaction, hints, the local list, sending. |
| `src-tauri/src/settings.rs` | `settings.json`. New fields get a default so old files keep loading. |
| `src-tauri/src/tray.rs`, `tv.rs`, `gamepad.rs`, `notify.rs`, `autostart.rs` | Window and OS integration. |
| `src-tauri/src/fsutil.rs`, `paths.rs`, `hostenv.rs` | Atomic JSON files, folders, host environment. |
| `src-tauri/fixtures/api/` | Server responses the client has to keep understanding. |
| `src/lib/ipc.ts` | The only file that calls `invoke` or `listen`. |
| `src/lib/types.ts`, `src/lib/generated/` | Types shared with Rust. `generated/` is written by `cargo test`; don't edit it by hand. |
| `src/lib/state.svelte.ts` | App-wide reactive state and the list of views. |
| `src/views/`, `src/components/`, `src/tv/` | Pages, shared widgets, and the controller-driven TV mode. |
| `tests/` | Frontend unit tests (`npm test`). Rust unit tests sit next to the code. |

Each Rust module starts with a `//!` comment saying what it does and which
events it emits. Keep it up to date when the module changes.

## Rules for every change

- **Keep files focused.** Aim to stay under about 600 lines. When a file would
  pass that, split it first in its own PR with no behaviour change, then add
  the feature.
- **Refactors and features are separate PRs.** A refactor says "no behaviour
  change" and keeps the tests as they are.
- **Use the seams below** instead of adding another `if`/`match` in the middle
  of existing code.
- **Logic lives in Rust.** The UI shows state and sends requests; anything with
  rules (paths, hashing, retries, what a server supports) is a Rust module with
  tests.
- **Errors** go through `crate::error::Error`. The UI gets a short message and a
  kind; internal detail goes to the log, never to the screen or to reports
  without `problems::redact`.
- **Linux first.** Build and test on Linux. Windows and macOS code paths must
  compile but don't block a change.
- **Nothing deletes a player's files as a side effect of a read or a start-up.**
  Removing installs, saves or backups is an explicit command.

## IPC rules

The webview talks to Rust through Tauri commands and events only. It has no
filesystem, shell, opener or dialog permission of its own
(`src-tauri/capabilities/`).

- Commands are plain functions in `commands.rs` or a file under `commands/`,
  listed once in `lib.rs` (`generate_handler!`). Keep them thin: check the
  input, call the module that owns the rule, shape the result.
- `src/lib/ipc.ts` mirrors the commands one to one with typed wrappers.
  Components never call `invoke` themselves.
- Types that cross the boundary derive `ts_rs::TS` with `#[ts(export)]` and land
  in `src/lib/generated/` when you run `cargo test`. CI fails when the
  committed files are out of date.
- Events are named `area:thing` (`library:changed`, `problem:new`). The module
  that emits one says so in its `//!` comment, and `ipc.ts` has a typed `on`
  entry for it.
- Long work returns quickly and reports progress through events, so the window
  stays responsive.

## Adding a command

1. Write the logic in the module that owns the data, with a unit test.
2. Add the command to `commands.rs` (or a `commands/` file when that one is
   getting long) and to `generate_handler!` in `lib.rs`.
3. Add its input and output types with `TS` and run `cargo test` to write the
   generated types. Commit them.
4. Add the wrapper to `src/lib/ipc.ts`.

## Adding a view

1. Add `src/views/Name.svelte`. It reads and changes `app` from
   `state.svelte.ts` and calls `ipc.ts`; no direct `invoke`.
2. Add the name to `View` in `state.svelte.ts`, a nav entry and a branch in
   `App.svelte`.
3. A view for a server feature is only shown when the server lists the
   capability (next section).
4. Reachable with a keyboard. If it should work in TV mode, add the matching
   screen under `src/tv/`.

## Adding a feature that needs the server

The server announces what it can do in `GET /info` as capabilities. Old
servers must keep working with new clients, and new servers with old clients.

1. Add the name to `api::cap` in `serverinfo.rs` with a doc comment naming the
   endpoints. Names never change meaning.
2. Check `compat.has(cap::NAME)` before using the feature; show nothing or a
   short "this server doesn't support it" when it's missing.
3. Add the endpoints to `api/` and a fixture of the response under
   `src-tauri/fixtures/api/`. Register it in `contract_tests.rs` so a change to
   the types that breaks the server's answer fails a test.
4. Don't assume a field exists: new fields on server types have defaults.

## Adding a way to run games

`launcher/runner.rs` has the `Runner` trait: how to build the command for one
program, what to call it in reports, and (for Wine-based runners) the prefix
and its helper. `Native`, `Compat` (Wine/Proton) and `Emulator` implement it.

1. Implement `Runner` in `launcher/runner.rs` (or a new file there if it's big).
2. Choose it in `Plan::new` in `launcher.rs` by platform or setting. That is
   the only place that names runners; the rest of the launcher only sees the
   trait.
3. Detection of tools on the host belongs in `compat.rs` or `emulators/`, with
   tests that use fake folders.
4. Show the runner's name and version in problem reports through `info()`.

## Adding a setting

1. Add the field to `Settings` and `SettingsPatch` in `settings.rs` with a
   default. Existing `settings.json` files must still load.
2. Apply it in `commands/settings.rs` (validate there).
3. Add it to the Settings view.

## Data on disk

All files live in the app's config, data and cache folders (`state.rs`,
`paths.rs`).

- JSON state files (`settings.json`, `installs.json`, `library.json`,
  `cloud_saves.json`, …) are read with `fsutil::read_json_or_default` and
  written with `fsutil::write_json_atomic`, so a crash never leaves half a
  file. New fields have defaults; a file written by a newer version must not
  stop an older one from starting.
- Downloads keep a journal so they resume after a crash or reboot. Changing its
  format needs to keep reading the old one.
- The device token is in the OS keychain, never in a JSON file.
- Problem reports hold ids, not titles, and are redacted before they're stored
  or sent.

## Tests and CI

- `npm run check`, `npm test` and `npm run build` for the UI;
  `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and
  `cargo test --locked` for Rust, plus the check that `src/lib/generated` is
  current, the security audit and the release notes check.
- Add a test with the change. Download, launcher and cloud save code have
  fake-server and fake-folder tests to copy from.
- Releases are driven by PR labels and the PR description; see
  `.github/RELEASING.md`.
