use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// User settings, persisted at `~/.config/runners-tray/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// GitHub organization the runners register to.
    pub org: String,
    /// How many runner instances the pool keeps online.
    pub instances: u32,
    /// Prefix of the runner names registered on GitHub (`<prefix>-<n>`).
    /// Defaults to the machine hostname so several machines can share the org.
    pub name_prefix: String,
    /// Extra labels, on top of GitHub's default `self-hosted,linux,x64`.
    pub labels: Vec<String>,
    /// Keep instances stopped until GitHub has a job queued for them, and stop them
    /// again after `idle_minutes` without work. Off: every instance stays online.
    pub on_demand: bool,
    /// How long an on-demand instance waits for another job before it stops.
    pub idle_minutes: u32,
    /// Show a toast when a workflow run that uses the pool starts or finishes.
    pub notifications: bool,
    /// Restore the pool's last running state when the app starts.
    pub restore_on_launch: bool,
    /// Whether the pool was running when the app last exited.
    pub was_running: bool,
    /// Screen corner the popover is anchored to: `bottom-right`, `top-right`,
    /// `bottom-left` or `top-left`.
    pub anchor: String,
    /// Monitor (connector name, e.g. `DP-3`) the popover opens on. Empty: KDE's primary.
    pub output: String,
    /// Distance in pixels between the popover and the screen edges.
    pub margin: f32,
    /// How often GitHub is polled while the popover is open, in seconds.
    pub poll_seconds: u64,
    pub font_ui: String,
    pub font_mono: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            org: "Mutual-Tecnologia".into(),
            instances: 4,
            name_prefix: hostname(),
            labels: Vec::new(),
            on_demand: true,
            idle_minutes: 5,
            notifications: true,
            restore_on_launch: true,
            was_running: false,
            anchor: "bottom-right".into(),
            output: String::new(),
            margin: 8.0,
            poll_seconds: 5,
            font_ui: "Geist".into(),
            font_mono: "Geist Mono".into(),
        }
    }
}

impl Config {
    pub fn load() -> Self {
        let path = config_file();
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|err| {
                eprintln!("invalid config at {}: {err}; using defaults", path.display());
                Self::default()
            }),
            Err(_) => {
                let cfg = Self::default();
                cfg.save();
                cfg
            }
        }
    }

    pub fn save(&self) {
        let path = config_file();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match toml::to_string_pretty(self) {
            Ok(text) => {
                if let Err(err) = std::fs::write(&path, text) {
                    eprintln!("could not save config: {err}");
                }
            }
            Err(err) => eprintln!("could not serialize config: {err}"),
        }
    }

    pub fn instances(&self) -> u32 {
        self.instances.clamp(1, MAX_INSTANCES)
    }
}

pub const MAX_INSTANCES: u32 = 8;

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(fallback),
    }
}

pub fn config_file() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("runners-tray").join("config.toml")
}

/// Root for the runner package, the instance directories and logs.
pub fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share").join("runners-tray")
}

pub fn logs_dir() -> PathBuf {
    data_dir().join("logs")
}

/// One Cargo home per instance, `~/.cache/runners-tray/cargo/<instance>`.
///
/// Jobs would otherwise share the user's `~/.cargo`. A job that saves its cache with
/// `Swatinem/rust-cache` prunes the crates *it* did not use from the registry it sees,
/// without any lock, so with a shared registry it deletes sources another instance (or
/// the user's own build) is compiling from at that moment.
pub fn cargo_home(instance: &str) -> PathBuf {
    xdg("XDG_CACHE_HOME", ".cache").join("runners-tray").join("cargo").join(instance)
}

pub fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local".into())
}
