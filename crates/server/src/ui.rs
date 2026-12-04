//! 网页界面：`web/dist` 里的构建产物编译进程序（`npm run build` 生成，产物随仓库提交，
//! 所以只装 Rust 也能编译）。

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rust_embed::RustEmbed;

use crate::AppState;

#[derive(RustEmbed)]
#[folder = "web/dist"]
struct Assets;

/// 页面只允许加载自己的资源、只连自己的接口；禁止被别的网页嵌入。
const CSP: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

fn file(path: &str, immutable: bool) -> Response {
    let Some(f) = Assets::get(path) else {
        return (StatusCode::NOT_FOUND, "没有这个文件").into_response();
    };
    let mime = f.metadata.mimetype().to_owned();
    let mut resp = f.data.into_owned().into_response();
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&mime) {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if immutable {
            "public, max-age=31536000, immutable"
        } else {
            "no-store"
        }),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}

async fn index() -> Response {
    file("index.html", false)
}

/// 构建产物文件名带内容哈希，可以长期缓存。
async fn asset(Path(name): Path<String>) -> Response {
    if name.contains("..") || name.contains('\\') {
        return (StatusCode::BAD_REQUEST, "非法路径").into_response();
    }
    file(&format!("assets/{name}"), true)
}

async fn manifest() -> Response {
    let mut r = file("manifest.webmanifest", false);
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/manifest+json; charset=utf-8"),
    );
    r
}

async fn sw() -> Response {
    let mut r = file("sw.js", false);
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    r
}

async fn icon_svg() -> Response {
    file("icon.svg", true)
}

async fn icon_192() -> Response {
    file("icon-192.png", true)
}

async fn icon_512() -> Response {
    file("icon-512.png", true)
}

pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/", get(index))
        .route("/manifest.webmanifest", get(manifest))
        .route("/sw.js", get(sw))
        .route("/icon.svg", get(icon_svg))
        .route("/icon-192.png", get(icon_192))
        .route("/icon-512.png", get(icon_512))
        .route("/assets/{name}", get(asset))
}
