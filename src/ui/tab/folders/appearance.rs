use super::*;

// 一侧只记录出现过的差异种类。相同项不参与拼色，目录的“不同”由子项决定。
#[derive(Clone, Copy, Default)]
pub(super) struct Marks {
    only: bool,
    changed: bool,
    problem: bool,
}

impl Marks {
    pub(super) fn include(&mut self, status: Status) {
        match status {
            Status::LeftOnly | Status::RightOnly => self.only = true,
            Status::Changed => self.changed = true,
            Status::Error | Status::Conflict => self.problem = true,
            _ => {}
        }
    }

    pub(super) fn combine(&mut self, child: Self) {
        self.only |= child.only;
        self.changed |= child.changed;
        self.problem |= child.problem;
    }

    pub(super) fn folder(self, font: f32, p: Palette) -> (AnyElement, Hsla) {
        let bands = [
            self.only.then_some(Status::LeftOnly),
            self.changed.then_some(Status::Changed),
            self.problem.then_some(Status::Error),
        ];
        let mut colors = [p.faint; 3];
        let mut count = 0;
        for status in bands.into_iter().flatten() {
            colors[count] = p.status(status);
            count += 1;
        }
        let ink = match count {
            0 => p.muted,
            1 => colors[0],
            _ => p.text,
        };
        // 小图标比同色文字更亮，灰色和深色主题保持原亮度。
        if !p.dark {
            for color in &mut colors[..count] {
                color.l = 0.53;
            }
        }
        let n = count.max(1);
        let width = (font + 3.).clamp(13., 22.);
        let icon = canvas(
            |_, _, _| (),
            move |bounds, _, w, _| {
                let b = w.pixel_snap_bounds(bounds);
                let front = Bounds::from_corners(
                    point(b.left(), w.pixel_snap(b.top() + b.size.height * 0.32)),
                    b.bottom_right(),
                );
                let tab = Bounds::new(b.origin, size(b.size.width * 0.46, b.size.height * 0.5));
                let back = Bounds::new(b.origin + point(px(0.), px(2.)), front.size);
                // 各色共用同一个文件夹轮廓，分界对齐像素，避免缩放后出现白缝。
                let mut left = b.left();
                for (i, color) in colors.into_iter().take(n).enumerate() {
                    let right = w.pixel_snap(b.left() + b.size.width * ((i + 1) as f32 / n as f32));
                    let clip = Bounds::from_corners(point(left, b.top()), point(right, b.bottom()));
                    w.with_content_mask(Some(ContentMask { bounds: clip }), |w| {
                        let shade = color.blend(black().opacity(0.20));
                        w.paint_quad(fill(tab, shade).corner_radii(px(1.5)));
                        w.paint_quad(fill(back, shade).corner_radii(px(1.5)));
                        w.paint_quad(fill(front, color).corner_radii(px(1.5)));
                    });
                    left = right;
                }
            },
        )
        .w(px(width))
        .h(px((width * 0.76).round()))
        .flex_shrink_0();
        (icon.into_any_element(), ink)
    }
}

const INDENT: f32 = 17.;

#[derive(Clone, Copy, Default)]
pub(super) struct Guides {
    depth: u8,
    following: [u8; 2],
}

impl Guides {
    // 按排好序的树从下往上看，每一位表示该层后面还有同级项。
    // 左右分别记录，空白行只让仍有后续的竖线穿过。折叠不改变同级顺序。
    pub(super) fn build(out: &mut Vec<Self>, tree: &[usize], cmp: &Comparison) {
        out.resize(cmp.rows.len(), Self::default());
        let mut following = [0u8; 2];
        for &idx in tree.iter().rev() {
            let row = &cmp.rows[idx];
            let depth = row.path.matches('/').count().min(8) as u8;
            let mask = ((1u16 << depth) - 1) as u8;
            for bits in &mut following {
                *bits &= mask;
            }
            out[idx] = Self { depth, following };
            if depth > 0 {
                for side in Side::BOTH {
                    if row.item(side).is_some() {
                        following[side.index()] |= 1 << (depth - 1);
                    }
                }
            }
        }
    }

    pub(super) fn indent(self) -> Pixels {
        px(self.depth as f32 * INDENT)
    }

    pub(super) fn paint(self, side: Side, present: bool, toggle: bool, p: Palette) -> impl IntoElement {
        let bits = self.following[side.index()];
        canvas(
            |_, _, _| (),
            move |b, _, w, _| {
                let color = p.faint.opacity(0.55);
                let mid = w.pixel_snap(b.center().y);
                let thin = px(1. / w.scale_factor());
                for level in 0..self.depth {
                    let x = w.pixel_snap(b.left() + px(7. + level as f32 * INDENT));
                    let joint = present && level + 1 == self.depth;
                    let more = bits & (1 << level) != 0;
                    if joint || more {
                        let bottom = if more { b.bottom() } else { mid };
                        w.paint_quad(fill(
                            Bounds::new(point(x, b.top()), size(thin, bottom - b.top())),
                            color,
                        ));
                    }
                    if joint {
                        let end = b.left() + self.indent() + px(if toggle { 0. } else { 16. });
                        w.paint_quad(fill(Bounds::new(point(x, mid), size(end - x, thin)), color));
                    }
                }
            },
        )
        .absolute()
        .left(px(4.))
        .top_0()
        .h_full()
        .w(self.indent() + px(16.))
    }
}
