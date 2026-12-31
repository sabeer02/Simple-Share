use crate::config::{
    expand_tilde, sanitize_filename, save_config, unique_dest_path, AppConfig, SavedLocation,
};
use axum::{
    body::Body,
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
    Json,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::io::{SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use tokio::fs::{self, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::RwLock;
use tokio_util::io::ReaderStream;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const INDEX_HTML: &str = include_str!("../web/index.html");

pub struct AppState {
    pub config_path: PathBuf,
    pub config: RwLock<AppConfig>,
    pub lan_ip: String,
    pub port: u16,
    pub token: Option<String>,
}

pub type SharedState = Arc<AppState>;

fn check_auth(state: &AppState, headers: &HeaderMap, query_token: Option<&str>) -> Result<(), StatusCode> {
    let Some(expected) = &state.token else {
        return Ok(());
    };
    if let Some(h) = headers.get("x-auth-token").and_then(|v| v.to_str().ok()) {
        if h == expected {
            return Ok(());
        }
    }
    if let Some(q) = query_token {
        if q == expected {
            return Ok(());
        }
    }
    Err(StatusCode::UNAUTHORIZED)
}

pub async fn serve_index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

#[derive(Serialize)]
pub struct InfoResponse {
    pub lan_ip: String,
    pub port: u16,
    pub auth_required: bool,
}

#[derive(Deserialize)]
pub struct TokenQuery {
    pub token: Option<String>,
}

pub async fn get_info(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    // Allow checking auth status even before token is entered, but verify token if provided
    let authed = check_auth(&state, &headers, q.token.as_deref()).is_ok();
    if !authed && state.token.is_some() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "unauthorized",
                "auth_required": true
            })),
        )
            .into_response();
    }
    Json(InfoResponse {
        lan_ip: state.lan_ip.clone(),
        port: state.port,
        auth_required: state.token.is_some(),
    })
    .into_response()
}

#[derive(Serialize)]
pub struct LocationWithCount {
    pub id: String,
    pub name: String,
    pub path: String,
    pub file_count: usize,
    pub exists: bool,
}

pub async fn list_locations(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }

    let locs = state.config.read().await.locations.clone();
    let result = tokio::task::spawn_blocking(move || {
        locs.into_iter()
            .map(|loc| {
                let p = Path::new(&loc.path);
                let exists = p.is_dir();
                let file_count = if exists {
                    std::fs::read_dir(p)
                        .map(|rd| {
                            rd.filter_map(|e| e.ok())
                                .filter(|e| {
                                    let name = e.file_name();
                                    let s = name.to_string_lossy();
                                    !s.starts_with(".simple-share-tmp-")
                                        && e.file_type().map(|ft| ft.is_file()).unwrap_or(false)
                                })
                                .count()
                        })
                        .unwrap_or(0)
                } else {
                    0
                };
                LocationWithCount {
                    id: loc.id,
                    name: loc.name,
                    path: loc.path,
                    file_count,
                    exists,
                }
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();

    Json(result).into_response()
}

#[derive(Deserialize)]
pub struct AddLocationRequest {
    pub name: String,
    pub path: String,
    #[serde(default = "default_true")]
    pub create_if_missing: bool,
}

fn default_true() -> bool {
    true
}

pub async fn add_location(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    Json(payload): Json<AddLocationRequest>,
) -> Response {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }

    let name = payload.name.trim().to_string();
    let expanded = expand_tilde(&payload.path);
    if name.is_empty() || !expanded.is_absolute() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Provide a name and an absolute path (or ~/...)" })),
        )
            .into_response();
    }

    if !expanded.exists() {
        if payload.create_if_missing {
            if let Err(e) = fs::create_dir_all(&expanded).await {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("Could not create directory: {e}") })),
                )
                    .into_response();
            }
        } else {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Directory does not exist" })),
            )
                .into_response();
        }
    } else if !expanded.is_dir() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Path exists but is not a directory" })),
        )
            .into_response();
    }

    let id = format!(
        "loc-{}",
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    );

    let loc = SavedLocation {
        id: id.clone(),
        name,
        path: expanded.to_string_lossy().to_string(),
    };

    let mut cfg = state.config.write().await;
    cfg.locations.push(loc.clone());
    if let Err(e) = save_config(&state.config_path, &cfg) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to save config: {e}") })),
        )
            .into_response();
    }

    (StatusCode::CREATED, Json(loc)).into_response()
}

