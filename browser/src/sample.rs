#[path = "sample/cleanup.rs"]
pub(crate) mod cleanup;
#[path = "sample/query.rs"]
mod query;

use crate::model::{Entry, Query, View};
use serde::Deserialize;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io;
use std::rc::Rc;

const CAPACITY: u64 = 1_000_000_000;
const MAX_MARKS: usize = 500;

pub(crate) use crate::{State, TimelinePreview};

#[derive(Deserialize)]
struct Sample(String, u64, u64, #[serde(default)] Option<Vec<Sample>>);

struct Node {
    entry: Entry,
    parent: u32,
    own: u64,
    edited: u64,
    members: Vec<u32>,
    removed: bool,
}

#[derive(Default)]
struct Disk {
    nodes: Vec<Node>,
    marks: Vec<u32>,
    revision: u32,
    receipt: Option<cleanup::Receipt>,
}

impl Disk {
    fn node(&self, id: u32) -> &Node {
        &self.nodes[id as usize]
    }

    fn entry(&self, id: u32) -> &Entry {
        &self.node(id).entry
    }

    fn index(&mut self, sample: Sample, parent: u32, now: u64) -> u32 {
        let Sample(name, blocks, age, children) = sample;
        let id = self.nodes.len() as u32;
        let base = if id == 0 {
            ""
        } else {
            &self.entry(parent).path
        };
        let path = format!("{base}/{name}");
        let own = blocks * 512;
        let edited = now.saturating_sub(age);
        self.nodes.push(Node {
            entry: Entry {
                id,
                name,
                path,
                dir: children.is_some(),
                bytes: own,
                modified: edited,
                ..Entry::default()
            },
            parent,
            own,
            edited,
            members: Vec::new(),
            removed: false,
        });
        if let Some(children) = children {
            let members = children
                .into_iter()
                .map(|child| self.index(child, id, now))
                .collect();
            self.summarize(id, members);
        }
        id
    }

    fn summarize(&mut self, id: u32, mut members: Vec<u32>) {
        let node = self.node(id);
        let mut bytes = node.own;
        let mut modified = node.edited;
        let mut files = 0;
        let mut dirs = 0;
        for &child in &members {
            let entry = self.entry(child);
            bytes += entry.bytes;
            modified = modified.max(entry.modified);
            files += entry.files + u64::from(!entry.dir);
            dirs += entry.dirs + u64::from(entry.dir);
        }
        members.sort_unstable_by(|&a, &b| self.compare(a, b, "size"));
        let node = &mut self.nodes[id as usize];
        node.members = members;
        node.entry.bytes = bytes;
        node.entry.modified = modified;
        node.entry.files = files;
        node.entry.dirs = dirs;
    }

    fn visible(&self, mut id: u32) -> Option<u32> {
        self.nodes.get(id as usize)?;
        let mut cursor = id;
        while cursor != 0 {
            let node = self.node(cursor);
            if node.removed {
                id = node.parent;
            }
            cursor = node.parent;
        }
        Some(id)
    }

    fn resolve(&self, path: &[u8]) -> Option<u32> {
        let mut id = 0;
        if !path.is_empty() {
            for name in path.split(|&b| b == b'/') {
                id = *self
                    .node(id)
                    .members
                    .iter()
                    .find(|&&child| self.entry(child).name.as_bytes() == name)?;
            }
        }
        Some(id)
    }

    fn normalize(&self, ids: &mut Vec<u32>) {
        if ids.len() < 2 {
            return;
        }
        let selected: BTreeSet<_> = ids.iter().copied().collect();
        let mut seen = BTreeSet::new();
        ids.retain(|&id| {
            let mut cursor = id;
            while cursor != 0 {
                cursor = self.node(cursor).parent;
                if selected.contains(&cursor) {
                    return false;
                }
            }
            seen.insert(id)
        });
    }

    fn selected(&self, ids: &mut Vec<u32>) -> io::Result<()> {
        if ids.iter().any(|&id| self.visible(id) != Some(id)) {
            return Err(io::Error::other("Item no longer in this map"));
        }
        self.normalize(ids);
        Ok(())
    }

    fn entries(&self, ids: &[u32]) -> Vec<Entry> {
        ids.iter().map(|&id| self.entry(id).clone()).collect()
    }

    fn paths(&self, ids: &[u32]) -> String {
        let mut text = String::new();
        for &id in ids {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&self.entry(id).path);
        }
        text
    }
}

