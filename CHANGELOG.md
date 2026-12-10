# Changelog

All notable changes to this project will be documented in this file.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.4.4] - 2026-12-11

### Fixed

- **Exiting the GUI no longer risks stopping containers.** The kill-on-close
  Job Object is now created per `LogStream` and contains only that
  `wslc logs -f` child. The GUI process and foreground `wslc run` are
  deliberately outside it, so Quit / crash / Task Manager kill cannot take a
  container down. Verified by force-killing the GUI: zero `wslc` children
  remained and all seven containers stayed `running`.
- **Manual minimize now pauses polling.** The effective polling gate is
  visible + not silent-starting + not minimized. A minimized window spawned
  zero `wslc` processes and burned 0.000 s CPU over 20 s; restoring it
  triggers an immediate snapshot.

### Tests

- 78 unit tests, including a kill-on-close Job Object test that spawns a
  long-lived child and verifies the job reaps it.

## [0.4.3] - 2026-12-10

### Fixed

- **Tray hide no longer burns a CPU core.** On Windows, hiding the eframe
  window with `SW_HIDE` / `ViewportCommand::Visible(false)` makes the glow
  backend repaint continuously: a silent instance burned 18.45 s of CPU in
  20 s (92% of one core). Hiding now switches the window to
  `WS_EX_TOOLWINDOW` and minimizes it; the same silent instance measures
  **0.000%** over a 20 s sample, and no taskbar entry is left behind. Showing
  it restores the taskbar style and un-minimizes.
- **Tray Quit exits immediately.** The native fallback is now 750 ms instead
  of 2 s; a real menu click ends the process in ~0.4 s.
- **Quit no longer leaves `wslc logs -f` orphans.** Each log stream gets its
  own kill-on-close Job Object, and `LogStream` kills its child on drop. The
  job is scoped to the stream only — the GUI process and foreground
  `wslc run` are deliberately outside it, so exiting the manager never stops
  a container. Fifteen orphaned `wslc.exe logs -f` processes from earlier
  forced exits were found and reaped; a forced kill of the GUI now leaves
  zero `wslc` children while all containers stay `running`.
- **Polling no longer starves itself.** `wslc stats` takes ~2 s of wall time
  but was called on every 2 s snapshot. Snapshots now run every 5 s and stats
  every 10 s on independent deadlines; actions still refresh both immediately.
  On a 7-container host the four list calls cost ~0.45 s of CPU per round, so
  the old cadence kept a core busy almost continuously.

### Changed

- Local builds use `CARGO_TARGET_DIR=Z:\rust_target`; the project
  `.cargo/config.toml` intentionally does not hard-code this path, so GitHub
  Actions (no Z: drive) still builds normally.

### Tests

- 77 unit tests, including the new stats-vs-snapshot cadence guard.

## [0.4.2] - 2026-12-07

### Fixed

- **Tray menu Show / Hide / Quit now work while the window is hidden.** Menu
  events were only drained by `App::update`, but a hidden window stops receiving
  frames, so the commands sat in the channel forever. Menu handlers now forward
  commands immediately, restore or hide the native window directly, and force a
  repaint. Quit is also guaranteed by a two-second fallback exit if the hidden
  event loop never wakes.
- **`--silent` now really starts hidden.** eframe's glow backend always shows the
  window after its first paint; the app now hides it on the next frame. Login
  launches no longer flash a window.
- **Login autostart no longer depends on UI snapshots.** The checked-container
  sequence runs on the slow lane and retries `wslc list` for up to 180 s while
  WSL comes up. Previously a silent launch hid the window before the first
  snapshot, so no containers were started.
- **Checking a container enables "Start with Windows".** The global toggle and
  the per-row checkboxes were independent; checked containers could still do
  nothing after a reboot. Checking the first container now writes the Run key,
  and an upgrade migration treats an existing checked list as intent to enable
  login start.
- **Login settings are written immediately** to
  `%APPDATA%\wslc-desktop\autostart.json` instead of waiting for eframe's
  periodic save, so a reboot right after checking a container cannot lose it.
  The containers table header now says `Login` instead of `Auto`.

### Tests

- 75 unit tests: tray menu id mapping, tray icon build, autostart preference
  round-trip/defaults, legacy migration, and preference/settings mapping.