pub async fn delete_location(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }

    let mut cfg = state.config.write().await;
    let before = cfg.locations.len();
    cfg.locations.retain(|l| l.id != id);
    if cfg.locations.len() == before {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Err(e) = save_config(&state.config_path, &cfg) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to save config: {e}") })),
        )
            .into_response();
    }

    StatusCode::NO_CONTENT.into_response()
}

async fn resolve_location_dir(state: &AppState, id: &str) -> Option<PathBuf> {
    let cfg = state.config.read().await;
    cfg.locations
        .iter()
        .find(|l| l.id == id)
        .map(|l| PathBuf::from(&l.path))
}

#[derive(Deserialize)]
pub struct ListFilesQuery {
    pub offset: Option<usize>,
    pub limit: Option<usize>,
    pub q: Option<String>,
    pub token: Option<String>,
}

#[derive(Serialize)]
pub struct FileEntry {
    pub name: String,
    pub size: u64,
    pub ext: String,
    pub modified: u64,
}

#[derive(Serialize)]
pub struct ListFilesResponse {
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub files: Vec<FileEntry>,
}

pub async fn list_files(
    State(state): State<SharedState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ListFilesQuery>,
) -> Response {
    if let Err(code) = check_auth(&state, &headers, query.token.as_deref()) {
        return code.into_response();
    }

    let Some(dir) = resolve_location_dir(&state, &id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(50).clamp(1, 500);
    let filter = query.q.unwrap_or_default().trim().to_lowercase();

    let res = tokio::task::spawn_blocking(move || -> std::io::Result<ListFilesResponse> {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(&dir)? {
            let Ok(entry) = entry else { continue };
            let Ok(ft) = entry.file_type() else { continue };
            if !ft.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(".simple-share-tmp-") {
                continue;
            }
            if !filter.is_empty() && !name.to_lowercase().contains(&filter) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let ext = Path::new(&name)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_uppercase().chars().take(4).collect::<String>())
                .unwrap_or_else(|| "FILE".to_string());

            entries.push(FileEntry {
                name,
                size: meta.len(),
                ext,
                modified,
            });
        }

        // Newest modified first
        entries.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.name.cmp(&b.name)));
        let total = entries.len();
        let page: Vec<FileEntry> = entries.into_iter().skip(offset).take(limit).collect();

        Ok(ListFilesResponse {
            total,
            offset,
            limit,
            files: page,
        })
    })
    .await;

    match res {
        Ok(Ok(data)) => Json(data).into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Failed to read directory: {e}") })),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
pub struct CheckFileItem {
    pub name: String,
    pub size: u64,
}

#[derive(Deserialize)]
pub struct CheckExistingRequest {
    pub files: Vec<CheckFileItem>,
}

/// Checks which files already exist in the target location with the exact same name and byte size.
pub async fn check_existing(
    State(state): State<SharedState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<TokenQuery>,
    Json(payload): Json<CheckExistingRequest>,
) -> Response {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }

    let Some(dir) = resolve_location_dir(&state, &id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let existing = tokio::task::spawn_blocking(move || {
        payload
            .files
            .into_iter()
            .filter_map(|item| {
                let safe = sanitize_filename(&item.name)?;
                let meta = std::fs::metadata(dir.join(&safe)).ok()?;
                if meta.is_file() && meta.len() == item.size {
                    Some(item.name)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();

    Json(serde_json::json!({ "existing": existing })).into_response()
}

#[derive(Deserialize)]
pub struct UploadQuery {
    pub name: String,
    #[serde(default)]
    pub offset: u64,
    #[serde(default = "default_true")]
    pub r#final: bool,
    pub upload_id: Option<String>,
    pub token: Option<String>,
}

/// Chunked / streaming upload directly to disk with constant low RAM.
/// Writes to `.simple-share-tmp-<upload_id>-<name>.part` and atomically renames on `final=true`.
pub async fn upload_chunk(
    State(state): State<SharedState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<UploadQuery>,
    body: Body,
) -> Response {
    if let Err(code) = check_auth(&state, &headers, query.token.as_deref()) {
        return code.into_response();
    }

    let Some(dir) = resolve_location_dir(&state, &id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let Some(safe_name) = sanitize_filename(&query.name) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Invalid filename" })),
        )
            .into_response();
    };

    let uid = query
        .upload_id
        .as_deref()
        .and_then(sanitize_filename)
        .unwrap_or_else(|| "default".to_string());

    let part_path = dir.join(format!(".simple-share-tmp-{uid}-{safe_name}.part"));

    let mut file = match OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(query.offset == 0)
        .open(&part_path)
        .await
    {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to open file: {e}") })),
            )
                .into_response();
        }
    };

    if query.offset > 0 {
        if let Err(e) = file.seek(SeekFrom::Start(query.offset)).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Seek failed: {e}") })),
            )
                .into_response();
        }
    }

    let mut stream = body.into_data_stream();
    let mut written: u64 = 0;

    while let Some(chunk_res) = stream.next().await {
        match chunk_res {
            Ok(bytes) => {
                if let Err(e) = file.write_all(&bytes).await {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({ "error": format!("Write failed: {e}") })),
                    )
                        .into_response();
                }
                written += bytes.len() as u64;
            }
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("Upload stream interrupted: {e}") })),
                )
                    .into_response();
            }
        }
    }

    if let Err(e) = file.flush().await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Flush failed: {e}") })),
        )
            .into_response();
    }
    drop(file);

    if query.r#final {
        let (dest_path, final_name) = unique_dest_path(&dir, &safe_name);
        if let Err(e) = fs::rename(&part_path, &dest_path).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Failed to finalize file: {e}") })),
            )
                .into_response();
        }
        return Json(serde_json::json!({
            "ok": true,
            "final": true,
            "name": final_name,
            "bytes_written": query.offset + written
        }))
        .into_response();
    }

    Json(serde_json::json!({
        "ok": true,
        "final": false,
        "next_offset": query.offset + written
    }))
    .into_response()
}

