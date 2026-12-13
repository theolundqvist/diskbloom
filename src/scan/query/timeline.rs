use super::{Folder, Index, MAX_PAGE, MAX_SIBLINGS, Matcher, Order, Query, View, best, top, trim};
use std::collections::HashMap;
use std::sync::atomic::Ordering;

#[derive(Default)]
pub(super) struct Timeline {
    as_of: u64,
    complete: bool,
    examined: u32,
    term: String,
    order: Order,
    bins: Vec<u64>,
    bands: HashMap<(u32, u32), Band>,
}

#[derive(Default)]
struct Band {
    count: usize,
    bytes: u64,
    rows: Vec<u32>,
    largest: Vec<u32>,
}

impl Band {
    fn add(&mut self, index: &Index, id: u32, order: Order) {
        self.count += 1;
        self.bytes = self.bytes.saturating_add(index.bytes(id));
        self.rows.push(id);
        if self.rows.len() == 2 * MAX_PAGE {
            trim(index, &mut self.rows, order, MAX_PAGE);
        }
        if order != Order::default() {
            self.largest.push(id);
            if self.largest.len() == 2 * MAX_SIBLINGS {
                trim(index, &mut self.largest, Order::default(), MAX_SIBLINGS);
            }
        }
    }
}

impl Timeline {
    pub(super) fn preview(
        &mut self,
        index: &Index,
        dir: &Folder,
        q: &Query,
        view: &mut View,
        progress: Option<&super::Progress>,
    ) -> Option<Vec<u32>> {
        let days = q.older_than?;
        let complete = !view.scanning;
        let term = q.search.to_uppercase();
        let order = Order::parse(&q.sort);
        if self.bins.is_empty()
            || self.as_of != q.as_of
            || self.complete != complete
            || self.term != term
            || self.order != order
        {
            *self = Self {
                as_of: q.as_of,
                complete,
                term,
                order,
                bins: vec![0; 366],
                ..Self::default()
            };
        }
        if self.examined < dir.end && !self.extend(index, dir, progress) {
            return None;
        }
        view.timeline.clone_from(&self.bins);
        if q.offset != 0 || q.focus.is_some() {
            return None;
        }
        let active = self
            .bands
            .iter()
            .filter_map(|(&(first, last), band)| (first <= days && days <= last).then_some(band));
        let mut bytes = 0u64;
        for band in active.clone() {
            view.total += band.count;
            bytes = bytes.saturating_add(band.bytes);
        }
        view.matched_bytes = Some(bytes);
        let rows = best(
            index,
            active.clone().flat_map(|b| b.rows.iter().copied()),
            order,
            q.limit.clamp(MAX_SIBLINGS, MAX_PAGE),
        );
        view.items = rows
            .iter()
            .take(q.limit)
            .map(|&id| index.entry(id))
            .collect();
        if order == Order::default() {
            Some(rows)
        } else {
            Some(top(
                index,
                active.flat_map(|b| b.largest.iter().copied()),
                1,
            ))
        }
    }

    fn extend(&mut self, index: &Index, dir: &Folder, progress: Option<&super::Progress>) -> bool {
        let mut matcher = Matcher {
            needle: &self.term,
            ..Matcher::default()
        };
        let mut pending = vec![(dir, None)];
        let mut examined = 0u32;
        while let Some((parent, inherited)) = pending.pop() {
            for id in parent.children() {
                if examined.is_multiple_of(2048)
                    && let Some(p) = progress
                {
                    if p.cancelled.load(Ordering::Relaxed) {
                        return false;
                    }
                    p.examined.store(examined, Ordering::Relaxed);
                }
                examined += 1;
                let child = index.folder(id);
                let mut covered = inherited;
                if id >= self.examined {
                    if child.is_none_or(|d| self.complete && d.errors == 0)
                        && (self.term.is_empty() || matcher.matches(index.name(id)))
                    {
                        let age = self
                            .as_of
                            .saturating_sub(index.modified(id))
                            .saturating_sub(1)
                            / 86_400;
                        let last = age as u32;
                        // A row appears only after its nearest matching ancestor stops covering it.
                        let first = inherited.unwrap_or(0) + 1;
                        if first <= last {
                            self.bands
                                .entry((first, last))
                                .or_default()
                                .add(index, id, self.order);
                        }
                        covered = Some(last);
                    }
                    if let Some(day) = covered {
                        let bin = &mut self.bins[day.min(365) as usize];
                        *bin = bin.saturating_add(index.node(id).bytes);
                    }
                }
                if let Some(d) = child
                    && d.end > self.examined
                {
                    pending.push((d, covered));
                }
            }
        }
        self.examined = dir.end;
        true
    }
}
