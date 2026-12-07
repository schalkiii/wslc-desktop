//! Windows login integration: the per-user Run key and the launch flags it
//! passes back to the app.
//!
//! "Start with Windows" is implemented as a value under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` — per-user, so no
//! elevation is ever required. The stored command line is
//!
//! ```text
//! "C:\path\to\wslc-desktop.exe" --autostart [--silent]
//! ```
//!
//! `--autostart` tells the app it was started at login (so the containers
//! checked for autostart are started too); `--silent` keeps the window hidden
//! at login, leaving only the tray icon.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Registry value name under the per-user Run key.
const RUN_VALUE: &str = "wslc-desktop";

/// The per-user Run key (HKCU; no admin rights required).
#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Flags parsed from the process command line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LaunchFlags {
    /// `--autostart`: launched by the Run key at login — start the containers
    /// checked for autostart.
    pub autostart: bool,
    /// `--silent`: start with the window hidden (tray only).
    pub silent: bool,
}

/// Parse `--autostart` / `--silent` out of the process arguments.
pub fn parse_launch_flags(args: impl Iterator<Item = String>) -> LaunchFlags {
    let mut flags = LaunchFlags::default();
    for arg in args {
        match arg.as_str() {
            "--autostart" => flags.autostart = true,
            "--silent" => flags.silent = true,
            _ => {}
        }
    }
    flags
}

/// The login-autostart settings that must survive a reboot even when the app
/// was killed before eframe's periodic save ran. Written to
/// `%APPDATA%\wslc-desktop\autostart.json` on every change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AutostartPreferences {
    pub enabled: bool,
    pub silent: bool,
    pub close_to_tray: bool,
    pub exit_after_autostart: bool,
    pub containers: Vec<String>,
}

impl Default for AutostartPreferences {
    fn default() -> Self {
        Self {
            enabled: false,
            silent: true,
            close_to_tray: true,
            exit_after_autostart: false,
            containers: Vec::new(),
        }
    }
}

/// Path of the immediately-saved autostart preferences.
pub fn preferences_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return PathBuf::from(appdata)
                .join("wslc-desktop")
                .join("autostart.json");
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("autostart.json")))
        .unwrap_or_else(|| PathBuf::from("autostart.json"))
}

/// Read the immediately-saved preferences. `None` means the file does not
/// exist yet (first run or an older build), so eframe settings stay in charge.
pub fn load_preferences() -> Option<AutostartPreferences> {
    let text = std::fs::read_to_string(preferences_path()).ok()?;
    serde_json::from_str(&text).ok()
}

/// Persist preferences synchronously. The caller decides whether a write
/// failure is worth surfacing in the UI.
pub fn save_preferences(preferences: &AutostartPreferences) -> anyhow::Result<()> {
    let path = preferences_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(preferences)?;
    std::fs::write(path, text)?;
    Ok(())
}

/// The exact command line written to the Run key.
///
/// The exe path is quoted because install paths may contain spaces.
pub fn run_key_command(exe: &Path, silent: bool) -> String {
    let mut command = format!("\"{}\" --autostart", exe.display());
    if silent {
        command.push_str(" --silent");
    }
    command
}

/// Create, update, or remove the Run-key entry.
#[cfg(windows)]
pub fn set_enabled(enabled: bool, silent: bool) -> anyhow::Result<()> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if enabled {
        let exe = std::env::current_exe()?;
        let (key, _) = hkcu.create_subkey(RUN_KEY)?;
        key.set_value(RUN_VALUE, &run_key_command(&exe, silent))?;
    } else if let Ok(key) = hkcu.open_subkey_with_flags(RUN_KEY, winreg::enums::KEY_SET_VALUE) {
        // A missing value (NotFound) means “already disabled”: ignore it.
        let _ = key.delete_value(RUN_VALUE);
    }
    Ok(())
}

/// The command line currently registered in the Run key, if any.
#[cfg(windows)]
pub fn registered_command() -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(RUN_KEY)
        .and_then(|key| key.get_value::<String, _>(RUN_VALUE))
        .ok()
}

// Non-Windows stubs keep the crate buildable on other hosts (`cargo check`).
#[cfg(not(windows))]
pub fn set_enabled(_enabled: bool, _silent: bool) -> anyhow::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn registered_command() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::{parse_launch_flags, run_key_command, AutostartPreferences};
    use std::path::Path;

    /// 只识别 `--autostart` / `--silent`；其他参数一律忽略。
    #[test]
    fn parse_flags_recognizes_only_known_switches() {
        let flags = parse_launch_flags(
            ["--autostart", "--silent", "--other"]
                .iter()
                .map(|s| s.to_string()),
        );
        assert!(flags.autostart);
        assert!(flags.silent);

        let none = parse_launch_flags(["--unknown"].iter().map(|s| s.to_string()));
        assert_eq!(none, super::LaunchFlags::default());

        let only_silent = parse_launch_flags(["--silent"].iter().map(|s| s.to_string()));
        assert!(!only_silent.autostart);
        assert!(only_silent.silent);
    }

    /// Run 键命令：exe 路径带引号；`--silent` 决定是否追加隐藏启动参数。
    #[test]
    fn run_key_command_quotes_exe_and_appends_silent() {
        let exe = Path::new(r"C:\Program Files\wslc desktop\wslc-desktop.exe");
        assert_eq!(
            run_key_command(exe, false),
            r#""C:\Program Files\wslc desktop\wslc-desktop.exe" --autostart"#
        );
        assert_eq!(
            run_key_command(exe, true),
            r#""C:\Program Files\wslc desktop\wslc-desktop.exe" --autostart --silent"#
        );
    }

    /// 自启动偏好必须能无损往返 JSON（重启前立即落盘的就是这份数据）。
    #[test]
    fn autostart_preferences_roundtrip() {
        let prefs = AutostartPreferences {
            enabled: true,
            silent: false,
            close_to_tray: true,
            exit_after_autostart: true,
            containers: vec!["web".into(), "db".into()],
        };
        let text = serde_json::to_string(&prefs).expect("serialize preferences");
        let back: AutostartPreferences = serde_json::from_str(&text).expect("parse preferences");
        assert_eq!(prefs, back);
    }

    /// 旧文件缺字段时必须回落到安全默认值，而不是解析失败。
    #[test]
    fn autostart_preferences_default_missing_fields() {
        let prefs: AutostartPreferences = serde_json::from_str("{}").expect("empty object");
        assert_eq!(prefs, AutostartPreferences::default());
        assert!(prefs.silent, "silent login start defaults on");
        assert!(prefs.close_to_tray, "close to tray defaults on");
    }
}
