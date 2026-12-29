use super::{Shell, Tab, style::*};
use gpui::{component::input::EditorState, prelude::*, *};
use std::{cell::Cell, rc::Rc, time::Instant};

#[derive(Clone)]
enum Surface {
    Page(ScrollHandle, Option<ScrollHandle>),
    Editor(Entity<EditorState>),
}

impl Surface {
    fn bottom(&self, cx: &App) -> f32 {
        match self {
            Self::Page(..) => self.limit(),
            Self::Editor(e) => {
                let editor = e.read(cx);
                (f32::from(editor.input_bounds().size.height) - editor.content_height_f64() as f32).min(0.)
            }
        }
    }

    fn position(&self, cx: &App) -> f32 {
        match self {
            Self::Page(h, _) => h.offset().y.into(),
            Self::Editor(e) => e.read(cx).scroll_y_f64() as f32,
        }
    }

    fn limit(&self) -> f32 {
        match self {
            Self::Page(h, _) => -f32::from(h.max_offset().y).max(0.),
            // 编辑器在换行及折叠后自行限制底边。
            Self::Editor(_) => f32::MIN,
        }
    }

    fn apply(&self, y: f32, cx: &mut App) {
        match self {
            Self::Page(h, peer) => {
                h.set_offset(point(h.offset().x, px(y)));
                if let Some(peer) = peer {
                    peer.set_offset(point(peer.offset().x, px(y)));
                }
            }
            Self::Editor(e) => e.update(cx, |e, cx| e.set_scroll_y_f64(y.into(), cx)),
        }
    }
}

#[derive(Clone)]
pub(super) struct AutoScroll {
    origin: Point<Pixels>,
    pointer: Point<Pixels>,
    surface: Surface,
    view: EntityId,
    last: Option<Instant>,
}

impl EventEmitter<AutoScroll> for Tab {}
impl EventEmitter<AutoScroll> for Shell {}

impl AutoScroll {
    fn speed(&self) -> f32 {
        // 只看上下距离。起点附近暂停，拉远后逐渐接近最高速度，避免过早封顶。
        let dy = f32::from(self.origin.y - self.pointer.y);
        let distance = (dy.abs() - 6.).max(0.);
        let speed = distance * (4. + 0.075 * distance);
        dy.signum() * speed / (1. + speed / 12000.)
    }

    pub fn marker(&self, p: Palette, w: &Window, cx: &Context<Shell>) -> Div {
        let speed = self.speed();
        let arrow = match speed {
            s if s >= 1200. => "chevrons-up",
            s if s > 0. => "chevron-up",
            s if s <= -1200. => "chevrons-down",
            s if s < 0. => "chevron-down",
            _ => "chevrons-up-down",
        };
        // 圆点标记按下位置，箭头跟随指针，在窗口右边缘时放到指针左侧。
        let size = px(26.);
        let gap = px(14.);
        let bounds = w.viewport_size();
        let left = if self.pointer.x + gap + size > bounds.width {
            self.pointer.x - gap - size
        } else {
            self.pointer.x + gap
        };
        let top = (self.pointer.y - size / 2.).clamp(px(0.), bounds.height - size);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, w, cx| {
                let Some(auto) = &mut s.auto_scroll else { return };
                if auto.pointer == e.position {
                    return;
                }
                auto.pointer = e.position;
                if auto.last.is_none() && auto.speed() != 0. {
                    auto.last = Some(Instant::now());
                    cx.on_next_frame(w, Shell::scroll_frame);
                }
                cx.notify();
            }))
            .capture_any_mouse_down(cx.listener(|s, _, _, cx| s.end_scroll(cx)))
            .on_scroll(cx.listener(|s, _, _, cx| s.end_scroll(cx)))
            .child(
                div()
                    .absolute()
                    .left(self.origin.x - px(4.))
                    .top(self.origin.y - px(4.))
                    .size(px(8.))
                    .rounded_full()
                    .border_1()
                    .border_color(p.panel)
                    .bg(p.accent),
            )
            .child(
                v().absolute()
                    .left(left)
                    .top(top)
                    .size(size)
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .border_color(p.accent)
                    .bg(p.panel)
                    .shadow_sm()
                    .child(icon(arrow, 18., p.accent)),
            )
    }
}

impl Shell {
    pub(super) fn start_scroll(&mut self, auto: &AutoScroll, cx: &mut Context<Self>) {
        self.auto_scroll = Some(auto.clone());
        cx.notify();
    }

    fn end_scroll(&mut self, cx: &mut Context<Self>) {
        self.auto_scroll = None;
        cx.stop_propagation();
        cx.notify();
    }

    fn scroll_frame(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(auto) = &mut self.auto_scroll else { return };
        let Some(last) = auto.last.take() else { return };
        let speed = auto.speed();
        let now = Instant::now();
        let dt = now.duration_since(last).as_secs_f32().min(0.05);
        let y = auto.surface.position(cx);
        let next = (y + speed * dt).clamp(auto.surface.bottom(cx), 0.);
        // 回到原点或到达边界后停止请求画面，鼠标再次移动时继续。
        if speed != 0. && next != y {
            auto.last = Some(now);
            auto.surface.apply(next, cx);
            App::notify(cx, auto.view);
            cx.on_next_frame(w, Self::scroll_frame);
        }
    }
}

