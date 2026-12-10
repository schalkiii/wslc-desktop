//! Modal overlays: confirm, create-container wizard, volume/network/pull
//! dialogs, and the transient toast.

use std::time::Duration;

use egui::{Align2, Color32, RichText};

use crate::app::WslcDesktopApp;
use crate::poller::UiRequest;
use crate::ui::layout::truncate;

/// How long a toast stays visible.
const TOAST_TTL: Duration = Duration::from_secs(4);

/// China-accessible Docker registry mirrors offered as one-click prefixes in
/// the Pull dialog. `(button label, registry host)`. These are public
/// pull-through mirrors for Docker Hub; clicking one rewrites the registry
/// host of the current reference.
const DOCKER_MIRRORS: &[(&str, &str)] = &[
    ("1Panel", "docker.1panel.live"),
    ("DaoCloud", "docker.m.daocloud.io"),
    ("毫秒镜像", "docker.1ms.run"),
    ("南京大学", "docker.nju.edu.cn"),
    ("轩辕镜像", "docker.xuanyuan.me"),
    ("rat.dev", "hub.rat.dev"),
    ("dockerpull", "dockerpull.org"),
    ("docker.io", "docker.io"),
];

/// Rewrite the registry host of a Docker image reference, preserving the image
/// path and tag. Used by the Pull dialog's one-click mirror buttons.
///
/// A reference's first `/`-separated component is a registry host only when it
/// contains a `.` or `:` (or is `localhost`); otherwise it belongs to the
/// repository path (an implicit Docker Hub image). We strip any such host, then
/// prepend the chosen mirror. An empty reference gets a sample image so the
/// button produces something immediately runnable.
fn rewrite_registry(reference: &str, mirror: &str) -> String {
    let trimmed = reference.trim();
    let path = strip_registry_host(trimmed);
    let path = if path.is_empty() {
        "library/nginx:latest"
    } else {
        path
    };
    format!("{mirror}/{path}")
}

/// Return the image path (repository + tag) with any leading registry host
/// removed. `docker.io/library/nginx:latest` → `library/nginx:latest`;
/// `nginx:latest` → `nginx:latest`.
fn strip_registry_host(reference: &str) -> &str {
    match reference.split_once('/') {
        Some((head, rest)) if head.contains('.') || head.contains(':') || head == "localhost" => {
            rest
        }
        _ => reference,
    }
}

impl WslcDesktopApp {
    pub(crate) fn draw_confirm(&mut self, ctx: &egui::Context) {
        if self.confirm.is_none() {
            return;
        }
        let message = self.confirm.as_ref().unwrap().message.clone();

        let mut confirmed = false;
        let mut cancelled = false;

        egui::Window::new("Confirm")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.label(RichText::new(&message).size(15.0));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(RichText::new("Confirm").color(Color32::WHITE))
                        .clicked()
                    {
                        confirmed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            });