pub struct Session {
    disk: Rc<RefCell<Disk>>,
    as_of: u64,
    refresh_at: Option<u64>,
    filter: Option<query::Filter>,
}

impl Session {
    pub fn new() -> Self {
        let as_of = unix_time();
        let sample =
            serde_json::from_str(include_str!("sample/disk.json")).expect("Invalid sample disk");
        let mut disk = Disk::default();
        disk.index(sample, 0, as_of);
        Self {
            disk: Rc::new(RefCell::new(disk)),
            as_of,
            refresh_at: None,
            filter: None,
        }
    }

    pub fn manager(&self) -> Option<&'static str> {
        None
    }

    pub fn reveal(&mut self, _: u32) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "No desktop in the sample",
        ))
    }

    pub fn copy_paths(&mut self, mut ids: Vec<u32>) -> io::Result<&'static str> {
        let disk = self.disk.borrow();
        disk.selected(&mut ids)?;
        if ids.is_empty() {
            return Err(io::Error::other("No path selected"));
        }
        crate::copy_text(&disk.paths(&ids));
        Ok("Select and copy the sample path text")
    }

    pub fn resolve(&mut self, paths: Vec<Vec<u8>>) -> io::Result<Vec<Option<u32>>> {
        let disk = self.disk.borrow();
        Ok(paths.iter().map(|path| disk.resolve(path)).collect())
    }

    pub fn collect(&mut self, mut ids: Vec<u32>) -> io::Result<Vec<Entry>> {
        let disk = self.disk.borrow();
        ids.retain(|&id| disk.visible(id) == Some(id));
        disk.normalize(&mut ids);
        Ok(disk.entries(&ids))
    }

    pub fn saved(&mut self) -> io::Result<Vec<Entry>> {
        let disk = self.disk.borrow();
        Ok(disk.entries(&disk.marks))
    }

    pub fn save_visible(&mut self, ids: Vec<u32>) -> io::Result<Vec<Entry>> {
        self.save(ids)
    }

    pub fn save(&mut self, mut ids: Vec<u32>) -> io::Result<Vec<Entry>> {
        let mut disk = self.disk.borrow_mut();
        if ids.contains(&0) {
            return Err(io::Error::other(format!(
                "Protected: {}",
                disk.entry(0).path
            )));
        }
        disk.selected(&mut ids)?;
        if ids.len() > MAX_MARKS {
            return Err(io::Error::other("Collector full · 500 paths max"));
        }
        disk.marks = ids;
        Ok(disk.entries(&disk.marks))
    }

    pub fn as_of(&self) -> u64 {
        self.as_of
    }

    pub fn refresh(&mut self) -> io::Result<State> {
        self.refresh_at = Some(unix_time());
        self.status()
    }

    pub fn status(&mut self) -> io::Result<State> {
        Ok(if self.refresh_at.is_some() {
            State::Updated
        } else {
            State::Ready
        })
    }

    pub fn latest(&mut self) -> io::Result<State> {
        if let Some(now) = self.refresh_at.take() {
            self.as_of = now;
            self.filter = None;
        }
        self.status()
    }
}

pub fn stale(view: &View) -> bool {
    !view.scanning && unix_time().saturating_sub(view.started_at) >= 900
}

pub fn unix_time() -> u64 {
    crate::unix_seconds()
}
