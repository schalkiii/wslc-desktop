//! Capture a container's creation parameters and turn them back into a
//! [`RunSpec`], so a container can be rebuilt after an image update or restored
//! from a backup.
//!
//! The source of truth is `wslc inspect`: it carries the image reference and
//! id, env, command, entrypoint, ports, mounts, network, resource limits and
//! restart policy. Everything here is framework-agnostic and unit-testable.
//!
//! Two deliberate limits, both documented in the UI:
//! - `wslc` cannot rename containers, so a rebuild has to stop + remove the old
//!   container before running the new one. A backup is written first and a
//!   failed run falls back to the old image id.
//! - Options with no inspect field (cap-add/drop, ulimits, dns, healthcheck)
//!   are not reconstructed. Containers that rely on them need the Run wizard.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

use super::commands::{quote_join, RunSpec};

/// On-disk backup schema version. Bump when [`ContainerProfile`] changes
/// incompatibly.
pub const BACKUP_FORMAT_VERSION: u32 = 1;

/// A parsed `wslc inspect` object (only the fields needed for a rebuild).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ContainerInspect {
    #[serde(default, rename = "Id")]
    pub id: String,
    #[serde(default, rename = "Name")]
    pub name: String,
    /// Full `sha256:…` id of the image the container was created from.
    #[serde(default, rename = "Image")]
    pub image_id: String,
    #[serde(default, rename = "Created")]
    pub created: String,
    #[serde(default, rename = "Config", deserialize_with = "null_as_default")]
    pub config: InspectConfig,
    #[serde(default, rename = "HostConfig", deserialize_with = "null_as_default")]
    pub host_config: InspectHostConfig,
    #[serde(default, rename = "Mounts", deserialize_with = "null_as_default")]
    pub mounts: Vec<InspectMount>,
    /// `{ "80/tcp": [{ HostIp, HostPort }] }`. The whole object is `null` for
    /// containers without published ports, and an individual exposed-but-not-
    /// published port may also be `null`, hence the nested option.
    #[serde(default, rename = "Ports", deserialize_with = "null_as_default")]
    pub ports: BTreeMap<String, Option<Vec<InspectPortBinding>>>,
    #[serde(default, rename = "State", deserialize_with = "null_as_default")]
    pub state: InspectState,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct InspectConfig {
    /// Original image reference, e.g. `nginx:latest` or a mirror-prefixed tag.
    #[serde(default, rename = "Image")]
    pub image: String,
    #[serde(default, rename = "Env", deserialize_with = "null_as_default")]
    pub env: Vec<String>,
    #[serde(default, rename = "Cmd", deserialize_with = "null_as_default")]
    pub cmd: Vec<String>,
    #[serde(default, rename = "Entrypoint")]
    pub entrypoint: Option<Vec<String>>,
    #[serde(default, rename = "User")]
    pub user: String,
    #[serde(default, rename = "WorkingDir")]
    pub working_dir: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct InspectHostConfig {
    #[serde(default, rename = "Memory", deserialize_with = "de_u64_flexible")]
    pub memory: u64,
    #[serde(default, rename = "NanoCpus", deserialize_with = "de_i64_flexible")]
    pub nano_cpus: i64,
    #[serde(default, rename = "NetworkMode")]
    pub network_mode: String,
    #[serde(
        default,
        rename = "RestartPolicy",
        deserialize_with = "null_as_default"
    )]
    pub restart_policy: RestartPolicy,
    #[serde(default, rename = "AutoRemove")]
    pub auto_remove: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RestartPolicy {
    #[serde(default, rename = "Name")]
    pub name: String,
    #[serde(
        default,
        rename = "MaximumRetryCount",
        deserialize_with = "de_u32_flexible"
    )]
    pub maximum_retry_count: u32,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct InspectMount {
    /// `bind` or `volume`.
    #[serde(default, rename = "Type")]
    pub kind: String,
    #[serde(default, rename = "Source")]
    pub source: String,
    #[serde(default, rename = "Destination")]
    pub destination: String,
    #[serde(default = "default_true", rename = "ReadWrite")]
    pub read_write: bool,
    #[serde(default, rename = "Name")]
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct InspectPortBinding {
    #[serde(default, rename = "HostIp")]
    pub host_ip: String,
    #[serde(default, rename = "HostPort")]
    pub host_port: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct InspectState {
    #[serde(default, rename = "Running")]
    pub running: bool,
}

/// A portable container profile: everything needed to `wslc run` it again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContainerProfile {
    /// Container id at export time (informational; not needed to restore).
    #[serde(default)]
    pub source_id: String,
    /// Container name at export time.
    pub source_name: String,
    /// Image reference to run (the tag the container was created from).
    pub image: String,
    /// Image id the container actually ran, used as the rollback target.
    pub image_id: String,
    /// `wslc inspect` creation timestamp, informational.
    #[serde(default)]
    pub created: String,
    /// Whether the container was running at capture time.
    #[serde(default)]
    pub source_running: bool,
    /// Complete `wslc run` parameters.
    pub spec: RunSpec,
}

impl ContainerProfile {
    /// Convert one inspect object into a runnable profile.
    pub fn from_inspect(inspect: &ContainerInspect) -> Result<Self> {
        let image = inspect.config.image.trim();
        if image.is_empty() {
            return Err(anyhow!("inspect has no Config.Image reference"));
        }
        let name = inspect.name.trim_start_matches('/').trim().to_string();
        if name.is_empty() {
            return Err(anyhow!("inspect has no container name"));
        }

        let mut ports = Vec::new();
        for (key, bindings) in &inspect.ports {
            let (container_port, protocol) = key
                .split_once('/')
                .map(|(port, proto)| (port.trim(), proto.trim()))
                .unwrap_or((key.trim(), "tcp"));
            if container_port.is_empty() {
                continue;
            }
            let suffix = if protocol.eq_ignore_ascii_case("udp") {
                "/udp"
            } else {
                ""
            };
            for binding in bindings.iter().flatten() {
                let host_port = binding.host_port.trim();
                if host_port.is_empty() {
                    continue;
                }
                let host_ip = binding.host_ip.trim();
                let host = if host_ip.is_empty() || host_ip == "0.0.0.0" || host_ip == "::" {
                    String::new()
                } else if host_ip.contains(':') {
                    format!("[{host_ip}]:")
                } else {
                    format!("{host_ip}:")
                };
                ports.push(format!("{host}{host_port}:{container_port}{suffix}"));
            }
        }
        ports.sort();
        ports.dedup();

        let mut volumes = Vec::new();
        for mount in &inspect.mounts {
            let destination = mount.destination.trim();
            if destination.is_empty() {
                continue;
            }
            let source =
                if mount.kind.eq_ignore_ascii_case("volume") && !mount.name.trim().is_empty() {
                    mount.name.trim()
                } else {
                    mount.source.trim()
                };
            if source.is_empty() {
                continue;
            }
            let readonly = if mount.read_write { "" } else { ":ro" };
            volumes.push(format!("{source}:{destination}{readonly}"));
        }
        volumes.sort();
        volumes.dedup();

        let (entrypoint, command_tokens) =
            split_entrypoint(&inspect.config.entrypoint, &inspect.config.cmd);

        let restart = restart_value(&inspect.host_config.restart_policy);
        let memory = if inspect.host_config.memory > 0 {
            format_memory(inspect.host_config.memory)
        } else {
            String::new()
        };
        let cpus = if inspect.host_config.nano_cpus > 0 {
            format_cpus(inspect.host_config.nano_cpus)
        } else {
            String::new()
        };
        let network = inspect.host_config.network_mode.trim();
        let workdir = inspect.config.working_dir.trim();

        let spec = RunSpec {
            image: image.to_string(),
            name: name.clone(),
            ports,
            // 保留完整 env（含镜像默认值）：重建后的进程环境与旧容器逐字一致，
            // 比猜测「哪些是用户设置的」更可靠。备份文件因此可能含密码。
            env: inspect.config.env.clone(),
            volumes,
            network: if network == "default" {
                String::new()
            } else {
                network.to_string()
            },
            workdir: workdir.to_string(),
            user: inspect.config.user.trim().to_string(),
            hostname: String::new(),
            memory,
            cpus,
            entrypoint,
            command: quote_join(&command_tokens),
            detach: true,
            auto_remove: inspect.host_config.auto_remove,
            publish_all: false,
            restart,
        };

        Ok(Self {
            source_id: inspect.id.clone(),
            source_name: name,
            image: image.to_string(),
            image_id: inspect.image_id.clone(),
            created: inspect.created.clone(),
            source_running: inspect.state.running,
            spec,
        })
    }

    /// A short human summary used in the backup list.
    pub fn summary(&self) -> String {
        format!(
            "{}  ·  {}  ·  {} port(s), {} mount(s)",
            self.source_name,
            self.image,
            self.spec.ports.len(),
            self.spec.volumes.len()
        )
    }
}

/// A backup file may hold one or many profiles.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupBundle {
    pub version: u32,
    /// Local time, `YYYY-MM-DD HH:MM:SS`.
    pub exported_at: String,
    pub profiles: Vec<ContainerProfile>,
}

