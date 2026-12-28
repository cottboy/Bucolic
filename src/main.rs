#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
extern crate gpui_kit as gpui;
mod ui;

use bucolic::{
    config::Settings,
    launcher::{Startup, startup},
};
use gpui::{prelude::*, *};

fn main() {
    let launch = startup(std::env::args_os().skip(1).map(|s| s.to_string_lossy().into_owned()).collect());
    if matches!(launch, Ok(Startup::Marked)) {
        return;
    }
    let (settings, mut error) = match Settings::load() {
        Ok(cfg) => (cfg, None),
        Err(e) => (Settings::default(), Some(format!("设置未能载入，{e:#}"))),
    };
    let start = match launch {
        Ok(Startup::Open(mut s)) => {
            s.options = settings.default_options.clone();
            Some(*s)
        }
        Err(e) => {
            error = Some(format!("{e:#}"));
            None
        }
        _ => None,
    };

    gpui::application().with_assets(gpui::assets::AllAssets).run(move |cx| {
        gpui::init(cx);
        gpui::component::set_locale("zh-CN");
        ui::style::set_theme(&settings, cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let space = cx.primary_display().map(|d| d.bounds().size).unwrap_or(size(px(1440.), px(900.)));
        let size = size(
            (space.width - px(72.)).clamp(px(940.), px(1320.)),
            (space.height - px(108.)).clamp(px(580.), px(840.)),
        );
        let bounds = Bounds::centered(None, size, cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(gpui::size(px(920.), px(560.))),
            titlebar: Some(TitlebarOptions { title: Some("Bucolic".into()), ..Default::default() }),
            app_id: Some("Bucolic".into()),
            ..Default::default()
        };
        gpui::open_window(options, cx, move |window, cx| {
            cx.activate(false);
            window.set_window_title("Bucolic");
            cx.new(|cx| ui::Shell::new(settings, error, start, window, cx))
        })
        .detach_and_log_err(cx);
    });
}
