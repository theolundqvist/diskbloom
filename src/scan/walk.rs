use super::os::{self, Directory, Metadata, Mount};
use super::{Index, Shared};
use std::collections::HashSet;
use std::ffi::CStr;
use std::io;
use std::ops::Range;
use std::os::fd::OwnedFd;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const OPEN_PARENTS: usize = 24;
const BATCH_SIZE: usize = 1024;

struct Frame {
    id: u32,
    remaining: Range<u32>,
    stream: Option<Directory>,
}

struct Walker<'a> {
    shared: &'a Shared,
    mount: Mount,
    directories: HashSet<u64>,
    links: HashSet<u64>,
    name: Vec<u8>,
    batch: Batch,
}

#[derive(Default)]
struct Batch {
    entries: Vec<(usize, Metadata)>,
    names: Vec<u8>,
    errors: u64,
}

impl Batch {
    fn publish(&mut self, shared: &Shared, id: u32) {
        if self.entries.is_empty() && self.errors == 0 {
            return;
        }
        let mut index = shared.index.write().unwrap();
        let first = index.len;
        let mut start = 0;
        let mut bytes = 0u64;
        let mut dirs = 0;
        for (end, meta) in self.entries.drain(..) {
            if index.len == u32::MAX {
                self.errors += 1;
                shared.cancelled.store(true, Ordering::Relaxed);
                break;
            }
            bytes = bytes.saturating_add(meta.bytes);
            dirs += u32::from(meta.dir);
            index.push(id, &self.names[start..end], &meta);
            start = end;
        }
        self.names.clear();
        let count = index.len - first;
        let dir = index.folder_mut(id);
        if dir.children == 0 {
            dir.first = first;
        }
        dir.children += count;
        progress(&mut index, id, bytes, count - dirs, dirs, self.errors);
        self.errors = 0;
    }
}

fn progress(index: &mut Index, mut id: u32, bytes: u64, files: u32, dirs: u32, errors: u64) {
    loop {
        let dir = index.folder_mut(id);
        dir.bytes = dir.bytes.saturating_add(bytes);
        dir.files += files;
        dir.dirs += dirs;
        dir.errors += errors;
        if id == 0 {
            break;
        }
        id = index.node(id).parent;
    }
}

pub(super) fn scan(shared: &Shared, fd: OwnedFd, root: Metadata) {
    let mut walker = Walker {
        shared,
        mount: root.mount,
        directories: HashSet::from([root.inode]),
        links: HashSet::new(),
        name: Vec::new(),
        batch: Batch::default(),
    };
    let mut stack = Vec::new();
    let Ok(stream) = Directory::from_fd(fd) else {
        walker.error(0);
        return;
    };
    walker.list(0, stream, &mut stack);
    while let Some(frame) = stack.last_mut() {
        if shared.cancelled.load(Ordering::Relaxed) {
            break;
        }
        let next = {
            let index = shared.index.read().unwrap();
            frame.remaining.find(|&id| index.folder(id).is_some())
        };
        let Some(id) = next else {
            stack.pop();
            continue;
        };
        if frame.stream.is_none() && walker.reopen(&mut stack).is_err() {
            walker.error(stack.pop().unwrap().id);
            continue;
        }
        let parent = stack.last().unwrap().stream.as_ref().unwrap();
        match walker.open(parent, id) {
            Ok(stream) => walker.list(id, stream, &mut stack),
            Err(_) => walker.error(id),
        }
    }
}

fn trim(stack: &mut [Frame]) {
    if stack.len() > OPEN_PARENTS + 1 {
        let old = stack.len() - OPEN_PARENTS - 1;
        stack[old].stream = None;
    }
}

impl Walker<'_> {
    fn error(&self, id: u32) {
        progress(&mut self.shared.index.write().unwrap(), id, 0, 0, 0, 1);
    }

    fn open(&mut self, parent: &Directory, id: u32) -> io::Result<Directory> {
        let inode = {
            let index = self.shared.index.read().unwrap();
            self.name.clear();
            self.name.extend_from_slice(index.name(id));
            self.name.push(0);
            index.folder(id).unwrap().inode
        };
        let name = CStr::from_bytes_with_nul(&self.name).unwrap();
        parent.child(name, self.mount, inode)
    }

    // Keep the root pinned, but bound descriptor use independently of depth. Reopen
    // evicted parents one component at a time, checking their original identities.
    fn reopen(&mut self, stack: &mut [Frame]) -> io::Result<()> {
        let from = stack
            .iter()
            .rposition(|frame| frame.stream.is_some())
            .unwrap();
        for i in from + 1..stack.len() {
            let parent = stack[i - 1].stream.as_ref().unwrap();
            let stream = self.open(parent, stack[i].id)?;
            stack[i].stream = Some(stream);
            trim(&mut stack[..=i]);
        }
        Ok(())
    }

    fn list(&mut self, id: u32, mut stream: Directory, stack: &mut Vec<Frame>) {
        let fd = stream.fd();
        let mut published = Instant::now();
        loop {
            if self.shared.cancelled.load(Ordering::Relaxed) {
                return;
            }
            let name = match stream.next() {
                Ok(Some(name)) if name == c"." || name == c".." => continue,
                Ok(Some(name)) => name,
                Ok(None) => break,
                Err(_) => {
                    self.batch.errors += 1;
                    break;
                }
            };
            match os::stat(fd, name) {
                Err(_) => self.batch.errors += 1,
                Ok(meta) if meta.mount != self.mount => continue,
                Ok(mut meta) => {
                    if meta.dir {
                        if !self.directories.insert(meta.inode) {
                            continue;
                        }
                    } else if meta.linked && !self.links.insert(meta.inode) {
                        meta.bytes = 0;
                    }
                    self.batch.names.extend_from_slice(name.to_bytes());
                    self.batch.entries.push((self.batch.names.len(), meta));
                }
            }
            if self.batch.entries.len() >= BATCH_SIZE
                || published.elapsed() >= Duration::from_millis(32)
            {
                self.batch.publish(self.shared, id);
                published = Instant::now();
            }
        }
        self.batch.publish(self.shared, id);
        let index = self.shared.index.read().unwrap();
        let dir = index.folder(id).unwrap();
        if dir.dirs > 0 {
            stack.push(Frame {
                id,
                remaining: dir.children(),
                stream: Some(stream),
            });
            trim(stack);
        }
    }
}