impl BackupBundle {
    pub fn new(profiles: Vec<ContainerProfile>) -> Self {
        Self {
            version: BACKUP_FORMAT_VERSION,
            exported_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            profiles,
        }
    }
}

fn default_true() -> bool {
    true
}

/// `wslc inspect` emits `null` for empty collections (`Mounts`, `Ports`,
/// `Config.Cmd`, …) depending on the build. Treat null exactly like a missing
/// field instead of failing the whole profile.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Accept a number or a numeric string (schema drift across wslc builds).
fn de_u64_flexible<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Visitor;

    impl serde::de::Visitor<'_> for Visitor {
        type Value = u64;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a number or numeric string")
        }

        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<u64, E> {
            Ok(v)
        }

        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<u64, E> {
            Ok(v.max(0) as u64)
        }

        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<u64, E> {
            Ok(v.trim().parse().unwrap_or(0))
        }
    }

    deserializer.deserialize_any(Visitor)
}

fn de_i64_flexible<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Visitor;

    impl serde::de::Visitor<'_> for Visitor {
        type Value = i64;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a number or numeric string")
        }

        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<i64, E> {
            Ok(v.min(i64::MAX as u64) as i64)
        }

        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<i64, E> {
            Ok(v)
        }

        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<i64, E> {
            Ok(v.trim().parse().unwrap_or(0))
        }
    }

    deserializer.deserialize_any(Visitor)
}

