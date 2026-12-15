use std::f32::consts::TAU;
use std::io::{self, Write};

#[cfg(not(target_arch = "wasm32"))]
use base64::{Engine, engine::general_purpose::STANDARD};

use super::motion::{Motion, Phase, Wave, ease};
use super::paint::{BG, COLORS, Canvas, Color, INK, Rect};
use crate::model::{Entry, View};

#[path = "zoom.rs"]
mod zoom;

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
    original: (f32, f32),
    selected: bool,
    removed: (f32, f32),
}

impl Segment {
    fn tone(&self, level: usize, active: Option<&Self>, rim: f32) -> (Color, f32) {
        let depth = level as f32;
        let mut strength = 1.0 / (1.0 + depth * 0.265);
        if let Some(focus) = active {
            if self.id == focus.id {
                return (self.color.mix(INK, 0.23 + rim * 0.77), 1.0);
            } else if self.start <= focus.start && self.end >= focus.end {
                strength = 0.98 - depth * 0.06;
            } else if self.family != focus.family {
                strength *= 0.64;
            } else {
                strength *= 0.90;
            }
        }
        (self.color, strength)
    }
}

#[derive(Default)]
pub(super) struct Chart {
    rings: Vec<Vec<Segment>>,
    revision: usize,
    current: u32,
    zoom: Option<zoom::Zoom>,
    removed: f32,
    wave: Wave,
    cell_wave: bool,
    palette: std::collections::HashMap<String, Color>,
}

impl Chart {
    pub(super) fn depart(&mut self) -> Self {
        Self {
            rings: std::mem::take(&mut self.rings),
            current: self.current,
            zoom: self.zoom.take(),
            ..Self::default()
        }
    }

    pub(super) fn zooming(&self) -> bool {
        self.zoom.is_some()
    }

    pub(super) fn settle(&mut self) {
        if self.zoom.take().is_some() {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(super) fn has_plot(&self) -> bool {
        self.zooming() || self.first().is_some()
    }

    pub fn update(&mut self, view: &View, depth: usize) {
        self.zoom = None;
        self.revision = self.revision.wrapping_add(1);
        self.current = view.current.id;
        self.rings.resize_with(depth, Vec::new);
        for ring in &mut self.rings {
            ring.clear();
        }
        let total = view.matched_bytes.unwrap_or(view.current.bytes);
        if total != 0 {
            self.branch(&view.chart, None, TAU as f64 / total as f64);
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
            let (family, color) = parent.map_or_else(
                || {
                    (
                        entry.id,
                        self.palette
                            .get(&entry.path)
                            .copied()
                            .unwrap_or(COLORS[i % COLORS.len()]),
                    )
                },
                |p| {
                    let segment = self.get(p);
                    (segment.family, segment.color)
                },
            );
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
                original: (start, stop),
                selected: false,
                removed: (0.0, 0.0),
            });
            if !entry.children.is_empty() {
                self.branch(&entry.children, Some(slot), scale);
            }
        }
    }

    pub(super) fn highlight(&mut self, ids: &[u32]) {
        let all = ids.contains(&self.current);
        for i in 0..self.rings.len() {
            let (inner, rings) = self.rings.split_at_mut(i);
            for seg in &mut rings[0] {
                seg.selected = all
                    || ids.contains(&seg.id)
                    || seg.parent.is_some_and(|p| inner[p.ring][p.index].selected);
            }
        }
    }

    pub(super) fn prepare_reflow(&mut self, v: &View) -> Option<Self> {
        let mut spans = Vec::new();
        for seg in self.rings.iter().flatten() {
            if seg.selected && seg.parent.is_none_or(|p| !self.get(p).selected) {
                spans.push(seg.original);
            }
        }
        if spans.is_empty() {
            return None;
        }
        let removed_before = |x: f32| spans.iter().map(|(a, b)| (x - a).clamp(0.0, b - a)).sum();
        for seg in self.rings.iter_mut().flatten() {
            seg.removed = (removed_before(seg.start), removed_before(seg.end));
        }
        self.palette.clear();
        if let Some(first) = self.rings.first() {
            self.palette.extend(
                first
                    .iter()
                    .map(|s| (v.chart[s.source].path.clone(), s.color)),
            );
        }
        Some(Self {
            rings: std::mem::take(&mut self.rings),
            revision: self.revision,
            removed: spans.iter().map(|(a, b)| b - a).sum(),
            ..Self::default()
        })
    }

    pub(super) fn live_slot(&self, slot: Slot, live: &Self) -> Option<Slot> {
        let segment = self.get(slot);
        if segment.selected {
            return None;
        }
        live.find(segment.id)
    }

