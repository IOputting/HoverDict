//! Service icon & app window icon loader with thread-local caching and downscaling.
//! Built-in and custom icons are decoded once, capped at 48x48 RGBA (~9 KB each instead of 1 MB
//! for 512x512), and reused via cheap `Rc` clones across cards, streaming updates, and settings.

use std::cell::RefCell;
use std::collections::HashMap;

use base64::Engine;
use image::imageops::FilterType;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

static ICON_APP: &[u8] = include_bytes!("../ui/icons/app-icon.png");
static ICON_YOUDAO: &[u8] = include_bytes!("../ui/icons/Youdao.png");
static ICON_GOOGLE: &[u8] = include_bytes!("../ui/icons/google_web.png");
static ICON_BING: &[u8] = include_bytes!("../ui/icons/Bing.png");
static ICON_DEEPL: &[u8] = include_bytes!("../ui/icons/DeepL.png");
static ICON_DEEPSEEK: &[u8] = include_bytes!("../ui/icons/DeepSeek.png");
static ICON_GEMINI: &[u8] = include_bytes!("../ui/icons/Gemini.png");
static ICON_OPENAI: &[u8] = include_bytes!("../ui/icons/OpenAI.png");
static ICON_OLLAMA: &[u8] = include_bytes!("../ui/icons/Ollama.png");
static ICON_CUSTOM: &[u8] = include_bytes!("../ui/icons/CustomOpenAI.png");

const MAX_ICON_PX: u32 = 48;

thread_local! {
    static ICON_CACHE: RefCell<HashMap<(u64, usize), Image>> = RefCell::new(HashMap::new());
}

fn icon_cache_key(icon_ref: &str) -> (u64, usize) {
    let mut h: u64 = 14695981039346656037;
    for b in icon_ref.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(1099598103934665603u64 | 1);
    }
    (h, icon_ref.len())
}

fn decode_image_bytes(bytes: &[u8]) -> Option<Image> {
    let img = image::load_from_memory(bytes).ok()?;
    let resized = if img.width() > MAX_ICON_PX || img.height() > MAX_ICON_PX {
        img.resize(MAX_ICON_PX, MAX_ICON_PX, FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), w, h);
    Some(Image::from_rgba8(buf))
}

pub fn app_icon_rgba() -> Option<(Vec<u8>, u32, u32)> {
    static CACHED: std::sync::OnceLock<Option<(Vec<u8>, u32, u32)>> = std::sync::OnceLock::new();
    CACHED
        .get_or_init(|| decode_app_icon_sized(64))
        .clone()
}

pub fn app_icon_rgba_32() -> Option<(Vec<u8>, u32, u32)> {
    decode_app_icon_sized(32)
}

fn decode_app_icon_sized(max_px: u32) -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(ICON_APP).ok()?;
    let resized = if img.width() > max_px || img.height() > max_px {
        img.resize(max_px, max_px, FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some((rgba.into_raw(), w, h))
}

pub fn load_service_icon(icon_ref: &str) -> Image {
    let key = icon_cache_key(icon_ref);
    ICON_CACHE.with(|cell| {
        if let Some(cached) = cell.borrow().get(&key) {
            return cached.clone();
        }
        let decoded = decode_uncached(icon_ref);
        let mut map = cell.borrow_mut();
        if map.len() > 64 {
            map.clear();
        }
        map.insert(key, decoded.clone());
        decoded
    })
}

fn decode_uncached(icon_ref: &str) -> Image {
    if let Some(b64) = icon_ref
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .map(|(_, data)| data)
    {
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
            if let Some(img) = decode_image_bytes(&bytes) {
                return img;
            }
        }
    }

    let raw = if icon_ref.contains("app-icon") {
        ICON_APP
    } else if icon_ref.contains("Youdao") {
        ICON_YOUDAO
    } else if icon_ref.contains("google_web") {
        ICON_GOOGLE
    } else if icon_ref.contains("Bing") {
        ICON_BING
    } else if icon_ref.contains("DeepL") {
        ICON_DEEPL
    } else if icon_ref.contains("DeepSeek") {
        ICON_DEEPSEEK
    } else if icon_ref.contains("Gemini") {
        ICON_GEMINI
    } else if icon_ref.contains("Ollama") {
        ICON_OLLAMA
    } else if icon_ref.contains("OpenAI") && !icon_ref.contains("Custom") {
        ICON_OPENAI
    } else {
        ICON_CUSTOM
    };

    decode_image_bytes(raw).unwrap_or_default()
}
