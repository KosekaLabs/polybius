//! The web client's files, compressed once: each script, stylesheet, page and WebAssembly module is compressed the first
//! time a browser asks for it (in Brotli, or gzip for a browser without it), and the compressed bytes kept, so the
//! next browsers get them at once rather than the file compressed again for each.
//!
//! A file is known by the folder it is served from, its path in the address, and what the file server says of it (when
//! it last changed, its length): a new build of the client brings new files, compressed anew, in place of the old.
//! Two requests for a file not compressed yet wait for the same compression (a page's preload of its WebAssembly, and
//! the load itself, ask for it together). What is kept is held to [`KEPT`] bytes, the files used least lately dropped
//! first. The official client's files are compressed in Brotli as the server starts (see [`warm`]), before anyone asks.
//!
//! The rest of the server's answers (its API) are still compressed as they go, by the layer in `main`: an answer
//! compressed here says so (`Content-Encoding`), and that layer leaves it alone.

use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use axum::{
    body::{Body, Bytes},
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::Response,
};
use tokio::sync::OnceCell;
use tower::ServiceExt;
use tower_http::services::ServeDir;

/// The most bytes of compressed files kept, all folders together.
const KEPT: u64 = 256 * 1024 * 1024;
/// A file longer than this is served as it is (no client file is near it).
const LONGEST: u64 = 512 * 1024 * 1024;
/// Brotli's quality and window: quick enough for the largest client file as the server starts, and close to its best.
const BROTLI_QUALITY: u32 = 6;
const BROTLI_WINDOW: u32 = 22;

/// How a file is compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Encoding {
    Brotli,
    Gzip,
}

impl Encoding {
    fn header(self) -> HeaderValue {
        HeaderValue::from_static(match self {
            Encoding::Brotli => "br",
            Encoding::Gzip => "gzip",
        })
    }

    /// `bytes` compressed this way.
    fn compress(self, bytes: &[u8]) -> std::io::Result<Vec<u8>> {
        match self {
            Encoding::Brotli => {
                let mut out = Vec::with_capacity(bytes.len() / 3);
                let params = brotli::enc::BrotliEncoderParams {
                    quality: BROTLI_QUALITY as i32,
                    lgwin: BROTLI_WINDOW as i32,
                    size_hint: bytes.len(),
                    ..Default::default()
                };
                brotli::BrotliCompress(&mut &bytes[..], &mut out, &params)?;
                Ok(out)
            }
            Encoding::Gzip => {
                let mut encoder =
                    flate2::write::GzEncoder::new(Vec::with_capacity(bytes.len() / 3), flate2::Compression::default());
                encoder.write_all(bytes)?;
                encoder.finish()
            }
        }
    }
}

/// The encoding a request's `Accept-Encoding` takes, Brotli first: none when it takes neither (or refuses both with
/// `q=0`).
pub fn chosen(headers: &HeaderMap) -> Option<Encoding> {
    let mut brotli = false;
    let mut gzip = false;
    for value in headers.get_all(header::ACCEPT_ENCODING).iter().filter_map(|v| v.to_str().ok()) {
        for item in value.split(',') {
            let mut parts = item.split(';');
            let name = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
            let refused =
                parts.any(|p| p.trim().strip_prefix("q=").and_then(|q| q.trim().parse::<f32>().ok()).is_some_and(|q| q <= 0.0));
            match name.as_str() {
                "br" => brotli = !refused,
                "gzip" | "x-gzip" => gzip = !refused,
                "*" if !refused => {
                    brotli = true;
                    gzip = true;
                }
                _ => {}
            }
        }
    }
    if brotli {
        Some(Encoding::Brotli)
    } else if gzip {
        Some(Encoding::Gzip)
    } else {
        None
    }
}

/// Whether a file of this kind is worth compressing (images, fonts and sound are compressed already).
fn compressible(headers: &HeaderMap) -> bool {
    let Some(kind) = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) else { return false };
    let kind = kind.split(';').next().unwrap_or_default().trim();
    kind.starts_with("text/")
        || matches!(kind, "application/javascript" | "application/wasm" | "application/json" | "image/svg+xml")
}

