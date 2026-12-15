use super::os::{self, Directory, Metadata, Mount};
use super::{Index, Shared};
use std::collections::HashSet;
use std::ffi::CStr;
use std::io;
use std::ops::Range;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

const OPEN_PARENTS: usize = 48;
const BATCH_SIZE: usize = 64;

struct Group {
    ids: Range<u32>,
    parent: Option<Arc<OwnedFd>>,
}

enum Job {
    Directory(u32, Option<Arc<OwnedFd>>),
    Stat(u32, Arc<OwnedFd>, Vec<u8>),
}

struct Work {
    groups: Vec<Group>,
    batches: Vec<Job>,
    active: usize,
    directories: HashSet<u64>,
    links: HashSet<u64>,
}

struct Pool<'a> {
    shared: &'a Shared,
    root: OwnedFd,
    mount: Mount,
    workers: usize,
    work: Mutex<Work>,
    ready: Condvar,
}

pub(super) fn scan(shared: &Shared, fd: OwnedFd, root: Metadata) {
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(16);
    let pool = Pool {
        shared,
        root: fd,
        mount: root.mount,
        workers,
        work: Mutex::new(Work {
            groups: vec![Group {
                ids: 0..1,
                parent: None,
            }],
            batches: Vec::new(),
            active: 0,
            directories: HashSet::from([root.inode]),
            links: HashSet::new(),
        }),
        ready: Condvar::new(),
    };
    thread::scope(|scope| {
        for _ in 1..workers {
            if thread::Builder::new()
                .spawn_scoped(scope, || pool.run())
                .is_err()
            {
                break;
            }
        }
        pool.run();
    });
}

