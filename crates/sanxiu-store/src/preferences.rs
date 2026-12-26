//! Vault-scoped user preferences (`<vault>/preferences.json`) and global Vault bootstrap pointer
//! (`~/.config/ulysses-rust/vault.json`).

use crate::profile::{Profile, create_private_dir, vault_exists};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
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
    /// None follows the system locale until explicitly overridden.
    pub chinese: Option<bool>,
    pub high_contrast: bool,
    pub preview_lines: u8,
    pub show_sheet_details: bool,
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
    /// Render standalone `$$...$$` math equations & images when caret is outside the block.
    pub show_math_image_preview: bool,
    /// Automatically continue bullet/numbered lists on Enter.
    pub smart_list_continuation: bool,
    /// Automatically pair brackets and quotes in code blocks.
    pub auto_pair_brackets: bool,
    /// Indentation width in spaces (`2` or `4`).
    pub tab_width: u8,
    /// Default export format (markdown, txt, html, rtf, epub).
    pub default_export_format: String,
    /// Last preview style, with its editable ULSS source if present.
    pub last_export_style: Option<String>,
    /// Default daily/sheet word goal.
    pub daily_word_goal: u32,
}

impl Default for WriterPreferences {
    fn default() -> Self {
        Self {
            schema_version: 1,
            theme: ThemeMode::Light,
            chinese: None,
            high_contrast: false,
            preview_lines: 2,
            show_sheet_details: false,
            font_latin: "System Default".to_string(),
            font_cjk: "System Default".to_string(),
            font_code: "Auto".to_string(),
            code_ligatures: true,
            font_size_px: 16.5,
            line_height: 1.6,
            editor_width_px: 680.0,
            continuous_mode: true,
            show_math_image_preview: true,
            smart_list_continuation: true,
            auto_pair_brackets: true,
            tab_width: 2,
            default_export_format: "markdown".to_string(),
            last_export_style: None,
            daily_word_goal: 500,
        }
    }
}

impl WriterPreferences {
    /// Path to `<vault_dir>/preferences.json`.
    pub fn file_path(vault_dir: &Path) -> PathBuf {
        vault_dir.join(if Profile::current().is_dev() {
            "preferences.dev.json"
        } else {
            PREFERENCES_FILENAME
        })
    }

    /// Load preferences from `<vault_dir>/preferences.json`, falling back to defaults if missing.
    pub fn load_from_vault(vault_dir: &Path) -> Self {
        Self::try_load_from_vault(vault_dir).unwrap_or_default()
    }

