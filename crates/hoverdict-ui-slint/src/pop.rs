//! Controller for the 36x36 selection "译" popup bubble (`PopWindow`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hoverdict_core::controller;
use hoverdict_core::ui_host::{AppContext, WindowId};

use crate::PopWindow;

pub struct PopController {
    timer_gen: Arc<AtomicU64>,
}

impl PopController {
    pub fn attach(win: &PopWindow, ctx: Arc<AppContext>) -> Self {
        let timer_gen = Arc::new(AtomicU64::new(0));

        {
            let ctx_c = Arc::clone(&ctx);
            win.on_internal_click(move || {
                controller::mark_internal_click(&ctx_c, "pop");
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            let tg = Arc::clone(&timer_gen);
            win.on_pop_clicked(move || {
                tg.fetch_add(1, Ordering::SeqCst);
                let ctx_run = Arc::clone(&ctx_c);
                hoverdict_core::runtime::spawn(async move {
                    controller::pop_button_clicked(&ctx_run).await;
                });
            });
        }
        {
            let tg = Arc::clone(&timer_gen);
            win.on_pointer_entered(move || {
                tg.fetch_add(1, Ordering::SeqCst);
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            let tg = Arc::clone(&timer_gen);
            win.on_pointer_left(move || {
                let ms = ctx_c
                    .state
                    .config_snapshot()
                    .pop_auto_hide_ms
                    .clamp(500, 15_000)
                    .min(1200);
                schedule_hide(Arc::clone(&ctx_c), Arc::clone(&tg), ms);
            });
        }

        Self { timer_gen }
    }

    pub fn on_pop_show(&self, ctx: &Arc<AppContext>) {
        let ms = ctx
            .state
            .config_snapshot()
            .pop_auto_hide_ms
            .clamp(500, 15_000);
        schedule_hide(Arc::clone(ctx), Arc::clone(&self.timer_gen), ms);
    }
}

fn schedule_hide(ctx: Arc<AppContext>, timer_gen: Arc<AtomicU64>, ms: u64) {
    let gen = timer_gen.fetch_add(1, Ordering::SeqCst) + 1;
    hoverdict_core::runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        if timer_gen.load(Ordering::SeqCst) == gen {
            controller::hide_window(&ctx, WindowId::Pop);
        }
    });
}