## [0.4.1] - 2026-12-07

### Added

- **Update all (batch rebuild).** The Updates page can rebuild every container
  marked `update available` in one action. Items run sequentially on the slow
  lane, each writes its own `auto-*` backup and rolls back on a failed run; the
  batch stops at the first failure. The Operations detail shows
  `done/total · running <container>`, and the batch label is not mistaken for a
  single container.

### Tests

- 72 unit tests: batch request classification/label and batch progress detail.

## [0.4.0] - 2026-12-07

### Added

- **Container update center (Updates page).** Batch `wslc inspect` captures each
  container's real image id and creation reference, then compares it with the
  image id its local tag currently points at: `up to date`, `update available`,
  `image missing`, or `unknown`. Containers can be pulled individually to check
  the registry, and rebuilt in place. A rebuild writes an automatic backup,
  stops and removes the old container, runs the same ports/env/mounts with the
  new image, and falls back to the old image id if the new run fails. The image
  tag is editable before rebuilding.
- **Config backup and restore.** Container creation parameters (image, ports,
  env, mounts, network, workdir, user, memory, CPU, entrypoint, command,
  auto-remove, restart policy) are written as a readable JSON bundle under
  `%APPDATA%\wslc-desktop\backups`. Single-container and all-container exports
  are available from both the Containers and Updates pages. Backups can be
  loaded into the Run wizard for editing, or restored in one click (an existing
  container with the same name is replaced). Updates always write an `auto-*`
  backup before touching the old container.
- **Operations page.** Every slow-lane request now leaves a `running / done /
  failed` record with elapsed time and result, including pull, run, lifecycle
  actions, rebuild, restore and backup. Finished rows can be cleared.
- **Restart policy in the Run wizard.** `no` / `always` / `unless-stopped` /
  `on-failure[:N]` is emitted as `--restart` on wslc builds that support it;
  `no` omits the flag, keeping wslc 2.x compatible.
- **Image table details.** Reads the `Containers` count and `Digest` column
  from `wslc images`; digest is shown on hover and the in-use count prefers
  wslc's own number over name matching.

### Changed

- `RunSpec` now carries `restart` and is serializable; the wizard's
  `from_spec` can rebuild a form from a backup.
- All requests sent to the worker are tracked by `UiRequest::label()`, so
  completion events and the Operations log share one label.

### Fixed

- `wslc inspect` emits `null` for empty `Mounts`, `Ports`, `Config.Env`,
  `Config.Cmd` and sometimes `HostConfig`; these are now treated as empty
  instead of failing the whole profile.
- Profiles are keyed by container name, not list id: wslc lists short ids while
  inspect returns full ids, so id keying silently missed every profile.
- `wslc images --digests` is retried without the flag on builds that reject it,
  so the image list (and update scan) still refreshes on older wslc versions;
  the digest is simply unavailable.

### Tests

- 70 unit tests (up from 60): profile reconstruction from real wslc 3 sample
  JSON (ports/env/mounts/memory/CPU/restart), multi-element entrypoint,
  null-heavy inspect, quoted command round-trip, restart policy mapping, backup
  JSON round-trip, filename sanitising, registry-aware image reference
  canonicalisation, and short/full image-id matching.

## [0.3.3] - 2026-11-17

### Added

- **Per-image re-pull button.** Every row in the Images table now carries a
  `🔄` action that re-pulls that row's `repository:tag` (updating it to the
  latest remote digest) through the same request path as the Pull dialog, so
  it runs in the serialized slow lane and cannot stall the snapshot refresh.
  Dangling images (`<none>:<none>`) render the button disabled because there
  is no repository/tag to pull.
