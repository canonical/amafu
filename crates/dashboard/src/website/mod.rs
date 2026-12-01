use std::sync::Arc;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::{get, get_service};
use tower_http::services::ServeDir;

mod docs;
mod releases;

const LANDING: &str = include_str!("../../assets/website/landing.html");
const IMAGES: &str = include_str!("../../assets/website/images.html");
const DOCS: &str = include_str!("../../assets/website/docs.html");
const APP_CSS: &str = include_str!("../../assets/app.css");
const SITE_CSS: &str = include_str!("../../assets/website/site.css");
const SITE_JS: &str = include_str!("../../assets/website/site.js");
const LOGO: &str = include_str!("../../assets/logo.svg");
const ICON: &str = include_str!("../../assets/icon.svg");
const SHOTS: [(&str, &str, &[u8]); 5] = [
    ("overview.png", "image/png", include_bytes!("../../assets/website/shots/overview.png")),
    ("vms.png", "image/png", include_bytes!("../../assets/website/shots/vms.png")),
    ("containers.png", "image/png", include_bytes!("../../assets/website/shots/containers.png")),
    ("installer-tour.gif", "image/gif", include_bytes!("../../assets/website/shots/installer-tour.gif")),
    ("join-invitation.png", "image/png", include_bytes!("../../assets/website/shots/join-invitation.png")),
];
const FONTS: [(&str, &[u8]); 3] = [
    ("ubuntu.woff2", include_bytes!("../../assets/fonts/ubuntu.woff2")),
    ("ubuntu-italic.woff2", include_bytes!("../../assets/fonts/ubuntu-italic.woff2")),
    ("ubuntu-mono.woff2", include_bytes!("../../assets/fonts/ubuntu-mono.woff2")),
];
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

fn asset(content_type: &'static str, contents: &'static str) -> axum::response::Response {
    (
        [(axum::http::header::CONTENT_TYPE, content_type), (axum::http::header::CACHE_CONTROL, "no-store")],
        contents,
    )
        .into_response()
}

async fn font(Path(name): Path<String>) -> axum::response::Response {
    match FONTS.iter().find(|(file, _)| *file == name) {
        Some((_, contents)) => (
            [
                (axum::http::header::CONTENT_TYPE, "font/woff2"),
                (axum::http::header::CACHE_CONTROL, IMMUTABLE),
            ],
            *contents,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn shot(Path(name): Path<String>) -> axum::response::Response {
    match SHOTS.iter().find(|(file, _, _)| *file == name) {
        Some((_, content_type, contents)) => (
            [
                (axum::http::header::CONTENT_TYPE, *content_type),
                (axum::http::header::CACHE_CONTROL, IMMUTABLE),
            ],
            *contents,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Clone)]
struct WebsiteState {
    releases_root: Arc<std::path::PathBuf>,
    docs_root: Arc<std::path::PathBuf>,
}

impl WebsiteState {
    fn from_environment() -> Self {
        Self { releases_root: Arc::new(releases::releases_root()), docs_root: Arc::new(docs::docs_root()) }
    }
}

use axum::response::IntoResponse;

pub fn router<State>() -> axum::Router<State>
where
    State: Clone + Send + Sync + 'static,
{
    let state = WebsiteState::from_environment();
    router_with_state(state)
}

pub fn standalone_router<State>(
    releases_root: std::path::PathBuf,
    docs_root: std::path::PathBuf,
) -> axum::Router<State>
where
    State: Clone + Send + Sync + 'static,
{
    let state = WebsiteState { releases_root: Arc::new(releases_root), docs_root: Arc::new(docs_root) };
    router_with_state(state)
}

fn router_with_state<State>(state: WebsiteState) -> axum::Router<State>
where
    State: Clone + Send + Sync + 'static,
{
    let file_service = get_service(ServeDir::new((*state.releases_root).clone()));
    axum::Router::new()
        .route("/", get(|| async { asset("text/html; charset=utf-8", LANDING) }))
        .route("/images", get(|| async { asset("text/html; charset=utf-8", IMAGES) }))
        .route("/docs", get(|| async { asset("text/html; charset=utf-8", DOCS) }))
        .route("/app.css", get(|| async { asset("text/css; charset=utf-8", APP_CSS) }))
        .route("/logo.svg", get(|| async { asset("image/svg+xml", LOGO) }))
        .route("/icon.svg", get(|| async { asset("image/svg+xml", ICON) }))
        .route("/shots/{name}", get(shot))
        .route("/fonts/{name}", get(font))
        .route("/site.css", get(|| async { asset("text/css; charset=utf-8", SITE_CSS) }))
        .route("/site.js", get(|| async { asset("text/javascript; charset=utf-8", SITE_JS) }))
        .route("/api/releases", get(releases::list))
        .route("/downloads/{track}/{version}/{arch}/{artifact}", get(releases::download))
        .route("/downloads/latest/{track}/{arch}/{artifact}", get(releases::latest_download))
        .route("/api/docs", get(docs::list))
        .route("/api/docs/{*path}", get(docs::document))
        .nest_service("/artifacts", file_service)
        .with_state(state)
}
