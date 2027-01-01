#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
extern crate gpui_kit as gpui;
mod ui;

use bucolic::{config::Settings, i18n, launcher::startup, tr};
use gpui::{prelude::*, *};

fn main() {
    bucolic::files::run_code_reader();
    let args: Vec<_> = std::env::args_os().skip(1).map(|s| s.to_string_lossy().into_owned()).collect();
    let (settings, load_error) = match Settings::load() {
        Ok(cfg) => (cfg, None),
        Err(e) => (Settings::default(), Some(e)),
    };
    // 读取设置之后，所有提示都按设置里的语言显示。
    i18n::set_language(settings.language.resolve());
    let mut error = load_error.map(|e| tr!("main.settings_load_failed", e));
    // 右键标记左侧无需窗口。其他位置等窗口打开后再查询，避免启动时等待设备。
    let start = if args.first().is_some_and(|s| s == "--mark-left") {
        match startup(args) {
            Ok(_) => return,
            Err(e) => error = Some(format!("{e:#}")),
        }
        None
    } else {
        (!args.is_empty()).then_some(args)
    };

    gpui::application().with_assets(gpui::assets::AllAssets).run(move |cx| {
        gpui::init(cx);
        gpui::component::set_locale(settings.language.resolve().code());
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
        #[cfg(windows)]
        let base = WindowOptions {
            titlebar: Some(TitlebarOptions { title: Some("Bucolic".into()), ..Default::default() }),
            ..Default::default()
        };
        #[cfg(not(windows))]
        let base = gpui::component::TitleBar::window_options();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(gpui::size(px(920.), px(560.))),
            app_id: Some("Bucolic".into()),
            ..base
        };
        gpui::open_window(options, cx, move |window, cx| {
            cx.activate(false);
            window.set_window_title("Bucolic");
            cx.new(|cx| ui::Shell::new(settings, error, start, window, cx))
        })
        .detach_and_log_err(cx);
    });
}
