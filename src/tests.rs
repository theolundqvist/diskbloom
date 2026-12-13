use super::{model::Query, scan::Scan};
use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;
use std::time::{Duration, Instant};

fn scan(root: &Path) -> Scan {
    let scan = Scan::start(root.canonicalize().unwrap()).unwrap();
    let start = Instant::now();
    while scan.view(&Query::default()).unwrap().scanning {
        assert!(start.elapsed() < Duration::from_secs(10), "scan stalled");
        std::thread::sleep(Duration::from_millis(5));
    }
    scan
}

#[test]
fn a_ring_is_a_direct_link_even_beyond_the_initial_depth() {
    let tmp = tempfile::tempdir().unwrap();
    let deep = tmp
        .path()
        .join("projects/studio/renders/final/night/exports");
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("lake.exr"), [7; 16384]).unwrap();
    let scan = scan(tmp.path());
    let home = scan.view(&Query::default()).unwrap();
    let studio = &home.chart[0].children[0];
    let view = scan
        .view(&Query {
            id: studio.id,
            ..Query::default()
        })
        .unwrap();
    let exports = &view.chart[0].children[0].children[0].children[0];
    let last = scan
        .view(&Query {
            id: exports.id,
            ..Query::default()
        })
        .unwrap();
    assert_eq!(last.items[0].name, "lake.exr");
    assert_eq!(last.ancestors[0].id, home.current.id);
    assert_eq!(last.ancestors[2].id, studio.id);
    assert_eq!(last.ancestors.last().unwrap().name, "night");
    for ids in [[studio.id, exports.id], [exports.id, studio.id]] {
        let collection = scan.collect(&ids);
        assert_eq!(collection.len(), 1);
        assert_eq!(collection[0].id, studio.id);
    }
}

#[test]
fn committed_branches_leave_search_and_their_parents_shrink_before_the_files_are_gone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let target = root.join("large/nested");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("record-old"), [1; 65536]).unwrap();
    fs::write(root.join("large/record-kept"), "keep").unwrap();
    fs::create_dir(root.join("other")).unwrap();
    fs::write(root.join("other/record-other"), [2; 32768]).unwrap();
    let source = scan(root);
    let home = source.view(&Query::default()).unwrap();
    let large = &home.chart[0];
    let nested = &large.children[0];
    let selected = &nested.children[0];
    let projected = source.without([b"large/nested".as_slice()].into_iter());
    let visible = projected.view(&Query::default()).unwrap();
    assert_eq!(visible.items[0].name, "other");
    assert_eq!(visible.chart[0].name, "other");
    assert_eq!(visible.items[1].bytes, large.bytes - nested.bytes);
    assert_eq!(visible.items[1].files, 1);
    let mut q = Query {
        id: selected.id,
        search: "record".into(),
        ..Query::default()
    };
    let ancestor = projected.scoped_view(0, &mut q).unwrap();
    assert_eq!(ancestor.current.id, large.id);
    assert_eq!(ancestor.items[0].name, "record-kept");
    q.id = 0;
    q.limit = 1;
    q.offset = 1;
    q.sort = "name".into();
    let page = projected.view(&q).unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.items[0].name, "record-other");
    assert_eq!(source.view(&q).unwrap().total, 3);
    assert_eq!(fs::read(target.join("record-old")).unwrap(), [1; 65536]);
}

#[test]
fn sparse_files_hard_links_and_symlinks_do_not_inflate_disk_usage() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("scan");
    fs::create_dir(&dir).unwrap();
    let original = dir.join("original");
    fs::write(&original, [3; 65536]).unwrap();
    fs::hard_link(&original, dir.join("alias")).unwrap();
    let sparse = dir.join("sparse");
    fs::File::create(&sparse).unwrap().set_len(1 << 30).unwrap();
    let external = tmp.path().join("outside");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("private"), [1; 32768]).unwrap();
    symlink(&external, dir.join("shortcut")).unwrap();
    symlink(&dir, dir.join("loop")).unwrap();
    let scan = scan(&dir);
    let home = scan.view(&Query::default()).unwrap();
    let blocks = |p: &Path| fs::symlink_metadata(p).unwrap().blocks() * 512;
    assert_eq!(
        home.current.bytes,
        blocks(&dir)
            + blocks(&original)
            + blocks(&sparse)
            + blocks(&dir.join("shortcut"))
            + blocks(&dir.join("loop"))
    );
    assert_eq!(
        scan.view(&Query {
            search: "private".into(),
            ..Query::default()
        })
        .unwrap()
        .total,
        0
    );
}

