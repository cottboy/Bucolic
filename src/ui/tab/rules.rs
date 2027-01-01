use super::*;
use anyhow::{Context as _, ensure};
use bucolic::config::CompareBy;

pub(super) struct Form {
    opts: Options,
    pairing: [Field; 2],
    include: Field,
    exclude: Field,
    pattern: Field,
    slop: Field,
    min: Field,
    max: Field,
    since: Field,
    until: Field,
    warning: String,
}

impl Form {
    fn new(opts: Options, w: &mut Window, cx: &mut App) -> Self {
        Self {
            pairing: [
                field(&opts.pairing[0], "例如 *_旧版.txt", w, cx),
                field(&opts.pairing[1], "例如 *_新版.txt", w, cx),
            ],
            include: field(&opts.include, "例如 *.rs;*.toml，留空表示全部", w, cx),
            exclude: field(&opts.exclude, "例如 .git;target;*.tmp;*.bak", w, cx),
            pattern: field(&opts.text.pattern, r"例如 \d{4}-\d{2}-\d{2}", w, cx),
            slop: field(&opts.time_slop.to_string(), "秒", w, cx),
            min: field(&opts.min_size.to_string(), "字节", w, cx),
            max: field(&opts.max_size.to_string(), "0 表示不限", w, cx),
            since: field(&opts.since, "年-月-日", w, cx),
            until: field(&opts.until, "年-月-日", w, cx),
            warning: String::new(),
            opts,
        }
    }
    fn finish(&self, cx: &App) -> Result<Options> {
        let mut opts = self.opts.clone();
        opts.include = value(&self.include, cx);
        opts.exclude = value(&self.exclude, cx);
        opts.pairing = self.pairing.each_ref().map(|f| value(f, cx).trim().to_owned());
        bucolic::compare::Pairing::new(&opts)?;
        opts.text.pattern = value(&self.pattern, cx);
        bucolic::text::Normalizer::new(&opts.text)?;
        let number = |f: &Field| value(f, cx).trim().parse::<u64>().context("大小和时间误差请填写非负整数");
        opts.time_slop = number(&self.slop)?;
        opts.min_size = number(&self.min)?;
        opts.max_size = number(&self.max)?;
        ensure!(opts.max_size == 0 || opts.min_size <= opts.max_size, "最大文件大小应大于最小文件大小");
        opts.since = value(&self.since, cx).trim().to_owned();
        opts.until = value(&self.until, cx).trim().to_owned();
        Ok(opts)
    }
}

