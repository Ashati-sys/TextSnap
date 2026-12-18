//! User settings, stored as JSON in %APPDATA%\TextSnap\config.json.
//! Missing fields fall back to defaults, so old config files keep working.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Shortcut for the screen-region capture, e.g. "ctrl+7", "ctrl+shift+s", "alt+F9".
    pub region_hotkey: String,
    pub copy_to_clipboard: bool,
    pub save_to_file: bool,
    /// Show a small Windows notification after each capture.
    pub show_notification: bool,
    /// Folder for PNG files. Empty = Pictures\TextSnap.
    pub save_dir: String,
    /// Open the result in TextSnap's viewer (natural size, scrollable):
    /// "long" = after long (scrolling) captures, "always", or "never".
    pub show_preview: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            region_hotkey: "ctrl+7".into(),
            copy_to_clipboard: true,
            save_to_file: true,
            show_notification: true,
            save_dir: String::new(),
            show_preview: "long".into(),
        }
    }
}

impl Config {
    pub fn config_dir() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("TextSnap")
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.json")
    }

    /// Load the config, creating the file with defaults on first run.
    /// Returns the config plus an error message if the file was unreadable.
    pub fn load_or_create() -> (Config, Option<String>) {
        let path = Self::config_path();
        match std::fs::read_to_string(&path) {
            Ok(s) => match serde_json::from_str::<Config>(&s) {
                Ok(c) => {
                    // Re-save so the file always shows exactly the current settings.
                    if let Ok(json) = serde_json::to_string_pretty(&c) {
                        if json != s {
                            let _ = std::fs::write(&path, json);
                        }
                    }
                    (c, None)
                }
                Err(e) => (
                    Config::default(),
                    Some(format!("The settings file has an error, so the default settings are used.\n{e}")),
                ),
            },
            Err(_) => {
                let c = Config::default();
                let _ = std::fs::create_dir_all(Self::config_dir());
                if let Ok(json) = serde_json::to_string_pretty(&c) {
                    let _ = std::fs::write(&path, json);
                }
                (c, None)
            }
        }
    }

    pub fn output_dir(&self) -> PathBuf {
        if !self.save_dir.trim().is_empty() {
            return PathBuf::from(self.save_dir.trim());
        }
        dirs::picture_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("TextSnap")
    }
}
