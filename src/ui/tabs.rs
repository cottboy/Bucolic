use super::*;
use bucolic::tr;

const TAB_WIDTH: f32 = 202.;

#[derive(Clone)]
struct TabDrag {
    tab: EntityId,
    from: usize,
    title: SharedString,
    glyph: &'static str,
    palette: Palette,
    strip: ScrollHandle,
    owner: EntityId,
}

impl TabDrag {
    // 落点与指示线使用同一组实际坐标，标签栏滚动后也能对准。
    fn insertion(&self, x: Pixels) -> (usize, Pixels) {
        let offset = self.strip.offset().x;
        let mut right = self.strip.bounds().left();
        for i in 0..self.strip.children_count() {
            if let Some(bounds) = self.strip.bounds_for_item(i) {
                let middle = bounds.center().x + offset;
                if x < middle || x == middle && i < self.from {
                    return (i, bounds.left() + offset);
                }
                right = bounds.right() + offset;
            }
        }
        (self.strip.children_count(), right)
    }
}

impl Render for TabDrag {
    fn render(&mut self, w: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let bounds = self.strip.bounds();
        let mouse = w.mouse_position();
        let mut preview = h()
            .w(px(TAB_WIDTH))
            .h(px(27.))
            .px(px(10.))
            .gap(px(8.))
            .rounded(px(7.))
            .bg(p.panel)
            .border_1()
            .border_color(p.accent)
            .shadow_sm()
            .opacity(0.88)
            .child(icon(self.glyph, 15., p.accent))
            .child(cut(self.title.clone(), 12.5, p.text).flex_1());
        if bounds.contains(&mouse) {
            let (_, x) = self.insertion(mouse.x);
            let line = Bounds::new(
                point((x - px(1.)).clamp(bounds.left(), bounds.right() - px(2.)), bounds.top() + px(3.)),
                size(px(2.), bounds.size.height - px(6.)),
            );
            preview = preview.child(
                canvas(|_, _, _| (), move |_, _, w, _| w.paint_quad(fill(line, p.accent)))
                    .absolute()
                    .inset_0(),
            );
            // 靠近左右边缘时继续滚动，方便将标签拖到屏幕外的位置。
            let left = (px(30.) - (mouse.x - bounds.left())).max(px(0.));
            let right = (px(30.) - (bounds.right() - mouse.x)).max(px(0.));
            let offset = self.strip.offset();
            let next = (offset.x + (left - right) * 0.45).clamp(-self.strip.max_offset().x, px(0.));
            if next != offset.x {
                let strip = self.strip.clone();
                let owner = self.owner;
                w.on_next_frame(move |_, cx| {
                    if cx.has_active_drag() {
                        strip.set_offset(point(next, offset.y));
                        cx.notify(owner);
                    }
                });
            }
        }
        preview
    }
}

impl Shell {
    fn reorder_tab(&mut self, id: EntityId, slot: usize, cx: &mut Context<Self>) {
        let Some(from) = self.tabs.iter().position(|t| t.entity_id() == id) else { return };
        let to = slot.min(self.tabs.len()) - usize::from(slot > from);
        if from == to {
            return;
        }
        // 保留正在查看的页面和编辑焦点，只移动标签本身。
        let active = self.active.map(|i| self.tabs[i].entity_id());
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = active.and_then(|id| self.tabs.iter().position(|t| t.entity_id() == id));
        self.tab_scroll.scroll_to_item(to);
        cx.notify();
    }

    pub(super) fn tabs_bar(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut tabs = h()
            .id("tabs")
            .gap(px(2.))
            .flex_1()
            .h_full()
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll)
            .on_drop(cx.listener(|s, drag: &TabDrag, w, cx| {
                let (slot, _) = drag.insertion(w.mouse_position().x);
                s.reorder_tab(drag.tab, slot, cx);
            }));
        for (index, tab) in self.tabs.iter().enumerate() {
            let selected = self.active == Some(index);
            let t = tab.read(cx);
            let name: SharedString = t.label(cx).into();
            let glyph = if t.working() { "loader-circle" } else { icon_name(t.mode()) };
            let drag = TabDrag {
                tab: tab.entity_id(),
                from: index,
                title: name.clone(),
                glyph,
                palette: p,
                strip: self.tab_scroll.clone(),
                owner: cx.entity_id(),
            };
            let modified = t.dirty(cx);
            tabs = tabs.child(
                h().id(("tab", tab.entity_id()))
                    .gap(px(8.))
                    .h(px(27.))
                    .w(px(TAB_WIDTH))
                    .flex_shrink_0()
                    .px(px(10.))
                    .bg(if selected { p.panel } else { transparent_black() })
                    .rounded(px(7.))
                    .border_1()
                    .border_color(if selected { p.line } else { transparent_black() })
                    .hover(move |s| s.bg(if selected { p.panel } else { p.hover }))
                    .cursor_pointer()
                    .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
                    .child(icon(glyph, 15., if selected { p.accent } else { p.muted }))
                    .child(cut(name, 12.5, if selected { p.text } else { p.muted }).flex_1())
                    .when(modified, |d| d.child(div().size(px(6.)).bg(p.amber).rounded_full()))
                    .child(
                        h().id(("close-tab", tab.entity_id()))
                            .justify_center()
                            .size(px(19.))
                            .rounded(px(5.))
                            .hover(move |s| s.bg(p.hover))
                            .child(icon("x", 13., p.muted))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                cx.stop_propagation();
                                s.close(index, w, cx);
                            })),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| s.select(index, w, cx))),
            );
        }
        h().h(px(TAB_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .gap(px(8.))
            .px(px(6.))
            .bg(p.side)
            .border_b_1()
            .border_color(p.line)
            .child(tabs)
            .child(
                btn("plus", "plus", tr!("common.create_new"), Tone::Ghost, p)
                    .on_click(cx.listener(|s, _, w, cx| s.page(Page::Home, w, cx))),
            )
            .child(
                btn("settings", "settings", "", Tone::Ghost, p)
                    .on_click(cx.listener(|s, _, w, cx| s.page(Page::Settings, w, cx))),
            )
    }
}
