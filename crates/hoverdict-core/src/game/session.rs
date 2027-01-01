use super::{
    diagnostics::Trace,
    foreground, guard,
    hud::Hud,
    lookup::{Output, Request},
    Area, GameCapture, GameConfig, Target,
};
use crate::{
    platform::{clipboard::write_clipboard, cursor::query_pointer_fast, hotkeys::InputAction},
    runtime,
    ui_host::{AppContext, WindowId},
};
use std::{
    sync::{
        atomic::{AtomicIsize, Ordering},
        mpsc, Arc, OnceLock,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::RECT,
    UI::WindowsAndMessaging::{GetWindowRect, WM_LBUTTONDOWN, WM_LBUTTONUP},
};

type Point = (i32, i32);
static OWNER: AtomicIsize = AtomicIsize::new(0);
static SELECTING: AtomicIsize = AtomicIsize::new(0);
static DRAGGING: AtomicIsize = AtomicIsize::new(0);
static EVENTS: OnceLock<mpsc::Sender<Event>> = OnceLock::new();

enum Action {
    Hover,
    Ocr(bool),
    Cancel,
    CancelHover,
    Down(Point),
    Up(Point),
}

enum Event {
    Config,
    Input(isize, Action),
}

pub fn start(ctx: &Arc<AppContext>) {
    guard::init(&ctx.state);
    if ctx.state.config_snapshot().game.enabled {
        EVENTS.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            let ctx = ctx.clone();
            if let Err(err) = std::thread::Builder::new()
                .name("game-hud".into())
                .spawn(move || monitor(ctx, rx))
            {
                crate::core::log::error("game", &err.to_string());
            }
            tx
        });
    }
    if let Some(tx) = EVENTS.get() {
        let _ = tx.send(Event::Config);
    }
}

pub(crate) fn active() -> bool {
    let hwnd = OWNER.load(Ordering::Acquire);
    hwnd != 0 && foreground().0 == hwnd
}

fn send(hwnd: isize, action: Action) -> bool {
    EVENTS
        .get()
        .is_some_and(|tx| tx.send(Event::Input(hwnd, action)).is_ok())
}

// Hook thread: never query process names, wait on OCR or perform any rendering.
pub(crate) fn handle_mouse(msg: u32, point: Point) -> bool {
    let hwnd = SELECTING.load(Ordering::Acquire);
    if hwnd == 0 {
        return false;
    }
    match msg {
        WM_LBUTTONDOWN => {
            // Don't intercept a click on another window or an adjacent monitor.
            let mut rect: RECT = unsafe { std::mem::zeroed() };
            if unsafe { GetWindowRect(hwnd as _, &mut rect) } == 0
                || !(rect.left..rect.right).contains(&point.0)
                || !(rect.top..rect.bottom).contains(&point.1)
            {
                return false;
            }
            if send(hwnd, Action::Down(point)) {
                DRAGGING.store(hwnd, Ordering::Release);
                return true;
            }
            false
        }
        WM_LBUTTONUP if DRAGGING.swap(0, Ordering::AcqRel) == hwnd => send(hwnd, Action::Up(point)),
        _ => false,
    }
}

pub fn handle_input(ctx: &Arc<AppContext>, input: &InputAction) -> bool {
    if EVENTS.get().is_none() {
        return false;
    }
    let action = match input {
        InputAction::HoverTrigger => "hover",
        InputAction::Dismiss => "cancel",
        InputAction::CancelHover => "cancel_hover",
        InputAction::SelectionHotkeyTap => "selection_tap",
        InputAction::SelectionGesture { .. }
        | InputAction::SelectionSpan(_)
        | InputAction::ExternalGestureAnchor(_)
        | InputAction::MouseGesture { .. } => "translate_selection",
        _ => return false,
    };
    route(ctx, action)
}

