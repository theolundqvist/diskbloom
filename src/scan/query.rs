use super::{Folder, Index, append_display};
use crate::model::{Entry, Query, View};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Range;

const MAX_SIBLINGS: usize = 128;
const MAX_DEPTH: usize = 6;
const MAX_PAGE: usize = 500;

#[derive(Default)]
pub(super) struct Cache {
    root: u32,
    listing: Listing,
    chart: HashMap<u32, Largest>,
}

#[derive(Default)]
struct Listing {
    term: String,
    examined: u32,
    ids: Vec<u32>,
    order: Order,
    revision: u32,
    sorted: Range<usize>,
}

struct Largest {
    revision: u32,
    minimum: u64,
    ids: Vec<u32>,
}

impl Cache {
    pub fn fill(&mut self, index: &Index, dir: &Folder, q: &Query, view: &mut View) {
        if self.root != q.id {
            *self = Self {
                root: q.id,
                ..Self::default()
            };
        }
        self.listing.fill(index, dir, q, view);
        if q.depth == 0 || view.current.bytes == 0 {
            return;
        }
        let listing = &self.listing;
        let prefix = (listing.term.is_empty()
            && listing.order == Order::default()
            && listing.sorted.start == 0
            && listing.sorted.end >= MAX_SIBLINGS.min(listing.ids.len()))
        .then_some(listing.ids.as_slice());
        let mut chart = Chart {
            index,
            cache: &mut self.chart,
            minimum: view.current.bytes.div_ceil(360),
        };
        view.chart = chart.children(&view.current, q.depth.min(MAX_DEPTH), 1, prefix);
    }
}

impl Listing {
    fn fill(&mut self, index: &Index, dir: &Folder, q: &Query, view: &mut View) {
        let term = q.search.to_uppercase();
        let mut matcher = Matcher {
            needle: &term,
            ..Matcher::default()
        };
        let end = if term.is_empty() {
            dir.children
        } else {
            dir.end
        };
        if self.examined > end || term != self.term {
            if self.examined <= end && !self.term.is_empty() && term.contains(&self.term) {
                self.ids.retain(|&id| matcher.matches(index.name(id)));
            } else {
                self.ids.clear();
                self.examined = 0;
            }
            self.sorted = 0..0;
        }
        if self.examined < end {
            if term.is_empty() {
                self.ids.extend(dir.children().skip(self.examined as usize));
            } else if q.id == 0 {
                self.ids.extend(
                    (self.examined.max(1)..end).filter(|&id| matcher.matches(index.name(id))),
                );
            } else {
                // Concurrent branches interleave. Only revisit folders with new descendants.
                let mut pending = vec![dir];
                while let Some(parent) = pending.pop() {
                    for id in parent.children() {
                        if id >= self.examined && matcher.matches(index.name(id)) {
                            self.ids.push(id);
                        }
                        if let Some(child) = index.folder(id)
                            && child.end > self.examined
                        {
                            pending.push(child);
                        }
                    }
                }
            }
            self.examined = end;
            self.sorted = 0..0;
        }
        self.term = term;
        let order = Order::parse(&q.sort);
        let revision = dir.files + dir.dirs;
        if order != self.order || (order.recursive() && self.revision != revision) {
            self.sorted = 0..0;
        }
        self.order = order;
        self.revision = revision;
        view.total = self.ids.len();
        let start = q.offset.min(view.total);
        let end = start.saturating_add(q.limit.min(MAX_PAGE)).min(view.total);
        if start == end {
            return;
        }
        if self.sorted.start > start || self.sorted.end < end {
            // Partition to a window around the page; no need to order millions of
            // non-visible matches. Keep some slack for keyboard scrolling.
            let window = start.saturating_sub(128)..end.saturating_add(128).min(view.total);
            let cmp = |&a: &u32, &b: &u32| order.compare(index, a, b);
            if window.end < self.ids.len() {
                self.ids.select_nth_unstable_by(window.end, cmp);
            }
            if window.start > 0 {
                self.ids[..window.end].select_nth_unstable_by(window.start, cmp);
            }
            self.ids[window.clone()].sort_unstable_by(cmp);
            self.sorted = window;
        }
        view.items = self.ids[start..end]
            .iter()
            .map(|&id| {
                if self.term.is_empty() {
                    index.entry_under(id, &view.current.path)
                } else {
                    index.entry(id)
                }
            })
            .collect();
    }
}

#[derive(Default)]
struct Matcher<'a> {
    needle: &'a str,
    display: String,
    folded: String,
}

