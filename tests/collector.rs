use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};
use std::{fs, thread};
use tempfile::tempdir;

struct Browser {
    process: Child,
    addr: String,
    key: String,
    epoch: String,
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Browser {
    fn open(root: &Path) -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_diskbloom"))
            .env("XDG_STATE_HOME", root.parent().unwrap().join("state"))
            .args(["--web", "--fresh"])
            .arg(root)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(process.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let url = line.split_whitespace().nth(1).unwrap();
        let (addr, key) = url
            .strip_prefix("http://")
            .unwrap()
            .split_once("/#key=")
            .unwrap();
        let mut browser = Self {
            process,
            addr: addr.to_owned(),
            key: key.to_owned(),
            epoch: String::new(),
        };
        let view = browser.completed_view();
        browser.epoch = view["epoch"].as_str().unwrap().to_owned();
        browser
    }

    fn completed_view(&self) -> Value {
        for _ in 0..200 {
            let view = self.request("GET", "view", 200);
            if view["scanning"] == false {
                return view;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("temporary folder scan did not finish");
    }

    fn request(&self, method: &str, path: &str, status: u16) -> Value {
        let mut socket = TcpStream::connect(&self.addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(socket, "{method} /api/{path} HTTP/1.1\r\nHost: {0}\r\nOrigin: http://{0}\r\nX-Diskbloom: 1\r\nX-Diskbloom-Key: {1}\r\nX-Diskbloom-Epoch: {2}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", self.addr, self.key, self.epoch).unwrap();
        let mut reply = String::new();
        socket.read_to_string(&mut reply).unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        assert_eq!(
            head.split_whitespace().nth(1).unwrap(),
            status.to_string(),
            "{body}"
        );
        if status == 200 {
            serde_json::from_str(body).unwrap()
        } else {
            Value::Null
        }
    }

    fn save(&self, name: &str) -> u64 {
        let view = self.completed_view();
        let entry = view["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .unwrap();
        let id = entry["id"].as_u64().unwrap();
        assert_eq!(
            self.request("POST", &format!("saved?ids={id}"), 200)[0]["name"],
            name
        );
        id
    }

    fn prepare(&self, id: u64) -> String {
        let plan = self.request("POST", &format!("prepare?ids={id}"), 200);
        assert_eq!(plan["countdown_ms"], 3000);
        plan["ticket"].as_str().unwrap().to_owned()
    }

    fn confirm_path(&self, review: &str) -> String {
        let confirmed = self.request("POST", &format!("confirm?ticket={review}"), 200);
        format!("delete?ticket={}", confirmed["ticket"].as_str().unwrap())
    }
}

#[test]
fn saved_paths_survive_reindex_but_not_replacement_and_clear_does_not_delete() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("work");
    fs::create_dir(&root).unwrap();
    let path = root.join("archive");
    fs::write(&path, "original").unwrap();
    Browser::open(&root).save("archive");
    fs::write(root.join("another"), "not selected").unwrap();
    let mut browser = Browser::open(&root);
    assert_eq!(browser.request("GET", "saved", 200)[0]["name"], "archive");
    browser.request("POST", "saved?ids=", 200);
    assert_eq!(fs::read_to_string(&path).unwrap(), "original");
    let id = browser.save("archive");
    browser.request("POST", "prepare?ids=0", 422);
    let delete = browser.confirm_path(&browser.prepare(id));
    browser.request("POST", &delete, 422);
    let key = std::mem::take(&mut browser.key);
    browser.request("POST", &format!("prepare?ids={id}"), 403);
    browser.key = key;
    fs::rename(&path, root.join("moved")).unwrap();
    fs::write(&path, "new file").unwrap();
    browser.request("POST", &format!("prepare?ids={id}"), 422);
    assert_eq!(
        Browser::open(&root).request("GET", "saved", 200),
        serde_json::json!([])
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "new file");
}

#[test]
fn review_uses_live_contents_even_when_a_nested_edit_is_newer_than_the_map() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("work");
    let folder = root.join("archive");
    let nested = folder.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let file = nested.join("existing");
    fs::write(&file, [1; 8192]).unwrap();
    fs::write(root.join("keep"), "outside the selection").unwrap();
    let browser = Browser::open(&root);
    let id = browser.save("archive");
    let indexed = browser.completed_view();
    let before = indexed["current"]["modified"].as_u64().unwrap();
    fs::File::open(&file)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(before + 60))
        .unwrap();
    let plan = browser.request("POST", &format!("prepare?ids={id}"), 200);
    assert_eq!(
        plan["review"]["changes"][id.to_string()],
        "Edited since scan"
    );
    assert_eq!(browser.completed_view()["current"]["modified"], before);
    let delete = browser.confirm_path(plan["ticket"].as_str().unwrap());
    thread::sleep(Duration::from_secs(3));
    assert_eq!(browser.request("POST", &delete, 200)["success"], true);
    assert!(!folder.exists());
    assert_eq!(
        fs::read_to_string(root.join("keep")).unwrap(),
        "outside the selection"
    );
}

#[test]
fn review_recounts_new_files_and_counts_shared_allocation_once() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("work");
    let folder = root.join("archive");
    fs::create_dir_all(&folder).unwrap();
    let file = root.join("existing");
    fs::write(&file, [1; 8192]).unwrap();
    let browser = Browser::open(&root);
    let view = browser.completed_view();
    let ids = view["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].to_string())
        .collect::<Vec<_>>()
        .join(",");
    browser.request("POST", &format!("saved?ids={ids}"), 200);
    let added = folder.join("added");
    fs::write(&added, [2; 16384]).unwrap();
    fs::hard_link(&file, folder.join("also existing")).unwrap();
    let plan = browser.request("POST", &format!("prepare?ids={ids}"), 200);
    let allocated: u64 = [&file, &folder, &added]
        .iter()
        .map(|p| fs::metadata(p).unwrap().blocks() * 512)
        .sum();
    assert_eq!(plan["review"]["bytes"], allocated);
    let archive = view["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "archive")
        .unwrap();
    let change = &plan["review"]["changes"][archive["id"].to_string()];
    assert!(change.as_str().unwrap().contains("0 → 2 files"));
    assert!(added.exists());
}

#[test]
fn irreversible_cleanup_rechecks_the_whole_selection_and_never_follows_a_link() {
    let tmp = tempdir().unwrap();
    let outside = tmp.path().join("keep");
    fs::write(&outside, "untouched").unwrap();
    let mut cases = Vec::new();
    for name in ["unchanged", "changed", "still reviewing"] {
        let root = tmp.path().join(name);
        let folder = root.join("archive");
        fs::create_dir_all(folder.join("nested")).unwrap();
        fs::write(folder.join("nested/data"), [7; 16384]).unwrap();
        symlink(&outside, folder.join("link")).unwrap();
        let browser = Browser::open(&root);
        let id = browser.save("archive");
        let ticket = browser.prepare(id);
        cases.push((browser, folder, ticket));
    }
    let (review, untouched, ticket) = cases.pop().unwrap();
    let (modified, folder, changed_ticket) = cases.pop().unwrap();
    let (browser, original, original_ticket) = cases.pop().unwrap();
    let delete = browser.confirm_path(&original_ticket);
    let confirm = modified.confirm_path(&changed_ticket);
    fs::write(folder.join("nested/new"), "created during countdown").unwrap();
    thread::sleep(Duration::from_secs(3));
    let just_confirmed = review.confirm_path(&ticket);
    review.request("POST", &just_confirmed, 422);
    assert!(untouched.join("nested/data").exists());
    modified.request("POST", &confirm, 422);
    assert!(folder.join("nested/data").exists() && folder.join("nested/new").exists());
    let result = browser.request("POST", &delete, 200);
    assert_eq!(result["success"], true);
    assert_eq!(result["remaining"], serde_json::json!([]));
    assert!(!original.exists());
    assert_eq!(fs::read_to_string(outside).unwrap(), "untouched");
    assert_eq!(browser.completed_view()["total"], 0);
    browser.request("POST", &delete, 409);
}
