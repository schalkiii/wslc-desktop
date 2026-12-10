//! Background worker that talks to `wslc` off the UI thread.
//!
//! The egui UI thread must never block. All wslc calls run on a dedicated
//! thread. The UI sends [`UiRequest`]s and receives [`WorkerEvent`]s over
//! channels; the worker polls the snapshot on a fixed cadence and pumps any
//! active `logs --follow` stream.
//!
//! Long-running requests (pulls, foreground runs, lifecycle actions, execs)
//! go to a single serialized "slow lane" thread instead of the polling thread:
//! a 600 s image pull must not freeze the 5 s snapshot refresh. Only one slow
//! request runs at a time, maintaining the previous action-ordering semantics.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use crate::wslc::{
    profile::{parse_inspect_output, write_bundle, ContainerProfile},
    Container, Image, LogOptions, LogStream, Network, RunSpec, Stat, Volume, WslcClient,
};

/// Snapshot poll cadence (containers + images + volumes + networks + stats).
///
/// `wslc list`/`images`/`volume list`/`network list` cost roughly 0.5 s of CPU
/// per round on a 7-container host. Polling them every 2 s kept one core busy
/// almost continuously for no visible benefit; 5 s still feels live because
/// actions trigger an immediate refresh.
const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// `wslc stats` takes ~2 s of wall time and ~50 ms of CPU. It is deliberately
/// slower than the list poll: CPU/MEM columns do not need 2 s freshness, and a
/// 10 s cadence keeps the table readable while cutting subprocess churn.
const STATS_INTERVAL: Duration = Duration::from_secs(10);

/// How long a login launch waits for the WSL VM / `wslc` to become usable.
const AUTOSTART_WAIT: Duration = Duration::from_secs(180);

/// Default number of log lines to tail.
pub const LOG_TAIL: u32 = 500;

/// One container in a batch rebuild. The image tag was already refreshed by
/// the per-container Pull check, so a batch does not pull again.
pub struct RebuildItem {
    pub profile: ContainerProfile,
    pub new_image: String,
}

/// Requests sent from the UI thread to the worker.
pub enum UiRequest {
    /// Force an immediate snapshot refresh.
    RefreshNow,
    /// Enable or disable periodic auto-refresh.
    SetAutoRefresh(bool),
    /// Window visibility; a hidden window stops spawning wslc processes.
    SetPollingContext { window_visible: bool },
    /// A container/image/volume/network lifecycle action.
    Action(Action),
    /// One-shot log tail for a container target.
    Logs { target: String, timestamps: bool },
    /// Begin a live `logs --follow` stream for a target.
    StartLogFollow { target: String, timestamps: bool },
    /// Stop any active log stream.
    StopLogFollow,
    /// Fetch `wslc inspect` text for a target.
    Inspect { target: String },
    /// Inspect many containers in one process and convert them into profiles
    /// (update scanner).
    InspectProfiles { targets: Vec<String> },
    /// Export one or more containers' creation parameters to `dir`.
    ExportBackups {
        dir: PathBuf,
        prefix: String,
        targets: Vec<String>,
    },
    /// Rebuild a container from its captured profile, optionally pulling the
    /// new image first. Writes an automatic backup before touching the old one.
    Rebuild {
        profile: Box<ContainerProfile>,
        new_image: String,
        pull: bool,
    },
    /// Rebuild several containers sequentially; stops at the first failure.
    RebuildBatch { items: Vec<RebuildItem> },
    /// Login launch: start the checked containers from the background worker.
    /// This must not depend on egui frames — a silent launch hides the window
    /// and stops its update loop.
    Autostart {
        names: Vec<String>,
        exit_after: bool,
    },
    /// Recreate a container from a backup profile, replacing an existing
    /// container with the same name.
    Restore { profile: Box<ContainerProfile> },
    /// Execute a command inside a running container.
    Exec {
        target: String,
        command: String,
        workdir: String,
        user: String,
    },
    /// Run a new container from a full spec (boxed to keep the enum small).
    Run(Box<RunSpec>),
    /// Run a raw, saved `wslc …` command line (from the command library).
    RunRawCommand { label: String, command: String },
    /// Pull an image by reference.
    Pull { reference: String },
    /// Create a named volume.
    CreateVolume { name: String, driver: String },
    /// Create a network.
    CreateNetwork { name: String },
    /// Ask the worker to exit.
    Shutdown,
}

/// A lifecycle action with a human label for feedback.
pub enum Action {
    Start(String),
    Stop(String),
    Restart(String),
    Kill(String),
    RemoveContainer(String),
    PruneContainers,
    RemoveImage(String),
    PruneImages,
    RemoveVolume(String),
    PruneVolumes,
    RemoveNetwork(String),
    PruneNetworks,
}

