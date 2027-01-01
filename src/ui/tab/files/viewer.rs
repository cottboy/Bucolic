use super::*;
use bucolic::tr;

#[derive(Clone, Copy)]
enum Drag {
    Pan(usize, Point<Pixels>),
    Split(Pixels),
}

pub(super) struct Viewer {
    handles: [ScrollHandle; 3],
    motion: [crate::ui::motion::Smooth; 3],
    drag: Option<Drag>,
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

fn paint_wipe(
    images: [Arc<RenderImage>; 2],
    bounds: Bounds<Pixels>,
    width: Pixels,
    x: Pixels,
    p: Palette,
    w: &mut Window,
) {
    // 两张图从同一原点按相同倍率绘制，拖动时只改变左右可见范围。
    let scale = bounds.size.width / width;
    let clips = [
        Bounds::from_corners(bounds.origin, point(x, bounds.bottom())),
        Bounds::from_corners(point(x, bounds.top()), bounds.bottom_right()),
    ];
    for (image, clip) in images.into_iter().zip(clips) {
        if clip.size.width <= px(0.) {
            continue;
        }
        let size = image.size(0).map(|n| Pixels::from(u32::from(n)) * scale);
        let area = Bounds::new(bounds.origin, size);
        w.with_content_mask(Some(ContentMask { bounds: clip }), |w| {
            let _ = w.paint_image(area, area, Default::default(), image, 0, false);
        });
    }

    let line = |width: f32| {
        Bounds::new(point(x - px(width / 2.), bounds.top()), size(px(width), bounds.size.height))
    };
    w.paint_quad(fill(line(3.), rgba(0x000000aa)));
    w.paint_quad(fill(line(1.), white()));
    let visible = bounds.intersect(&w.content_mask().bounds);
    if visible.size.height >= px(30.) {
        let y = visible.center().y;
        let knob = Bounds::new(point(x - px(8.), y - px(13.)), size(px(16.), px(26.)));
        w.paint_quad(fill(knob, p.primary).corner_radii(px(8.)).border_widths(px(1.)).border_color(white()));
        for dx in [-2., 1.] {
            let mark = Bounds::new(point(x + px(dx), y - px(5.)), size(px(1.), px(10.)));
            w.paint_quad(fill(mark, white()));
        }
    }
}

fn size_picture<T: Styled + IntoElement>(view: T, zoom: f32, width: u32, height: u32) -> AnyElement {
    if zoom == 0. {
        view.size_full()
    } else {
        view.w(px(width as f32 * zoom)).h(px(height as f32 * zoom)).flex_shrink_0()
    }
    .into_any_element()
}

impl Tab {
    pub(super) fn set_split(&mut self, change: impl FnOnce(f32) -> f32, cx: &mut Context<Self>) {
        if let Some(Loaded { data: Data::Image(pic), .. }) = &mut self.file.loaded
            && pic.mode == View::Wipe
        {
            pic.split = change(pic.split).clamp(0., 1.);
            cx.notify();
        }
    }

