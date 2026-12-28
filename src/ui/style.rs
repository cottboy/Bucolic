use bucolic::{compare::Status, config::Settings, model::Mode};
use gpui::{
    component::{
        Theme, ThemeMode,
        input::{Input, InputState},
    },
    prelude::*,
    *,
};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg: Hsla,
    pub panel: Hsla,
    pub side: Hsla,
    pub line: Hsla,
    pub subtle: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub faint: Hsla,
    pub accent: Hsla,
    pub primary: Hsla,
    pub hover: Hsla,
    pub active: Hsla,
    pub blue: Hsla,
    pub blue_bg: Hsla,
    pub amber: Hsla,
    pub amber_bg: Hsla,
    pub red: Hsla,
    pub red_bg: Hsla,
    pub green: Hsla,
    pub green_bg: Hsla,
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        let c = |light: u32, night: u32| Hsla::from(rgb(if dark { night } else { light }));
        Self {
            dark,
            bg: c(0xf7f9fb, 0x16191e),
            panel: c(0xffffff, 0x1e2229),
            side: c(0xf1f5f8, 0x1a1e24),
            line: c(0xdfe5ec, 0x353c46),
            subtle: c(0xeff3f7, 0x282e36),
            text: c(0x182331, 0xe5ebf3),
            muted: c(0x58687b, 0xb1bdce),
            faint: c(0x8593a4, 0x8997a9),
            accent: c(0x007a65, 0x55dfbc),
            primary: c(0x00836b, 0x068971),
            hover: c(0xe8eef3, 0x303842),
            active: c(0xe0f4ef, 0x163f3b),
            blue: c(0x2369bb, 0x86bafe),
            blue_bg: c(0xeaf3ff, 0x1c344f),
            amber: c(0xab6312, 0xf2bc69),
            amber_bg: c(0xfff4dd, 0x41341e),
            red: c(0xc14349, 0xff9796),
            red_bg: c(0xffeeee, 0x46272e),
            green: c(0x197c52, 0x74ddaa),
            green_bg: c(0xe7f8ed, 0x1c392d),
        }
    }
    pub fn status(self, s: Status) -> (Hsla, Hsla) {
        match s {
            Status::Same => (self.muted, self.panel),
            Status::Changed => (self.amber, self.amber_bg),
            Status::LeftOnly => (self.blue, self.blue_bg),
            Status::RightOnly => (self.green, self.green_bg),
            Status::Conflict | Status::Error => (self.red, self.red_bg),
            Status::Skipped => (self.faint, self.subtle),
        }
    }
}

pub fn set_theme(settings: &Settings, cx: &mut App) {
    let p = Palette::new(settings.dark);
    Theme::change(if p.dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    Theme::update(cx, |t| {
        t.font_family = font_name().into();
        t.mono_font_family = mono().into();
        t.font_size = px(settings.font_size as f32);
        t.mono_font_size = px(settings.font_size as f32);
        t.radius = px(6.);
        t.colors.primary = p.primary;
        t.colors.background = p.panel;
        t.colors.foreground = p.text;
        t.colors.border = p.line;
        t.colors.ring = p.accent;
    });
}

pub fn font_name() -> &'static str {
    if cfg!(windows) {
        "Microsoft YaHei UI"
    } else if cfg!(target_os = "macos") {
        "PingFang SC"
    } else {
        "Noto Sans CJK SC"
    }
}

pub fn mono() -> &'static str {
    if cfg!(windows) { "Consolas" } else { "monospace" }
}

pub fn h() -> Div {
    div().flex().flex_row().items_center().min_w_0()
}
pub fn v() -> Div {
    div().flex().flex_col().min_h_0().min_w_0()
}
pub fn flex() -> Div {
    div().flex_1().min_w_0().min_h_0()
}
pub fn icon(name: &str, size: f32, color: Hsla) -> Svg {
    svg().path(format!("icons/{name}.svg")).size(px(size)).flex_shrink_0().text_color(color)
}
pub fn text(value: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div().text_size(px(size)).text_color(color).line_height(px(size * 1.52)).child(value.into())
}
pub fn strong(value: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    text(value, size, color).font_weight(FontWeight::SEMIBOLD)
}
pub fn cut(value: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    text(value, size, color).min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
}

pub fn sep(p: Palette) -> Div {
    div().w_px().h(px(18.)).flex_shrink_0().mx(px(3.)).bg(p.line)
}
pub fn rule(p: Palette) -> Div {
    div().w_full().h_px().flex_shrink_0().bg(p.line)
}

pub fn logo(size: f32) -> Img {
    img(Arc::new(Image::from_bytes(ImageFormat::Svg, include_bytes!("../../assets/bucolic.svg").to_vec())))
        .size(px(size))
        .flex_shrink_0()
}

pub fn art(mode: Mode, size: f32) -> Img {
    let bytes: &[u8] = match mode {
        Mode::Folders => include_bytes!("../../assets/folders.svg"),
        Mode::FolderMerge => include_bytes!("../../assets/folder-merge.svg"),
        Mode::Sync => include_bytes!("../../assets/sync.svg"),
        Mode::Text => include_bytes!("../../assets/text.svg"),
        Mode::Merge => include_bytes!("../../assets/merge.svg"),
        Mode::Edit => include_bytes!("../../assets/edit.svg"),
        Mode::Hex => include_bytes!("../../assets/hex.svg"),
        Mode::Media => include_bytes!("../../assets/media.svg"),
        Mode::Image => include_bytes!("../../assets/image.svg"),
        Mode::Registry => include_bytes!("../../assets/registry.svg"),
        Mode::Table => include_bytes!("../../assets/table.svg"),
        Mode::Version => include_bytes!("../../assets/version.svg"),
        Mode::Transfer => include_bytes!("../../assets/transfer.svg"),
    };
    img(Arc::new(Image::from_bytes(ImageFormat::Svg, bytes.to_vec()))).size(px(size)).flex_shrink_0()
}