impl Action {
    /// Label shared by the Operations log and the worker's completion event.
    pub fn label(&self) -> String {
        match self {
            Action::Start(t) => format!("start {t}"),
            Action::Stop(t) => format!("stop {t}"),
            Action::Restart(t) => format!("restart {t}"),
            Action::Kill(t) => format!("kill {t}"),
            Action::RemoveContainer(t) => format!("remove {t}"),
            Action::PruneContainers => "prune containers".to_string(),
            Action::RemoveImage(t) => format!("rmi {t}"),
            Action::PruneImages => "prune images".to_string(),
            Action::RemoveVolume(t) => format!("volume remove {t}"),
            Action::PruneVolumes => "prune volumes".to_string(),
            Action::RemoveNetwork(t) => format!("network remove {t}"),
            Action::PruneNetworks => "prune networks".to_string(),
        }
    }
}

impl UiRequest {
    /// Operations-log label for requests that produce an `ActionDone` event.
    pub fn label(&self) -> Option<String> {
        match self {
            UiRequest::Action(action) => Some(action.label()),
            UiRequest::Pull { reference } => Some(format!("pull {reference}")),
            UiRequest::Run(spec) => Some(format!("run {}", spec.image)),
            UiRequest::RunRawCommand { label, .. } => Some(label.clone()),
            UiRequest::Rebuild { profile, .. } => Some(format!("update {}", profile.source_name)),
            UiRequest::RebuildBatch { items } => {
                Some(format!("update {} container(s)", items.len()))
            }
            UiRequest::Autostart { .. } => Some("start at login".to_string()),
            UiRequest::Restore { profile } => Some(format!("restore {}", profile.source_name)),
            UiRequest::ExportBackups { prefix, .. } => Some(format!("backup {prefix}")),
            UiRequest::InspectProfiles { .. } => Some("scan updates".to_string()),
            _ => None,
        }
    }
}

/// Events sent from the worker back to the UI thread.
pub enum WorkerEvent {
    /// wslc version string (or an error message).
    Version(Result<String, String>),
    /// A fresh snapshot of all resources.
    Snapshot {
        containers: Vec<Container>,
        images: Vec<Image>,
        volumes: Vec<Volume>,
        networks: Vec<Network>,
    },
    /// A fresh stats sample.
    Stats(Vec<Stat>),
    /// One-shot logs for a given target.
    Logs {
        target: String,
        text: Result<String, String>,
    },
    /// A follow stream (re)started; UI should clear its buffer for `target`.
    LogReset { target: String },
    /// One appended line from an active follow stream.
    LogLine { target: String, line: String },
    /// Inspect JSON for a given target.
    Inspect {
        target: String,
        text: Result<String, String>,
    },
    /// Container profiles captured by the update scanner. `errors` carries
    /// containers that could not be inspected (name + message).
    Profiles {
        profiles: Vec<ContainerProfile>,
        errors: Vec<String>,
    },
    /// Backup export result: file path and number of profiles written.
    BackupsExported {
        path: String,
        count: usize,
        skipped: Vec<String>,
    },
    /// Progress of a batch rebuild: how many finished and which one is running.
    BatchProgress {
        done: usize,
        total: usize,
        current: String,
    },
    /// Output of an `exec` invocation.
    Exec {
        target: String,
        text: Result<String, String>,
    },
    /// An action finished; carries a label and result for a toast.
    ActionDone {
        label: String,
        result: Result<String, String>,
    },
    /// A snapshot poll failed (e.g. wslc missing).
    SnapshotError(String),
}

/// Handle held by the UI thread.
pub struct WorkerHandle {
    pub tx: Sender<UiRequest>,
    pub rx: Receiver<WorkerEvent>,
}

/// Whether a request may block the polling thread for a long time.
///
/// `pull` / `run` use the 600 s timeout and lifecycle actions may boot the
/// WSL VM, so all of them are dispatched to [`SlowLane`]. Control requests
/// (refresh, auto-refresh, log-follow lifecycle, shutdown) stay synchronous.
fn is_slow_request(request: &UiRequest) -> bool {
    matches!(
        request,
        UiRequest::Action(_)
            | UiRequest::Logs { .. }
            | UiRequest::Inspect { .. }
            | UiRequest::InspectProfiles { .. }
            | UiRequest::ExportBackups { .. }
            | UiRequest::Rebuild { .. }
            | UiRequest::RebuildBatch { .. }
            | UiRequest::Autostart { .. }
            | UiRequest::Restore { .. }
            | UiRequest::Exec { .. }
            | UiRequest::Run(_)
            | UiRequest::RunRawCommand { .. }
            | UiRequest::Pull { .. }
            | UiRequest::CreateVolume { .. }
            | UiRequest::CreateNetwork { .. }
    )
}

/// Whether periodic snapshot/stats polling should run.
///
/// A hidden window has no observer, so polling it is pure overhead.
fn should_poll(window_visible: bool) -> bool {
    window_visible
}

