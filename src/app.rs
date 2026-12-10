//! The egui application: state, event handling, and the top-level layout.

use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use egui::Color32;
use serde::{Deserialize, Serialize};

use crate::autostart::{AutostartPreferences, LaunchFlags};
use crate::poller::{self, Action, UiRequest, WorkerEvent, WorkerHandle};
use crate::tray::TrayCommand;
use crate::wslc::{
    BackupBundle, Container, ContainerProfile, Image, Network, RunSpec, Stat, Volume,
};

/// Max samples kept per container for the CPU/memory history plots.
pub(crate) const MAX_HISTORY: usize = 60;

/// Normalize a container id into the stats-map key.
///
/// `wslc list` 只给 12 位短 ID，而 ≥3.x 的 `stats` 返回 64 位完整 ID，
/// 直接拿原串互查永远 miss；两边统一截前 12 位再对齐（≤2.x 两侧本就
/// 一致，截短后同样成立）。
pub(crate) fn stats_key(id: &str) -> String {
    id.chars().take(12).collect()
}

/// eframe storage key for [`Settings`].
const SETTINGS_KEY: &str = "wslc_desktop_settings";

/// eframe storage key for the saved-commands library.
const SAVED_COMMANDS_KEY: &str = "wslc_saved_commands";

// The worker owns the only recurring clock: every snapshot poll ends with a
// `Context::request_repaint()`, so the UI is already event-driven. Scheduling a
// timer in `update()` on top of that added a permanent frame loop even when
// nothing changed; on a hidden window it never stopped at all.

/// Persisted user preferences.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Settings {
    pub dark_mode: bool,
    pub auto_refresh: bool,
    pub log_timestamps: bool,
    pub log_follow: bool,
    /// Global UI scaling factor (1.0 = 100%). Applied via
    /// `Context::set_pixels_per_point` so it scales both layout and fonts.
    #[serde(default = "default_ui_scale")]
    pub ui_scale: f32,
    /// Start wslc-desktop at Windows login (per-user Run-key entry).
    #[serde(default)]
    pub autostart_enabled: bool,
    /// Start hidden in the tray at login (adds `--silent` to the Run command).
    #[serde(default = "default_true")]
    pub autostart_silent: bool,
    /// The window close button keeps the app alive in the tray instead of
    /// quitting (quit via the tray menu instead).
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    /// Quit the app once all autostart-checked containers are running.
    #[serde(default)]
    pub exit_after_autostart: bool,
    /// Container display names checked for "start when the app auto-starts".
    #[serde(default)]
    pub autostart_containers: Vec<String>,
}

/// Default UI scale: 110% so the whole interface and fonts read a bit larger
/// out of the box (overridable in the top bar; persisted once changed).
fn default_ui_scale() -> f32 {
    1.1
}

/// Default for opt-out booleans (silent login start / close-to-tray).
fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dark_mode: true,
            auto_refresh: true,
            log_timestamps: false,
            log_follow: true,
            ui_scale: default_ui_scale(),
            autostart_enabled: false,
            autostart_silent: true,
            close_to_tray: true,
            exit_after_autostart: false,
            autostart_containers: Vec::new(),
        }
    }
}

/// Which resource list is shown in the sidebar/main table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    Containers,
    Updates,
    Operations,
    Images,
    Volumes,
    Networks,
    Commands,
}

/// A reusable, user-editable `wslc` command line (e.g. a full `wslc run …`).
///
/// The library is seeded on first launch from the homelab containers defined in
/// `wslc-menu.ps1`, then persisted via eframe storage so edits survive restarts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct SavedCommand {
    /// Short display name, e.g. `qinglong`.
    pub name: String,
    /// Human-readable purpose, e.g. `青龙面板`.
    pub description: String,
    /// The full command line, e.g. `wslc run -d --name qinglong …`.
    pub command: String,
}

/// Derive a Commands-library name for a run entry: the container name when
/// given, else the image's last path segment without its tag.
pub(crate) fn saved_command_name(container_name: &str, image: &str) -> String {
    let trimmed = container_name.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    let repo = image.rsplit('/').next().unwrap_or(image);
    let stem = repo.split(':').next().unwrap_or(repo);
    if stem.is_empty() {
        "run".to_string()
    } else {
        stem.to_string()
    }
}

/// Insert a saved command, replacing an existing entry with the same name so
/// repeated "Save to Commands" runs do not pile up duplicates.
/// Returns true when a new entry was added, false when one was overwritten.
pub(crate) fn upsert_saved_command(commands: &mut Vec<SavedCommand>, entry: SavedCommand) -> bool {
    match commands.iter_mut().find(|c| c.name == entry.name) {
        Some(existing) => {
            *existing = entry;
            false
        }
        None => {
            commands.push(entry);
            true
        }
    }
}

/// Which tab of the detail panel is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetailTab {
    Logs,
    Stats,
    Inspect,
    Exec,
}

/// A rolling CPU%/memory-bytes history for one container.
#[derive(Default)]
pub(crate) struct StatHistory {
    pub cpu: VecDeque<f64>,
    pub mem: VecDeque<f64>,
}

impl StatHistory {
    fn push(&mut self, cpu: f64, mem: f64) {
        self.cpu.push_back(cpu);
        self.mem.push_back(mem);
        while self.cpu.len() > MAX_HISTORY {
            self.cpu.pop_front();
        }
        while self.mem.len() > MAX_HISTORY {
            self.mem.pop_front();
        }
    }
}

/// A pending destructive action awaiting confirmation.
pub(crate) struct ConfirmState {
    pub message: String,
    /// The request to dispatch when the user confirms. Generic so rebuilds and
    /// restores share the same confirm dialog as lifecycle actions.
    pub request: Option<UiRequest>,
}

/// Status of one entry in the Operations log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OperationStatus {
    Running,
    Done,
    Failed,
}

/// A tracked request shown on the Operations page. Kept in memory only: it is
/// an activity log, not a durable audit trail.
pub(crate) struct OperationRecord {
    pub label: String,
    pub status: OperationStatus,
    pub started: Instant,
    pub finished: Option<Instant>,
    pub detail: String,
}

/// How a container's image compares with the tag currently on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateState {
    /// No profile captured yet.
    Unknown,
    /// The container runs the image its tag currently points at.
    UpToDate,
    /// The tag moved on (e.g. after a pull); recreate to apply it.
    UpdateAvailable,
    /// The tag no longer exists locally (removed or never pulled).
    TagMissing,
}

impl UpdateState {
    pub fn label(self) -> &'static str {
        match self {
            UpdateState::Unknown => "scan needed",
            UpdateState::UpToDate => "up to date",
            UpdateState::UpdateAvailable => "update available",
            UpdateState::TagMissing => "image missing",
        }
    }

    pub fn color(self) -> Color32 {
        match self {
            UpdateState::Unknown => Color32::from_rgb(0x9a, 0x9a, 0x9a),
            UpdateState::UpToDate => Color32::from_rgb(0x3f, 0xb9, 0x50),
            UpdateState::UpdateAvailable => Color32::from_rgb(0xe0, 0x9b, 0x2d),
            UpdateState::TagMissing => Color32::from_rgb(0xc0, 0x50, 0x50),
        }
    }
}

/// Detail line for a running batch update.
fn batch_progress_detail(done: usize, total: usize, current: &str) -> String {
    if current.is_empty() {
        format!("{done}/{total} done")
    } else {
        format!("{done}/{total} done · running {current}")
    }
}

/// The "rebuild container" dialog: pull (optional) and recreate from a profile.
pub(crate) struct RebuildDialog {
    pub profile: ContainerProfile,
    pub new_image: String,
    pub pull: bool,
}

/// The backup browser. Entries are loaded from disk when the dialog opens.
pub(crate) struct BackupDialog {
    pub entries: Vec<(String, BackupBundle)>,
}

impl BackupDialog {
    pub fn load() -> Self {
        let dir = crate::wslc::backups_dir();
        Self {
            entries: crate::wslc::load_bundles(&dir)
                .into_iter()
                .map(|(path, bundle)| (path.display().to_string(), bundle))
                .collect(),
        }
    }
}

/// State for the full "create / run container" wizard.
#[derive(Default)]
pub(crate) struct RunDialog {
    pub image: String,
    pub name: String,
    pub ports: String,
    pub env: String,
    pub volumes: String,
    pub network: String,
    pub workdir: String,
    pub user: String,
    pub hostname: String,
    pub memory: String,
    pub cpus: String,
    pub entrypoint: String,
    pub command: String,
    /// Restart policy (`always`, `unless-stopped`, `on-failure[:N]`).
    pub restart: String,
    pub detach: bool,
    pub auto_remove: bool,
    pub publish_all: bool,
    /// Also store the resulting command line in the Commands library.
    pub save_to_commands: bool,
}

impl RunDialog {
    pub fn with_image(image: String) -> Self {
        Self {
            image,
            detach: true,
            ..Default::default()
        }
    }

