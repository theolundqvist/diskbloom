use super::{BG, Chart, Color, Geometry, INK, Segment, Slot, TAU, View, ease};
use crate::tui::Instant;

const SECONDS: f32 = 0.64;

#[derive(Clone, Copy)]
struct Pose {
    start: f32,
    end: f32,
    fill: Color,
    rim: Color,
}

impl Pose {
    fn original(seg: &Segment, level: usize, active: Option<&Segment>) -> Self {
        let (color, strength) = seg.tone(level, active, 0.0);
        let fill = BG.mix(color, strength);
        let rim = if active.is_some_and(|s| s.id == seg.id) {
            INK
        } else {
            fill
        };
        Self {
            start: seg.start,
            end: seg.end,
            fill,
            rim,
        }
    }

    fn mix(self, other: Self, sweep: f32, tint: f32) -> Self {
        Self {
            start: self.start + (other.start - self.start) * sweep,
            end: self.end + (other.end - self.end) * sweep,
            fill: self.fill.mix(other.fill, tint),
            rim: self.rim.mix(other.rim, tint),
        }
    }
}

struct Arc {
    outer_id: Option<u32>,
    inner_id: Option<u32>,
    outside: Pose,
    inside: Pose,
    pose: Pose,
}

pub(super) struct Zoom {
    return_to: Option<u32>,
    inward: bool,
    started: Instant,
    origin: f32,
    position: f32,
    step_out: f32,
    step_in: f32,
    levels: usize,
    lift: f32,
    pitch: f32,
    rings: Vec<Vec<Arc>>,
}

impl Chart {
    pub(in crate::tui) fn zoom_from(
        &mut self,
        mut old: Self,
        old_focus: Option<Slot>,
        focus: Option<Slot>,
        scopes: Option<(&View, &View)>,
    ) {
        let reverse = old.zoom.take();
        let anchor = |chart: &Self, target, views: Option<(&View, &View)>| {
            let id = match views {
                None => target,
                Some((outer, inner)) => {
                    outer
                        .chart
                        .iter()
                        .find(|e| e.path == inner.current.path)?
                        .id
                }
            };
            chart.find(id)
        };
        let (outer, inner, slot, active, inward) =
            if let Some(slot) = anchor(&old, self.current, scopes) {
                (&old, &*self, slot, focus, true)
            } else if let Some(slot) = anchor(self, old.current, scopes.map(|(a, b)| (b, a))) {
                (&*self, &old, slot, old_focus, false)
            } else {
                return;
            };
        let return_to = scopes.is_none().then_some(old.current);
        self.zoom = Some(
            if let Some(mut zoom) = reverse
                && zoom.inward != inward
                && zoom.return_to == scopes.is_none().then_some(self.current)
            {
                zoom.return_to = return_to;
                zoom.origin = zoom.position;
                zoom.inward = inward;
                zoom.started = Instant::now();
                zoom
            } else {
                Zoom::new(outer, inner, slot, active, inward, return_to)
            },
        );
    }
}

impl Zoom {
    fn new(
        outer: &Chart,
        inner: &Chart,
        slot: Slot,
        focus: Option<Slot>,
        inward: bool,
        return_to: Option<u32>,
    ) -> Self {
        let anchor = outer.get(slot);
        let active = focus.map(|s| inner.get(s));
        let levels = slot.ring + 1;
        let outside = outer.visible_depth();
        let inside = inner.visible_depth();
        let mut rings = Vec::with_capacity(outside.max(levels + inside));
        let project = |angle| anchor.start + (anchor.end - anchor.start) * (angle / TAU);
        // Both directions use parent coordinates. The selected ring slides under the center.
        for level in 0..outside.max(levels + inside) {
            let old = outer.rings.get(level).map_or(&[][..], Vec::as_slice);
            let exiting = |seg: &Segment| {
                let outside = Pose::original(seg, level, Some(anchor));
                let before = seg.end <= anchor.start;
                let after = seg.start >= anchor.end;
                let fill = if before || after { BG } else { seg.color };
                let inside = Pose {
                    start: if after { TAU } else { 0.0 },
                    end: if before { 0.0 } else { TAU },
                    fill,
                    rim: fill,
                };
                Arc {
                    outer_id: Some(seg.id),
                    inner_id: None,
                    outside,
                    inside,
                    pose: outside,
                }
            };
            let Some(depth) = level.checked_sub(levels) else {
                rings.push(old.iter().map(exiting).collect());
                continue;
            };
            let incoming = inner.rings.get(depth).map_or(&[][..], Vec::as_slice);
            let left = old.partition_point(|s| s.end <= anchor.start);
            let right = old.partition_point(|s| s.start < anchor.end);
            let mut ring = Vec::with_capacity(left + incoming.len() + old.len() - right);
            ring.extend(old[..left].iter().map(exiting));
            let mut src = old[left..right].iter().peekable();
            for seg in incoming {
                let start = project(seg.start);
                let end = project(seg.end);
                let original = src.next_if(|s| {
                    if return_to.is_some() {
                        s.id == seg.id
                    } else {
                        let middle = (start + end) * 0.5;
                        s.start <= middle && middle < s.end
                    }
                });
                let outside = original.map_or(
                    Pose {
                        start,
                        end,
                        fill: BG,
                        rim: BG,
                    },
                    |s| Pose::original(s, level, Some(anchor)),
                );
                ring.push(Arc {
                    outer_id: original.map(|s| s.id),
                    inner_id: Some(seg.id),
                    outside,
                    inside: Pose::original(seg, depth, active),
                    pose: outside,
                });
            }
            ring.extend(old[right..].iter().map(exiting));
            rings.push(ring);
        }
        let origin = if inward { 0.0 } else { 1.0 };
        Self {
            return_to,
            inward,
            started: Instant::now(),
            origin,
            position: origin,
            step_out: 1.0 / outside as f32,
            step_in: 1.0 / inside as f32,
            levels,
            lift: 0.0,
            pitch: 0.0,
            rings,
        }
    }