impl Pool<'_> {
    fn next(&self, finished: bool) -> Option<Job> {
        let mut work = self.work.lock().unwrap();
        if finished {
            work.active -= 1;
        }
        while !self.shared.cancelled.load(Ordering::Relaxed) {
            if let Some(job) = work.batches.pop() {
                work.active += 1;
                return Some(job);
            }
            while let Some(group) = work.groups.last_mut() {
                let index = self.shared.index.read().unwrap();
                if let Some(id) = group.ids.find(|&i| index.folder(i).is_some()) {
                    let parent = group.parent.clone();
                    work.active += 1;
                    return Some(Job::Directory(id, parent));
                }
                work.groups.pop();
            }
            if work.active == 0 {
                break;
            }
            work = self.ready.wait(work).unwrap();
        }
        self.ready.notify_all();
        None
    }

    fn run(&self) {
        let mut batch = Batch::default();
        let mut names = Vec::new();
        let mut job = self.next(false);
        while let Some(task) = job {
            match task {
                Job::Directory(id, parent) => match self.open(id, parent.as_deref(), &mut names) {
                    Ok(stream) => self.list(id, stream, &mut batch, &mut names),
                    Err(_) => progress(
                        &mut self.shared.index.write().unwrap(),
                        id,
                        0,
                        0,
                        0,
                        1,
                        (u64::MAX, 0),
                    ),
                },
                Job::Stat(id, parent, chunk) => {
                    batch.stat(parent.as_raw_fd(), &chunk, self.mount);
                    self.publish(id, Some(parent), &chunk, &mut batch);
                }
            }
            job = self.next(true);
        }
    }

    fn open(&self, id: u32, parent: Option<&OwnedFd>, name: &mut Vec<u8>) -> io::Result<Directory> {
        if id == 0 {
            return Directory::from_fd(self.root.try_clone()?);
        }
        let child = |fd: &OwnedFd, id: u32, name: &mut Vec<u8>| {
            let index = self.shared.index.read().unwrap();
            name.clear();
            name.extend_from_slice(index.name(id));
            name.push(0);
            let inode = index.folder(id).unwrap().inode;
            drop(index);
            os::child(
                fd,
                CStr::from_bytes_with_nul(name).unwrap(),
                self.mount,
                inode,
            )
        };
        if let Some(fd) = parent {
            return Directory::from_fd(child(fd, id, name)?);
        }
        // Reopen evicted parents from the pinned root, checking each inode and mount.
        let mut lineage = vec![id];
        let index = self.shared.index.read().unwrap();
        let mut p = index.node(id).parent;
        while p != 0 {
            lineage.push(p);
            p = index.node(p).parent;
        }
        drop(index);
        let mut fd = child(&self.root, lineage.pop().unwrap(), name)?;
        while let Some(id) = lineage.pop() {
            fd = child(&fd, id, name)?;
        }
        Directory::from_fd(fd)
    }

    fn list(&self, id: u32, mut stream: Directory, batch: &mut Batch, names: &mut Vec<u8>) {
        let mut pin = None;
        loop {
            if self.shared.cancelled.load(Ordering::Relaxed) {
                return;
            }
            names.clear();
            let mut count = 0;
            while count < BATCH_SIZE {
                match stream.next() {
                    Ok(Some(name)) if name == c"." || name == c".." => continue,
                    Ok(Some(name)) => names.extend_from_slice(name.to_bytes_with_nul()),
                    Ok(None) => break,
                    Err(_) => {
                        batch.errors += 1;
                        break;
                    }
                }
                count += 1;
            }
            if count == BATCH_SIZE && self.workers > 1 {
                if pin.is_none() {
                    pin = stream.pin().ok().map(Arc::new);
                }
                if let Some(fd) = &pin {
                    let mut work = self.work.lock().unwrap();
                    if work.batches.len() < self.workers {
                        work.batches
                            .push(Job::Stat(id, Arc::clone(fd), std::mem::take(names)));
                        self.ready.notify_one();
                        continue;
                    }
                }
            }
            batch.stat(stream.fd(), names, self.mount);
            if pin.is_none() && batch.entries.iter().any(|(_, meta)| meta.dir) {
                pin = stream.pin().ok().map(Arc::new);
            }
            self.publish(id, pin.clone(), names, batch);
            if count < BATCH_SIZE {
                return;
            }
        }
    }

    fn publish(&self, id: u32, parent: Option<Arc<OwnedFd>>, names: &[u8], batch: &mut Batch) {
        if batch.entries.is_empty() && batch.errors == 0 {
            return;
        }
        let mut work = self.work.lock().unwrap();
        let mut index = self.shared.index.write().unwrap();
        let first = index.len;
        let mut bytes = 0u64;
        let mut oldest = u64::MAX;
        let mut modified = 0;
        let mut dirs = 0;
        for (range, mut meta) in batch.entries.drain(..) {
            if index.len == u32::MAX {
                batch.errors += 1;
                self.shared.cancelled.store(true, Ordering::Relaxed);
                break;
            }
            if meta.dir {
                if !work.directories.insert(meta.inode) {
                    continue;
                }
                dirs += 1;
            } else if meta.linked && !work.links.insert(meta.inode) {
                meta.bytes = 0;
            }
            bytes = bytes.saturating_add(meta.bytes);
            oldest = oldest.min(meta.modified);
            modified = modified.max(meta.modified);
            index.push(id, &names[range], &meta);
        }
        let ids = first..index.len;
        index.folder_mut(id).append(ids.clone());
        progress(
            &mut index,
            id,
            bytes,
            ids.len() as u32 - dirs,
            dirs,
            std::mem::take(&mut batch.errors),
            (oldest, modified),
        );
        drop(index);
        if dirs > 0 {
            let n = work.groups.len();
            if n >= OPEN_PARENTS {
                work.groups[n - OPEN_PARENTS].parent = None;
            }
            work.groups.push(Group { ids, parent });
            if dirs == 1 {
                self.ready.notify_one();
            } else {
                self.ready.notify_all();
            }
        }
    }
}

#[derive(Default)]
struct Batch {
    entries: Vec<(Range<usize>, Metadata)>,
    errors: u64,
}

impl Batch {
    fn stat(&mut self, fd: RawFd, names: &[u8], mount: Mount) {
        let mut start = 0;
        for raw in names.split_inclusive(|&b| b == 0) {
            let name = CStr::from_bytes_with_nul(raw).unwrap();
            match os::stat(fd, name) {
                Err(_) => self.errors += 1,
                Ok(meta) if meta.mount == mount => {
                    self.entries.push((start..start + raw.len() - 1, meta))
                }
                Ok(_) => (),
            }
            start += raw.len();
        }
    }
}

fn progress(
    index: &mut Index,
    mut id: u32,
    bytes: u64,
    files: u32,
    dirs: u32,
    errors: u64,
    (oldest, modified): (u64, u64),
) {
    let end = index.len;
    loop {
        let dir = index.folder_mut(id);
        dir.bytes = dir.bytes.saturating_add(bytes);
        dir.files += files;
        dir.dirs += dirs;
        dir.errors += errors;
        dir.oldest = dir.oldest.min(oldest);
        dir.modified = dir.modified.max(modified);
        dir.end = end;
        if id == 0 {
            break;
        }
        id = index.node(id).parent;
    }
}
