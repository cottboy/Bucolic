use bucolic::{compare::Status, config::Settings, model::Mode};
use gpui::{
    component::{
        Theme, ThemeMode,
        input::{Input, InputState},
    },
    prelude::*,
    *,
};
use std::{cell::Cell, rc::Rc, sync::Arc};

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
    pub pane: Hsla,
    pub blue: Hsla,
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
            bg: c(0xefefef, 0x202122),
            panel: c(0xfafafa, 0x292a2b),
            side: c(0xe8e8e8, 0x212223),
            line: c(0xd9dada, 0x404244),
            subtle: c(0xf2f3f3, 0x313334),
            text: c(0x222324, 0xededed),
            muted: c(0x515354, 0xbfc2c3),
            faint: c(0x6c7072, 0x999fa1),
            accent: c(0x006c70, 0x81cfcd),
            primary: c(0x116c70, 0x1b7377),
            hover: c(0xe4e6e6, 0x3a3d3e),
            active: c(0xd7e9e9, 0x304d50),
            pane: c(0xf1f5f5, 0x282f30),
            blue: c(0x37628a, 0x9fc7e9),
            amber: c(0x895610, 0xecc17d),
            amber_bg: c(0xf9f0dc, 0x433927),
            red: c(0xad3236, 0xffa4a4),
            red_bg: c(0xfbe9e9, 0x492d30),
            green: c(0x236b58, 0x92d4b8),
            green_bg: c(0xe4f2eb, 0x253f36),
        }
    }
    pub fn status(self, s: Status) -> Hsla {
        let color = |light, dark| Hsla::from(rgb(if self.dark { dark } else { light }));
        match s {
            Status::Same => self.muted,
            Status::Changed => color(0x806800, 0xffdf3e),
            Status::LeftOnly | Status::RightOnly => color(0x7925cc, 0xcd94ff),
            Status::Conflict | Status::Error => color(0xd3152c, 0xff6979),
            Status::Skipped => self.faint,
        }
    }

    // 浅色背景上用深金色显示文字，图标和文件夹拼色用更亮的黄色。
    pub fn status_icon(self, status: Status) -> Hsla {
        match status {
            Status::Same | Status::Skipped => self.faint,
            Status::Changed if !self.dark => rgb(0xf2cb00).into(),
            _ if self.dark => self.status(status),
            _ => Hsla { l: 0.53, ..self.status(status) },
        }
    }
}

#[cfg(windows)]
pub fn set_titlebar(window: &Window, dark: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{Foundation::HWND, Graphics::Dwm::*};

    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return };
    let hwnd = HWND(handle.hwnd.get() as _);
    let p = Palette::new(dark);
    // Windows 使用低位在前的红、绿、蓝三个字节，标题栏按钮由系统按明暗模式绘制。
    let color = |c: Hsla| u32::from(c.to_rgb()).swap_bytes() & 0x00ff_ffff;
    for (attr, value) in [
        (DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(dark)),
        (DWMWA_CAPTION_COLOR, color(p.side)),
        (DWMWA_TEXT_COLOR, color(p.text)),
    ] {
        // 窗口句柄和属性值在调用期间均有效，系统不支持的外观选项不影响主窗口。
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                attr,
                std::ptr::from_ref(&value).cast(),
                size_of_val(&value) as u32,
            );
        }
    }
}

