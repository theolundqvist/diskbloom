use std::f32::consts::TAU;
use std::io::{self, Write};

use base64::{Engine, engine::general_purpose::STANDARD};

use super::paint::{BG, COLORS, Canvas, Color, INK, Rect};
use crate::model::{Entry, View};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Slot {
    ring: usize,
    index: usize,
}

pub(super) struct Segment {
    pub id: u32,
    pub family: u32,
    pub color: Color,
    source: usize,
    parent: Option<Slot>,
    start: f32,
    end: f32,
}

#[derive(Default)]
pub(super) struct Chart {
    rings: Vec<Vec<Segment>>,
    revision: usize,
}

impl Chart {
    pub fn update(&mut self, view: &View, depth: usize) {
        self.revision = self.revision.wrapping_add(1);
        self.rings.resize_with(depth, Vec::new);
        for ring in &mut self.rings {
            ring.clear();
        }
        if view.current.bytes != 0 {
            self.branch(&view.chart, None, TAU as f64 / view.current.bytes as f64);
        }
    }

    fn branch(&mut self, entries: &[Entry], parent: Option<Slot>, scale: f64) {
        let level = parent.map_or(0, |p| p.ring + 1);
        if level == self.rings.len() {
            return;
        }
        let (mut angle, end) = parent.map_or((0.0, TAU), |p| {
            let segment = self.get(p);
            (segment.start as f64, segment.end)
        });
        for (i, entry) in entries.iter().enumerate() {
            // Every level uses the same denominator. Uncharted bytes leave an open arc.
            let start = angle as f32;
            angle += entry.bytes as f64 * scale;
            let stop = (angle as f32).min(end);
            if start >= stop {
                continue;
            }
            let (family, color) = parent.map_or((entry.id, COLORS[i % COLORS.len()]), |p| {
                let segment = self.get(p);
                (segment.family, segment.color)
            });
            let slot = Slot {
                ring: level,
                index: self.rings[level].len(),
            };
            self.rings[level].push(Segment {
                id: entry.id,
                family,
                color,
                source: i,
                parent,
                start,
                end: stop,
            });
            if !entry.children.is_empty() {
                self.branch(&entry.children, Some(slot), scale);
            }
        }
    }

    pub fn get(&self, slot: Slot) -> &Segment {
        &self.rings[slot.ring][slot.index]
    }

    pub fn find(&self, id: u32) -> Option<Slot> {
        self.rings.iter().enumerate().find_map(|(ring, segments)| {
            let index = segments.iter().position(|s| s.id == id)?;
            Some(Slot { ring, index })
        })
    }

    pub fn entry<'a>(&self, view: &'a View, slot: Slot) -> &'a Entry {
        let seg = self.get(slot);
        let entries = match seg.parent {
            None => &view.chart,
            Some(p) => &self.entry(view, p).children,
        };
        &entries[seg.source]
    }

    pub fn parent<'a>(&self, view: &'a View, slot: Slot) -> &'a Entry {
        self.get(slot)
            .parent
            .map_or(&view.current, |p| self.entry(view, p))
    }

    pub fn depth(&self) -> usize {
        self.rings.len()
    }

    pub fn visible_depth(&self) -> usize {
        self.rings
            .iter()
            .take_while(|r| !r.is_empty())
            .count()
            .max(1)
    }

    pub fn first(&self) -> Option<Slot> {
        self.rings.first()?.first()?;
        Some(Slot { ring: 0, index: 0 })
    }

    pub fn next(&self, slot: Slot, delta: isize) -> Slot {
        let n = self.rings[slot.ring].len() as isize;
        let index = (slot.index as isize + delta).rem_euclid(n) as usize;
        Slot { index, ..slot }
    }

    pub fn inner(&self, slot: Slot) -> Option<Slot> {
        self.get(slot).parent
    }

    pub fn outer(&self, slot: Slot) -> Option<Slot> {
        let ring = slot.ring + 1;
        let index = self
            .rings
            .get(ring)?
            .iter()
            .position(|s| s.parent == Some(slot))?;
        Some(Slot { index, ring })
    }

    fn at(&self, level: usize, angle: f32) -> Option<Slot> {
        let segments = self.rings.get(level)?;
        let index = segments.partition_point(|s| s.end <= angle);
        (segments.get(index)?.start <= angle).then_some(Slot { ring: level, index })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Geometry {
    pub rect: Rect,
    aspect: f32,
    pub hole: f32,
    band: f32,
    radius: f32,
    pixel_scale: f32,
}

impl Geometry {
    pub fn new(mut rect: Rect, aspect: f32, pixel_scale: f32, depth: usize) -> Self {
        let w = ((rect.h as f32 * aspect).ceil() as usize).min(rect.w);
        rect.x += (rect.w - w) / 2;
        rect.w = w;
        let h = ((w as f32 / aspect).ceil() as usize).min(rect.h);
        rect.y += (rect.h - h) / 2;
        rect.h = h;
        let radius = (w as f32).min(h as f32 * aspect) * 0.49;
        let hole = (radius * 0.315).max(5.5).min(radius * 0.49);
        let band = (radius - hole) / depth as f32;
        Self {
            rect,
            aspect,
            hole,
            radius,
            band,
            pixel_scale,
        }
    }

    fn point(self, x: f32, y: f32) -> (f32, f32) {
        (
            x - self.rect.w as f32 * 0.5,
            (y - self.rect.h as f32 * 0.5) * self.aspect,
        )
    }

    fn lookup(self, chart: &Chart, x: f32, y: f32) -> Option<(Slot, f32, f32)> {
        let r2 = x * x + y * y;
        if r2 < self.hole * self.hole || r2 > self.radius * self.radius {
            return None;
        }
        let r = r2.sqrt();
        let angle = x.atan2(-y).rem_euclid(TAU);
        let slot = chart.at(((r - self.hole) / self.band) as usize, angle)?;
        Some((slot, r, angle))
    }

    pub fn hit(self, chart: &Chart, x: usize, y: usize) -> Option<super::Hit> {
        if !self.rect.contains(x, y) {
            return None;
        }
        let (dx, dy) = self.point(
            (x - self.rect.x) as f32 + 0.5,
            (y - self.rect.y) as f32 + 0.5,
        );
        if dx * dx + dy * dy < self.hole * self.hole {
            return Some(super::Hit::Up);
        }
        self.lookup(chart, dx, dy)
            .or_else(|| self.lookup(chart, dx, dy - self.aspect * 0.25))
            .or_else(|| self.lookup(chart, dx, dy + self.aspect * 0.25))
            .map(|(slot, _, _)| super::Hit::Arc(slot))
    }
}

struct Drawing<'a> {
    chart: &'a Chart,
    geometry: Geometry,
    active: Option<Slot>,
    gap: f32,
    aa: f32,
    powerline: bool,
}