/// A file as kept: what the file server said of it when it was compressed, and its compressed bytes once they are
/// (none when compressing it gained nothing).
struct Entry {
    changed: String,
    length: u64,
    bytes: OnceCell<Option<Bytes>>,
    used: AtomicU64,
}

type Key = (PathBuf, String, Encoding);

static KEPT_FILES: LazyLock<Mutex<HashMap<Key, Arc<Entry>>>> = LazyLock::new(Default::default);
/// Moves forward at each use, to tell which file was used least lately.
static CLOCK: AtomicU64 = AtomicU64::new(0);

/// The entry for a file, a new one if the file changed since (or was never asked for).
fn entry(key: Key, changed: &str, length: u64) -> Arc<Entry> {
    let mut kept = KEPT_FILES.lock().unwrap_or_else(PoisonError::into_inner);
    let found = kept.get(&key).filter(|e| e.changed == changed && e.length == length).cloned();
    let entry = found.unwrap_or_else(|| {
        let made = Arc::new(Entry { changed: changed.to_owned(), length, bytes: OnceCell::new(), used: AtomicU64::new(0) });
        kept.insert(key, made.clone());
        made
    });
    entry.used.store(CLOCK.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
    entry
}

/// Drops the files used least lately until what is kept fits in [`KEPT`].
fn trim() {
    let mut kept = KEPT_FILES.lock().unwrap_or_else(PoisonError::into_inner);
    let size = |e: &Entry| e.bytes.get().and_then(Option::as_ref).map_or(0, |b| b.len() as u64);
    let mut total: u64 = kept.values().map(|e| size(e)).sum();
    if total <= KEPT {
        return;
    }
    let mut by_use: Vec<(u64, Key, u64)> =
        kept.iter().map(|(k, e)| (e.used.load(Ordering::Relaxed), k.clone(), size(e))).collect();
    by_use.sort_by_key(|(used, ..)| *used);
    for (_, key, bytes) in by_use {
        if total <= KEPT {
            break;
        }
        kept.remove(&key);
        total -= bytes;
    }
}

/// Serves `request` from `folder` with `files` (a `ServeDir` of it), the file compressed once and kept when the
/// browser takes Brotli or gzip.
pub async fn serve(files: ServeDir, folder: &Path, request: Request) -> Response {
    let encoding = (request.method() == Method::GET && !request.headers().contains_key(header::RANGE))
        .then(|| chosen(request.headers()))
        .flatten();
    let path = request.uri().path().to_owned();
    let Ok(served) = files.oneshot(request).await;
    let response = served.map(Body::new);
    let Some(encoding) = encoding else { return response };
    compressed(response, folder, path, encoding).await
}

/// `response`, a whole file the file server gave, in `encoding` if it is worth it.
async fn compressed(response: Response, folder: &Path, path: String, encoding: Encoding) -> Response {
    let headers = response.headers();
    if response.status() != StatusCode::OK || headers.contains_key(header::CONTENT_ENCODING) || !compressible(headers) {
        return response;
    }
    let length = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok());
    let changed = headers.get(header::LAST_MODIFIED).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let (Some(length), Some(changed)) = (length, changed) else { return response };
    if length > LONGEST {
        return response;
    }
    let entry = entry((folder.to_path_buf(), path, encoding), &changed, length);
    let (mut parts, body) = response.into_parts();
    parts.headers.append(header::VARY, HeaderValue::from_static("accept-encoding"));
    // (The first to ask reads the file and compresses it; the others wait for it, and leave their own file unread.)
    let mut unread = Some(body);
    let mut read: Option<Bytes> = None;
    let (unread_now, read_now) = (&mut unread, &mut read);
    let kept = entry
        .bytes
        .get_or_try_init(|| async move {
            let body = unread_now.take().expect("only the first to ask compresses");
            let bytes = axum::body::to_bytes(body, LONGEST as usize).await.map_err(|_| ())?;
            *read_now = Some(bytes.clone());
            let packed =
                tokio::task::spawn_blocking(move || encoding.compress(&bytes)).await.map_err(|_| ())?.map_err(|_| ())?;
            Ok::<_, ()>((packed.len() < length as usize).then(|| Bytes::from(packed)))
        })
        .await;
    let body = match (kept, unread, read) {
        (Ok(Some(packed)), ..) => {
            parts.headers.insert(header::CONTENT_ENCODING, encoding.header());
            parts.headers.insert(header::CONTENT_LENGTH, HeaderValue::from(packed.len()));
            parts.headers.remove(header::ACCEPT_RANGES);
            Body::from(packed.clone())
        }
        // (Not worth compressing: the file as it is, as read here or still unread.)
        (Ok(None), Some(body), _) => body,
        (Ok(None), None, Some(bytes)) => Body::from(bytes),
        _ => {
            let mut failed = Response::new(Body::empty());
            *failed.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            return failed;
        }
    };
    trim();
    Response::from_parts(parts, body)
}

