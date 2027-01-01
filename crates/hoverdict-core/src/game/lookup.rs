use super::{diagnostics::Trace, Area, Target};
use crate::{
    core::{
        config::AppConfig,
        lang::{detect_language, resolve_target_language},
        text::is_single_word_query,
    },
    flows::game_overlay,
    platform::ocr::{ocr_rgb_text_with_route, ocr_word_at_crop_cancellable, HoverOcrHints},
    services::{select_hover_services, select_overlay_services},
    state::AppState,
};
use std::{sync::Arc, time::Duration};

enum Recognized {
    Text(String),
    Page(game_overlay::Page),
}

pub(super) enum Output {
    Text(String),
    Overlay(Vec<game_overlay::Block>),
}

#[derive(Clone, Copy)]
pub(super) struct Request {
    pub target: Target,
    pub area: Area,
    pub pointer: Option<(i32, i32)>,
    pub copy: bool,
}

impl Request {
    fn recognize(
        self,
        cfg: &AppConfig,
        captured: std::sync::mpsc::Sender<()>,
    ) -> Result<Recognized, String> {
        let trace = Trace::new(&cfg.game);
        if !cfg.game.enabled || !self.target.current() {
            return Err("游戏窗口已切换".into());
        }
        trace.record("capture.start");
        let image = self
            .target
            .capture(self.area, cfg.game.capture)
            .inspect_err(|_| trace.record("capture.failed"))?;
        if !self.target.current() || captured.send(()).is_err() {
            trace.record("capture.discard");
            return Err("游戏窗口已切换".into());
        }
        trace.record("capture.ok ocr.start");
        if let Some((x, y)) = self.pointer {
            // A fixed 600 px game crop otherwise always selects the 100% hit tolerance.
            let dpi =
                unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(self.target.hwnd as _) };
            let hints = HoverOcrHints {
                is_desktop: false,
                uia_words: Vec::new(),
                dpi_scale: (dpi as f32 / 96.0).clamp(1.0, 3.0),
                ocr_route: cfg.ocr.hover.clone(),
                ocr_cpu_threads: cfg.ocr.cpu_threads,
            };
            return ocr_word_at_crop_cancellable(
                &image,
                x - self.target.bounds.x - self.area.x,
                y - self.target.bounds.y - self.area.y,
                &hints,
                None,
            )
            .map(Recognized::Text)
            .ok_or_else(|| "鼠标下未识别到单词，请对准文字或用截图翻译".into());
        }
        if !self.copy && cfg.ocr_overlay_replace {
            return game_overlay::recognize(&image, cfg).map(Recognized::Page);
        }
        let route = if self.copy {
            &cfg.ocr.snip_text
        } else {
            &cfg.ocr.overlay
        };
        let text = ocr_rgb_text_with_route(&image, route, cfg.ocr.cpu_threads)?;
        if text.trim().is_empty() {
            Err("未识别到文字，请检查区域或使用窗口模式".into())
        } else {
            Ok(Recognized::Text(text))
        }
    }

    pub async fn run(
        self,
        state: Arc<AppState>,
        captured: std::sync::mpsc::Sender<()>,
    ) -> Result<Output, String> {
        // Dropping a blocking JoinHandle cannot stop a driver call. Bound the number
        // of outstanding GPU readbacks even across rapid cancellation and re-entry.
        static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let permit = SLOT.acquire().await.map_err(|_| "捕获不可用")?;
        let cfg = state.config_snapshot();
        let trace = Trace::new(&cfg.game);
        let snapshot = cfg.clone();
        let text = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            self.recognize(&snapshot, captured)
        })
        .await
        .map_err(|_| "游戏识别线程异常")?
        .inspect_err(|_| trace.record("recognition.failed"))?;
        trace.record("ocr.ok");
        let text = match text {
            Recognized::Page(page) => {
                trace.record("translation.start");
                return page
                    .translate(&state, &cfg, || {
                        self.target.current() && state.config_snapshot().game == cfg.game
                    })
                    .await
                    .map(Output::Overlay);
            }
            Recognized::Text(text) => text,
        };
        if self.copy {
            // The foreground worker checks ownership again before clipboard writes.
            return Ok(Output::Text(text));
        }
        if text.chars().count() > crate::state::MAX_SELECTION_CHARS {
            return Err("文字过多，请缩小游戏识别区域".into());
        }
        let hover = self.pointer.is_some();
        let word = is_single_word_query(&text);
        let candidates = if hover {
            select_hover_services(&cfg, word)?
        } else {
            select_overlay_services(&cfg, word)
        };
        if candidates.is_empty() {
            return Err("请在翻译服务中启用可用的翻译引擎".into());
        }
        let lang = resolve_target_language(detect_language(&text), "auto");
        trace.record("translation.start");
        for service in candidates {
            if !self.target.current() || state.config_snapshot().game != cfg.game {
                return Err("游戏窗口已切换".into());
            }
            let task =
                state
                    .engine
                    .translate_one(0, &service, &cfg, &text, "auto", &lang, false, |_| {});
            let Ok(result) = tokio::time::timeout(Duration::from_secs(6), task).await else {
                continue;
            };
            if result.error.is_some() {
                continue;
            }
            let mut translated = result.translated_text;
            if translated.trim().is_empty() {
                translated = result
                    .parts
                    .iter()
                    .flat_map(|part| part.means.iter())
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("；");
            }
            if !translated.trim().is_empty() {
                return Ok(Output::Text(if hover {
                    format!("{text}  ·  {translated}")
                } else {
                    translated
                }));
            }
        }
        Err("翻译失败，请检查网络和已启用的翻译服务".into())
    }
}