    /// Pre-fill the wizard from a captured profile (backup / rebuild editing).
    pub fn from_spec(spec: &RunSpec) -> Self {
        Self {
            image: spec.image.clone(),
            name: spec.name.clone(),
            ports: spec.ports.join(", "),
            env: spec.env.join(", "),
            volumes: spec.volumes.join(", "),
            network: spec.network.clone(),
            workdir: spec.workdir.clone(),
            user: spec.user.clone(),
            hostname: spec.hostname.clone(),
            memory: spec.memory.clone(),
            cpus: spec.cpus.clone(),
            entrypoint: spec.entrypoint.clone(),
            command: spec.command.clone(),
            restart: spec.restart.clone(),
            detach: spec.detach,
            auto_remove: spec.auto_remove,
            publish_all: spec.publish_all,
            save_to_commands: false,
        }
    }

    /// Split a comma/newline-separated field into trimmed, non-empty tokens.
    /// 刻意不按空格拆分：Windows 挂载路径常含空格（`C:\a b:/data`），
    /// 按空格拆会撕裂路径，多值一律用逗号分隔。
    fn list(field: &str) -> Vec<String> {
        field
            .split([',', '\n'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    pub fn to_spec(&self) -> RunSpec {
        RunSpec {
            image: self.image.trim().to_string(),
            name: self.name.trim().to_string(),
            ports: Self::list(&self.ports),
            env: Self::list(&self.env),
            volumes: Self::list(&self.volumes),
            network: self.network.trim().to_string(),
            workdir: self.workdir.trim().to_string(),
            user: self.user.trim().to_string(),
            hostname: self.hostname.trim().to_string(),
            memory: self.memory.trim().to_string(),
            cpus: self.cpus.trim().to_string(),
            entrypoint: self.entrypoint.trim().to_string(),
            command: self.command.trim().to_string(),
            detach: self.detach,
            auto_remove: self.auto_remove,
            publish_all: self.publish_all,
            restart: self.restart.trim().to_string(),
        }
    }
}

/// Small single-field dialogs.
#[derive(Default)]
pub(crate) struct VolumeDialog {
    pub name: String,
    pub driver: String,
}

#[derive(Default)]
pub(crate) struct NetworkDialog {
    pub name: String,
}

#[derive(Default)]
pub(crate) struct PullDialog {
    pub reference: String,
}

/// Add / edit form for a [`SavedCommand`]. `editing` is the index being edited,
/// or `None` when creating a new entry.
#[derive(Default)]
pub(crate) struct CommandDialog {
    pub editing: Option<usize>,
    pub name: String,
    pub description: String,
    pub command: String,
}

/// A transient status message.
pub(crate) struct Toast {
    pub message: String,
    pub is_error: bool,
    pub created: Instant,
}

/// Which column the container table is currently sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ContainerSortKey {
    #[default]
    Name,
    Image,
    State,
    Cpu,
    Mem,
    MemPerc,
    NetIo,
    BlockIo,
    Pids,
    Created,
}

/// Which column the saved-commands table is currently sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CommandSortKey {
    #[default]
    Name,
    Description,
    Command,
}

pub struct WslcDesktopApp {
    pub(crate) worker: WorkerHandle,
    pub(crate) version: Option<String>,

    pub(crate) containers: Vec<Container>,
    pub(crate) images: Vec<Image>,
    pub(crate) volumes: Vec<Volume>,
    pub(crate) networks: Vec<Network>,
    pub(crate) stats_by_id: HashMap<String, Stat>,
    pub(crate) stats_history: HashMap<String, StatHistory>,

    /// Captured creation parameters, keyed by container id. Populated on
    /// demand by the Updates scanner / backup export; never polled.
    pub(crate) profiles: HashMap<String, ContainerProfile>,
    pub(crate) profiles_scanned: Option<Instant>,
    pub(crate) profiles_errors: Vec<String>,
    /// In-memory activity log for the Operations page.
    pub(crate) operations: VecDeque<OperationRecord>,

    pub(crate) section: Section,
    pub(crate) selected_container: Option<String>,
    pub(crate) selected_image: Option<String>,
    pub(crate) selected_volume: Option<String>,
    pub(crate) selected_network: Option<String>,
    pub(crate) detail_tab: DetailTab,

    pub(crate) logs_text: String,
    pub(crate) logs_target: Option<String>,
    pub(crate) inspect_text: String,
    pub(crate) inspect_target: Option<String>,
    pub(crate) exec_command: String,
    pub(crate) exec_output: String,

    pub(crate) filter: String,
    pub(crate) settings: Settings,
    pub(crate) saved_commands: Vec<SavedCommand>,

    // Table sorting state (M2: clickable column headers).
    pub(crate) container_sort_key: ContainerSortKey,
    pub(crate) container_sort_asc: bool,
    pub(crate) command_sort_key: CommandSortKey,
    pub(crate) command_sort_asc: bool,

    /// Ensures the saved UI scale is applied exactly once, on the first
    /// `update()` frame (after egui knows the native/OS scale factor). See
    /// `new()` for why it must not be applied there.
    pub(crate) scale_initialized: bool,
    /// `--silent` was requested; hide the window after eframe's first paint
    /// (eframe's glow backend always shows the window once it has a frame).
    pub(crate) silent_launch_pending: bool,
    /// Number of completed `update()` frames; drives the delayed silent hide.
    pub(crate) frames_seen: u32,

    /// Notification-area icon; `None` when it could not be installed.
    pub(crate) tray: Option<crate::tray::Tray>,
    /// Set once the app is intentionally quitting (bypasses close-to-tray).
    pub(crate) quitting: bool,
    /// Show a "still running in the tray" hint the next time the window opens.
    pub(crate) tray_hint_pending: bool,
    /// Whether the window is currently visible; a hidden window throttles the
    /// background snapshot polling (see `poller::SetPollingContext`).
    pub(crate) window_visible: bool,
    /// Effective polling gate: visible, not silent-starting, and not minimized.
    /// Manual minimize must stop `wslc` churn just like tray Hide.
    pub(crate) poll_visible: bool,

    pub(crate) confirm: Option<ConfirmState>,
    pub(crate) run_dialog: Option<RunDialog>,
    pub(crate) volume_dialog: Option<VolumeDialog>,
    pub(crate) network_dialog: Option<NetworkDialog>,
    pub(crate) pull_dialog: Option<PullDialog>,
    pub(crate) command_dialog: Option<CommandDialog>,
    pub(crate) rebuild_dialog: Option<RebuildDialog>,
    pub(crate) backup_dialog: Option<BackupDialog>,
    pub(crate) toast: Option<Toast>,