fn de_u32_flexible<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Visitor;

    impl serde::de::Visitor<'_> for Visitor {
        type Value = u32;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a number or numeric string")
        }

        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<u32, E> {
            Ok(v.min(u32::MAX as u64) as u32)
        }

        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<u32, E> {
            Ok(v.clamp(0, i64::from(u32::MAX)) as u32)
        }

        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<u32, E> {
            Ok(v.trim().parse().unwrap_or(0))
        }
    }

    deserializer.deserialize_any(Visitor)
}

/// Parse the output of `wslc inspect <one-or-more>` (single object or array).
pub fn parse_inspect_output(raw: &str) -> Result<Vec<ContainerInspect>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("wslc inspect returned no output"));
    }
    if let Ok(list) = serde_json::from_str::<Vec<ContainerInspect>>(trimmed) {
        return Ok(list);
    }
    let one: ContainerInspect =
        serde_json::from_str(trimmed).context("wslc inspect output is not valid JSON")?;
    Ok(vec![one])
}

/// Split an entrypoint array into `--entrypoint` plus the command tokens.
///
/// Docker's `--entrypoint` accepts one executable; extra entrypoint arguments
/// behave like command prefixes, so they are prepended to CMD. This preserves
/// the original argv order.
fn split_entrypoint(entrypoint: &Option<Vec<String>>, cmd: &[String]) -> (String, Vec<String>) {
    let Some(entrypoint) = entrypoint else {
        return (String::new(), cmd.to_vec());
    };
    if entrypoint.is_empty() {
        return (String::new(), cmd.to_vec());
    }
    let mut command = entrypoint[1..].to_vec();
    command.extend_from_slice(cmd);
    (entrypoint[0].clone(), command)
}

/// Build a `--restart` value; `no` means "do not pass the flag" so wslc 2.x
/// (which lacks `--restart`) can still rebuild containers with the default
/// policy.
fn restart_value(policy: &RestartPolicy) -> String {
    let name = policy.name.trim();
    if name.is_empty() || name.eq_ignore_ascii_case("no") {
        return String::new();
    }
    if name.eq_ignore_ascii_case("on-failure") && policy.maximum_retry_count > 0 {
        return format!("on-failure:{}", policy.maximum_retry_count);
    }
    name.to_string()
}