#[test]
fn search_is_scoped_to_the_current_directory_and_paginates_in_sort_order() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("inside");
    fs::create_dir_all(dir.join("child")).unwrap();
    fs::write(tmp.path().join("out.jpg"), [1; 4096]).unwrap();
    fs::write(dir.join("a.jpg"), [2; 4096]).unwrap();
    fs::write(dir.join("child/b.JPG"), [3; 4096]).unwrap();
    let scan = scan(tmp.path());
    let home = scan.view(&Query::default()).unwrap();
    let id = home.items.iter().find(|e| e.dir).unwrap().id;
    let page = scan
        .view(&Query {
            id,
            search: ".jpg".into(),
            sort: "name".into(),
            offset: 1,
            limit: 1,
            ..Query::default()
        })
        .unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.items[0].name, "b.JPG");
}

#[test]
fn age_filter_groups_only_wholly_old_folders_and_keeps_real_paths_across_pages() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let cutoff = 1_700_000_000;
    let set_time = |name: &str, seconds| {
        fs::File::open(root.join(name))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    };
    fs::create_dir_all(root.join("mixed/archive")).unwrap();
    for (name, time) in [
        ("mixed/archive/old.log", cutoff - 10),
        ("mixed/another.log", cutoff - 1),
        ("mixed/boundary.log", cutoff),
        ("mixed/new.log", cutoff + 1),
        ("outside.log", cutoff - 20),
    ] {
        fs::write(root.join(name), [1; 8192]).unwrap();
        set_time(name, time);
    }
    set_time("mixed/archive", cutoff - 1);
    set_time("mixed", cutoff - 1);
    let source = scan(&root);
    let root_view = source.view(&Query::default()).unwrap();
    let mixed = root_view.items.iter().find(|e| e.name == "mixed").unwrap();
    let mut q = Query {
        as_of: cutoff + 30 * 86_400,
        older_than: Some(30),
        sort: "name".into(),
        ..Query::default()
    };
    let view = source.view(&q).unwrap();
    assert_eq!(
        view.items.iter().map(|e| &*e.name).collect::<Vec<_>>(),
        ["another.log", "archive", "outside.log"]
    );
    assert_eq!(view.modified_before, Some(cutoff));
    assert_eq!(
        view.matched_bytes,
        Some(view.items.iter().map(|e| e.bytes).sum())
    );
    assert_eq!(view.current.bytes, root_view.current.bytes);
    assert_eq!(view.chart.len(), 3);
    for entry in &view.chart {
        let row = view.items.iter().find(|e| e.id == entry.id).unwrap();
        assert_eq!(row.path, entry.path);
        assert!(Path::new(&entry.path).exists());
    }
    q.id = mixed.id;
    q.limit = 1;
    q.offset = 1;
    let next = source.view(&q).unwrap();
    assert_eq!(next.total, 2);
    assert_eq!(next.items[0].name, "archive");
    assert_eq!(next.chart.len(), 2);
    q.search = ".LOG".into();
    let logs = source.view(&q).unwrap();
    assert_eq!(logs.items[0].name, "old.log");
    assert_eq!(logs.total, 2);
    q.offset = 0;
    q.focus = Some(logs.items[0].id);
    let focus = source.view(&q).unwrap();
    assert_eq!(focus.offset, 1);
    assert_eq!(focus.items[0].name, "old.log");
    q.sort = "-name".into();
    let reversed = source.view(&q).unwrap();
    assert_eq!(reversed.offset, 0);
    assert_eq!(reversed.items[0].name, "old.log");
    q.focus = Some(view.items[2].id);
    assert_eq!(source.view(&q).unwrap().items[0].name, "old.log");
    q.older_than = Some(31);
    assert_eq!(source.view(&q).unwrap().matched_bytes, Some(0));
    q.older_than = None;
    assert_eq!(source.view(&q).unwrap().total, 4);
    q.search.clear();
    assert_eq!(source.view(&q).unwrap().total, 4);
}

