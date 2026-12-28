use super::*;

pub(super) struct Viewer {
    handles: [ScrollHandle; 3],
    motion: [crate::ui::motion::Smooth; 3],
    drag: Option<(usize, Point<Pixels>)>,
    sample: Option<(u32, u32)>,
    linked: bool,
}

impl Default for Viewer {
    fn default() -> Self {
        Self {
            motion: Default::default(),
            handles: std::array::from_fn(|_| ScrollHandle::new()),
            drag: None,
            sample: None,
            linked: true,
        }
    }
}

impl FileUi {
    fn image_bounds(&self, index: usize) -> Bounds<Pixels> {
        let handle = &self.viewer.handles[index];
        let bounds = handle.bounds();
        let image = self.pictures[index].size(0);
        if self.zoom == 0. {
            return ObjectFit::Contain.get_bounds(bounds, image);
        }
        let size = image.map(|n| Pixels::from(u32::from(n)) * self.zoom);
        Bounds { origin: bounds.origin + handle.offset(), size }
    }

    fn pixel_at(&self, index: usize, position: Point<Pixels>) -> Option<(u32, u32)> {
        let bounds = self.image_bounds(index);
        if !bounds.contains(&position) {
            return None;
        }
        let dimensions = self.pictures[index].size(0);
        let p = position - bounds.origin;
        let x = (p.x / bounds.size.width * u32::from(dimensions.width) as f32) as u32;
        let y = (p.y / bounds.size.height * u32::from(dimensions.height) as f32) as u32;
        (x < u32::from(dimensions.width) && y < u32::from(dimensions.height)).then_some((x, y))
    }

    fn pan(&self, index: usize, offset: Point<Pixels>) {
        self.viewer.handles[index].set_offset(offset);
        if index < 2 && self.viewer.linked {
            self.viewer.handles[1 - index].set_offset(offset);
        }
    }

    fn scale_around(&mut self, index: usize, position: Point<Pixels>, factor: f32) {
        let view = self.viewer.handles[index].bounds();
        let image = self.image_bounds(index);
        let old = image.size.width / Pixels::from(u32::from(self.pictures[index].size(0).width));
        if old <= 0. {
            return;
        }
        self.zoom = (old * factor).clamp(0.025, 32.);
        let at = position - image.origin;
        self.pan(index, position - view.origin - at * (self.zoom / old));
    }
}

