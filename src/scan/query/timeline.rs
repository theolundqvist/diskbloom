use super::{
    AgeMatches, Folder, Index, Listing, MAX_PAGE, MAX_SIBLINGS, Matcher, Order, Progress, Query,
    View, compare_names, top,
};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::Ordering;
use std::thread;

const RUN: usize = 512;
const MIN_SHARD: u32 = 131_072;

#[derive(Default)]
pub(super) struct Timeline {
    as_of: u64,
    complete: bool,
    examined: u32,
    term: String,
    bins: Vec<u64>,
    bands: Vec<Band>,
    cutoff: Option<(u32, Order)>,
    heap: Vec<Head>,
    total: usize,
}

struct Band {
    first: u32,
    last: u32,
    bytes: u64,
    peak: u64,
    largest: u32,
    order: Order,
    ranked: usize,
    ids: Vec<u32>,
}

impl Band {
    fn add(&mut self, index: &Index, id: u32, bytes: u64) {
        self.bytes = self.bytes.saturating_add(bytes);
        let largest = bytes > self.peak
            || (bytes == self.peak && compare_names(index, id, self.largest).is_lt());
        if largest {
            self.peak = bytes;
            self.largest = id;
        }
        let first = if self.order == Order::default() {
            largest
        } else {
            self.order.compare(index, id, self.ids[0]).is_lt()
        };
        let end = self.ids.len();
        self.ids.push(id);
        if first {
            self.ids.swap(0, end);
        }
    }

    fn reorder(&mut self, index: &Index, order: Order) {
        if self.order != order {
            let best = self
                .ids
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| order.compare(index, **a, **b))
                .unwrap()
                .0;
            self.ids.swap(0, best);
            self.order = order;
            self.ranked = 1;
        }
    }

    fn advance(&mut self, index: &Index, next: usize) {
        if next == self.ranked {
            let cmp = |&a: &u32, &b: &u32| self.order.compare(index, a, b);
            let rest = &mut self.ids[next..];
            let n = next.max(8).min(rest.len());
            if n < rest.len() {
                rest.select_nth_unstable_by(n, cmp);
            }
            rest[..n].sort_unstable_by(cmp);
            self.ranked += n;
        }
    }
}

#[derive(Clone, Copy)]
struct Head {
    band: usize,
    next: usize,
}

impl Timeline {
    pub(super) fn preview(
        &mut self,
        index: &Index,
        dir: &Folder,
        q: &Query,
        view: &mut View,
        progress: Option<&Progress>,
        listing: &mut Listing,
    ) {
        let days = q.older_than.unwrap();
        let complete = !view.scanning;
        let term = q.search.to_uppercase();
        let order = Order::parse(&q.sort);
        if self.bins.is_empty()
            || self.as_of != q.as_of
            || self.complete != complete
            || self.term != term
        {
            *self = Self {
                as_of: q.as_of,
                complete,
                term,
                bins: vec![0; 366],
                ..Self::default()
            };
        }
        if self.examined < dir.end {
            let filter = Filter {
                index,
                progress,
                as_of: self.as_of,
                complete,
                term: &self.term,
                examined: self.examined,
                order,
            };
            let batches = filter.collect(dir);
            if filter.cancelled() {
                return;
            }
            for batch in batches {
                for (sum, bytes) in self.bins.iter_mut().zip(batch.bins) {
                    *sum = sum.saturating_add(bytes);
                }
                if self.bands.is_empty() {
                    self.bands = batch.bands;
                } else {
                    self.bands.extend(batch.bands);
                }
            }
            self.examined = dir.end;
            self.cutoff = None;
        }
        if q.timeline {
            view.timeline.clone_from(&self.bins);
        }
        if self.cutoff != Some((days, order)) {
            self.heap.clear();
            self.total = 0;
            let mut bytes = 0u64;
            for (i, band) in self.bands.iter_mut().enumerate() {
                if i.is_multiple_of(2048)
                    && progress.is_some_and(|p| p.cancelled.load(Ordering::Relaxed))
                {
                    return;
                }
                if band.first <= days && days <= band.last {
                    self.total += band.ids.len();
                    bytes = bytes.saturating_add(band.bytes);
                    band.reorder(index, order);
                    self.heap.push(Head { band: i, next: 0 });
                }
            }
            let largest = if order != Order::default() && bytes != 0 {
                if self.heap.len() > MAX_SIBLINGS {
                    self.heap.select_nth_unstable_by(MAX_SIBLINGS, |a, b| {
                        let a = &self.bands[a.band];
                        let b = &self.bands[b.band];
                        b.peak
                            .cmp(&a.peak)
                            .then_with(|| compare_names(index, a.largest, b.largest))
                    });
                }
                let candidates = self
                    .heap
                    .iter()
                    .take(MAX_SIBLINGS)
                    .flat_map(|h| self.bands[h.band].ids.iter().copied());
                top(index, candidates, 1)
            } else {
                Vec::new()
            };
            for i in (0..self.heap.len() / 2).rev() {
                self.sift(index, order, i);
            }
            *listing = Listing {
                age: Some(AgeMatches {
                    before: view.modified_before.unwrap(),
                    complete,
                    bytes,
                    largest,
                }),
                order,
                revision: dir.files + dir.dirs,
                ..Listing::default()
            };
            self.cutoff = Some((days, order));
        }
        let age = listing.age.as_mut().unwrap();
        view.matched_bytes = Some(age.bytes);
        let start = q.offset.min(self.total);
        let jump = q.focus.is_some()
            || (start < self.total && start > listing.ids.len().saturating_add(MAX_PAGE));
        let end = if jump || start == self.total {
            0
        } else {
            start.saturating_add(q.limit.min(MAX_PAGE))
        };
        let needed = if order == Order::default() {
            end.max(MAX_SIBLINGS)
        } else {
            end
        };
        while listing.ids.len() < needed && !self.heap.is_empty() {
            let head = &mut self.heap[0];
            let band = &mut self.bands[head.band];
            listing.ids.push(band.ids[head.next]);
            head.next += 1;
            if head.next == band.ids.len() {
                self.heap.swap_remove(0);
            } else {
                band.advance(index, head.next);
            }
            self.sift(index, order, 0);
            listing.sorted.end = listing.ids.len();
        }
        if order == Order::default() && age.largest.is_empty() {
            age.largest.extend(listing.ids.iter().take(MAX_SIBLINGS));
        }
        if jump && !self.heap.is_empty() {
            listing.ids.reserve(self.total - listing.ids.len());
            for head in self.heap.drain(..) {
                listing
                    .ids
                    .extend_from_slice(&self.bands[head.band].ids[head.next..]);
            }
        }
        listing.page(index, dir, q, view);
        view.total = self.total;
    }

