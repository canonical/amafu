use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::WebsiteState;

static SHA_CACHE: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Deserialize)]
pub(super) struct ReleaseQuery {
    track: Option<String>,
    arch: Option<String>,
    #[serde(rename = "q")]
    search: Option<String>,
    limit: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseList {
    generated_at: String,
    items: Vec<ReleaseItem>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseItem {
    version: String,
    track: String,
    arch: String,
    published_at: String,
    image_file_name: String,
    manifest_file_name: String,
    image_sha256: String,
    manifest_sha256: String,
    image_size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    installer_size: Option<u64>,
    downloads: DownloadLinks,
}

#[derive(Clone, Serialize)]
struct DownloadLinks {
    image: String,
    manifest: String,
    sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    installer: Option<String>,
}

#[derive(Clone)]
struct ReleaseSource {
    version: String,
    track: String,
    arch: String,
    published_at: String,
    image_path: PathBuf,
    image_file_name: String,
    image_size: u64,
    signed_manifest: Option<PathBuf>,
    installer: Option<PathBuf>,
}

const IMAGE_FILE: &str = "node-image.tar";
const SIGNED_MANIFEST_FILE: &str = "node-image.json";
const INSTALLER_FILE: &str = "amafu-installer.img";

fn present(path: PathBuf) -> Option<PathBuf> {
    path.is_file().then_some(path)
}

pub(super) fn releases_root() -> PathBuf {
    std::env::var("AMAFU_WEBSITE_RELEASES_DIR")
        .map_or_else(|_| PathBuf::from("/home/ubuntu/amafu/target/lab-release"), PathBuf::from)
}

fn looks_like_release_version(version: &str) -> bool {
    let mut parts = version.split('.');
    let Some(year) = parts.next() else {
        return false;
    };
    let Some(month) = parts.next() else {
        return false;
    };
    let Some(revision) = parts.next() else {
        return false;
    };
    let revision_prefix = revision.split('-').next().unwrap_or(revision);
    year.len() == 2
        && month.len() == 2
        && year.chars().all(|character| character.is_ascii_digit())
        && month.chars().all(|character| character.is_ascii_digit())
        && revision_prefix.chars().all(|character| character.is_ascii_digit())
}

fn track_for(version: &str) -> String {
    if looks_like_release_version(version) { String::from("stable") } else { String::from("edge") }
}

fn to_published_at(metadata: &std::fs::Metadata) -> String {
    let modified = metadata.modified().ok();
    let datetime = modified
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|seconds| i64::try_from(seconds.as_secs()).ok())
        .and_then(|seconds| time::OffsetDateTime::from_unix_timestamp(seconds).ok())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    datetime
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| String::from("1970-01-01T00:00:00Z"))
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn cached_hash(path: &Path) -> std::io::Result<String> {
    if let Ok(cache) = SHA_CACHE.lock()
        && let Some(existing) = cache.get(path)
    {
        return Ok(existing.clone());
    }
    let hash = hash_file(path)?;
    if let Ok(mut cache) = SHA_CACHE.lock() {
        cache.insert(path.to_path_buf(), hash.clone());
    }
    Ok(hash)
}

fn release_sources(root: &Path) -> Vec<ReleaseSource> {
    let entries =
        std::fs::read_dir(root).ok().into_iter().flat_map(|directory| directory.filter_map(Result::ok));
    let mut releases = entries
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() {
                return None;
            }
            let version = entry.file_name().to_string_lossy().to_string();
            let image_path = path.join(IMAGE_FILE);
            let metadata = image_path.metadata().ok()?;
            Some(ReleaseSource {
                version: version.clone(),
                track: track_for(&version),
                arch: String::from("amd64"),
                published_at: to_published_at(&metadata),
                image_path,
                image_file_name: format!("node-image-{version}.tar"),
                image_size: metadata.len(),
                signed_manifest: present(path.join(SIGNED_MANIFEST_FILE)),
                installer: present(path.join(INSTALLER_FILE)),
            })
        })
        .collect::<Vec<_>>();
    releases.sort_by(|left, right| {
        right.published_at.cmp(&left.published_at).then_with(|| right.version.cmp(&left.version))
    });
    releases
}

fn item(release: &ReleaseSource) -> ReleaseItem {
    let manifest_name = format!("manifest-{}.json", release.version);
    ReleaseItem {
        version: release.version.clone(),
        track: release.track.clone(),
        arch: release.arch.clone(),
        published_at: release.published_at.clone(),
        image_file_name: release.image_file_name.clone(),
        manifest_file_name: manifest_name,
        image_sha256: cached_hash(release.image_path.as_path()).unwrap_or_default(),
        manifest_sha256: release
            .signed_manifest
            .as_ref()
            .and_then(|path| cached_hash(path).ok())
            .unwrap_or_default(),
        image_size: release.image_size,
        installer_size: release
            .installer
            .as_ref()
            .and_then(|path| path.metadata().ok())
            .map(|metadata| metadata.len()),
        downloads: DownloadLinks {
            image: format!("/downloads/{}/{}/{}/image", release.track, release.version, release.arch),
            manifest: format!("/downloads/{}/{}/{}/manifest", release.track, release.version, release.arch),
            sha256: format!("/downloads/{}/{}/{}/sha256", release.track, release.version, release.arch),
            installer: release.installer.as_ref().map(|_| {
                format!("/downloads/{}/{}/{}/installer", release.track, release.version, release.arch)
            }),
        },
    }
}