    pub(crate) snapshot_error: Option<String>,
    pub(crate) last_update: Option<Instant>,
}

/// Copy the immediately-saved login preferences into the live settings.
pub(crate) fn apply_autostart_preferences(
    settings: &mut Settings,
    preferences: &AutostartPreferences,
) {
    settings.autostart_enabled = preferences.enabled;
    settings.autostart_silent = preferences.silent;
    settings.close_to_tray = preferences.close_to_tray;
    settings.exit_after_autostart = preferences.exit_after_autostart;
    settings.autostart_containers = preferences.containers.clone();
}

/// Snapshot the login-related settings for immediate persistence.
pub(crate) fn autostart_preferences_from_settings(settings: &Settings) -> AutostartPreferences {
    AutostartPreferences {
        enabled: settings.autostart_enabled,
        silent: settings.autostart_silent,
        close_to_tray: settings.close_to_tray,
        exit_after_autostart: settings.exit_after_autostart,
        containers: settings.autostart_containers.clone(),
    }
}

/// Older builds could persist checked containers while `autostart_enabled`
/// stayed off (the global checkbox and the per-row checkboxes were easy to
/// confuse). On the first run without an immediately-saved preference file,
/// checked containers are treated as an explicit request to start at login.
pub(crate) fn migrate_legacy_autostart(settings: &mut Settings) -> bool {
    if settings.autostart_containers.is_empty() {
        return false;
    }
    settings.autostart_enabled = true;
    settings.close_to_tray = true;
    true
}

impl WslcDesktopApp {
    pub fn new(cc: &eframe::CreationContext<'_>, launch_flags: LaunchFlags) -> Self {
        // Load persisted settings (falls back to defaults).
        let mut settings: Settings = cc
            .storage
            .and_then(|s| eframe::get_value(s, SETTINGS_KEY))
            .unwrap_or_default();

        // Login preferences are saved synchronously whenever they change, so a
        // reboot immediately after checking a container cannot lose them the
        // way eframe's periodic save can. A missing file is the upgrade path
        // from builds that only persisted the container list in eframe.
        if let Some(preferences) = crate::autostart::load_preferences() {
            apply_autostart_preferences(&mut settings, &preferences);
        } else if migrate_legacy_autostart(&mut settings) {
            let _ =
                crate::autostart::save_preferences(&autostart_preferences_from_settings(&settings));
        }

        // Load the saved-command library, seeding the ps1 presets on first run.
        let saved_commands: Vec<SavedCommand> = cc
            .storage
            .and_then(|s| eframe::get_value(s, SAVED_COMMANDS_KEY))
            .unwrap_or_else(default_saved_commands);

        // Register a bundled CJK font so Chinese command descriptions and any
        // other non-Latin UI text render instead of tofu boxes (□).
        install_fonts(&cc.egui_ctx);

        // Slightly larger default text for a desktop dashboard feel.
        let mut style = (*cc.egui_ctx.style()).clone();
        for font_id in style.text_styles.values_mut() {
            font_id.size *= 1.05;
        }
        cc.egui_ctx.set_style(style);
        apply_theme(&cc.egui_ctx, settings.dark_mode);
        // NOTE: the saved UI scale is applied in `update()` on the first frame
        // (see `scale_initialized`), NOT here. Calling `set_pixels_per_point`
        // during `new()` runs before egui knows the OS/native scale factor, so
        // it mis-computes the zoom and compounds the native scale once the first
        // frame arrives (startup looked ~2.25x on a 150% display instead of the
        // intended 1.5x). Applying on the first `update()` frame, where
        // `native_pixels_per_point` is already known, makes startup and
        // drag-to-rescale behave identically.

        let worker = poller::spawn(cc.egui_ctx.clone());
        let _ = worker
            .tx
            .send(UiRequest::SetAutoRefresh(settings.auto_refresh));

        // Install the notification-area icon. Best effort: if the platform
        // refuses, the app simply runs windowed-only.
        let tray = crate::tray::Tray::install(cc.egui_ctx.clone());

        // Re-write the Run key on every launch when autostart is enabled, so a
        // moved exe path or a changed `--silent` preference never leaves a
        // stale login command behind. Errors surface via the settings menu.
        if settings.autostart_enabled {
            let _ = crate::autostart::set_enabled(true, settings.autostart_silent);
        }
        // Keep the immediately-saved copy in sync even when this launch only
        // read legacy eframe settings.
        let _ = crate::autostart::save_preferences(&autostart_preferences_from_settings(&settings));

        // Login launches start checked containers on the worker, not through
        // UI snapshots: a silent window stops receiving egui frames, and the
        // login sequence must still run.
        let autostart_names = if launch_flags.autostart {
            settings.autostart_containers.clone()
        } else {
            Vec::new()
        };

        let window_visible = !launch_flags.silent;
        let _ = worker
            .tx
            .send(UiRequest::SetPollingContext { window_visible });
        if !autostart_names.is_empty() {
            let _ = worker.tx.send(UiRequest::Autostart {
                names: autostart_names,
                exit_after: settings.exit_after_autostart,
            });
        }

        Self {
            worker,
            version: None,
            containers: Vec::new(),
            images: Vec::new(),
            volumes: Vec::new(),
            networks: Vec::new(),
            stats_by_id: HashMap::new(),
            stats_history: HashMap::new(),
            profiles: HashMap::new(),
            profiles_scanned: None,
            profiles_errors: Vec::new(),
            operations: VecDeque::new(),
            section: Section::Containers,
            selected_container: None,
            selected_image: None,
            selected_volume: None,
            selected_network: None,
            detail_tab: DetailTab::Logs,
            logs_text: String::new(),
            logs_target: None,
            inspect_text: String::new(),
            inspect_target: None,
            exec_command: String::new(),
            exec_output: String::new(),
            filter: String::new(),
            settings,
            saved_commands,
            container_sort_key: ContainerSortKey::default(),
            container_sort_asc: true,
            command_sort_key: CommandSortKey::default(),
            command_sort_asc: true,
            scale_initialized: false,
            silent_launch_pending: launch_flags.silent,
            frames_seen: 0,
            tray,
            quitting: false,
            tray_hint_pending: false,
            window_visible,
            poll_visible: window_visible,
            confirm: None,
            run_dialog: None,
            volume_dialog: None,
            network_dialog: None,
            pull_dialog: None,
            command_dialog: None,
            rebuild_dialog: None,
            backup_dialog: None,
            toast: None,
            snapshot_error: None,
            last_update: None,
        }
    }

    /// Send a request to the worker thread and, when it is a long operation,
    /// start an Operations-log entry. Completion is matched by label in
    /// `drain_events`.
    pub(crate) fn send(&mut self, request: UiRequest) {
        if let Some(label) = request.label() {
            self.begin_operation(label);
        }
        self.send_raw(request);
    }

    fn send_raw(&self, request: UiRequest) {
        let _ = self.worker.tx.send(request);
    }

    /// Re-sync the worker's polling context after a visibility change.
    fn sync_polling_context(&self) {
        self.send_raw(UiRequest::SetPollingContext {
            window_visible: self.poll_visible,
        });
    }

    /// Recompute the effective polling gate. A manually minimized window has no
    /// observer, so it must stop spawning `wslc` just like tray Hide.
    fn sync_poll_visibility(&mut self, ctx: &egui::Context) {
        let minimized = ctx.input(|i| i.viewport().minimized).unwrap_or(false);
        let effective = self.window_visible && !minimized && !self.silent_launch_pending;
        if effective != self.poll_visible {
            self.poll_visible = effective;
            self.sync_polling_context();
        }
    }

    /// Show a transient status message.
    pub(crate) fn show_toast(&mut self, message: impl Into<String>, is_error: bool) {
        self.toast = Some(Toast {
            message: message.into(),
            is_error,
            created: Instant::now(),
        });
    }

    /// Queue a destructive action behind a confirmation dialog.
    pub(crate) fn confirm(&mut self, message: impl Into<String>, action: Action) {
        self.confirm_request(message, UiRequest::Action(action));
    }

    /// Queue an arbitrary request behind the same confirmation dialog.
    pub(crate) fn confirm_request(&mut self, message: impl Into<String>, request: UiRequest) {
        self.confirm = Some(ConfirmState {
            message: message.into(),
            request: Some(request),
        });
    }

    /// Start tracking a request on the Operations page.
    pub(crate) fn begin_operation(&mut self, label: impl Into<String>) {
        self.operations.push_back(OperationRecord {
            label: label.into(),
            status: OperationStatus::Running,
            started: Instant::now(),
            finished: None,
            detail: String::new(),
        });
        while self.operations.len() > 200 {
            self.operations.pop_front();
        }
    }

    /// Send a request and record it in the Operations log. The label is
    /// derived from the request so completion events can match it.
    pub(crate) fn send_tracked(&mut self, _label: impl Into<String>, request: UiRequest) {
        self.send(request);
    }

    /// Mark the newest matching running record as done/failed.
    fn finish_operation(&mut self, label: &str, result: &Result<String, String>) {
        if let Some(record) = self
            .operations
            .iter_mut()
            .rev()
            .find(|r| r.label == label && r.status == OperationStatus::Running)
        {
            record.status = if result.is_ok() {
                OperationStatus::Done
            } else {
                OperationStatus::Failed
            };
            record.finished = Some(Instant::now());
            if let Ok(detail) = result {
                if !detail.is_empty() {
                    record.detail = detail.clone();
                }
            } else if let Err(error) = result {
                record.detail = error.clone();
            }
        }
    }

    fn operation_running(&self, label: &str) -> bool {
        self.operations
            .iter()
            .any(|r| r.label == label && r.status == OperationStatus::Running)
    }

    /// Toggle dark/light theme and apply immediately.
    pub(crate) fn toggle_theme(&mut self, ctx: &egui::Context) {
        self.settings.dark_mode = !self.settings.dark_mode;
        apply_theme(ctx, self.settings.dark_mode);
    }

    /// Copy text to the clipboard and toast.
    pub(crate) fn copy_to_clipboard(&mut self, ctx: &egui::Context, text: String) {
        ctx.copy_text(text.clone());
        self.show_toast(format!("copied: {text}"), false);
    }