/// FIFO queue for slow requests. `take_next` refuses to hand out work while
/// the lane is busy, which keeps actions serialized.
#[derive(Default)]
struct SlowQueue {
    pending: VecDeque<UiRequest>,
}

impl SlowQueue {
    fn push(&mut self, request: UiRequest) {
        self.pending.push_back(request);
    }

    fn take_next(&mut self, busy: bool) -> Option<UiRequest> {
        if busy {
            return None;
        }
        self.pending.pop_front()
    }
}

/// One-at-a-time lane for long-running wslc calls.
struct SlowLane {
    client: WslcClient,
    tx: Sender<WorkerEvent>,
    ctx: egui::Context,
    done_tx: Sender<()>,
    done_rx: Receiver<()>,
    busy: bool,
    queue: SlowQueue,
}

impl SlowLane {
    fn new(client: WslcClient, tx: Sender<WorkerEvent>, ctx: egui::Context) -> Self {
        let (done_tx, done_rx) = mpsc::channel();
        Self {
            client,
            tx,
            ctx,
            done_tx,
            done_rx,
            busy: false,
            queue: SlowQueue::default(),
        }
    }

    /// Queue a request and start it when the lane is idle.
    fn submit(&mut self, request: UiRequest) {
        self.queue.push(request);
        self.start_next();
    }

    fn start_next(&mut self) {
        let Some(request) = self.queue.take_next(self.busy) else {
            return;
        };
        self.busy = true;
        let client = self.client.clone();
        let tx = self.tx.clone();
        let done_tx = self.done_tx.clone();
        let ctx = self.ctx.clone();
        thread::spawn(move || {
            run_slow_request(&client, &tx, request);
            // The polling thread refreshes the snapshot on this signal; the
            // UI is repainted both here and there so a toast cannot be missed.
            let _ = done_tx.send(());
            ctx.request_repaint();
        });
    }

    /// Drain completion signals; returns true when at least one request
    /// finished (the caller then refreshes the snapshot on the polling thread).
    fn drain_done(&mut self) -> bool {
        let mut any = false;
        while self.done_rx.try_recv().is_ok() {
            self.busy = false;
            any = true;
        }
        if any {
            self.start_next();
        }
        any
    }
}

/// Execute one slow request, forwarding its result to the UI. Runs on the
/// slow-lane thread; it must not touch shared worker state.
fn run_slow_request(client: &WslcClient, tx: &Sender<WorkerEvent>, request: UiRequest) {
    match request {
        UiRequest::Logs { target, timestamps } => {
            let opts = LogOptions {
                tail: LOG_TAIL,
                timestamps,
            };
            let text = client.logs(&target, &opts).map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::Logs { target, text });
        }
        UiRequest::Inspect { target } => {
            let text = client
                .inspect(&target)
                .map(|raw| pretty_json(&raw))
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::Inspect { target, text });
        }
        UiRequest::InspectProfiles { targets } => {
            let (profiles, errors) = scan_profiles(client, &targets);
            let _ = tx.send(WorkerEvent::Profiles { profiles, errors });
        }
        UiRequest::ExportBackups {
            dir,
            prefix,
            targets,
        } => {
            let label = format!("backup {prefix}");
            match export_backups(client, &dir, &prefix, &targets) {
                Ok((path, count, skipped)) => {
                    let _ = tx.send(WorkerEvent::BackupsExported {
                        path: path.display().to_string(),
                        count,
                        skipped,
                    });
                    let _ = tx.send(WorkerEvent::ActionDone {
                        label,
                        result: Ok(String::new()),
                    });
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::ActionDone {
                        label,
                        result: Err(e),
                    });
                }
            }
        }
        UiRequest::Rebuild {
            profile,
            new_image,
            pull,
        } => {
            let label = format!("update {}", profile.source_name);
            let result = rebuild_container(client, &profile, &new_image, pull);
            let _ = tx.send(WorkerEvent::ActionDone { label, result });
        }
        UiRequest::RebuildBatch { items } => {
            let label = format!("update {} container(s)", items.len());
            let result = rebuild_batch(client, tx, &items);
            let _ = tx.send(WorkerEvent::ActionDone { label, result });
        }
        UiRequest::Autostart { names, exit_after } => {
            let result = start_autostart(client, tx, &names);
            let should_exit = exit_after && result.is_ok();
            let _ = tx.send(WorkerEvent::ActionDone {
                label: "start at login".to_string(),
                result,
            });
            if should_exit {
                // The window may be hidden and its egui loop asleep, so the
                // worker cannot rely on a UI frame to honor "quit when up".
                // Give the event channel a moment to flush, then exit.
                thread::spawn(|| {
                    thread::sleep(Duration::from_secs(1));
                    std::process::exit(0);
                });
            }
        }
        UiRequest::Restore { profile } => {
            let label = format!("restore {}", profile.source_name);
            let result = restore_profile(client, &profile);
            let _ = tx.send(WorkerEvent::ActionDone { label, result });
        }
        UiRequest::Exec {
            target,
            command,
            workdir,
            user,
        } => {
            let text = client
                .exec(&target, &command, &workdir, &user)
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::Exec { target, text });
        }
        UiRequest::Run(spec) => {
            let label = format!("run {}", spec.image);
            let result = client.run_container(&spec).map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::ActionDone { label, result });
        }
        UiRequest::RunRawCommand { label, command } => {
            let result = client.run_raw(&command).map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::ActionDone { label, result });
        }
        UiRequest::Pull { reference } => {
            let label = format!("pull {reference}");
            let result = client.pull_image(&reference).map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::ActionDone { label, result });
        }
        UiRequest::CreateVolume { name, driver } => {
            let label = format!("volume create {name}");
            let result = client
                .create_volume(&name, &driver)
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::ActionDone { label, result });
        }
        UiRequest::CreateNetwork { name } => {
            let label = format!("network create {name}");
            let result = client.create_network(&name).map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::ActionDone { label, result });
        }
        UiRequest::Action(action) => {
            let (label, result) = run_action(client, action);
            let _ = tx.send(WorkerEvent::ActionDone { label, result });
        }
        // Control requests are handled synchronously by `Worker` and never
        // reach the slow lane (see `is_slow_request`).
        UiRequest::RefreshNow
        | UiRequest::SetAutoRefresh(_)
        | UiRequest::SetPollingContext { .. }
        | UiRequest::StartLogFollow { .. }
        | UiRequest::StopLogFollow
        | UiRequest::Shutdown => {}
    }
}

