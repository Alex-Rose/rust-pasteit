mod assets;
mod log;
mod store;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Version};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::borrow::Cow;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use store::{PUBLIC_USER, PasteId, Store};
use tokio::net::TcpListener;

/// Maximum paste size in bytes; larger bodies get 413.
const MAX_BODY: usize = 100 * 1024;

type Resp = Response<Full<Bytes>>;

struct Config {
    bind: IpAddr,
    port: u16,
    link_base: String,
    log_path: Option<PathBuf>,
}

impl Config {
    fn from_env() -> Result<Self, String> {
        let var = |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.into());
        let port: u16 = var("PASTE_PORT", "4000")
            .parse()
            .map_err(|e| format!("PASTE_PORT: {e}"))?;
        let bind: IpAddr = var("PASTE_BIND", "0.0.0.0")
            .parse()
            .map_err(|e| format!("PASTE_BIND: {e}"))?;
        let host = var("PASTE_HOST", "127.0.0.1");
        let public = var("PASTE_PUBLIC_URL", "");
        let link_base = if public.is_empty() {
            format!("http://{host}:{port}")
        } else {
            public.trim_end_matches('/').to_owned()
        };
        let log = var("PASTE_LOG", "");
        let log_path = (!log.is_empty()).then(|| PathBuf::from(log));
        Ok(Config { bind, port, link_base, log_path })
    }
}

struct App {
    link_base: String,
    store: Mutex<Store>,
    log: log::AccessLog,
}

impl App {
    fn store(&self) -> MutexGuard<'_, Store> {
        // A panic can't leave Store half-updated in a way that matters; keep serving.
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn link(&self, id: PasteId, encrypted: bool) -> String {
        let kind = if encrypted { 'v' } else { 'p' };
        format!("{}/{kind}/{id}", self.link_base)
    }
}