    /// Drain all pending worker events into app state.
    fn drain_events(&mut self) {
        while let Ok(event) = self.worker.rx.try_recv() {
            match event {
                WorkerEvent::Version(result) => {
                    self.version = Some(match result {
                        Ok(v) => v,
                        Err(e) => format!("unavailable ({e})"),
                    });
                }
                WorkerEvent::Snapshot {
                    containers,
                    images,
                    volumes,
                    networks,
                } => {
                    self.containers = containers;
                    self.images = images;
                    self.volumes = volumes;
                    self.networks = networks;
                    self.snapshot_error = None;
                    self.last_update = Some(Instant::now());
                    self.ensure_valid_selection();
                }
                WorkerEvent::Stats(stats) => self.ingest_stats(stats),
                WorkerEvent::Logs { target, text } => {
                    if self.selected_container.as_deref() == Some(target.as_str())
                        || self.selected_container_target().as_deref() == Some(target.as_str())
                    {
                        self.logs_text = text.unwrap_or_else(|e| format!("logs error: {e}"));
                    }
                }
                WorkerEvent::LogReset { target } => {
                    if self.selected_container_target().as_deref() == Some(target.as_str()) {
                        self.logs_text.clear();
                    }
                }
                WorkerEvent::LogLine { target, line } => {
                    if self.selected_container_target().as_deref() == Some(target.as_str()) {
                        if !self.logs_text.is_empty() {
                            self.logs_text.push('\n');
                        }
                        self.logs_text.push_str(&line);
                    }
                }
                WorkerEvent::Inspect { target, text } => {
                    if self.current_inspect_target().as_deref() == Some(target.as_str()) {
                        self.inspect_text = text.unwrap_or_else(|e| format!("inspect error: {e}"));
                    }
                }
                WorkerEvent::Exec { target, text } => {
                    if self.selected_container_target().as_deref() == Some(target.as_str()) {
                        self.exec_output = text.unwrap_or_else(|e| format!("exec error: {e}"));
                    }
                }
                WorkerEvent::Profiles { profiles, errors } => {
                    // Keep only profiles whose container still exists; the
                    // snapshot may have changed while inspect was running.
                    let alive: std::collections::HashSet<&str> = self
                        .containers
                        .iter()
                        .map(|c| c.name.trim_start_matches('/'))
                        .collect();
                    self.profiles = profiles
                        .into_iter()
                        .filter(|p| alive.contains(p.source_name.as_str()))
                        .map(|p| (p.source_name.clone(), p))
                        .collect();
                    self.profiles_errors = errors;
                    self.profiles_scanned = Some(Instant::now());
                    let failed = !self.profiles_errors.is_empty();
                    let detail = if failed {
                        Err(self.profiles_errors.join("; "))
                    } else {
                        Ok(format!("{} container(s) scanned", self.profiles.len()))
                    };
                    self.finish_operation("scan updates", &detail);
                    if failed {
                        self.show_toast(
                            format!(
                                "some containers could not be inspected ({})",
                                self.profiles_errors.len()
                            ),
                            true,
                        );
                    }
                }
                WorkerEvent::BackupsExported {
                    path,
                    count,
                    skipped,
                } => {
                    // Attach the file path to the matching backup operation.
                    if let Some(record) = self.operations.iter_mut().rev().find(|r| {
                        r.label.starts_with("backup ")
                            && matches!(r.status, OperationStatus::Running | OperationStatus::Done)
                    }) {
                        record.detail = path.clone();
                    }
                    self.show_toast(format!("backed up {count} container(s) → {path}"), false);
                    if !skipped.is_empty() {
                        self.show_toast(
                            format!("backup skipped {}: {}", skipped.len(), skipped.join("; ")),
                            true,
                        );
                    }
                }
                WorkerEvent::BatchProgress {
                    done,
                    total,
                    current,
                } => {
                    let detail = batch_progress_detail(done, total, &current);
                    if let Some(record) = self.operations.iter_mut().rev().find(|r| {
                        r.status == OperationStatus::Running
                            && r.label.starts_with("update ")
                            && r.label.contains("container(s)")
                    }) {
                        record.detail = detail;
                    }
                }
                WorkerEvent::ActionDone { label, result } => {
                    self.finish_operation(&label, &result);
                    let refresh_profiles = label.starts_with("update ")
                        || label.starts_with("pull ")
                        || label.starts_with("restore ");
                    if result.is_ok() {
                        if label.contains("container(s)") {
                            // A batch may have rebuilt several containers; drop
                            // every cached profile so the table cannot keep
                            // showing "update available" for images that are
                            // already running. The forced rescan repopulates it.
                            self.profiles.clear();
                        } else if let Some(name) = label.strip_prefix("update ") {
                            // The captured id no longer describes the running
                            // container; force a fresh scan instead of showing
                            // a stale "update available" badge.
                            self.profiles.remove(name);
                        }
                    }
                    match result {
                        // Backup completion already toasted with the file path.
                        Ok(_) if label.starts_with("backup ") => {}
                        Ok(_) => self.show_toast(format!("{label} done"), false),
                        Err(e) => self.show_toast(format!("{label} failed: {e}"), true),
                    }
                    if refresh_profiles {
                        self.profiles_scanned = None;
                    }
                }
                WorkerEvent::SnapshotError(e) => {
                    self.snapshot_error = Some(e);
                }
            }
        }
    }

    fn ingest_stats(&mut self, stats: Vec<Stat>) {
        let mut seen = std::collections::HashSet::new();
        self.stats_by_id.clear();
        for stat in stats {
            // ≥3.x stats 的 ID 是 64 位完整 ID，统一截短后再作为键。
            let key = stats_key(&stat.id);
            seen.insert(key.clone());
            let cpu = stat.cpu_percent();
            let mem = stat.mem_used_bytes();
            self.stats_history
                .entry(key.clone())
                .or_default()
                .push(cpu, mem);
            self.stats_by_id.insert(key, stat);
        }
        // Drop history for containers that no longer report stats.
        self.stats_history.retain(|id, _| seen.contains(id));
    }

    /// Ensure the current selection still points at an existing item.
    fn ensure_valid_selection(&mut self) {
        if let Some(id) = &self.selected_container {
            if !self.containers.iter().any(|c| &c.id == id) {
                self.selected_container = None;
            }
        }
        if self.selected_container.is_none() {
            self.selected_container = self.containers.first().map(|c| c.id.clone());
        }
        if let Some(reference) = &self.selected_image {
            if !self.images.iter().any(|i| &i.reference() == reference) {
                self.selected_image = None;
            }
        }
        if let Some(name) = &self.selected_volume {
            if !self.volumes.iter().any(|v| &v.name == name) {
                self.selected_volume = None;
            }
        }
        if let Some(name) = &self.selected_network {
            if !self.networks.iter().any(|n| &n.display_name() == name) {
                self.selected_network = None;
            }
        }
    }

    /// The target (name or id) of the selected container, if any.
    pub(crate) fn selected_container_target(&self) -> Option<String> {
        let id = self.selected_container.as_ref()?;
        self.containers
            .iter()
            .find(|c| &c.id == id)
            .map(Container::target)
    }

    /// Whether the selected container is currently running.
    pub(crate) fn selected_container_running(&self) -> bool {
        self.selected_container
            .as_ref()
            .and_then(|id| self.containers.iter().find(|c| &c.id == id))
            .map(|c| c.state().is_running())
            .unwrap_or(false)
    }

    /// The inspect target depends on which section is active.
    fn current_inspect_target(&self) -> Option<String> {
        match self.section {
            Section::Containers => self.selected_container_target(),
            Section::Images => self.selected_image.clone(),
            Section::Volumes => self.selected_volume.clone(),
            Section::Networks => self.selected_network.clone(),
            Section::Updates | Section::Operations | Section::Commands => None,
        }
    }

    /// Fetch detail data lazily when the selection/tab changes.
    fn sync_detail_requests(&mut self) {
        // Only containers support Logs/Stats/Exec; other sections show Inspect.
        if self.section != Section::Containers
            && matches!(
                self.detail_tab,
                DetailTab::Logs | DetailTab::Stats | DetailTab::Exec
            )
        {
            self.detail_tab = DetailTab::Inspect;
        }

        match self.detail_tab {
            DetailTab::Logs => {
                if self.section == Section::Containers {
                    if let Some(target) = self.selected_container_target() {
                        if self.logs_target.as_deref() != Some(target.as_str()) {
                            self.logs_target = Some(target.clone());
                            self.logs_text = "loading logs…".to_string();
                            if self.settings.log_follow {
                                self.send(UiRequest::StartLogFollow {
                                    target,
                                    timestamps: self.settings.log_timestamps,
                                });
                            } else {
                                self.send(UiRequest::StopLogFollow);
                                self.send(UiRequest::Logs {
                                    target,
                                    timestamps: self.settings.log_timestamps,
                                });
                            }
                        }
                    }
                }
            }
            DetailTab::Inspect => {
                if let Some(target) = self.current_inspect_target() {
                    if self.inspect_target.as_deref() != Some(target.as_str()) {
                        self.inspect_target = Some(target.clone());
                        self.inspect_text = "loading…".to_string();
                        self.send(UiRequest::Inspect { target });
                    }
                }
            }
            DetailTab::Stats | DetailTab::Exec => {}
        }

        // Stop following logs once when the Logs tab stops being the active view.
        if self.detail_tab != DetailTab::Logs && self.logs_target.is_some() {
            self.logs_target = None;
            self.send(UiRequest::StopLogFollow);
        }
    }

    /// Reload the Logs view for the current selection using current follow/ts.
    pub(crate) fn reload_logs(&mut self) {
        self.logs_target = None; // force sync_detail_requests to refetch
    }

    pub(crate) fn running_count(&self) -> usize {
        self.containers
            .iter()
            .filter(|c| c.state().is_running())
            .count()
    }

