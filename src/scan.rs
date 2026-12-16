pub(crate) mod cleanup;
mod os;
mod query;
mod walk;

use crate::model::{Entry, Query, View};
use std::collections::HashSet;
use std::fmt::Write;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

pub struct Scan {
    shared: Arc<Shared>,
    cache: Mutex<query::Cache>,
    pub(crate) preview: Mutex<crate::session::Preview>,
    started: Instant,
    started_at: u64,
    mount: os::Mount,
    capacity: u64,
    available: u64,
}

struct Shared {
    index: RwLock<Index>,
    cancelled: AtomicBool,
}

#[derive(Default)]
pub(crate) struct Progress {
    pub examined: AtomicU32,
    pub cancelled: AtomicBool,
}

#[derive(Default)]
pub(crate) struct Viewer {
    cache: query::Cache,
    pub progress: Arc<Progress>,
}

pub fn identity(path: &Path) -> io::Result<(u64, u64)> {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let meta = os::stat(libc::AT_FDCWD, &path)?;
    Ok(index_identity(&meta))
}

fn index_identity(meta: &os::Metadata) -> (u64, u64) {
    let mut hash = DefaultHasher::new();
    meta.mount.hash(&mut hash);
    (hash.finish(), meta.inode)
}

pub(crate) use os::Stamp;

pub(crate) struct CheckedRoot {
    fd: std::os::fd::OwnedFd,
    mount: os::Mount,
}

impl CheckedRoot {
    pub fn open(path: &Path, identity: (u64, u64)) -> io::Result<Self> {
        let fd = os::open_root(path)?;
        let meta = os::metadata(&fd)?;
        if index_identity(&meta) != identity {
            return Err(io::Error::other("scan root replaced; reopen DuBetter"));
        }
        Ok(Self {
            fd,
            mount: meta.mount,
        })
    }

    pub fn space(&self) -> io::Result<(u64, u64)> {
        os::space(&self.fd)
    }

    pub fn stamp(&self, relative: &[u8]) -> io::Result<Stamp> {
        os::stamp(&self.fd, self.mount, relative)
    }
}

impl Scan {
    pub fn start(root: PathBuf) -> io::Result<Self> {
        let started = Instant::now();
        let started_at = crate::session::unix_time();
        let fd = os::open_root(&root)?;
        let meta = os::metadata(&fd)?;
        let mount = meta.mount;
        let (capacity, available) = os::space(&fd)?;
        let mut index = Index {
            root: display(root.as_os_str().as_bytes()),
            ..Index::default()
        };
        let name = root.file_name().unwrap_or(root.as_os_str());
        index.push(0, name.as_bytes(), &meta);
        let shared = Arc::new(Shared {
            index: RwLock::new(index),
            cancelled: AtomicBool::new(false),
        });
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("dubetter-scan".into())
            .spawn(move || {
                walk::scan(&worker, fd, meta);
                worker.index.write().unwrap().elapsed = Some(started.elapsed());
            })?;
        Ok(Self {
            shared,
            cache: Mutex::default(),
            preview: Mutex::default(),
            started,
            started_at,
            mount,
            capacity,
            available,
        })
    }