pub fn icon_name(m: Mode) -> &'static str {
    match m {
        Mode::Folders => "folders",
        Mode::FolderMerge => "folder-input",
        Mode::Sync => "folder-sync",
        Mode::Text => "file-diff",
        Mode::Merge => "git-merge",
        Mode::Edit => "file-pen-line",
        Mode::Hex => "binary",
        Mode::Media => "file-music",
        Mode::Image => "images",
        Mode::Registry => "network",
        Mode::Table => "sheet",
        Mode::Version => "git-branch",
        Mode::Transfer => "send",
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Ghost,
    Border,
    Primary,
    On,
    Destructive,
    Danger,
}

pub fn btn(
    id: impl Into<ElementId>,
    name: &str,
    label: impl Into<SharedString>,
    tone: Tone,
    p: Palette,
) -> Stateful<Div> {
    let (bg, fg, border, over) = match tone {
        Tone::Ghost => (transparent_black(), p.muted, transparent_black(), p.hover),
        Tone::Border => (p.panel, p.text, p.line, p.subtle),
        Tone::Primary => (p.primary, white(), p.primary, rgb(0x006e59).into()),
        Tone::On => (p.active, p.accent, p.active, p.active),
        Tone::Destructive => (rgb(0xc84445).into(), white(), rgb(0xc84445).into(), rgb(0xb52e38).into()),
        Tone::Danger => (p.red_bg, p.red, p.red_bg, p.hover),
    };
    let label = label.into();
    let compact = label.is_empty();
    h().id(id)
        .h(px(32.))
        .px(px(if compact { 7. } else { 11. }))
        .gap(px(6.))
        .justify_center()
        .flex_shrink_0()
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .cursor_pointer()
        .text_color(fg)
        .text_size(px(13.))
        .whitespace_nowrap()
        .font_weight(FontWeight::MEDIUM)
        .hover(move |s| s.bg(over))
        .active(move |s| s.opacity(0.8))
        .when(!name.is_empty(), |b| b.child(icon(name, 16., fg)))
        .when(!compact, |b| b.child(label))
}

pub fn chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    p: Palette,
) -> Stateful<Div> {
    btn(id, "", label, if enabled { Tone::On } else { Tone::Ghost }, p).h(px(28.)).px(px(9.))
}

pub fn check(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    p: Palette,
) -> Stateful<Div> {
    h().id(id)
        .gap(px(8.))
        .h(px(30.))
        .cursor_pointer()
        .px(px(4.))
        .rounded(px(5.))
        .hover(move |s| s.bg(p.hover))
        .child(
            h().justify_center()
                .size(px(16.))
                .rounded(px(4.))
                .border_1()
                .border_color(if selected { p.primary } else { p.faint })
                .when(selected, |b| b.bg(p.primary).child(icon("check", 13., white()))),
        )
        .child(text(label, 13., p.text))
}

pub type Field = Entity<InputState>;
pub fn field(value: &str, hint: &str, w: &mut Window, cx: &mut App) -> Field {
    let (value, hint) = (value.to_string(), hint.to_string());
    cx.new(|cx| InputState::new(w, cx).default_value(value).placeholder(hint))
}
pub fn value(input: &Field, cx: &App) -> String {
    input.read(cx).value().to_string()
}
pub fn set_input(input: &Field, value: impl Into<String>, w: &mut Window, cx: &mut App) {
    let val: String = value.into();
    input.update(cx, |s, cx| s.set_value(val, w, cx));
}
pub fn input(label: &str, i: &Field, p: Palette) -> Div {
    v().gap(px(6.)).flex_1().child(strong(label.to_owned(), 13., p.muted)).child(Input::new(i))
}

pub fn modal(
    width: f32,
    title: &str,
    p: Palette,
    body: impl IntoElement,
    footer: impl IntoElement,
) -> Stateful<Div> {
    v().id("modal-mask")
        .absolute()
        .inset_0()
        .size_full()
        .bg(rgba(0x101b2b62))
        .occlude()
        .items_center()
        .justify_center()
        .p(px(20.))
        .child(
            v().max_h_full()
                .w(px(width))
                .max_w_full()
                .bg(p.panel)
                .border_1()
                .border_color(p.line)
                .rounded(px(13.))
                .shadow_xl()
                .overflow_hidden()
                .child(
                    strong(title.to_owned(), 18., p.text).px(px(24.)).pt(px(20.)).pb(px(14.)).flex_shrink_0(),
                )
                .child(v().id("modal-body").overflow_y_scroll().px(px(24.)).pb(px(18.)).child(body))
                .child(
                    h().gap(px(8.))
                        .justify_end()
                        .border_t_1()
                        .border_color(p.line)
                        .bg(p.bg)
                        .py(px(14.))
                        .px(px(24.))
                        .flex_shrink_0()
                        .child(footer),
                ),
        )
}

pub fn compact_path(path: &str, limit: usize) -> String {
    let n = path.chars().count();
    if n <= limit {
        path.to_string()
    } else {
        format!("…{}", path.chars().skip(n - limit + 1).collect::<String>())
    }
}

pub fn empty(name: &str, title: &str, hint: &str, p: Palette) -> Div {
    v().flex_1()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .p(px(22.))
        .child(
            h().justify_center().size(px(58.)).rounded(px(17.)).bg(p.active).child(icon(name, 28., p.accent)),
        )
        .child(strong(title.to_owned(), 17., p.text).mt(px(5.)))
        .child(text(hint.to_owned(), 13., p.muted))
}