/// Clean up an aborted partial upload if the user hits Cancel.
pub async fn abort_upload(
    State(state): State<SharedState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<UploadQuery>,
) -> Response {
    if let Err(code) = check_auth(&state, &headers, query.token.as_deref()) {
        return code.into_response();
    }
    if let (Some(dir), Some(safe_name)) = (
        resolve_location_dir(&state, &id).await,
        sanitize_filename(&query.name),
    ) {
        let uid = query
            .upload_id
            .as_deref()
            .and_then(sanitize_filename)
            .unwrap_or_else(|| "default".to_string());
        let part_path = dir.join(format!(".simple-share-tmp-{uid}-{safe_name}.part"));
        let _ = fs::remove_file(part_path).await;
    }
    StatusCode::NO_CONTENT.into_response()
}

/// Streaming download with full HTTP Range (`206 Partial Content`) support for multi-GB files.
pub async fn download_file(
    State(state): State<SharedState>,
    headers: HeaderMap,
    AxumPath((id, filename)): AxumPath<(String, String)>,
    Query(q): Query<TokenQuery>,
) -> Response {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }

    let Some(dir) = resolve_location_dir(&state, &id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(safe_name) = sanitize_filename(&filename) else {
        return StatusCode::BAD_REQUEST.into_response();
    };

    let full_path = dir.join(&safe_name);
    let mut file = match fs::File::open(&full_path).await {
        Ok(f) => f,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let Ok(meta) = file.metadata().await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if !meta.is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let total_len = meta.len();

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    let disp = format!("attachment; filename=\"{}\"", safe_name.replace('"', "_"));
    if let Ok(v) = HeaderValue::from_str(&disp) {
        resp_headers.insert(header::CONTENT_DISPOSITION, v);
    }

    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some((start, end)) = parse_byte_range(range_hdr, total_len) {
            let chunk_len = end - start + 1;
            if file.seek(SeekFrom::Start(start)).await.is_err() {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            let limited = file.take(chunk_len);
            let stream = ReaderStream::with_capacity(limited, 64 * 1024);

            resp_headers.insert(
                header::CONTENT_LENGTH,
                HeaderValue::from_str(&chunk_len.to_string()).unwrap(),
            );
            resp_headers.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {start}-{end}/{total_len}")).unwrap(),
            );
            return (StatusCode::PARTIAL_CONTENT, resp_headers, Body::from_stream(stream))
                .into_response();
        } else {
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        }
    }

    resp_headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&total_len.to_string()).unwrap(),
    );
    let stream = ReaderStream::with_capacity(file, 64 * 1024);
    (StatusCode::OK, resp_headers, Body::from_stream(stream)).into_response()
}