    pub(crate) fn without<'a>(&self, paths: impl Iterator<Item = &'a [u8]>) -> Self {
        let mut index = self.shared.index.read().unwrap().clone();
        let mut groups = std::collections::BTreeMap::new();
        for path in paths {
            let mut parts = path.rsplitn(2, |&b| b == b'/');
            let name = parts.next().unwrap();
            let parent = parts.next().unwrap_or_default();
            groups
                .entry(parent)
                .or_insert_with(HashSet::new)
                .insert(name);
        }
        for (parent, names) in groups {
            if let Some(id) = index.lookup(0, parent) {
                index.detach(id, &names);
            }
        }
        Self {
            shared: Arc::new(Shared {
                index: RwLock::new(index),
                cancelled: AtomicBool::new(false),
            }),
            cache: Mutex::default(),
            preview: Mutex::default(),
            started: self.started,
            started_at: self.started_at,
            mount: self.mount,
            capacity: self.capacity,
            available: self.available,
        }
    }

    pub fn complete(&self) -> bool {
        self.shared.index.read().unwrap().elapsed.is_some()
    }

    pub fn scope(&self, relative: &[u8], identity: (u64, u64)) -> Option<u32> {
        let mut hash = DefaultHasher::new();
        self.mount.hash(&mut hash);
        if hash.finish() != identity.0 {
            return None;
        }
        let index = self.shared.index.read().unwrap();
        let id = index.lookup(0, relative)?;
        (index.folder(id)?.inode == identity.1).then_some(id)
    }

    pub fn resolve(&self, scope: u32, paths: &[Vec<u8>]) -> Vec<Option<u32>> {
        let index = self.shared.index.read().unwrap().clone();
        paths
            .iter()
            .map(|path| {
                index
                    .lookup(scope, path)
                    .map(|id| if id == scope { 0 } else { id })
            })
            .collect()
    }

    pub fn selected(&self, scope: u32, mut ids: Vec<u32>) -> Option<Vec<(Entry, Vec<u8>)>> {
        let index = self.shared.index.read().unwrap();
        if ids
            .iter()
            .any(|&id| id != 0 && (id == scope || !index.under(id, scope)))
        {
            return None;
        }
        drop(index);
        let entries = self.scoped_collect(scope, &mut ids);
        let index = self.shared.index.read().unwrap();
        let mut items = Vec::with_capacity(entries.len());
        let mut names = Vec::new();
        for entry in entries {
            names.clear();
            let mut id = entry.id;
            while id != 0 && id != scope {
                names.push(index.name(id));
                id = index.node(id).parent;
            }
            names.reverse();
            items.push((entry, names.join(&b'/')));
        }
        Some(items)
    }

    pub fn scoped_view(&self, scope: u32, q: &mut Query) -> Option<View> {
        self.scoped_view_with(scope, q, None)
    }

    pub(crate) fn scoped_view_with(
        &self,
        scope: u32,
        q: &mut Query,
        viewer: Option<&mut Viewer>,
    ) -> Option<View> {
        {
            let index = self.shared.index.read().unwrap();
            if q.id == 0 {
                q.id = scope;
            } else if !index.under(q.id, scope) {
                return None;
            }
            q.id = index.visible_parent(q.id, scope);
        }
        let mut view = self.render(q, viewer)?;
        if scope == 0 {
            return Some(view);
        }
        if let Some(i) = view.ancestors.iter().position(|e| e.id == scope) {
            view.ancestors.drain(..i);
        } else {
            view.ancestors.clear();
        }
        let root = view.ancestors.first_mut().unwrap_or(&mut view.current);
        root.id = 0;
        view.scanned = root.files + root.dirs;
        Some(view)
    }

    pub fn scoped_collect(&self, scope: u32, ids: &mut Vec<u32>) -> Vec<Entry> {
        if scope == 0 {
            return self.collect(ids);
        }
        let index = self.shared.index.read().unwrap();
        ids.retain_mut(|id| {
            if *id == 0 {
                *id = scope;
            }
            index.under(*id, scope)
        });
        drop(index);
        let mut entries = self.collect(ids);
        for entry in &mut entries {
            if entry.id == scope {
                entry.id = 0;
            }
        }
        entries
    }

    #[cfg(test)]
    pub fn view(&self, q: &Query) -> Option<View> {
        self.render(q, None)
    }

    fn render(&self, q: &Query, viewer: Option<&mut Viewer>) -> Option<View> {
        // Only copy page references under the lock. A long search never holds up publishing.
        let index = self.shared.index.read().unwrap().clone();
        if q.id >= index.len {
            return None;
        }
        let mut lineage = Vec::new();
        let mut id = q.id;
        while id != 0 {
            lineage.push(id);
            id = index.node(id).parent;
        }
        let mut ancestors = Vec::with_capacity(lineage.len());
        let mut current = index.entry_under(0, "");
        for id in lineage.into_iter().rev() {
            let next = index.entry_under(id, &current.path);
            ancestors.push(current);
            current = next;
        }
        let mut view = View {
            current,
            ancestors,
            modified_before: q
                .older_than
                .map(|days| q.as_of.saturating_sub(u64::from(days) * 86_400)),
            started_at: self.started_at,
            indexed_from: index.root.clone(),
            scanning: index.elapsed.is_none(),
            scanned: u64::from(index.len - 1),
            capacity: self.capacity,
            available: self.available,
            elapsed_ms: index
                .elapsed
                .unwrap_or_else(|| self.started.elapsed())
                .as_millis() as u64,
            ..View::default()
        };
        if let Some(dir) = index.folder(q.id) {
            if let Some(viewer) = viewer {
                viewer
                    .cache
                    .fill(&index, dir, q, &mut view, Some(&viewer.progress));
            } else {
                let mut cache = std::mem::take(&mut *self.cache.lock().unwrap());
                cache.fill(&index, dir, q, &mut view, None);
                *self.cache.lock().unwrap() = cache;
            }
        }
        Some(view)
    }

    pub fn collect(&self, ids: &[u32]) -> Vec<Entry> {
        if ids.is_empty() {
            return Vec::new();
        }
        let index = self.shared.index.read().unwrap().clone();
        let selected: HashSet<_> = ids.iter().copied().collect();
        let mut seen = HashSet::with_capacity(selected.len());
        let mut result = Vec::new();
        'items: for &id in ids {
            if id >= index.len || !seen.insert(id) || index.visible_parent(id, 0) != id {
                continue;
            }
            let mut parent = id;
            while parent != 0 {
                parent = index.node(parent).parent;
                if selected.contains(&parent) {
                    continue 'items;
                }
            }
            result.push(index.entry(id));
        }
        result
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.shared.cancelled.store(true, Ordering::Relaxed);
    }
}

