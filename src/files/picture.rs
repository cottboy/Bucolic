use crate::model::Side;
use anyhow::{Context, Result, ensure};
use image::{ImageReader, Limits, Rgba, RgbaImage, imageops};
use rayon::prelude::*;
use std::{
    io::Cursor,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Pair,
    Difference,
    Blend,
    Wipe,
}
#[derive(Clone, Copy)]
pub enum Transform {
    Rotate,
    FlipX,
    FlipY,
    Match,
}

#[derive(Clone)]
pub struct Pictures {
    pub single: Option<Side>,
    pub images: [Arc<RgbaImage>; 2],
    // 缓存差异图或叠加图。划分预览直接取两张原图。
    pub result: Arc<RgbaImage>,
    pub changed: u64,
    pub tolerance: u8,
    pub alpha: u8,
    pub split: f32,
    pub mode: View,
}

pub(super) fn load(bytes: &[u8]) -> Result<RgbaImage> {
    let reader = || ImageReader::new(Cursor::new(bytes)).with_guessed_format();
    let (w, h) = reader()?.into_dimensions().context("无法识别图片尺寸")?;
    ensure!(
        w > 0 && h > 0 && w as u64 * h as u64 <= 48_000_000 && w.max(h) <= 32768,
        "图片超过 4800 万像素或边长超过 32768"
    );
    let mut reader = reader()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(512 * 1024 * 1024);
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    reader.limits(limits);
    Ok(reader.decode().context("无法解码图片")?.into_rgba8())
}

impl Pictures {
    pub(super) fn single(image: RgbaImage, side: Side) -> Self {
        let image = Arc::new(image);
        Self {
            single: Some(side),
            images: [image.clone(), image.clone()],
            result: image,
            changed: 0,
            tolerance: 0,
            alpha: 50,
            split: 0.5,
            mode: View::Pair,
        }
    }

    pub fn parse(bytes: [&[u8]; 2]) -> Result<Self> {
        let (left, right) = rayon::join(|| load(bytes[0]), || load(bytes[1]));
        Self::pair(left?, right?)
    }

    pub(super) fn pair(left: RgbaImage, right: RgbaImage) -> Result<Self> {
        let mut p = Self {
            single: None,
            images: [Arc::new(left), Arc::new(right)],
            result: Arc::default(),
            changed: 0,
            tolerance: 0,
            alpha: 50,
            split: 0.5,
            mode: View::Pair,
        };
        p.process()?;
        Ok(p)
    }
    pub fn transform(&mut self, side: Side, action: Transform) -> Result<()> {
        let image = &self.images[side.index()];
        let other = &self.images[side.other().index()];
        let new = match action {
            Transform::Rotate => imageops::rotate90(image.as_ref()),
            Transform::FlipX => imageops::flip_horizontal(image.as_ref()),
            Transform::FlipY => imageops::flip_vertical(image.as_ref()),
            Transform::Match => imageops::resize(
                image.as_ref(),
                other.width(),
                other.height(),
                imageops::FilterType::Lanczos3,
            ),
        };
        self.images[side.index()] = Arc::new(new);
        self.process()
    }
    pub fn process(&mut self) -> Result<()> {
        if let Some(side) = self.single {
            let current = self.images[side.index()].clone();
            self.images[side.other().index()] = current.clone();
            self.result = current;
            return Ok(());
        }
        let [left, right] = &self.images;
        let w = left.width().max(right.width());
        let h = left.height().max(right.height());
        ensure!(u64::from(w) * u64::from(h) <= 52_000_000, "合并画布过大，请先缩小图片");
        let mut out = RgbaImage::new(w, h);
        let count = AtomicU64::new(0);
        let alpha = self.alpha.min(100) as u16;
        let tolerance = self.tolerance;
        let view = self.mode;
        out.par_chunks_mut(w as usize * 4).enumerate().for_each(|(y, row)| {
            let mut n = 0;
            for (x, v) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (x, y) = (x as u32, y as u32);
                let a = left.get_pixel_checked(x, y);
                let b = right.get_pixel_checked(x, y);
                let empty = Rgba([0, 0, 0, 0]);
                let (l, r) = (a.unwrap_or(&empty), b.unwrap_or(&empty));
                let diff = (0..4).map(|i| l[i].abs_diff(r[i])).max().unwrap_or_default();
                let changed = diff > tolerance || a.is_some() != b.is_some();
                n += u64::from(changed);
                match view {
                    View::Blend => {
                        for i in 0..4 {
                            v[i] = ((l[i] as u16 * (100 - alpha) + r[i] as u16 * alpha) / 100) as u8;
                        }
                    }
                    _ if changed => v.copy_from_slice(&[248, 90u8.saturating_sub(diff / 4), 104, 255]),
                    _ => {
                        let gray = ((l[0] as u16 * 3 + l[1] as u16 * 6 + l[2] as u16) / 10) as u8;
                        let dim = gray / 3 + 150;
                        v.copy_from_slice(&[dim, dim, dim, l[3]]);
                    }
                }
            }
            count.fetch_add(n, Relaxed);
        });
        self.changed = count.load(Relaxed);
        self.result = Arc::new(out);
        Ok(())
    }
    pub fn description(&self) -> String {
        if self.single.is_some() {
            return format!("{} × {} 像素", self.result.width(), self.result.height());
        }
        let n = u64::from(self.result.width()) * u64::from(self.result.height());
        format!(
            "{} 个像素不同  ·  {:.3}%   ·  容差 {}",
            self.changed,
            100. * self.changed as f64 / n.max(1) as f64,
            self.tolerance
        )
    }
    // 仅在导出时拼接原图。尺寸不同的部分保留透明，分界线和手柄不写入图片。
    fn wipe_image(&self) -> RgbaImage {
        let (width, height) = self.result.dimensions();
        let x = (self.split.clamp(0., 1.) * width as f32).round() as u32;
        let mut combined = RgbaImage::new(width, height);
        for (src, start, end) in [(&self.images[0], 0, x), (&self.images[1], x, width)] {
            let end = end.min(src.width());
            if start >= end {
                continue;
            }
            let range = start as usize * 4..end as usize * 4;
            let rows = src.chunks_exact(src.width() as usize * 4);
            for (from, to) in rows.zip(combined.chunks_exact_mut(width as usize * 4)) {
                to[range.clone()].copy_from_slice(&from[range.clone()]);
            }
        }
        combined
    }
    pub fn png(&self) -> Result<Vec<u8>> {
        let mut dest = Cursor::new(vec![]);
        let wipe = (self.mode == View::Wipe).then(|| self.wipe_image());
        let image = wipe.as_ref().unwrap_or(&self.result);
        image.write_to(&mut dest, image::ImageFormat::Png)?;
        Ok(dest.into_inner())
    }
}