        if confirmed {
            if let Some(mut state) = self.confirm.take() {
                if let Some(request) = state.request.take() {
                    self.send(request);
                }
            }
        } else if cancelled {
            self.confirm = None;
        }
    }

    pub(crate) fn draw_run_dialog(&mut self, ctx: &egui::Context) {
        if self.run_dialog.is_none() {
            return;
        }

        let mut do_run = false;
        let mut cancel = false;
        let mut preview = String::new();

        if let Some(d) = self.run_dialog.as_mut() {
            egui::Window::new("Create / run container")
                .collapsible(false)
                .resizable(true)
                .default_width(560.0)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(440.0)
                        .show(ui, |ui| {
                            egui::Grid::new("run_form")
                                .num_columns(2)
                                .spacing([10.0, 8.0])
                                .min_col_width(90.0)
                                .show(ui, |ui| {
                                    field(ui, "Image", &mut d.image, "repository:tag");
                                    field(ui, "Name", &mut d.name, "(optional)");
                                    field(ui, "Ports", &mut d.ports, "8080:80, 5432:5432");
                                    field(ui, "Env", &mut d.env, "KEY=VALUE, KEY2=VALUE2");
                                    field(
                                        ui,
                                        "Volumes",
                                        &mut d.volumes,
                                        "C:/data:/data, named:/var",
                                    );
                                    field(ui, "Network", &mut d.network, "(optional)");
                                    field(ui, "Workdir", &mut d.workdir, "/app");
                                    field(ui, "User", &mut d.user, "uid[:gid] or name");
                                    field(ui, "Hostname", &mut d.hostname, "(optional)");
                                    field(ui, "Memory", &mut d.memory, "512M, 1G");
                                    field(ui, "CPUs", &mut d.cpus, "0.5, 2");
                                    field(ui, "Entrypoint", &mut d.entrypoint, "(optional)");
                                    field(ui, "Command", &mut d.command, "override CMD");
                                    field(
                                        ui,
                                        "Restart",
                                        &mut d.restart,
                                        "no / always / unless-stopped",
                                    );
                                    ui.end_row();
                                });

                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.checkbox(&mut d.detach, "Detached (-d)");
                                ui.checkbox(&mut d.auto_remove, "Auto-remove (--rm)");
                                ui.checkbox(&mut d.publish_all, "Publish all (-P)");
                            });
                            ui.add_space(6.0);
                            ui.checkbox(&mut d.save_to_commands, "Save to Commands")
                                .on_hover_text(
                                    "Also store this command line in the Commands library. \
                                     An entry with the same name is overwritten.",
                                );

                            ui.add_space(6.0);
                            preview = d.to_spec().preview();
                            ui.label(RichText::new(&preview).monospace().small().weak());
                        });

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let can_run = !d.image.trim().is_empty();
                        if ui
                            .add_enabled(can_run, egui::Button::new("▶ Run"))
                            .clicked()
                        {
                            do_run = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
        }

        if do_run {
            if let Some(d) = self.run_dialog.take() {
                let spec = d.to_spec();
                let mut toast = "run requested…".to_string();
                if d.save_to_commands {
                    let entry = crate::app::SavedCommand {
                        name: crate::app::saved_command_name(&spec.name, &spec.image),
                        description: spec.image.clone(),
                        command: spec.preview(),
                    };
                    let added = crate::app::upsert_saved_command(&mut self.saved_commands, entry);
                    toast = if added {
                        "run requested… (saved to Commands)".to_string()
                    } else {
                        "run requested… (updated in Commands)".to_string()
                    };
                }
                self.send(UiRequest::Run(Box::new(spec)));
                self.show_toast(toast, false);
            }
        } else if cancel {
            self.run_dialog = None;
        }
    }

    /// Confirm + preview for an in-place container rebuild.
    pub(crate) fn draw_rebuild_dialog(&mut self, ctx: &egui::Context) {
        if self.rebuild_dialog.is_none() {
            return;
        }
        let mut do_update = false;
        let mut load_wizard = false;
        let mut cancel = false;
        let mut preview = String::new();

        if let Some(d) = self.rebuild_dialog.as_mut() {
            egui::Window::new("Update container")
                .collapsible(false)
                .resizable(true)
                .default_width(640.0)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{}  ·  {}  ·  runs {}",
                            d.profile.source_name,
                            if d.profile.source_running {
                                "running"
                            } else {
                                "stopped"
                            },
                            d.profile
                                .image_id
                                .strip_prefix("sha256:")
                                .unwrap_or(&d.profile.image_id)
                                .chars()
                                .take(12)
                                .collect::<String>()
                        ))
                        .strong(),
                    )
                    .on_hover_text(format!("created {}", d.profile.created));
                    ui.add_space(4.0);

                    egui::Grid::new("rebuild_form")
                        .num_columns(2)
                        .spacing([10.0, 8.0])
                        .min_col_width(100.0)
                        .show(ui, |ui| {
                            ui.label("New image");
                            ui.add(
                                egui::TextEdit::singleline(&mut d.new_image)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("repository:tag"),
                            );
                            ui.end_row();
                        });
                    ui.add_space(4.0);
                    ui.checkbox(
                        &mut d.pull,
                        "Pull the image first (check registry for a newer version)",
                    );
                    ui.add_space(6.0);

                    ui.label(
                        RichText::new(format!(
                            "{} port(s) · {} env var(s) · {} mount(s) · restart {}",
                            d.profile.spec.ports.len(),
                            d.profile.spec.env.len(),
                            d.profile.spec.volumes.len(),
                            if d.profile.spec.restart.is_empty() {
                                "no"
                            } else {
                                &d.profile.spec.restart
                            }
                        ))
                        .small()
                        .weak(),
                    );
                    ui.add_space(6.0);

                    let mut spec = d.profile.spec.clone();
                    spec.image = d.new_image.trim().to_string();
                    preview = spec.preview();
                    egui::ScrollArea::vertical()
                        .max_height(150.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.label(RichText::new(&preview).monospace().small().weak());
                        });

                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "wslc has no rename: the old container is stopped and removed before \
                             the new one starts. A backup is written automatically; if the new \
                             image fails to start, the old image id is retried.",
                        )
                        .small()
                        .color(Color32::from_rgb(0xe0, 0x9b, 0x2d)),
                    );

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let can = !d.new_image.trim().is_empty();
                        if ui
                            .add_enabled(can, egui::Button::new("Update container"))
                            .clicked()
                        {
                            do_update = true;
                        }
                        if ui
                            .button("Load into wizard")
                            .on_hover_text("Edit every parameter before rebuilding")
                            .clicked()
                        {
                            load_wizard = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
        }

        if do_update {
            if let Some(d) = self.rebuild_dialog.take() {
                let mut spec = d.profile.spec.clone();
                spec.image = d.new_image.trim().to_string();
                let message = format!(
                    "Recreate \"{}\" with {}?\n\nIt will be stopped and removed first; a backup \
                     is written automatically.\n\n{}",
                    d.profile.source_name,
                    d.new_image.trim(),
                    spec.preview()
                );
                self.confirm_request(
                    message,
                    UiRequest::Rebuild {
                        profile: Box::new(d.profile),
                        new_image: d.new_image.trim().to_string(),
                        pull: d.pull,
                    },
                );
            }
        } else if load_wizard {
            if let Some(d) = self.rebuild_dialog.take() {
                let mut spec = d.profile.spec.clone();
                spec.image = d.new_image.trim().to_string();
                self.run_dialog = Some(crate::app::RunDialog::from_spec(&spec));
            }
        } else if cancel {
            self.rebuild_dialog = None;
        }
    }

    /// Browse backup bundles, load one into the wizard, or restore it.
    pub(crate) fn draw_backup_dialog(&mut self, ctx: &egui::Context) {
        if self.backup_dialog.is_none() {
            return;
        }
        let mut reload = false;
        let mut load_spec: Option<crate::wslc::RunSpec> = None;
        let mut restore: Option<crate::wslc::ContainerProfile> = None;
        let mut close = false;
        let dir = crate::wslc::backups_dir();

        if let Some(d) = self.backup_dialog.as_mut() {
            egui::Window::new("Backups & restore")
                .collapsible(false)
                .resizable(true)
                .default_width(820.0)
                .default_height(520.0)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Folder:").weak());
                        ui.label(RichText::new(dir.display().to_string()).monospace().small())
                            .on_hover_text("Backups contain env vars and may contain passwords");
                        if ui.small_button("Open folder").clicked() {
                            let _ = std::process::Command::new("explorer.exe")
                                .arg(&dir)
                                .spawn();
                        }
                        if ui.small_button("Reload").clicked() {
                            reload = true;
                        }
                    });
                    ui.add_space(6.0);

                    if d.entries.is_empty() {
                        ui.label(
                            RichText::new(
                                "No backups yet. Use “Backup all” or the Backup button on a container.",
                            )
                            .weak(),
                        );
                    }

                    egui::ScrollArea::vertical()
                        .max_height(430.0)
                        .show(ui, |ui| {
                            for (path, bundle) in &d.entries {
                                let file = std::path::Path::new(path)
                                    .file_name()
                                    .map(|n| n.to_string_lossy().to_string())
                                    .unwrap_or_else(|| path.clone());
                                let title = format!(
                                    "{}  ·  {}  ·  {} container(s)",
                                    file,
                                    bundle.exported_at,
                                    bundle.profiles.len()
                                );
                                egui::CollapsingHeader::new(title)
                                    .id_salt(path)
                                    .default_open(d.entries.len() == 1)
                                    .show(ui, |ui| {
                                        for profile in &bundle.profiles {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(&profile.source_name).strong(),
                                                );
                                                ui.label(
                                                    RichText::new(truncate(&profile.image, 46))
                                                        .weak()
                                                        .small(),
                                                )
                                                .on_hover_text(&profile.image);
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{} port(s) · {} mount(s)",
                                                        profile.spec.ports.len(),
                                                        profile.spec.volumes.len()
                                                    ))
                                                    .small()
                                                    .weak(),
                                                )
                                                .on_hover_text(profile.summary());
                                                if ui
                                                    .small_button("Wizard")
                                                    .on_hover_text("Load into the Run wizard for review")
                                                    .clicked()
                                                {
                                                    load_spec = Some(profile.spec.clone());
                                                }
                                                if ui
                                                    .small_button("Restore")
                                                    .on_hover_text(
                                                        "Recreate now; an existing container with this name is replaced",
                                                    )
                                                    .clicked()
                                                {
                                                    restore = Some(profile.clone());
                                                }
                                            });
                                        }
                                    });
                            }
                        });

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "Restore replaces the container of the same name. Volumes are bind \
                             mounts, so data stays on disk.",
                        )
                        .small()
                        .weak(),
                    );
                    ui.add_space(6.0);
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
        }

        if reload {
            self.backup_dialog = Some(crate::app::BackupDialog::load());
        } else if let Some(spec) = load_spec {
            self.run_dialog = Some(crate::app::RunDialog::from_spec(&spec));
            self.backup_dialog = None;
        } else if let Some(profile) = restore {
            let message = format!(
                "Restore \"{}\" from backup?\n\nAn existing container with this name is removed \
                 first. The backup's own ports must be free.",
                profile.source_name
            );
            self.confirm_request(
                message,
                UiRequest::Restore {
                    profile: Box::new(profile),
                },
            );
            self.backup_dialog = None;
        } else if close {
            self.backup_dialog = None;
        }
    }

    pub(crate) fn draw_volume_dialog(&mut self, ctx: &egui::Context) {
        if self.volume_dialog.is_none() {
            return;
        }
        let mut create = false;
        let mut cancel = false;

        if let Some(d) = self.volume_dialog.as_mut() {
            egui::Window::new("Create volume")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    egui::Grid::new("volume_form")
                        .num_columns(2)
                        .spacing([10.0, 10.0])
                        .show(ui, |ui| {
                            field(ui, "Name", &mut d.name, "my-volume");
                            ui.label("Driver");
                            egui::ComboBox::from_id_salt("vol_driver")
                                .selected_text(if d.driver.is_empty() {
                                    "guest".to_string()
                                } else {
                                    d.driver.clone()
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut d.driver,
                                        "guest".to_string(),
                                        "guest",
                                    );
                                    ui.selectable_value(&mut d.driver, "vhd".to_string(), "vhd");
                                });
                            ui.end_row();
                        });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let can = !d.name.trim().is_empty();
                        if ui
                            .add_enabled(can, egui::Button::new("➕ Create"))
                            .clicked()
                        {
                            create = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
        }

        if create {
            if let Some(d) = self.volume_dialog.take() {
                self.send(UiRequest::CreateVolume {
                    name: d.name.trim().to_string(),
                    driver: d.driver,
                });
            }
        } else if cancel {
            self.volume_dialog = None;
        }
    }

    pub(crate) fn draw_network_dialog(&mut self, ctx: &egui::Context) {
        if self.network_dialog.is_none() {
            return;
        }
        let mut create = false;
        let mut cancel = false;

        if let Some(d) = self.network_dialog.as_mut() {
            egui::Window::new("Create network")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    egui::Grid::new("network_form")
                        .num_columns(2)
                        .spacing([10.0, 10.0])
                        .show(ui, |ui| {
                            field(ui, "Name", &mut d.name, "my-network");
                            ui.end_row();
                        });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let can = !d.name.trim().is_empty();
                        if ui
                            .add_enabled(can, egui::Button::new("➕ Create"))
                            .clicked()
                        {
                            create = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
        }

        if create {
            if let Some(d) = self.network_dialog.take() {
                self.send(UiRequest::CreateNetwork {
                    name: d.name.trim().to_string(),
                });
            }
        } else if cancel {
            self.network_dialog = None;
        }
    }

    pub(crate) fn draw_pull_dialog(&mut self, ctx: &egui::Context) {
        if self.pull_dialog.is_none() {
            return;
        }
        let mut pull = false;
        let mut cancel = false;

        if let Some(d) = self.pull_dialog.as_mut() {
            egui::Window::new("Pull image")
                .collapsible(false)
                .resizable(false)
                .default_width(420.0)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    egui::Grid::new("pull_form")
                        .num_columns(2)
                        .spacing([10.0, 10.0])
                        .show(ui, |ui| {
                            ui.label("Reference");
                            ui.add(
                                egui::TextEdit::singleline(&mut d.reference)
                                    .desired_width(300.0)
                                    .hint_text("docker.io/library/nginx:latest"),
                            );
                            ui.end_row();
                        });

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("国内镜像源 (点击套用注册表前缀)")
                            .small()
                            .strong(),
                    );
                    ui.add_space(4.0);
                    // Clickable China-accessible registry mirrors. Clicking one
                    // rewrites the registry host of the current reference,
                    // keeping the image path/tag (defaulting to a sample image
                    // when the field is empty).
                    ui.horizontal_wrapped(|ui| {
                        for (label, host) in DOCKER_MIRRORS {
                            if ui
                                .button(*label)
                                .on_hover_text(format!("套用 {host}/…"))
                                .clicked()
                            {
                                d.reference = rewrite_registry(&d.reference, host);
                            }
                        }
                    });

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "Pull runs in the background; watch the toast for the result.",
                        )
                        .small()
                        .weak(),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let can = !d.reference.trim().is_empty();
                        if ui.add_enabled(can, egui::Button::new("⬇ Pull")).clicked() {
                            pull = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
        }

        if pull {
            if let Some(d) = self.pull_dialog.take() {
                self.send(UiRequest::Pull {
                    reference: d.reference.trim().to_string(),
                });
                self.show_toast("pull requested…", false);
            }
        } else if cancel {
            self.pull_dialog = None;
        }
    }

    pub(crate) fn draw_command_dialog(&mut self, ctx: &egui::Context) {
        if self.command_dialog.is_none() {
            return;
        }
        let mut save = false;
        let mut cancel = false;

        if let Some(d) = self.command_dialog.as_mut() {
            let title = if d.editing.is_some() {
                "Edit saved command"
            } else {
                "Add saved command"
            };
            egui::Window::new(title)
                .collapsible(false)
                .resizable(true)
                .default_width(600.0)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    egui::Grid::new("command_form")
                        .num_columns(2)
                        .spacing([10.0, 8.0])
                        .min_col_width(90.0)
                        .show(ui, |ui| {
                            field(ui, "Name", &mut d.name, "qinglong");
                            field(ui, "Description", &mut d.description, "青龙面板");
                            ui.end_row();
                        });

                    ui.add_space(6.0);
                    ui.label("Command");
                    ui.add(
                        egui::TextEdit::multiline(&mut d.command)
                            .desired_rows(5)
                            .desired_width(f32::INFINITY)
                            .code_editor()
                            .hint_text("wslc run -d --name my-app -p 8080:80 my/image:latest"),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Tip: paste a full `wslc run …` line. A leading `wslc` is optional. \
                             Runs in the background; watch the toast for the result.",
                        )
                        .small()
                        .weak(),
                    );

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let can = !d.name.trim().is_empty() && !d.command.trim().is_empty();
                        if ui.add_enabled(can, egui::Button::new("💾 Save")).clicked() {
                            save = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
        }

        if save {
            if let Some(d) = self.command_dialog.take() {
                let entry = crate::app::SavedCommand {
                    name: d.name.trim().to_string(),
                    description: d.description.trim().to_string(),
                    command: d.command.trim().to_string(),
                };
                match d.editing {
                    Some(index) if index < self.saved_commands.len() => {
                        self.saved_commands[index] = entry;
                        self.show_toast("command updated", false);
                    }
                    _ => {
                        self.saved_commands.push(entry);
                        self.show_toast("command saved", false);
                    }
                }
            }
        } else if cancel {
            self.command_dialog = None;
        }
    }

    pub(crate) fn draw_toast(&mut self, ctx: &egui::Context) {
        let Some(toast) = &self.toast else { return };
        if toast.created.elapsed() > TOAST_TTL {
            self.toast = None;
            return;
        }
        let (bg, fg) = if toast.is_error {
            (
                Color32::from_rgb(0x5a, 0x1e, 0x1e),
                Color32::from_rgb(0xff, 0xd0, 0xd0),
            )
        } else {
            (
                Color32::from_rgb(0x1e, 0x40, 0x2a),
                Color32::from_rgb(0xd0, 0xff, 0xdc),
            )
        };
        let message = toast.message.clone();

        egui::Area::new("toast".into())
            .anchor(Align2::CENTER_BOTTOM, [0.0, -40.0])
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(bg)
                    .rounding(6.0)
                    .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                    .show(ui, |ui| {
                        ui.colored_label(fg, message);
                    });
            });

        // Keep repainting so the toast expires on time, but never start a
        // frame loop for a hidden window; it has no observer and this timer
        // used to keep the event loop busy indefinitely.
        if self.window_visible {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }
}

