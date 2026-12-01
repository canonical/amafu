use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use pulldown_cmark::{Options, Parser, html};
use serde::Serialize;

use super::WebsiteState;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DocsIndex {
    items: Vec<DocsItem>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DocsItem {
    path: String,
    title: String,
    category: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DocPage {
    path: String,
    title: String,
    html: String,
}

pub(super) fn docs_root() -> PathBuf {
    std::env::var("AMAFU_WEBSITE_DOCS_DIR")
        .map_or_else(|_| PathBuf::from("/home/ubuntu/amafu/docs"), PathBuf::from)
}

fn markdown_files(root: &Path) -> Vec<PathBuf> {
    let mut pending = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(path) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(path) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let entry_path = entry.path();
            if entry_path.is_dir() {
                pending.push(entry_path);
            } else if entry_path.extension().is_some_and(|extension| extension == "md") {
                files.push(entry_path);
            }
        }
    }
    files.sort();
    files
}

fn title_for(path: &str, content: &str) -> String {
    content
        .lines()
        .find_map(|line| line.strip_prefix("# "))
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map_or_else(
            || {
                std::path::Path::new(path)
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .map_or_else(|| String::from("Document"), str::to_owned)
            },
            str::to_owned,
        )
}

fn category_for(relative: &Path) -> String {
    relative
        .components()
        .next()
        .and_then(|component| component.as_os_str().to_str())
        .map_or_else(|| String::from("general"), str::to_owned)
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(root).ok().map(|relative| relative.to_string_lossy().replace('\\', "/"))
}

fn without_title(content: &str) -> &str {
    let trimmed = content.trim_start();
    if !trimmed.starts_with("# ") {
        return content;
    }
    trimmed.split_once('\n').map_or("", |(_, rest)| rest)
}

fn markdown_to_html(markdown: &str) -> String {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    let parser = Parser::new_ext(markdown, options);
    let mut rendered = String::new();
    html::push_html(&mut rendered, parser);
    rendered
}

pub(super) async fn list(State(state): State<WebsiteState>) -> Response {
    let items = markdown_files(state.docs_root.as_path())
        .into_iter()
        .filter_map(|path| {
            let relative_path = relative(state.docs_root.as_path(), &path)?;
            let content = std::fs::read_to_string(&path).ok()?;
            Some(DocsItem {
                path: relative_path.clone(),
                title: title_for(&relative_path, &content),
                category: category_for(Path::new(&relative_path)),
            })
        })
        .collect::<Vec<_>>();
    Json(DocsIndex { items }).into_response()
}

fn validate_path(root: &Path, requested: &str) -> Option<PathBuf> {
    if requested.contains("..") {
        return None;
    }
    let full = root.join(requested);
    let canonical = full.canonicalize().ok()?;
    let canonical_root = root.canonicalize().ok()?;
    if canonical.starts_with(canonical_root)
        && canonical.extension().is_some_and(|extension| extension == "md")
    {
        Some(canonical)
    } else {
        None
    }
}

pub(super) async fn document(
    State(state): State<WebsiteState>,
    AxumPath(path): AxumPath<String>,
) -> Response {
    let Some(file) = validate_path(state.docs_root.as_path(), &path) else {
        return (StatusCode::NOT_FOUND, "document not found").into_response();
    };
    let Ok(content) = std::fs::read_to_string(&file) else {
        return (StatusCode::NOT_FOUND, "document not found").into_response();
    };
    let page = DocPage {
        path: path.clone(),
        title: title_for(&path, &content),
        html: markdown_to_html(without_title(&content)),
    };
    Json(page).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_title_is_not_repeated_in_the_body() {
        assert_eq!(without_title("# Accounts\n\nPeople sign in."), "\nPeople sign in.");
        assert_eq!(without_title("No title here"), "No title here");
    }

    #[test]
    fn markdown_to_html_includes_heading() {
        let html = markdown_to_html("# Hello\n\nWorld");
        assert!(html.contains("<h1>Hello</h1>"));
    }
}