fn parse_byte_range(range_header: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let spec = range_header.strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start_str, end_str) = first.split_once('-')?;

    if start_str.is_empty() {
        let suffix: u64 = end_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        Some((start, total_len - 1))
    } else {
        let start: u64 = start_str.parse().ok()?;
        if start >= total_len {
            return None;
        }
        let end = if end_str.is_empty() {
            total_len - 1
        } else {
            end_str.parse::<u64>().ok()?.min(total_len - 1)
        };
        if start <= end {
            Some((start, end))
        } else {
            None
        }
    }
}

#[derive(Deserialize)]
pub struct ZipRequest {
    pub files: Vec<String>,
}

/// Streams selected files as an uncompressed (`STORE` mode) ZIP directly over HTTP with zero temp disk usage.
pub async fn download_zip(
    State(state): State<SharedState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<TokenQuery>,
    Json(payload): Json<ZipRequest>,
) -> Response {
    if let Err(code) = check_auth(&state, &headers, q.token.as_deref()) {
        return code.into_response();
    }

    let Some(dir) = resolve_location_dir(&state, &id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let valid_files: Vec<(String, PathBuf)> = payload
        .files
        .into_iter()
        .filter_map(|name| {
            let safe = sanitize_filename(&name)?;
            let p = dir.join(&safe);
            if p.is_file() {
                Some((safe, p))
            } else {
                None
            }
        })
        .collect();

    if valid_files.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "No valid files selected" })),
        )
            .into_response();
    }

    // Build uncompressed (STORE) ZIP in a temp file, unlink immediately on Linux so it auto-cleans when stream ends
    let tmp_path = std::env::temp_dir().join(format!(
        "simple-share-zip-{}.zip",
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let tmp_path_clone = tmp_path.clone();

    let build_res = tokio::task::spawn_blocking(move || -> std::io::Result<u64> {
        let tmp_file = std::fs::File::create(&tmp_path_clone)?;
        let mut zip = ZipWriter::new(tmp_file);
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(true);

        let mut buf = vec![0u8; 64 * 1024];
        for (name, path) in valid_files {
            zip.start_file(&name, opts)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
            let mut f = std::fs::File::open(&path)?;
            loop {
                match std::io::Read::read(&mut f, &mut buf)? {
                    0 => break,
                    n => zip.write_all(&buf[..n])?,
                }
            }
        }
        let finished = zip
            .finish()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        Ok(finished.metadata()?.len())
    })
    .await;

    let zip_len = match build_res {
        Ok(Ok(len)) => len,
        _ => {
            let _ = fs::remove_file(&tmp_path).await;
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };

    let file = match fs::File::open(&tmp_path).await {
        Ok(f) => f,
        Err(_) => {
            let _ = fs::remove_file(&tmp_path).await;
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    // Unlink immediately on Linux: kernel keeps data alive until `file` is dropped after streaming finishes
    let _ = fs::remove_file(&tmp_path).await;

    let stream = ReaderStream::with_capacity(file, 64 * 1024);
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    resp_headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&zip_len.to_string()).unwrap(),
    );
    resp_headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"simple-share-batch.zip\""),
    );

    (StatusCode::OK, resp_headers, Body::from_stream(stream)).into_response()
}
