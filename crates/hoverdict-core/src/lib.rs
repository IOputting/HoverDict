pub mod controller;
pub mod core;
pub mod flows;
#[cfg(target_os = "windows")]
pub mod game;
pub mod geometry;
pub mod platform;
pub mod runtime;
pub mod services;
pub mod state;
pub mod ui_host;

#[cfg(test)]
mod tests {
    use crate::core::lang::{detect_language, resolve_target_language};
    use crate::platform::hotkeys::check_hotkey_conflicts;
    use std::collections::HashMap;

    #[test]
    fn test_lang_detect_and_target() {
        assert_eq!(detect_language("Hello world"), "en");
        assert_eq!(detect_language("你好世界"), "zh-CN");
        assert_eq!(detect_language("こんにちは"), "ja");
        assert_eq!(resolve_target_language("en", "auto"), "zh-CN");
        assert_eq!(resolve_target_language("zh-CN", "auto"), "en");
        assert_eq!(resolve_target_language(detect_language("bonjour"), "en"), "en");
        assert_eq!(resolve_target_language("zh-CN", "zh-CN"), "zh-CN");
        assert_eq!(resolve_target_language("ja", "auto"), "zh-CN");
        assert_eq!(resolve_target_language("en", "en"), "en");
    }

    #[test]
    fn test_hotkey_accel_and_conflict() {
        assert_eq!(
            crate::platform::hotkeys::to_gnome_accel("Ctrl+Alt+Shift+S"),
            "<Control><Alt><Shift>s"
        );
        let mut hk = HashMap::new();
        hk.insert("toggle_mini".into(), "Ctrl+Alt+T".into());
        hk.insert("ocr_translate".into(), "Ctrl+Alt+T".into());
        let conflicts = check_hotkey_conflicts(&hk);
        assert!(conflicts.iter().any(|c| c.contains("重复")));
        assert_eq!(
            crate::platform::hotkeys::pure_modifier_hotkey("Ctrl"),
            Some("ctrl")
        );
        assert_eq!(
            crate::platform::hotkeys::pure_modifier_hotkey("Alt"),
            Some("alt")
        );
        assert_eq!(crate::platform::hotkeys::pure_modifier_hotkey("Ctrl+D"), None);
    }

    #[test]
    fn test_ocr_clean() {
        assert_eq!(crate::platform::ocr::clean_ocr_text("你 好 世 界"), "你好世界");
    }
}