/// Memory limits arrive as bytes; emit a compact Docker-style value.
fn format_memory(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes.is_multiple_of(GIB) {
        format!("{}G", bytes / GIB)
    } else if bytes.is_multiple_of(MIB) {
        format!("{}M", bytes / MIB)
    } else {
        bytes.to_string()
    }
}

/// NanoCPUs → decimal CPU count (`1_500_000_000` → `1.5`).
fn format_cpus(nano: i64) -> String {
    let value = nano as f64 / 1_000_000_000.0;
    let mut text = format!("{value:.3}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}

/// Directory holding manual and pre-update backups. Uses `%APPDATA%` so a
/// portable exe never scatters user data around the filesystem; falls back to
/// `backups/` next to the exe when APPDATA is unavailable.
pub fn backups_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return PathBuf::from(appdata).join("wslc-desktop").join("backups");
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("backups")))
        .unwrap_or_else(|| PathBuf::from("backups"))
}

/// Sanitize a container name for use in a filename.
pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('_');
    if cleaned.is_empty() {
        "container".to_string()
    } else {
        cleaned.to_string()
    }
}

/// Write a bundle under `dir` and return the file path.
pub fn write_bundle(dir: &Path, prefix: &str, profiles: Vec<ContainerProfile>) -> Result<PathBuf> {
    fs::create_dir_all(dir)
        .with_context(|| format!("cannot create backup directory {}", dir.display()))?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let file = dir.join(format!("{}-{stamp}.json", sanitize_filename(prefix)));
    let bundle = BackupBundle::new(profiles);
    let json = serde_json::to_string_pretty(&bundle).context("cannot serialize backup")?;
    fs::write(&file, json).with_context(|| format!("cannot write {}", file.display()))?;
    Ok(file)
}

