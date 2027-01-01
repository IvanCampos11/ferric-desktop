# ferric-desktop

The desktop client for Ferric, a self-hosted game platform. Pair it with your
server, browse your library, and install, update, verify and play games.

Built with [Tauri 2](https://v2.tauri.app): a Rust backend does all the work, and
a small Svelte UI renders it. **Linux is the main platform.** Windows and macOS
builds work, but only run native games.

## Features

- **Device pairing.** Enter a short code in your browser. The app never sees your
  password, and the token is stored in the OS keychain.
- **Library.** Cover art, search, and offline mode. Installed games still play when
  the server is down.
- **Favourites and collections** (when the server has them). Favourites stay at
  the top of the sidebar, you can group games into your own collections, and
  both follow you to your other devices. Changes made offline are sent later.
  Sort the library by name, recently played, recently added, size or playtime.
- **Fast, safe downloads.** Chunks download in parallel and each SHA-256 is checked
  before it's written. Downloads pause and resume, and survive a crash or reboot.
- **Delta updates.** Only changed chunks are downloaded.
- **Downloads from other PCs on your network.** When another Ferric on the
  same local network has the exact version installed, chunks and packs come
  from it instead of the server, each one checked against the server's
  manifest hash. A PC that sends bad data or stalls isn't used again for that
  download, and its blobs come from the server. The Downloads page shows how
  much came from the network and how much from the server. Both directions can
  be turned off under Settings → Local network (both on by default), with an
  upload speed limit and a fixed port for sharing. Firewalls need to allow UDP
  47652 (finding PCs) and the sharing TCP port in both directions.
- **Verify / repair.** Every file is re-hashed and bad chunks are re-downloaded.
- **Automatic game updates** (off by default; Settings → Game updates, or per
  game on its page), optionally only between two times of day, which may cross
  midnight. They do exactly what **Update** does, so files the new version
  drops are deleted and, when the server can't say what changed, every file
  that isn't part of the game (mods too); saves in known save locations are
  kept. One game at a time, and only while nothing else is downloading or
  uploading and no game is running. Pinned and rolled-back versions,
  unfinished downloads, unsettled cloud saves, older versions and other
  platforms' builds are left alone, and a version you paused or removed, or
  that failed, isn't started again on its own. An update already under way
  finishes even if the window closes.
- **Download speed limit** (Settings → Library), for server and LAN downloads
  together; 0 is no limit, the lowest limit is 64 KB/s, and changes apply to
  the running download.
- **Beta channel opt-in and rollback** to any older version. Picking an older
  version pins it.
- **Play.** Ferric keeps track of a running game even if you close and
  reopen it: the game's processes are recognised (by a `FERRIC_GAME_ID`
  variable they inherit, the install folder, or the Wine prefix), so Stop keeps
  working and playtime and cloud saves are still handled when the game exits.
  The setup command runs on first launch. Playtime is reported per
  session (queued while offline) and the game page shows the server's totals
  across all your devices.