/// Start the containers checked for login autostart.
///
/// Runs entirely on the slow lane: egui may be hidden (or not painted yet), so
/// the sequence cannot depend on snapshots reaching the UI. `wslc list` is
/// retried because the WSL VM can take a while to come up after login.
fn start_autostart(
    client: &WslcClient,
    tx: &Sender<WorkerEvent>,
    names: &[String],
) -> Result<String, String> {
    if names.is_empty() {
        return Ok("no containers checked for autostart".to_string());
    }

    let deadline = Instant::now() + AUTOSTART_WAIT;
    let containers = loop {
        match client.list_containers() {
            Ok(containers) => break containers,
            Err(e) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "wslc not ready after {}s: {e}",
                        AUTOSTART_WAIT.as_secs()
                    ));
                }
                thread::sleep(Duration::from_secs(2));
            }
        }
    };

    let total = names.len();
    let mut started = 0;
    let mut already = 0;
    let mut missing = Vec::new();
    let mut failed = Vec::new();

    for (index, name) in names.iter().enumerate() {
        let _ = tx.send(WorkerEvent::BatchProgress {
            done: index,
            total,
            current: name.clone(),
        });

        match containers.iter().find(|c| c.display_name() == *name) {
            None => missing.push(name.clone()),
            Some(container) if container.state().is_running() => already += 1,
            Some(container) => match client.start_container(&container.target()) {
                Ok(()) => started += 1,
                Err(e) => {
                    let message = e.to_string();
                    if message.to_ascii_lowercase().contains("already running") {
                        already += 1;
                    } else {
                        failed.push(format!("{name}: {message}"));
                    }
                }
            },
        }
    }

    let _ = tx.send(WorkerEvent::BatchProgress {
        done: total,
        total,
        current: String::new(),
    });

    let mut summary = format!(
        "autostart: {started} started, {already} already running, {} missing",
        missing.len()
    );
    if !missing.is_empty() {
        summary.push_str(&format!(" ({})", missing.join(", ")));
    }
    if failed.is_empty() {
        Ok(summary)
    } else {
        Err(format!("{summary}; failed: {}", failed.join("; ")))
    }
}

/// Inspect containers and convert them into rebuildable profiles.
///
/// A single `wslc inspect a b c` is much faster than one process per container,
/// but one bad target aborts the whole command; on failure this falls back to
/// per-target inspect so the healthy containers still yield profiles.
fn scan_profiles(client: &WslcClient, targets: &[String]) -> (Vec<ContainerProfile>, Vec<String>) {
    let mut profiles = Vec::new();
    let mut errors = Vec::new();

    match client.inspect_many(targets) {
        Ok(inspects) => {
            for inspect in inspects {
                match ContainerProfile::from_inspect(&inspect) {
                    Ok(profile) => profiles.push(profile),
                    Err(e) => errors.push(format!("{}: {e}", inspect.name)),
                }
            }
            if profiles.is_empty() && errors.is_empty() && !targets.is_empty() {
                errors.push("inspect returned no containers".to_string());
            }
        }
        Err(batch_error) => {
            for target in targets {
                match client.inspect(target) {
                    Ok(raw) => match parse_inspect_output(&raw) {
                        Ok(inspects) => {
                            for inspect in inspects {
                                match ContainerProfile::from_inspect(&inspect) {
                                    Ok(profile) => profiles.push(profile),
                                    Err(e) => errors.push(format!("{target}: {e}")),
                                }
                            }
                        }
                        Err(e) => errors.push(format!("{target}: {e}")),
                    },
                    Err(e) => errors.push(format!("{target}: {e}")),
                }
            }
            if profiles.is_empty() && errors.is_empty() {
                errors.push(batch_error.to_string());
            }
        }
    }

    (profiles, errors)
}