#[derive(Clone, Copy)]
struct Slide {
    start: Instant,
    from: f32,
    to: f32,
    last: f32,
    duration: f32,
    target: Option<EntityId>,
}

#[derive(Clone, Default)]
pub(super) struct Smooth(Rc<Cell<Option<Slide>>>);

impl Smooth {
    pub fn stop(&self) {
        self.0.set(None);
    }

    pub fn list<T: EventEmitter<AutoScroll> + 'static>(
        &self,
        handle: &UniformListScrollHandle,
        cx: &Context<T>,
    ) -> impl IntoElement + use<T> {
        self.area(handle.0.borrow().base_handle.clone(), cx)
    }

    pub fn area<T: EventEmitter<AutoScroll> + 'static>(
        &self,
        handle: ScrollHandle,
        cx: &Context<T>,
    ) -> impl IntoElement + use<T> {
        self.layer(Surface::Page(handle, None), cx)
    }

    pub fn image<T: EventEmitter<AutoScroll> + 'static>(
        &self,
        handle: &ScrollHandle,
        peer: Option<&ScrollHandle>,
        cx: &Context<T>,
    ) -> impl IntoElement + use<T> {
        self.layer(Surface::Page(handle.clone(), peer.cloned()), cx)
    }

    pub fn editor<T: EventEmitter<AutoScroll> + 'static>(
        &self,
        editor: &Entity<EditorState>,
        cx: &Context<T>,
    ) -> impl IntoElement + use<T> {
        self.layer(Surface::Editor(editor.clone()), cx)
    }

    fn layer<T: EventEmitter<AutoScroll> + 'static>(
        &self,
        surface: Surface,
        cx: &Context<T>,
    ) -> impl IntoElement + use<T> {
        let view = cx.entity_id();
        let host = cx.weak_entity();
        let motion = self.clone();
        canvas(
            |bounds, w, _| w.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hit, w, _| {
                let target = surface.clone();
                let slide = motion.clone();
                let area = hit.id;
                w.on_mouse_event(move |event: &MouseDownEvent, phase, w, cx| {
                    if phase == DispatchPhase::Capture
                        && event.button == MouseButton::Middle
                        && area.should_handle_scroll(w)
                        && target.bottom(cx) < 0.
                    {
                        slide.stop();
                        cx.stop_propagation();
                        let _ = host.update(cx, |_, cx| {
                            cx.emit(AutoScroll {
                                origin: event.position,
                                pointer: event.position,
                                surface: target.clone(),
                                view,
                                last: None,
                            })
                        });
                    }
                });
                w.on_mouse_event(move |event: &ScrollEvent, phase, w, cx| {
                    if cx.reduce_motion()
                        || phase != DispatchPhase::Capture
                        || !hit.should_handle_scroll(w)
                        || event.control
                        || event.shift
                    {
                        return;
                    }
                    let delta = event.delta.pixel_delta(px(24.));
                    if delta.y.abs() <= delta.x.abs() {
                        return;
                    }
                    let precise = event.delta.precise();
                    let from = surface.position(cx);
                    let target = match &surface {
                        Surface::Page(..) => None,
                        Surface::Editor(e) => Some(e.entity_id()),
                    };
                    // 连续滚动累加未走完的距离，改变方向时马上掉头。
                    let dy = f32::from(delta.y);
                    let carry = motion
                        .0
                        .get()
                        .filter(|old| {
                            old.target == target && (old.last - from).abs() < 1.5 && (old.to - from) * dy > 0.
                        })
                        .map_or(0., |old| old.to - from);
                    let to = (from + carry + dy).clamp(surface.limit(), 0.);
                    cx.stop_propagation();
                    if (to - from).abs() < 0.01 {
                        motion.stop();
                        return;
                    }
                    let state = Slide {
                        start: Instant::now(),
                        from,
                        to,
                        last: from,
                        duration: if precise { 0.068 } else { 0.145 },
                        target,
                    };
                    let was_running = motion.0.replace(Some(state));
                    if was_running.is_none_or(|s| s.target != target) {
                        motion.frame(surface.clone(), target, view, w);
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }

    fn frame(&self, surface: Surface, target: Option<EntityId>, view: EntityId, w: &Window) {
        let motion = self.clone();
        w.on_next_frame(move |w, cx| {
            let Some(mut state) = motion.0.get().filter(|s| s.target == target) else { return };
            // 拖动滚动条或跳转到搜索结果时，立即让出控制。
            if (surface.position(cx) - state.last).abs() > 1.5 {
                motion.stop();
                return;
            }
            let t = (state.start.elapsed().as_secs_f32() / state.duration).min(1.);
            let next = state.to + (state.from - state.to) * (1. - t).powi(3);
            state.last = next.clamp(surface.limit(), 0.);
            surface.apply(state.last, cx);
            cx.notify(view);
            if t < 1. && (state.last - state.to).abs() > 0.1 {
                motion.0.set(Some(state));
                motion.frame(surface, target, view, w);
            } else {
                surface.apply(state.to.clamp(surface.limit(), 0.), cx);
                motion.stop();
            }
        });
    }
}