- **Save to Commands from the Run wizard.** The create/run dialog gained a
  "Save to Commands" checkbox; when ticked, pressing Run also stores the full
  `wslc run …` line in the Commands library. The entry is named after the
  container (falling back to the image's last path segment), and an existing
  entry with the same name is overwritten instead of duplicated.

### Tests

- Two new unit tests (60 total): the stored-command name fallback chain and
  the same-name upsert (overwrite vs append).

## [0.3.2] - 2026-11-16

### Changed

- **Slow requests no longer block the snapshot poll.** `pull` / `run` /
  lifecycle actions / `logs` / `inspect` / `exec` / create operations are
  dispatched to a serialized single-flight "slow lane" (`SlowLane` + FIFO
  `SlowQueue`) off the polling thread. A 600 s image pull can no longer freeze
  the 2 s snapshot refresh, and actions keep their previous one-at-a-time
  ordering. On completion the polling thread — not the slow lane — refreshes
  the snapshot and stats.
- **Hidden windows stop spawning wslc processes.** A new
  `UiRequest::SetPollingContext` carries window visibility and
  login-autostart activity. Periodic snapshot/stats polling is skipped while
  the window is hidden, with two exceptions: an active `--autostart` sequence
  keeps polling (it needs snapshots to retire containers), and showing the
  window again triggers an immediate refresh. `update()` still requests a
  repaint every 500 ms, so tray clicks remain responsive while idle.

### Added

- Three unit tests (58 total): slow/control request classification, FIFO and
  single-flight slow-queue behaviour, and the polling-context truth table.

### Notes

- Local end-to-end smoke test (Windows, real wslc): a hidden start created 6
  wslc subprocesses during startup and **0** over the following 7 s; an
  `--autostart --silent` run kept polling (3 more subprocesses after warmup),
  started the stopped container, and exited on its own in 6.6 s. WM_CLOSE was
  still intercepted while hidden. A pre-existing resident `wslc.exe` process
  is unrelated to the GUI, so verification tracked PID changes rather than
  mere process presence.

## [0.3.1] - 2026-11-15

### Changed

- **Testability refactor (no behaviour change).** The login-autostart
  decisions moved out of `App::advance_autostart` into two pure functions
  (`plan_autostart_starts` / `retain_pending_autostarts`) so the flow logic
  is unit-testable without an egui context.
- Code quality: `cargo fmt --check` is clean again (it was already a declared
  gate); clearer loop indices in the tray-icon downsample; tray/registry
  helpers use top-level imports.
- Docs: test plan synced to 55 cases and de-versioned (the design record no
  longer carries its own version history — CHANGELOG is the single history);
  README inline "since vX" markers dropped; AGENTS.md gate count updated.

### Added

- Five new unit tests (55 total): autostart start planning (running skipped,
  removed containers dropped, nameless containers mapped id → target),
  pending retire (running/vanished retired, stopped kept), pre-autostart
  `Settings` payload falling back to defaults and round-tripping, and a
  seeded property test asserting `tokenize(quote-join(tokens)) == tokens`
  over a constrained legal alphabet.

### Notes

- Coverage instrumentation could not run locally (`stable-x86_64-pc-windows-gnu`
  ships without `profiler_builtins`; the MSVC toolchain is present but this
  host has no VS linker). Gaps were quantified structurally instead; see the
  test plan for the per-module index.

## [0.3.0] - 2026-11-14

### Added

- **Start with Windows.** A settings menu (⚙ in the top bar) registers a
  per-user `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` entry — no
  admin rights required. The entry carries `--autostart` and (optionally)
  `--silent`; the key is re-written on every launch so a moved exe never
  leaves a stale login command behind.
- **Silent login start (tray only).** With `--silent` the window is never
  shown at login; the app lives in the notification area. Left-click the tray
  icon to open the window, right-click for show / hide / quit.
- **Close-to-tray.** The window close button now hides the window instead of
  quitting (default on, toggleable); quit through the tray menu.
- **Per-container autostart checkboxes** (`Auto` column on the containers
  table). Checked containers are started when the app itself is auto-started
  at login (`--autostart`).
- **Quit-after-autostart option.** When enabled, the app exits on its own once
  every autostart container reports running (180 s give-up timeout), so the
  login launch starts containers and disappears.

### Changed

- `WslcDesktopApp::new` now takes launch flags parsed from
  `--autostart` / `--silent` (see `src/autostart.rs`).
- New modules: `src/autostart.rs` (Run key + flags), `src/tray.rs`
  (notification-area icon + menu). Dependencies: `tray-icon` (Linux backends
  disabled) and `winreg`.

### Verified

- End-to-end on Windows: silent hidden-window start keeps the event loop
  alive (WM_CLOSE is intercepted into hide-to-tray), `--autostart` starts a
  checked stopped container and the app exits by itself once it is running.
- `cargo clippy --all-targets` clean; 50 unit tests pass.

## [0.2.6] - 2026-10-06

### Changed

- **Local preset override file.** Personal commands carrying real credentials
  no longer need to live in the repo: a gitignored `presets.local.json` placed
  next to the exe (or in the working directory) overrides/extends the builtin
  placeholder presets by name. Malformed or empty files fall back to builtin.
- **History scrub.** All git history on the remote was rewritten with
  `git filter-repo --replace-text` to remove the previously leaked passwords
  and intranet proxy IPs (commit hashes before this release changed).
- README (EN/zh) document the override mechanism; test plan updated.

### Fixed

- Regression guard now targets the builtin placeholder list; new tests cover
  preset merging (override by name / append) and local-file JSON parsing
  (47 tests total).

## [0.2.5] - 2026-10-06

### Security

- **Removed real credentials from the bundled command presets.** The seed
  library shipped actual passwords (`WEBUI_PASSWORD`, `POSTGRES_PASSWORD`,
  `redis --requirepass`) and intranet proxy IPs that had been pushed to the
  public repository. They are now `<your-password>` / `<proxy-host>`
  placeholders, with a regression test (`saved_command_presets_are_sanitized_and_runnable`)
  guarding against reintroduction. Note: the old values remain in git history —
  rotate those credentials.

### Added

- **Comprehensive test plan** (`docs/测试计划.md`): feature-matrix coverage
  strategy, the full 41-case automated matrix, review-fix log, a manual smoke
  checklist for release gating, and known limitations.
- Unit tests grew from 20 to **45, all passing**, covering: both wslc JSON
  schema generations (containers/images/networks/volumes), copyright-header
  stripping edge cases, `RunSpec` argument construction (full flag matrix,
  quote payloads, preview quoting), tokenizer edge cases, filter/truncate/
  state-color/history-cap logic, image-reference normalization, and the CJK
  font glyph set.

### Fixed

- The run wizard split its Command field on whitespace, tearing
  `bash -c "echo hi && ls"` payloads into wrong arguments; it now uses the
  same shell-style tokenizer as saved commands.
- The run preview did not quote arguments containing spaces, so a copied
  preview line was not directly executable.
- A volume-list parse failure used to blank the whole snapshot (containers and
  images included); volumes/networks are now best-effort while
  containers/images remain hard errors.

## [0.2.4] - 2026-10-06

### Fixed

- **wslc 3.x compatibility: container/image lists came up empty.** wslc 3.0.1.0
  changed all `--format json` output destructively (verified locally): the
  single JSON array became newline-delimited objects, container keys `Id`/`Name`
  were renamed to `ID`/`Names`, numeric `State` codes became strings
  (`"exited"`), unix timestamps became human strings
  (`"2026-07-15 21:03:40 +0800 GMT+8"`), container `Ports` became docker-style
  text (`"127.0.0.1:8082->8088/tcp"`), image `Size` became strings (`"210MB"`)
  and `stats` switched to full 64-char IDs while `list` still reports 12-char
  short IDs. Parsing therefore failed wholesale and every list in the GUI
  stayed empty (previously populated under wslc 2.9.3.0).
  - `run_json` now accepts both generations: it tries the legacy JSON array
    first, then falls back to line-by-line NDJSON parsing (a single bad line
    no longer blanks the whole list; an all-lines failure still errors).
  - `types.rs` deserializers accept numeric *and* string forms of state,
    times, sizes and ports; `Id`/`ID`, `Name`/`Names`, `Created`/`CreatedAt`
    key aliases cover both schemas.
  - Stats maps normalize keys to the 12-char short ID, so CPU/memory columns
    and history charts match containers again under wslc 3.x.
  - The container table's "changed" column now shows the richer wslc ≥3.x
    `Status` line (e.g. `Exited (255) 21 minutes ago`, `Up 3 seconds`), falling
    back to relative time for ≤2.x.
- Fixed a `clippy::for_kv_map` warning surfaced by the newer toolchain.

### Changed

- Verified against **wslc 3.0.1.0** in addition to 2.9.3.0; README + design doc
  record the 3.x schema drift (see `docs/竞品拆解与技术方案.md` §3.1.1).