/// Capture the requested containers and write one backup bundle.
fn export_backups(
    client: &WslcClient,
    dir: &std::path::Path,
    prefix: &str,
    targets: &[String],
) -> Result<(PathBuf, usize, Vec<String>), String> {
    let (profiles, skipped) = scan_profiles(client, targets);
    if profiles.is_empty() {
        return Err(if skipped.is_empty() {
            "no containers to back up".to_string()
        } else {
            format!("backup failed: {}", skipped.join("; "))
        });
    }
    let count = profiles.len();
    let path = write_bundle(dir, prefix, profiles).map_err(|e| e.to_string())?;
    Ok((path, count, skipped))
}

/// Pull (optional) and rebuild one container from its captured profile.
///
/// Order matters: the backup is written before the old container is touched,
/// and a failed run falls back to the old image id. wslc cannot rename, so
/// stop → remove → run is the only swap path.
fn rebuild_container(
    client: &WslcClient,
    profile: &ContainerProfile,
    new_image: &str,
    pull: bool,
) -> Result<String, String> {
    let new_image = new_image.trim();
    if new_image.is_empty() {
        return Err("new image reference is empty".to_string());
    }

    if pull {
        client
            .pull_image(new_image)
            .map_err(|e| format!("pull {new_image} failed: {e}"))?;
    }

    let backup = write_bundle(
        &crate::wslc::backups_dir(),
        &format!("auto-{}", profile.source_name),
        vec![profile.clone()],
    )
    .map_err(|e| format!("cannot write pre-update backup: {e}"))?;

    // The container may already be stopped; only the removal result matters.
    let _ = client.stop_container(&profile.source_name);
    client
        .remove_container(&profile.source_name, true)
        .map_err(|e| format!("cannot remove old container: {e}"))?;

    let mut spec = profile.spec.clone();
    spec.image = new_image.to_string();

    match client.run_container(&spec) {
        Ok(output) => Ok(format!(
            "updated {} → {new_image} (backup {}){}",
            profile.source_name,
            backup.display(),
            if output.trim().is_empty() {
                String::new()
            } else {
                format!(" [{}]", output.trim())
            }
        )),
        Err(run_error) => {
            // Roll back to the image the old container actually used, which is
            // still present locally even if the tag has moved on.
            let mut rollback = profile.spec.clone();
            if !profile.image_id.trim().is_empty() {
                rollback.image = profile.image_id.clone();
            }
            match client.run_container(&rollback) {
                Ok(_) => Err(format!(
                    "new image failed: {run_error}; rolled back to old image {} (backup {})",
                    profile.image_id,
                    backup.display()
                )),
                Err(rollback_error) => Err(format!(
                    "new image failed: {run_error}; rollback failed: {rollback_error}; backup {}",
                    backup.display()
                )),
            }
        }
    }
}

/// Rebuild a batch one container at a time, stopping at the first failure.
/// Each item goes through [`rebuild_container`], so it still writes its own
/// `auto-*` backup and rolls back to the old image id if the new run fails.
fn rebuild_batch(
    client: &WslcClient,
    tx: &Sender<WorkerEvent>,
    items: &[RebuildItem],
) -> Result<String, String> {
    let total = items.len();
    let mut done = 0;
    for item in items {
        let _ = tx.send(WorkerEvent::BatchProgress {
            done,
            total,
            current: item.profile.source_name.clone(),
        });
        match rebuild_container(client, &item.profile, &item.new_image, false) {
            Ok(_) => done += 1,
            Err(e) => {
                return Err(format!(
                    "stopped after {done}/{total}; {}: {e}",
                    item.profile.source_name
                ));
            }
        }
    }
    let _ = tx.send(WorkerEvent::BatchProgress {
        done: total,
        total,
        current: String::new(),
    });
    Ok(format!("updated {done}/{total} container(s)"))
}

