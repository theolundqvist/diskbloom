use super::{CAPACITY, Disk, Entry, Query, Session, TimelinePreview, View};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::io;

const DAY: u64 = 86_400;

fn matches(name: &str, needle: &str) -> bool {
    needle.is_empty()
        || if name.is_ascii() {
            name.as_bytes()
                .windows(needle.len())
                .any(|s| s.eq_ignore_ascii_case(needle.as_bytes()))
        } else {
            name.to_uppercase().contains(needle)
        }
}

struct Band {
    id: u32,
    covered_through: u64,
    last: u64,
}

pub(super) struct Filter {
    root: u32,
    revision: u32,
    search: String,
    bins: Vec<u64>,
    bands: Vec<Band>,
}

impl Filter {
    fn new(disk: &Disk, root: u32, search: &str, now: u64) -> Self {
        let mut filter = Self {
            root,
            revision: disk.revision,
            search: search.to_owned(),
            bins: vec![0; 366],
            bands: Vec::new(),
        };
        filter.visit(disk, root, &search.to_uppercase(), now, None);
        filter
            .bands
            .sort_unstable_by(|a, b| disk.compare(a.id, b.id, "size"));
        filter
    }

    fn visit(&mut self, disk: &Disk, parent: u32, needle: &str, now: u64, inherited: Option<u64>) {
        for &id in &disk.node(parent).members {
            let node = disk.node(id);
            let mut band = inherited;
            if matches(&node.entry.name, needle) {
                let last = now.saturating_sub(node.entry.modified).saturating_sub(1) / DAY;
                let covered_through = inherited.unwrap_or(0);
                if last > covered_through {
                    self.bands.push(Band {
                        id,
                        covered_through,
                        last,
                    });
                }
                band = Some(last);
            }
            // Charge each allocation once, to its closest matching ancestor or itself.
            if let Some(day) = band {
                self.bins[day.min(365) as usize] += node.own;
            }
            if node.entry.dir {
                self.visit(disk, id, needle, now, band);
            }
        }
    }

    fn rows(&self, disk: &Disk, days: u32, view: &mut View) -> Vec<u32> {
        let days = u64::from(days);
        let mut bytes = 0;
        let mut ids = Vec::new();
        for band in &self.bands {
            if band.covered_through < days && days <= band.last {
                ids.push(band.id);
                bytes += disk.entry(band.id).bytes;
            }
        }
        view.matched_bytes = Some(bytes);
        ids
    }
}

impl Disk {
    pub(super) fn compare(&self, a: u32, b: u32, field: &str) -> Ordering {
        let left = self.entry(a);
        let right = self.entry(b);
        let order = match field {
            "name" => Ordering::Equal,
            "modified" => right.modified.cmp(&left.modified),
            "files" => right.files.cmp(&left.files),
            _ => right.bytes.cmp(&left.bytes),
        };
        order.then_with(|| {
            let (mut l, mut r) = (a, b);
            while l != r {
                let next = self.entry(l).name.cmp(&self.entry(r).name);
                if next != Ordering::Equal {
                    return next;
                }
                if l == 0 || r == 0 {
                    return l.cmp(&r);
                }
                l = self.node(l).parent;
                r = self.node(r).parent;
            }
            a.cmp(&b)
        })
    }

    fn search(&self, parent: u32, needle: &str, ids: &mut Vec<u32>) {
        for &id in &self.node(parent).members {
            let entry = self.entry(id);
            if matches(&entry.name, needle) {
                ids.push(id);
            }
            if entry.dir {
                self.search(id, needle, ids);
            }
        }
    }

    fn chart(&self, ids: &[u32], depth: usize, minimum: u64, cutoff: u64) -> Vec<Entry> {
        ids.iter()
            .take(128)
            .take_while(|&&id| self.entry(id).bytes >= cutoff)
            .map(|&id| {
                let mut entry = self.entry(id).clone();
                if depth > 1 && entry.dir && entry.bytes >= minimum {
                    entry.children =
                        self.chart(&self.node(id).members, depth - 1, minimum, minimum);
                }
                entry
            })
            .collect()
    }
}

impl Session {
    pub fn view(&mut self, q: &Query) -> io::Result<Option<View>> {
        debug_assert!(q.depth == 0 || q.valid());
        let disk = self.disk.borrow();
        let Some(id) = disk.visible(q.id) else {
            return Ok(None);
        };
        let root = disk.entry(0);
        let mut view = View {
            current: disk.entry(id).clone(),
            modified_before: q
                .older_than
                .map(|days| self.as_of.saturating_sub(u64::from(days) * DAY)),
            scanned: root.files + root.dirs,
            capacity: CAPACITY,
            available: CAPACITY - root.bytes,
            started_at: self.as_of,
            indexed_from: root.path.clone(),
            ..View::default()
        };
        let mut cursor = id;
        while cursor != 0 {
            cursor = disk.node(cursor).parent;
            view.ancestors.push(disk.entry(cursor).clone());
        }
        view.ancestors.reverse();
        if !view.current.dir {
            return Ok(Some(view));
        }
        let members = disk.node(id).members.as_slice();
        let mut rows =
            if let Some(days) = q.older_than {
                if self.filter.as_ref().is_none_or(|f| {
                    f.root != id || f.search != q.search || f.revision != disk.revision
                }) {
                    self.filter = Some(Filter::new(&disk, id, &q.search, self.as_of));
                }
                let filter = self.filter.as_ref().unwrap();
                if q.timeline {
                    view.timeline.clone_from(&filter.bins);
                }
                Cow::Owned(filter.rows(&disk, days, &mut view))
            } else if !q.search.is_empty() {
                let mut ids = Vec::new();
                disk.search(id, &q.search.to_uppercase(), &mut ids);
                Cow::Owned(ids)
            } else {
                Cow::Borrowed(members)
            };
        let bytes = view.matched_bytes.unwrap_or(view.current.bytes);
        if q.depth > 0 && bytes > 0 {
            let roots = if q.older_than.is_some() {
                &rows[..]
            } else {
                members
            };
            view.chart = disk.chart(roots, q.depth.min(6), bytes.div_ceil(360), 1);
        }
        if q.sort != "size" || (q.older_than.is_none() && !q.search.is_empty()) {
            let field = q.sort.strip_prefix('-').unwrap_or(&q.sort);
            let reverse = q.sort.starts_with('-');
            rows.to_mut().sort_unstable_by(|&a, &b| {
                let order = disk.compare(a, b, field);
                if reverse { order.reverse() } else { order }
            });
        }
        view.total = rows.len();
        view.offset = q
            .focus
            .and_then(|focus| rows.iter().position(|&id| id == focus))
            .map_or(q.offset, |i| i - i % q.limit);
        let start = view.offset.min(rows.len());
        let end = (start + q.limit.min(500)).min(rows.len());
        view.items = disk.entries(&rows[start..end]);
        Ok(Some(view))
    }

    pub fn timeline(&mut self, q: &Query) -> io::Result<TimelinePreview> {
        Ok(TimelinePreview::Ready(self.view(q)?.map(Box::new)))
    }

    pub fn cancel_timeline(&mut self) -> io::Result<()> {
        self.filter = None;
        Ok(())
    }
}
