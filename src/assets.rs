//! Static files from `static/`, embedded in the binary at compile time and
//! served at the site root (e.g. `/aes.js`). Adding a file means adding a row here.

use hyper::header::HeaderValue;
use std::sync::LazyLock;

pub struct Asset {
    pub name: &'static str,
    pub content_type: &'static str,
    pub body: &'static [u8],
}

macro_rules! asset {
    ($name:literal, $content_type:literal) => {
        Asset {
            name: $name,
            content_type: $content_type,
            body: include_bytes!(concat!("../static/", $name)),
        }
    };
}

pub static ASSETS: &[Asset] = &[
    asset!("app.html", "text/html; charset=utf-8"),
    asset!("aes.js", "application/javascript; charset=utf-8"),
    asset!("passphrase.js", "application/javascript; charset=utf-8"),
    asset!("pico.min.css", "text/css; charset=utf-8"),
    asset!("RobotoMono-Regular.ttf", "font/ttf"),
    asset!("RobotoMono-Medium.ttf", "font/ttf"),
    asset!("favicon.ico", "image/x-icon"),
    asset!("favicon_full.jpg", "image/jpeg"),
];

pub const PAGE: &str = "app.html";

/// Strong ETags (FNV-1a of the content), index-aligned with [`ASSETS`].
static ETAGS: LazyLock<Vec<HeaderValue>> = LazyLock::new(|| {
    ASSETS
        .iter()
        .map(|a| {
            let hash = a.body.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
                (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
            });
            HeaderValue::from_str(&format!("\"{hash:016x}\"")).expect("ascii")
        })
        .collect()
});

pub fn find(name: &str) -> Option<(&'static Asset, &'static HeaderValue)> {
    let i = ASSETS.iter().position(|a| a.name == name)?;
    Some((&ASSETS[i], &ETAGS[i]))
}

/// True when an `If-None-Match` header value matches `etag`.
pub fn matches(if_none_match: &HeaderValue, etag: &HeaderValue) -> bool {
    let Ok(list) = if_none_match.to_str() else {
        return false;
    };
    let etag = etag.to_str().unwrap_or_default();
    list.split(',')
        .map(|t| t.trim())
        .any(|t| t == "*" || t.strip_prefix("W/").unwrap_or(t) == etag)
}