    pub fn try_load_from_vault(vault_dir: &Path) -> io::Result<Self> {
        let path = Self::file_path(vault_dir);
        let result = match fs::read(path) {
            Ok(raw) => serde_json::from_slice::<Self>(&raw).map_err(io::Error::other)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e),
        };
        result.check_version()?;
        Ok(result.clamped())
    }

    fn check_version(&self) -> io::Result<()> {
        if self.schema_version != Self::default().schema_version {
            return Err(io::Error::other(format!(
                "unsupported preference schema {}",
                self.schema_version
            )));
        }
        Ok(())
    }

    /// Reject unreadable or newer settings rather than overwriting the original.
    /// Preserve unknown keys even for compatible minor updates.
    pub fn save_to_vault(&self, vault_dir: &Path) -> io::Result<PathBuf> {
        self.check_version()?;
        let target = Self::file_path(vault_dir);
        let mut json = serde_json::to_value(self.clone().clamped())?;
        match fs::read(&target) {
            Ok(raw) => {
                let old = serde_json::from_slice::<Self>(&raw)?;
                old.check_version()?;
                if let serde_json::Value::Object(fields) = serde_json::from_slice(&raw)?
                    && let Some(dest) = json.as_object_mut()
                {
                    for (k, v) in fields {
                        dest.entry(k).or_insert(v);
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        atomic_json(&target, &json)?;
        Ok(target)
    }

    /// Resolve legacy format choices and keep numeric preferences in bounds.
    pub fn clamped(mut self) -> Self {
        match self.default_export_format.to_ascii_lowercase().as_str() {
            "pdf" | "docx" | "md" => self.default_export_format = "markdown".to_string(),
            "plaintext" => self.default_export_format = "txt".to_string(),
            _ => (),
        }
        let defaults = Self::default();
        let sanitize = |val: f32, default: f32, min: f32, max: f32| {
            if val.is_finite() { val } else { default }.clamp(min, max)
        };
        self.font_size_px = sanitize(self.font_size_px, defaults.font_size_px, 12.0, 28.0);
        self.line_height = sanitize(self.line_height, defaults.line_height, 1.2, 2.2);
        self.editor_width_px =
            sanitize(self.editor_width_px, defaults.editor_width_px, 480.0, 1080.0);
        self.preview_lines = self.preview_lines.min(4);
        self.tab_width = if self.tab_width >= 4 { 4 } else { 2 };
        self.daily_word_goal = self.daily_word_goal.clamp(50, 50_000);
        self
    }
}

fn atomic_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing preferences directory"))?;
    create_private_dir(parent)?;
    let tmp = parent.join(format!(".preferences-{}.tmp", uuid::Uuid::new_v4()));
    let payload = serde_json::to_vec_pretty(value)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        file.write_all(&payload)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        fs::File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

/// Minimal global bootstrap pointer stored in `~/.config/ulysses-rust/vault.json`
/// so the application remembers which Vault directory to open on startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct VaultBootstrap {
    vault_path: PathBuf,
}

fn bootstrap_config_path() -> PathBuf {
    let profile = Profile::current();
    profile
        .config_dir()
        .map(|dir| dir.join("vault.json"))
        .unwrap_or_else(|| PathBuf::from(format!(".{}-vault.json", profile.namespace())))
}

pub fn default_vault_dir() -> PathBuf {
    let profile = Profile::current();
    profile
        .data_dir()
        .unwrap_or_else(|| PathBuf::from(format!("./{}-vault", profile.namespace())))
}

fn explicit_vault() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("SANXIU_DATA_DIR")
        .filter(|p| !p.is_empty())
        .or_else(|| std::env::var_os("WRITER_DATA_DIR").filter(|p| !p.is_empty()))
    {
        return Some(PathBuf::from(path));
    }
    let config: VaultBootstrap =
        serde_json::from_slice(&fs::read(bootstrap_config_path()).ok()?).ok()?;
    (!config.vault_path.as_os_str().is_empty()).then_some(config.vault_path)
}

pub fn legacy_vault_dir() -> PathBuf {
    let default = default_vault_dir();
    if cfg!(target_os = "macos")
        && default.ends_with("Sanxiu/Vault")
        && let Some(home) = std::env::var_os("HOME")
    {
        let old = PathBuf::from(home).join(".local/share/ulysses-rust");
        if vault_exists(&old) {
            return old;
        }
        return old.with_file_name("writer");
    }
    default.with_file_name("writer")
}

pub fn ambiguous_vaults() -> Option<(PathBuf, PathBuf)> {
    let old = legacy_vault_dir();
    let new = default_vault_dir();
    (!Profile::current().is_dev()
        && explicit_vault().is_none()
        && vault_exists(&old)
        && vault_exists(&new)
        && old.canonicalize().ok() != new.canonicalize().ok())
    .then_some((old, new))
}

pub fn resolve_active_vault_dir() -> PathBuf {
    explicit_vault().unwrap_or_else(|| {
        let old = legacy_vault_dir();
        let new = default_vault_dir();
        if !Profile::current().is_dev() && vault_exists(&old) && !vault_exists(&new) {
            old
        } else {
            new
        }
    })
}

/// Returns `true` when the user has already saved a vault location in `vault.json`.
pub fn has_saved_vault_dir() -> bool {
    bootstrap_config_path().is_file()
}

/// Persist the chosen Vault directory path to the global bootstrap pointer so future launches
/// open the same Vault automatically.
pub fn save_active_vault_dir(vault_dir: &Path) -> Result<(), std::io::Error> {
    let cfg = bootstrap_config_path();
    let boot = VaultBootstrap {
        vault_path: vault_dir.canonicalize()?,
    };
    atomic_json(&cfg, &boot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obsolete_paragraph_dimming_does_not_reset_other_preferences() {
        let old = r#"{"focus_mode_dimming":true,"line_height":1.8}"#;
        let prefs: WriterPreferences = serde_json::from_str(old).unwrap();
        assert_eq!(prefs.line_height, 1.8);
        assert!(
            serde_json::to_value(&prefs)
                .unwrap()
                .get("focus_mode_dimming")
                .is_none()
        );
    }

    #[test]
    fn retired_export_preferences_fall_back_without_rewriting_the_vault() {
        let dir = tempfile::tempdir().unwrap();
        let path = WriterPreferences::file_path(dir.path());
        for old in ["pdf", "docx", "PDF", "DOCX"] {
            let data = serde_json::json!({"default_export_format":old,"daily_word_goal":1550,"last_export_style":"existing"}).to_string();
            fs::write(&path, &data).unwrap();
            let prefs = WriterPreferences::try_load_from_vault(dir.path()).unwrap();
            assert_eq!(prefs.default_export_format, "markdown");
            assert_eq!(prefs.daily_word_goal, 1550);
            assert_eq!(fs::read_to_string(&path).unwrap(), data);
        }
    }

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
            show_math_image_preview: true,
            smart_list_continuation: true,
            auto_pair_brackets: false,
            tab_width: 4,
            default_export_format: "epub".into(),
            daily_word_goal: 1200,
            ..WriterPreferences::default()
        };

        let saved_path = prefs.save_to_vault(dir.path()).unwrap();
        assert_eq!(saved_path, WriterPreferences::file_path(dir.path()));
        let loaded = WriterPreferences::load_from_vault(dir.path());
        assert_eq!(loaded, prefs);
    }
}
