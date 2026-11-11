//! Machine-level settings (audio devices, which panels are folded away), kept out of projects
//! because they belong to this computer and its screen: `%APPDATA%/feedback/settings.json`
//! (or `~/.config/feedback` elsewhere).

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
    /// Collapsed sidebars and control bar (ADR-73). Which pane is maximized isn't kept.
    #[serde(default)]
    pub layout: Layout,
    /// The audio interface's output latency as Live uses it, in ms, so the visuals line up
    /// with what's heard from Live (Live shows it in Preferences → Audio). `None` = 10 ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_latency_ms: Option<f32>,
}

/// Which of the window's side panels are collapsed to a slim strip.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    /// The primary sidebar on the left (library, MIDI or PERFORM).
    pub left: bool,
    /// The secondary sidebar on the right (the code editor).
    pub right: bool,
    /// The bottom panel (the timeline drawer).
    pub bottom: bool,
    /// The control bar under the toolbar.
    pub bar: bool,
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

    /// Writes just the layout into the settings file, keeping whatever else is there.
    pub fn save_layout(layout: Layout) -> anyhow::Result<()> {
        let mut s = Self::load();
        s.layout = layout;
        s.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_defaults_when_missing() {
        // Settings written before ADR-73 have no layout: everything starts expanded.
        let s: Settings = serde_json::from_str(r#"{"output_device":null,"exclusive":true}"#).unwrap();
        assert!(s.exclusive);
        assert_eq!(s.layout, Layout::default());
        let s: Settings = serde_json::from_str(r#"{"layout":{"left":true}}"#).unwrap();
        assert_eq!(s.layout, Layout { left: true, ..Default::default() });
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }
}