pub fn set_theme(settings: &Settings, cx: &mut App) {
    let p = Palette::new(settings.dark);
    Theme::change(if p.dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    Theme::update(cx, |t| {
        t.font_family = font_name().into();
        t.mono_font_family = mono().into();
        // 控件保持易读，正文字号只影响列表和编辑器。
        t.font_size = px(14.);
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

pub const TAB_HEIGHT: f32 = 34.;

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
pub const FOLDER_ICON: &[u8] = include_bytes!("../../assets/file-icons/folder.svg");

pub fn file_icon_size(font: f32) -> Pixels {
    px((font + 3.).clamp(13., 22.))
}

pub fn file_icon(
    kind: bucolic::model::Kind,
    name: &str,
    font: f32,
    p: Palette,
    status: Option<Status>,
) -> AnyElement {
    use bucolic::model::{Kind, VIDEO_FILES, extension};
    let (glyph, tint): (&[u8], Hsla) = match kind {
        Kind::Folder => (FOLDER_ICON, rgb(0xe5ad2b).into()),
        Kind::Link => (include_bytes!("../../assets/file-icons/link.svg"), p.accent),
        Kind::File => match Mode::for_path(name) {
            Mode::Folders => (include_bytes!("../../assets/file-icons/archive.svg"), p.amber),
            Mode::Image => (include_bytes!("../../assets/file-icons/image.svg"), p.blue),
            Mode::Media if VIDEO_FILES.contains(&extension(name).as_str()) => {
                (include_bytes!("../../assets/file-icons/video.svg"), p.blue)
            }
            Mode::Media => (include_bytes!("../../assets/file-icons/audio.svg"), p.blue),
            Mode::Table => (include_bytes!("../../assets/file-icons/table.svg"), p.green),
            Mode::Version | Mode::Registry => {
                (include_bytes!("../../assets/file-icons/application.svg"), p.blue)
            }
            Mode::Hex => (include_bytes!("../../assets/file-icons/binary.svg"), p.faint),
            _ => (include_bytes!("../../assets/file-icons/document.svg"), p.faint),
        },
    };
    svg()
        .data(glyph)
        .size(file_icon_size(font))
        .flex_shrink_0()
        .text_color(status.map_or(tint, |s| p.status_icon(s)))
        .into_any_element()
}
pub fn text(value: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div().text_size(px(size)).text_color(color).line_height(px(size * 1.32)).child(value.into())
}
pub fn strong(value: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    text(value, size, color).font_weight(FontWeight::SEMIBOLD)
}
pub fn cut(value: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    text(value, size, color).min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()
}

pub fn sep(p: Palette) -> Div {
    div().w_px().h(px(15.)).flex_shrink_0().mx(px(4.)).bg(p.line)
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
        Tone::Border => (p.panel, p.text, p.line, p.hover),
        Tone::Primary => (p.primary, white(), p.primary, rgb(0x125c60).into()),
        Tone::On => (p.active, p.text, p.active, p.active),
        Tone::Destructive => (rgb(0xc84445).into(), white(), rgb(0xc84445).into(), rgb(0xb52e38).into()),
        Tone::Danger => (p.red_bg, p.red, p.red_bg, p.hover),
    };
    let label = label.into();
    let compact = label.is_empty();
    h().id(id)
        .h(px(26.))
        .px(px(if compact { 5. } else { 8. }))
        .gap(px(4.))
        .justify_center()
        .flex_shrink_0()
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .cursor_pointer()
        .text_color(fg)
        .text_size(px(12.5))
        .line_height(px(17.))
        .whitespace_nowrap()
        .font_weight(FontWeight::MEDIUM)
        .hover(move |s| s.bg(over))
        .active(move |s| s.opacity(0.8))
        .when(!name.is_empty(), |b| b.child(icon(name, 15., fg)))
        .when(!compact, |b| b.child(label))
}

pub fn chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    p: Palette,
) -> Stateful<Div> {
    btn(id, "", label, if enabled { Tone::On } else { Tone::Ghost }, p).h(px(24.)).px(px(7.))
}

/// 展开的下拉列表在窗口里的位置，用来判断鼠标是不是点在列表里面。
pub type MenuBounds = Rc<Cell<Option<Bounds<Pixels>>>>;

/// 下拉框。收起时只显示当前选中的那一项，展开后把选项浮在正下方，盖住下面的内容。
/// outside 记下列表的位置，调用方据此判断“点到了外面”。
pub fn dropdown(
    id: impl Into<ElementId>,
    current: impl Into<SharedString>,
    open: bool,
    width: f32,
    p: Palette,
    outside: MenuBounds,
    items: Vec<Stateful<Div>>,
) -> Stateful<Div> {
    v().id(id)
        .w(px(width))
        .child(
            h().h(px(26.))
                .px(px(8.))
                .gap(px(6.))
                .flex_shrink_0()
                .rounded(px(6.))
                .border_1()
                .border_color(if open { p.accent } else { p.line })
                .bg(p.panel)
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover))
                .child(cut(current, 13., p.text).flex_1())
                .child(icon("chevron-down", 14., p.muted)),
        )
        .when(open, |d| {
            d.child(deferred(
                anchored().snap_to_window_with_margin(px(8.)).offset(point(px(0.), px(30.))).child(
                    v().w(px(width))
                        .py(px(4.))
                        .bg(p.panel)
                        .border_1()
                        .border_color(p.line)
                        .rounded(px(6.))
                        .shadow_md()
                        // 铺满整个列表的一块空白，只为记下列表在窗口里的位置。
                        .child(
                            canvas(move |bounds, _, _| outside.set(Some(bounds)), |_, _, _, _| {})
                                .absolute()
                                .inset_0(),
                        )
                        .children(items),
                ),
            ))
        })
}