// Also used by IPC / tray entry points. Check at dispatch time so even the
// first shortcut after Alt+Tab cannot fall through during the monitor interval.
pub(crate) fn route(ctx: &Arc<AppContext>, action: &str) -> bool {
    if EVENTS.get().is_none() {
        return false;
    }
    let cfg = ctx.state.config_snapshot();
    if !cfg.game.enabled {
        return false;
    }
    let (hwnd, _) = foreground();
    if hwnd == 0
        || (!active() && !crate::platform::active_app_name().is_some_and(|s| cfg.game.matches(&s)))
    {
        return false;
    }
    let trace = Trace::new(&cfg.game);
    let event = match action {
        "selection_tap" => {
            if !tap_lookup(&cfg) || crate::platform::is_app_blacklisted(&cfg.app_blacklist) {
                return true;
            }
            trace.record("hover.tap");
            Action::Hover
        }
        "ocr_translate" | "ocr_refresh_last" => Action::Ocr(false),
        "ocr_silent" => Action::Ocr(true),
        "hover" if !crate::platform::is_app_blacklisted(&cfg.app_blacklist) => Action::Hover,
        "cancel" => Action::Cancel,
        "cancel_hover" => Action::CancelHover,
        "hover" | "translate_selection" | "lookup_selection" | "toggle_hover_free" => return true,
        _ => return false,
    };
    trace.record(match event {
        Action::Hover => "hover.request",
        Action::Ocr(true) => "ocr.copy.request",
        Action::Ocr(false) => "ocr.translate.request",
        _ => "cancel",
    });
    if !send(hwnd, event) {
        trace.record("dispatch.failed");
    }
    true
}

// The keyboard state machine emits a tap only if the hold timer did not fire.
// Reuse it when the same modifier is assigned to selection and hover.
fn tap_lookup(cfg: &crate::core::config::AppConfig) -> bool {
    cfg.enable_hover_lookup
        && cfg.selection_hotkey_enabled()
        && cfg
            .hotkeys
            .get("translate_selection")
            .and_then(|s| crate::platform::hotkeys::pure_modifier_hotkey(s))
            == Some(cfg.hover_lookup_modifier.as_str())
}

#[test]
fn only_a_shared_modifier_becomes_a_game_lookup() {
    let mut cfg = crate::core::config::AppConfig {
        enable_hover_lookup: true,
        hover_lookup_modifier: "ctrl".into(),
        selection_trigger_mode: "hotkey".into(),
        ..Default::default()
    };
    cfg.hotkeys
        .insert("translate_selection".into(), "Ctrl".into());
    assert!(tap_lookup(&cfg));
    cfg.enable_hover_lookup = false;
    assert!(!tap_lookup(&cfg));
    cfg.enable_hover_lookup = true;
    cfg.hover_lookup_modifier = "alt".into();
    assert!(!tap_lookup(&cfg));
}