impl Tab {
    pub(super) fn edit_rules(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let f = Form::new(self.options.clone(), w, cx);
        self.show(Dialog::Rules(Box::new(f)), cx);
    }
    fn save_rules(&mut self, default: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.location_locked() {
            if let Some(Dialog::Rules(f)) = &mut self.modal {
                f.warning = "请等当前任务完成后再应用规则".into();
                cx.notify();
            }
            return;
        }
        let Some(Dialog::Rules(f)) = &mut self.modal else { return };
        let opts = match f.finish(cx) {
            Ok(o) => o,
            Err(e) => {
                f.warning = format!("{e:#}");
                cx.notify();
                return;
            }
        };
        if default {
            let mut cfg = self.shared.settings.borrow_mut();
            cfg.default_options = opts.clone();
            if let Err(e) = cfg.save() {
                f.warning = e.to_string();
                cx.notify();
                return;
            }
        }
        let pretty_changed = self.options.text.pretty != opts.text.pretty;
        let opening = self.busy.as_ref().is_some_and(|active| active.work == Work::Load);
        self.discard_read(cx);
        self.options = opts;
        self.dismiss(w, cx);
        if opening
            || self.mode.folder()
            || pretty_changed && self.session(cx).paths.iter().all(|v| !v.is_empty())
        {
            self.load_if_ready(w, cx);
        } else if self.file.loaded.is_some() {
            self.recompare_text(w, cx);
        }
    }
    pub(super) fn rules_dialog(&self, f: &Form, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let o = &f.opts;
        let toggle = |id: &'static str, name: &'static str, on: bool, change: fn(&mut Options)| {
            check(id, name, on, p).on_click(cx.listener(move |s, _, _, cx| {
                if let Some(Dialog::Rules(f)) = &mut s.modal {
                    change(&mut f.opts);
                    cx.notify();
                }
            }))
        };
        let mut body = v().gap(px(12.)).flex_shrink_0();
        if self.mode.folder() {
            let mut methods = h().gap(px(4.));
            for (i, method) in
                [CompareBy::Smart, CompareBy::Quick, CompareBy::Size, CompareBy::Content, CompareBy::Text]
                    .into_iter()
                    .enumerate()
            {
                methods =
                    methods.child(chip(("method", i), method.label(), method == o.compare, p).on_click(
                        cx.listener(move |s, _, _, cx| {
                            if let Some(Dialog::Rules(f)) = &mut s.modal {
                                f.opts.compare = method;
                                cx.notify();
                            }
                        }),
                    ));
            }
            let summary = match o.compare {
                CompareBy::Smart => "本机小文件核对内容，远端和大文件优先看大小、时间及上次同步记录。",
                CompareBy::Size => "只比较文件大小。字数相近的不同内容可能被判为相同。",
                CompareBy::Quick => "快速检查大小和修改时间，不读取文件内容。",
                CompareBy::Content => "逐字节核对，速度取决于文件大小和网络。",
                CompareBy::Text => "按下方规则对比文本，非文本文件逐字节核对。",
            };
            body = body
                .child(methods)
                .child(text(summary, 13., p.muted))
                .child(
                    h().gap(px(16.))
                        .child(toggle("recursive", "包含子目录", o.recursive, |o| {
                            o.recursive = !o.recursive
                        }))
                        .child(toggle("case", "文件名区分大小写", o.match_case, |o| {
                            o.match_case = !o.match_case
                        }))
                        .child(toggle("hidden", "忽略隐藏项", o.skip_hidden, |o| {
                            o.skip_hidden = !o.skip_hidden
                        }))
                        .child(toggle("attr", "核对属性", o.attributes, |o| {
                            o.attributes = !o.attributes
                        })),
                )
                .child(rule(p))
                .child(h().gap(px(14.)).child(input("只包含", &f.include, p)).child(input(
                    "排除文件或目录",
                    &f.exclude,
                    p,
                )))
                .child(
                    h().gap(px(14.))
                        .child(input("最小字节数", &f.min, p))
                        .child(input("最大字节数（0 不限）", &f.max, p))
                        .child(input("允许时间误差（秒）", &f.slop, p)),
                )
                .child(h().gap(px(14.)).child(input("修改日期从", &f.since, p)).child(input(
                    "到（包含当天）",
                    &f.until,
                    p,
                )))
                .child(h().gap(px(14.)).child(input("左侧配对名（可留空）", &f.pairing[0], p)).child(input(
                    "右侧配对名",
                    &f.pairing[1],
                    p,
                )))
                .child(text("同名文件优先。两个星号表示同一段文字，复制时保留已有文件名。", 12., p.muted));
        }
        if !self.mode.folder() || o.compare == CompareBy::Text {
            body = body
                .child(
                    h().gap(px(9.))
                        .child(toggle("space", "忽略空白字符", o.text.whitespace, |o| {
                            o.text.whitespace = !o.text.whitespace
                        }))
                        .child(toggle("empty", "忽略空行", o.text.blank, |o| {
                            o.text.blank = !o.text.blank
                        }))
                        .child(toggle("letter", "忽略大小写", o.text.case, |o| {
                            o.text.case = !o.text.case
                        })),
                )
                .child(
                    h().gap(px(9.))
                        .child(toggle("comments", "按语言忽略注释", o.text.comments, |o| {
                            o.text.comments = !o.text.comments
                        }))
                        .child(toggle("end", "忽略换行格式", o.text.line_endings, |o| {
                            o.text.line_endings = !o.text.line_endings
                        }))
                        .when(!self.mode.folder(), |b| {
                            b.child(toggle("pretty", "整理 JSON 后比较", o.text.pretty, |o| {
                                o.text.pretty = !o.text.pretty
                            }))
                        }),
                )
                .child(input("忽略匹配的内容（正则表达式，可留空）", &f.pattern, p));
        }
        if !f.warning.is_empty() {
            body = body.child(text(f.warning.clone(), 13., p.red));
        }
        let footer = h()
            .w_full()
            .gap(px(8.))
            .child(btn("reset", "rotate-ccw", "重置", Tone::Ghost, p).on_click(cx.listener(|s, _, w, cx| {
                let f = Form::new(Options::default(), w, cx);
                s.show(Dialog::Rules(Box::new(f)), cx);
            })))
            .child(flex())
            .child(self.cancel("取消", p, cx))
            .child(
                btn("as-default", "", "设为默认并应用", Tone::Border, p)
                    .on_click(cx.listener(|s, _, w, cx| s.save_rules(true, w, cx))),
            )
            .child(
                btn("apply", "check", "应用规则", Tone::Primary, p)
                    .on_click(cx.listener(|s, _, w, cx| s.save_rules(false, w, cx))),
            );
        modal(685., "比较规则", p, body, footer)
    }
}
