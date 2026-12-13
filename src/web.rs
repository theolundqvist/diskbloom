use crate::cleanup::{COUNTDOWN, Plan, nonce};
use crate::model::{Query, View};
use crate::session::{Session, State};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{self, Cursor};
use std::net::Ipv4Addr;
use std::time::Instant;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

fn header(key: &str, value: &str) -> Header {
    Header::from_bytes(key, value).unwrap()
}

fn send(request: Request, status: u16, mime: &str, body: &[u8]) -> io::Result<()> {
    request.respond(Response::new(
        StatusCode(status),
        vec![
            header("Content-Type", mime),
            header("Cache-Control", "no-store"),
            header("Content-Security-Policy", CSP),
            header("X-Content-Type-Options", "nosniff"),
            header("Cross-Origin-Resource-Policy", "same-origin"),
            header("Referrer-Policy", "no-referrer"),
        ],
        Cursor::new(body),
        Some(body.len()),
        None,
    ))
}

fn fail(request: Request, status: u16, message: &str) -> io::Result<()> {
    send(
        request,
        status,
        "text/plain; charset=utf-8",
        message.as_bytes(),
    )
}

fn json(request: Request, data: &impl Serialize) -> io::Result<()> {
    send(request, 200, "application/json", &serde_json::to_vec(data)?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Collection {
    ids: String,
}

fn collection(query: &str) -> Option<Vec<u32>> {
    let input = serde_urlencoded::from_str::<Collection>(query).ok()?;
    parse_ids(&input.ids)
}

fn parse_ids(value: &str) -> Option<Vec<u32>> {
    if value.is_empty() {
        return Some(Vec::new());
    }
    let ids = value
        .split(',')
        .take(501)
        .map(str::parse)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    (ids.len() <= 500).then_some(ids)
}

fn saved_ids(query: &str) -> Option<Vec<u32>> {
    if !query.starts_with("ids=") || query.contains('&') {
        return None;
    }
    let input = serde_urlencoded::from_str::<Collection>(query).ok()?;
    if !input.ids.bytes().all(|c| c.is_ascii_digit() || c == b',') {
        return None;
    }
    parse_ids(&input.ids)
}

#[derive(Serialize)]
struct BrowserView<'a> {
    #[serde(flatten)]
    view: &'a View,
    epoch: &'a str,
}

fn value<'a>(request: &'a Request, key: &'static str) -> Option<&'a str> {
    let mut headers = request.headers().iter().filter(|h| h.field.equiv(key));
    let header = headers.next()?;
    Some(if headers.next().is_none() {
        header.value.as_str()
    } else {
        ""
    })
}

fn revision(request: &Request) -> Result<Option<(&str, u64)>, ()> {
    match (
        value(request, "X-Diskbloom-Writer"),
        value(request, "X-Diskbloom-Revision"),
    ) {
        (None, None) => Ok(None),
        (Some(writer), Some(seq))
            if (1..=64).contains(&writer.len())
                && writer
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                && seq.bytes().all(|c| c.is_ascii_digit()) =>
        {
            Ok(Some((writer, seq.parse().map_err(|_| ())?)))
        }
        _ => Err(()),
    }
}

struct Browser {
    key: String,
    epoch: String,
    revisions: HashMap<String, u64>,
    pending: Option<(String, Plan)>,
    refreshing: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    ticket: String,
}

fn handle(
    request: Request,
    scan: &mut Session,
    hosts: &[String; 2],
    browser: &mut Browser,
) -> io::Result<()> {
    let get = |key| value(&request, key);
    let local = get("Host").is_some_and(|host| {
        hosts.iter().any(|h| h == host)
            && get("Origin").is_none_or(|origin| origin.strip_prefix("http://") == Some(host))
    });
    if !local {
        return fail(request, 403, "Open the local Diskbloom address");
    }
    let url = request.url();
    if url.len() > 8192 {
        return fail(request, 414, "Query too long");
    }
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    if browser.refreshing && path.starts_with("/api/") && scan.status()? == State::Updated {
        scan.latest()?;
        browser.refreshing = false;
        browser.epoch = nonce()?;
    }
    let epoch = &browser.epoch;
    let revisions = &mut browser.revisions;
    if request.method() == &Method::Post
        && matches!(
            path,
            "/api/saved" | "/api/prepare" | "/api/confirm" | "/api/delete"
        )
    {
        if get("X-Diskbloom") != Some("1")
            || get("X-Diskbloom-Key") != Some(&browser.key)
            || get("Origin").is_none()
        {
            return fail(request, 403, "Open the full URL printed by Diskbloom");
        }
        if get("X-Diskbloom-Epoch") != Some(epoch.as_str()) {
            return fail(request, 409, "Reload the explorer to use the current index");
        }
        if browser.refreshing {
            return fail(request, 423, "Wait for the map to refresh");
        }
        if request.body_length().unwrap_or(0) != 0 || get("Transfer-Encoding").is_some() {
            return fail(request, 400, "Unexpected request body");
        }
        if matches!(path, "/api/confirm" | "/api/delete") {
            let Ok(input) = serde_urlencoded::from_str::<Confirmation>(query) else {
                return fail(request, 400, "Expected a review ticket");
            };
            let Some((ticket, mut plan)) = browser.pending.take() else {
                return fail(request, 403, "Review the collector again");
            };
            let now = Instant::now();
            if input.ticket != ticket || now >= plan.expires {
                return fail(request, 403, "Review the collector again");
            }
            if path == "/api/confirm" {
                if plan.deadline.is_some() {
                    return fail(request, 403, "Review the collector again");
                }
                plan.confirm(now);
                let ticket = nonce()?;
                let result = serde_json::json!({ "ticket": ticket });
                browser.pending = Some((ticket, plan));
                return json(request, &result);
            }
            let next_epoch = nonce()?;
            return match plan.execute(scan) {
                Ok(outcome) => {
                    browser.epoch = next_epoch;
                    revisions.clear();
                    browser.refreshing = !matches!(scan.status(), Ok(State::Ready) | Err(_));
                    json(request, &outcome)
                }
                Err(e) => fail(request, 422, &e.to_string()),
            };
        }
        let Ok(writer) = revision(&request) else {
            return fail(request, 400, "Invalid collector revision");
        };
        let Some(ids) = saved_ids(query) else {
            return fail(request, 400, "Expected up to 500 item IDs");
        };
        if path == "/api/prepare" {
            browser.pending = None;
            let plan = match Plan::prepare(scan, &ids) {
                Ok(p) => p,
                Err(e) => return fail(request, 422, &e.to_string()),
            };
            let ticket = nonce()?;
            let result = serde_json::json!({
                "ticket": ticket,
                "countdown_ms": COUNTDOWN.as_millis(),
                "review": plan.review,
            });
            browser.pending = Some((ticket, plan));
            return json(request, &result);
        }
        if let Some((key, seq)) = writer
            && revisions.get(key).is_some_and(|last| *last >= seq)
        {
            return match scan.saved() {
                Ok(items) => json(request, &items),
                Err(_) => fail(request, 500, "Could not read the collector"),
            };
        }
        let saved = match get("X-Diskbloom-Preserve-Pending") {
            Some("1") => scan.save_visible(ids),
            None => scan.save(ids),
            _ => return fail(request, 400, "Invalid collector action"),
        };
        return match saved {
            Ok(items) => {
                browser.pending = None;
                if let Some((key, seq)) = writer {
                    revisions.insert(key.to_owned(), seq);
                }
                json(request, &items)
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                fail(request, 400, "Unknown or changed collector item")
            }
            Err(_) => fail(request, 500, "Could not save the collector"),
        };
    }
    if request.method() != &Method::Get {
        return fail(request, 405, "Method not supported");
    }
    match path {
        "/" => send(
            request,
            200,
            "text/html; charset=utf-8",
            include_bytes!("../web/index.html"),
        ),
        "/app.js" => send(
            request,
            200,
            "text/javascript; charset=utf-8",
            include_bytes!("../web/app.js"),
        ),
        "/style.css" => send(
            request,
            200,
            "text/css; charset=utf-8",
            include_bytes!("../web/style.css"),
        ),
        "/favicon.ico" => send(request, 204, "image/x-icon", &[]),
        _ if get("X-Diskbloom") != Some("1") => fail(request, 403, "Use the local explorer"),
        "/api/view" => {
            let Ok(q) = serde_urlencoded::from_str::<Query>(query) else {
                return fail(request, 400, "Invalid query");
            };
            if !q.valid() {
                return fail(request, 400, "Invalid page, depth or sort");
            }
            match scan.view(&q)? {
                Some(mut view) => {
                    view.scanning |= browser.refreshing;
                    json(request, &BrowserView { view: &view, epoch })
                }
                None => fail(request, 404, "Unknown directory"),
            }
        }
        "/api/saved" if !query.is_empty() => fail(request, 400, "Unexpected query"),
        "/api/saved" => match scan.saved() {
            Ok(items) => json(request, &items),
            Err(_) => fail(request, 500, "Could not read the collector"),
        },
        "/api/collect" => match collection(query) {
            Some(ids) => json(request, &scan.collect(ids)?),
            None => fail(request, 400, "Expected up to 500 item IDs"),
        },
        _ => fail(request, 404, "Not found"),
    }
}

pub fn serve(mut scan: Session, port: u16) -> io::Result<()> {
    let server = Server::http((Ipv4Addr::LOCALHOST, port)).map_err(io::Error::other)?;
    let addr = server.server_addr().to_ip().unwrap();
    let hosts = [addr.to_string(), format!("localhost:{}", addr.port())];
    let mut browser = Browser {
        key: nonce()?,
        epoch: nonce()?,
        revisions: HashMap::new(),
        pending: None,
        refreshing: false,
    };
    println!(
        "Diskbloom  http://{addr}/#key={}  ·  Keep this link private  ·  Press Ctrl-C to stop",
        browser.key
    );
    loop {
        let request = if let Some((_, plan)) = &browser.pending {
            let Some(request) =
                server.recv_timeout(plan.expires.saturating_duration_since(Instant::now()))?
            else {
                browser.pending = None;
                continue;
            };
            request
        } else {
            server.recv()?
        };
        if let Err(e) = handle(request, &mut scan, &hosts, &mut browser)
            && !matches!(
                e.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
            )
        {
            eprintln!("diskbloom: {e}");
        }
    }
}