impl Tab {
    pub(super) fn picture_view(&self, pic: &Pictures, p: Palette, _: &Window, cx: &mut Context<Self>) -> Div {
        let mut panes = h().flex_1().min_h_0().items_stretch().bg(p.bg);
        let zoom = self.file.zoom;
        for &i in if pic.mode == View::Pair { &[0usize, 1][..] } else { &[2usize][..] } {
            if self.single.is_some_and(|s| s.index() != i) {
                continue;
            }
            let image = self.file.pictures[i].clone();
            let (width, height) = if i < 2 { pic.images[i].dimensions() } else { pic.result.dimensions() };
            let selected = i == self.side.index();
            let name = if i < 2 {
                Side::BOTH[i].label()
            } else if pic.mode == View::Difference {
                "红色表示不同的像素"
            } else {
                "合成预览"
            };
            let frame = v()
                .id(("pic-frame", i))
                .flex_1()
                .min_w_0()
                .border_1()
                .border_color(if selected { p.accent } else { p.line })
                .child(
                    h().h(px(34.))
                        .px(px(14.))
                        .flex_shrink_0()
                        .bg(if selected { p.active } else { p.panel })
                        .child(strong(
                            format!("{name}    {width} × {height}"),
                            13.,
                            if selected { p.accent } else { p.muted },
                        )),
                );
            let handle = &self.file.viewer.handles[i];
            let picture = if zoom == 0. {
                img(image).object_fit(ObjectFit::Contain).size_full()
            } else {
                img(image).w(px(width as f32 * zoom)).h(px(height as f32 * zoom)).flex_shrink_0()
            };
            let body = div()
                .id(("pic-scroll", i))
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .track_scroll(handle)
                .child(picture)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |s, e: &MouseDownEvent, _, cx| {
                        if i < 2 {
                            s.side = Side::BOTH[i];
                        }
                        for motion in &s.file.viewer.motion {
                            motion.stop();
                        }
                        s.file.viewer.drag = Some((i, e.position));
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(move |s, e: &MouseMoveEvent, _, cx| {
                    if s.file.pictures.len() != 3 {
                        return;
                    }
                    if e.dragging() && s.file.zoom > 0. {
                        if let Some((j, pos)) = s.file.viewer.drag
                            && i == j
                        {
                            let offset = s.file.viewer.handles[i].offset() + e.position - pos;
                            s.file.pan(i, offset);
                            for motion in &s.file.viewer.motion {
                                motion.stop();
                            }
                            s.file.viewer.drag = Some((i, e.position));
                            cx.notify();
                        }
                    } else if !e.dragging() {
                        s.file.viewer.drag = None;
                    }
                    let sample = s.file.pixel_at(i, e.position);
                    if sample != s.file.viewer.sample {
                        s.file.viewer.sample = sample;
                        cx.notify();
                    }
                }))
                .on_scroll(cx.listener(move |s, e: &ScrollEvent, _, cx| {
                    let delta = e.delta.pixel_delta(px(36.));
                    for motion in &s.file.viewer.motion {
                        motion.stop();
                    }
                    if e.modifiers.control || s.file.zoom == 0. {
                        if delta.y != px(0.) {
                            s.file.scale_around(i, e.position, if delta.y > px(0.) { 1.25 } else { 0.8 });
                        }
                    } else {
                        let delta = if e.modifiers.shift { point(delta.y, delta.x) } else { delta };
                        s.file.pan(i, s.file.viewer.handles[i].offset() + delta);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }));
            let body = v().relative().flex_1().child(body).when(zoom > 0., |body| {
                let viewer = &self.file.viewer;
                let other = if i < 2 && viewer.linked && self.single.is_none() {
                    Some(&viewer.handles[1 - i])
                } else {
                    None
                };
                body.child(viewer.motion[i].image(handle, other, cx))
            });
            panes = panes.child(frame.child(body).on_click(cx.listener(move |s, e: &ClickEvent, _, cx| {
                if i < 2 {
                    s.side = Side::BOTH[i];
                }
                if e.click_count() >= 2 {
                    s.file.zoom = if s.file.zoom == 0. { 1. } else { 0. };
                }
                cx.notify();
            })));
        }
        let mut bar =
            h().h(px(38.)).flex_shrink_0().gap(px(14.)).px(px(12.)).border_t_1().border_color(p.line);
        if self.single.is_none() && pic.mode == View::Pair {
            bar = bar.child(check("link-pic", "联动平移", self.file.viewer.linked, p).on_click(cx.listener(
                |s, _, _, cx| {
                    s.file.viewer.linked = !s.file.viewer.linked;
                    let i = s.side.index();
                    s.file.pan(i, s.file.viewer.handles[i].offset());
                    cx.notify();
                },
            )));
        }
        if let Some((x, y)) = self.file.viewer.sample {
            bar = bar.child(text(format!("X {x}   Y {y}"), 12.5, p.text).font_family(mono()));
            let samples = pic.images.each_ref().map(|img| img.get_pixel_checked(x, y));
            for (i, sample) in samples.iter().enumerate() {
                if self.single.is_some_and(|s| s.index() != i) {
                    continue;
                }
                let mut group = h().gap(px(7.)).child(text(Side::BOTH[i].label(), 12., p.muted));
                if let Some(value) = sample {
                    let [r, g, b, a] = value.0;
                    group = group
                        .child(
                            div()
                                .size(px(15.))
                                .rounded(px(3.))
                                .border_1()
                                .border_color(p.faint)
                                .bg(rgba(u32::from_be_bytes(value.0))),
                        )
                        .child(
                            text(format!("#{r:02X}{g:02X}{b:02X}  A {a}"), 12.5, p.text).font_family(mono()),
                        );
                } else {
                    group = group.child(text("范围外", 12., p.faint));
                }
                bar = bar.child(group);
            }
            if self.single.is_none()
                && let [Some(a), Some(b)] = samples
            {
                let delta = (0..4).map(|i| a[i].abs_diff(b[i])).max().unwrap_or_default();
                bar = bar.child(text(
                    format!("最大差值 {delta}"),
                    12.5,
                    if delta > pic.tolerance { p.red } else { p.green },
                ));
            }
        } else {
            bar = bar.child(text(
                if self.single.is_some() {
                    "移动鼠标查看颜色"
                } else {
                    "移动鼠标查看两侧同一位置的颜色"
                },
                12.5,
                p.muted,
            ));
        }
        bar = bar.child(flex()).child(cut("Ctrl + 滚轮缩放  ·  拖动平移  ·  双击适应", 12., p.faint));
        v().flex_1().min_h_0().child(panes).child(bar)
    }
}