impl Drawing<'_> {
    fn sample(&self, x: f32, y: f32) -> Color {
        let g = self.geometry;
        let Some((slot, r, angle)) = g.lookup(self.chart, x, y) else {
            return BG;
        };
        let seg = self.chart.get(slot);
        let within = r - g.hole - g.band * slot.ring as f32;
        let radial = within.min(g.band - within) - self.gap;
        let angular = (angle - seg.start).min(seg.end - angle) * r;
        let gap = self.gap.min((seg.end - seg.start) * r * 0.14);
        let edge = radial.min(angular - gap);
        let alpha = (edge / self.aa + 0.5).clamp(0.0, 1.0);
        if alpha == 0.0 {
            return BG;
        }
        let depth = slot.ring as f32;
        let mut strength = 1.0 / (1.0 + depth * 0.265);
        let mut color = seg.color;
        if let Some(active) = self.active {
            let focus = self.chart.get(active);
            if active == slot {
                let rim = ((self.gap * 1.35 - edge) / self.aa + 0.5).clamp(0.0, 1.0);
                color = color.mix(INK, 0.23 + rim * 0.77);
                strength = 1.0;
            } else if seg.start <= focus.start && seg.end >= focus.end {
                strength = 0.98 - depth * 0.06;
            } else if seg.family != focus.family {
                strength *= 0.64;
            } else {
                strength *= 0.90;
            }
        }
        BG.mix(color, alpha * strength)
    }

    fn block(&self, x: f32, y: f32) -> (char, Color, Color) {
        let mut rows = [[0i32; 3]; 8];
        let mut cols = [[0i32; 3]; 8];
        let mut corners = [[0i32; 3]; 4];
        let mut diagonals = [[0i32; 3]; 2];
        for (i, row) in rows.iter_mut().enumerate() {
            let py = y + (i as f32 - 3.5) * self.geometry.aspect / 8.0;
            for (j, col) in cols.iter_mut().enumerate() {
                let Color(r, g, b) = self.sample(x + (j as f32 - 3.5) / 8.0, py);
                let corner = &mut corners[(i / 4) * 2 + j / 4];
                for (k, v) in [r, g, b].into_iter().enumerate() {
                    row[k] += i32::from(v);
                    col[k] += i32::from(v);
                    corner[k] += i32::from(v);
                    if self.powerline {
                        diagonals[0][k] += i32::from(v) * (i > j) as i32;
                        diagonals[1][k] += i32::from(v) * (i + j < 7) as i32;
                    }
                }
            }
        }

        // Fit two colors to the glyph that minimizes squared error over the cell.
        let total: [i32; 3] = std::array::from_fn(|k| rows.iter().map(|r| r[k]).sum());
        let mean = |rgb: [i32; 3], n: i32| {
            let [r, g, b] = rgb.map(|v| ((v + n / 2) / n) as u8);
            Color(r, g, b)
        };
        let mut best = (' ', INK, mean(total, 64));
        let mut score = 0.0;
        let mut fit = |ch, fg: [i32; 3], n| {
            let mut separation = 0.0;
            for k in 0..3 {
                let diff = (64 * fg[k] - n * total[k]) as f32;
                separation += diff * diff;
            }
            separation /= (n * (64 - n)) as f32;
            if separation > score {
                score = separation;
                best = (
                    ch,
                    mean(fg, n),
                    mean(std::array::from_fn(|k| total[k] - fg[k]), 64 - n),
                );
            }
        };
        let mut left = [0; 3];
        let mut bottom = [0; 3];
        for i in 0..7 {
            for k in 0..3 {
                left[k] += cols[i][k];
                bottom[k] += rows[7 - i][k];
            }
            let n = (i as i32 + 1) * 8;
            fit(['▏', '▎', '▍', '▌', '▋', '▊', '▉'][i], left, n);
            fit(['▁', '▂', '▃', '▄', '▅', '▆', '▇'][i], bottom, n);
        }
        if self.powerline {
            fit('\u{e0b8}', diagonals[0], 28);
            fit('\u{e0bc}', diagonals[1], 28);
        }
        for (ch, color) in ['▘', '▝', '▖', '▗'].into_iter().zip(corners) {
            fit(ch, color, 16);
        }
        fit(
            '▚',
            std::array::from_fn(|k| corners[0][k] + corners[3][k]),
            32,
        );
        best
    }

    fn blocks(&self, cells: &mut Vec<(char, Color, Color)>) {
        cells.clear();
        let rect = self.geometry.rect;
        for row in 0..rect.h {
            for col in 0..rect.w {
                let (x, y) = self.geometry.point(col as f32 + 0.5, row as f32 + 0.5);
                cells.push(self.block(x, y));
            }
        }
    }

    fn image(&self, out: &mut Vec<u8>) -> io::Result<()> {
        let g = self.geometry;
        let rect = g.rect;
        let w = (rect.w as f32 * g.pixel_scale).round() as u32;
        let h = (rect.h as f32 * g.aspect * g.pixel_scale).round() as u32;
        let dx = rect.w as f32 / w as f32;
        let dy = rect.h as f32 / h as f32;
        let mut pixels = Vec::with_capacity((w * h * 3) as usize);
        for row in 0..h {
            for col in 0..w {
                let (x, y) = g.point((col as f32 + 0.5) * dx, (row as f32 + 0.5) * dy);
                let Color(r, g, b) = self.sample(x, y);
                pixels.extend_from_slice(&[r, g, b]);
            }
        }
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, w, h);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::NoFilter);
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        writer.write_image_data(&pixels).map_err(io::Error::other)?;
        writer.finish().map_err(io::Error::other)?;

        write!(
            out,
            "\x1b[{};{}H\x1b_Ga=T,f=100,i={},c={},r={},C=1,z=-1,",
            rect.y + 1,
            rect.x + 1,
            std::process::id(),
            rect.w,
            rect.h
        )?;
        let mut chunks = png.chunks(3072).peekable();
        let mut buf = [0; 4096];
        while let Some(chunk) = chunks.next() {
            let more = chunks.peek().is_some();
            write!(out, "q=2,m={};", u8::from(more))?;
            let len = STANDARD
                .encode_slice(chunk, &mut buf)
                .map_err(io::Error::other)?;
            out.extend_from_slice(&buf[..len]);
            out.extend_from_slice(b"\x1b\\");
            if more {
                out.extend_from_slice(b"\x1b_G");
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Renderer {
    last: Option<(usize, Geometry, Option<Slot>)>,
    blocks: Vec<(char, Color, Color)>,
    placed: bool,
}

impl Renderer {
    pub fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.placed {
            write!(out, "\x1b_Ga=d,d=I,i={},q=2\x1b\\", std::process::id())?;
            self.placed = false;
        }
        self.last = None;
        Ok(())
    }

    pub fn draw(
        &mut self,
        canvas: &mut Canvas,
        out: &mut Vec<u8>,
        chart: &Chart,
        geometry: Geometry,
        active: Option<Slot>,
    ) -> io::Result<()> {
        let key = (chart.revision, geometry, active);
        let pixels = geometry.pixel_scale > 0.0;
        if self.last != Some(key) {
            self.clear(out)?;
            let gap = if pixels {
                0.125
            } else {
                0.16_f32.min(geometry.band * 0.065)
            };
            let aa = if pixels {
                1.0 / geometry.pixel_scale
            } else {
                0.52
            };
            let drawing = Drawing {
                chart,
                geometry,
                active,
                gap,
                aa,
                powerline: !pixels
                    && std::env::var_os("DISKBLOOM_POWERLINE").is_some_and(|v| v == "1"),
            };
            if pixels {
                drawing.image(out)?;
                self.placed = true;
            } else {
                drawing.blocks(&mut self.blocks);
            }
            self.last = Some(key);
        }
        if !pixels {
            let rect = geometry.rect;
            for (i, &(ch, fg, bg)) in self.blocks.iter().enumerate() {
                canvas.block(rect.x + i % rect.w, rect.y + i / rect.w, ch, fg, bg);
            }
        }
        Ok(())
    }
}