const NODES: usize = 4096;
const FOLDERS: usize = 512;
const FILE: u32 = u32::MAX;

#[derive(Clone, Default)]
struct Index {
    root: String,
    pages: Vec<Arc<Page>>,
    folders: Vec<Arc<Vec<Folder>>>,
    len: u32,
    folder_count: u32,
    detached: Arc<HashSet<u32>>,
    elapsed: Option<Duration>,
}

#[derive(Clone)]
struct Page {
    nodes: Vec<Node>,
    names: Vec<u8>,
}

#[derive(Clone)]
struct Node {
    bytes: u64,
    modified: u64,
    parent: u32,
    folder: u32,
    name: Range<u32>,
}

#[derive(Clone, Default)]
struct Folder {
    inode: u64,
    modified: u64,
    oldest: u64,
    bytes: u64,
    errors: u64,
    first: Range<u32>,
    more: Option<Arc<Vec<Range<u32>>>>,
    children: u32,
    files: u32,
    dirs: u32,
    end: u32,
}

impl Folder {
    fn append(&mut self, range: Range<u32>) {
        if range.is_empty() {
            return;
        }
        if self.children == 0 {
            self.first = range.clone();
        } else if self.more.is_none() && self.first.end == range.start {
            self.first.end = range.end;
        } else {
            Arc::make_mut(self.more.get_or_insert_with(Arc::default)).push(range.clone());
        }
        self.children += range.end - range.start;
    }

    fn ranges(&self) -> impl Iterator<Item = Range<u32>> + '_ {
        std::iter::once(self.first.clone())
            .chain(self.more.iter().flat_map(|ranges| ranges.iter().cloned()))
    }

    fn children(&self) -> impl Iterator<Item = u32> + '_ {
        self.ranges().flatten()
    }
}

impl Index {
    fn visible_parent(&self, mut id: u32, scope: u32) -> u32 {
        if !self.detached.is_empty() {
            let mut cursor = id;
            while cursor != scope {
                let parent = self.node(cursor).parent;
                if self.detached.contains(&cursor) {
                    id = parent;
                }
                cursor = parent;
            }
        }
        id
    }

    fn detach(&mut self, mut parent: u32, names: &HashSet<&[u8]>) {
        let Some(folder) = self.folder(parent) else {
            return;
        };
        let mut kept = Folder::default();
        let mut run = 0..0;
        let mut removed = Vec::with_capacity(names.len());
        let (mut bytes, mut files, mut dirs, mut errors) = (0, 0, 0, 0);
        for id in folder.children() {
            if names.contains(self.name(id)) {
                removed.push(id);
                bytes += self.bytes(id);
                if let Some(child) = self.folder(id) {
                    files += child.files;
                    dirs += child.dirs + 1;
                    errors += child.errors;
                } else {
                    files += 1;
                }
            } else if run.end == id {
                run.end += 1;
            } else {
                kept.append(run);
                run = id..id + 1;
            }
        }
        kept.append(run);
        if removed.is_empty() {
            return;
        }
        Arc::make_mut(&mut self.detached).extend(removed);
        let folder = self.folder_mut(parent);
        folder.first = kept.first;
        folder.more = kept.more;
        folder.children = kept.children;
        loop {
            let folder = self.folder_mut(parent);
            folder.bytes -= bytes;
            folder.files -= files;
            folder.dirs -= dirs;
            folder.errors -= errors;
            if parent == 0 {
                break;
            }
            parent = self.node(parent).parent;
        }
    }

    fn lookup(&self, mut id: u32, relative: &[u8]) -> Option<u32> {
        if !relative.is_empty() {
            for name in relative.split(|c| *c == b'/') {
                id = self
                    .folder(id)?
                    .children()
                    .find(|&child| self.name(child) == name)?;
            }
        }
        Some(id)
    }

