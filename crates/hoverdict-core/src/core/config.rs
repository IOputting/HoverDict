use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

static CONFIG_WRITE_BLOCKED: AtomicBool = AtomicBool::new(false);

pub fn is_config_write_blocked() -> bool {
    CONFIG_WRITE_BLOCKED.load(Ordering::SeqCst)
}

pub const BUILTIN_SERVICES: [&str; 11] = [
    "bing_dict",
    "youdao",
    "google",
    "bing",
    "freedict",
    "mymemory",
    "deepl",
    "baidu",
    "tencent",
    "caiyun",
    "claude",
];

const LEGACY_OPENAI_PRESETS: [&str; 11] = [
    "deepseek",
    "openai",
    "gemini",
    "zhipu",
    "siliconflow",
    "qwen",
    "moonshot",
    "volcengine_ai",
    "groq",
    "openrouter",
    "ollama",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TtsPolicy {
    Online,
    LocalOnly,
    Off,
}

/// Returns true when `endpoint` resolves to a local/private network host
/// (loopback, RFC1918 private, link-local, or `.local`/`.internal` hostname).
pub fn is_local_endpoint(endpoint: &str) -> bool {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".local") || h.ends_with(".internal") {
        return true;
    }
    let stripped = h.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = stripped.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
            }
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
    }
    false
}

pub fn config_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    let dir = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("HoverDict");

    #[cfg(target_os = "macos")]
    let dir = PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join("Library")
        .join("Application Support")
        .join("HoverDict");

    #[cfg(target_os = "linux")]
    let dir = {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
            });
        let modern = base.join("hoverdict");
        let legacy = base.join("easydict-linux");
        if !modern.exists() && legacy.exists() {
            let _ = fs::rename(&legacy, &modern);
        }
        if modern.exists() || !legacy.exists() {
            modern
        } else {
            legacy
        }
    };

    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn cache_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("HoverDict")
        .join("cache");

    #[cfg(target_os = "macos")]
    let dir = PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join("Library")
        .join("Caches")
        .join("HoverDict");

    #[cfg(target_os = "linux")]
    let dir = {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")
            });
        let modern = base.join("hoverdict");
        let legacy = base.join("easydict-linux");
        if !modern.exists() && legacy.exists() {
            let _ = fs::rename(&legacy, &modern);
        }
        if modern.exists() || !legacy.exists() {
            modern
        } else {
            legacy
        }
    };

    let _ = fs::create_dir_all(&dir);
    dir
}

#[cfg(unix)]
pub fn runtime_socket_path() -> PathBuf {
    if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR") {
        let p = PathBuf::from(rt);
        if p.is_dir() {
            return p.join("hoverdict.sock");
        }
    }
    std::env::temp_dir().join(format!("hoverdict-{}.sock", unsafe { libc::getuid() }))
}

/// Dedicated atomic file for Wayland ScreenCast `restore_token` so token rotations inside
/// `SilentCapturer` can never be clobbered by concurrent `config.json` writes (e.g. window geometry).
pub fn load_screencast_token(fallback: &str) -> String {
    let path = config_dir().join("screencast_token");
    if let Ok(raw) = fs::read_to_string(&path) {
        let t = raw.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    fallback.trim().to_string()
}

#[cfg(target_os = "linux")]
pub fn save_screencast_token(token: &str) {
    let path = config_dir().join("screencast_token");
    let clean = token.trim();
    if clean.is_empty() {
        let _ = fs::remove_file(&path);
        return;
    }
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, clean).is_ok() {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        if fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    }
}

fn default_true() -> bool {
    true
}

pub const OCR_ENGINE_SYSTEM: &str = "system";
pub const OCR_ENGINE_PPOCR_V6: &str = "ppocr_v6";

pub const PPOCR_DET_TINY: &str = "ppocrv6_tiny_det";
pub const PPOCR_DET_SMALL: &str = "ppocrv6_small_det";
pub const PPOCR_REC_TINY: &str = "ppocrv6_tiny_rec";
pub const PPOCR_REC_SMALL: &str = "ppocrv6_small_rec";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OcrRouteConfig {
    /// "system" | "ppocr_v6"
    pub engine: String,
    /// "ppocrv6_tiny_det" | "ppocrv6_small_det"
    pub det_model: String,
    /// "ppocrv6_tiny_rec" | "ppocrv6_small_rec"
    pub rec_model: String,
}

impl Default for OcrRouteConfig {
    fn default() -> Self {
        Self {
            engine: OCR_ENGINE_SYSTEM.into(),
            det_model: PPOCR_DET_TINY.into(),
            rec_model: PPOCR_REC_SMALL.into(),
        }
    }
}

impl OcrRouteConfig {
    pub fn normalize(&mut self) {
        if !matches!(self.engine.as_str(), OCR_ENGINE_SYSTEM | OCR_ENGINE_PPOCR_V6) {
            self.engine = OCR_ENGINE_SYSTEM.into();
        }
        if !matches!(self.det_model.as_str(), PPOCR_DET_TINY | PPOCR_DET_SMALL) {
            self.det_model = PPOCR_DET_TINY.into();
        }
        if !matches!(self.rec_model.as_str(), PPOCR_REC_TINY | PPOCR_REC_SMALL) {
            self.rec_model = PPOCR_REC_SMALL.into();
        }
    }