    fn wipe_view(&self, split: f32, p: Palette, cx: &Context<Self>) -> impl IntoElement + Styled + use<> {
        let images = [self.file.pictures[0].clone(), self.file.pictures[1].clone()];
        let dimensions = self.file.pictures[2].size(0);
        let zoom = self.file.zoom;
        let tab = cx.weak_entity();
        let dragging = matches!(self.file.viewer.drag, Some(Drag::Split(_)));
        canvas(
            move |area, w, _| {
                let bounds = if zoom == 0. { ObjectFit::Contain.get_bounds(area, dimensions) } else { area };
                let x = bounds.left() + bounds.size.width * split;
                let grip = Bounds::new(point(x - px(8.), bounds.top()), size(px(16.), bounds.size.height));
                (bounds, x, w.insert_hitbox(grip, HitboxBehavior::Normal))
            },
            move |_, (bounds, x, grip), w, _| {
                paint_wipe(images, bounds, Pixels::from(u32::from(dimensions.width)), x, p, w);
                if dragging {
                    w.set_window_cursor_style(CursorStyle::ResizeLeftRight);
                } else {
                    w.set_cursor_style(CursorStyle::ResizeLeftRight, &grip);
                }

                let start = tab.clone();
                w.on_mouse_event(move |e: &MouseDownEvent, phase, w, cx| {
                    if phase.bubble() && e.button == MouseButton::Left && grip.is_hovered(w) {
                        cx.stop_propagation();
                        let _ = start.update(cx, |s, cx| {
                            s.file.viewer.motion[2].stop();
                            if e.click_count >= 2 {
                                s.file.viewer.drag = None;
                                s.set_split(|_| 0.5, cx);
                            } else {
                                s.file.viewer.drag = Some(Drag::Split(e.position.x - x));
                                cx.notify();
                            }
                        });
                    }
                });
                // 鼠标越过图片边缘仍然跟随，松手时按最终落点结束拖动。
                let slide = move |at: Pixels, end: bool, cx: &mut App| {
                    let _ = tab.update(cx, |s, cx| {
                        if let Some(Drag::Split(offset)) = s.file.viewer.drag {
                            s.set_split(|_| (at - offset - bounds.left()) / bounds.size.width, cx);
                            if end {
                                s.file.viewer.drag = None;
                            }
                        }
                    });
                };
                let moving = slide.clone();
                w.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && e.dragging() {
                        moving(e.position.x, false, cx);
                    }
                });
                w.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && e.button == MouseButton::Left {
                        slide(e.position.x, true, cx);
                    }
                });
            },
        )
    }

    pub(super) fn picture_view(&self, pic: &Pictures, p: Palette, _: &Window, cx: &mut Context<Self>) -> Div {
        let mut panes = h().flex_1().min_h_0().items_stretch().bg(p.bg);
        let zoom = self.file.zoom;
        for &i in if pic.mode == View::Pair { &[0usize, 1][..] } else { &[2usize][..] } {
            if self.single.is_some_and(|s| s.index() != i) {
                continue;
            }
            let (width, height) = if i < 2 { pic.images[i].dimensions() } else { pic.result.dimensions() };
            let selected = i == self.side.index();
            let name = if i < 2 {
                Side::BOTH[i].label()
            } else if pic.mode == View::Difference {
                tr!("viewer.red_hint")
            } else {
                tr!("viewer.composite")
            };
            let frame = v()
                .id(("pic-frame", i))
                .flex_1()
                .min_w_0()
                .border_1()
                .border_color(if selected { p.accent } else { p.line })
                .child(
                    h().h(px(27.))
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
            let picture = if pic.mode == View::Wipe {
                size_picture(self.wipe_view(pic.split, p, cx), zoom, width, height)
            } else {
                let image = img(self.file.pictures[i].clone()).object_fit(ObjectFit::Contain);
                size_picture(image, zoom, width, height)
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
                        s.file.viewer.drag = Some(Drag::Pan(i, e.position));
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(move |s, e: &MouseMoveEvent, _, cx| {
                    if s.file.pictures.len() != 3 {
                        return;
                    }
                    if e.dragging() && s.file.zoom > 0. {
                        if let Some(Drag::Pan(j, pos)) = s.file.viewer.drag
                            && i == j
                        {
                            let offset = s.file.viewer.handles[i].offset() + e.position - pos;
                            s.file.pan(i, offset);
                            for motion in &s.file.viewer.motion {
                                motion.stop();
                            }
                            s.file.viewer.drag = Some(Drag::Pan(i, e.position));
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
            h().h(px(30.)).flex_shrink_0().gap(px(14.)).px(px(12.)).border_t_1().border_color(p.line);
        if self.single.is_none() && pic.mode == View::Pair {
            bar =
                bar.child(check("link-pic", tr!("viewer.linked_pan"), self.file.viewer.linked, p).on_click(
                    cx.listener(|s, _, _, cx| {
                        s.file.viewer.linked = !s.file.viewer.linked;
                        let i = s.side.index();
                        s.file.pan(i, s.file.viewer.handles[i].offset());
                        cx.notify();
                    }),
                ));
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
                    group = group.child(text(tr!("viewer.outside"), 12., p.faint));
                }
                bar = bar.child(group);
            }
            if self.single.is_none()
                && let [Some(a), Some(b)] = samples
            {
                let delta = (0..4).map(|i| a[i].abs_diff(b[i])).max().unwrap_or_default();
                bar = bar.child(text(
                    tr!("viewer.max_delta", delta),
                    12.5,
                    if delta > pic.tolerance { p.red } else { p.green },
                ));
            }
        } else {
            bar = bar.child(text(
                if self.single.is_some() { tr!("viewer.hover_hint") } else { tr!("viewer.hover_pair_hint") },
                12.5,
                p.muted,
            ));
        }
        let hint = if pic.mode == View::Wipe { tr!("viewer.wipe_hint") } else { tr!("viewer.zoom_hint") };
        bar = bar.child(flex()).child(cut(hint, 12., p.faint));
        v().flex_1().min_h_0().child(panes).child(bar)
    }
}