#[test]
fn timeline_tracks_allocated_bytes_as_whole_folders_split_into_older_matches() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let now = 1_800_000_000;
    let set_age = |name: &str, seconds| {
        fs::File::open(root.join(name))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(now - seconds))
            .unwrap();
    };
    fs::create_dir(root.join("pack")).unwrap();
    fs::write(root.join("pack/clip"), [1; 32768]).unwrap();
    fs::write(root.join("pack/pack-shot"), [2; 65536]).unwrap();
    fs::write(root.join("today"), [3; 4096]).unwrap();
    set_age("pack/clip", 90 * 86_400);
    set_age("pack/pack-shot", 1_001 * 86_400 + 1);
    set_age("pack", 10 * 86_400 + 1);
    set_age("today", 0);
    let bytes = |name: &str| fs::metadata(root.join(name)).unwrap().blocks() * 512;
    let scan = scan(root);
    let mut q = Query {
        timeline: true,
        as_of: now,
        older_than: Some(10),
        ..Query::default()
    };
    let folder = scan.view(&q).unwrap();
    assert_eq!(folder.items[0].name, "pack");
    assert_eq!(folder.timeline[0], bytes("today"));
    assert_eq!(folder.timeline[10], bytes("pack"));
    assert_eq!(folder.timeline[89], bytes("pack/clip"));
    assert_eq!(folder.timeline[365], bytes("pack/pack-shot"));
    assert_eq!(
        folder.timeline[10..].iter().sum::<u64>(),
        folder.items[0].bytes
    );
    for (days, count) in [
        (11, 2),
        (89, 2),
        (90, 1),
        (365, 1),
        (730, 1),
        (1002, 0),
        (10, 1),
    ] {
        q.older_than = Some(days);
        let preview = scan.view(&q).unwrap();
        assert_eq!(preview.total, count);
        assert_eq!(preview.timeline, folder.timeline);
        assert_eq!(
            preview.matched_bytes,
            Some(preview.items.iter().map(|e| e.bytes).sum())
        );
        assert_eq!(
            preview.chart.iter().map(|e| e.id).collect::<Vec<_>>(),
            preview.items.iter().map(|e| e.id).collect::<Vec<_>>()
        );
    }
    q.search = "PACK".into();
    let named = scan.view(&q).unwrap();
    assert_eq!(named.timeline[10], bytes("pack") + bytes("pack/clip"));
    assert_eq!(named.timeline[89], 0);
    q.older_than = Some(11);
    assert_eq!(scan.view(&q).unwrap().items[0].name, "pack-shot");
    q.search.clear();
    q.id = folder.items[0].id;
    let inside = scan.view(&q).unwrap();
    assert_eq!(inside.total, 2);
    assert_eq!(
        inside.timeline.iter().sum::<u64>(),
        bytes("pack/clip") + bytes("pack/pack-shot")
    );
}

#[test]
fn parallel_listings_keep_search_scoped_and_count_shared_blocks_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let shared = root.join("original");
    fs::write(&shared, [1; 32768]).unwrap();
    let blocks = |path: &Path| fs::symlink_metadata(path).unwrap().blocks() * 512;
    let mut total = blocks(&shared);
    for branch in ["east", "west"] {
        let path = root.join(branch);
        fs::create_dir(&path).unwrap();
        for n in 0..300 {
            fs::hard_link(&shared, path.join(format!("item-{n:03}"))).unwrap();
        }
        for n in 0..12 {
            let child = path.join(format!("nested-{n:02}"));
            fs::create_dir(&child).unwrap();
            let file = child.join("item-child");
            fs::write(&file, [2; 512]).unwrap();
            total += blocks(&file) + blocks(&child);
        }
        total += blocks(&path);
    }
    let scan = scan(root);
    let home = scan.view(&Query::default()).unwrap();
    assert_eq!(home.current.bytes, total + blocks(root));
    assert_eq!(home.current.errors, 0);
    for branch in home.items.iter().filter(|e| e.dir) {
        let mut query = Query {
            id: branch.id,
            limit: 500,
            ..Query::default()
        };
        let children = scan.view(&query).unwrap();
        assert_eq!(children.total, 312);
        assert!(
            children
                .items
                .iter()
                .all(|e| Path::new(&e.path).parent() == Some(Path::new(&branch.path)))
        );
        query.search = "item-".into();
        let hits = scan.view(&query).unwrap();
        assert_eq!(hits.total, 312);
        assert!(
            hits.items
                .iter()
                .all(|e| Path::new(&e.path).starts_with(&branch.path))
        );
        query.search.push_str("child");
        let nested = scan.view(&query).unwrap();
        assert_eq!(nested.total, 12);
        assert!(nested.items.iter().all(|e| e.name == "item-child"));
    }
}