/// 下拉框展开后的一行选项，selected 表示当前选中的是它。
pub fn choice(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    p: Palette,
) -> Stateful<Div> {
    h().id(id)
        .h(px(26.))
        .px(px(8.))
        .gap(px(6.))
        .mx(px(4.))
        .rounded(px(4.))
        .cursor_pointer()
        .hover(move |s| s.bg(p.hover))
        .child(cut(label, 13., if selected { p.accent } else { p.text }).flex_1())
        .when(selected, |b| b.child(icon("check", 14., p.accent)))
}

pub fn check(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    p: Palette,
) -> Stateful<Div> {
    h().id(id)
        .gap(px(8.))
        .h(px(24.))
        .cursor_pointer()
        .px(px(4.))
        .rounded(px(5.))
        .hover(move |s| s.bg(p.hover))
        .child(
            h().justify_center()
                .size(px(14.))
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
pub fn compact_input(field: &Field, p: Palette) -> Input {
    Input::new(field)
        .bordered(true)
        .bg(p.hover.opacity(0.68))
        .border_1()
        .border_color(transparent_black())
        .px(px(8.))
        .py_0()
        .h(px(26.))
        .text_size(px(13.))
        .line_height(px(18.))
}

// 文件行、折叠动画和翻页共用同一高度。
pub fn row_height(font: f32) -> f32 {
    (font * 1.36).ceil().max(14.)
}

pub fn page_rows(scroll: &UniformListScrollHandle, font: f32) -> usize {
    let view = scroll.0.borrow().base_handle.bounds().size.height;
    (view / px(row_height(font))).floor().max(1.) as usize
}

pub fn input(label: &str, i: &Field, p: Palette) -> Div {
    v().gap(px(4.)).flex_1().child(strong(label.to_owned(), 13., p.muted)).child(compact_input(i, p))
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
        .bg(rgba(0x15171852))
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
                .rounded(px(9.))
                .shadow_md()
                .overflow_hidden()
                .child(
                    strong(title.to_owned(), 16., p.text).px(px(18.)).pt(px(14.)).pb(px(10.)).flex_shrink_0(),
                )
                .child(v().id("modal-body").overflow_y_scroll().px(px(18.)).pb(px(18.)).child(body))
                .child(
                    h().gap(px(8.))
                        .justify_end()
                        .border_t_1()
                        .border_color(p.line)
                        .bg(p.bg)
                        .py(px(10.))
                        .px(px(18.))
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
        .child(h().justify_center().size(px(40.)).child(icon(name, 30., p.muted)))
        .child(strong(title.to_owned(), 17., p.text).mt(px(5.)))
        .child(text(hint.to_owned(), 13., p.muted))
}
