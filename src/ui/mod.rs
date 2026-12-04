//! GPUI front-end. GPUI only re-renders when state changes (`cx.notify()`), and
//! nothing here animates or polls, so the window costs ~0% CPU while idle.

mod main_view;
mod text_input;

use crate::config::Config;
use crate::mount::MountManager;
use gpui::{
    App, Application, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, actions,
    prelude::*, px, size,
};
use std::time::Duration;

actions!(app, [FocusNext, FocusPrev, Quit]);

pub mod theme {
    use gpui::{Hsla, Rgba, rgb, rgba};

    pub fn bg() -> Rgba {
        rgb(0x16181d)
    }
    pub fn sidebar() -> Rgba {
        rgb(0x1c1f26)
    }
    pub fn panel() -> Rgba {
        rgb(0x22262e)
    }
    pub fn input_bg() -> Rgba {
        rgb(0x15171c)
    }
    pub fn border() -> Rgba {
        rgb(0x323743)
    }
    pub fn hover() -> Rgba {
        rgb(0x2a2f3a)
    }
    pub fn selected() -> Rgba {
        rgb(0x2d3545)
    }
    pub fn text() -> Rgba {
        rgb(0xe6e8ee)
    }
    pub fn text_muted() -> Rgba {
        rgb(0x9aa1b1)
    }
    pub fn text_dim() -> Hsla {
        gpui::hsla(220. / 360., 0.1, 0.55, 0.6)
    }
    pub fn accent() -> Rgba {
        rgb(0x4f8cff)
    }
    pub fn accent_hover() -> Rgba {
        rgb(0x6a9dff)
    }
    pub fn selection() -> Rgba {
        rgba(0x4f8cff55)
    }
    pub fn success() -> Rgba {
        rgb(0x3fb871)
    }
    pub fn warning() -> Rgba {
        rgb(0xe0a63a)
    }
    pub fn danger() -> Rgba {
        rgb(0xe5534b)
    }
    pub fn idle() -> Rgba {
        rgb(0x5c6370)
    }
}

pub fn run() {
    let config = Config::load();
    let ttl = Duration::from_secs(config.cache_ttl_secs.clamp(1, 300));
    let (manager, events) = MountManager::new(ttl);

    Application::new().run(move |cx: &mut App| {
        cx.bind_keys(text_input::key_bindings());
        cx.bind_keys([
            KeyBinding::new("tab", FocusNext, None),
            KeyBinding::new("shift-tab", FocusPrev, None),
            KeyBinding::new("alt-f4", Quit, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());

        // Unmount cleanly when the app exits.
        let m = manager.clone();
        cx.on_app_quit(move |_| {
            m.unmount_all();
            async {}
        })
        .detach();
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(960.), px(640.)), cx);
        let manager = manager.clone();
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("DiskMount SFTP".into()),
                        ..Default::default()
                    }),
                    window_min_size: Some(size(px(760.), px(520.))),
                    app_id: Some("DiskMountSFTP".into()),
                    ..Default::default()
                },
                move |window, cx| {
                    cx.new(|cx| main_view::MainView::new(config, manager, events, window, cx))
                },
            )
            .expect("failed to open window");
        let _ = window.update(cx, |_, _, cx| cx.activate(true));
    });
}
