use super::*;
use anyhow::{Context as _, ensure};
use bucolic::config::CompareBy;
use bucolic::tr;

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
                field(&opts.pairing[0], tr!("rules.pair_left_hint"), w, cx),
                field(&opts.pairing[1], tr!("rules.pair_right_hint"), w, cx),
            ],
            include: field(&opts.include, tr!("rules.include_hint"), w, cx),
            exclude: field(&opts.exclude, tr!("rules.exclude_hint"), w, cx),
            pattern: field(&opts.text.pattern, tr!("rules.pattern_hint"), w, cx),
            slop: field(&opts.time_slop.to_string(), tr!("rules.seconds"), w, cx),
            min: field(&opts.min_size.to_string(), tr!("rules.bytes"), w, cx),
            max: field(&opts.max_size.to_string(), tr!("rules.max_hint"), w, cx),
            since: field(&opts.since, tr!("rules.date_hint"), w, cx),
            until: field(&opts.until, tr!("rules.date_hint"), w, cx),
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
        let number = |f: &Field| value(f, cx).trim().parse::<u64>().context(tr!("rules.tolerance_integer"));
        opts.time_slop = number(&self.slop)?;
        opts.min_size = number(&self.min)?;
        opts.max_size = number(&self.max)?;
        ensure!(opts.max_size == 0 || opts.min_size <= opts.max_size, tr!("rules.size_order"));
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
                f.warning = tr!("rules.wait_task").into();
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
                CompareBy::Smart => tr!("rules.smart_desc"),
                CompareBy::Size => tr!("rules.size_desc"),
                CompareBy::Quick => tr!("rules.quick_desc"),
                CompareBy::Content => tr!("rules.content_desc"),
                CompareBy::Text => tr!("rules.text_desc"),
            };
            body = body
                .child(methods)
                .child(text(summary, 13., p.muted))
                .child(
                    h().gap(px(16.))
                        .child(toggle("recursive", tr!("rules.include_subfolders"), o.recursive, |o| {
                            o.recursive = !o.recursive
                        }))
                        .child(toggle("case", tr!("rules.match_case"), o.match_case, |o| {
                            o.match_case = !o.match_case
                        }))
                        .child(toggle("hidden", tr!("rules.skip_hidden"), o.skip_hidden, |o| {
                            o.skip_hidden = !o.skip_hidden
                        }))
                        .child(toggle("attr", tr!("rules.check_attributes"), o.attributes, |o| {
                            o.attributes = !o.attributes
                        })),
                )
                .child(rule(p))
                .child(h().gap(px(14.)).child(input(tr!("rules.include_only"), &f.include, p)).child(input(
                    tr!("rules.exclude"),
                    &f.exclude,
                    p,
                )))
                .child(
                    h().gap(px(14.))
                        .child(input(tr!("rules.min_bytes"), &f.min, p))
                        .child(input(tr!("rules.max_bytes"), &f.max, p))
                        .child(input(tr!("rules.time_tolerance"), &f.slop, p)),
                )
                .child(h().gap(px(14.)).child(input(tr!("rules.modified_from"), &f.since, p)).child(input(
                    tr!("rules.modified_to"),
                    &f.until,
                    p,
                )))
                .child(h().gap(px(14.)).child(input(tr!("rules.pair_left"), &f.pairing[0], p)).child(input(
                    tr!("rules.pair_right"),
                    &f.pairing[1],
                    p,
                )))
                .child(text(tr!("rules.pair_hint"), 12., p.muted));
        }
        if !self.mode.folder() || o.compare == CompareBy::Text {
            body = body
                .child(
                    h().gap(px(9.))
                        .child(toggle("space", tr!("rules.ignore_whitespace"), o.text.whitespace, |o| {
                            o.text.whitespace = !o.text.whitespace
                        }))
                        .child(toggle("empty", tr!("rules.ignore_blank"), o.text.blank, |o| {
                            o.text.blank = !o.text.blank
                        }))
                        .child(toggle("letter", tr!("rules.ignore_case"), o.text.case, |o| {
                            o.text.case = !o.text.case
                        })),
                )
                .child(
                    h().gap(px(9.))
                        .child(toggle("comments", tr!("rules.ignore_comments"), o.text.comments, |o| {
                            o.text.comments = !o.text.comments
                        }))
                        .child(toggle("end", tr!("rules.ignore_eol"), o.text.line_endings, |o| {
                            o.text.line_endings = !o.text.line_endings
                        }))
                        .when(!self.mode.folder(), |b| {
                            b.child(toggle("pretty", tr!("rules.pretty_json"), o.text.pretty, |o| {
                                o.text.pretty = !o.text.pretty
                            }))
                        }),
                )
                .child(input(tr!("rules.ignore_pattern"), &f.pattern, p));
        }
        if !f.warning.is_empty() {
            body = body.child(text(f.warning.clone(), 13., p.red));
        }
        let footer = h()
            .w_full()
            .gap(px(8.))
            .child(btn("reset", "rotate-ccw", tr!("common.reset"), Tone::Ghost, p).on_click(cx.listener(
                |s, _, w, cx| {
                    let f = Form::new(Options::default(), w, cx);
                    s.show(Dialog::Rules(Box::new(f)), cx);
                },
            )))
            .child(flex())
            .child(self.cancel(tr!("common.cancel"), p, cx))
            .child(
                btn("as-default", "", tr!("rules.set_default"), Tone::Border, p)
                    .on_click(cx.listener(|s, _, w, cx| s.save_rules(true, w, cx))),
            )
            .child(
                btn("apply", "check", tr!("rules.apply"), Tone::Primary, p)
                    .on_click(cx.listener(|s, _, w, cx| s.save_rules(false, w, cx))),
            );
        modal(685., tr!("tab.rules"), p, body, footer)
    }
}