    pub(super) fn animate(&mut self, m: &Motion) {
        if let Some(zoom) = &mut self.zoom {
            if m.phase != Phase::Still || !zoom.step() {
                self.zoom = None;
            }
            self.revision = self.revision.wrapping_add(1);
        }
        let w = m.wave();
        let cell_wave = w.phase != Phase::Still && !m.reduced();
        if self.wave == w && self.cell_wave == cell_wave {
            return;
        }
        self.wave = w;
        self.cell_wave = cell_wave;
        self.revision = self.revision.wrapping_add(1);
        if w.phase == Phase::Done {
            let t = ease((w.t - 0.18) / 0.82);
            let scale = if self.removed >= TAU - 0.001 {
                1.0
            } else {
                TAU / (TAU - t * self.removed)
            };
            for seg in self.rings.iter_mut().flatten() {
                seg.start = (seg.original.0 - t * seg.removed.0) * scale;
                seg.end = (seg.original.1 - t * seg.removed.1) * scale;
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

    fn polar(self, x: f32, y: f32) -> Option<(f32, f32)> {
        let r2 = x * x + y * y;
        if r2 < self.hole * self.hole || r2 > self.radius * self.radius {
            return None;
        }
        Some((r2.sqrt(), x.atan2(-y).rem_euclid(TAU)))
    }

    fn lookup(self, chart: &Chart, x: f32, y: f32) -> Option<(Slot, f32, f32)> {
        let (r, angle) = self.polar(x, y)?;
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
        if let Some(zoom) = &chart.zoom {
            return chart.find(zoom.hit(self, dx, dy)?).map(super::Hit::Arc);
        }
        self.lookup(chart, dx, dy)
            .or_else(|| self.lookup(chart, dx, dy - self.aspect * 0.25))
            .or_else(|| self.lookup(chart, dx, dy + self.aspect * 0.25))
            .map(|(slot, _, _)| super::Hit::Arc(slot))
    }
}

const QUADRANTS: [char; 4] = ['▘', '▝', '▖', '▗'];

struct Drawing<'a> {
    chart: &'a Chart,
    geometry: Geometry,
    active: Option<Slot>,
    gap: f32,
    aa: f32,
}

impl<'a> Drawing<'a> {
    fn new(chart: &'a Chart, geometry: Geometry, active: Option<Slot>) -> Self {
        let (gap, aa) = if geometry.pixel_scale > 0.0 {
            (0.125, 1.0 / geometry.pixel_scale)
        } else {
            (0.12_f32.min(geometry.band * 0.055), 0.86)
        };
        Self {
            chart,
            geometry,
            active,
            gap,
            aa,
        }
    }

    fn sample(&self, x: f32, y: f32) -> Color {
        let g = self.geometry;
        if let Some(zoom) = &self.chart.zoom {
            return zoom.sample(g, x, y, self.gap, self.aa);
        }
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
        let rim = if self.active == Some(slot) && g.pixel_scale > 0.0 {
            ((self.gap * 1.35 - edge) / self.aa + 0.5).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (mut color, mut strength) =
            seg.tone(slot.ring, self.active.map(|s| self.chart.get(s)), rim);
        let w = self.chart.wave;
        if w.phase != Phase::Still {
            let depth = (r - g.hole) / (g.radius - g.hole);
            if seg.selected {
                let warm = Color(255, 97, 118).mix(Color(255, 185, 114), 0.70 * (1.0 - depth));
                let hot = Color(255, 243, 210);
                let crest = |d: f32, width: f32| (1.0 - d.abs() / width).clamp(0.0, 1.0).powi(2);
                match w.phase {
                    Phase::Pick | Phase::Undo => {
                        let head = if w.phase == Phase::Pick {
                            w.t
                        } else {
                            1.0 - w.t
                        };
                        let dist = depth - 1.42 * head + 0.21;
                        let glow = crest(dist, 0.42);
                        color = color.mix(INK, 0.68 * glow);
                        strength += (1.08 - strength) * glow;
                    }
                    Phase::Review | Phase::Cancel => {
                        let q = if w.phase == Phase::Cancel {
                            1.0 - w.t
                        } else {
                            w.t
                        };
                        let dist = depth - 1.45 * q + 0.22;
                        let tint = (0.5 - dist * 3.0).clamp(0.0, 1.0);
                        color = color.mix(warm, tint).mix(hot, crest(dist, 0.25));
                        strength += tint * (0.99 - depth * 0.25 - strength);
                    }
                    Phase::Drain => {
                        let d = 1.0 - w.t - depth;
                        let glow = crest(d, 0.14);
                        color = warm.mix(hot, glow);
                        let lit = (0.5 + d * 24.0).clamp(0.0, 1.0);
                        strength = (0.23 + lit * 0.77) * (1.0 - depth * 0.27) + 0.70 * glow;
                    }
                    Phase::Done => {
                        strength = (1.0 - w.t * 3.0).max(0.0) * 0.46;
                        color = warm;
                    }
                    _ => {}
                }
            } else if matches!(w.phase, Phase::Review | Phase::Drain | Phase::Cancel) {
                let dim = match w.phase {
                    Phase::Review => w.t,
                    Phase::Cancel => 1.0 - w.t,
                    _ => 1.0,
                };
                strength += dim * (0.42 / (1.0 + depth * 0.8) - strength);
            } else if w.phase == Phase::Done {
                let front = (depth - 1.5 * w.t + 0.24).abs();
                let glow = (1.0 - front * 2.9).clamp(0.0, 1.0).powi(2);
                strength = (0.42 + 0.58 * ease(w.t * 1.6)) / (1.0 + depth * 0.68);
                color = color.mix(INK, glow * 0.53);
            }
        }
        BG.mix(color, (alpha * strength).min(1.0))
    }

    fn block(&self, x: f32, y: f32) -> (char, Color, Color) {
        let mut rows = [[0i32; 3]; 8];
        let mut cols = [[0i32; 3]; 8];
        let mut corners = [[0i32; 3]; 4];
        for (i, row) in rows.iter_mut().enumerate() {
            let py = y + (i as f32 - 3.5) * self.geometry.aspect / 8.0;
            for (j, col) in cols.iter_mut().enumerate() {
                let Color(r, g, b) = self.sample(x + (j as f32 - 3.5) / 8.0, py);
                let corner = &mut corners[(i / 4) * 2 + j / 4];
                for (k, v) in [r, g, b].into_iter().enumerate() {
                    row[k] += i32::from(v);
                    col[k] += i32::from(v);
                    corner[k] += i32::from(v);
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
        for (ch, color) in QUADRANTS.into_iter().zip(corners) {
            fit(ch, color, 16);
        }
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

    fn cell_strength(&self, x: f32, y: f32) -> f32 {
        let Wave { phase, t } = self.chart.wave;
        let g = self.geometry;
        let depth = (x.hypot(y) - g.hole) / (g.radius - g.hole);
        let crest = |center: f32| ease((0.28 - (center - depth).abs()) / 0.11);
        let (selected, rest) = match phase {
            Phase::Pick => (crest(t * 1.48 - 0.24), 0.0),
            Phase::Undo => (crest(1.24 - t * 1.48), 0.0),
            Phase::Review => (ease((1.5 * t - 0.2 - depth) * 6.0), 0.0),
            Phase::Drain => (1.0, 0.0),
            Phase::Cancel => (ease((1.5 * (1.0 - t) - 0.2 - depth) * 6.0), 0.0),
            Phase::Done => (ease((0.48 - t) * 5.0), crest(t * 1.58 - 0.29)),
            Phase::Still => return 0.0,
        };
        if selected == rest {
            return rest;
        }
        // Sample near the corners too so a narrow sector can light its cell.
        let touches = |dx, dy| {
            g.lookup(self.chart, x + dx, y + dy * g.aspect)
                .is_some_and(|(slot, _, _)| self.chart.get(slot).selected)
        };
        if touches(0.0, 0.0)
            || touches(-0.45, -0.43)
            || touches(-0.45, 0.43)
            || touches(0.45, -0.43)
            || touches(0.45, 0.43)
        {
            selected
        } else {
            rest
        }
    }
}

fn block_pixel((ch, fg, bg): (char, Color, Color), x: f32, y: f32, w: f32, h: f32) -> Color {
    let coverage = match ch {
        ' ' => return bg,
        '▁'..='▇' => y + 1.0 - h * (0x2588 - ch as u32) as f32 / 8.0,
        '▉'..='▏' => w * (0x2590 - ch as u32) as f32 / 8.0 - x,
        _ => {
            let i = usize::from(y >= h * 0.5) * 2 + usize::from(x >= w * 0.5);
            return if QUADRANTS[i] == ch { fg } else { bg };
        }
    };
    bg.mix(fg, coverage.clamp(0.0, 1.0))
}

const CHANNELS: usize = if cfg!(target_arch = "wasm32") { 4 } else { 3 };

#[derive(Default)]
struct Image {
    pixels: Vec<[u8; CHANNELS]>,
    width: usize,
    height: usize,
    #[cfg(not(target_arch = "wasm32"))]
    png: Vec<u8>,
}

impl Image {
    fn render(&mut self, drawing: &Drawing<'_>) {
        let g = drawing.geometry;
        let rect = g.rect;
        let w = (rect.w as f32 * g.pixel_scale).round() as usize;
        let h = (rect.h as f32 * g.aspect * g.pixel_scale).round() as usize;
        self.width = w;
        self.height = h;
        self.pixels.resize(w * h, [255; CHANNELS]);
        let dx = rect.w as f32 / w as f32;
        let dy = rect.h as f32 / h as f32;
        let sharp = |col: usize, row: usize| {
            let (x, y) = g.point((col as f32 + 0.5) * dx, (row as f32 + 0.5) * dy);
            drawing.sample(x, y)
        };
        let rgb = |pixel: &mut [u8; CHANNELS], Color(r, g, b)| {
            pixel[0] = r;
            pixel[1] = g;
            pixel[2] = b;
        };
        if !drawing.chart.cell_wave {
            for (row, line) in self.pixels.chunks_exact_mut(w).enumerate() {
                for (col, pixel) in line.iter_mut().enumerate() {
                    rgb(pixel, sharp(col, row));
                }
            }
            return;
        }

        let text = Drawing::new(
            drawing.chart,
            Geometry {
                pixel_scale: 0.0,
                ..g
            },
            drawing.active,
        );
        for row in 0..rect.h {
            let y0 = row * h / rect.h;
            let y1 = (row + 1) * h / rect.h;
            for col in 0..rect.w {
                let x0 = col * w / rect.w;
                let x1 = (col + 1) * w / rect.w;
                let (x, y) = g.point(col as f32 + 0.5, row as f32 + 0.5);
                let strength = drawing.cell_strength(x, y);
                let tile = (strength > 0.0).then(|| text.block(x, y));
                for py in y0..y1 {
                    let line = &mut self.pixels[py * w + x0..py * w + x1];
                    for (u, pixel) in line.iter_mut().enumerate() {
                        let color = if let Some(block) = tile {
                            let cell = block_pixel(
                                block,
                                u as f32,
                                (py - y0) as f32,
                                (x1 - x0) as f32,
                                (y1 - y0) as f32,
                            );
                            if strength >= 1.0 {
                                cell
                            } else {
                                sharp(x0 + u, py).mix(cell, strength)
                            }
                        } else {
                            sharp(x0 + u, py)
                        };
                        rgb(pixel, color);
                    }
                }
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn present(&self, rect: Rect) {
        // The host reads RGBA in place before the next render can resize it.
        unsafe {
            crate::host::pixels(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                self.pixels.as_flattened().as_ptr(),
                self.width,
                self.height,
            );
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn present(&mut self, rect: Rect, out: &mut Vec<u8>) -> io::Result<()> {
        self.png.clear();
        let mut encoder = png::Encoder::new(&mut self.png, self.width as u32, self.height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::NoFilter);
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        writer
            .write_image_data(self.pixels.as_flattened())
            .map_err(io::Error::other)?;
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
        let mut chunks = self.png.chunks(3072).peekable();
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
    last: Option<(usize, Geometry, Option<Slot>, bool)>,
    blocks: Vec<(char, Color, Color)>,
    image: Image,
    #[cfg(target_arch = "wasm32")]
    sectors: Vec<[f32; 6]>,
}

impl Renderer {
    pub fn clear(&mut self, _out: &mut impl Write) -> io::Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        if self.last.is_some_and(|(_, g, _, _)| g.pixel_scale > 0.0) {
            write!(_out, "\x1b_Ga=d,d=I,i={},q=2\x1b\\", std::process::id())?;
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
        let key = (
            chart.revision,
            geometry,
            active,
            chart.wave.phase == Phase::Done,
        );
        let pixels = geometry.pixel_scale > 0.0;
        #[cfg(target_arch = "wasm32")]
        if pixels && let Some(zoom) = &chart.zoom {
            zoom.present(geometry, &mut self.sectors);
            self.last = None;
            return Ok(());
        }
        if self.last != Some(key) {
            self.clear(out)?;
            let drawing = Drawing::new(chart, geometry, active);
            if pixels {
                self.image.render(&drawing);
                #[cfg(not(target_arch = "wasm32"))]
                self.image.present(geometry.rect, out)?;
            } else {
                drawing.blocks(&mut self.blocks);
            }
            self.last = Some(key);
        }
        let rect = geometry.rect;
        if pixels {
            #[cfg(target_arch = "wasm32")]
            self.image.present(rect);
        } else {
            for (i, &(ch, fg, bg)) in self.blocks.iter().enumerate() {
                canvas.block(rect.x + i % rect.w, rect.y + i / rect.w, ch, fg, bg);
            }
        }
        Ok(())
    }
}
