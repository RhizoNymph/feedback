//! Machine-level settings (audio devices), kept out of projects because they belong to this
//! computer: `%APPDATA%/feedback/settings.json` (or `~/.config/feedback` elsewhere).

use serde::{Deserialize, Serialize};

#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
pub struct Settings {
    /// Output device name; `None` follows the system default.
    #[serde(default)]
    pub output_device: Option<String>,
    /// WASAPI exclusive mode (low latency, locks other apps out of the device).
    #[serde(default)]
    pub exclusive: bool,
    /// Microphone; `None` follows the system default.
    #[serde(default)]
    pub input_device: Option<String>,
}

/// A file in this machine's feedback folder (`%APPDATA%/feedback`, or `~/.config/feedback`).
pub fn app_file(name: &str) -> Option<std::path::PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
    Some(base.join("feedback").join(name))
}

fn path() -> Option<std::path::PathBuf> {
    app_file("settings.json")
}

impl Settings {
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let p = path().ok_or_else(|| anyhow::anyhow!("no settings folder"))?;
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(p, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}