    /// The image row whose `repository:tag` matches `reference`, comparing
    /// registry-aware canonical forms.
    pub(crate) fn image_for_ref(&self, reference: &str) -> Option<&Image> {
        let want = crate::wslc::types::canonical_image_ref(reference);
        self.images
            .iter()
            .find(|image| crate::wslc::types::canonical_image_ref(&image.reference()) == want)
    }

    /// Whether the container runs the image its tag currently points at.
    pub(crate) fn update_state(&self, container: &Container) -> UpdateState {
        // Keyed by name, not id: list ids are short while inspect ids are full.
        let name = container.name.trim_start_matches('/');
        let Some(profile) = self.profiles.get(name) else {
            return UpdateState::Unknown;
        };
        match self.image_for_ref(&profile.image) {
            None => UpdateState::TagMissing,
            Some(image) if image.id.trim().is_empty() => UpdateState::Unknown,
            Some(image) if crate::wslc::types::image_id_matches(&image.id, &profile.image_id) => {
                UpdateState::UpToDate
            }
            Some(_) => UpdateState::UpdateAvailable,
        }
    }

    /// Number of containers whose tag has moved on since they were created.
    pub(crate) fn update_count(&self) -> usize {
        self.containers
            .iter()
            .filter(|c| self.update_state(c) == UpdateState::UpdateAvailable)
            .count()
    }

    pub(crate) fn running_operation_count(&self) -> usize {
        self.operations
            .iter()
            .filter(|r| r.status == OperationStatus::Running)
            .count()
    }

    /// Whether a batch rebuild is currently queued/running. Used to disable a
    /// second Update all (and per-row Update) so two batches cannot overlap.
    pub(crate) fn batch_update_running(&self) -> bool {
        self.operations.iter().any(|r| {
            r.status == OperationStatus::Running
                && r.label.starts_with("update ")
                && r.label.contains("container(s)")
        })
    }

    /// Inspect every container once and cache rebuildable profiles. Runs on
    /// the slow lane, so 27 containers do not freeze the 5 s snapshot.
    pub(crate) fn scan_profiles(&mut self) {
        if self.operation_running("scan updates") {
            return;
        }
        let targets: Vec<String> = self.containers.iter().map(Container::target).collect();
        self.profiles_scanned = Some(Instant::now());
        self.profiles_errors.clear();
        self.send_tracked("scan updates", UiRequest::InspectProfiles { targets });
    }

    /// Scan when the Updates page is first opened, or after 30 s.
    pub(crate) fn maybe_scan_profiles(&mut self) {
        if self.section != Section::Updates || self.containers.is_empty() {
            return;
        }
        let stale = self
            .profiles_scanned
            .map(|at| at.elapsed() > std::time::Duration::from_secs(30))
            .unwrap_or(true);
        if stale {
            self.scan_profiles();
        }
    }

    /// Re-import the `wslc-menu.ps1` presets, appending only those whose name is
    /// not already in the library (user-added and edited entries are preserved).
    pub(crate) fn restore_command_presets(&mut self) {
        let existing: std::collections::HashSet<String> =
            self.saved_commands.iter().map(|c| c.name.clone()).collect();
        let mut added = 0usize;
        for preset in default_saved_commands() {
            if !existing.contains(&preset.name) {
                self.saved_commands.push(preset);
                added += 1;
            }
        }
        if added == 0 {
            self.show_toast("all presets already present", false);
        } else {
            self.show_toast(format!("restored {added} preset command(s)"), false);
        }
    }

    // ---- login autostart / tray ---------------------------------------------

    /// Write (or clear) the login Run-key entry after a settings change.
    pub(crate) fn apply_autostart(&mut self) {
        let enabled = self.settings.autostart_enabled;
        match crate::autostart::set_enabled(enabled, self.settings.autostart_silent) {
            Ok(()) if enabled => self.show_toast("start with Windows enabled", false),
            Ok(()) => self.show_toast("start with Windows disabled", false),
            Err(e) => self.show_toast(format!("autostart update failed: {e}"), true),
        }
        self.persist_autostart_preferences();
    }

    /// Save login-related settings immediately (not on eframe's 30 s autosave).
    pub(crate) fn persist_autostart_preferences(&mut self) {
        let preferences = autostart_preferences_from_settings(&self.settings);
        if let Err(e) = crate::autostart::save_preferences(&preferences) {
            self.show_toast(format!("autostart settings save failed: {e}"), true);
        }
    }

    /// Whether a container (by display name) is checked for autostart.
    pub(crate) fn container_autostart(&self, name: &str) -> bool {
        self.settings.autostart_containers.iter().any(|n| n == name)
    }

    /// Check / uncheck a container for autostart (persisted with the settings).
    ///
    /// Checking a container also turns on the global login entry: the two used
    /// to be independent, so users could tick containers and still get nothing
    /// after a reboot because "Start with Windows" was off.
    pub(crate) fn set_container_autostart(&mut self, name: &str, on: bool) {
        let present = self.container_autostart(name);
        if on && !present {
            self.settings.autostart_containers.push(name.to_string());
            if !self.settings.autostart_enabled {
                self.settings.autostart_enabled = true;
                self.settings.close_to_tray = true;
                self.apply_autostart();
                return;
            }
        } else if !on && present {
            self.settings.autostart_containers.retain(|n| n != name);
        }
        self.persist_autostart_preferences();
    }

    /// Apply tray-icon interactions (left click / context menu).
    fn handle_tray_events(&mut self, ctx: &egui::Context) {
        let commands = match &self.tray {
            Some(tray) => tray.drain(),
            None => return,
        };
        for command in commands {
            match command {
                TrayCommand::ShowWindow => {
                    if let Some(tray) = &self.tray {
                        tray.show_window();
                    }
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    self.window_visible = true;
                    self.sync_polling_context();
                    if std::mem::take(&mut self.tray_hint_pending) {
                        self.show_toast("app is still running in the tray", false);
                    }
                }
                TrayCommand::HideWindow => {
                    if let Some(tray) = &self.tray {
                        tray.hide_window();
                    }
                    self.window_visible = false;
                    self.poll_visible = false;
                    self.sync_polling_context();
                }
                TrayCommand::Quit => {
                    // Mark the quit as intentional so close-to-tray does not
                    // intercept it.
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }
}

impl eframe::App for WslcDesktopApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // Apply the saved UI scale once, on the first frame. By now egui has
        // received the native/OS scale factor, so `set_pixels_per_point` computes
        // the zoom correctly and startup scaling matches a later drag-to-rescale.
        if !self.scale_initialized {
            ctx.set_pixels_per_point(self.settings.ui_scale);
            self.scale_initialized = true;
        }

        // The tray callbacks need the native handle to restore/close the
        // window while egui is idle (hidden windows stop getting updates).
        if let Some(tray) = &self.tray {
            if let Some(hwnd) = frame_window_handle(frame) {
                tray.set_window_handle(hwnd);
            }
        }

        // A native tray "Quit" posts WM_CLOSE and sets this flag. Consume it
        // before the close-to-tray check so the close is not canceled.
        if self
            .tray
            .as_ref()
            .is_some_and(crate::tray::Tray::take_quit_requested)
        {
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        // eframe's glow backend always shows the window after its first paint
        // (to avoid a white flash), even when `with_visible(false)` was asked
        // for. Hide on the next frame, after that show has happened.
        self.frames_seen = self.frames_seen.saturating_add(1);
        if self.silent_launch_pending {
            if self.frames_seen >= 2 {
                self.silent_launch_pending = false;
                if let Some(tray) = &self.tray {
                    tray.hide_window();
                }
                self.window_visible = false;
                self.poll_visible = false;
                self.sync_polling_context();
            } else {
                // Do not wait for the 500 ms status-bar repaint: hide as soon
                // as the first frame has been painted.
                ctx.request_repaint();
            }
        }

        // Tray icon interactions (may show/hide the window or request a quit).
        self.handle_tray_events(ctx);

        // Window close button: keep the app alive in the tray unless the user
        // is quitting explicitly (tray "Quit" or exit-after-autostart).
        if ctx.input(|i| i.viewport().close_requested())
            && !self.quitting
            && self.settings.close_to_tray
            && self.tray.is_some()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if let Some(tray) = &self.tray {
                tray.hide_window();
            }
            self.window_visible = false;
            self.poll_visible = false;
            self.sync_polling_context();
            self.tray_hint_pending = true;
        }

        // Manual minimize also stops polling; restore triggers an immediate
        // snapshot in the worker.
        self.sync_poll_visibility(ctx);

        self.drain_events();

        // Global keyboard shortcuts.
        if ctx.input(|i| i.key_pressed(egui::Key::F5)) {
            self.send(UiRequest::RefreshNow);
        }

        self.sync_detail_requests();

        self.top_bar(ctx);
        self.sidebar(ctx);
        self.maybe_scan_profiles();
        self.status_bar(ctx);
        // The saved-commands library has no per-item detail; give it the full pane.
        if !matches!(
            self.section,
            Section::Commands | Section::Updates | Section::Operations
        ) {
            self.detail_panel(ctx);
        }
        self.central_table(ctx);

        self.draw_confirm(ctx);
        self.draw_run_dialog(ctx);
        self.draw_rebuild_dialog(ctx);
        self.draw_backup_dialog(ctx);
        self.draw_volume_dialog(ctx);
        self.draw_network_dialog(ctx);
        self.draw_pull_dialog(ctx);
        self.draw_command_dialog(ctx);
        self.draw_toast(ctx);

        // No idle repaint here. The worker wakes this UI after each poll, each
        // action, and each log chunk; a timer would only redraw unchanged data.
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, SETTINGS_KEY, &self.settings);
        eframe::set_value(storage, SAVED_COMMANDS_KEY, &self.saved_commands);
        // Keep the immediately-saved login copy current as well.
        let _ = crate::autostart::save_preferences(&autostart_preferences_from_settings(
            &self.settings,
        ));
    }
}

impl Drop for WslcDesktopApp {
    fn drop(&mut self) {
        // Ask the worker to stop any log stream and exit cleanly.
        let _ = self.worker.tx.send(UiRequest::Shutdown);
    }
}

/// Extract the native HWND from eframe's frame so tray callbacks can act
/// without waiting for an egui update.
#[cfg(windows)]
fn frame_window_handle(frame: &eframe::Frame) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match frame.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

#[cfg(not(windows))]
fn frame_window_handle(_frame: &eframe::Frame) -> Option<isize> {
    None
}

/// Register the bundled Noto Sans SC subset so CJK text renders correctly.
///
/// egui's default fonts cover only Latin/symbol glyphs, so Chinese would show
/// as tofu boxes (□). We append our subset as a fallback on both the
/// proportional and monospace families: Latin keeps egui's crisp default face,
/// and any Chinese codepoint falls through to Noto Sans SC.
fn install_fonts(ctx: &egui::Context) {
    const CJK_FONT: &[u8] = include_bytes!("../assets/fonts/NotoSansSC-Subset.otf");

    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "noto_sans_sc".to_owned(),
        egui::FontData::from_static(CJK_FONT),
    );