/// Recreate a container from a backup profile, replacing any existing
/// container with the same name.
fn restore_profile(client: &WslcClient, profile: &ContainerProfile) -> Result<String, String> {
    let _ = client.stop_container(&profile.source_name);
    let _ = client.remove_container(&profile.source_name, true);

    let mut spec = profile.spec.clone();
    match client.run_container(&spec) {
        Ok(_) => Ok(format!("restored {}", profile.source_name)),
        Err(first) => {
            // A backup may reference a tag that no longer exists; retry with
            // the exact image id captured at export time.
            if profile.image_id.trim().is_empty() {
                return Err(first.to_string());
            }
            spec.image = profile.image_id.clone();
            client
                .run_container(&spec)
                .map(|_| format!("restored {} from {}", profile.source_name, profile.image_id))
                .map_err(|second| format!("{first}; retry with image id failed: {second}"))
        }
    }
}

/// Mutable worker state that lives across the loop.
struct Worker {
    client: WslcClient,
    tx: Sender<WorkerEvent>,
    auto_refresh: bool,
    /// Whether the window is currently visible to the user.
    window_visible: bool,
    /// Timestamp of the last periodic snapshot poll.
    last_poll: Instant,
    /// Timestamp of the last periodic stats poll.
    last_stats: Instant,
    /// Active log-follow stream and the target it belongs to.
    log_stream: Option<(String, LogStream)>,
    /// Long-running requests run off-thread so periodic polls keep flowing.
    slow: SlowLane,
}

