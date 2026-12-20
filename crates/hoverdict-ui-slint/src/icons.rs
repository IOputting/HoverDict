//! Service icon & app window icon loader.
//! Embeds all built-in PNGs (including `app-icon.png` used by Free Dictionary & MyMemory)
//! and decodes `data:` URLs (PNG/JPEG/ICO/WebP) with fallback to `CustomOpenAI.png`.

use base64::Engine;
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

fn decode_image_bytes(bytes: &[u8]) -> Option<Image> {
    let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = rgba.dimensions();
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), w, h);
    Some(Image::from_rgba8(buf))
}

pub fn app_icon_rgba() -> Option<(Vec<u8>, u32, u32)> {
    let rgba = image::load_from_memory(ICON_APP).ok()?.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some((rgba.into_raw(), w, h))
}

pub fn load_service_icon(icon_ref: &str) -> Image {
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
