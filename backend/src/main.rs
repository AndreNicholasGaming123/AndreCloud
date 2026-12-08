use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use futures_util::TryStreamExt;
use rand::{rngs::OsRng, RngCore};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};
use std::{env, path::{Path as FsPath, PathBuf}, sync::Arc, time::{SystemTime, UNIX_EPOCH}};
use tokio::{fs, io::AsyncWriteExt};
use tokio_util::io::ReaderStream;
use tower_http::{cors::{Any, CorsLayer}, trace::TraceLayer};
use uuid::Uuid;

#[derive(Clone)]
struct AppState {
    db: SqlitePool,
    storage: PathBuf,
    admin_token: Arc<String>,
    public_base_url: Arc<String>,
    max_upload_bytes: u64,
}

#[derive(Serialize)]
struct FileRecord {
    id: String,
    name: String,
    size: i64,
    created_at: String,
}

#[derive(Serialize)]
struct ShareResponse { url: String }

#[derive(Serialize)]
struct Health { service: &'static str, status: &'static str }

#[tokio::main]
async fn main() -> anyhowless::Result<()> {
    let admin_token = required_env("ADMIN_TOKEN")?;
    let storage = PathBuf::from(env::var("STORAGE_DIR").unwrap_or_else(|_| "./data".into()));
    fs::create_dir_all(&storage).await?;
    let database_url = env::var("DATABASE_URL").unwrap_or_else(|_| "sqlite://./data/andrecloud.db".into());
    if let Some(parent) = database_url.strip_prefix("sqlite://").and_then(|p| FsPath::new(p).parent()) {
        fs::create_dir_all(parent).await?;
    }
    let db = SqlitePoolOptions::new().max_connections(5).connect(&database_url).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS files (id TEXT PRIMARY KEY, name TEXT NOT NULL, size INTEGER NOT NULL, created_at TEXT NOT NULL, disk_name TEXT NOT NULL)")
        .execute(&db).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS shares (token_hash TEXT PRIMARY KEY, file_id TEXT NOT NULL, created_at TEXT NOT NULL, FOREIGN KEY(file_id) REFERENCES files(id) ON DELETE CASCADE)")
        .execute(&db).await?;
    let state = AppState {
        db, storage, admin_token: Arc::new(admin_token),
        public_base_url: Arc::new(env::var("PUBLIC_BASE_URL").unwrap_or_else(|_| "http://localhost:8080".into()).trim_end_matches('/').to_string()),
        max_upload_bytes: env::var("MAX_UPLOAD_BYTES").ok().and_then(|v| v.parse().ok()).unwrap_or(1_099_511_627_776),
    };

    let cors_origin = env::var("CORS_ALLOW_ORIGIN").unwrap_or_else(|_| "*".into());
    let cors = if cors_origin == "*" {
        CorsLayer::new().allow_origin(Any).allow_methods([Method::GET, Method::POST, Method::DELETE, Method::OPTIONS]).allow_headers(Any)
    } else {
        CorsLayer::new().allow_origin(cors_origin.parse::<http::HeaderValue>()?).allow_methods([Method::GET, Method::POST, Method::DELETE, Method::OPTIONS]).allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, header::HeaderName::from_static("x-file-name")])
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/api/files", get(list_files).post(upload_file))
        .route("/api/files/:id/share", post(create_share))
        .route("/api/files/:id", delete(delete_file))
        .route("/s/:token", get(download_shared))
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state.clone());

    let app = app.layer(middleware::from_fn_with_state(state, auth_middleware));
    let addr = env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("AndreCloud API listening on {addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

fn required_env(key: &str) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let value = env::var(key).map_err(|_| format!("Missing required environment variable: {key}"))?;
    if value.len() < 24 { return Err(format!("{key} must be at least 24 characters").into()); }
    Ok(value)
}

async fn auth_middleware(State(state): State<AppState>, req: axum::http::Request<Body>, next: Next) -> Response {
    let path = req.uri().path();
    if path == "/health" || path.starts_with("/s/") || req.method() == Method::OPTIONS { return next.run(req).await; }
    let supplied = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
    let expected = format!("Bearer {}", state.admin_token.as_str());
    if constant_time_eq(supplied.as_bytes(), expected.as_bytes()) { next.run(req).await }
    else { (StatusCode::UNAUTHORIZED, "Unauthorized").into_response() }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() { return false; }
    a.iter().zip(b).fold(0u8, |acc, (x,y)| acc | (x ^ y)) == 0
}

fn now_string() -> String {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs().to_string()
}
fn safe_filename(input: &str) -> String {
    let leaf = input.rsplit(['/', '\\']).next().unwrap_or("download.bin");
    let cleaned: String = leaf.chars().filter(|c| !c.is_control()).take(180).collect();
    if cleaned.trim().is_empty() { "download.bin".into() } else { cleaned }
}
fn decode_filename(raw: &str) -> String {
    // Browser sends encodeURIComponent(filename); decode safely, retaining the raw name on invalid encoding.
    let mut out = Vec::new();
    let b = raw.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&raw[i+1..i+3], 16) { out.push(v); i += 3; continue; }
        }
        out.push(b[i]); i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

async fn health() -> Json<Health> { Json(Health { service: "AndreCloud API", status: "ok" }) }