    fn sift(&mut self, index: &Index, order: Order, mut root: usize) {
        let ahead = |a: Head, b: Head| {
            let left = &self.bands[a.band];
            let right = &self.bands[b.band];
            if order == Order::default() && a.next == 0 && b.next == 0 && left.peak != right.peak {
                return left.peak > right.peak;
            }
            order
                .compare(index, left.ids[a.next], right.ids[b.next])
                .is_lt()
        };
        loop {
            let mut child = 2 * root + 1;
            if child >= self.heap.len() {
                return;
            }
            if child + 1 < self.heap.len() && ahead(self.heap[child + 1], self.heap[child]) {
                child += 1;
            }
            if !ahead(self.heap[child], self.heap[root]) {
                return;
            }
            self.heap.swap(root, child);
            root = child;
        }
    }
}

struct Filter<'a> {
    index: &'a Index,
    progress: Option<&'a Progress>,
    as_of: u64,
    complete: bool,
    term: &'a str,
    examined: u32,
    order: Order,
}

type Span = (Range<u32>, Option<u32>);

struct Batch {
    bins: [u64; 366],
    bands: Vec<Band>,
}

impl Filter<'_> {
    fn cancelled(&self) -> bool {
        self.progress
            .is_some_and(|p| p.cancelled.load(Ordering::Relaxed))
    }

    fn age(&self, modified: u64) -> u32 {
        let age = self.as_of.saturating_sub(modified).saturating_sub(1) / 86_400;
        age.min(u64::from(u32::MAX)) as u32
    }

    fn single_day(&self, dir: &Folder) -> bool {
        self.complete
            && self.term.is_empty()
            && dir.errors == 0
            && self.age(dir.oldest) == self.age(dir.modified)
    }

    fn day(&self, id: u32, child: Option<&Folder>, matcher: &mut Matcher<'_>) -> Option<u32> {
        if child.is_some_and(|d| !self.complete || d.errors != 0)
            || (!self.term.is_empty() && !matcher.matches(self.index.name(id)))
        {
            return None;
        }
        Some(self.age(self.index.modified(id)))
    }

    fn collect(&self, dir: &Folder) -> Vec<Batch> {
        let size = (dir.files + dir.dirs).min(dir.end - self.examined);
        let workers = if size <= MIN_SHARD {
            1
        } else {
            thread::available_parallelism()
                .map_or(1, usize::from)
                .min(8)
                .min(size.div_ceil(MIN_SHARD) as usize)
        };
        if workers == 1 {
            let spans: Vec<_> = dir.ranges().map(|r| (r, None)).collect();
            return vec![self.walk(&spans, u32::MAX)];
        }
        let grain = size.div_ceil(4 * workers as u32);
        let mut shards = vec![Vec::new(); workers];
        let mut shard = 0;
        let mut weight = 0;
        let mut pending = vec![(dir, None)];
        let mut matcher = Matcher {
            needle: self.term,
            ..Matcher::default()
        };
        // Split only oversized subtrees. Their own rows stay in the parent's shard.
        while let Some((parent, inherited)) = pending.pop() {
            for mut range in parent.ranges() {
                if self.cancelled() {
                    return Vec::new();
                }
                if parent.dirs == 0 {
                    range.start = range.start.max(self.examined);
                }
                while range.start < range.end {
                    let start = range.start;
                    if parent.dirs == 0 {
                        let count = (grain - weight).min(range.end - start);
                        range.start += count;
                        weight += count;
                    } else {
                        for id in range.by_ref() {
                            if id.is_multiple_of(4096) && self.cancelled() {
                                return Vec::new();
                            }
                            weight += 1;
                            if let Some(child) = self.index.folder(id)
                                && child.end > self.examined
                            {
                                let descendants = child.files + child.dirs;
                                if !self.single_day(child) {
                                    if descendants >= grain {
                                        let covered =
                                            self.day(id, Some(child), &mut matcher).or(inherited);
                                        pending.push((child, covered));
                                    } else {
                                        weight += descendants;
                                    }
                                }
                            }
                            if weight >= grain {
                                break;
                            }
                        }
                    }
                    shards[shard].push((start..range.start, inherited));
                    if weight >= grain {
                        shard = (shard + 1) % workers;
                        weight = 0;
                    }
                }
            }
        }
        thread::scope(|scope| {
            let mut results = Vec::with_capacity(workers);
            let mut handles = Vec::new();
            for spans in &shards[1..] {
                match thread::Builder::new().spawn_scoped(scope, move || self.walk(spans, grain)) {
                    Ok(handle) => handles.push(handle),
                    Err(_) => results.push(self.walk(spans, grain)),
                }
            }
            results.push(self.walk(&shards[0], grain));
            results.extend(handles.into_iter().map(|handle| handle.join().unwrap()));
            results
        })
    }

    fn walk(&self, spans: &[Span], grain: u32) -> Batch {
        let index = self.index;
        let mut batch = Batch {
            bins: [0; 366],
            bands: Vec::new(),
        };
        let mut runs = Runs::default();
        let mut matcher = Matcher {
            needle: self.term,
            ..Matcher::default()
        };
        let mut pending = Vec::new();
        let mut checked = 0u32;
        let mut remaining = 2048;
        for (span, inherited) in spans {
            pending.push((span.clone(), *inherited));
            while let Some((range, inherited)) = pending.pop() {
                for id in range {
                    if remaining == 0 {
                        if let Some(p) = self.progress {
                            if p.cancelled.load(Ordering::Relaxed) {
                                return batch;
                            }
                            p.examined.fetch_add(checked, Ordering::Relaxed);
                        }
                        checked = 0;
                        remaining = 2048;
                    }
                    remaining -= 1;
                    let child = index.folder(id);
                    let mut covered = inherited;
                    if id >= self.examined {
                        checked += 1;
                        if let Some(last) = self.day(id, child, &mut matcher) {
                            let ancestor = inherited.unwrap_or(0);
                            if last > ancestor {
                                let bytes = child.map_or_else(|| index.node(id).bytes, |d| d.bytes);
                                runs.add(&mut batch.bands, self, (ancestor + 1, last), id, bytes);
                            }
                            if let Some(dir) = child
                                && self.single_day(dir)
                            {
                                let bin = &mut batch.bins[last.min(365) as usize];
                                *bin = bin.saturating_add(dir.bytes);
                                checked += dir.files + dir.dirs;
                                continue;
                            }
                            covered = Some(last);
                        }
                        if let Some(day) = covered {
                            let bin = &mut batch.bins[day.min(365) as usize];
                            *bin = bin.saturating_add(index.node(id).bytes);
                        }
                    }
                    if let Some(d) = child
                        && d.end > self.examined
                        && d.files + d.dirs < grain
                    {
                        pending.extend(d.ranges().map(|mut r| {
                            if d.dirs == 0 {
                                r.start = r.start.max(self.examined);
                            }
                            (r, covered)
                        }));
                    }
                }
            }
        }
        if let Some(p) = self.progress {
            p.examined.fetch_add(checked, Ordering::Relaxed);
        }
        batch
    }
}

struct Runs {
    current: HashMap<(u32, u32), usize>,
    recent: [usize; 4096],
}

impl Default for Runs {
    fn default() -> Self {
        Self {
            current: HashMap::new(),
            recent: [usize::MAX; 4096],
        }
    }
}

impl Runs {
    fn add(
        &mut self,
        bands: &mut Vec<Band>,
        filter: &Filter<'_>,
        (first, last): (u32, u32),
        id: u32,
        bytes: u64,
    ) {
        let slot = (last ^ first.wrapping_mul(2_654_435_761)) as usize % self.recent.len();
        let mut pos = self.recent[slot];
        if bands
            .get(pos)
            .is_none_or(|b| b.first != first || b.last != last)
        {
            pos = *self.current.get(&(first, last)).unwrap_or(&usize::MAX);
        }
        if pos == usize::MAX || bands[pos].ids.len() == RUN {
            pos = bands.len();
            self.current.insert((first, last), pos);
            bands.push(Band {
                first,
                last,
                bytes,
                peak: bytes,
                largest: id,
                order: filter.order,
                ranked: 1,
                ids: vec![id],
            });
        } else {
            bands[pos].add(filter.index, id, bytes);
        }
        self.recent[slot] = pos;
    }
}