fn monitor(ctx: Arc<AppContext>, rx: mpsc::Receiver<Event>) {
    let mut session: Option<Session> = None;
    let mut previous: Option<((isize, u32), GameConfig)> = None;
    let mut pending = None;
    loop {
        let cfg = ctx.state.config_snapshot();
        if !cfg.game.enabled {
            session = None;
            previous = None;
            pending = None;
            if rx.recv().is_err() {
                return;
            }
            continue;
        }
        let id = foreground();
        if previous
            .as_ref()
            .is_none_or(|(last, game)| *last != id || *game != cfg.game)
            || (pending.is_some() && session.is_none())
            || session.as_ref().is_some_and(|s| !s.target.current())
        {
            session = None;
            previous = Some((id, cfg.game.clone()));
            if let Some(target) = Target::detect(&cfg.game) {
                session = Session::new(&ctx, target, &cfg.game);
            }
        }
        let interval = match &mut session {
            Some(s) => {
                if let Some((hwnd, action)) = pending.take() {
                    if hwnd == s.target.hwnd {
                        s.input(&ctx, &cfg.game, action);
                    }
                }
                s.tick();
                if s.selecting.is_some() {
                    16
                } else if s.until.is_some() {
                    50
                } else {
                    125
                }
            }
            None => {
                if pending.is_some() {
                    Trace::new(&cfg.game).record("dispatch.no_target");
                }
                pending = None;
                125
            }
        };
        match rx.recv_timeout(Duration::from_millis(interval)) {
            Ok(Event::Config) => previous = None,
            Ok(Event::Input(hwnd, action)) => pending = Some((hwnd, action)),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

struct Job {
    request: Request,
    captured: mpsc::Receiver<()>,
    task: tokio::task::JoinHandle<Result<Output, String>>,
}

struct Selection {
    copy: bool,
    start: Option<Point>,
    preview: Option<Area>,
}

#[derive(Default)]
struct FixedRegion {
    area: Option<Area>,
    last: Option<Instant>,
}

impl FixedRegion {
    fn next(&mut self, game: &GameConfig, bounds: Area, now: Instant) -> Option<Area> {
        if game.subtitle_band {
            return Some(Area {
                x: bounds.w / 10,
                y: bounds.h * 2 / 3,
                w: bounds.w * 8 / 10,
                h: bounds.h / 3,
            });
        }
        if !game.fixed_region {
            return None;
        }
        if self
            .last
            .replace(now)
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(1))
        {
            self.last = None;
            return None;
        }
        self.area
    }
}

struct Session {
    trace: Trace,
    target: Target,
    hud: Hud,
    fixed: FixedRegion,
    selecting: Option<Selection>,
    job: Option<Job>,
    until: Option<Instant>,
}

impl Session {
    fn new(ctx: &AppContext, target: Target, game: &GameConfig) -> Option<Self> {
        let trace = Trace::new(game);
        let Some(mut hud) = Hud::new(target.hwnd, trace) else {
            trace.record("hud.failed");
            return None;
        };
        trace.record("session.enter");
        let cfg = ctx.state.config_snapshot();
        hud.set_theme(crate::ui_host::resolve_dark(&cfg), cfg.font_size);
        OWNER.store(target.hwnd, Ordering::Release);
        ctx.state.hover.seq.fetch_add(1, Ordering::SeqCst);
        let gesture = ctx.state.selection.begin_gesture();
        ctx.state.selection.bind_window(gesture, None);
        for id in [WindowId::Pop, WindowId::Hover] {
            if ctx.ui.is_window_visible(id) {
                ctx.ui.hide_window(id);
            }
        }
        hud.caption(
            target.bounds,
            None,
            match game.capture {
                GameCapture::Dxgi => "游戏模式已接管  ·  DXGI",
                GameCapture::Wgc => "游戏模式已接管  ·  WGC",
            },
        );
        Some(Self {
            trace,
            target,
            hud,
            fixed: FixedRegion::default(),
            selecting: None,
            job: None,
            until: Some(Instant::now() + Duration::from_secs(4)),
        })
    }

    fn clear(&mut self) {
        SELECTING.store(0, Ordering::Release);
        DRAGGING.store(0, Ordering::Release);
        self.selecting = None;
        self.until = None;
        if let Some(job) = self.job.take() {
            self.trace.record("job.cancel");
            job.task.abort();
        }
        self.hud.hide();
    }

    fn input(&mut self, ctx: &AppContext, game: &GameConfig, action: Action) {
        let b = self.target.bounds;
        match action {
            Action::Cancel => {
                self.fixed = FixedRegion::default();
                self.clear();
            }
            Action::CancelHover => {
                if self
                    .job
                    .as_ref()
                    .is_some_and(|j| j.request.pointer.is_some())
                {
                    self.clear();
                }
            }
            Action::Hover => {
                if self.selecting.is_some()
                    || self
                        .job
                        .as_ref()
                        .is_some_and(|j| j.request.pointer.is_none())
                {
                    return;
                }
                let Some((x, y)) = query_pointer_fast() else {
                    self.trace.record("hover.no_cursor");
                    self.feedback("无法定位鼠标，请用截图翻译");
                    return;
                };
                if !(b.x..b.x + b.w).contains(&x) || !(b.y..b.y + b.h).contains(&y) {
                    self.trace.record("hover.outside_game");
                    self.feedback("请将鼠标移到游戏文字上再取词");
                    return;
                }
                if let Some(area) = b.region((x - 300, y - 70), (x + 300, y + 70)) {
                    self.launch(ctx, area, Some((x, y)), false);
                }
            }
            Action::Ocr(copy) => {
                if let Some(area) = self.fixed.next(game, b, Instant::now()) {
                    self.launch(ctx, area, None, copy);
                } else {
                    self.clear();
                    self.trace.record("selection.start");
                    self.selecting = Some(Selection {
                        copy,
                        start: None,
                        preview: None,
                    });
                    self.until = Some(Instant::now() + Duration::from_secs(20));
                    let prompt = if game.fixed_region {
                        "拖动框选  ·  Esc 清除选区"
                    } else {
                        "拖动框选  ·  Esc 取消"
                    };
                    self.hud.caption(b, None, prompt);
                    if !self.hud.ready() {
                        // Never start intercepting clicks for an invisible prompt.
                        self.trace.record("selection.no_prompt");
                        self.clear();
                        return;
                    }
                    SELECTING.store(self.target.hwnd, Ordering::Release);
                }
            }
            Action::Down(p) => {
                if let Some(sel) = &mut self.selecting {
                    sel.start = Some(p);
                }
            }
            Action::Up(p) => {
                let Some(sel) = self.selecting.take() else {
                    return;
                };
                if let Some(area) = sel.start.and_then(|start| b.region(start, p)) {
                    self.trace.record("selection.complete");
                    self.fixed.area = Some(area);
                    self.fixed.last = None;
                    self.launch(ctx, area, None, sel.copy);
                } else {
                    self.clear();
                }
            }
        }
    }

    fn feedback(&mut self, message: &str) {
        self.clear();
        self.hud.caption(self.target.bounds, None, message);
        self.until = Some(Instant::now() + Duration::from_secs(4));
    }

    fn launch(&mut self, ctx: &AppContext, area: Area, pointer: Option<Point>, copy: bool) {
        self.clear();
        let request = Request {
            target: self.target,
            area,
            pointer,
            copy,
        };
        let (tx, captured) = mpsc::channel();
        let task = runtime::spawn(request.run(ctx.state.clone(), tx));
        self.job = Some(Job {
            request,
            task,
            captured,
        });
        self.until = Some(Instant::now() + Duration::from_secs(25));
    }

    fn tick(&mut self) {
        self.hud.pump();
        if self
            .until
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            if self.job.is_some() {
                self.trace.record("job.timeout");
            }
            self.clear();
            return;
        }
        // Only show progress after copying the frame, so DXGI cannot read our own text.
        if let Some(job) = &self.job {
            if job.captured.try_recv().is_ok() && !job.task.is_finished() {
                self.hud
                    .caption(self.target.bounds, job.request.pointer, "正在识别…");
            }
        }
        if let Some(sel) = &mut self.selecting {
            if let (Some(start), Some(end)) = (sel.start, query_pointer_fast()) {
                let area = self.target.bounds.region(start, end);
                if area != sel.preview {
                    sel.preview = area;
                    if let Some(a) = area {
                        self.hud.selection(self.target.bounds, a);
                    } else {
                        self.hud.hide();
                    }
                }
            }
        }
        if self.job.as_ref().is_some_and(|j| j.task.is_finished()) {
            let Some(job) = self.job.take() else { return };
            let result = runtime::block_on(job.task).unwrap_or_else(|_| Err("识别任务异常".into()));
            if !self.target.current() {
                return;
            }
            self.trace.record(if result.is_ok() {
                "result.ok"
            } else {
                "result.failed"
            });
            let message = match result {
                Ok(Output::Overlay(blocks)) => {
                    self.hud
                        .overlay(self.target.bounds, job.request.area, blocks);
                    self.trace.record(if self.hud.ready() {
                        "overlay.present"
                    } else {
                        "overlay.hidden"
                    });
                    self.until = Some(Instant::now() + Duration::from_secs(12));
                    return;
                }
                Ok(Output::Text(text)) if job.request.copy => {
                    String::from(if write_clipboard(&text) {
                        "已复制识别文字"
                    } else {
                        "写入剪贴板失败"
                    })
                }
                Ok(Output::Text(text)) | Err(text) => text,
            };
            self.hud
                .caption(self.target.bounds, job.request.pointer, &message);
            self.until = Some(Instant::now() + Duration::from_secs(6));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        OWNER.store(0, Ordering::Release);
        self.clear();
        self.trace.record("session.exit");
    }
}

#[test]
fn fixed_region_is_session_local_and_can_be_reselected() {
    let bounds = Area {
        x: 100,
        y: 0,
        w: 1920,
        h: 1080,
    };
    let mut cfg = GameConfig::default();
    let now = Instant::now();
    let mut fixed = FixedRegion::default();
    assert_eq!(fixed.next(&cfg, bounds, now), None);
    fixed.area = bounds.region((300, 700), (1300, 990));
    assert_eq!(fixed.next(&cfg, bounds, now + Duration::from_secs(2)), None);
    cfg.fixed_region = true;
    assert_eq!(
        fixed.next(&cfg, bounds, now + Duration::from_secs(2)),
        fixed.area
    );
    assert_eq!(
        fixed.next(&cfg, bounds, now + Duration::from_millis(2500)),
        None
    );
    cfg.fixed_region = false;
    assert_eq!(fixed.next(&cfg, bounds, now), None);
    cfg.subtitle_band = true;
    assert_eq!(
        fixed.next(&cfg, bounds, now),
        Some(Area {
            x: 192,
            y: 720,
            w: 1536,
            h: 360
        })
    );
}