    pub fn uses_ppocr(&self) -> bool {
        self.engine == OCR_ENGINE_PPOCR_V6
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OcrConfig {
    /// Screenshot in-place overlay translation OCR routing
    pub overlay: OcrRouteConfig,
    /// Screenshot text extraction (silent copy / mini window) OCR routing
    pub snip_text: OcrRouteConfig,
    /// Hover word lookup OCR routing
    pub hover: OcrRouteConfig,
    /// Screenshot-only protection: off | display | display_inline.
    pub formula_overlay: String,
    pub formula_snip: String,
    /// ONNX Runtime CPU intra-op threads (0 = auto)
    pub cpu_threads: u32,
    /// Auto-unload loaded ONNX sessions after idle seconds (0 = disable)
    pub idle_unload_secs: u64,
    /// Model download mirror: "hf_mirror" | "huggingface"
    pub download_mirror: String,
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            overlay: OcrRouteConfig {
                engine: OCR_ENGINE_SYSTEM.into(),
                det_model: PPOCR_DET_TINY.into(),
                rec_model: PPOCR_REC_SMALL.into(),
            },
            snip_text: OcrRouteConfig {
                engine: OCR_ENGINE_SYSTEM.into(),
                det_model: PPOCR_DET_TINY.into(),
                rec_model: PPOCR_REC_SMALL.into(),
            },
            hover: OcrRouteConfig {
                engine: OCR_ENGINE_SYSTEM.into(),
                det_model: PPOCR_DET_TINY.into(),
                rec_model: PPOCR_REC_TINY.into(),
            },
            formula_overlay: "off".into(),
            formula_snip: "off".into(),
            cpu_threads: 0,
            idle_unload_secs: 300,
            download_mirror: "hf_mirror".into(),
        }
    }
}

impl OcrConfig {
    pub fn normalize(&mut self) {
        self.overlay.normalize();
        self.snip_text.normalize();
        self.hover.normalize();
        for mode in [&mut self.formula_overlay, &mut self.formula_snip] {
            if !matches!(mode.as_str(), "display" | "display_inline") {
                *mode = "off".into();
            }
        }
        self.cpu_threads = self.cpu_threads.min(16);
        if self.idle_unload_secs > 3600 {
            self.idle_unload_secs = 3600;
        }
        if !matches!(self.download_mirror.as_str(), "hf_mirror" | "huggingface") {
            self.download_mirror = "hf_mirror".into();
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceConfig {
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub auto_translate: bool,
    #[serde(default = "default_true")]
    pub query_word: bool,
    #[serde(default = "default_true")]
    pub query_sentence: bool,
    pub builtin: bool,
    pub name: String,
    pub endpoint: String,
    pub api_key: String,
    pub model: String,
    pub icon_url: String,
    pub prompt: String,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_translate: true,
            query_word: true,
            query_sentence: true,
            builtin: false,
            name: String::new(),
            endpoint: String::new(),
            api_key: String::new(),
            model: String::new(),
            icon_url: String::new(),
            prompt: String::new(),
        }
    }
}

pub fn default_mouse_gestures() -> HashMap<String, String> {
    HashMap::from([
        ("R".into(), "translate_selection".into()),
        ("U".into(), "toggle_hover_free".into()),
        ("L".into(), "toggle_mini".into()),
        ("D".into(), "ocr_translate".into()),
        ("DR".into(), "ocr_silent".into()),
    ])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MouseGestureConfig {
    /// Experimental opt-in mouse gestures (default false = zero overhead).
    pub enabled: bool,
    /// Trigger button: "right" | "middle"
    pub button: String,
    /// Minimum stroke distance in pixels (40..=200).
    pub min_distance_px: u32,
    /// Pattern ("R" | "L" | "U" | "D" | "DR") -> action id ("" = disabled).
    pub actions: HashMap<String, String>,
}

impl Default for MouseGestureConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            button: "right".into(),
            min_distance_px: 60,
            actions: default_mouse_gestures(),
        }
    }
}

impl MouseGestureConfig {
    pub fn normalize(&mut self) {
        if !matches!(self.button.as_str(), "right" | "middle") {
            self.button = "right".into();
        }
        self.min_distance_px = self.min_distance_px.clamp(40, 200);
        let defaults = default_mouse_gestures();
        self.actions.retain(|k, _| defaults.contains_key(k));
        for (k, v) in defaults {
            self.actions.entry(k).or_insert(v);
        }
        for val in self.actions.values_mut() {
            if !matches!(
                val.as_str(),
                "" | "translate_selection"
                    | "lookup_selection"
                    | "toggle_hover_free"
                    | "toggle_mini"
                    | "ocr_translate"
                    | "ocr_silent"
            ) {
                val.clear();
            }
        }
    }
}

pub fn default_hotkeys() -> HashMap<String, String> {
    HashMap::from([
        ("toggle_mini".into(), "Ctrl+Alt+N".into()),
        ("translate_selection".into(), if cfg!(target_os = "macos") {
            "Ctrl+Alt+T"
        } else {
            "Ctrl"
        }.into()),
        ("lookup_selection".into(), "Ctrl+Alt+D".into()),
        ("ocr_translate".into(), "Ctrl+Shift+Z".into()),
        ("ocr_silent".into(), "Ctrl+Alt+Z".into()),
        ("toggle_hover_free".into(), "Ctrl+Alt+H".into()),
    ])
}