fn list_filtered(root: &Path, query: &ReleaseQuery) -> Vec<ReleaseItem> {
    let search = query.search.as_ref().map(|value| value.to_lowercase());
    let mut releases = release_sources(root)
        .into_iter()
        .filter(|release| query.track.as_ref().is_none_or(|track| release.track.eq_ignore_ascii_case(track)))
        .filter(|release| query.arch.as_ref().is_none_or(|arch| release.arch.eq_ignore_ascii_case(arch)))
        .filter(|release| {
            search.as_ref().is_none_or(|phrase| {
                release.version.to_lowercase().contains(phrase)
                    || release.track.to_lowercase().contains(phrase)
                    || release.arch.to_lowercase().contains(phrase)
            })
        })
        .map(|release| item(&release))
        .collect::<Vec<_>>();
    if let Some(limit) = query.limit {
        releases.truncate(limit.min(200));
    }
    releases
}

pub(super) async fn list(State(state): State<WebsiteState>, Query(query): Query<ReleaseQuery>) -> Response {
    Json(ReleaseList {
        generated_at: time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| String::from("1970-01-01T00:00:00Z")),
        items: list_filtered(state.releases_root.as_path(), &query),
    })
    .into_response()
}

fn find_release(root: &Path, track: &str, version: &str, arch: &str) -> Option<ReleaseSource> {
    release_sources(root)
        .into_iter()
        .find(|release| release.track == track && release.version == version && release.arch == arch)
}

fn latest_release(root: &Path, track: &str, arch: &str) -> Option<ReleaseSource> {
    release_sources(root).into_iter().find(|release| release.track == track && release.arch == arch)
}

fn manifest(release: &ReleaseSource, host: &str) -> serde_json::Value {
    let image_sha256 = cached_hash(release.image_path.as_path()).unwrap_or_else(|_| String::new());
    serde_json::json!({
        "version": release.version,
        "track": release.track,
        "architecture": release.arch,
        "publishedAt": release.published_at,
        "bundle": {
            "file": release.image_file_name,
            "sha256": image_sha256,
            "url": format!("https://{host}/downloads/{}/{}/{}/image", release.track, release.version, release.arch)
        }
    })
}

fn file_redirect(release: &ReleaseSource, file: &str) -> Response {
    Redirect::temporary(&format!("/artifacts/{}/{file}", release.version)).into_response()
}

fn manifest_response(release: &ReleaseSource, host: &str) -> Response {
    if let Some(signed) = release.signed_manifest.as_ref().and_then(|path| std::fs::read_to_string(path).ok())
    {
        return (
            [
                (axum::http::header::CONTENT_TYPE, "application/json"),
                (axum::http::header::CACHE_CONTROL, "no-store"),
            ],
            signed,
        )
            .into_response();
    }
    (
        [
            (axum::http::header::CONTENT_TYPE, "application/json"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        serde_json::to_string_pretty(&manifest(release, host)).unwrap_or_else(|_| String::from("{}")),
    )
        .into_response()
}

fn checksum_response(release: &ReleaseSource) -> Response {
    let image_sha256 = cached_hash(release.image_path.as_path()).unwrap_or_else(|_| String::new());
    (
        [
            (axum::http::header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        format!("{}  {}\n", image_sha256, release.image_file_name),
    )
        .into_response()
}

fn artifact_response(release: &ReleaseSource, artifact: &str, host: &str) -> Response {
    match artifact {
        "image" => file_redirect(release, IMAGE_FILE),
        "installer" if release.installer.is_some() => file_redirect(release, INSTALLER_FILE),
        "manifest" => manifest_response(release, host),
        "sha256" => checksum_response(release),
        _ => (StatusCode::NOT_FOUND, "unknown artifact").into_response(),
    }
}

fn host(headers: &axum::http::HeaderMap) -> String {
    headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .map_or_else(|| String::from("localhost"), str::to_owned)
}

pub(super) async fn download(
    State(state): State<WebsiteState>,
    headers: axum::http::HeaderMap,
    AxumPath((track, version, arch, artifact)): AxumPath<(String, String, String, String)>,
) -> Response {
    match find_release(state.releases_root.as_path(), &track, &version, &arch) {
        Some(release) => artifact_response(&release, &artifact, &host(&headers)),
        None => (StatusCode::NOT_FOUND, "release not found").into_response(),
    }
}

pub(super) async fn latest_download(
    State(state): State<WebsiteState>,
    headers: axum::http::HeaderMap,
    AxumPath((track, arch, artifact)): AxumPath<(String, String, String)>,
) -> Response {
    match latest_release(state.releases_root.as_path(), &track, &arch) {
        Some(release) => artifact_response(&release, &artifact, &host(&headers)),
        None => (StatusCode::NOT_FOUND, "release not found").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_version_detection() {
        assert!(looks_like_release_version("26.11.24"));
        assert!(!looks_like_release_version("a38454b"));
    }
}
