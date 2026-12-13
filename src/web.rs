use crate::{model::Query, scan::Scan};
use serde::{Deserialize, Serialize};
use std::io::{self, Cursor};
use std::net::Ipv4Addr;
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
    if input.ids.is_empty() {
        return Some(Vec::new());
    }
    let ids = input
        .ids
        .split(',')
        .take(501)
        .map(str::parse)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    (ids.len() <= 500).then_some(ids)
}

fn handle(request: Request, scan: &Scan, hosts: &[String; 2]) -> io::Result<()> {
    let get = |key| {
        request
            .headers()
            .iter()
            .find(|h| h.field.equiv(key))
            .map(|h| h.value.as_str())
    };
    let local = get("Host").is_some_and(|host| {
        hosts.iter().any(|h| h == host)
            && get("Origin").is_none_or(|origin| origin.strip_prefix("http://") == Some(host))
    });
    if !local {
        return fail(request, 403, "Open the local Diskbloom address");
    }
    if request.method() != &Method::Get {
        return fail(request, 405, "Only GET is supported");
    }
    let url = request.url();
    if url.len() > 8192 {
        return fail(request, 414, "Query too long");
    }
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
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
            if !(1..=500).contains(&q.limit)
                || !(1..=6).contains(&q.depth)
                || !matches!(
                    q.sort.strip_prefix('-').unwrap_or(&q.sort),
                    "size" | "name" | "modified" | "files"
                )
                || q.offset > u32::MAX as usize
            {
                return fail(request, 400, "Invalid page, depth or sort");
            }
            match scan.view(&q) {
                Some(view) => json(request, &view),
                None => fail(request, 404, "Unknown directory"),
            }
        }
        "/api/collect" => match collection(query) {
            Some(ids) => json(request, &scan.collect(&ids)),
            None => fail(request, 400, "Expected up to 500 item IDs"),
        },
        _ => fail(request, 404, "Not found"),
    }
}

pub fn serve(scan: Scan, port: u16) -> io::Result<()> {
    let server = Server::http((Ipv4Addr::LOCALHOST, port)).map_err(io::Error::other)?;
    let addr = server.server_addr().to_ip().unwrap();
    let hosts = [addr.to_string(), format!("localhost:{}", addr.port())];
    println!("Diskbloom  http://{addr}/  ·  Press Ctrl-C to stop");
    for request in server.incoming_requests() {
        if let Err(e) = handle(request, &scan, &hosts)
            && !matches!(
                e.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
            )
        {
            eprintln!("diskbloom: {e}");
        }
    }
    Ok(())
}
