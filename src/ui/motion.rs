use gpui::{component::input::EditorState, prelude::*, *};
use std::{cell::Cell, rc::Rc, time::Instant};

#[derive(Clone)]
enum Surface {
    Page(ScrollHandle, Option<ScrollHandle>),
    Editor(Entity<EditorState>),
}

impl Surface {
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

    pub fn list<T: 'static>(
        &self,
        handle: &UniformListScrollHandle,
        cx: &Context<T>,
    ) -> impl IntoElement + use<T> {
        self.area(handle.0.borrow().base_handle.clone(), cx)
    }

    pub fn area<T: 'static>(&self, handle: ScrollHandle, cx: &Context<T>) -> impl IntoElement + use<T> {
        self.layer(Surface::Page(handle, None), cx.entity_id())
    }

    pub fn image<T: 'static>(
        &self,
        handle: &ScrollHandle,
        peer: Option<&ScrollHandle>,
        cx: &Context<T>,
    ) -> impl IntoElement + use<T> {
        self.layer(Surface::Page(handle.clone(), peer.cloned()), cx.entity_id())
    }

    pub fn editor<T: 'static>(
        &self,
        editor: &Entity<EditorState>,
        cx: &Context<T>,
    ) -> impl IntoElement + use<T> {
        self.layer(Surface::Editor(editor.clone()), cx.entity_id())
    }

    fn layer(&self, surface: Surface, view: EntityId) -> impl IntoElement + use<> {
        let motion = self.clone();
        canvas(
            |bounds, w, _| w.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hit, w, _| {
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