    pub(super) fn step(&mut self) -> bool {
        let delta = self.started.elapsed().as_secs_f32() / SECONDS;
        let t = self.origin + if self.inward { delta } else { -delta };
        if !(0.0..=1.0).contains(&t) {
            return false;
        }
        self.position = t;
        let sweep = ease(t / 0.70);
        let push = ease((t - 0.29) / 0.71);
        self.pitch = self.step_out + (self.step_in - self.step_out) * push;
        self.lift = self.levels as f32 * self.step_in * push;
        for (i, ring) in self.rings.iter_mut().enumerate() {
            let tint = if i < self.levels {
                sweep
            } else {
                ease((t - 0.26 - 0.043 * (i - self.levels) as f32) / 0.50)
            };
            for seg in ring {
                seg.pose = seg.outside.mix(seg.inside, sweep, tint);
            }
        }
        true
    }

    fn at(&self, g: Geometry, x: f32, y: f32) -> Option<(&Arc, f32, f32, f32)> {
        let (r, theta) = g.polar(x, y)?;
        let span = g.radius - g.hole;
        let band = span * self.pitch;
        let dist = r - g.hole + self.lift * span;
        let level = (dist / band) as usize;
        let ring = self.rings.get(level)?;
        let arc = ring.get(ring.partition_point(|a| a.pose.end <= theta))?;
        let pose = arc.pose;
        if theta < pose.start {
            return None;
        }
        let local = dist - level as f32 * band;
        let radial = local.min(band - local).min(r - g.hole).min(g.radius - r);
        let angular = (theta - pose.start).min(pose.end - theta) * r;
        Some((arc, radial, angular, (pose.end - pose.start) * r))
    }

    pub(super) fn hit(&self, g: Geometry, x: f32, y: f32) -> Option<u32> {
        let (arc, ..) = self.at(g, x, y)?;
        if self.inward {
            arc.inner_id
        } else {
            arc.outer_id
        }
    }

    pub(super) fn sample(&self, g: Geometry, x: f32, y: f32, gap: f32, aa: f32) -> Color {
        let Some((arc, radial, angular, width)) = self.at(g, x, y) else {
            return BG;
        };
        let edge = (radial - gap).min(angular - gap.min(width * 0.14));
        let alpha = (edge / aa + 0.5).clamp(0.0, 1.0);
        let pose = arc.pose;
        let rim = if g.pixel_scale > 0.0 {
            ((gap * 1.35 - edge) / aa + 0.25).clamp(0., 1.)
        } else {
            0.0
        };
        BG.mix(pose.fill.mix(pose.rim, rim), alpha)
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn present(&self, g: Geometry, arcs: &mut Vec<[f32; 6]>) {
        let rgb = |Color(r, g, b)| u32::from_be_bytes([0, r, g, b]) as f32;
        let span = g.radius - g.hole;
        arcs.clear();
        for (i, ring) in self.rings.iter().enumerate() {
            let at = g.hole + span * (i as f32 * self.pitch - self.lift);
            let inner = at.max(g.hole) + 0.125;
            let outer = (at + self.pitch * span).min(g.radius) - 0.125;
            if inner >= outer {
                continue;
            }
            for arc in ring {
                let p = arc.pose;
                if p.start < p.end {
                    arcs.push([inner, outer, p.start, p.end, rgb(p.fill), rgb(p.rim)]);
                }
            }
        }
        let r = g.rect;
        unsafe {
            crate::host::sectors(r.x, r.y, r.w, r.h, arcs.as_flattened().as_ptr(), arcs.len())
        };
    }
}