/// Compresses the official client's files in Brotli now, so that the first browser to load it gets them at once.
pub fn warm(web: PathBuf) {
    tokio::spawn(async move {
        let files = ServeDir::new(&web);
        let mut folders = vec![web.clone()];
        let mut paths = Vec::new();
        while let Some(folder) = folders.pop() {
            let Ok(entries) = std::fs::read_dir(&folder) else { continue };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_dir() {
                    folders.push(entry.path());
                } else if kind.is_file()
                    && let Ok(relative) = entry.path().strip_prefix(&web)
                    && let Some(relative) = relative.to_str()
                {
                    paths.push(format!("/{}", relative.replace(std::path::MAIN_SEPARATOR, "/")));
                }
            }
        }
        for path in paths {
            let Ok(request) =
                Request::builder().uri(percent_encoded(&path)).header(header::ACCEPT_ENCODING, "br").body(Body::empty())
            else {
                continue;
            };
            let response = serve(files.clone(), &web, request).await;
            // (Read to its end, so that an answer not compressed leaves no file open.)
            let _ = axum::body::to_bytes(response.into_body(), usize::MAX).await;
        }
    });
}

/// A path as an address takes it, its unusual characters percent-encoded.
fn percent_encoded(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// One folder's file service, compressing as [`serve`] does.
#[cfg(test)]
fn service(folder: PathBuf) -> impl tower::Service<Request, Response = Response, Error = std::convert::Infallible> + Clone {
    let files = ServeDir::new(&folder);
    tower::service_fn(move |request: Request| {
        let (files, folder) = (files.clone(), folder.clone());
        async move { Ok(serve(files, &folder, request).await) }
    })
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    fn get(path: &str, accept: Option<&str>) -> Request {
        let mut builder = Request::builder().uri(path);
        if let Some(accept) = accept {
            builder = builder.header(header::ACCEPT_ENCODING, accept);
        }
        builder.body(Body::empty()).unwrap()
    }

    /// A new empty folder for one test.
    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("polybius-static-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    async fn body(response: Response) -> Vec<u8> {
        axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap().to_vec()
    }

    fn unbrotli(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        brotli::Decompressor::new(bytes, 4096).read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn the_encoding_is_chosen_from_what_the_browser_takes() {
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_str(value).unwrap());
            chosen(&headers)
        };
        assert_eq!(with("gzip, deflate, br, zstd"), Some(Encoding::Brotli));
        assert_eq!(with("gzip, deflate"), Some(Encoding::Gzip));
        assert_eq!(with("br;q=0, gzip"), Some(Encoding::Gzip));
        assert_eq!(with("identity"), None);
        assert_eq!(with("*"), Some(Encoding::Brotli));
        assert_eq!(chosen(&HeaderMap::new()), None);
    }

    #[tokio::test]
    async fn a_file_is_compressed_once_and_kept_until_it_changes() {
        let folder = scratch("once");
        let script: String = (0..4000).map(|i| format!("let value{i} = {i};\n")).collect();
        std::fs::write(folder.join("app.js"), &script).unwrap();
        let site = service(folder.clone());

        let first = site.clone().oneshot(get("/app.js", Some("gzip, br"))).await.unwrap();
        assert_eq!(first.headers()[header::CONTENT_ENCODING], "br");
        assert_eq!(first.headers()[header::VARY], "accept-encoding");
        let first = body(first).await;
        assert!(first.len() < script.len() / 4);
        assert_eq!(unbrotli(&first), script.as_bytes());
        let key = (folder.clone(), "/app.js".to_owned(), Encoding::Brotli);
        let kept = KEPT_FILES.lock().unwrap()[&key].clone();

        // (The second browser gets the very bytes kept.)
        let second = body(site.clone().oneshot(get("/app.js", Some("br"))).await.unwrap()).await;
        assert_eq!(second, first);
        assert!(Arc::ptr_eq(&kept, &KEPT_FILES.lock().unwrap()[&key]));

        // (A browser without Brotli gets gzip, one without either the file as it is.)
        let gzip = site.clone().oneshot(get("/app.js", Some("gzip"))).await.unwrap();
        assert_eq!(gzip.headers()[header::CONTENT_ENCODING], "gzip");
        let mut unpacked = String::new();
        flate2::read::GzDecoder::new(&body(gzip).await[..]).read_to_string(&mut unpacked).unwrap();
        assert_eq!(unpacked, script);
        let plain = site.clone().oneshot(get("/app.js", None)).await.unwrap();
        assert!(!plain.headers().contains_key(header::CONTENT_ENCODING));
        assert_eq!(body(plain).await, script.as_bytes());

        // (A new build of the file is compressed anew.)
        let newer = format!("{script}// one more line\n");
        std::fs::write(folder.join("app.js"), &newer).unwrap();
        let file = std::fs::File::options().write(true).open(folder.join("app.js")).unwrap();
        file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        let third = body(site.clone().oneshot(get("/app.js", Some("br"))).await.unwrap()).await;
        assert_eq!(unbrotli(&third), newer.as_bytes());
    }

    #[tokio::test]
    async fn two_browsers_asking_together_wait_for_one_compression() {
        let folder = scratch("together");
        let module: Vec<u8> = (0..200_000u32).flat_map(|i| (i % 251).to_le_bytes()).collect();
        std::fs::write(folder.join("app_bg.wasm"), &module).unwrap();
        let site = service(folder.clone());
        let (a, b) = tokio::join!(
            site.clone().oneshot(get("/app_bg.wasm", Some("br"))),
            site.clone().oneshot(get("/app_bg.wasm", Some("br")))
        );
        let (a, b) = (body(a.unwrap()).await, body(b.unwrap()).await);
        assert_eq!(a, b);
        assert_eq!(unbrotli(&a), module);
    }

    #[tokio::test]
    async fn what_gains_nothing_ranges_and_pictures_are_served_as_they_are() {
        let folder = scratch("as-they-are");
        // (Bytes that do not compress, in a file of a kind that would be.)
        let mut noise = Vec::with_capacity(4096);
        let mut x: u32 = 2_463_534_242;
        for _ in 0..4096 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            noise.push(x as u8);
        }
        std::fs::write(folder.join("noise.json"), &noise).unwrap();
        std::fs::write(folder.join("logo.png"), [0u8; 2048]).unwrap();
        std::fs::write(folder.join("page.html"), "<p>hello</p>".repeat(500)).unwrap();
        let site = service(folder.clone());

        for _ in 0..2 {
            let served = site.clone().oneshot(get("/noise.json", Some("br"))).await.unwrap();
            assert!(!served.headers().contains_key(header::CONTENT_ENCODING));
            assert_eq!(body(served).await, noise);
        }
        let picture = site.clone().oneshot(get("/logo.png", Some("br"))).await.unwrap();
        assert!(!picture.headers().contains_key(header::CONTENT_ENCODING));
        let mut ranged = get("/page.html", Some("br"));
        ranged.headers_mut().insert(header::RANGE, HeaderValue::from_static("bytes=0-9"));
        let ranged = site.clone().oneshot(ranged).await.unwrap();
        assert_eq!(ranged.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(body(ranged).await, b"<p>hello</");
    }

    #[tokio::test]
    async fn the_official_client_is_compressed_as_the_server_starts() {
        let folder = scratch("warm");
        std::fs::create_dir(folder.join("ui")).unwrap();
        std::fs::write(folder.join("ui/my file.css"), "a { color: red }\n".repeat(400)).unwrap();
        warm(folder.clone());
        let key = (folder.clone(), "/ui/my%20file.css".to_owned(), Encoding::Brotli);
        for _ in 0..200 {
            let ready = KEPT_FILES.lock().unwrap().get(&key).is_some_and(|e| e.bytes.get().is_some_and(Option::is_some));
            if ready {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("the file was not compressed as the server started");
    }
}
