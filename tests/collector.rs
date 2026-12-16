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
        let mut process = Command::new(env!("CARGO_BIN_EXE_dubetter"))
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
            if view["scanning"] == false && view["refreshing"] != true {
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
        let epoch = if self.epoch.is_empty() {
            String::new()
        } else {
            format!("X-DuBetter-Epoch: {}\r\n", self.epoch)
        };
        write!(socket, "{method} /api/{path} HTTP/1.1\r\nHost: {0}\r\nOrigin: http://{0}\r\nX-DuBetter: 1\r\nX-DuBetter-Key: {1}\r\n{epoch}Content-Length: 0\r\nConnection: close\r\n\r\n", self.addr, self.key).unwrap();
        let mut reply = String::new();
        socket.read_to_string(&mut reply).unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        assert_eq!(
            head.split_whitespace().nth(1).unwrap(),
            status.to_string(),
            "{body}"
        );
        if matches!(status, 200 | 202) {
            serde_json::from_str(body).unwrap()
        } else {
            Value::String(body.to_owned())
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

    fn receipt(&self) -> Value {
        for _ in 0..250 {
            let status = self.request("GET", "cleanup", 200);
            if status["state"] == "finished" {
                return status;
            }
            assert_eq!(status["state"], "running");
            thread::sleep(Duration::from_millis(10));
        }
        panic!("cleanup did not finish")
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
    browser.request("POST", &format!("reveal?id={id}"), 403);
    browser.key = key;
    browser.request("POST", "reveal?path=../outside", 400);
    browser.request("POST", "reveal?id=4294967295", 422);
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
fn review_with_only_protected_contents_names_the_descendant_without_offering_deletion() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("work");
    let archive = root.join("archive");
    let nested = archive.join("services/state");
    fs::create_dir_all(&nested).unwrap();
    let socket = tmp.path().join("socket");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    fs::rename(socket, nested.join("control\nsocket")).unwrap();
    let browser = Browser::open(&root);
    let id = browser.save("archive");
    let error = browser.request("POST", &format!("prepare?ids={id}"), 422);
    let error = error.as_str().unwrap();
    assert!(error.contains("Unix socket"), "{error}");
    assert!(
        error.contains(r"/archive/services/state/control\nsocket"),
        "{error}"
    );
    assert_eq!(browser.request("GET", "saved", 200)[0]["name"], "archive");
    assert!(nested.join("control\nsocket").exists());
    assert_eq!(browser.request("GET", "cleanup", 200)["state"], "idle");
}

#[test]
fn a_mixed_batch_removes_only_eligible_branches_and_keeps_protected_selections() {
    use std::os::unix::net::UnixListener;

    let tmp = tempdir().unwrap();
    let root = tmp.path().join("work");
    let archive = root.join("archive");
    let nested = archive.join("nested");
    let photos = archive.join("photos");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir(&photos).unwrap();
    let _top = UnixListener::bind(root.join("active")).unwrap();
    let _nested = UnixListener::bind(nested.join("control\nsocket")).unwrap();
    let _other = UnixListener::bind(archive.join("second")).unwrap();
    fs::write(root.join("first"), [0; 8192]).unwrap();
    fs::write(root.join("last"), []).unwrap();
    fs::write(root.join("outside"), "not selected").unwrap();
    fs::write(nested.join("discard"), [1; 32768]).unwrap();
    fs::write(photos.join("large"), [2; 65536]).unwrap();
    for n in 0..510 {
        fs::write(archive.join(format!("extra-{n}")), []).unwrap();
    }
    let browser = Browser::open(&root);
    let initial = browser.completed_view();
    let id = |name: &str| {
        initial["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap()["id"]
            .to_string()
    };
    let ids = ["first", "active", "archive", "last"].map(id).join(",");
    browser.request("POST", &format!("saved?ids={ids}"), 200);
    let plan = browser.request("POST", &format!("prepare?ids={ids}"), 200);
    let review = &plan["review"];
    let bytes = |path: &Path| fs::metadata(path).unwrap().blocks() * 512;
    assert_eq!(review["protected"], 3);
    assert_eq!(review["removing"], 515);
    assert_eq!(
        review["bytes"],
        bytes(&root.join("first"))
            + bytes(&nested.join("discard"))
            + bytes(&photos)
            + bytes(&photos.join("large"))
    );
    assert!(
        review["kept"][id("active")]["detail"]
            .as_str()
            .unwrap()
            .contains("Unix socket")
    );
    assert!(
        review["kept"][id("archive")]["partial"]
            .as_str()
            .unwrap()
            .contains("513 entries")
    );
    assert_eq!(browser.completed_view()["total"], 5);
    assert!(photos.exists() && root.join("first").exists());
    let delete = browser.confirm_path(plan["ticket"].as_str().unwrap());
    thread::sleep(Duration::from_secs(3));
    let state_dir = fs::File::open(tmp.path().join("state/diskbloom")).unwrap();
    state_dir.lock().unwrap();
    browser.request("POST", &delete, 202);
    let during = browser.request("GET", "view?sort=name", 200);
    assert_eq!(
        during["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["active", "archive", "outside"]
    );
    assert_eq!(during["current"]["files"], 4);
    assert_eq!(during["current"]["dirs"], 2);
    assert_eq!(browser.request("GET", "view?search=extra", 200)["total"], 0);
    assert_eq!(
        browser.request("GET", "view?search=control", 200)["total"],
        1
    );
    drop(state_dir);
    let receipt = browser.receipt();
    assert_eq!(receipt["success"], true, "{receipt}");
    assert!(
        receipt["message"]
            .as_str()
            .unwrap()
            .contains("kept 3 protected")
    );
    assert!(receipt["detail"].as_str().unwrap().contains("Unix socket"));
    assert!(!root.join("first").exists() && !root.join("last").exists());
    assert!(!photos.exists() && !nested.join("discard").exists());
    assert!(nested.join("control\nsocket").exists() && archive.join("second").exists());
    assert!(root.join("active").exists());
    assert_eq!(fs::read_dir(&archive).unwrap().count(), 2);
    assert_eq!(
        fs::read_to_string(root.join("outside")).unwrap(),
        "not selected"
    );
    let reopened = Browser::open(&root);
    let saved = reopened.request("GET", "saved", 200);
    assert_eq!(saved[0]["name"], "active");
    assert_eq!(saved[1]["name"], "archive");
    assert_eq!(saved.as_array().unwrap().len(), 2);
    assert_eq!(reopened.receipt(), receipt);
}

#[test]
fn changed_eligible_contents_in_a_partial_folder_still_stop_the_entire_batch() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("work");
    let partial = root.join("mixed");
    fs::create_dir_all(&partial).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(partial.join("service")).unwrap();
    fs::write(root.join("first"), "must survive").unwrap();
    fs::write(partial.join("next"), "approved").unwrap();
    let browser = Browser::open(&root);
    let view = browser.completed_view();
    let ids = view["items"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .map(|r| r["id"].to_string())
        .collect::<Vec<_>>()
        .join(",");
    browser.request("POST", &format!("saved?ids={ids}"), 200);
    let plan = browser.request("POST", &format!("prepare?ids={ids}"), 200);
    let delete = browser.confirm_path(plan["ticket"].as_str().unwrap());
    fs::write(partial.join("next"), "changed after approval").unwrap();
    thread::sleep(Duration::from_secs(3));
    browser.request("POST", &delete, 202);
    let receipt = browser.receipt();
    assert_eq!(receipt["success"], false);
    assert!(
        receipt["detail"]
            .as_str()
            .unwrap()
            .contains("changed during review")
    );
    assert_eq!(
        fs::read_to_string(root.join("first")).unwrap(),
        "must survive"
    );
    assert_eq!(
        fs::read_to_string(partial.join("next")).unwrap(),
        "changed after approval"
    );
    assert!(partial.join("service").exists());
    assert_eq!(browser.request("GET", "view", 200)["total"], 2);
    assert_eq!(
        browser
            .request("GET", "saved", 200)
            .as_array()
            .unwrap()
            .len(),
        2
    );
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
    let latest = Browser::open(&root);
    assert_eq!(latest.completed_view()["current"]["modified"], before + 60);
    let plan = browser.request("POST", &format!("prepare?ids={id}"), 200);
    assert_eq!(
        plan["review"]["changes"][id.to_string()],
        "Edited since scan"
    );
    assert_eq!(browser.completed_view()["current"]["modified"], before);
    let delete = browser.confirm_path(plan["ticket"].as_str().unwrap());
    thread::sleep(Duration::from_secs(3));
    browser.request("POST", &delete, 202);
    assert_eq!(browser.receipt()["success"], true);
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
    let path = browser.request("GET", "saved", 200)[0]["path"]
        .as_str()
        .unwrap()
        .to_owned();
    let delete = browser.confirm_path(&original_ticket);
    let confirm = modified.confirm_path(&changed_ticket);
    fs::write(folder.join("nested/new"), "created during countdown").unwrap();
    thread::sleep(Duration::from_secs(3));
    let just_confirmed = review.confirm_path(&ticket);
    review.request("POST", &just_confirmed, 422);
    assert!(untouched.join("nested/data").exists());
    modified.request("POST", &confirm, 202);
    let rejected = modified.receipt();
    assert_eq!(rejected["success"], false);
    assert!(
        rejected["detail"]
            .as_str()
            .unwrap()
            .contains("changed during review")
    );
    assert!(folder.join("nested/data").exists() && folder.join("nested/new").exists());
    assert_eq!(modified.request("GET", "saved", 200)[0]["name"], "archive");
    browser.request("POST", &delete, 202);
    let result = browser.receipt();
    assert_eq!(result["success"], true);
    assert!(!original.exists());
    assert_eq!(fs::read_to_string(outside).unwrap(), "untouched");
    let mut browser = browser;
    let old = std::mem::take(&mut browser.epoch);
    assert_eq!(browser.completed_view()["total"], 0);
    browser.epoch = old;
    browser.request("POST", &delete, 409);
    browser.request("GET", "view", 409);
    let query = serde_urlencoded::to_string([("path", path)]).unwrap();
    let location = browser.request("GET", &format!("resolve?{query}"), 200);
    assert_eq!(location["id"], 0);
    browser.epoch = location["epoch"].as_str().unwrap().to_owned();
    assert_eq!(browser.request("GET", "saved", 200), serde_json::json!([]));
}

#[test]
fn cleanup_outlives_the_server_and_browsing_stays_available_until_the_receipt() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("work");
    fs::create_dir_all(root.join("projects")).unwrap();
    fs::create_dir_all(root.join("archive/nested")).unwrap();
    fs::write(root.join("archive/nested/old"), [5; 8192]).unwrap();
    fs::write(root.join("projects/keep"), "still here").unwrap();
    let browser = Browser::open(&root);
    let id = browser.save("archive");
    let before = browser.completed_view();
    let old = browser.request("GET", "saved", 200)[0].clone();
    let timeline = "view?timeline=true&older_than=30&search=old";
    browser.request("GET", "view?timeline=true", 400);
    let preview = browser.request("GET", timeline, 200);
    assert_eq!(
        preview["timeline"][0],
        fs::metadata(root.join("archive/nested/old"))
            .unwrap()
            .blocks()
            * 512
    );
    let nested = browser.request("GET", &format!("view?id={id}"), 200)["items"][0]["id"].clone();
    let delete = browser.confirm_path(&browser.prepare(id));
    thread::sleep(Duration::from_secs(3));
    let state_dir = fs::File::open(tmp.path().join("state/diskbloom")).unwrap();
    state_dir.lock().unwrap();
    assert_eq!(browser.request("POST", &delete, 202)["state"], "running");
    assert_eq!(browser.request("GET", "cleanup", 200)["state"], "running");
    let during = browser.request("GET", "view?limit=1", 200);
    assert_eq!(during["items"][0]["name"], "projects");
    assert_eq!(during["total"], 1);
    assert_eq!(during["chart"][0]["name"], "projects");
    assert_eq!(during["chart"].as_array().unwrap().len(), 1);
    assert_eq!(during["current"]["files"], 1);
    assert_eq!(during["current"]["dirs"], 1);
    assert_eq!(
        during["current"]["bytes"].as_u64().unwrap(),
        before["current"]["bytes"].as_u64().unwrap() - old["bytes"].as_u64().unwrap()
    );
    assert_eq!(browser.request("GET", "view?search=old", 200)["total"], 0);
    let during_preview = browser.request("GET", timeline, 200);
    assert_eq!(during_preview["timeline"][0], 0);
    assert_eq!(during_preview["matched_bytes"], 0);
    assert_eq!(
        browser.request("GET", &format!("view?id={nested}"), 200)["current"]["id"],
        0
    );
    assert_eq!(
        browser.request("GET", &format!("collect?ids={id},{nested}"), 200),
        serde_json::json!([])
    );
    assert_eq!(browser.request("GET", "saved", 200), serde_json::json!([]));
    let found = browser.request("GET", "view?search=keep", 200);
    assert_eq!(found["items"][0]["name"], "keep");
    browser.request("POST", &delete, 423);
    browser.request("POST", "saved?ids=", 423);
    drop(browser);
    let reopened = Browser::open(&root);
    assert_eq!(reopened.request("GET", "cleanup", 200)["state"], "running");
    drop(state_dir);
    let receipt = reopened.receipt();
    assert_eq!(receipt["success"], true);
    assert!(
        receipt["message"]
            .as_str()
            .unwrap()
            .contains("Deleted 1 of 1")
    );
    assert!(!root.join("archive").exists());
    assert_eq!(
        fs::read_to_string(root.join("projects/keep")).unwrap(),
        "still here"
    );
    let next = Browser::open(&root);
    assert_eq!(next.receipt(), receipt);
    next.request("POST", "ack?ticket=wrong", 200);
    assert_eq!(next.receipt(), receipt);
    next.request(
        "POST",
        &format!("ack?ticket={}", receipt["id"].as_str().unwrap()),
        200,
    );
    assert_eq!(next.request("GET", "cleanup", 200)["state"], "idle");
    assert_eq!(next.request("GET", "saved", 200), serde_json::json!([]));
}