- **Launch options**, per game, on its page: extra arguments, environment
  variables and, on Linux, MangoHud and GameMode (when `mangohud` /
  `gamemoderun` are on `PATH`; if one disappears, the game starts without it).
  No shell is involved: arguments are split at spaces, with `"..."` or `'...'`
  to keep spaces together and backslashes left as they are. Variables are one
  `NAME=value` per line, the value taken literally. They apply however the game
  is started (window, tray, TV mode), natively, through Proton/Wine or with an
  emulator (Flatpak emulators don't get MangoHud or GameMode), but not to the
  setup command. They stay on this PC.
- **Cloud saves** (when the server enables them). Saves sync before each launch
  and upload after the game exits. If they changed on two devices, you pick
  which to keep. Local saves are backed up before a cloud version replaces
  them.
- **Windows games on Linux.** A game with only a Windows build installs and plays
  like any other, through Proton. Ferric uses
  [umu-launcher](https://github.com/Open-Wine-Components/umu-launcher) when it's
  installed, which runs Proton in the Steam Linux Runtime with protonfixes keyed
  to the game's Steam app ID. Otherwise it runs Proton directly, or falls back
  to Wine. It finds Proton builds from Steam, ProtonUp-Qt and distro packages
  (GE-Proton is preferred), with a default in Settings and a per-game override.
- **Uploads (admins).** Admins get an Upload tab for sending a game version
  from this computer to the server, as a new game or a new version of an
  existing one. The client builds the version's manifest exactly as the
  server indexes folders, and the server answers with the chunks and packs
  its storage doesn't already have, so a re-upload sends nothing and a patch
  sends only what changed. Blobs go up three at a time. If the app closes or
  the connection drops, Resume asks the server what's still missing.
  Resuming is refused if any local file changed since the upload started.
- **Import an existing install.** Already have a game from your server
  installed somewhere else (Lutris, an old copy)? On its page, *Use existing
  install…* finds Lutris installs or lets you pick a folder. Ferric compares
  the folder with every version on the server, refuses folders that aren't
  that game (or are too broad, like your home folder), and shows what it would
  download and remove. On import it keeps the folder in place or moves it into
  the library (same drive only), copies Windows saves out of the old Wine
  prefix into Ferric's own (never overwriting anything), and runs *Verify
  files*: every file is checked against the server and fixed, and files that
  aren't part of the game are removed. Then Ferric manages it like any other
  install.
- **Console games (emulators).** Versions for Switch, GameCube, Wii, NES,
  SNES, N64, Game Boy (Color/Advance), DS, Genesis, PlayStation 1/2 and PSP
  play through an emulator: Eden or Ryujinx (Switch), Dolphin (GameCube/Wii),
  RetroArch (the retro systems and PS1, with the right core), PPSSPP,
  DuckStation and PCSX2. Ferric finds them on `PATH` or as Flatpaks, or you
  pick the program under Settings → Emulators. To upload one, use **Upload →
  Choose game file…** and pick the ROM / ISO: only it (and a disc's `.cue`/`.bin`,
  `.gdi` or `.m3u` files) is uploaded, and the form asks for the title ID. Cloud saves use each emulator's own layout: Eden's save
  folder for the game's title ID, Dolphin's GCI memory-card files and Wii save
  folders, RetroArch's `saves/<game>.*`, PPSSPP's `SAVEDATA`. Most need the
  game's **title ID** set on the server. Ryujinx, DuckStation and PCSX2
  saves stay local for now (their saves aren't stored per game).
- **Tray icon and background mode.** The tray menu opens Ferric, launches one
  of the last five games you played, shows the active download's progress,
  pauses or resumes all downloads, and quits. Closing the window keeps Ferric
  running in the tray (Settings → Background → *Keep running in the tray when
  closed*), so downloads continue and running games stay tracked. *Quit* stops
  downloads after saving their progress (they resume where they stopped) and
  exits; a game that's still running is picked up again on the next start, as
  before. Optional: *Start with the system*, and *Start minimized in the tray*
  (every start, including at login). Opening Ferric again while it runs shows its window.
  On Linux the tray needs `libayatana-appindicator` (Debian/Ubuntu:
  `libayatana-appindicator3-1`, Fedora: `libayatana-appindicator-gtk3`, Arch:
  `libayatana-appindicator`); the AppImage bundles it. Without it there's no
  tray and closing the window quits. GNOME shows tray icons only with the
  AppIndicator extension; without it, start Ferric again from the app menu to
  bring the window back.
- **TV mode.** A fullscreen library for a TV, Steam Deck or handheld, driven
  with a controller or the keyboard: big cover rows (Favourites, Recently played,
  Installed, All games, Consoles), a game page with Play / Install / Update /
  Uninstall and download progress, and a Start menu with downloads, *Start in
  TV mode* and *Exit TV mode*. Open it with the *TV mode* button at the top,
  Settings → TV mode → *Start in TV mode*, or by starting Ferric with `--tv`
  (handy as a non-Steam game entry in Steam). Controls: D-pad or left stick
  to move, A to select, B to go back, Start (☰) for the menu, LB/RB to jump
  between rows; on a keyboard, the arrow keys, Enter, Esc (also opens the menu
  on the home screen), F1 for the menu and Page Up/Down. While a game runs,
  the controller belongs to the game; Ferric comes back to the front when it
  exits. Controllers are read natively (gilrs) while TV mode is on, so they
  keep working after a game exits even if the window didn't get focus back;
  the webview's Gamepad API is used as well. On Linux your user needs read
  access to `/dev/input/event*` (the usual `input` group or a udev rule).
- **Save locations.** PCGamingWiki paths are resolved and can be opened in one
  click. For a Windows build running through Proton, the *Windows* save
  locations are used, resolved inside the game's prefix (`{appdata}` →
  `…/pfx/drive_c/users/steamuser/AppData/Roaming`), with Windows-style
  case-insensitive matching.

## Download

Installers are attached to every [release](https://github.com/IvanCampos11/ferric-desktop/releases):
the newest stable one is marked **Latest**; pre-releases (`-rc.N`) are test builds.

| System | File |
| --- | --- |
| Windows 10 / 11 (64-bit) | `Ferric_<version>_x64-setup.exe` (stable releases also have an `.msi`) |
| Debian / Ubuntu | `Ferric_<version>_amd64.deb` |
| Fedora / openSUSE | `Ferric-<version>-1.x86_64.rpm` |
| Any Linux | `Ferric_<version>_amd64.AppImage` |
| Arch / CachyOS | build the package below |

Check a download with `sha256sum -c SHA256SUMS` (or `Get-FileHash` on Windows).

### Updates

Ferric checks GitHub for a newer **stable** release when it starts and every
six hours, and shows a bar at the top when there is one (also Settings →
Updates → Check for updates). **Update and restart** downloads it, checks its
signature against the key built into the app, installs it and restarts.
Downloads in progress resume afterwards. Pre-releases are only offered if
you tick *Get pre-releases* under Settings → Updates; that channel always
offers the newest build, stable or test.

- **Windows** and the **AppImage** update themselves.
- **.deb** and **.rpm** installs update themselves too. The package is
  downloaded and signature-checked like the others, then installed with
  `dpkg -i` / `rpm -U` through `pkexec`, so the system asks for your
  password once. That needs polkit (`pkexec`); without it, or if you close
  the prompt, the bar offers the download page. There is no apt/dnf
  repository, so `apt upgrade` won't offer new versions: Ferric does.
- **Arch** installs (the AUR package, or a build from source), **Flatpak** and
  **Snap** can't replace themselves: the bar says so and links to the download
  page (on Arch, `paru -Syu` / `yay` picks up new versions from the AUR below).
- Versions before 0.3.0 can't update themselves: install 0.3.0 once by hand.
  A .deb/.rpm installed before package updates existed also needs one manual
  install of the first release that has them.

**Settings → Updates → Install updates automatically** (on by default)
downloads new versions in the background. The AppImage and Windows installs
then install and restart on their own once no game is running, nothing is
downloading or uploading and you aren't using the window (or when you quit).
For a .deb/.rpm Ferric never opens a password prompt out of the blue: it tells
you the update is ready and installs when you choose **Restart to update**.

Release builds are signed with the key in the `TAURI_SIGNING_PRIVATE_KEY` /
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD` repository secrets; the release workflow
publishes `latest.json` next to the installers. **Keep a backup of that key**:
without it, installed copies can't be updated automatically any more.

### Installing on Windows

1. Download `Ferric_<version>_x64-setup.exe` from the release and run it. It
   installs for your user only, so it doesn't need administrator rights.
2. The installer isn't code-signed yet, so Windows SmartScreen may say
   *"Windows protected your PC"*. Click **More info → Run anyway**.
3. Ferric needs Microsoft Edge WebView2, which Windows 10 and 11 already have;
   the installer fetches it if it's missing.
4. Start **Ferric** from the Start menu and pair it with your server.

On Windows, Ferric runs games that have a Windows build. Updates: install the
newer release over the old one; your library and settings are kept.
Uninstall from **Settings → Apps**.

## Installing on Arch / CachyOS

**From the AUR (prebuilt, updates with the rest of your system; coming soon, not published yet):**

```sh
paru -S ferric-desktop-bin     # or: yay -S ferric-desktop-bin
```

The release workflow updates `ferric-desktop-bin` on every stable release
(template: [packaging/aur/PKGBUILD.in](packaging/aur/PKGBUILD.in)), so
`paru -Syu` keeps Ferric current.

**Or build from source:**

A native package builds with `makepkg` from [packaging/arch/PKGBUILD](packaging/arch/PKGBUILD):

```sh
cd packaging/arch
makepkg -si            # packages this checkout, uncommitted changes included
FERRIC_GIT=1 makepkg -si   # or the v$pkgver tag from GitHub (bump pkgver first)
```

It installs `/usr/bin/ferric-desktop`, a desktop entry and icons, and pulls in
`webkit2gtk-4.1` and `xdg-desktop-portal`. Optional: your desktop's portal
backend (`xdg-desktop-portal-kde` on Plasma), KWallet or GNOME Keyring for the
sign-in token, `libayatana-appindicator` for the tray icon, and `umu-launcher` /
`proton-ge-custom` for Windows games.
Remove it with `sudo pacman -R ferric-desktop`; your data stays in
`~/.local/share/dev.ferric.desktop`.

## Development

Prerequisites: Rust (1.84+), Node 20+, and the
[Tauri system dependencies](https://v2.tauri.app/start/prerequisites/) for your OS.
On Linux that means `webkit2gtk-4.1` and `libudev` (for controllers), plus a Secret Service provider (GNOME
Keyring or KWallet) for token storage.

```sh
npm install
npm run tauri dev     # run the app with hot reload
npm run tauri build -- --config '{"bundle":{"createUpdaterArtifacts":false}}'
                      # installers into src-tauri/target/release/bundle (unsigned for the updater)

cd src-tauri && cargo test   # Rust tests, including end-to-end download tests
npm run check                # type-check the UI
npm test                     # UI logic tests (TV mode navigation), Node's built-in runner
```

## How it's organized

The rule is: **logic lives in Rust; the UI only renders state and calls commands.**

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the module map and how to add a command, view, runner or server-backed feature.

```
src-tauri/src/
  lib.rs           App setup: plugins, the ferric:// protocol, the command list
  commands.rs      Every command the UI can call (thin; mirrors src/lib/ipc.ts)
  state.rs         AppState: settings, session, install DB, queue; file locations
  auto_update/     Which installed games update on their own, and when
  api/             HTTP client and wire types for /api/v1/client
  pairing.rs       Pair flow: start, poll in background, save token
  auth.rs          OS keychain read/write
  library.rs       Version selection (native first, then Windows via Proton), per-game status
  compat.rs        Proton/umu/Wine detection, runner choice, prefix layout
  downloads/
    mod.rs         Queue + worker, progress events, choosing install/update/verify
    engine.rs      The install/update/verify/repair routine (read its header)
    transfer.rs    Download pipeline: parallel fetchers → parallel disk writers
    limit.rs       The download speed limit
    journal.rs     Resume journal of verified chunks
    e2e_tests.rs   Engine tests against a mock server
  lan/
    mod.rs         Sharing on/off, finding peers for a download, kept manifests
    proto.rs       Discovery messages, per-version keys and proofs
    server.rs      Answers discovery and serves blobs (read-only HTTP)
    peers.rs       Discovery and fetching from peers, with verification
    share.rs       Blob index of an installed version; packs rebuilt from files
    tests.rs       Two clients on loopback: proofs, tampering, server fallback
  installs.rs      installs.json + install-folder ownership markers
  uploads.rs       Admin uploads: server-identical manifest, missing-blob sending, resume
  launcher.rs      Launch/stop games (native or through compat), setup command, playtime
  launch_options/  Per-game arguments, variables, MangoHud and GameMode
  playtime.rs      Adds a finished session to the cached playtime until the next refresh
  notify.rs        Desktop notifications while the window is in the background
  tray.rs          Tray icon and menu, hide-on-close, Quit
  tv.rs            TV mode: --tv argument, start setting, fullscreen
  gamepad.rs       Native controller reading for TV mode (gilrs), sent as tv:pads
  autostart.rs     "Start with the system" login entry
  saves.rs         PCGamingWiki path variables → real paths (native or inside a prefix)
  cloudsaves.rs    Cloud saves: snapshot zips, fingerprints, sync/conflict logic
  artwork.rs       ferric:// protocol: authenticated, cached cover/banner images
  paths.rs         Validation for every server-supplied path
  fsutil.rs        Atomic JSON writes, positional writes, range hashing
  disk.rs          Free space on the disk that holds a folder

src/
  lib/ipc.ts       Typed wrappers for every command and event
  lib/types.ts     TypeScript mirrors of the Rust types (some re-exported from lib/generated)
  lib/generated/   Types generated from the Rust IPC types with ts-rs; don't edit by hand
  lib/state.svelte.ts  Global UI state, toasts, artwork URLs
  views/           Pair, Setup (first run), Library, GameDetail, Downloads, Settings
  tv/              TV mode: screens, gamepad polling, spatial focus (spatial.ts)

tests/             Node tests for the UI's pure logic (npm test)
```

**Adding a feature** usually means: write the logic in a Rust module, expose it in
`commands.rs` and register it in `lib.rs`, add a wrapper in `src/lib/ipc.ts`,
then call it from a view.

**Generated types.** Types that cross the IPC boundary are moving from hand-written
interfaces in `src/lib/types.ts` to types generated from the Rust structs with
[ts-rs](https://github.com/Aleph-Alpha/ts-rs). To move one: derive `ts_rs::TS` and add
`#[ts(export)]` next to its `Serialize`, run `cargo test` in `src-tauri` (it writes
`src/lib/generated/`), commit the output and re-export the type from `types.ts`. CI
fails when the committed files differ from what `cargo test` writes. `u64`/`i64` fields
become `bigint`, so mark them `#[ts(type = "number")]`.

**Events** (Rust → UI): `downloads:progress`, `downloads:finished`,
`library:changed` (refetch), `session:expired`, `pair:finished`, `game:error`,
`tray:open-game` (a game started from the tray needs its page), `tv:enter`
(another launch asked for TV mode).

### Where data lives

| What | Where |
|---|---|
| Settings | `<config dir>/dev.ferric.desktop/settings.json` |
| Launch options per game | `<data dir>/dev.ferric.desktop/launch_options.json` |
| Automatic update choice per game, and versions not to retry | `<data dir>/dev.ferric.desktop/auto_update.json` |
| Installed games, library cache, queued playtime, resume journals | `<data dir>/dev.ferric.desktop/` |
| Artwork cache | `<cache dir>/dev.ferric.desktop/artwork/` |
| Wine/Proton prefixes (one per Windows game; holds its saves) | `<data dir>/dev.ferric.desktop/prefixes/<slug>-<hash>/pfx` |
| Output of the last launch, per game | `<data dir>/dev.ferric.desktop/logs/<game folder>.log` |
| Cloud save sync state (`synced_id`, fingerprint per game) | `<data dir>/dev.ferric.desktop/cloud_saves.json` |
| Local saves backed up before a cloud restore (last 3 per game) | `<data dir>/dev.ferric.desktop/save-backups/<hash>/` |
| Unfinished uploads started here (to resume) | `<data dir>/dev.ferric.desktop/uploads/` |
| Manifests of installed versions, for sharing on the network | `<data dir>/dev.ferric.desktop/lan/` |
| Extra Proton builds (optional) | `<data dir>/dev.ferric.desktop/compatibilitytools.d/` |
| Client token | OS keychain, service `dev.ferric.desktop`, one entry per server URL |
| Games | `~/Games/Ferric/<slug>/` by default (configurable) |

## Security model

- **The token never reaches JavaScript.** All API calls, including artwork via
  the `ferric://` protocol, are made from Rust. The pairing poll token stays in
  Rust too.
- **The webview has almost no permissions** (`capabilities/default.json`): only
  the app's own commands and event listening. There's no filesystem, shell,
  opener or dialog access from JS. URLs and folders are opened by Rust commands
  that take IDs, not paths. Desktop notifications are sent from Rust too.
- **Strict CSP:** scripts only from the app bundle, and the IPC is the only
  network access.
- **Server input is untrusted.** Manifest paths, `removed` paths and launch
  commands are validated: no absolute paths, `..`, drive letters or reserved
  Windows names. Symlinks are never followed. Chunk sizes and counts are checked
  against the manifest, and every chunk's hash is verified before it touches
  disk.
- **Sharing on the local network** (`src-tauri/src/lan/`). Clients never send
  the server token or any secret to each other. Each version gets its own key,
  `SHA-256(server URL, version ID, manifest digest)`, which only clients that
  fetched that version's manifest from the same server can compute. Discovery
  queries, answers and blob requests carry an HMAC made with it (blob requests
  also a timestamp, valid for 5 minutes), so a PC only answers clients that
  know the exact version, and a client only uses PCs that have it. A request
  must name the version, and only blobs of that version's manifest are served,
  only from versions that are fully installed (no download, update or repair in
  progress). Blobs are hashed before they're sent and again when they arrive:
  a peer's bytes are never written unless they match the server's hash. Only
  private, link-local and loopback addresses are answered, at most 4 requests
  at a time, read-only, with no directory listing. Discovery and transfers are
  plain IPv4 UDP broadcast and HTTP on the local network; nothing goes through
  the internet.
- **Uninstall only deletes folders Ferric created**, identified by a
  `.ferric-install` marker containing the game ID.
- **Repair never deletes saves** stored inside the install folder (`{game}/...`
  save locations).

## Notes and assumptions

- Plain `http://` server URLs are allowed for LAN setups. Use HTTPS anywhere else.
- The `/me` response shape isn't specified in the API docs. The client reads
  `client.{id,name,platform}` and `user.{id,username,display_name}` if present
  and ignores everything else. `/library` may be a bare array or `{ "games": [...] }`.
- On Linux, a native build is preferred over a Windows one. To use the Windows
  build anyway, pick it from the game's version list. Once installed, a game
  keeps following updates for its platform.
- Playtime for Windows games lasts until every process in the game's prefix has
  exited (`wineserver -w`), so a launcher that hands off to the real game still
  counts correctly. Stop kills the whole prefix (`wineserver -k`).
- Uninstalling a Windows game keeps its prefix, because the saves live there.
- Cloud saves are on when `/me` returns `"server": { "cloud_saves": true }`.
  The last value is remembered, so it works offline too.
- A save location that would take a whole folder like `{userprofile}` or
  `{game}` (no file pattern) isn't synced: a restore replaces everything in a
  location, and that's too much to touch.
- Cloud sync covers the save locations for the installed build's platform. A
  cloud save from another platform's build is never restored over local saves.
- Games with Steam DRM won't run, because there's no Steam client.
- To see which Proton builds Ferric finds on your machine:
  `cd src-tauri && cargo test detect_here -- --ignored --nocapture`.
- One download runs at a time; the rest queue. Each download uses several
  parallel HTTP/1.1 connections (8 by default, set in Settings), so a slow or
  lossy connection only slows its own chunk. Memory is capped at 768 MB of
  in-flight chunks.
- A dropped or stalled connection (no data for 20 s) resumes mid-chunk if the
  server's chunk endpoint supports `Range` requests (`206 Partial Content`).
  Otherwise the chunk starts over. Adding Range support on the server is
  worthwhile for large chunk sizes.
- Chunk and pack requests may redirect to S3 (or other storage). The redirect
  is followed without the `Authorization` header, `Range` resumes still work,
  and an error from the storage (an expired link is a 403) is retried by
  asking the server for a fresh link. `503 storage_unavailable` is retried
  after 30 s, then 1, 2, 4 and 5 minutes.
- To check that the upload manifest still matches the server's indexer, run
  `cd src-tauri && FERRIC_BIN=/path/to/ferric cargo test matches_server_manifest -- --ignored --nocapture`
  (add `FERRIC_DIR=<folder>` to compare a real game folder).
- To measure download throughput on your own disk, run
  `cd src-tauri && cargo test --release bench_install -- --ignored --nocapture`
  (`BENCH_GB=8`, or `BENCH_FILE_KB=256` for many small files).
- Following the API docs, "Verify files" deletes files in the install folder that
  aren't in the manifest (except saves and the marker). Mods placed in the game
  folder will be removed.