impl Matcher<'_> {
    fn matches(&mut self, bytes: &[u8]) -> bool {
        if bytes.iter().all(|b| (b' '..=b'~').contains(b)) {
            let needle = self.needle.as_bytes();
            return bytes.windows(needle.len()).any(|s| {
                s[0].to_ascii_uppercase() == needle[0] && s[1..].eq_ignore_ascii_case(&needle[1..])
            });
        }
        self.display.clear();
        append_display(&mut self.display, bytes);
        self.folded.clear();
        self.folded
            .extend(self.display.chars().flat_map(char::to_uppercase));
        self.folded.contains(self.needle)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Field {
    #[default]
    Size,
    Name,
    Modified,
    Files,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Order {
    field: Field,
    reverse: bool,
}

impl Order {
    fn parse(name: &str) -> Self {
        let (reverse, key) = match name.strip_prefix('-') {
            Some(key) => (true, key),
            None => (false, name),
        };
        let field = match key {
            "name" => Field::Name,
            "modified" => Field::Modified,
            "files" => Field::Files,
            _ => Field::Size,
        };
        Self { field, reverse }
    }

    fn recursive(self) -> bool {
        matches!(self.field, Field::Size | Field::Files)
    }

    fn compare(self, index: &Index, a: u32, b: u32) -> Ordering {
        let primary = match self.field {
            Field::Size => index.bytes(b).cmp(&index.bytes(a)),
            Field::Name => Ordering::Equal,
            Field::Modified => index.node(b).modified.cmp(&index.node(a).modified),
            Field::Files => {
                let files = |id| index.folder(id).map_or(0, |d| d.files);
                files(b).cmp(&files(a))
            }
        };
        let order = primary.then_with(|| compare_names(index, a, b));
        if self.reverse { order.reverse() } else { order }
    }
}

fn compare_names(index: &Index, a: u32, b: u32) -> Ordering {
    let (mut left, mut right) = (a, b);
    while left != right {
        let order = index.name(left).cmp(index.name(right));
        if order != Ordering::Equal {
            return order;
        }
        if left == 0 || right == 0 {
            return left.cmp(&right);
        }
        left = index.node(left).parent;
        right = index.node(right).parent;
    }
    a.cmp(&b)
}

struct Chart<'a> {
    index: &'a Index,
    cache: &'a mut HashMap<u32, Largest>,
    minimum: u64,
}

impl Chart<'_> {
    fn children(
        &mut self,
        parent: &Entry,
        depth: usize,
        min: u64,
        prefix: Option<&[u32]>,
    ) -> Vec<Entry> {
        let index = self.index;
        let dir = index.folder(parent.id).unwrap();
        if dir.children == 0 {
            return Vec::new();
        }
        let small;
        let ids = if let Some(prefix) = prefix {
            prefix
        } else if dir.children as usize <= MAX_SIBLINGS {
            small = largest(index, dir, min);
            &small.ids
        } else {
            let revision = dir.files + dir.dirs;
            let cached = self
                .cache
                .entry(parent.id)
                .or_insert_with(|| largest(index, dir, min));
            if cached.revision != revision || cached.minimum > min {
                *cached = largest(index, dir, min);
            }
            &cached.ids
        };
        let mut children: Vec<_> = ids
            .iter()
            .take(MAX_SIBLINGS)
            .take_while(|&&id| index.bytes(id) >= min)
            .map(|&id| index.entry_under(id, &parent.path))
            .collect();
        if depth > 1 {
            // Use one angular scale for the entire tree. A deep slice may not
            // expand to fill its ancestors' unlisted or unallocated space.
            for child in &mut children {
                if child.dir && child.bytes >= self.minimum {
                    child.children = self.children(child, depth - 1, self.minimum, None);
                }
            }
        }
        children
    }
}

fn largest(index: &Index, dir: &Folder, min: u64) -> Largest {
    let cmp = |&a: &u32, &b: &u32| Order::default().compare(index, a, b);
    let mut ids = Vec::new();
    for id in dir.children() {
        if index.bytes(id) < min {
            continue;
        }
        ids.push(id);
        if ids.len() == 4 * MAX_SIBLINGS {
            ids.select_nth_unstable_by(MAX_SIBLINGS, cmp);
            ids.truncate(MAX_SIBLINGS);
        }
    }
    if ids.len() > MAX_SIBLINGS {
        ids.select_nth_unstable_by(MAX_SIBLINGS, cmp);
        ids.truncate(MAX_SIBLINGS);
    }
    ids.sort_unstable_by(cmp);
    Largest {
        revision: dir.files + dir.dirs,
        minimum: min,
        ids,
    }
}