/// Load every valid `.json` backup bundle in `dir`, newest filename first.
pub fn load_bundles(dir: &Path) -> Vec<(PathBuf, BackupBundle)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.extension()
                .map(|ext| ext.eq_ignore_ascii_case("json"))
                .unwrap_or(false)
        })
        .collect();
    files.sort();
    files.reverse();
    files
        .into_iter()
        .filter_map(|path| {
            let text = fs::read_to_string(&path).ok()?;
            let bundle: BackupBundle = serde_json::from_str(&text).ok()?;
            Some((path, bundle))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSPECT_QDTODAY: &str = r#"
    [
      {
        "Config": {
          "Cmd": ["sh", "-c", "python /usr/src/app/run.py"],
          "Entrypoint": null,
          "Env": ["PATH=/usr/bin", "TZ=CST-8"],
          "Image": "docker.1panel.live/qdtoday/qd",
          "User": "",
          "WorkingDir": "/usr/src/app"
        },
        "Created": "2026-07-15T13:03:44.387403699Z",
        "HostConfig": {
          "Memory": 536870912,
          "NanoCpus": 1500000000,
          "NetworkMode": "bridge",
          "RestartPolicy": { "MaximumRetryCount": 0, "Name": "always" },
          "AutoRemove": false
        },
        "Id": "d6877b5ea6a6ee9107e7d0973dea697a834f0239545d290471a74d8c61dbc2f4",
        "Image": "sha256:e7fbff9b5e962fd3666deb9b3406b3d436c2b51703eacb509ccca98317164f16",
        "Mounts": [
          {
            "Destination": "/usr/src/app/config",
            "Name": "",
            "ReadWrite": false,
            "Source": "C:\\docker\\qdtoday\\config",
            "Type": "bind"
          }
        ],
        "Name": "/qdtoday",
        "Ports": {
          "80/tcp": [ { "HostIp": "127.0.0.1", "HostPort": "8923" } ],
          "53/udp": [ { "HostIp": "", "HostPort": "5353" } ]
        },
        "State": { "Running": true }
      }
    ]
    "#;

    fn sample_profile() -> ContainerProfile {
        let parsed = parse_inspect_output(INSPECT_QDTODAY).unwrap();
        ContainerProfile::from_inspect(&parsed[0]).unwrap()
    }

    #[test]
    fn profile_reconstructs_ports_env_mounts_and_limits() {
        let profile = sample_profile();
        assert_eq!(profile.source_name, "qdtoday");
        assert_eq!(profile.image, "docker.1panel.live/qdtoday/qd");
        assert_eq!(
            profile.image_id,
            "sha256:e7fbff9b5e962fd3666deb9b3406b3d436c2b51703eacb509ccca98317164f16"
        );
        assert_eq!(profile.spec.ports, vec!["127.0.0.1:8923:80", "5353:53/udp"]);
        assert_eq!(
            profile.spec.volumes,
            vec![r"C:\docker\qdtoday\config:/usr/src/app/config:ro"]
        );
        assert_eq!(profile.spec.env, vec!["PATH=/usr/bin", "TZ=CST-8"]);
        assert_eq!(profile.spec.workdir, "/usr/src/app");
        assert_eq!(profile.spec.memory, "512M");
        assert_eq!(profile.spec.cpus, "1.5");
        assert_eq!(profile.spec.restart, "always");
        assert!(profile.spec.detach);
    }

    #[test]
    fn profile_quotes_command_so_tokenizer_round_trips() {
        let profile = sample_profile();
        assert_eq!(
            profile.spec.command,
            r#"sh -c "python /usr/src/app/run.py""#
        );
        assert_eq!(
            crate::wslc::commands::tokenize(&profile.spec.command),
            vec!["sh", "-c", "python /usr/src/app/run.py"]
        );
    }

    #[test]
    fn profile_prepends_extra_entrypoint_args_to_command() {
        let inspect = ContainerInspect {
            name: "/web".into(),
            config: InspectConfig {
                image: "nginx:latest".into(),
                entrypoint: Some(vec!["/entry.sh".into(), "--flag".into()]),
                cmd: vec!["nginx".into(), "-g".into(), "daemon off;".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let profile = ContainerProfile::from_inspect(&inspect).unwrap();
        assert_eq!(profile.spec.entrypoint, "/entry.sh");
        assert_eq!(profile.spec.command, "--flag nginx -g \"daemon off;\"");
    }

    #[test]
    fn restart_policy_no_is_omitted_and_on_failure_keeps_retries() {
        let no = RestartPolicy {
            name: "no".into(),
            maximum_retry_count: 0,
        };
        assert_eq!(restart_value(&no), "");
        let on_failure = RestartPolicy {
            name: "on-failure".into(),
            maximum_retry_count: 3,
        };
        assert_eq!(restart_value(&on_failure), "on-failure:3");
    }

    #[test]
    fn backup_bundle_round_trips_through_json() {
        let bundle = BackupBundle::new(vec![sample_profile()]);
        let json = serde_json::to_string_pretty(&bundle).unwrap();
        let parsed: BackupBundle = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.version, BACKUP_FORMAT_VERSION);
        assert_eq!(parsed.profiles, bundle.profiles);
    }

    #[test]
    fn sanitize_filename_keeps_ascii_and_replaces_the_rest() {
        assert_eq!(sanitize_filename("qinglong"), "qinglong");
        assert_eq!(sanitize_filename("my app/青龙"), "my_app");
        assert_eq!(sanitize_filename("***"), "container");
    }

    #[test]
    fn single_and_multiple_inspect_outputs_parse() {
        assert_eq!(parse_inspect_output(INSPECT_QDTODAY).unwrap().len(), 1);
        let one = r#"{"Name":"/x","Config":{"Image":"alpine"},"Id":"a"}"#;
        assert_eq!(parse_inspect_output(one).unwrap()[0].name, "/x");
    }

    #[test]
    fn null_heavy_inspect_still_produces_a_profile() {
        let raw = r#"
        {
          "Id": "abc",
          "Name": "/plain",
          "Image": "sha256:0123456789abcdef",
          "Config": {
            "Image": "alpine:latest",
            "Env": null,
            "Cmd": null,
            "Entrypoint": null,
            "WorkingDir": "/"
          },
          "HostConfig": null,
          "Mounts": null,
          "Ports": null,
          "State": null
        }
        "#;
        let inspect = &parse_inspect_output(raw).unwrap()[0];
        let profile = ContainerProfile::from_inspect(inspect).unwrap();
        assert!(profile.spec.ports.is_empty());
        assert!(profile.spec.volumes.is_empty());
        assert!(profile.spec.env.is_empty());
        assert!(profile.spec.command.is_empty());
        // `/` must be preserved, not dropped as "default": the image's own
        // working directory may be something else.
        assert_eq!(profile.spec.workdir, "/");
        assert!(!profile.source_running);
    }
}