    fn under(&self, mut id: u32, scope: u32) -> bool {
        if id >= self.len {
            return false;
        }
        while id > scope {
            id = self.node(id).parent;
        }
        id == scope
    }

    fn modified(&self, id: u32) -> u64 {
        self.folder(id)
            .map_or_else(|| self.node(id).modified, |d| d.modified)
    }

    fn push(&mut self, parent: u32, name: &[u8], meta: &os::Metadata) {
        let mut folder = FILE;
        if meta.dir {
            folder = self.folder_count;
            if (folder as usize).is_multiple_of(FOLDERS) {
                self.folders.push(Arc::new(Vec::with_capacity(FOLDERS)));
            }
            Arc::make_mut(self.folders.last_mut().unwrap()).push(Folder {
                inode: meta.inode,
                modified: meta.modified,
                oldest: meta.modified,
                bytes: meta.bytes,
                ..Folder::default()
            });
            self.folder_count += 1;
        }
        if (self.len as usize).is_multiple_of(NODES) {
            self.pages.push(Arc::new(Page {
                nodes: Vec::with_capacity(NODES),
                names: Vec::new(),
            }));
        }
        let page = Arc::make_mut(self.pages.last_mut().unwrap());
        let start = page.names.len() as u32;
        page.names.extend_from_slice(name);
        page.nodes.push(Node {
            bytes: meta.bytes,
            modified: meta.modified,
            parent,
            folder,
            name: start..page.names.len() as u32,
        });
        self.len += 1;
    }

    fn node(&self, id: u32) -> &Node {
        &self.pages[id as usize / NODES].nodes[id as usize % NODES]
    }

    fn name(&self, id: u32) -> &[u8] {
        let page = &self.pages[id as usize / NODES];
        let range = &page.nodes[id as usize % NODES].name;
        &page.names[range.start as usize..range.end as usize]
    }

    fn folder(&self, id: u32) -> Option<&Folder> {
        let slot = self.node(id).folder;
        (slot != FILE).then(|| &self.folders[slot as usize / FOLDERS][slot as usize % FOLDERS])
    }

    fn folder_mut(&mut self, id: u32) -> &mut Folder {
        let slot = self.node(id).folder as usize;
        &mut Arc::make_mut(&mut self.folders[slot / FOLDERS])[slot % FOLDERS]
    }

    fn bytes(&self, id: u32) -> u64 {
        self.folder(id)
            .map_or_else(|| self.node(id).bytes, |d| d.bytes)
    }

    fn entry_under(&self, id: u32, parent: &str) -> Entry {
        let name = display(self.name(id));
        let path = if id == 0 {
            self.root.clone()
        } else {
            let mut path = String::with_capacity(parent.len() + 1 + name.len());
            path.push_str(parent);
            if !parent.ends_with('/') {
                path.push('/');
            }
            path.push_str(&name);
            path
        };
        let folder = self.folder(id);
        Entry {
            id,
            name,
            path,
            dir: folder.is_some(),
            bytes: self.bytes(id),
            files: folder.map_or(0, |f| u64::from(f.files)),
            dirs: folder.map_or(0, |f| u64::from(f.dirs)),
            modified: self.modified(id),
            errors: folder.map_or(0, |f| f.errors),
            children: Vec::new(),
        }
    }

    fn entry(&self, id: u32) -> Entry {
        let mut ancestors = Vec::new();
        let mut parent = self.node(id).parent;
        while parent != 0 {
            ancestors.push(parent);
            parent = self.node(parent).parent;
        }
        if ancestors.is_empty() {
            return self.entry_under(id, &self.root);
        }
        let mut path = self.root.clone();
        for ancestor in ancestors.into_iter().rev() {
            if !path.ends_with('/') {
                path.push('/');
            }
            append_display(&mut path, self.name(ancestor));
        }
        self.entry_under(id, &path)
    }
}

pub(crate) fn display(bytes: &[u8]) -> String {
    let mut name = String::with_capacity(bytes.len());
    append_display(&mut name, bytes);
    name
}

fn append_display(out: &mut String, bytes: &[u8]) {
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            if c.is_control()
                || matches!(
                    c,
                    '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
            {
                out.extend(c.escape_default());
            } else {
                out.push(c);
            }
        }
        for byte in chunk.invalid() {
            write!(out, "\\x{byte:02x}").unwrap();
        }
    }
}