fn main() {
    let config = Config::from_env().unwrap_or_else(|e| {
        eprintln!("Invalid configuration: {e}");
        std::process::exit(1);
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .expect("tokio runtime");
    if let Err(e) = runtime.block_on(serve(config)) {
        eprintln!("Server error: {e}");
        std::process::exit(1);
    }
}

async fn serve(config: Config) -> std::io::Result<()> {
    let app = Arc::new(App {
        link_base: config.link_base,
        store: Mutex::new(Store::new()),
        log: log::AccessLog::open(config.log_path.as_deref()),
    });
    let listener = TcpListener::bind((config.bind, config.port)).await?;
    println!("Listening on port {}", config.port);

    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(conn) => conn,
            Err(e) => {
                // e.g. out of file descriptors: back off instead of spinning.
                eprintln!("accept: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let app = app.clone();
        tokio::spawn(async move {
            let service = service_fn(move |req| handle(app.clone(), peer, req));
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(30))
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

async fn handle(app: Arc<App>, peer: SocketAddr, req: Request<Incoming>) -> Result<Resp, Infallible> {
    let start = Instant::now();
    let method = req.method().clone();
    let target = req.uri().path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let version = match req.version() {
        Version::HTTP_10 => "1.0",
        _ => "1.1",
    };
    let real_ip = req
        .headers()
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_owned();

    let mut resp = route(&app, req).await;

    let headers = resp.headers_mut();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    if method != Method::OPTIONS {
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type, x-json-web-token"),
        );
    }

    let status = resp.status();
    let length = match hyper::body::Body::size_hint(resp.body()).exact() {
        Some(0) if matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED) => "-".into(),
        Some(n) => n.to_string(),
        None => "-".into(),
    };
    app.log.write(&format!(
        "[{}] {real_ip} {} - {method} {target} HTTP/{version} {} {length} - {:.3} ms\n",
        log::clf_now(),
        peer.ip(),
        status.as_u16(),
        start.elapsed().as_secs_f64() * 1000.0,
    ));
    Ok(resp)
}

/// Which handler a POST goes to; owned so the request body can be consumed afterwards.
struct Create {
    uid: String,
    encrypted: bool,
}

async fn route(app: &App, req: Request<Incoming>) -> Resp {
    let method = req.method();
    if method == Method::OPTIONS {
        return preflight(&req);
    }
    let is_get = method == Method::GET || method == Method::HEAD;
    let path = req.uri().path();
    let if_none_match = req.headers().get(header::IF_NONE_MATCH);

    if is_get && let Some((asset, etag)) = path.strip_prefix('/').and_then(assets::find) {
        return asset_response(asset, etag, if_none_match);
    }

    let segs = match segments(path) {
        Ok(s) => s,
        Err(status) => return empty(status),
    };
    let is = |i: usize, lit: &str| segs[i].eq_ignore_ascii_case(lit);

    if is_get {
        return match segs.len() {
            0 => page(if_none_match),
            1 if is(0, "e") => page(if_none_match),
            2 if is(0, "u") || is(0, "e") || is(0, "v") => page(if_none_match),
            2 if is(0, "p") => raw(app, &segs[1]),
            3 if is(0, "u") && is(2, "recent") => recent(app, &segs[1]),
            _ => empty(StatusCode::NOT_FOUND),
        };
    }

    if method == Method::POST {
        let create = match segs.len() {
            1 if is(0, "paste") || is(0, "secure") => Create {
                uid: PUBLIC_USER.to_owned(),
                encrypted: is(0, "secure"),
            },
            3 if is(0, "u") && (is(2, "paste") || is(2, "secure")) => Create {
                uid: segs[1].clone().into_owned(),
                encrypted: is(2, "secure"),
            },
            _ => return empty(StatusCode::NOT_FOUND),
        };
        drop(segs);
        return create_paste(app, create, req.into_body()).await;
    }

    empty(StatusCode::NOT_FOUND)
}

/// Splits a path into percent-decoded segments. One trailing slash is
/// ignored; empty segments never match a route.
fn segments(path: &str) -> Result<Vec<Cow<'_, str>>, StatusCode> {
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.strip_suffix('/').unwrap_or(path);
    if path.is_empty() {
        return Ok(Vec::new());
    }
    path.split('/')
        .map(|seg| {
            if seg.is_empty() {
                Err(StatusCode::NOT_FOUND)
            } else {
                percent_decode(seg).ok_or(StatusCode::BAD_REQUEST)
            }
        })
        .collect()
}

fn percent_decode(s: &str) -> Option<Cow<'_, str>> {
    if !s.contains('%') {
        return Some(Cow::Borrowed(s));
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = b.get(i + 1..i + 3).filter(|h| h.iter().all(u8::is_ascii_hexdigit))?;
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok().map(Cow::Owned)
}

fn response(status: StatusCode, content_type: Option<&'static str>, body: Bytes) -> Resp {
    let mut resp = Response::new(Full::new(body));
    *resp.status_mut() = status;
    if let Some(ct) = content_type {
        resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
    }
    resp
}

fn empty(status: StatusCode) -> Resp {
    response(status, None, Bytes::new())
}

fn json(status: StatusCode, body: String) -> Resp {
    response(status, Some("application/json; charset=utf-8"), Bytes::from(body))
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn asset_response(asset: &assets::Asset, etag: &HeaderValue, if_none_match: Option<&HeaderValue>) -> Resp {
    let mut resp = if if_none_match.is_some_and(|inm| assets::matches(inm, etag)) {
        empty(StatusCode::NOT_MODIFIED)
    } else {
        response(StatusCode::OK, Some(asset.content_type), Bytes::from_static(asset.body))
    };
    let headers = resp.headers_mut();
    headers.insert(header::ETAG, etag.clone());
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=0"));
    resp
}

/// Every page route serves the same single-page app; it picks its mode from the URL.
fn page(if_none_match: Option<&HeaderValue>) -> Resp {
    let (asset, etag) = assets::find(assets::PAGE).expect("app.html is embedded");
    asset_response(asset, etag, if_none_match)
}

fn preflight(req: &Request<Incoming>) -> Resp {
    let mut resp = empty(StatusCode::NO_CONTENT);
    let headers = resp.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET,HEAD,PUT,PATCH,POST,DELETE"),
    );
    if let Some(requested) = req.headers().get(header::ACCESS_CONTROL_REQUEST_HEADERS) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, requested.clone());
        headers.insert(header::VARY, HeaderValue::from_static("Access-Control-Request-Headers"));
    }
    resp
}

fn raw(app: &App, id: &str) -> Resp {
    let data = PasteId::parse(id).and_then(|id| app.store().get(id).map(|p| p.data.clone()));
    match data {
        Some(data) => {
            let mut resp = response(StatusCode::OK, Some("text/plain; charset=utf-8"), data);
            resp.headers_mut()
                .insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
            resp
        }
        None => empty(StatusCode::NOT_FOUND),
    }
}

fn recent(app: &App, uid: &str) -> Resp {
    let links: Vec<String> = app
        .store()
        .recent(uid)
        .into_iter()
        .map(|(id, encrypted)| json_string(&app.link(id, encrypted)))
        .collect();
    json(StatusCode::OK, format!(r#"{{"success":true,"links":[{}]}}"#, links.join(",")))
}

async fn create_paste(app: &App, create: Create, body: Incoming) -> Resp {
    let bytes = match Limited::new(body, MAX_BODY).collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(e) if e.downcast_ref::<LengthLimitError>().is_some() => {
            return empty(StatusCode::PAYLOAD_TOO_LARGE);
        }
        Err(_) => return empty(StatusCode::BAD_REQUEST),
    };
    // Copy into an exactly-sized buffer: `bytes` may be a view into a larger
    // connection read buffer that would otherwise stay alive with the paste.
    let data = match String::from_utf8_lossy(&bytes) {
        Cow::Borrowed(_) => Bytes::copy_from_slice(&bytes),
        Cow::Owned(fixed) => Bytes::from(fixed.into_boxed_str().into_boxed_bytes()),
    };
    drop(bytes);

    let id = app.store().add(&create.uid, data, create.encrypted);
    match id {
        Some(id) => {
            let link = json_string(&app.link(id, create.encrypted));
            json(
                StatusCode::OK,
                format!(r#"{{"success":true,"message":{link},"link":{link}}}"#),
            )
        }
        None => json(
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"success":false,"message":"No paste ids left."}"#.to_owned(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_decodes_segments() {
        assert!(segments("/").unwrap().is_empty());
        assert_eq!(segments("/u/bob/").unwrap(), ["u", "bob"]);
        assert_eq!(segments("/u/a%20b/recent").unwrap(), ["u", "a b", "recent"]);
        assert_eq!(segments("/u//recent"), Err(StatusCode::NOT_FOUND));
        assert_eq!(segments("/u/%zz"), Err(StatusCode::BAD_REQUEST));
        assert_eq!(segments("/u/%ff"), Err(StatusCode::BAD_REQUEST));
    }

    #[test]
    fn escapes_json() {
        assert_eq!(json_string("a\"b\\c\n"), r#""a\"b\\c\u000a""#);
    }
}