    // Append (not prepend) so ASCII still uses egui's default proportional font;
    // CJK codepoints are picked up from our fallback.
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("noto_sans_sc".to_owned());
    }

    ctx.set_fonts(fonts);
}

/// Apply the egui dark or light visuals.
fn apply_theme(ctx: &egui::Context, dark: bool) {
    ctx.set_visuals(if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    });
}

/// Local-only preset override file (never committed; see `.gitignore`).
///
/// 放在 exe 同目录或工作目录下即可整体接管/补充内置预设，用于保存含真实
/// 凭据与内网地址的个人命令——这类内容不进 git，仓库里只有占位符版本。
const LOCAL_PRESETS_FILE: &str = "presets.local.json";

/// The effective preset library: builtin seeds overridden/extended by any
/// local `presets.local.json` entries (matched by name).
fn default_saved_commands() -> Vec<SavedCommand> {
    let local = load_local_presets().unwrap_or_default();
    merge_presets(builtin_presets(), local)
}

/// Candidate directories for [`LOCAL_PRESETS_FILE`]: the exe's folder first
/// (portable layout), then the working directory (dev `cargo run` layout).
fn local_preset_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd);
    }
    dirs
}

/// Read and parse the local override file. Returns `None` when absent;
/// a malformed or empty file is ignored (falling back to builtin) instead of
/// locking the user out of a usable library.
fn load_local_presets() -> Option<Vec<SavedCommand>> {
    for dir in local_preset_dirs() {
        let path = dir.join(LOCAL_PRESETS_FILE);
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(presets) = parse_presets_json(&text) {
                if !presets.is_empty() {
                    return Some(presets);
                }
            }
        }
    }
    None
}

/// Parse the local override JSON (an array of SavedCommand objects).
fn parse_presets_json(text: &str) -> serde_json::Result<Vec<SavedCommand>> {
    serde_json::from_str(text)
}

/// Overlay `local` entries onto `builtin`: same-name entries replace the
/// builtin seed (that is how real credentials override placeholders), new
/// names are appended in order.
fn merge_presets(builtin: Vec<SavedCommand>, local: Vec<SavedCommand>) -> Vec<SavedCommand> {
    let mut merged = builtin;
    for entry in local {
        match merged.iter_mut().find(|p| p.name == entry.name) {
            Some(slot) => *slot = entry,
            None => merged.push(entry),
        }
    }
    merged
}

