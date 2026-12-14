use serde::de::DeserializeOwned;
use std::io;

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    fn rpc_writable() -> u32;
    fn rpc_request(
        post: u32,
        preserve: u32,
        epoch: *const u8,
        epoch_len: usize,
        path: *const u8,
        path_len: usize,
    ) -> i32;
    fn rpc_start(
        prepare: u32,
        epoch: *const u8,
        epoch_len: usize,
        path: *const u8,
        path_len: usize,
    ) -> u32;
    fn rpc_poll(id: u32) -> i32;
    fn rpc_cancel(id: u32);
    fn rpc_read(ptr: *mut u8);
}

pub(super) fn writable() -> bool {
    unsafe { rpc_writable() != 0 }
}

// A negative length carries the server's UTF-8 error instead of JSON.
fn read<T: DeserializeOwned>(len: i32) -> io::Result<T> {
    let mut bytes = vec![0; len.unsigned_abs() as usize];
    unsafe { rpc_read(bytes.as_mut_ptr()) };
    if len < 0 {
        let message = String::from_utf8(bytes).map_err(io::Error::other)?;
        return Err(io::Error::other(message));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn request<T: DeserializeOwned>(
    epoch: &str,
    path: &str,
    post: bool,
    preserve: bool,
) -> io::Result<T> {
    if post && !writable() {
        return Err(io::Error::other("Open the full URL printed by Diskbloom"));
    }
    let len = unsafe {
        rpc_request(
            post.into(),
            preserve.into(),
            epoch.as_ptr(),
            epoch.len(),
            path.as_ptr(),
            path.len(),
        )
    };
    read(len)
}

pub(super) fn get<T: DeserializeOwned>(epoch: &str, path: &str) -> io::Result<T> {
    request(epoch, path, false, false)
}

pub(super) fn post<T: DeserializeOwned>(epoch: &str, path: &str) -> io::Result<T> {
    request(epoch, path, true, false)
}

pub(super) fn save_visible<T: DeserializeOwned>(epoch: &str, path: &str) -> io::Result<T> {
    request(epoch, path, true, true)
}

pub(super) struct Job {
    id: u32,
    epoch: String,
}

impl Job {
    pub fn start(epoch: &str, path: &str, prepare: bool) -> Self {
        let id = unsafe {
            rpc_start(
                prepare.into(),
                epoch.as_ptr(),
                epoch.len(),
                path.as_ptr(),
                path.len(),
            )
        };
        Self {
            id,
            epoch: epoch.to_owned(),
        }
    }

    pub fn poll<T: DeserializeOwned>(&self) -> io::Result<Option<T>> {
        let len = unsafe { rpc_poll(self.id) };
        (len != 0).then(|| read(len)).transpose()
    }

    pub fn post<T: DeserializeOwned>(&self, path: &str) -> io::Result<T> {
        post(&self.epoch, path)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        unsafe { rpc_cancel(self.id) };
    }
}