async fn list_files(State(s): State<AppState>) -> Result<Json<Vec<FileRecord>>, (StatusCode, String)> {
    let rows = sqlx::query_as::<_, (String,String,i64,String)>("SELECT id,name,size,created_at FROM files ORDER BY created_at DESC")
        .fetch_all(&s.db).await.map_err(internal)?;
    Ok(Json(rows.into_iter().map(|(id,name,size,created_at)| FileRecord{id,name,size,created_at}).collect()))
}

async fn upload_file(State(s): State<AppState>, headers: HeaderMap, body: Body) -> Result<Json<FileRecord>, (StatusCode,String)> {
    let raw_name = headers.get("x-file-name").and_then(|v|v.to_str().ok()).unwrap_or("download.bin");
    let name = safe_filename(&decode_filename(raw_name));
    let id = Uuid::new_v4().to_string();
    let disk_name = format!("{id}.blob");
    let path = s.storage.join(&disk_name);
    let mut file = fs::File::create(&path).await.map_err(internal)?;
    let mut stream = body.into_data_stream();
    let mut size: u64 = 0;
    while let Some(chunk) = stream.try_next().await.map_err(internal)? {
        size = size.saturating_add(chunk.len() as u64);
        if size > s.max_upload_bytes {
            drop(file); let _ = fs::remove_file(&path).await;
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "Upload exceeds MAX_UPLOAD_BYTES".into()));
        }
        file.write_all(&chunk).await.map_err(internal)?;
    }
    file.flush().await.map_err(internal)?;
    drop(file);
    let created_at = now_string();
    if let Err(e) = sqlx::query("INSERT INTO files(id,name,size,created_at,disk_name) VALUES(?,?,?,?,?)")
        .bind(&id).bind(&name).bind(size as i64).bind(&created_at).bind(&disk_name).execute(&s.db).await {
        let _ = fs::remove_file(&path).await;
        return Err(internal(e));
    }
    Ok(Json(FileRecord{id,name,size:size as i64,created_at}))
}

async fn create_share(State(s): State<AppState>, Path(id): Path<String>) -> Result<Json<ShareResponse>, (StatusCode,String)> {
    let exists: Option<(String,)> = sqlx::query_as("SELECT id FROM files WHERE id=?").bind(&id).fetch_optional(&s.db).await.map_err(internal)?;
    if exists.is_none() { return Err((StatusCode::NOT_FOUND,"File not found".into())); }
    let mut bytes = [0u8;32]; OsRng.fill_bytes(&mut bytes);
    let token = hex::encode(bytes);
    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    sqlx::query("INSERT INTO shares(token_hash,file_id,created_at) VALUES(?,?,?)").bind(hash).bind(id).bind(now_string()).execute(&s.db).await.map_err(internal)?;
    Ok(Json(ShareResponse{url:format!("{}/s/{}",s.public_base_url,token)}))
}

async fn download_shared(State(s): State<AppState>, Path(token): Path<String>) -> Result<Response, (StatusCode,String)> {
    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    let row: Option<(String,String,String,i64)> = sqlx::query_as(
        "SELECT f.disk_name,f.name,f.id,f.size FROM shares sh JOIN files f ON f.id=sh.file_id WHERE sh.token_hash=?"
    ).bind(hash).fetch_optional(&s.db).await.map_err(internal)?;
    let Some((disk_name,name,_id,_size)) = row else { return Err((StatusCode::NOT_FOUND,"Share link not found".into())); };
    let path = s.storage.join(disk_name);
    let data = fs::read(path).await.map_err(|_|(StatusCode::NOT_FOUND,"File is no longer available".into()))?;
    let safe = name.replace('"', "").replace('\r',"").replace('\n',"");
    let response = Response::builder().status(StatusCode::OK)
        .header(header::CONTENT_TYPE,"application/octet-stream")
        .header(header::CONTENT_DISPOSITION,format!("attachment; filename=\"{}\"",safe))
        .header(header::CONTENT_LENGTH,data.len().to_string())
        .body(Body::from(data)).map_err(internal)?;
    Ok(response)
}

async fn delete_file(State(s): State<AppState>, Path(id): Path<String>) -> Result<StatusCode,(StatusCode,String)> {
    let row: Option<(String,)> = sqlx::query_as("SELECT disk_name FROM files WHERE id=?").bind(&id).fetch_optional(&s.db).await.map_err(internal)?;
    let Some((disk_name,)) = row else { return Err((StatusCode::NOT_FOUND,"File not found".into())); };
    sqlx::query("DELETE FROM shares WHERE file_id=?").bind(&id).execute(&s.db).await.map_err(internal)?;
    sqlx::query("DELETE FROM files WHERE id=?").bind(&id).execute(&s.db).await.map_err(internal)?;
    let _ = fs::remove_file(s.storage.join(disk_name)).await;
    Ok(StatusCode::NO_CONTENT)
}

fn internal<E: std::fmt::Display>(e: E) -> (StatusCode,String) {
    eprintln!("AndreCloud error: {e}");
    (StatusCode::INTERNAL_SERVER_ERROR,"Internal server error".into())
}

// Tiny local alias keeps the main signature readable without exposing implementation details.
mod anyhowless {
    pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
}