/// The builtin seed library imported from `wslc-menu.ps1`: 27 homelab
/// containers, each a full `wslc run …` command line ready to run or edit.
/// 真实凭据/内网地址一律占位化后入库；个人真实值放 presets.local.json。
fn builtin_presets() -> Vec<SavedCommand> {
    let sc = |name: &str, description: &str, command: &str| SavedCommand {
        name: name.to_string(),
        description: description.to_string(),
        command: command.to_string(),
    };
    vec![
        sc(
            "qinglong",
            "青龙面板",
            r#"wslc run -d -v "C:\docker\qinglong\data:/ql/data" -p 8383:5700 -e QlBaseUrl="/" -e QlPort="5700" --name qinglong -h qinglong docker.1panel.live/whyour/qinglong:latest"#,
        ),
        sc(
            "cookiecloud",
            "Cookie Cloud",
            r#"wslc run -d -p 8082:8088 --name cookiecloud -e API_ROOT=/cookie docker.1panel.live/easychen/cookiecloud:latest"#,
        ),
        sc(
            "cross-seed",
            "Cross-Seed 辅种",
            r#"wslc run -d --name cross-seed -p 2468:2468 -v "C:\docker\cross-seed\config:/config" docker.1panel.live/crossseed/cross-seed:latest daemon"#,
        ),
        sc(
            "network-panel",
            "Net Panel 刷流",
            r#"wslc run -d --name network-panel -p 8080:80 docker.1panel.live/netart/network-panel:latest"#,
        ),
        sc(
            "openspeedtest",
            "OpenSpeedTest 测速",
            r#"wslc run --name openspeedtest -d -p 4000:3000 -p 4001:3001 docker.1panel.live/openspeedtest/latest"#,
        ),
        sc(
            "bili_tool_web",
            "B站工具箱",
            r#"wslc run -d --name bili_tool_web -t -v "C:\docker\bili_tool_web\Logs:/app/Logs" -v "C:\docker\bili_tool_web\config:/app/config" -p 2233:8080 -e TZ=Asia/Shanghai -e DailyTaskConfig__Cron="0 0 15 * * ?" ghcr.nju.edu.cn/raywangqvq/bili_tool_web"#,
        ),
        sc(
            "jackett",
            "Jackett 索引器",
            r#"wslc run -d --name jackett -e PUID=1000 -e PGID=1000 -e TZ=Etc/UTC -e AUTO_UPDATE=true -p 9117:9117 -v "C:\docker\jackett\config:/config" -v "C:\docker\jackett\downloads:/downloads" -v "C:\docker\mi-gpt\resolv.conf:/etc/resolv.conf" docker.1panel.live/linuxserver/jackett:latest"#,
        ),
        sc(
            "home-assistant",
            "Home Assistant",
            r#"wslc run -d --name home-assistant -e TZ=Asia/Shanghai -v "C:\docker\home_assistant\config:/config" -p 8123:8123 docker.1panel.live/homeassistant/home-assistant"#,
        ),
        sc(
            "IYUUPlus",
            "IYUUPlus 辅种",
            r#"wslc run -d -v "C:\docker\IYUU\db:/IYUU/db" -v "C:\Users\Schal\AppData\Local\qBittorrent\BT_backup:/BT_backup" -p 8787:8787 --name IYUUPlus docker.1panel.live/iyuucn/iyuuplus"#,
        ),
        sc(
            "IYUUPlus-dev",
            "IYUUPlus 开发版",
            r#"wslc run -itd -v "C:\docker\iyuu-dev\iyuu:/iyuu" -v "C:\docker\iyuu-dev\data:/data" -p 8780:8780 --name IYUUPlus-dev docker.1panel.live/iyuucn/iyuuplus-dev:latest"#,
        ),
        sc(
            "elmmb",
            "饿了么点赞",
            r#"wslc run -id --name elmmb -h elmmb -p 3002:3000 -v "C:\docker\elmmb:/etc/lb/Config" docker.1panel.live/luobook/elmmb:latest"#,
        ),
        sc(
            "github-rss-aggregator",
            "GitHub RSS 聚合",
            r#"wslc run -d --name github-rss-aggregator --network bridge -p 5000:5000 -e TZ=Asia/Shanghai -e http_proxy=http://<proxy-host>:7890 -e https_proxy=http://<proxy-host>:7890 -e all_proxy=http://<proxy-host>:7890 -v "C:\docker\github-rss-aggregator:/app" -w /app docker.1panel.live/library/python:3.11 bash -c "apt-get update && apt-get install -y git curl && rm -rf /tmp/repo && git clone https://github.com/NOwin111/GitHub-RSS-Aggregator.git /tmp/repo && cp -r /tmp/repo/* /app/ && pip install flask feedparser requests && python github_rss_aggregator.py""#,
        ),
        sc(
            "qdtoday",
            "QD今日签到",
            r#"wslc run -d -p 8923:80 -v "C:\docker\qdtoday\config:/usr/src/app/config" --name qdtoday docker.1panel.live/qdtoday/qd"#,
        ),
        sc(
            "quark-auto-save",
            "夸克自动转存",
            r#"wslc run -d -p 5005:5005 -e WEBUI_USERNAME=admin -e WEBUI_PASSWORD=<your-password> -v "C:\docker\quark-auto-save\config:/app/config" -v "C:\docker\quark-auto-save\media:/media" --name quark-auto-save registry.cn-shenzhen.aliyuncs.com/cp0204/quark-auto-save:latest"#,
        ),
        sc(
            "rabbitpro",
            "RabbitPro",
            r#"wslc run --name rabbitpro -p 5701:1234 -d -v "C:\docker\rabbit\data:/Rabbit/data" -it docker.1panel.live/ht944/rabbitpro:latest"#,
        ),
        sc(
            "peerbanhelper",
            "PeerBanHelper 封禁",
            r#"wslc run -d --name peerbanhelper -p 9898:9898 -v "C:\docker\peerbanhelper:/app/data/" registry.cn-hangzhou.aliyuncs.com/ghostchu/peerbanhelper"#,
        ),
        sc(
            "postgresql_mp",
            "PostgreSQL (MoviePilot)",
            r#"wslc run -d --name postgresql_mp -p 5433:5432 -e POSTGRES_DB=moviepilot -e POSTGRES_USER=moviepilot -e POSTGRES_PASSWORD=<your-password> -v "C:\docker\postgresql_mp:/var/lib/postgresql" docker.1panel.live/library/postgres"#,
        ),
        sc(
            "redis_mp",
            "Redis (MoviePilot)",
            r#"wslc run --name redis_mp -p 6379:6379 -v "C:\docker\redis\data:/data" -d docker.1panel.live/library/redis redis-server --save 600 1 --requirepass <your-password>"#,
        ),
        sc(
            "smartdns",
            "SmartDNS",
            r#"wslc run -d --name smartdns --network host -p 9053:9053/udp -p 6080:6080 -v "C:\docker\smartdns\data\etc\smartdns:/etc/smartdns" -v "C:\docker\smartdns\data\var\lib\smartdns:/var/lib/smartdns" -v "C:\docker\smartdns\data\var\log\smartdns:/var/log/smartdns" docker.1panel.live/pymumu/smartdns:latest"#,
        ),
        sc(
            "pt-accelerator",
            "PT加速器",
            r#"wslc run -d --name pt-accelerator --network host -v "C:\Windows\System32\drivers\etc\hosts:/etc/hosts" -v "C:\docker\PT-Accelerator\config:/app/config" -v "C:\docker\PT-Accelerator\logs:/app/logs" -e TZ=Asia/Shanghai docker.1panel.live/eternalcurse/pt-accelerator:latest"#,
        ),
        sc(
            "seedcross",
            "SeedCross",
            r#"wslc run -d --name seedcross --network host -v "C:\docker\seedcross\db:/code/seedcross\db" -p 8019:8019 docker.1panel.live/ccf2012/seedcross:latest"#,
        ),
        sc(
            "seedhound",
            "ReseedHound 自动补种",
            r#"wslc run -d --name seedhound -e SEEDHOUND_MODE=schedule -v "C:\docker\seedhound:/app" ghcr.io/schalkiii/reseedhound:latest"#,
        ),
        sc(
            "mtranserver",
            "MT翻译服务",
            r#"wslc run -d --name mtranserver -p 8989:8989 -v "C:\docker\mtranserver\models:/app/models" -v "C:\docker\mtranserver\config.ini:/app/config.ini" docker.1panel.live/xxnuo/mtranserver:latest"#,
        ),
        sc(
            "pansou-app",
            "Pansou 网盘搜索",
            r#"wslc run -d --name pansou-app -p 8111:80 -e DOMAIN=localhost -e PANSOU_PORT=8888 -e PANSOU_HOST=127.0.0.1 -e SOCKS5_PROXY=socks5://<proxy-host>:7890 -e HTTP_PROXY=http://<proxy-host>:7890 -e HTTPS_PROXY=https://<proxy-host>:7890 -v "pansou-data:/app/data" -v "pansou-logs:/app/logs" ghcr.nju.edu.cn/fish2018/pansou-web:latest"#,
        ),
        sc(
            "Reseed-Puppy-Dev",
            "Reseed Puppy Dev",
            r#"wslc run -d --name Reseed-Puppy-Dev -v "C:\docker\reseed-puppy-dev\database:/reseed-puppy/database" -v "C:\CommonTools\qBittorrent_4.6.7_portable\Profile\qBittorrent\data\BT_backup:/reseed-puppy/public/qb" -p 8091:1997 docker.1panel.live/szzhoubanxian/reseed-puppy:dev"#,
        ),
        sc(
            "reseed-puppy",
            "Reseed Puppy PHP",
            r#"wslc run -d --name reseed-puppy -v "C:\docker\reseed-puppy-php\database:/reseed-puppy-php/database" -v "C:\CommonTools\qBittorrent_4.6.7_portable\Profile\qBittorrent\data\BT_backup:/reseed-puppy-php/public/torrents" -p 8081:1919 docker.1panel.live/szzhoubanxian/reseed-puppy:latest"#,
        ),
        sc(
            "pt-invite-watcher",
            "PT邀请监控",
            r#"wslc run -d --name pt-invite-watcher -p 8003:8080 -v "C:\docker\pt_invite_watcher\data:/data" -e PTIW_DB_PATH="/data/ptiw.db" docker.1panel.live/helloworldz1024/pt-invite-watcher:latest"#,
        ),
    ]
}

