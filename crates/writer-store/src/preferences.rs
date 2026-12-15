//! Vault-scoped user preferences (`<vault>/preferences.json`) and global Vault bootstrap pointer
//! (`~/.config/ulysses-rust/vault.json`).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const PREFERENCES_FILENAME: &str = "preferences.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
}

/// All user-configurable application & Markdown editor preferences.
/// Stored directly inside `<vault_dir>/preferences.json` so a Vault is self-contained and portable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WriterPreferences {
    pub schema_version: u32,
    pub theme: ThemeMode,
    /// Preferred font family for English / Latin text (or `"System Default"`).
    pub font_latin: String,
    /// Preferred font family for Chinese / CJK text (or `"System Default"`).
    pub font_cjk: String,
    /// Preferred monospace font family for code blocks & inline code (or `"Auto"`).
    pub font_code: String,
    /// Enable OpenType programming ligatures (`calt`, `liga`, `dlig`) in code blocks & inline code.
    pub code_ligatures: bool,
    pub font_size_px: f32,
    pub line_height: f32,
    pub editor_width_px: f32,
    /// Seamless Ulysses-style continuous browsing across sheets in a group.
    pub continuous_mode: bool,
    /// Paragraph focus dimming mode.
    pub focus_mode_dimming: bool,
    /// Show bottom Markdown markup toolbar in editor.
    pub show_markup_bar: bool,
    /// Render standalone `$$...$$` math equations & images when caret is outside the block.
    pub show_math_image_preview: bool,
    /// Automatically continue bullet/numbered lists on Enter.
    pub smart_list_continuation: bool,
    /// Automatically pair brackets and quotes in code blocks.
    pub auto_pair_brackets: bool,
    /// Indentation width in spaces (`2` or `4`).
    pub tab_width: u8,
    /// Default export format (`markdown`, `html`, `pdf`, `docx`, `epub`, `txt`).
    pub default_export_format: String,
    /// Default daily/sheet word goal.
    pub daily_word_goal: u32,
}

impl Default for WriterPreferences {
    fn default() -> Self {
        Self {
            schema_version: 1,
            theme: ThemeMode::Light,
            font_latin: "System Default".to_string(),
            font_cjk: "System Default".to_string(),
            font_code: "Auto".to_string(),
            code_ligatures: true,
            font_size_px: 16.5,
            line_height: 1.6,
            editor_width_px: 680.0,
            continuous_mode: true,
            focus_mode_dimming: false,
            show_markup_bar: true,
            show_math_image_preview: true,
            smart_list_continuation: true,
            auto_pair_brackets: true,
            tab_width: 2,
            default_export_format: "markdown".to_string(),
            daily_word_goal: 500,
        }
    }
}

impl WriterPreferences {
    /// Path to `<vault_dir>/preferences.json`.
    pub fn file_path(vault_dir: &Path) -> PathBuf {
        vault_dir.join(PREFERENCES_FILENAME)
    }

    /// Load preferences from `<vault_dir>/preferences.json`, falling back to defaults if missing.
    pub fn load_from_vault(vault_dir: &Path) -> Self {
        let path = Self::file_path(vault_dir);
        match fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str::<Self>(&raw)
                .unwrap_or_default()
                .clamped(),
            Err(_) => Self::default(),
        }
    }

    /// Persist preferences atomically (write temp file -> rename) to `<vault_dir>/preferences.json`.
    pub fn save_to_vault(&self, vault_dir: &Path) -> Result<PathBuf, std::io::Error> {
        fs::create_dir_all(vault_dir)?;
        let target = Self::file_path(vault_dir);
        let tmp = vault_dir.join(format!(".{PREFERENCES_FILENAME}.tmp"));
        let json =
            serde_json::to_string_pretty(&self.clone().clamped()).map_err(std::io::Error::other)?;
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &target)?;
        Ok(target)
    }

    /// Clamp numeric preferences into safe rendering bounds.
    pub fn clamped(mut self) -> Self {
        self.font_size_px = self.font_size_px.clamp(12.0, 28.0);
        self.line_height = self.line_height.clamp(1.2, 2.2);
        self.editor_width_px = self.editor_width_px.clamp(480.0, 1080.0);
        self.tab_width = if self.tab_width >= 4 { 4 } else { 2 };
        self.daily_word_goal = self.daily_word_goal.clamp(50, 50_000);
        self
    }
}

/// Minimal global bootstrap pointer stored in `~/.config/ulysses-rust/vault.json`
/// so the application remembers which Vault directory to open on startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct VaultBootstrap {
    vault_path: PathBuf,
}

fn bootstrap_config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("ulysses-rust").join("vault.json");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home)
            .join(".config")
            .join("ulysses-rust")
            .join("vault.json");
    }
    PathBuf::from(".").join(".ulysses-rust-vault.json")
}

/// Default Vault directory if no `WRITER_DATA_DIR` or bootstrap pointer has been set.
pub fn default_vault_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("ulysses-rust");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home)
            .join(".local/share")
            .join("ulysses-rust");
    }
    PathBuf::from("./ulysses-rust-vault")
}

/// Resolve the active Vault directory at startup:
/// 1. `WRITER_DATA_DIR` environment variable (explicit override)
/// 2. `~/.config/ulysses-rust/vault.json` bootstrap pointer
/// 3. Default XDG data directory (`~/.local/share/ulysses-rust`)
pub fn resolve_active_vault_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("WRITER_DATA_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    let cfg = bootstrap_config_path();
    if let Ok(raw) = fs::read_to_string(&cfg)
        && let Ok(boot) = serde_json::from_str::<VaultBootstrap>(&raw)
        && !boot.vault_path.as_os_str().is_empty()
    {
        return boot.vault_path;
    }
    default_vault_dir()
}

/// Persist the chosen Vault directory path to the global bootstrap pointer so future launches
/// open the same Vault automatically.
pub fn save_active_vault_dir(vault_dir: &Path) -> Result<(), std::io::Error> {
    let cfg = bootstrap_config_path();
    if let Some(parent) = cfg.parent() {
        fs::create_dir_all(parent)?;
    }
    let boot = VaultBootstrap {
        vault_path: vault_dir.to_path_buf(),
    };
    let json = serde_json::to_string_pretty(&boot).map_err(std::io::Error::other)?;
    fs::write(&cfg, json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_roundtrip_and_clamp_in_vault() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = WriterPreferences {
            theme: ThemeMode::Dark,
            font_latin: "Georgia".into(),
            font_cjk: "Noto Serif CJK SC".into(),
            font_code: "JetBrains Mono".into(),
            font_size_px: 18.0,
            line_height: 1.75,
            editor_width_px: 760.0,
            continuous_mode: true,
            focus_mode_dimming: true,
            show_markup_bar: false,
            show_math_image_preview: true,
            smart_list_continuation: true,
            auto_pair_brackets: false,
            tab_width: 4,
            default_export_format: "pdf".into(),
            daily_word_goal: 1200,
            ..WriterPreferences::default()
        };

        let saved_path = prefs.save_to_vault(dir.path()).unwrap();
        assert_eq!(saved_path, dir.path().join("preferences.json"));
        let loaded = WriterPreferences::load_from_vault(dir.path());
        assert_eq!(loaded, prefs);
    }
}