/// A labelled single-line text field row inside a 2-column grid.
fn field(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str) {
    ui.label(label);
    ui.add(
        egui::TextEdit::singleline(value)
            .desired_width(360.0)
            .hint_text(hint),
    );
    ui.end_row();
}

#[cfg(test)]
mod tests {
    use super::rewrite_registry;

    #[test]
    fn rewrite_registry_swaps_known_host() {
        assert_eq!(
            rewrite_registry("docker.io/library/nginx:latest", "docker.m.daocloud.io"),
            "docker.m.daocloud.io/library/nginx:latest"
        );
    }

    #[test]
    fn rewrite_registry_prefixes_bare_image() {
        // No registry host present → the whole reference is the image path.
        assert_eq!(
            rewrite_registry("nginx:latest", "docker.1panel.live"),
            "docker.1panel.live/nginx:latest"
        );
        // A repo namespace without a dotted host is still a path, not a host.
        assert_eq!(
            rewrite_registry("whyour/qinglong:latest", "docker.1panel.live"),
            "docker.1panel.live/whyour/qinglong:latest"
        );
    }

    #[test]
    fn rewrite_registry_fills_sample_when_empty() {
        assert_eq!(
            rewrite_registry("   ", "docker.nju.edu.cn"),
            "docker.nju.edu.cn/library/nginx:latest"
        );
    }

    #[test]
    fn rewrite_registry_handles_host_with_port() {
        assert_eq!(
            rewrite_registry("localhost:5000/myimg:1.0", "docker.1ms.run"),
            "docker.1ms.run/myimg:1.0"
        );
    }
}