/// Spawn the worker thread. `ctx` is used to wake the UI when data arrives.
pub fn spawn(ctx: egui::Context) -> WorkerHandle {
    let (ui_tx, worker_rx) = std::sync::mpsc::channel::<UiRequest>();
    let (worker_tx, ui_rx) = std::sync::mpsc::channel::<WorkerEvent>();

    std::thread::spawn(move || {
        let client = WslcClient::new();
        let mut worker = Worker {
            client: client.clone(),
            tx: worker_tx.clone(),
            auto_refresh: true,
            window_visible: true,
            last_poll: Instant::now(),
            last_stats: Instant::now(),
            log_stream: None,
            slow: SlowLane::new(client, worker_tx, ctx.clone()),
        };

        // Report version once at startup, then the first snapshot.
        let version = worker.client.version().map_err(|e| e.to_string());
        let _ = worker.tx.send(WorkerEvent::Version(version));
        worker.poll_snapshot();
        worker.poll_stats();
        worker.last_poll = Instant::now();
        worker.last_stats = worker.last_poll;
        ctx.request_repaint();

        loop {
            // Drain any pending UI requests without blocking.
            loop {
                match worker_rx.try_recv() {
                    Ok(UiRequest::Shutdown) | Err(TryRecvError::Disconnected) => {
                        worker.stop_log_stream();
                        return;
                    }
                    Ok(request) => {
                        if is_slow_request(&request) {
                            worker.slow.submit(request);
                        } else {
                            worker.handle_request(request);
                        }
                        ctx.request_repaint();
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }

            // A finished slow request invalidates the snapshot. Refresh on
            // this thread so the slow lane never touches worker state.
            if worker.slow.drain_done() {
                worker.poll_snapshot();
                worker.poll_stats();
                worker.last_poll = Instant::now();
                worker.last_stats = worker.last_poll;
                ctx.request_repaint();
            }

            // Pump the active log stream, if any.
            if worker.pump_log_stream() {
                ctx.request_repaint();
            }

            // Periodic snapshot + stats poll. While hidden, skip wslc
            // entirely: there is no observer, and login autostart runs as a
            // slow-lane request that does not depend on this poll. Tray
            // commands are handled natively, so no repaint is required.
            // Stats run on their own slower cadence because `wslc stats` takes
            // ~2 s of wall time and would otherwise starve the list poll.
            if worker.auto_refresh && should_poll(worker.window_visible) {
                let mut refreshed = false;
                if worker.last_poll.elapsed() >= POLL_INTERVAL {
                    worker.poll_snapshot();
                    worker.last_poll = Instant::now();
                    refreshed = true;
                }
                if worker.last_stats.elapsed() >= STATS_INTERVAL {
                    worker.poll_stats();
                    worker.last_stats = Instant::now();
                    refreshed = true;
                }
                if refreshed {
                    ctx.request_repaint();
                }
            }

            std::thread::sleep(Duration::from_millis(80));
        }
    });

    WorkerHandle {
        tx: ui_tx,
        rx: ui_rx,
    }
}

impl Worker {
    fn poll_snapshot(&self) {
        match (
            self.client.list_containers(),
            self.client.list_images(),
            self.client.list_volumes(),
            self.client.list_networks(),
        ) {
            (Ok(containers), Ok(images), volumes, networks) => {
                let _ = self.tx.send(WorkerEvent::Snapshot {
                    containers,
                    images,
                    // 卷/网络尽力而为：单个资源的 schema 漂移只表现为空列表，
                    // 不拖垮容器/镜像这两个核心视图（否则一个 Err 会全灭）。
                    volumes: volumes.unwrap_or_default(),
                    networks: networks.unwrap_or_default(),
                });
            }
            (Err(e), _, _, _) | (_, Err(e), _, _) => {
                let _ = self.tx.send(WorkerEvent::SnapshotError(e.to_string()));
            }
        }
    }

    fn poll_stats(&self) {
        if let Ok(stats) = self.client.stats() {
            let _ = self.tx.send(WorkerEvent::Stats(stats));
        }
    }

    /// Forward any lines available from the active log stream. Returns true if
    /// at least one line was forwarded.
    fn pump_log_stream(&mut self) -> bool {
        let mut any = false;
        if let Some((target, stream)) = &self.log_stream {
            // Drain everything currently buffered.
            loop {
                match stream.rx.try_recv() {
                    Ok(line) => {
                        let _ = self.tx.send(WorkerEvent::LogLine {
                            target: target.clone(),
                            line,
                        });
                        any = true;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break,
                }
            }
        }
        any
    }

    fn stop_log_stream(&mut self) {
        if let Some((_, stream)) = self.log_stream.take() {
            stream.stop();
        }
    }

    /// Handle control requests synchronously. Slow requests are dispatched to
    /// [`SlowLane`] by `spawn()` and never reach this method.
    fn handle_request(&mut self, request: UiRequest) {
        match request {
            UiRequest::RefreshNow => {
                self.poll_snapshot();
                self.poll_stats();
                self.last_poll = Instant::now();
                self.last_stats = self.last_poll;
            }
            UiRequest::SetAutoRefresh(on) => self.auto_refresh = on,
            UiRequest::SetPollingContext { window_visible } => {
                let became_visible = window_visible && !self.window_visible;
                self.window_visible = window_visible;
                if became_visible {
                    // Data went stale while hidden; show fresh state at once.
                    self.poll_snapshot();
                    self.poll_stats();
                    self.last_poll = Instant::now();
                    self.last_stats = self.last_poll;
                }
            }
            UiRequest::StartLogFollow { target, timestamps } => {
                self.stop_log_stream();
                match self.client.logs_follow(&target, LOG_TAIL, timestamps) {
                    Ok(stream) => {
                        let _ = self.tx.send(WorkerEvent::LogReset {
                            target: target.clone(),
                        });
                        self.log_stream = Some((target, stream));
                    }
                    Err(e) => {
                        let _ = self.tx.send(WorkerEvent::Logs {
                            target,
                            text: Err(e.to_string()),
                        });
                    }
                }
            }
            UiRequest::StopLogFollow => self.stop_log_stream(),
            // Slow requests are owned by `run_slow_request`; `Shutdown` is
            // intercepted by the loop before it can reach this method.
            UiRequest::Action(_)
            | UiRequest::Logs { .. }
            | UiRequest::Inspect { .. }
            | UiRequest::InspectProfiles { .. }
            | UiRequest::ExportBackups { .. }
            | UiRequest::Rebuild { .. }
            | UiRequest::RebuildBatch { .. }
            | UiRequest::Autostart { .. }
            | UiRequest::Restore { .. }
            | UiRequest::Exec { .. }
            | UiRequest::Run(_)
            | UiRequest::RunRawCommand { .. }
            | UiRequest::Pull { .. }
            | UiRequest::CreateVolume { .. }
            | UiRequest::CreateNetwork { .. }
            | UiRequest::Shutdown => {}
        }
    }
}

/// Map a lifecycle action to its wslc call and a human-readable label.
///
/// Kept as a free function taking `&WslcClient` so the slow lane can run it
/// without borrowing the polling thread's mutable worker state.
fn run_action(client: &WslcClient, action: Action) -> (String, Result<String, String>) {
    let label = action.label();
    let unit = |r: anyhow::Result<()>| r.map(|_| String::new()).map_err(|e| e.to_string());
    let result = match action {
        Action::Start(t) => unit(client.start_container(&t)),
        Action::Stop(t) => unit(client.stop_container(&t)),
        Action::Restart(t) => unit(client.restart_container(&t)),
        Action::Kill(t) => unit(client.kill_container(&t)),
        Action::RemoveContainer(t) => unit(client.remove_container(&t, true)),
        Action::PruneContainers => client.prune_containers().map_err(|e| e.to_string()),
        Action::RemoveImage(t) => unit(client.remove_image(&t, true)),
        Action::PruneImages => client.prune_images().map_err(|e| e.to_string()),
        Action::RemoveVolume(t) => unit(client.remove_volume(&t)),
        Action::PruneVolumes => client.prune_volumes().map_err(|e| e.to_string()),
        Action::RemoveNetwork(t) => unit(client.remove_network(&t)),
        Action::PruneNetworks => client.prune_networks().map_err(|e| e.to_string()),
    };
    (label, result)
}

/// Pretty-print raw JSON; if it doesn't parse, return it unchanged.
fn pretty_json(raw: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(value) => serde_json::to_string_pretty(&value).unwrap_or_else(|_| raw.to_string()),
        Err(_) => raw.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control_requests() -> Vec<UiRequest> {
        vec![
            UiRequest::RefreshNow,
            UiRequest::SetAutoRefresh(true),
            UiRequest::SetPollingContext {
                window_visible: true,
            },
            UiRequest::StartLogFollow {
                target: "web".into(),
                timestamps: false,
            },
            UiRequest::StopLogFollow,
            UiRequest::Shutdown,
        ]
    }

    fn sample_profile() -> crate::wslc::ContainerProfile {
        crate::wslc::ContainerProfile {
            source_id: "abc".into(),
            source_name: "web".into(),
            image: "alpine:latest".into(),
            image_id: "sha256:0123456789abcdef".into(),
            created: String::new(),
            source_running: true,
            spec: RunSpec {
                image: "alpine:latest".into(),
                name: "web".into(),
                ..Default::default()
            },
        }
    }

    fn slow_requests() -> Vec<UiRequest> {
        vec![
            UiRequest::Action(Action::Start("web".into())),
            UiRequest::Logs {
                target: "web".into(),
                timestamps: false,
            },
            UiRequest::Inspect {
                target: "web".into(),
            },
            UiRequest::InspectProfiles {
                targets: vec!["web".into()],
            },
            UiRequest::ExportBackups {
                dir: std::path::PathBuf::from("."),
                prefix: "all".into(),
                targets: vec!["web".into()],
            },
            UiRequest::Rebuild {
                profile: Box::new(sample_profile()),
                new_image: "alpine:latest".into(),
                pull: true,
            },
            UiRequest::RebuildBatch {
                items: vec![RebuildItem {
                    profile: sample_profile(),
                    new_image: "alpine:latest".into(),
                }],
            },
            UiRequest::Restore {
                profile: Box::new(sample_profile()),
            },
            UiRequest::Exec {
                target: "web".into(),
                command: "ls".into(),
                workdir: String::new(),
                user: String::new(),
            },
            UiRequest::Run(Box::new(RunSpec {
                image: "alpine".into(),
                name: String::new(),
                ports: Vec::new(),
                env: Vec::new(),
                volumes: Vec::new(),
                network: String::new(),
                workdir: String::new(),
                user: String::new(),
                hostname: String::new(),
                memory: String::new(),
                cpus: String::new(),
                entrypoint: String::new(),
                command: String::new(),
                detach: true,
                auto_remove: false,
                publish_all: false,
                restart: String::new(),
            })),
            UiRequest::RunRawCommand {
                label: "ps".into(),
                command: "wslc ps".into(),
            },
            UiRequest::Pull {
                reference: "alpine".into(),
            },
            UiRequest::CreateVolume {
                name: "data".into(),
                driver: String::new(),
            },
            UiRequest::CreateNetwork { name: "net".into() },
        ]
    }

    #[test]
    fn slow_requests_are_classified_correctly() {
        for request in control_requests() {
            assert!(!is_slow_request(&request));
        }
        for request in slow_requests() {
            assert!(is_slow_request(&request));
        }
    }

    #[test]
    fn batch_update_label_counts_items() {
        let request = UiRequest::RebuildBatch {
            items: vec![
                RebuildItem {
                    profile: sample_profile(),
                    new_image: "alpine:latest".into(),
                },
                RebuildItem {
                    profile: sample_profile(),
                    new_image: "alpine:latest".into(),
                },
            ],
        };
        assert_eq!(request.label().as_deref(), Some("update 2 container(s)"));
    }

    #[test]
    fn slow_queue_is_fifo_and_single_flight() {
        let mut queue = SlowQueue::default();
        assert!(queue.take_next(false).is_none());

        queue.push(UiRequest::Pull {
            reference: "a".into(),
        });
        queue.push(UiRequest::Pull {
            reference: "b".into(),
        });

        assert!(
            queue.take_next(true).is_none(),
            "a busy lane must not start another request"
        );
        assert!(matches!(
            queue.take_next(false),
            Some(UiRequest::Pull { reference }) if reference == "a"
        ));
        assert!(matches!(
            queue.take_next(false),
            Some(UiRequest::Pull { reference }) if reference == "b"
        ));
        assert!(queue.take_next(false).is_none());
    }

    #[test]
    fn polling_is_paused_while_hidden() {
        assert!(should_poll(true));
        assert!(!should_poll(false));
    }

    /// `wslc stats` costs ~2 s of wall time, so it must not run on every list
    /// poll. Keep the slower cadence and a bounded upper limit for freshness.
    #[test]
    fn stats_poll_is_slower_than_snapshot() {
        assert!(STATS_INTERVAL > POLL_INTERVAL);
        assert!(POLL_INTERVAL <= Duration::from_secs(10));
        assert!(STATS_INTERVAL <= Duration::from_secs(30));
    }
}
