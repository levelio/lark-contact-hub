use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const DEFAULT_LIMIT: usize = 30;
pub const DEFAULT_PREVIEW_MAX_CHARS: usize = 34;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    #[default]
    Background,
    Realtime,
}

impl SyncMode {
    pub fn parse_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "background" | "bg" | "auto" | "后台" | "后台更新" => Some(Self::Background),
            "realtime" | "real_time" | "live" | "实时" | "实时更新" => Some(Self::Realtime),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Realtime => "realtime",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    Auto,
    Zh,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedLang {
    Zh,
    En,
}

impl ResolvedLang {
    pub fn is_en(self) -> bool {
        self == Self::En
    }
}

impl Language {
    pub fn parse_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "system" | "default" => Some(Self::Auto),
            "zh" | "zh-cn" | "zh_cn" | "zh-hans" | "zh-tw" | "cn" | "chinese" => Some(Self::Zh),
            "en" | "en-us" | "en_us" | "en-gb" | "english" => Some(Self::En),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Zh => "zh",
            Self::En => "en",
        }
    }

    pub fn resolve(self, host_locale: Option<&str>) -> ResolvedLang {
        match self {
            Self::Zh => ResolvedLang::Zh,
            Self::En => ResolvedLang::En,
            Self::Auto => {
                if let Some(loc) = host_locale.map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    return locale_to_lang(loc);
                }
                if let Some(loc) = detect_system_locale() {
                    return locale_to_lang(loc);
                }
                ResolvedLang::Zh
            }
        }
    }
}

fn locale_to_lang(locale: &str) -> ResolvedLang {
    let lower = locale.trim().to_ascii_lowercase();
    if lower.starts_with("zh") {
        ResolvedLang::Zh
    } else if lower.is_empty() || lower == "c" || lower == "posix" {
        ResolvedLang::Zh
    } else {
        ResolvedLang::En
    }
}

fn detect_system_locale() -> Option<&'static str> {
    static CACHED: OnceLock<Option<String>> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
                if let Ok(val) = std::env::var(key) {
                    let trimmed = val.trim();
                    if !trimmed.is_empty()
                        && !trimmed.eq_ignore_ascii_case("c")
                        && !trimmed.eq_ignore_ascii_case("posix")
                        && !trimmed.to_ascii_lowercase().starts_with("c.")
                    {
                        return Some(trimmed.to_string());
                    }
                }
            }
            #[cfg(target_os = "macos")]
            {
                if let Ok(out) = std::process::Command::new("defaults")
                    .args(["read", "-g", "AppleLocale"])
                    .output()
                    && out.status.success()
                {
                    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !s.is_empty() {
                        return Some(s);
                    }
                }
            }
            None
        })
        .as_deref()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MentionDisplayConfig {
    pub primary: Vec<String>,
    pub secondary: Vec<String>,
    /// Max display width (in half-width units: CJK=2, ASCII=1; 34 ≈ 17 Chinese chars).
    pub preview_max_chars: usize,
    /// Exclude muted (do-not-disturb) chats when syncing recent conversations.
    pub exclude_muted: bool,
}

impl Default for MentionDisplayConfig {
    fn default() -> Self {
        Self {
            primary: vec!["kind".into(), "sep_dot".into(), "name".into()],
            secondary: vec![
                "last_message".into(),
                "sep_space".into(),
                "last_time".into(),
            ],
            preview_max_chars: DEFAULT_PREVIEW_MAX_CHARS,
            exclude_muted: false,
        }
    }
}

impl MentionDisplayConfig {
    pub fn sanitize(&mut self) {
        const ALLOWED: &[&str] = &[
            "kind",
            "name",
            "last_message",
            "last_time",
            "department",
            "external",
            "member_count",
            "email",
            "description",
            "sep_dot",
            "sep_space",
            "sep_pipe",
        ];
        self.primary.retain(|t| ALLOWED.contains(&t.as_str()));
        self.secondary.retain(|t| ALLOWED.contains(&t.as_str()));
        if !self.primary.iter().any(|t| !t.starts_with("sep_")) {
            self.primary = vec!["name".into()];
        }
        self.preview_max_chars = self.preview_max_chars.clamp(10, 120);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageFormat {
    Card,
    Text,
}

impl Default for MessageFormat {
    fn default() -> Self {
        Self::Text
    }
}

impl MessageFormat {
    pub fn parse_loose(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "card" | "卡片" | "interactive" | "markdown" => Some(Self::Card),
            "text" | "文本" | "纯文本" | "plain" => Some(Self::Text),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Card => "card",
            Self::Text => "text",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub lark_cli_path: Option<String>,
    pub lark_profile: Option<String>,
    pub default_limit: usize,
    pub language: Language,
    pub sync_mode: SyncMode,
    pub mention_display: MentionDisplayConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            lark_cli_path: None,
            lark_profile: None,
            default_limit: DEFAULT_LIMIT,
            language: Language::Auto,
            sync_mode: SyncMode::Background,
            mention_display: MentionDisplayConfig::default(),
        }
    }
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("LARK_HUB_DATA_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("lark-contact-hub")
}

pub fn settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join("settings.json")
}

pub fn state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state-v2.json")
}

pub fn load_config(data_dir: &Path) -> AppConfig {
    let path = settings_path(data_dir);
    let mut cfg = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<AppConfig>(&raw).ok())
        .unwrap_or_default();
    cfg.default_limit = cfg.default_limit.clamp(1, 200);
    cfg.mention_display.sanitize();
    cfg
}

pub fn save_config(data_dir: &Path, cfg: &AppConfig) -> Result<()> {
    let path = settings_path(data_dir);
    write_private_json(&path, cfg)
}

pub fn write_private_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create dir {}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(value)?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    write_file_0600(&tmp, format!("{body}\n").as_bytes())?;
    fs::rename(&tmp, path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

#[cfg(unix)]
fn write_file_0600(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)?;
    Ok(())
}

#[cfg(not(unix))]
fn write_file_0600(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes)?;
    Ok(())
}