/// Color for a container state badge.
pub(crate) fn state_color(state: crate::wslc::ContainerState) -> Color32 {
    use crate::wslc::ContainerState::*;
    match state {
        Running => Color32::from_rgb(0x3f, 0xb9, 0x50), // green
        Exited => Color32::from_rgb(0x9a, 0x9a, 0x9a),  // grey
        Paused => Color32::from_rgb(0xe0, 0xa0, 0x30),  // amber
        Created => Color32::from_rgb(0x4a, 0x9e, 0xff), // blue
        Unknown(_) => Color32::from_rgb(0xc0, 0x50, 0x50),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ab_glyph::{Font, FontRef};

    #[test]
    fn batch_progress_detail_reports_current_container() {
        assert_eq!(batch_progress_detail(0, 3, "web"), "0/3 done · running web");
        assert_eq!(batch_progress_detail(3, 3, ""), "3/3 done");
    }

    /// The bundled CJK subset must parse with egui's rasterizer (ab_glyph) and
    /// actually contain the Chinese glyphs we use, otherwise Chinese text would
    /// silently fall back to tofu boxes at runtime.
    #[test]
    fn bundled_cjk_font_has_chinese_glyphs() {
        const CJK_FONT: &[u8] = include_bytes!("../assets/fonts/NotoSansSC-Subset.otf");
        let font = FontRef::try_from_slice(CJK_FONT).expect("bundled CJK font should parse");
        for ch in ['青', '龙', '面', '板', '镜', '像', '容', '器'] {
            assert_ne!(
                font.glyph_id(ch).0,
                0,
                "font is missing glyph for {ch:?} (.notdef)"
            );
        }
        // ASCII must still be present for command lines / paths.
        assert_ne!(font.glyph_id('A').0, 0);

        // Geometric-shape sort arrows + the start/run glyph are bundled in the
        // CJK font itself (Noto Sans SC), so they must be present; otherwise
        // they would fall back to tofu on a host lacking the emoji font.
        for ch in ['▲', '▼', '▶'] {
            assert_ne!(
                font.glyph_id(ch).0,
                0,
                "font is missing UI glyph {ch:?} (.notdef)"
            );
        }
    }

    /// 多值字段按逗号/换行拆分并逐项 trim；含空格的 Windows 路径保持完整。
    #[test]
    fn run_dialog_list_keeps_space_paths() {
        assert_eq!(
            RunDialog::list("8080:80, 5432:5432\n9000:90"),
            vec!["8080:80", "5432:5432", "9000:90"]
        );
        assert_eq!(
            RunDialog::list(r"C:\a b:/data, named:/var"),
            vec![r"C:\a b:/data", "named:/var"]
        );
        assert!(RunDialog::list(" , ,").is_empty());
    }

    /// to_spec 对全部文本字段做 trim，多值字段经 list 拆分。
    #[test]
    fn run_dialog_to_spec_trims_fields() {
        let dialog = RunDialog {
            image: " nginx:latest ".into(),
            name: " web ".into(),
            ports: "8080:80".into(),
            env: " TZ=UTC ".into(),
            volumes: String::new(),
            network: " bridge ".into(),
            workdir: String::new(),
            user: String::new(),
            hostname: String::new(),
            memory: String::new(),
            cpus: String::new(),
            entrypoint: String::new(),
            command: r#" nginx -g "daemon off;" "#.into(),
            restart: " always ".into(),
            detach: true,
            auto_remove: false,
            publish_all: false,
            save_to_commands: false,
        };
        let spec = dialog.to_spec();
        assert_eq!(spec.image, "nginx:latest");
        assert_eq!(spec.name, "web");
        assert_eq!(spec.network, "bridge");
        assert_eq!(spec.restart, "always");
        assert_eq!(spec.env, vec!["TZ=UTC"]);
        assert_eq!(spec.ports, vec!["8080:80"]);
        assert_eq!(spec.command, r#"nginx -g "daemon off;""#);
    }

    /// stats 键统一截到 12 位（≥3.x 完整 ID 与 list 短 ID 的对齐基础）。
    #[test]
    fn stats_key_is_first_12_chars() {
        assert_eq!(
            stats_key("fdda489428e98d9391f3a8e3dbd43dd1f764701b"),
            "fdda489428e9"
        );
        assert_eq!(stats_key("fdda489428e9"), "fdda489428e9");
        assert_eq!(stats_key(""), "");
    }

    /// StatHistory 是环形缓冲：超限丢弃最老样本，只保留最新 MAX_HISTORY 个。
    #[test]
    fn stat_history_caps_samples() {
        let mut history = StatHistory::default();
        for i in 0..(MAX_HISTORY * 2) {
            history.push(i as f64, i as f64);
        }
        assert_eq!(history.cpu.len(), MAX_HISTORY);
        assert_eq!(history.mem.len(), MAX_HISTORY);
        assert_eq!(*history.cpu.back().unwrap(), (MAX_HISTORY * 2 - 1) as f64);
    }

    /// 五种状态徽章颜色互不相同（避免未来改动把两类状态撞成同色）。
    #[test]
    fn state_colors_are_distinct() {
        use crate::wslc::ContainerState::{Created, Exited, Paused, Running, Unknown};
        let colors = [
            state_color(Running),
            state_color(Exited),
            state_color(Paused),
            state_color(Created),
            state_color(Unknown(9)),
        ];
        for i in 0..colors.len() {
            for j in i + 1..colors.len() {
                assert_ne!(colors[i], colors[j], "colors {i} and {j} are identical");
            }
        }
    }

    /// 内置预设不得包含真实凭据或内网地址（曾随仓库公开，作回归护栏），
    /// 且每条都必须是可直接一键运行的 `wslc run …` 行。
    #[test]
    fn saved_command_presets_are_sanitized_and_runnable() {
        for preset in builtin_presets() {
            assert!(
                !preset.command.contains("5329800"),
                "preset `{}` leaks a password",
                preset.name
            );
            assert!(
                !preset.command.contains("192.168."),
                "preset `{}` leaks an intranet address",
                preset.name
            );
            assert!(
                preset.command.trim_start().starts_with("wslc run "),
                "preset `{}` is not a `wslc run …` line",
                preset.name
            );
        }
    }

    /// 本地覆盖文件按 name 替换同名内置项、新名字按序追加。
    #[test]
    fn merge_presets_overrides_by_name_and_appends_new() {
        let builtin = vec![
            SavedCommand {
                name: "a".into(),
                description: "old a".into(),
                command: "wslc run -d --name a img-a".into(),
            },
            SavedCommand {
                name: "b".into(),
                description: "b".into(),
                command: "wslc run -d --name b img-b".into(),
            },
        ];
        let local = vec![
            SavedCommand {
                name: "a".into(),
                description: "real a".into(),
                command: "wslc run -d --name a img-a -e PASSWORD=x".into(),
            },
            SavedCommand {
                name: "c".into(),
                description: "new c".into(),
                command: "wslc run -d --name c img-c".into(),
            },
        ];
        let merged = merge_presets(builtin, local);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].description, "real a");
        assert_eq!(merged[1].description, "b");
        assert_eq!(merged[2].description, "new c");
    }

    #[test]
    fn saved_command_name_prefers_container_then_image_stem() {
        assert_eq!(saved_command_name("web", "a/b/c:tag"), "web");
        assert_eq!(saved_command_name("  ", "alpine"), "alpine");
        assert_eq!(
            saved_command_name("", "registry.example.com:5000/ns/app:1.2"),
            "app"
        );
        assert_eq!(saved_command_name("", ""), "run");
    }

    #[test]
    fn upsert_saved_command_replaces_same_name() {
        let mut commands = vec![SavedCommand {
            name: "web".into(),
            description: "old".into(),
            command: "wslc run -d --name web old".into(),
        }];
        let added = upsert_saved_command(
            &mut commands,
            SavedCommand {
                name: "web".into(),
                description: "new".into(),
                command: "wslc run -d --name web new".into(),
            },
        );
        assert!(!added, "same name must overwrite");
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command, "wslc run -d --name web new");

        let added = upsert_saved_command(
            &mut commands,
            SavedCommand {
                name: "db".into(),
                description: String::new(),
                command: "wslc run -d --name db img".into(),
            },
        );
        assert!(added, "new name must append");
        assert_eq!(commands.len(), 2);
    }

    /// 本地覆盖文件解析：合法数组成功；坏 JSON 报错（由调用方回退内置）。
    #[test]
    fn parse_presets_json_validates_shape() {
        let good = r#"[
            {"name":"redis_mp","description":"Redis","command":"wslc run --name redis_mp --requirepass \"secret\""}
        ]"#;
        let presets = parse_presets_json(good).unwrap();
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].name, "redis_mp");
        assert!(parse_presets_json("not json").is_err());
        assert!(parse_presets_json("[]").unwrap().is_empty());
    }

    // ---- login autostart decision logic -------------------------------------

    /// 旧设置载荷（无 autostart/tray 字段）反序列化必须回落默认值，
    /// 且新字段可完整往返——否则升级会清空用户的勾选名单。
    #[test]
    fn settings_missing_autostart_fields_fall_back_to_defaults() {
        let old = r#"{"dark_mode":false,"auto_refresh":false,"log_timestamps":true,"log_follow":false,"ui_scale":1.2}"#;
        let settings: Settings =
            serde_json::from_str(old).expect("pre-autostart settings payload should load");
        assert!(!settings.autostart_enabled);
        assert!(settings.autostart_silent, "silent login start defaults on");
        assert!(settings.close_to_tray, "close-to-tray defaults on");
        assert!(!settings.exit_after_autostart);
        assert!(settings.autostart_containers.is_empty());
        assert_eq!(settings.ui_scale, 1.2);

        let mut updated = settings;
        updated.autostart_enabled = true;
        updated.autostart_containers = vec!["web".into(), "db".into()];
        let json = serde_json::to_string(&updated).expect("settings should serialize");
        let back: Settings = serde_json::from_str(&json).expect("settings should deserialize");
        assert!(back.autostart_enabled);
        assert_eq!(back.autostart_containers, vec!["web", "db"]);
    }

    /// 旧版本只把勾选名单写进 eframe 设置、全局开关仍为关；首次升级时
    /// 应把“已勾选容器”视为登录启动的明确意图，自动补开全局开关。
    #[test]
    fn legacy_checked_containers_enable_global_autostart_once() {
        let mut settings = Settings {
            autostart_containers: vec!["web".into()],
            ..Settings::default()
        };
        assert!(!settings.autostart_enabled);
        assert!(migrate_legacy_autostart(&mut settings));
        assert!(settings.autostart_enabled);
        assert!(settings.close_to_tray);
        assert_eq!(settings.autostart_containers, vec!["web"]);
    }

    /// 没有勾选任何容器时不得凭空打开开机启动。
    #[test]
    fn legacy_migration_keeps_autostart_off_without_containers() {
        let mut settings = Settings::default();
        assert!(!migrate_legacy_autostart(&mut settings));
        assert!(!settings.autostart_enabled);
    }

    /// 立即落盘的偏好与内存设置必须互相对应，重启后不会丢勾选。
    #[test]
    fn autostart_preferences_roundtrip_settings() {
        let settings = Settings {
            autostart_enabled: true,
            autostart_silent: true,
            autostart_containers: vec!["web".into(), "db".into()],
            ..Settings::default()
        };
        let preferences = autostart_preferences_from_settings(&settings);
        let mut restored = Settings::default();
        apply_autostart_preferences(&mut restored, &preferences);
        assert!(restored.autostart_enabled);
        assert_eq!(restored.autostart_containers, vec!["web", "db"]);
    }
}