pub fn default_services() -> HashMap<String, ServiceConfig> {
    HashMap::from([
        (
            "bing_dict".into(),
            ServiceConfig {
                enabled: true,
                auto_translate: true,
                query_word: true,
                query_sentence: false,
                builtin: true,
                name: "Bing 词典".into(),
                ..Default::default()
            },
        ),
        (
            "youdao".into(),
            ServiceConfig {
                enabled: true,
                auto_translate: true,
                query_word: true,
                query_sentence: true,
                builtin: true,
                name: "有道词典".into(),
                ..Default::default()
            },
        ),
        (
            "google".into(),
            ServiceConfig {
                enabled: true,
                auto_translate: true,
                query_word: false,
                query_sentence: true,
                builtin: true,
                name: "Google 翻译".into(),
                ..Default::default()
            },
        ),
        (
            "bing".into(),
            ServiceConfig {
                enabled: true,
                auto_translate: false,
                query_word: false,
                query_sentence: true,
                builtin: true,
                name: "Bing 翻译".into(),
                ..Default::default()
            },
        ),
        (
            "freedict".into(),
            ServiceConfig {
                enabled: false,
                builtin: true,
                name: "Free Dictionary".into(),
                ..Default::default()
            },
        ),
        (
            "mymemory".into(),
            ServiceConfig {
                enabled: false,
                builtin: true,
                name: "MyMemory 翻译".into(),
                ..Default::default()
            },
        ),
        (
            "deepl".into(),
            ServiceConfig {
                enabled: false,
                builtin: true,
                name: "DeepL 翻译".into(),
                ..Default::default()
            },
        ),
        (
            "baidu".into(),
            ServiceConfig {
                enabled: false,
                builtin: true,
                name: "百度翻译".into(),
                endpoint: "https://fanyi-api.baidu.com/api/trans/vip/translate".into(),
                ..Default::default()
            },
        ),
        (
            "tencent".into(),
            ServiceConfig {
                enabled: false,
                builtin: true,
                name: "腾讯翻译君".into(),
                endpoint: "https://tmt.tencentcloudapi.com/".into(),
                ..Default::default()
            },
        ),
        (
            "caiyun".into(),
            ServiceConfig {
                enabled: false,
                builtin: true,
                name: "彩云小译".into(),
                endpoint: "https://api.interpreter.caiyunai.com/v1/translator".into(),
                ..Default::default()
            },
        ),
        (
            "claude".into(),
            ServiceConfig {
                enabled: false,
                builtin: true,
                name: "Claude (Anthropic)".into(),
                endpoint: "https://api.anthropic.com/v1/messages".into(),
                model: "claude-3-5-haiku-latest".into(),
                ..Default::default()
            },
        ),
    ])
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ScenarioRoute {
    /// `"auto"` (first matching enabled service) or explicit `service_id`.
    pub primary: String,
    /// `"auto"` (next matching enabled service), `"none"` (no fallback), or explicit `service_id`.
    pub fallback: String,
    /// Whether to race backup services concurrently when primary is slow.
    pub concurrent: bool,
    /// Ordered list of `service_id`s allowed to participate in concurrent racing.
    pub concurrent_services: Vec<String>,
}

impl Default for ScenarioRoute {
    fn default() -> Self {
        Self {
            primary: "auto".into(),
            fallback: "auto".into(),
            concurrent: false,
            concurrent_services: Vec::new(),
        }
    }
}

impl ScenarioRoute {
    fn normalize(&mut self, services: &HashMap<String, ServiceConfig>) {
        if self.primary != "auto" && !services.contains_key(&self.primary) {
            self.primary = "auto".into();
        }
        if self.fallback != "auto"
            && self.fallback != "none"
            && !services.contains_key(&self.fallback)
        {
            self.fallback = "auto".into();
        }
        let mut dedup = Vec::new();
        for id in &self.concurrent_services {
            if services.contains_key(id) && !dedup.contains(id) {
                dedup.push(id.clone());
            }
        }
        self.concurrent_services = dedup;
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RoutingConfig {
    /// 场景 1：悬停 / 划词查词（单词卡片）
    pub word: ScenarioRoute,
    /// 场景 2：划词 / 截图原地覆盖翻译（句子 / 段落）
    pub overlay: ScenarioRoute,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GameCapture {
    #[default]
    Dxgi,
    Wgc,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct GameConfig {
    pub enabled: bool,
    pub processes: String,
    pub capture: GameCapture,
    pub strict_ocr: bool,
    pub diagnostics: bool,
    pub fixed_region: bool,
    pub subtitle_band: bool,
}

impl Default for GameConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            processes: "AI.exe".into(),
            capture: GameCapture::Dxgi,
            strict_ocr: true,
            diagnostics: true,
            fixed_region: false,
            subtitle_band: false,
        }
    }
}

impl GameConfig {
    pub fn matches(&self, stem: &str) -> bool {
        let stem = stem.to_lowercase();
        self.enabled && !stem.is_empty()
            && self.processes.split([',', '，', ';', '；', '\n']).any(|name| {
                let name = name.trim().to_lowercase();
                name.strip_suffix(".exe").unwrap_or(&name) == stem
            })
    }
}

#[test]
fn game_upgrade_protects_existing_lists_and_preserves_explicit_choices() {
    let cfg: GameConfig = serde_json::from_str(r#"{"enabled":true,"processes":"AI.exe,","fixed_region":true}"#).unwrap();
    assert!(cfg.matches("ai") && cfg.strict_ocr && cfg.diagnostics);
    assert_eq!(cfg.capture, GameCapture::Dxgi);
    let manual: GameConfig = serde_json::from_str(r#"{"capture":"wgc","strict_ocr":false,"diagnostics":false}"#).unwrap();
    assert_eq!(manual.capture, GameCapture::Wgc);
    assert!(!manual.strict_ocr && !manual.diagnostics && !manual.enabled);
}

#[test]
fn game_mode_is_opt_in_and_matches_exact_executable_names() {
    let mut cfg: AppConfig = serde_json::from_str("{}").unwrap();
    assert!(!cfg.game.matches("ai"));
    cfg.game.enabled = true;
    assert!(cfg.game.matches("ai"));
    assert!(!cfg.game.matches("paint"));
    cfg.game.processes = " DEMO.EXE；Other，test, ".into();
    assert!(cfg.game.matches("demo"));
    assert!(cfg.game.matches("other"));
    assert!(!cfg.game.matches(""));
    assert!(!cfg.game.matches("dem"));
    let saved = serde_json::to_string(&cfg).unwrap();
    assert_eq!(serde_json::from_str::<AppConfig>(&saved).unwrap().game, cfg.game);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub game: GameConfig,
    pub theme: String, // "auto" | "dark" | "light"
    pub font_size: u32,
    pub auto_start: bool,
    pub auto_update: bool,
    pub enable_debug_log: bool,
    pub start_hidden: bool,
    pub enable_mouse_selection_popup: bool,
    #[serde(default)]
    pub selection_trigger_mode: String, // "hotkey" | "popup" | "both" | "none"
    pub enable_hover_lookup: bool,
    pub hover_auto_speak: bool,
    pub hover_service: String, // "auto" or any service_id in `services`
    pub stop_tts_on_hide: bool,
    #[serde(default)]
    pub tts_mode: String, // "auto" | "online" | "local" | "off"
    pub hover_lookup_modifier: String, // "ctrl" | "alt" | "shift" | "none"
    #[serde(default)]
    pub selection_hold_ms: u64,
    #[serde(default)]
    pub hover_hold_ms: u64,
    pub hover_lookup_delay_ms: u64,
    pub pop_auto_hide_ms: u64,
    pub hover_auto_hide_ms: u64,
    #[serde(default)]
    pub hover_hide_on_move: bool,
    #[serde(default)]
    pub hover_spell_suggest: bool,
    pub keep_hover_cache: bool,
    pub screencast_restore_token: String,
    pub mini_auto_hide: bool,
    #[serde(default)]
    pub mini_follow_cursor: bool,
    #[serde(default)]
    pub ocr_overlay_replace: bool,
    #[serde(default)]
    pub selection_overlay_replace: bool,
    pub hide_failed_services: bool,
    pub prioritize_ready_results: bool,
    #[serde(default)]
    pub auto_remove_line_breaks: bool,
    #[serde(default = "default_true")]
    pub auto_split_code_identifier: bool,
    #[serde(default)]
    pub auto_copy_translation: bool,
    #[serde(default = "default_true")]
    pub review_auto_speak: bool,
    #[serde(default)]
    pub app_blacklist: Vec<String>,
    pub proxy_mode: String, // "system" | "custom" | "none"
    pub proxy_url: String,
    pub hotkeys: HashMap<String, String>,
    pub service_order: Vec<String>,
    pub services: HashMap<String, ServiceConfig>,
    #[serde(default)]
    pub routing: RoutingConfig,
    pub window_geometry: HashMap<String, [i32; 4]>,
    #[serde(default)]
    pub ocr: OcrConfig,
    #[serde(default)]
    pub mouse_gestures: MouseGestureConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: "auto".into(),
            font_size: 14,
            auto_start: false,
            auto_update: false,
            enable_debug_log: false,
            start_hidden: false,
            enable_mouse_selection_popup: true,
            selection_trigger_mode: "both".into(),
            enable_hover_lookup: true,
            hover_auto_speak: true,
            hover_service: "auto".into(),
            stop_tts_on_hide: true,
            tts_mode: "auto".into(),
            hover_lookup_modifier: "ctrl".into(),
            selection_hold_ms: 0,
            hover_hold_ms: 0,
            hover_lookup_delay_ms: 350,
            pop_auto_hide_ms: 2000,
            hover_auto_hide_ms: 3500,
            hover_hide_on_move: false,
            hover_spell_suggest: false,
            keep_hover_cache: false,
            screencast_restore_token: String::new(),
            mini_auto_hide: true,
            mini_follow_cursor: false,
            ocr_overlay_replace: true,
            selection_overlay_replace: true,
            hide_failed_services: false,
            prioritize_ready_results: false,
            auto_remove_line_breaks: false,
            auto_split_code_identifier: true,
            auto_copy_translation: false,
            review_auto_speak: true,
            app_blacklist: Vec::new(),
            game: GameConfig::default(),
            proxy_mode: "system".into(),
            proxy_url: String::new(),
            hotkeys: default_hotkeys(),
            service_order: BUILTIN_SERVICES.iter().map(|s| s.to_string()).collect(),
            services: default_services(),
            routing: RoutingConfig::default(),
            window_geometry: HashMap::new(),
            ocr: OcrConfig::default(),
            mouse_gestures: MouseGestureConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        config_dir().join("config.json")
    }

    pub fn load() -> Self {
        Self::load_with_status().0
    }

    /// Load `config.json`, returning `(config, write_blocked)`.
    /// When reading fails (non-NotFound) or backup of a corrupt file fails, `write_blocked`
    /// is set so subsequent automatic saves (e.g. window geometry) never overwrite the original file.
    pub fn load_with_status() -> (Self, bool) {
        let path = Self::config_path();
        let (mut cfg, write_blocked, should_save_initial) = Self::load_from_path(&path);
        CONFIG_WRITE_BLOCKED.store(write_blocked, Ordering::SeqCst);
        if write_blocked {
            return (cfg, true);
        }
        let mut should_migrate_secrets = false;
        for (sid, svc) in cfg.services.iter_mut() {
            let raw = svc.api_key.clone();
            if crate::core::secrets::needs_migration(&raw) {
                should_migrate_secrets = true;
            }
            svc.api_key = crate::core::secrets::unprotect_secret_for(sid, &raw);
        }
        if should_save_initial || should_migrate_secrets {
            if let Err(e) = cfg.save() {
                crate::core::log::warn("config", &format!("首次保存或迁移失败：{e}"));
                #[cfg(target_os = "windows")]
                crate::platform::send_notification("HoverDict", "配置迁移失败，原文件已保留，请在设置中重试");
            }
        }
        (cfg, false)
    }

    fn load_from_path(path: &Path) -> (Self, bool, bool) {
        match fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str::<AppConfig>(&raw) {
                Ok(mut cfg) => {
                    cfg.normalize();
                    (cfg, false, false)
                }
                Err(e) => {
                    // Preserve corrupt config file before resetting to defaults so user API keys
                    // and custom services can still be recovered.
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let backup = path.with_extension(format!("json.corrupt.{ts}"));
                    match fs::copy(path, &backup) {
                        Ok(_) => {
                            crate::core::log::warn(
                                "config",
                                &format!(
                                    "corrupt config.json ({e}), backed up to {}",
                                    backup.display()
                                ),
                            );
                            (AppConfig::default(), false, true)
                        }
                        Err(copy_err) => {
                            crate::core::log::warn(
                                "config",
                                &format!(
                                    "corrupt config.json ({e}), backup failed ({copy_err}); enabling read-only protection"
                                ),
                            );
                            (AppConfig::default(), true, false)
                        }
                    }
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (AppConfig::default(), false, true),
            Err(e) => {
                crate::core::log::warn(
                    "config",
                    &format!("failed to read config.json ({e}); enabling read-only protection"),
                );
                (AppConfig::default(), true, false)
            }
        }
    }

    pub fn normalize(&mut self) {
        let defaults = default_services();
        for sid in BUILTIN_SERVICES {
            let entry = self
                .services
                .entry(sid.to_string())
                .or_insert_with(|| defaults[sid].clone());
            entry.builtin = true;
            if entry.name.is_empty() {
                entry.name = defaults[sid].name.clone();
            }
            if entry.endpoint.is_empty() && !defaults[sid].endpoint.is_empty() {
                entry.endpoint = defaults[sid].endpoint.clone();
            }
            if entry.model.is_empty() && !defaults[sid].model.is_empty() {
                entry.model = defaults[sid].model.clone();
            }
        }
        // Migrate any previously configured legacy OpenAI-compatible built-in preset
        // (enabled, has a non-empty api_key, or has a custom prompt/modified endpoint)
        // into a user-owned `custom_migrated_*` service so existing credentials and
        // local Ollama customizations are never lost; untouched presets are dropped.
        let mut migrated_ids: Vec<(String, String)> = Vec::new();
        for old_id in LEGACY_OPENAI_PRESETS {
            if let Some(mut svc) = self.services.remove(old_id) {
                let has_custom = !svc.prompt.trim().is_empty()
                    || (old_id == "ollama"
                        && (!svc.endpoint.trim().is_empty()
                            && svc.endpoint != "http://localhost:11434/v1/chat/completions"
                            || (!svc.model.trim().is_empty() && svc.model != "qwen2.5:7b")));
                if svc.enabled || !svc.api_key.trim().is_empty() || has_custom {
                    let mut new_id = format!("custom_migrated_{old_id}");
                    let mut suffix = 2u32;
                    while self.services.contains_key(&new_id) {
                        new_id = format!("custom_migrated_{old_id}_{suffix}");
                        suffix += 1;
                    }
                    svc.builtin = false;
                    if svc.name.is_empty() {
                        svc.name = old_id.to_string();
                    }
                    self.services.insert(new_id.clone(), svc);
                    migrated_ids.push((old_id.to_string(), new_id));
                }
            }
        }
        for (old_id, new_id) in migrated_ids {
            for slot in &mut self.service_order {
                if *slot == old_id {
                    *slot = new_id.clone();
                }
            }
            if self.hover_service == old_id {
                self.hover_service = new_id.clone();
            }
            if self.routing.word.primary == old_id {
                self.routing.word.primary = new_id.clone();
            }
            if self.routing.word.fallback == old_id {
                self.routing.word.fallback = new_id.clone();
            }
            if self.routing.overlay.primary == old_id {
                self.routing.overlay.primary = new_id.clone();
            }
            if self.routing.overlay.fallback == old_id {
                self.routing.overlay.fallback = new_id.clone();
            }
            for slot in &mut self.routing.overlay.concurrent_services {
                if *slot == old_id {
                    *slot = new_id.clone();
                }
            }
        }

        // Keep only built-in and custom_* services (allow empty endpoint while user is editing)
        self.services
            .retain(|k, _| BUILTIN_SERVICES.contains(&k.as_str()) || k.starts_with("custom_"));

        let valid_hk = default_hotkeys();
        self.hotkeys.retain(|k, _| valid_hk.contains_key(k));
        let existing_norms: std::collections::HashSet<String> = self
            .hotkeys
            .values()
            .filter(|s| !s.trim().is_empty())
            .map(|s| crate::platform::hotkeys::to_gnome_accel(s).to_lowercase())
            .collect();
        for (k, v) in valid_hk {
            self.hotkeys.entry(k).or_insert_with(|| {
                let norm = crate::platform::hotkeys::to_gnome_accel(&v).to_lowercase();
                if !v.is_empty() && existing_norms.contains(&norm) {
                    String::new()
                } else {
                    v
                }
            });
        }

        self.service_order.retain(|id| self.services.contains_key(id));
        for sid in BUILTIN_SERVICES {
            if !self.service_order.iter().any(|x| x == sid) {
                self.service_order.push(sid.to_string());
            }
        }
        let extra: Vec<String> = self
            .services
            .keys()
            .filter(|k| !self.service_order.contains(k))
            .cloned()
            .collect();
        self.service_order.extend(extra);
        self.font_size = self.font_size.clamp(12, 20);
        self.selection_hold_ms = self.selection_hold_ms.min(500);
        self.hover_hold_ms = self.hover_hold_ms.min(3000);
        if self.hover_lookup_delay_ms == 80 {
            self.hover_lookup_delay_ms = 350;
        }
        self.hover_lookup_delay_ms = self.hover_lookup_delay_ms.clamp(150, 3000);
        if !matches!(
            self.hover_lookup_modifier.as_str(),
            "ctrl" | "alt" | "shift" | "none"
        ) {
            self.hover_lookup_modifier = "ctrl".into();
        }
        self.pop_auto_hide_ms = self.pop_auto_hide_ms.clamp(500, 15000);
        self.hover_auto_hide_ms = self.hover_auto_hide_ms.clamp(800, 30000);
        if self.hover_service != "auto" && !self.services.contains_key(&self.hover_service) {
            self.hover_service = "auto".into();
        }
        // Migrate legacy `hover_service` into `routing.word.primary` when unset.
        if self.routing.word.primary == "auto" && self.hover_service != "auto" {
            self.routing.word.primary = self.hover_service.clone();
        }
        self.routing.word.normalize(&self.services);
        self.routing.overlay.normalize(&self.services);
        self.hover_service = self.routing.word.primary.clone();
        if !matches!(self.tts_mode.as_str(), "auto" | "online" | "local" | "off") {
            self.tts_mode = "auto".into();
        }
        if !matches!(self.proxy_mode.as_str(), "system" | "custom" | "none") {
            self.proxy_mode = "system".into();
        }
        self.proxy_url = self.proxy_url.trim().to_string();
        if !matches!(
            self.selection_trigger_mode.as_str(),
            "hotkey" | "popup" | "both" | "none"
        ) {
            self.selection_trigger_mode = if self.enable_mouse_selection_popup {
                "both".into()
            } else {
                "hotkey".into()
            };
        }
        self.enable_mouse_selection_popup = self.selection_popup_enabled();
        let mut bl: Vec<String> = Vec::new();
        for item in &self.app_blacklist {
            let norm = item.trim().to_lowercase();
            if !norm.is_empty() && !bl.contains(&norm) {
                bl.push(norm);
            }
        }
        self.app_blacklist = bl;
        self.ocr.normalize();
        self.mouse_gestures.normalize();
    }

    pub fn selection_popup_enabled(&self) -> bool {
        matches!(self.selection_trigger_mode.as_str(), "popup" | "both")
    }

    pub fn selection_hotkey_enabled(&self) -> bool {
        matches!(self.selection_trigger_mode.as_str(), "hotkey" | "both")
    }

    pub fn gesture_uses_selection(&self) -> bool {
        self.mouse_gestures.enabled
            && self
                .mouse_gestures
                .actions
                .values()
                .any(|a| matches!(a.as_str(), "translate_selection" | "lookup_selection"))
    }

    pub fn effective_hotkeys(&self) -> HashMap<String, String> {
        let mut hk = self.hotkeys.clone();
        if !self.selection_hotkey_enabled() {
            hk.remove("translate_selection");
        }
        hk
    }

    /// Returns true if `service_id` targets a local/private network endpoint.
    /// Determined strictly by the configured endpoint URL rather than service name.
    pub fn is_service_local(&self, service_id: &str) -> bool {
        if matches!(
            service_id,
            "bing_dict" | "youdao" | "google" | "bing" | "freedict" | "mymemory"
        ) {
            return false;
        }
        self.services
            .get(service_id)
            .map(|s| is_local_endpoint(&s.endpoint))
            .unwrap_or(false)
    }

    /// Returns true when at least one translation service is enabled and every enabled
    /// service points to a local/private endpoint (e.g. local Ollama / LAN LLM / local DeepLX).
    pub fn is_local_only_services(&self) -> bool {
        let mut any_enabled = false;
        for (id, svc) in &self.services {
            if svc.enabled {
                any_enabled = true;
                if !self.is_service_local(id) {
                    return false;
                }
            }
        }
        any_enabled
    }

    pub fn effective_tts_policy(&self) -> TtsPolicy {
        match self.tts_mode.as_str() {
            "off" => TtsPolicy::Off,
            "local" => TtsPolicy::LocalOnly,
            "online" => TtsPolicy::Online,
            _ => {
                if self.is_local_only_services() {
                    TtsPolicy::LocalOnly
                } else {
                    TtsPolicy::Online
                }
            }
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        if is_config_write_blocked() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "原配置文件读取失败，已开启只读保护防止覆盖原设置",
            ));
        }
        static CONFIG_SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = CONFIG_SAVE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let path = Self::config_path();
        let mut disk_cfg = self.clone();
        for (sid, svc) in disk_cfg.services.iter_mut() {
            svc.api_key = crate::core::secrets::protect_secret_for(sid, &svc.api_key)?;
        }
        let text = serde_json::to_string_pretty(&disk_cfg)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        atomic_write_bytes(&path, text.as_bytes(), true)
    }
}

/// Atomically write bytes to `path` via a unique sibling temp file and rename.
/// When `restricted_mode` is true on Unix, creates the temp file with `0o600` permissions
/// and calls `sync_all()` before renaming.
pub(crate) fn atomic_write_bytes(
    path: &std::path::Path,
    bytes: &[u8],
    restricted_mode: bool,
) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4().simple()));
    let write_res = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        let mut f = if restricted_mode {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)?
        } else {
            fs::File::create(&tmp)?
        };
        #[cfg(not(unix))]
        let mut f = {
            let _ = restricted_mode;
            fs::File::create(&tmp)?
        };
        f.write_all(bytes)?;
        if restricted_mode {
            let _ = f.sync_all();
        }
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_shortcuts_split_new_installs_but_preserve_saved_bindings() {
        let fresh = AppConfig::default();
        let expected = if cfg!(target_os = "macos") { "Ctrl+Alt+T" } else { "Ctrl" };
        assert_eq!(fresh.hotkeys["translate_selection"], expected);
        assert_eq!(fresh.hover_lookup_modifier, "ctrl");
        for key in ["Ctrl", "Super+T", ""] {
            let mut saved = fresh.clone();
            saved.hotkeys.insert("translate_selection".into(), key.into());
            saved.normalize();
            assert_eq!(saved.hotkeys["translate_selection"], key);
        }
    }

    #[test]
    fn test_selection_trigger_mode_migration_and_effective_hotkeys() {
        let mut legacy_on: AppConfig =
            serde_json::from_str(r#"{"enable_mouse_selection_popup": true}"#).unwrap();
        legacy_on.normalize();
        assert_eq!(legacy_on.selection_trigger_mode, "both");
        assert!(legacy_on.selection_popup_enabled());
        assert!(legacy_on.selection_hotkey_enabled());
        assert!(legacy_on.effective_hotkeys().contains_key("translate_selection"));

        let mut legacy_off: AppConfig =
            serde_json::from_str(r#"{"enable_mouse_selection_popup": false}"#).unwrap();
        legacy_off.normalize();
        assert_eq!(legacy_off.selection_trigger_mode, "hotkey");
        assert!(!legacy_off.selection_popup_enabled());
        assert!(legacy_off.selection_hotkey_enabled());
        assert!(legacy_off.effective_hotkeys().contains_key("translate_selection"));

        let mut popup_only = AppConfig {
            selection_trigger_mode: "popup".into(),
            ..Default::default()
        };
        popup_only.normalize();
        assert!(popup_only.enable_mouse_selection_popup);
        assert!(!popup_only.effective_hotkeys().contains_key("translate_selection"));

        let mut none_mode = AppConfig {
            selection_trigger_mode: "none".into(),
            ..Default::default()
        };
        none_mode.normalize();
        assert!(!none_mode.enable_mouse_selection_popup);
        assert!(!none_mode.effective_hotkeys().contains_key("translate_selection"));
    }

    #[test]
    fn test_ocr_config_defaults_and_normalization() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.ocr.overlay.engine, OCR_ENGINE_SYSTEM);
        assert_eq!(cfg.ocr.overlay.det_model, PPOCR_DET_TINY);
        assert_eq!(cfg.ocr.overlay.rec_model, PPOCR_REC_SMALL);
        assert_eq!(cfg.ocr.hover.rec_model, PPOCR_REC_TINY);

        assert_eq!(cfg.ocr.formula_overlay, "off");
        assert_eq!(cfg.ocr.formula_snip, "off");
        cfg.ocr.formula_overlay = "display_inline".into();
        cfg.ocr.formula_snip = "unknown".into();
        cfg.ocr.overlay.engine = "invalid".into();
        cfg.ocr.overlay.det_model = "bad_det".into();
        cfg.ocr.snip_text.rec_model = "bad_rec".into();
        cfg.ocr.cpu_threads = 99;
        cfg.ocr.download_mirror = "unknown".into();
        cfg.normalize();

        assert_eq!(cfg.ocr.overlay.engine, OCR_ENGINE_SYSTEM);
        assert_eq!(cfg.ocr.overlay.det_model, PPOCR_DET_TINY);
        assert_eq!(cfg.ocr.snip_text.rec_model, PPOCR_REC_SMALL);
        assert_eq!(cfg.ocr.formula_overlay, "display_inline");
        assert_eq!(cfg.ocr.formula_snip, "off");
        assert_eq!(cfg.ocr.cpu_threads, 16);
        assert_eq!(cfg.ocr.download_mirror, "hf_mirror");
    }

    #[test]
    fn test_local_only_services_and_tts_policy() {
        let mut cfg = AppConfig::default();
        assert!(!cfg.is_local_only_services());
        assert_eq!(cfg.effective_tts_policy(), TtsPolicy::Online);

        // Disable all services except a local custom Ollama endpoint
        for svc in cfg.services.values_mut() {
            svc.enabled = false;
        }
        cfg.services.insert(
            "custom_ollama".into(),
            ServiceConfig {
                enabled: true,
                builtin: false,
                name: "Ollama".into(),
                endpoint: "http://localhost:11434/v1/chat/completions".into(),
                model: "qwen2.5:7b".into(),
                ..Default::default()
            },
        );
        assert!(cfg.is_local_only_services());
        assert_eq!(cfg.effective_tts_policy(), TtsPolicy::LocalOnly);

        // Explicit online mode still overrides auto
        cfg.tts_mode = "online".into();
        assert_eq!(cfg.effective_tts_policy(), TtsPolicy::Online);
        cfg.tts_mode = "off".into();
        assert_eq!(cfg.effective_tts_policy(), TtsPolicy::Off);
        cfg.tts_mode = "auto".into();

        // Pointing custom Ollama to a remote host is NOT local
        cfg.services.get_mut("custom_ollama").unwrap().endpoint =
            "https://ollama.example.com/v1/chat/completions".into();
        assert!(!cfg.is_local_only_services());
        assert_eq!(cfg.effective_tts_policy(), TtsPolicy::Online);

        // Local custom LAN endpoint IS local
        cfg.services.get_mut("custom_ollama").unwrap().endpoint =
            "http://192.168.1.50:11434/v1/chat/completions".into();
        assert!(cfg.is_local_only_services());
        assert_eq!(cfg.effective_tts_policy(), TtsPolicy::LocalOnly);
    }

    #[test]
    fn test_legacy_openai_presets_migrated_only_when_configured() {
        let mut cfg = AppConfig::default();
        cfg.services.insert(
            "deepseek".into(),
            ServiceConfig {
                enabled: true,
                builtin: true,
                name: "DeepSeek".into(),
                endpoint: "https://api.deepseek.com/v1/chat/completions".into(),
                api_key: "sk-test-123".into(),
                model: "deepseek-chat".into(),
                ..Default::default()
            },
        );
        cfg.services.insert(
            "groq".into(),
            ServiceConfig {
                enabled: false,
                builtin: true,
                name: "Groq".into(),
                endpoint: "https://api.groq.com/openai/v1/chat/completions".into(),
                ..Default::default()
            },
        );
        cfg.routing.overlay.primary = "deepseek".into();
        cfg.normalize();

        assert!(!cfg.services.contains_key("deepseek"));
        assert!(!cfg.services.contains_key("groq"));
        let migrated = cfg
            .services
            .get("custom_migrated_deepseek")
            .expect("configured legacy preset should migrate");
        assert!(!migrated.builtin);
        assert_eq!(migrated.api_key, "sk-test-123");
        assert_eq!(cfg.routing.overlay.primary, "custom_migrated_deepseek");
    }

    #[test]
    fn test_load_from_path_sets_write_blocked_on_unreadable_path() {
        let dir = std::env::temp_dir().join(format!(
            "hoverdict_cfg_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();

        // Missing file -> not write-blocked, saves initial default (both overlays on)
        let missing = dir.join("missing.json");
        let (cfg_missing, blocked_missing, save_init) = AppConfig::load_from_path(&missing);
        assert!(!blocked_missing);
        assert!(save_init);
        assert!(cfg_missing.ocr_overlay_replace);
        assert!(cfg_missing.selection_overlay_replace);

        // Existing config with explicit false -> preserved
        let explicit_false = dir.join("explicit_false.json");
        fs::write(
            &explicit_false,
            r#"{"ocr_overlay_replace": false, "selection_overlay_replace": false}"#,
        )
        .unwrap();
        let (cfg_false, blocked_false, _) = AppConfig::load_from_path(&explicit_false);
        assert!(!blocked_false);
        assert!(!cfg_false.ocr_overlay_replace);
        assert!(!cfg_false.selection_overlay_replace);

        // Directory passed as config path -> read_to_string fails (non-NotFound) -> write_blocked = true
        let (_, blocked_dir, save_dir) = AppConfig::load_from_path(&dir);
        assert!(blocked_dir);
        assert!(!save_dir);

        // Corrupt JSON -> backed up & not write-blocked
        let corrupt = dir.join("config.json");
        fs::write(&corrupt, "{bad json").unwrap();
        let (_, blocked_corrupt, save_corrupt) = AppConfig::load_from_path(&corrupt);
        assert!(!blocked_corrupt);
        assert!(save_corrupt);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn toggle_hover_free_default_and_upgrade_conflict_guard() {
        let fresh = AppConfig::default();
        assert_eq!(fresh.hotkeys.get("toggle_hover_free").map(String::as_str), Some("Ctrl+Alt+H"));

        // Legacy config missing `toggle_hover_free` where user bound another action to Ctrl+Alt+H:
        // normalize() must leave `toggle_hover_free` empty instead of introducing a conflict.
        let mut legacy: AppConfig = serde_json::from_str(
            r#"{"hotkeys":{"toggle_mini":"Alt+Ctrl+h","translate_selection":"Ctrl","ocr_translate":"Ctrl+Shift+Z","ocr_silent":"Ctrl+Alt+Z"}}"#,
        )
        .unwrap();
        legacy.normalize();
        assert_eq!(legacy.hotkeys.get("toggle_hover_free").map(String::as_str), Some(""));
        assert!(crate::platform::hotkeys::check_hotkey_conflicts(&legacy.effective_hotkeys()).is_empty());

        // Legacy config without conflict gets the default Ctrl+Alt+H binding.
        let mut clean: AppConfig = serde_json::from_str(
            r#"{"hotkeys":{"toggle_mini":"Ctrl+Alt+N","translate_selection":"Ctrl","ocr_translate":"Ctrl+Shift+Z","ocr_silent":"Ctrl+Alt+Z"}}"#,
        )
        .unwrap();
        clean.normalize();
        assert_eq!(clean.hotkeys.get("toggle_hover_free").map(String::as_str), Some("Ctrl+Alt+H"));
        assert_eq!(clean.hotkeys.get("lookup_selection").map(String::as_str), Some("Ctrl+Alt+D"));
    }

    #[test]
    fn lookup_selection_default_and_upgrade_conflict_guard() {
        let fresh = AppConfig::default();
        assert_eq!(
            fresh.hotkeys.get("lookup_selection").map(String::as_str),
            Some("Ctrl+Alt+D")
        );

        let mut legacy: AppConfig = serde_json::from_str(
            r#"{"hotkeys":{"toggle_mini":"Ctrl+Alt+D","translate_selection":"Ctrl","ocr_translate":"Ctrl+Shift+Z","ocr_silent":"Ctrl+Alt+Z","toggle_hover_free":"Ctrl+Alt+H"}}"#,
        )
        .unwrap();
        legacy.normalize();
        assert_eq!(
            legacy.hotkeys.get("lookup_selection").map(String::as_str),
            Some("")
        );
        assert!(crate::platform::hotkeys::check_hotkey_conflicts(&legacy.effective_hotkeys()).is_empty());

        let mut gest = MouseGestureConfig::default();
        gest.actions.insert("R".into(), "lookup_selection".into());
        gest.normalize();
        assert_eq!(
            gest.actions.get("R").map(String::as_str),
            Some("lookup_selection")
        );
    }
}
