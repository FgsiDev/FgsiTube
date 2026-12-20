//! FgsiTube v2 — web downloader custom (mirip MeTube) satu binary Rust.
//! Publik: paste URL, probe format+ukuran, download via server kalau <= cap
//! (persen RAM), kalau > cap dikasih URL mentah dari sumber.
//! Admin tersembunyi di /adm/login (/adm saja = 404).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    env,
    io::{Read, SeekFrom},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::Body,
    extract::{ConnectInfo, Path as AxumPath, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use tokio::{
    fs,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, BufReader},
    process::Command,
    sync::{Mutex, Semaphore},
    task::JoinHandle,
};
use tokio_util::io::ReaderStream;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Frontend React hasil build Vite (frontend/dist), di-embed ke binary.
#[derive(rust_embed::Embed)]
#[folder = "frontend/dist"]
struct Assets;

fn asset_response(path: &str) -> Option<Response> {
    let file = Assets::get(path)?;
    let mime = if path.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".js") {
        "text/javascript; charset=utf-8"
    } else if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else if path.ends_with(".png") {
        "image/png"
    } else if path.ends_with(".ico") {
        "image/x-icon"
    } else if path.ends_with(".webmanifest") {
        "application/manifest+json"
    } else {
        "application/octet-stream"
    };
    // Asset ber-hash Vite (assets/*) immutable; icon/manifest/og di root
    // namanya stabil, cache sehari saja supaya update icon cepat menyebar.
    let cache = if path == "index.html" {
        "no-cache"
    } else if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=86400"
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, cache)
        .body(Body::from(file.data.into_owned()))
        .ok()
}

fn spa_index(state: &AppState, headers: &HeaderMap) -> Response {
    match Assets::get("index.html") {
        Some(f) => {
            let html = String::from_utf8_lossy(&f.data)
                .replace("{{BASE_URL}}", &base_url(state, headers));
            Html(html).into_response()
        }
        None => (StatusCode::INTERNAL_SERVER_ERROR, "frontend belum di-build").into_response(),
    }
}

// ---------------------------------------------------------------------------
// Config (env) + pengaturan admin (file JSON)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Config {
    port: u16,
    download_dir: PathBuf,
    yt_dlp_path: String,
    env_proxy: Option<String>,
    cookies_file: Option<String>,
    cookies_dir: PathBuf,
    max_concurrent: usize,
    file_ttl_secs: u64,
    session_hours: u64,
    admin_token_env: Option<String>,
    admin_token_file: PathBuf,
    config_file: PathBuf,
    sessions_file: PathBuf,
    base_url: String,
    max_file_percent: f64,
    max_file_bytes: Option<u64>,
    ram_total_override: Option<u64>,
}

fn env_u64(k: &str) -> Option<u64> {
    env::var(k).ok().and_then(|v| v.trim().parse().ok())
}

impl Config {
    fn from_env() -> Self {
        let config_file = PathBuf::from(
            env::var("CONFIG_FILE").unwrap_or_else(|_| "fgsitube-config.json".into()),
        );
        // Default cookies per platform: folder "cookies" di sebelah config
        // (config default ./fgsitube-config.json -> ./data/cookies? tidak:
        // sebelah config apa adanya, mis. CONFIG_FILE=/data/x.json -> /data/cookies).
        let cookies_dir = env::var("COOKIES_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| match config_file.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.join("cookies"),
                _ => PathBuf::from("data/cookies"),
            });
        // Session admin persist di disk biar restart server tidak memaksa
        // login ulang sebelum durasi session (default 12 jam) habis.
        // Default: data/sessions.json, atau sessions.json di sebelah
        // CONFIG_FILE kalau config di folder lain (mis. /data/sessions.json).
        let sessions_file = env::var("SESSIONS_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| match config_file.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.join("sessions.json"),
                _ => PathBuf::from("data/sessions.json"),
            });
        Self {
            port: env_u64("PORT").and_then(|v| u16::try_from(v).ok()).unwrap_or(8081),
            download_dir: PathBuf::from(
                env::var("DOWNLOAD_DIR").unwrap_or_else(|_| "./downloads".into()),
            ),
            yt_dlp_path: env::var("YT_DLP_PATH").unwrap_or_else(|_| "yt-dlp".into()),
            env_proxy: env::var("YTDLP_PROXY").ok().filter(|v| !v.trim().is_empty()),
            cookies_file: env::var("COOKIES_FILE").ok().filter(|v| !v.trim().is_empty()),
            cookies_dir,
            max_concurrent: env_u64("MAX_CONCURRENT")
                .map(|v| v as usize)
                .filter(|&n| n > 0)
                .unwrap_or(2),
            file_ttl_secs: env_u64("FILE_TTL_SECS").filter(|&n| n > 0).unwrap_or(600),
            session_hours: env_u64("SESSION_HOURS").filter(|&n| (1..=720).contains(&n)).unwrap_or(12),
            admin_token_env: env::var("ADMIN_TOKEN").ok().filter(|v| !v.trim().is_empty()),
            admin_token_file: PathBuf::from(
                env::var("ADMIN_TOKEN_FILE").unwrap_or_else(|_| "admin-token.txt".into()),
            ),
            config_file,
            sessions_file,
            base_url: env::var("BASE_URL")
                .unwrap_or_default()
                .trim()
                .trim_end_matches('/')
                .to_string(),
            max_file_percent: env::var("MAX_FILE_PERCENT")
                .ok()
                .and_then(|v| v.parse().ok())
                .filter(|&p: &f64| (1.0..=95.0).contains(&p))
                .unwrap_or(50.0),
            max_file_bytes: env_u64("MAX_FILE_BYTES").filter(|&n| n > 0),
            ram_total_override: env_u64("RAM_TOTAL_BYTES").filter(|&n| n > 0),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct AdminConfig {
    #[serde(default)]
    proxies: Vec<String>,
    #[serde(default)]
    blocked_ips: Vec<String>,
    #[serde(default)]
    blocked_countries: Vec<String>,
    #[serde(default)]
    blocked_domains: Vec<String>,
    /// Lama (v0.2): platform yang diblokir. Hanya dibaca untuk migrasi ke
    /// active_platforms, tidak pernah ditulis lagi ke config baru.
    #[serde(default, skip_serializing)]
    blocked_platforms: Vec<String>,
    /// Platform yang aktif. None = belum diatur = semua platform aktif.
    /// Some(vec![]) = semua platform nonaktif (sengaja).
    #[serde(default)]
    active_platforms: Option<Vec<String>>,
    /// Situs di luar daftar platform boleh download. None = aktif (default).
    #[serde(default)]
    allow_other_sites: Option<bool>,
    /// Override persen cap dari admin (None = ikut env).
    #[serde(default)]
    max_file_percent: Option<f64>,
    #[serde(default)]
    max_file_bytes: Option<u64>,
    /// TTL file hasil dalam menit (None = ikut env FILE_TTL_SECS).
    #[serde(default)]
    file_ttl_mins: Option<u64>,
    /// Durasi session login admin dalam jam (None = ikut env SESSION_HOURS).
    #[serde(default)]
    session_hours: Option<u64>,
}

const PLATFORMS: &[(&str, &str, &[&str])] = &[
    ("youtube", "YouTube", &["youtube.com", "youtu.be", "youtube-nocookie.com"]),
    ("tiktok", "TikTok", &["tiktok.com"]),
    ("instagram", "Instagram", &["instagram.com"]),
    ("facebook", "Facebook", &["facebook.com", "fb.watch", "fb.com"]),
    ("x", "X / Twitter", &["x.com", "twitter.com"]),
    ("twitch", "Twitch", &["twitch.tv"]),
    ("vimeo", "Vimeo", &["vimeo.com"]),
    ("reddit", "Reddit", &["reddit.com", "redd.it"]),
    ("dailymotion", "Dailymotion", &["dailymotion.com", "dai.ly"]),
    ("soundcloud", "SoundCloud", &["soundcloud.com"]),
];

// ---------------------------------------------------------------------------
// Job
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum JobStatus {
    Queued,
    Probing,
    Downloading,
    Done,
    Raw,
    Expired,
    Error,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RawUrl {
    label: String,
    url: String,
}

#[derive(Clone, Debug, Serialize)]
struct Job {
    id: String,
    url: String,
    format: String,
    status: JobStatus,
    progress: f64,
    speed: Option<String>,
    eta: Option<String>,
    title: Option<String>,
    thumbnail: Option<String>,
    filename: Option<String>,
    /// URL download utama bentuk MeTube: /file/<nama judul>.<ext>
    file_url: Option<String>,
    file_size: Option<u64>,
    estimated_bytes: Option<u64>,
    size_estimated: bool,
    cap_bytes: u64,
    /// "server" = file di server kita, "raw" = URL mentah dari sumber.
    mode: String,
    raw_urls: Vec<RawUrl>,
    error: Option<String>,
    created_at: u64,
    expires_at: Option<u64>,
    #[serde(skip_serializing)]
    user_proxy: Option<String>,
}

// ---------------------------------------------------------------------------
// Stats, logs
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize)]
struct LogEntry {
    ts: u64,
    level: String,
    message: String,
}

#[derive(Clone, Serialize)]
struct RequestLog {
    ts: u64,
    method: String,
    path: String,
    status: u16,
    duration_ms: u64,
    ip: String,
    country: Option<String>,
}

#[derive(Default)]
struct Stats {
    total_requests: AtomicU64,
    downloads_created: AtomicU64,
    downloads_done: AtomicU64,
    downloads_raw: AtomicU64,
    downloads_failed: AtomicU64,
    bytes_downloaded: AtomicU64,
}

/// Satu session admin yang dipersist ke disk. Yang disimpan hanya hash
/// SHA-256 dari session id di cookie, tidak pernah token mentahnya.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct SessionRecord {
    hash: String,
    created_at: u64,
    expires_at: u64,
}

#[derive(Clone)]
struct AppState {
    cfg: Config,
    admin_cfg: Arc<Mutex<AdminConfig>>,
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    order: Arc<Mutex<Vec<String>>>,
    handles: Arc<Mutex<HashMap<String, JoinHandle<()>>>>,
    semaphore: Arc<Semaphore>,
    counter: Arc<AtomicU64>,
    proxy_rr: Arc<AtomicU64>,
    admin_token: Arc<String>,
    // Hash session id -> record. Persist ke sessions_file supaya restart
    // server tidak memaksa login ulang sebelum session expire.
    sessions: Arc<Mutex<HashMap<String, SessionRecord>>>,
    login_fails: Arc<Mutex<HashMap<String, Vec<u64>>>>,
    stats: Arc<Stats>,
    unique_ips: Arc<Mutex<HashSet<String>>>,
    logs: Arc<Mutex<VecDeque<LogEntry>>>,
    request_logs: Arc<Mutex<VecDeque<RequestLog>>>,
    started_at: u64,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn log(state: &AppState, level: &str, message: impl Into<String>) {
    let message = message.into();
    eprintln!("[{level}] {message}");
    let mut logs = state.logs.lock().await;
    logs.push_back(LogEntry {
        ts: now_secs(),
        level: level.to_string(),
        message,
    });
    while logs.len() > 500 {
        logs.pop_front();
    }
}

// ---------------------------------------------------------------------------
// Util: RAM, disk, cap, proxy, IP
// ---------------------------------------------------------------------------

fn ram_info(override_bytes: Option<u64>) -> (u64, u64) {
    // (total, available)
    let mut total = override_bytes.unwrap_or(0);
    let mut avail = 0u64;
    if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
        for line in s.lines() {
            let mut it = line.split_whitespace();
            match (it.next(), it.next()) {
                (Some("MemTotal:"), Some(v)) if total == 0 => {
                    total = v.parse::<u64>().unwrap_or(0) * 1024;
                }
                (Some("MemAvailable:"), Some(v)) => {
                    avail = v.parse::<u64>().unwrap_or(0) * 1024;
                }
                _ => {}
            }
        }
    }
    if total == 0 {
        total = 2 * 1024 * 1024 * 1024; // fallback 2GB
    }
    if avail == 0 || avail > total {
        avail = total;
    }
    (total, avail)
}

fn disk_info(dir: &Path) -> (u64, u64) {
    // (total, free) via statvfs; fallback (0,0)
    #[cfg(unix)]
    unsafe {
        let cpath = match std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) {
            Ok(c) => c,
            Err(_) => return (0, 0),
        };
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(cpath.as_ptr(), &mut st) == 0 {
            let frsize = st.f_frsize as u64;
            return (st.f_blocks as u64 * frsize, st.f_bavail as u64 * frsize);
        }
    }
    (0, 0)
}

async fn cap_bytes(state: &AppState) -> u64 {
    let (percent, abs) = {
        let ac = state.admin_cfg.lock().await;
        (
            ac.max_file_percent.unwrap_or(state.cfg.max_file_percent),
            ac.max_file_bytes.or(state.cfg.max_file_bytes),
        )
    };
    if let Some(abs) = abs {
        return abs;
    }
    let (ram_total, _) = ram_info(state.cfg.ram_total_override);
    let mut cap = (ram_total as f64 * percent.clamp(1.0, 95.0) / 100.0) as u64;
    let (_, disk_free) = disk_info(&state.cfg.download_dir);
    if disk_free > 0 {
        cap = cap.min((disk_free as f64 * 0.8) as u64);
    }
    cap.max(1024 * 1024)
}

async fn effective_ttl_secs(state: &AppState) -> u64 {
    let ac = state.admin_cfg.lock().await;
    ac.file_ttl_mins.map(|m| m * 60).unwrap_or(state.cfg.file_ttl_secs)
}

async fn effective_session_hours(state: &AppState) -> u64 {
    let ac = state.admin_cfg.lock().await;
    ac.session_hours.unwrap_or(state.cfg.session_hours)
}

fn valid_proxy(p: &str) -> bool {
    let p = p.trim();
    if p.is_empty() || p.len() > 512 || p.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let lower = p.to_ascii_lowercase();
    ["http://", "https://", "socks5://", "socks5h://"]
        .iter()
        .any(|s| lower.starts_with(s) && lower.len() > s.len() + 2)
}

/// Sembunyikan password proxy untuk log/tampilan publik.
fn redact_proxy(p: &str) -> String {
    if let Some((scheme, rest)) = p.split_once("://") {
        if let Some((userinfo, host)) = rest.rsplit_once('@') {
            if let Some((user, _)) = userinfo.split_once(':') {
                return format!("{scheme}://{user}:***@{host}");
            }
            return format!("{scheme}://***@{host}");
        }
    }
    p.to_string()
}

async fn pick_proxy(state: &AppState, user_proxy: &Option<String>) -> Option<String> {
    if let Some(p) = user_proxy {
        return Some(p.clone());
    }
    let pool = {
        let ac = state.admin_cfg.lock().await;
        if !ac.proxies.is_empty() {
            ac.proxies.clone()
        } else if let Some(p) = &state.cfg.env_proxy {
            vec![p.clone()]
        } else {
            Vec::new()
        }
    };
    if pool.is_empty() {
        return None;
    }
    let i = state.proxy_rr.fetch_add(1, Ordering::SeqCst) as usize % pool.len();
    Some(pool[i].clone())
}

fn client_ip(headers: &HeaderMap, addr: Option<SocketAddr>) -> String {
    if let Some(v) = headers.get("cf-connecting-ip").and_then(|v| v.to_str().ok()) {
        let v = v.trim();
        if !v.is_empty() {
            return v.to_string();
        }
    }
    if let Some(v) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        if let Some(first) = v.split(',').next() {
            let first = first.trim();
            if !first.is_empty() {
                return first.to_string();
            }
        }
    }
    addr.map(|a| a.ip().to_string())
        .unwrap_or_else(|| "unknown".into())
}

fn client_country(headers: &HeaderMap) -> Option<String> {
    headers
        .get("cf-ipcountry")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_ascii_uppercase())
        .filter(|v| !v.is_empty() && v != "XX")
}

/// IP persis, prefix (mis. "1.2.3."), atau CIDR IPv4 sederhana (a.b.c.d/n).
fn ip_blocked(ip: &str, list: &[String]) -> bool {
    for entry in list {
        let e = entry.trim();
        if e.is_empty() {
            continue;
        }
        if e == ip {
            return true;
        }
        if let Some((net, bits)) = e.split_once('/') {
            if let (Ok(bits), Some(ipn), Some(netn)) =
                (bits.parse::<u32>(), ipv4_to_u32(ip), ipv4_to_u32(net))
            {
                if bits <= 32 {
                    let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
                    if ipn & mask == netn & mask {
                        return true;
                    }
                }
            }
            continue;
        }
        if e.ends_with('.') && ip.starts_with(e) {
            return true;
        }
    }
    false
}

fn ipv4_to_u32(ip: &str) -> Option<u32> {
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut n: u32 = 0;
    for p in parts {
        n = (n << 8) | p.parse::<u32>().ok().filter(|&v| v <= 255)?;
    }
    Some(n)
}

fn url_host(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let host = rest.split(['/', '?', '#', ':']).next().unwrap_or("");
    host.trim_start_matches("www.").to_ascii_lowercase()
}

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// Platform terdaftar yang cocok dengan host URL, kalau ada.
fn platform_for_host(host: &str) -> Option<(&'static str, &'static str)> {
    PLATFORMS
        .iter()
        .find(|(_, _, domains)| domains.iter().any(|d| host_matches(host, d)))
        .map(|(k, l, _)| (*k, *l))
}

fn platform_active(ac: &AdminConfig, key: &str) -> bool {
    match &ac.active_platforms {
        None => true, // belum diatur: semua platform aktif secara default
        Some(list) => list.iter().any(|k| k == key),
    }
}

/// Migrasi config lama: blocked_platforms -> active_platforms (semua kecuali
/// yang dulu diblokir). Return true kalau migrasi terjadi, supaya bisa
/// di-log dengan jelas (tidak diam-diam).
fn migrate_admin_config(ac: &mut AdminConfig) -> bool {
    if ac.active_platforms.is_none() && !ac.blocked_platforms.is_empty() {
        let blocked = std::mem::take(&mut ac.blocked_platforms);
        ac.active_platforms = Some(
            PLATFORMS
                .iter()
                .map(|(k, _, _)| k.to_string())
                .filter(|k| !blocked.iter().any(|b| b == k))
                .collect(),
        );
        return true;
    }
    ac.blocked_platforms.clear();
    false
}

// ---------------------------------------------------------------------------
// Cookies per platform
// ---------------------------------------------------------------------------

const COOKIES_MAX_BYTES: usize = 2 * 1024 * 1024;

fn platform_cookies_path(cfg: &Config, key: &str) -> PathBuf {
    // key hanya dari PLATFORMS (sudah divalidasi), nama file aman.
    cfg.cookies_dir.join(format!("{key}.cookies.txt"))
}

/// Cookies yang dipakai yt-dlp untuk URL ini: file platform terdeteksi
/// kalau terpasang, selain itu fallback COOKIES_FILE global.
fn cookies_for_url(state: &AppState, url: &str) -> Option<PathBuf> {
    if let Some((key, _)) = platform_for_host(&url_host(url)) {
        let path = platform_cookies_path(&state.cfg, key);
        if std::fs::metadata(&path).map(|m| m.is_file() && m.len() > 0).unwrap_or(false) {
            return Some(path);
        }
    }
    state.cfg.cookies_file.as_ref().map(PathBuf::from)
}

/// Metadata cookies platform untuk UI admin. Isi cookies TIDAK pernah
/// dikembalikan, hanya status: terpasang, jumlah baris cookie, diubah kapan.
fn cookies_status(cfg: &Config, key: &str) -> serde_json::Value {
    let path = platform_cookies_path(cfg, key);
    match std::fs::read_to_string(&path) {
        Ok(content) if !content.trim().is_empty() => {
            let lines = content.lines().filter(|l| is_cookie_line(l)).count();
            let modified_at = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs());
            serde_json::json!({"installed": true, "lines": lines, "modified_at": modified_at})
        }
        _ => serde_json::json!({"installed": false, "lines": 0, "modified_at": null}),
    }
}

/// Satu baris cookie Netscape: 7 field tab-separated. Baris #HttpOnly_
/// juga cookie asli, bukan komentar.
fn is_cookie_line(line: &str) -> bool {
    let line = line.trim_end_matches('\r');
    if line.trim().is_empty() {
        return false;
    }
    let body = line.strip_prefix("#HttpOnly_").unwrap_or(line);
    if body.starts_with('#') {
        return false;
    }
    body.split('\t').count() >= 7
}

/// Validasi dasar cookies.txt Netscape. Return jumlah baris cookie valid.
fn validate_cookies(content: &str) -> Result<usize, String> {
    if content.len() > COOKIES_MAX_BYTES {
        return Err("Cookies terlalu besar, maks 2 MB.".into());
    }
    let mut valid = 0usize;
    let mut invalid = 0usize;
    for line in content.lines() {
        let t = line.trim();
        if t.is_empty() || (t.starts_with('#') && !t.starts_with("#HttpOnly_")) {
            continue; // header/komentar/kosong
        }
        if is_cookie_line(line) {
            valid += 1;
        } else {
            invalid += 1;
        }
    }
    if valid == 0 {
        return Err(
            "Tidak ada baris cookie valid. Pakai format cookies.txt Netscape (hasil export extension cookies), bukan JSON."
                .into(),
        );
    }
    if invalid > valid {
        return Err(format!(
            "Format cookies kelihatan salah: {invalid} baris tidak valid vs {valid} baris cookie. Pakai cookies.txt format Netscape."
        ));
    }
    Ok(valid)
}

/// Return alasan block kalau URL kena aturan admin.
async fn url_block_reason(state: &AppState, url: &str) -> Option<String> {
    let host = url_host(url);
    let ac = state.admin_cfg.lock().await;
    for d in &ac.blocked_domains {
        let d = d.trim().to_ascii_lowercase();
        if !d.is_empty() && (host_matches(&host, d.trim_start_matches("www.")) || url.to_ascii_lowercase().contains(&d)) {
            return Some(format!("Domain/URL ini diblokir admin: {d}"));
        }
    }
    match platform_for_host(&host) {
        Some((key, label)) => {
            if !platform_active(&ac, key) {
                return Some(format!(
                    "Platform {label} sedang nonaktif. Admin belum mengaktifkannya di FgsiTube."
                ));
            }
        }
        None => {
            if !ac.allow_other_sites.unwrap_or(true) {
                return Some(
                    "Situs ini di luar daftar platform aktif, dan admin menonaktifkan situs lain."
                        .to_string(),
                );
            }
        }
    }
    None
}

fn valid_url(url: &str) -> bool {
    let url = url.trim();
    if url.is_empty() || url.len() > 4096 {
        return false;
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && url
            .split("://")
            .nth(1)
            .map(|rest| !rest.is_empty() && rest.contains('.'))
            .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Format + probe
// ---------------------------------------------------------------------------

const FORMATS: &[(&str, &str)] = &[
    ("best", "Best (maks)"),
    ("2160", "2160p 4K"),
    ("1440", "1440p 2K"),
    ("1080", "1080p"),
    ("720", "720p"),
    ("480", "480p"),
    ("360", "360p"),
    ("mp3", "MP3 audio"),
    ("m4a", "M4A audio"),
];

fn format_args(format: &str) -> Option<(String, Vec<&'static str>)> {
    let merge = vec!["--merge-output-format", "mp4"];
    match format {
        "best" => Some(("bv*+ba/b".into(), merge)),
        "2160" | "1440" | "1080" | "720" | "480" | "360" => Some((
            format!("bv*[height<={format}]+ba/b[height<={format}]/b"),
            merge,
        )),
        "mp3" => Some((
            "ba/b".into(),
            vec!["-x", "--audio-format", "mp3", "--audio-quality", "0"],
        )),
        "m4a" => Some(("ba[ext=m4a]/ba/b".into(), vec!["-x", "--audio-format", "m4a"])),
        _ => None,
    }
}

#[derive(Clone, Debug, Serialize)]
struct FormatOption {
    key: String,
    label: String,
    estimated_bytes: Option<u64>,
    /// true kalau ukuran hasil estimasi (approx/bitrate), bukan filesize persis.
    size_estimated: bool,
    /// true kalau estimasi > cap -> hanya raw URL.
    over_cap: bool,
    mode: String, // "server" | "raw" | "unknown"
    raw_urls: Vec<RawUrl>,
}

#[derive(Clone, Debug, Serialize)]
struct ProbeResult {
    title: Option<String>,
    thumbnail: Option<String>,
    duration: Option<f64>,
    cap_bytes: u64,
    formats: Vec<FormatOption>,
}

/// Ukuran satu format berlapis: filesize persis -> filesize_approx ->
/// bitrate x durasi (+5% margin). Return (byte, hasil_estimasi).
/// Format video-only YouTube sering filesize null, tapi vbr/tbr ada.
fn fmt_size(f: &serde_json::Value, duration: Option<f64>) -> (Option<u64>, bool) {
    if let Some(v) = f.get("filesize").and_then(|v| v.as_u64()).filter(|v| *v > 0) {
        return (Some(v), false);
    }
    if let Some(v) = f.get("filesize_approx").and_then(|v| v.as_u64()).filter(|v| *v > 0) {
        return (Some(v), true);
    }
    let dur = duration
        .filter(|d| *d > 0.0)
        .or_else(|| f.get("duration").and_then(|v| v.as_f64()).filter(|d| *d > 0.0));
    let Some(dur) = dur else { return (None, false) };
    let g = |k: &str| f.get(k).and_then(|v| v.as_f64()).filter(|v| *v > 0.0);
    // kbps komponen ini saja: gabungan pakai tbr total, video-only vbr/tbr,
    // audio-only abr/tbr.
    let kbps = if has_video(f) && has_audio(f) {
        g("tbr").or_else(|| match (g("vbr"), g("abr")) {
            (Some(v), Some(a)) => Some(v + a),
            (v, a) => v.or(a),
        })
    } else if has_video(f) {
        g("vbr").or_else(|| g("tbr"))
    } else {
        g("abr").or_else(|| g("tbr"))
    };
    match kbps {
        Some(k) => (Some((k * 1000.0 / 8.0 * dur * 1.05) as u64), true),
        None => (None, false),
    }
}

fn has_video(f: &serde_json::Value) -> bool {
    f.get("vcodec").and_then(|v| v.as_str()).map(|c| c != "none").unwrap_or(false)
}
fn has_audio(f: &serde_json::Value) -> bool {
    f.get("acodec").and_then(|v| v.as_str()).map(|c| c != "none").unwrap_or(false)
}

/// Audio pasangan sesuai selector download: ba = abr tertinggi;
/// preset m4a = ba[ext=m4a] dulu baru ba.
fn audio_best<'a>(formats: &'a [serde_json::Value], key: &str) -> Option<&'a serde_json::Value> {
    let audios = || formats.iter().filter(|f| has_audio(f) && !has_video(f));
    let by_abr = |f: &&serde_json::Value| {
        (f.get("abr").and_then(|v| v.as_f64()).unwrap_or(0.0) * 10.0) as i64
    };
    if key == "m4a" {
        if let Some(a) = audios()
            .filter(|f| f.get("ext").and_then(|v| v.as_str()) == Some("m4a"))
            .max_by_key(by_abr)
        {
            return Some(a);
        }
    }
    audios().max_by_key(by_abr)
}

/// Pilih format mentah terbaik untuk preset + estimasi gabungan video+audio.
/// Return (estimasi_byte, hasil_estimasi, raw_urls).
fn pick_raw(
    formats: &[serde_json::Value],
    key: &str,
    duration: Option<f64>,
) -> (Option<u64>, bool, Vec<RawUrl>) {
    let audio = audio_best(formats, key);

    if key == "mp3" || key == "m4a" {
        return match audio {
            Some(a) => {
                let (est, estimated) = fmt_size(a, duration);
                (
                    est,
                    estimated,
                    a.get("url")
                        .and_then(|v| v.as_str())
                        .map(|u| vec![RawUrl { label: "Audio".into(), url: u.into() }])
                        .unwrap_or_default(),
                )
            }
            None => (None, false, Vec::new()),
        };
    }

    let max_h: i64 = key.parse().unwrap_or(i64::MAX);
    // Video terbaik di bawah batas (bv*), lalu pasangan ba kalau video-only.
    let video = formats
        .iter()
        .filter(|f| has_video(f) && f.get("height").and_then(|v| v.as_i64()).unwrap_or(0) <= max_h)
        .max_by_key(|f| {
            (
                f.get("height").and_then(|v| v.as_i64()).unwrap_or(0),
                (f.get("tbr").and_then(|v| v.as_f64()).unwrap_or(0.0) * 10.0) as i64,
            )
        });

    match video {
        Some(v) => {
            let mut urls = Vec::new();
            let h = v.get("height").and_then(|x| x.as_i64()).unwrap_or(0);
            if let Some(u) = v.get("url").and_then(|x| x.as_str()) {
                urls.push(RawUrl {
                    label: if has_audio(v) {
                        format!("Video+audio {h}p (satu link)")
                    } else {
                        format!("Video {h}p (tanpa audio)")
                    },
                    url: u.into(),
                });
            }
            let (mut est, mut estimated) = fmt_size(v, duration);
            if !has_audio(v) {
                if let Some(a) = audio {
                    if let Some(u) = a.get("url").and_then(|x| x.as_str()) {
                        urls.push(RawUrl { label: "Audio (terpisah)".into(), url: u.into() });
                    }
                    let (a_est, a_estimated) = fmt_size(a, duration);
                    est = match (est, a_est) {
                        (Some(x), Some(y)) => Some(x + y),
                        _ => None,
                    };
                    estimated = estimated || a_estimated;
                }
                // Alternatif satu link: format progressive gabungan <= batas.
                if let Some(c) = formats
                    .iter()
                    .filter(|f| {
                        has_video(f)
                            && has_audio(f)
                            && f.get("height").and_then(|x| x.as_i64()).unwrap_or(0) <= max_h
                    })
                    .max_by_key(|f| f.get("height").and_then(|x| x.as_i64()).unwrap_or(0))
                {
                    if let Some(u) = c.get("url").and_then(|x| x.as_str()) {
                        let ch = c.get("height").and_then(|x| x.as_i64()).unwrap_or(0);
                        if !urls.iter().any(|r| r.url == u) {
                            urls.push(RawUrl {
                                label: format!("Video+audio gabungan {ch}p (satu link)"),
                                url: u.into(),
                            });
                        }
                    }
                }
            }
            (est, estimated, urls)
        }
        None => (None, false, Vec::new()),
    }
}

/// Opsi terakhir ukuran: HEAD (lalu Range 0-0) ke URL format untuk
/// content-length. URL tidak pernah di-log (ada signature).
fn head_content_length(url: &str) -> Option<u64> {
    let agent = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(5))
        .build();
    if let Ok(resp) = agent.head(url).call() {
        if let Some(n) = resp
            .header("content-length")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|n| *n > 0)
        {
            return Some(n);
        }
    }
    let resp = agent.get(url).set("Range", "bytes=0-0").call().ok()?;
    // Content-Range: bytes 0-0/12345
    if let Some(total) = resp
        .header("content-range")
        .and_then(|v| v.rsplit('/').next().map(|t| t.trim().to_string()))
        .and_then(|t| t.parse::<u64>().ok())
        .filter(|n| *n > 0)
    {
        return Some(total);
    }
    resp.header("content-length")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|n| *n > 1)
}

async fn run_probe(
    state: &AppState,
    url: &str,
    proxy: &Option<String>,
) -> Result<ProbeResult, String> {
    let mut cmd = Command::new(&state.cfg.yt_dlp_path);
    cmd.arg("-J").arg("--no-playlist").arg("--no-warnings");
    if let Some(p) = proxy {
        cmd.arg("--proxy").arg(p);
    }
    if let Some(c) = cookies_for_url(state, url) {
        cmd.arg("--cookies").arg(c);
    }
    cmd.arg("--").arg(url);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);

    let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| "Probe timeout (60 detik).".to_string())?
        .map_err(|e| format!("Tidak bisa menjalankan yt-dlp: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .rev()
            .find(|l| l.contains("ERROR"))
            .unwrap_or("yt-dlp gagal membaca URL ini.")
            .trim()
            .to_string();
        return Err(line);
    }
    let json: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("Respons yt-dlp tidak bisa dibaca: {e}"))?;
    let formats = json
        .get("formats")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let cap = cap_bytes(state).await;
    let duration = json.get("duration").and_then(|v| v.as_f64());
    let mut options: Vec<FormatOption> = FORMATS
        .iter()
        .map(|(key, label)| {
            let (est, size_estimated, raw_urls) = pick_raw(&formats, key, duration);
            FormatOption {
                key: key.to_string(),
                label: label.to_string(),
                estimated_bytes: est,
                size_estimated,
                over_cap: false,
                mode: "unknown".into(),
                raw_urls,
            }
        })
        .collect();

    // Yang masih tidak terestimasi dari JSON: HEAD content-length URL
    // formatnya (maks 6 URL unik, paralel, timeout 5 detik). Lewati kalau
    // user pakai proxy sendiri supaya request tidak bocor langsung.
    if proxy.is_none() {
        let mut urls: Vec<String> = Vec::new();
        for o in options.iter().filter(|o| o.estimated_bytes.is_none()) {
            for r in &o.raw_urls {
                // Link gabungan alternatif tidak ikut hitungan ukuran utama.
                if r.label.contains("gabungan") {
                    continue;
                }
                if !urls.contains(&r.url) && urls.len() < 6 {
                    urls.push(r.url.clone());
                }
            }
        }
        if !urls.is_empty() {
            let mut handles = Vec::new();
            for u in urls {
                let u2 = u.clone();
                handles.push((
                    u,
                    tokio::task::spawn_blocking(move || head_content_length(&u2)),
                ));
            }
            let mut sizes: std::collections::HashMap<String, u64> = Default::default();
            for (u, h) in handles {
                if let Ok(Some(n)) = h.await {
                    sizes.insert(u, n);
                }
            }
            for o in options.iter_mut().filter(|o| o.estimated_bytes.is_none()) {
                let parts: Vec<&RawUrl> =
                    o.raw_urls.iter().filter(|r| !r.label.contains("gabungan")).collect();
                if !parts.is_empty() && parts.iter().all(|r| sizes.contains_key(&r.url)) {
                    o.estimated_bytes = Some(parts.iter().map(|r| sizes[&r.url]).sum());
                    o.size_estimated = false;
                }
            }
        }
    }

    for o in options.iter_mut() {
        o.over_cap = o.estimated_bytes.map(|e| e > cap).unwrap_or(false);
        o.mode = if o.over_cap {
            "raw".into()
        } else if o.estimated_bytes.is_some() {
            "server".into()
        } else {
            "unknown".into()
        };
    }
    Ok(ProbeResult {
        title: json.get("title").and_then(|v| v.as_str()).map(|s| s.to_string()),
        thumbnail: json.get("thumbnail").and_then(|v| v.as_str()).map(|s| s.to_string()),
        duration,
        cap_bytes: cap,
        formats: options,
    })
}

async fn raw_urls_via_g(
    state: &AppState,
    url: &str,
    format: &str,
    proxy: &Option<String>,
) -> Vec<RawUrl> {
    let Some((selector, _)) = format_args(format) else {
        return Vec::new();
    };
    let mut cmd = Command::new(&state.cfg.yt_dlp_path);
    cmd.arg("-g").arg("--no-playlist").arg("--no-warnings").arg("-f").arg(selector);
    if let Some(p) = proxy {
        cmd.arg("--proxy").arg(p);
    }
    if let Some(c) = cookies_for_url(state, url) {
        cmd.arg("--cookies").arg(c);
    }
    cmd.arg("--").arg(url);
    cmd.stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(60), cmd.output()).await else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim())
        .filter(|l| l.starts_with("http"))
        .enumerate()
        .map(|(i, u)| RawUrl {
            label: if i == 0 { "Video / utama".into() } else { format!("Audio / bagian {}", i + 1) },
            url: u.to_string(),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Download worker
// ---------------------------------------------------------------------------

async fn update_job<F: FnOnce(&mut Job)>(state: &AppState, id: &str, f: F) {
    if let Some(job) = state.jobs.lock().await.get_mut(id) {
        f(job);
    }
}

async fn spawn_download(state: AppState, id: String) {
    let state2 = state.clone();
    let id2 = id.clone();
    let handle = tokio::spawn(async move {
        run_download(state2.clone(), id2.clone()).await;
        state2.handles.lock().await.remove(&id2);
    });
    state.handles.lock().await.insert(id, handle);
}

async fn fail_job(state: &AppState, id: &str, msg: String) {
    state.stats.downloads_failed.fetch_add(1, Ordering::SeqCst);
    log(state, "error", format!("Job {id} gagal: {msg}")).await;
    update_job(state, id, |j| {
        j.status = JobStatus::Error;
        j.speed = None;
        j.eta = None;
        j.error = Some(msg);
    })
    .await;
}

async fn run_download(state: AppState, id: String) {
    let _permit = match state.semaphore.clone().acquire_owned().await {
        Ok(p) => p,
        Err(_) => return,
    };
    let job = {
        let jobs = state.jobs.lock().await;
        match jobs.get(&id) {
            Some(j) => j.clone(),
            None => return,
        }
    };
    let proxy = pick_proxy(&state, &job.user_proxy).await;
    let cap = cap_bytes(&state).await;

    // --- Probe dulu: tentukan mode server vs raw berdasarkan cap ---
    update_job(&state, &id, |j| {
        j.status = JobStatus::Probing;
        j.cap_bytes = cap;
        j.error = None;
    })
    .await;

    let probe = run_probe(&state, &job.url, &proxy).await;
    let mut estimated: Option<u64> = None;
    let mut size_estimated = false;
    if let Ok(p) = &probe {
        if let Some(opt) = p.formats.iter().find(|f| f.key == job.format) {
            estimated = opt.estimated_bytes;
            size_estimated = opt.size_estimated;
            if opt.over_cap {
                // Terlalu besar untuk server: kasih URL mentah, jangan download.
                let raw = if opt.raw_urls.is_empty() {
                    raw_urls_via_g(&state, &job.url, &job.format, &proxy).await
                } else {
                    opt.raw_urls.clone()
                };
                state.stats.downloads_raw.fetch_add(1, Ordering::SeqCst);
                log(
                    &state,
                    "info",
                    format!(
                        "Job {id} {} estimasi {} > cap {} -> raw URL",
                        job.format,
                        estimated.unwrap_or(0),
                        cap
                    ),
                )
                .await;
                update_job(&state, &id, |j| {
                    j.status = JobStatus::Raw;
                    j.mode = "raw".into();
                    j.progress = 100.0;
                    j.title = p.title.clone();
                    j.thumbnail = p.thumbnail.clone();
                    j.estimated_bytes = estimated;
                    j.size_estimated = size_estimated;
                    j.raw_urls = raw;
                })
                .await;
                return;
            }
        }
        let (t, th) = (p.title.clone(), p.thumbnail.clone());
        update_job(&state, &id, |j| {
            j.title = t;
            j.thumbnail = th;
            j.estimated_bytes = estimated;
            j.size_estimated = size_estimated;
        })
        .await;
    } else if let Err(e) = &probe {
        log(&state, "warn", format!("Job {id} probe gagal ({e}), lanjut dengan --max-filesize")).await;
    }

    // --- Download di server (dengan pengaman --max-filesize cap) ---
    let (selector, extra) = match format_args(&job.format) {
        Some(v) => v,
        None => {
            fail_job(&state, &id, format!("Format tidak dikenal: {}", job.format)).await;
            return;
        }
    };
    if let Err(e) = fs::create_dir_all(&state.cfg.download_dir).await {
        fail_job(&state, &id, format!("Tidak bisa membuat folder download: {e}")).await;
        return;
    }
    update_job(&state, &id, |j| {
        j.status = JobStatus::Downloading;
        j.mode = "server".into();
        j.progress = 0.0;
    })
    .await;
    log(
        &state,
        "info",
        format!(
            "Job {id} download {} dari {}{}",
            job.format,
            url_host(&job.url),
            proxy.as_ref().map(|p| format!(" via proxy {}", redact_proxy(p))).unwrap_or_default()
        ),
    )
    .await;

    let template = state
        .cfg
        .download_dir
        .join(format!("{id}-%(title).180B.%(ext)s"));
    let mut cmd = Command::new(&state.cfg.yt_dlp_path);
    cmd.arg("--newline")
        .arg("--no-playlist")
        .arg("--no-simulate")
        .arg("--max-filesize")
        .arg(cap.to_string())
        .arg("--progress-template")
        .arg("download:PROGRESS %(progress._percent_str)s|%(progress._speed_str)s|%(progress._eta_str)s")
        .arg("--print")
        .arg("after_move:FILEPATH %(filepath)s")
        .arg("-f")
        .arg(&selector)
        .args(&extra)
        .arg("-o")
        .arg(&template);
    if let Some(p) = &proxy {
        cmd.arg("--proxy").arg(p);
    }
    if let Some(c) = cookies_for_url(&state, &job.url) {
        cmd.arg("--cookies").arg(c);
    }
    cmd.arg("--").arg(&job.url);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            fail_job(
                &state,
                &id,
                format!("Tidak bisa menjalankan yt-dlp ({}): {e}", state.cfg.yt_dlp_path),
            )
            .await;
            return;
        }
    };
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");
    let stderr_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut last_error: Option<String> = None;
        let mut tail: Vec<String> = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.contains("ERROR") {
                last_error = Some(line.clone());
            }
            tail.push(line);
            if tail.len() > 20 {
                tail.remove(0);
            }
        }
        (last_error, tail)
    });

    let mut filepath: Option<String> = None;
    let mut max_filesize_hit = false;
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.to_ascii_lowercase().contains("max-filesize")
            || line.to_ascii_lowercase().contains("larger than max")
        {
            max_filesize_hit = true;
        }
        if let Some(rest) = line.strip_prefix("PROGRESS ") {
            let mut parts = rest.split('|');
            let percent = parts.next().unwrap_or("").trim().trim_end_matches('%');
            let speed = parts.next().map(|s| s.trim().to_string());
            let eta = parts.next().map(|s| s.trim().to_string());
            if let Ok(p) = percent.parse::<f64>() {
                update_job(&state, &id, |j| {
                    j.progress = p.clamp(0.0, 100.0);
                    j.speed = speed.filter(|s| !s.is_empty() && s != "Unknown");
                    j.eta = eta.filter(|s| !s.is_empty() && s != "Unknown");
                })
                .await;
            }
        } else if let Some(rest) = line.strip_prefix("FILEPATH ") {
            filepath = Some(rest.trim().to_string());
        } else if line.contains("[ExtractAudio]") || line.contains("[Merger]") {
            update_job(&state, &id, |j| {
                j.speed = None;
                j.eta = Some("memproses".into());
            })
            .await;
        }
    }
    let status = child.wait().await;
    let (last_error, tail) = stderr_task.await.unwrap_or((None, Vec::new()));
    if tail.iter().any(|l| {
        let l = l.to_ascii_lowercase();
        l.contains("max-filesize") || l.contains("larger than max")
    }) {
        max_filesize_hit = true;
    }

    match status {
        Ok(s) if s.success() => {
            let filename = match filepath
                .as_deref()
                .and_then(|p| Path::new(p).file_name())
                .map(|n| n.to_string_lossy().into_owned())
            {
                Some(name) => Some(name),
                None => find_file_by_prefix(&state.cfg.download_dir, &id).await,
            };
            match filename {
                Some(name) => {
                    let size = fs::metadata(state.cfg.download_dir.join(&name))
                        .await
                        .map(|m| m.len())
                        .unwrap_or(0);
                    // Jaga-jaga: file hasil ternyata > cap -> hapus, kasih raw.
                    if size > cap {
                        let _ = fs::remove_file(state.cfg.download_dir.join(&name)).await;
                        let raw = raw_urls_via_g(&state, &job.url, &job.format, &proxy).await;
                        state.stats.downloads_raw.fetch_add(1, Ordering::SeqCst);
                        update_job(&state, &id, |j| {
                            j.status = JobStatus::Raw;
                            j.mode = "raw".into();
                            j.progress = 100.0;
                            j.estimated_bytes = Some(size);
                            j.raw_urls = raw;
                        })
                        .await;
                        return;
                    }
                    // Rename dari nama kerja "{id}-<judul>.<ext>" jadi nama
                    // judul bersih "<judul>.<ext>" supaya URL-nya bentuk
                    // /file/<judul>.<ext> seperti MeTube. Suffix id hanya
                    // kalau nama itu sudah dipakai file lain.
                    let name = finalize_filename(&state.cfg.download_dir, &id, &name).await;
                    state.stats.downloads_done.fetch_add(1, Ordering::SeqCst);
                    state.stats.bytes_downloaded.fetch_add(size, Ordering::SeqCst);
                    let expires = now_secs() + effective_ttl_secs(&state).await;
                    log(&state, "info", format!("Job {id} selesai, {size} byte, expire {expires}")).await;
                    update_job(&state, &id, |j| {
                        j.status = JobStatus::Done;
                        j.progress = 100.0;
                        j.speed = None;
                        j.eta = None;
                        j.file_url = Some(file_url(&name));
                        j.filename = Some(name);
                        j.file_size = Some(size);
                        j.expires_at = Some(expires);
                    })
                    .await;
                }
                None if max_filesize_hit => {
                    // Ukuran tidak diketahui saat probe, ternyata > cap.
                    let raw = raw_urls_via_g(&state, &job.url, &job.format, &proxy).await;
                    state.stats.downloads_raw.fetch_add(1, Ordering::SeqCst);
                    update_job(&state, &id, |j| {
                        j.status = JobStatus::Raw;
                        j.mode = "raw".into();
                        j.progress = 100.0;
                        j.raw_urls = raw;
                    })
                    .await;
                }
                None => {
                    fail_job(
                        &state,
                        &id,
                        "yt-dlp selesai tapi file hasil tidak ditemukan.".into(),
                    )
                    .await;
                }
            }
        }
        Ok(s) => {
            if max_filesize_hit {
                let raw = raw_urls_via_g(&state, &job.url, &job.format, &proxy).await;
                if !raw.is_empty() {
                    state.stats.downloads_raw.fetch_add(1, Ordering::SeqCst);
                    update_job(&state, &id, |j| {
                        j.status = JobStatus::Raw;
                        j.mode = "raw".into();
                        j.progress = 100.0;
                        j.raw_urls = raw;
                    })
                    .await;
                    return;
                }
            }
            let msg = last_error
                .or_else(|| tail.last().cloned())
                .unwrap_or_else(|| format!("yt-dlp keluar dengan kode {s}"));
            cleanup_prefix(&state.cfg.download_dir, &id).await;
            fail_job(&state, &id, msg).await;
        }
        Err(e) => fail_job(&state, &id, format!("Gagal menunggu yt-dlp: {e}")).await,
    }
}

fn strip_job_prefix(id: &str, filename: &str) -> String {
    let prefix = format!("{id}-");
    filename.strip_prefix(&prefix).unwrap_or(filename).to_string()
}

/// URL download utama: /file/<nama file ter-encode>.
fn file_url(filename: &str) -> String {
    format!("/file/{}", percent_encode(filename))
}

/// Rename file hasil dari nama kerja "{id}-<judul>.<ext>" ke nama judul
/// bersih. Kalau nama bersih sudah ada (job lain dengan judul sama),
/// tambahkan suffix " ({id})" sebelum ekstensi. Pakai hard_link supaya
/// tidak menimpa file lain saat dua job selesai bersamaan.
async fn finalize_filename(dir: &Path, id: &str, prefixed: &str) -> String {
    let display = strip_job_prefix(id, prefixed);
    if display.is_empty() || display == prefixed {
        return prefixed.to_string();
    }
    let (stem, ext) = match display.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
            (stem.to_string(), format!(".{ext}"))
        }
        _ => (display.clone(), String::new()),
    };
    let src = dir.join(prefixed);
    for attempt in 0..100 {
        let candidate = match attempt {
            0 => display.clone(),
            1 => format!("{stem} ({id}){ext}"),
            n => format!("{stem} ({id}-{n}){ext}"),
        };
        let dst = dir.join(&candidate);
        match fs::hard_link(&src, &dst).await {
            Ok(()) => {
                let _ = fs::remove_file(&src).await;
                return candidate;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                // Filesystem tidak mendukung hard_link: rename biasa,
                // hanya kalau tujuan belum ada.
                if fs::metadata(&dst).await.is_err()
                    && fs::rename(&src, &dst).await.is_ok()
                {
                    return candidate;
                }
                continue;
            }
        }
    }
    prefixed.to_string()
}

/// Hapus file hasil milik job, kecuali nama yang sama sedang dipakai job
/// Done lain (bisa terjadi setelah job lama expire lalu judul sama
/// didownload ulang dan memakai nama yang sama).
async fn remove_job_file(state: &AppState, owner_id: &str, filename: &str) {
    let shared = {
        let jobs = state.jobs.lock().await;
        jobs.values().any(|j| {
            j.id != owner_id
                && j.status == JobStatus::Done
                && j.filename.as_deref() == Some(filename)
        })
    };
    if !shared {
        if let Some(path) = safe_join(&state.cfg.download_dir, filename) {
            let _ = fs::remove_file(path).await;
        }
    }
}

async fn find_file_by_prefix(dir: &Path, id: &str) -> Option<String> {
    let prefix = format!("{id}-");
    let mut entries = fs::read_dir(dir).await.ok()?;
    let mut found = None;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix)
            && !name.ends_with(".part")
            && !name.ends_with(".ytdl")
            && !name.ends_with(".temp")
        {
            found = Some(name);
        }
    }
    found
}

async fn cleanup_prefix(dir: &Path, id: &str) {
    let prefix = format!("{id}-");
    if let Ok(mut entries) = fs::read_dir(dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) {
                let _ = fs::remove_file(entry.path()).await;
            }
        }
    }
}

/// File ini masih milik job tercatat? Job aktif (Queued/Probing/
/// Downloading) melindungi file kerja berprefix "{id}-" dan filename-nya;
/// job Done yang belum expire melindungi filename-nya. Job Raw/Error/
/// Expired tidak punya file hasil, jadi tidak melindungi apa pun.
async fn file_protected(state: &AppState, name: &str, now: u64) -> bool {
    let jobs = state.jobs.lock().await;
    jobs.values().any(|j| match j.status {
        JobStatus::Queued | JobStatus::Probing | JobStatus::Downloading => {
            name.starts_with(&format!("{}-", j.id))
                || j.filename.as_deref() == Some(name)
        }
        JobStatus::Done => {
            j.expires_at.map(|e| e > now).unwrap_or(true)
                && j.filename.as_deref() == Some(name)
        }
        JobStatus::Raw | JobStatus::Expired | JobStatus::Error => false,
    })
}

/// Orphan cleanup: jobs hanya di memori, jadi file hasil yang ada di
/// folder download saat server restart/exit sebelum TTL habis tidak
/// punya job tercatat dan tidak akan pernah dihapus sweeper expire.
/// Scan folder: file reguler yang mtime-nya sudah lebih tua dari TTL
/// efektif dan tidak dilindungi job tercatat (file_protected) dihapus,
/// termasuk sisa .part/.ytdl/.temp. Direktori dan symlink dilewati
/// (file_type DirEntry tidak mengikuti symlink, jadi target di luar
/// folder tidak pernah disentuh).
async fn cleanup_orphans(state: &AppState, now: u64, warned: &mut HashSet<String>) {
    let ttl = effective_ttl_secs(state).await;
    if ttl == 0 {
        return;
    }
    let Ok(mut entries) = fs::read_dir(&state.cfg.download_dir).await else {
        return;
    };
    let mut still_failing: HashSet<String> = HashSet::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(file_type) = entry.file_type().await else {
            continue;
        };
        if !file_type.is_file() {
            continue; // direktori/symlink/lainnya: jangan disentuh
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        let Some(mtime) = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
        else {
            continue;
        };
        if mtime.saturating_add(ttl) > now {
            continue; // masih dalam TTL
        }
        if file_protected(state, &name, now).await {
            continue;
        }
        match fs::remove_file(entry.path()).await {
            Ok(()) => {
                log(state, "info", format!("File orphan expire dihapus: {name}")).await;
            }
            Err(e) => {
                // Gagal hapus (mis. permission): warn sekali saja per
                // file, jangan spam tiap sweep 10 detik.
                if !warned.contains(&name) {
                    log(
                        state,
                        "warn",
                        format!("File orphan {name} gagal dihapus: {e}"),
                    )
                    .await;
                }
                still_failing.insert(name);
            }
        }
    }
    // Hanya ingat file yang masih gagal di scan ini; yang sudah bersih
    // atau hilang tidak menumpuk di set.
    *warned = still_failing;
}

/// Sweeper: hapus file yang lewat TTL (default 10 menit), plus file
/// orphan sisa restart yang mtime-nya lewat TTL.
async fn sweeper(state: AppState) {
    let mut orphan_warned: HashSet<String> = HashSet::new();
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let now = now_secs();
        let expired: Vec<(String, Option<String>)> = {
            let jobs = state.jobs.lock().await;
            jobs.values()
                .filter(|j| j.status == JobStatus::Done && j.expires_at.map(|e| e <= now).unwrap_or(false))
                .map(|j| (j.id.clone(), j.filename.clone()))
                .collect()
        };
        for (id, filename) in expired {
            if let Some(name) = filename {
                if let Some(path) = safe_join(&state.cfg.download_dir, &name) {
                    let _ = fs::remove_file(path).await;
                }
            }
            cleanup_prefix(&state.cfg.download_dir, &id).await;
            update_job(&state, &id, |j| {
                j.status = JobStatus::Expired;
                // filename dipertahankan supaya /file/<nama> bisa balas
                // 410 (bukan 404) selama job-nya masih tercatat.
                j.file_url = None;
                j.expires_at = None;
            })
            .await;
            log(&state, "info", format!("Job {id} file expire, dihapus")).await;
        }
        cleanup_orphans(&state, now, &mut orphan_warned).await;
    }
}

// ---------------------------------------------------------------------------
// Admin token + session
// ---------------------------------------------------------------------------

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    } else {
        // Fallback lemah (hanya kalau /dev/urandom tidak ada).
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for (i, b) in buf.iter_mut().enumerate() {
            *b = ((seed >> ((i % 16) * 8)) & 0xff) as u8 ^ (i as u8).wrapping_mul(37);
        }
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn load_or_generate_token(cfg: &Config) -> String {
    if let Some(t) = &cfg.admin_token_env {
        println!("Admin token: dari env ADMIN_TOKEN");
        return t.clone();
    }
    if let Ok(s) = std::fs::read_to_string(&cfg.admin_token_file) {
        let t = s.trim().to_string();
        if t.len() >= 16 {
            println!("Admin token: dibaca dari {:?}", cfg.admin_token_file);
            return t;
        }
    }
    let token = random_hex(24);
    match std::fs::write(&cfg.admin_token_file, format!("{token}\n")) {
        Ok(()) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &cfg.admin_token_file,
                    std::fs::Permissions::from_mode(0o600),
                );
            }
            println!("==================================================");
            println!("Admin token BARU dibuat, simpan baik-baik:");
            println!("  {token}");
            println!("Tersimpan di {:?} (chmod 600), login di /adm/login", cfg.admin_token_file);
            println!("==================================================");
        }
        Err(e) => {
            eprintln!("Gagal menulis token file {:?}: {e}", cfg.admin_token_file);
            println!("Admin token (hanya di console ini): {token}");
        }
    }
    token
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn hash_session_id(sid: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(sid.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Semua nilai cookie fgsi_adm yang dikirim browser. Browser bisa mengirim
/// dua cookie bernama sama (Path=/adm lama + Path=/ baru) setelah update,
/// jadi jangan berhenti di yang pertama.
fn session_ids_from_headers(headers: &HeaderMap) -> Vec<String> {
    let Some(cookie) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) else {
        return Vec::new();
    };
    cookie
        .split(';')
        .filter_map(|part| part.trim().strip_prefix("fgsi_adm="))
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Tulis session ke disk (atomik tmp+rename, file chmod 600, folder 700).
/// Isinya hanya hash session id + waktu buat/expire.
fn save_sessions_to(path: &Path, sessions: &HashMap<String, SessionRecord>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && parent != Path::new(".") {
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
    }
    let mut records: Vec<&SessionRecord> = sessions.values().collect();
    records.sort_by_key(|r| r.created_at);
    let body = serde_json::json!({ "sessions": records }).to_string();
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Load session dari disk saat start, buang yang sudah expire (dan tulis
/// ulang file kalau ada yang dibuang). File rusak/tidak ada = mulai kosong.
fn load_sessions(cfg: &Config) -> HashMap<String, SessionRecord> {
    let now = now_secs();
    let mut map: HashMap<String, SessionRecord> = HashMap::new();
    let Ok(content) = std::fs::read_to_string(&cfg.sessions_file) else {
        return map;
    };
    let records: Vec<SessionRecord> =
        serde_json::from_str::<serde_json::Value>(&content)
            .ok()
            .and_then(|v| {
                let arr = v.get("sessions").cloned().unwrap_or(v);
                serde_json::from_value(arr).ok()
            })
            .unwrap_or_default();
    let total = records.len();
    for rec in records {
        if rec.expires_at > now && !rec.hash.is_empty() {
            map.insert(rec.hash.clone(), rec);
        }
    }
    if map.len() != total {
        let _ = save_sessions_to(&cfg.sessions_file, &map);
    }
    map
}

/// Persist session sekarang juga; kegagalan hanya di-log (session tetap
/// jalan di memori, tapi tidak selamat dari restart).
async fn persist_sessions(state: &AppState, sessions: &HashMap<String, SessionRecord>) {
    if let Err(e) = save_sessions_to(&state.cfg.sessions_file, sessions) {
        log(
            state,
            "warn",
            format!("Gagal menyimpan session admin ke {:?}: {e}", state.cfg.sessions_file),
        )
        .await;
    }
}

/// Cookie session persisten: Max-Age mengikuti durasi session, Path=/.
/// Secure hanya kalau memang https (BASE_URL https / x-forwarded-proto
/// https / Forwarded proto=https) supaya login http://localhost tetap jalan.
fn session_cookie(state: &AppState, headers: &HeaderMap, sid: &str, max_age: u64) -> String {
    let forwarded_https = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(',').next().unwrap_or("").trim().eq_ignore_ascii_case("https"))
        .unwrap_or(false)
        || headers
            .get("forwarded")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.to_ascii_lowercase().contains("proto=https"))
            .unwrap_or(false);
    let secure = if state.cfg.base_url.to_ascii_lowercase().starts_with("https://")
        || forwarded_https
    {
        "; Secure"
    } else {
        ""
    };
    format!("fgsi_adm={sid}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}{secure}")
}

async fn is_admin(state: &AppState, headers: &HeaderMap) -> bool {
    let sids = session_ids_from_headers(headers);
    if sids.is_empty() {
        return false;
    }
    let now = now_secs();
    let mut sessions = state.sessions.lock().await;
    let mut pruned = false;
    for sid in &sids {
        let hash = hash_session_id(sid);
        match sessions.get(&hash) {
            Some(rec) if rec.expires_at > now => {
                if pruned {
                    persist_sessions(state, &sessions).await;
                }
                return true;
            }
            Some(_) => {
                sessions.remove(&hash);
                pruned = true;
            }
            None => {}
        }
    }
    if pruned {
        persist_sessions(state, &sessions).await;
    }
    false
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "404 Not Found").into_response()
}

// ---------------------------------------------------------------------------
// Middleware: stats + request log + block IP/negara
// ---------------------------------------------------------------------------

async fn track_middleware(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    let method = req.method().to_string();
    let path = req.uri().path().to_string();
    let ip = client_ip(req.headers(), Some(addr));
    let country = client_country(req.headers());

    state.stats.total_requests.fetch_add(1, Ordering::SeqCst);
    {
        let mut ips = state.unique_ips.lock().await;
        if ips.len() < 10_000 {
            ips.insert(ip.clone());
        }
    }

    // Block IP/negara untuk akses umum. /adm/login dikecualikan supaya admin
    // tidak terkunci permanen (login tetap rate-limited + token).
    let is_login = path == "/adm/login" || path == "/adm/api/login";
    let blocked = if is_login {
        false
    } else {
        let ac = state.admin_cfg.lock().await;
        ip_blocked(&ip, &ac.blocked_ips)
            || country
                .as_ref()
                .map(|c| ac.blocked_countries.iter().any(|b| b.trim().eq_ignore_ascii_case(c)))
                .unwrap_or(false)
    };

    let resp = if blocked {
        (StatusCode::FORBIDDEN, "403 Forbidden").into_response()
    } else {
        next.run(req).await
    };

    let entry = RequestLog {
        ts: now_secs(),
        method,
        path,
        status: resp.status().as_u16(),
        duration_ms: started.elapsed().as_millis() as u64,
        ip,
        country,
    };
    let mut logs = state.request_logs.lock().await;
    logs.push_back(entry);
    while logs.len() > 500 {
        logs.pop_front();
    }
    resp
}

// ---------------------------------------------------------------------------
// Handler publik
// ---------------------------------------------------------------------------

fn base_url(state: &AppState, headers: &HeaderMap) -> String {
    if !state.cfg.base_url.is_empty() {
        return state.cfg.base_url.clone();
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost");
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("http");
    format!("{proto}://{host}")
}

async fn index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    spa_index(&state, &headers)
}

async fn asset_handler(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let _ = &state;
    let _ = &headers;
    asset_response(&format!("assets/{path}")).unwrap_or_else(not_found)
}

/// Fallback SPA: path publik tak dikenal -> index React.
/// /adm* dan /api* tetap 404 (stealth admin tidak bocor lewat fallback).
async fn spa_fallback(
    State(state): State<AppState>,
    headers: HeaderMap,
    req: Request,
) -> Response {
    let path = req.uri().path();
    if path.starts_with("/adm") || path.starts_with("/api") {
        return not_found();
    }
    if let Some(resp) = asset_response(path.trim_start_matches('/')) {
        return resp;
    }
    spa_index(&state, &headers)
}

async fn robots(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let base = base_url(&state, &headers);
    let body = format!(
        "User-agent: *\nAllow: /\nDisallow: /adm/\nDisallow: /api/\nDisallow: /file/\n\nSitemap: {base}/sitemap.xml\n"
    );
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}

async fn sitemap(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let base = base_url(&state, &headers);
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n<url><loc>{base}/</loc><changefreq>weekly</changefreq><priority>1.0</priority></url>\n</urlset>\n"
    );
    ([(header::CONTENT_TYPE, "application/xml; charset=utf-8")], body).into_response()
}

async fn llms(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let base = base_url(&state, &headers);
    let ttl_mins = effective_ttl_secs(&state).await / 60;
    let body = format!(
        "# FgsiTube\n\n> Web downloader video/audio berbasis yt-dlp. Tempel URL, pilih format (sampai 4K/2160p atau MP3/M4A), unduh. File di server hanya disimpan {ttl_mins} menit.\n\n## Halaman\n- [Beranda]({base}/): form download dan antrean\n\n## Catatan\n- Format besar di atas batas server diberikan sebagai URL langsung dari sumber.\n- Gunakan hanya untuk konten yang kamu punya hak untuk mengunduh.\n"
    );
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}

#[derive(Deserialize)]
struct ProbeRequest {
    url: String,
    #[serde(default)]
    proxy: Option<String>,
}

async fn probe_handler(
    State(state): State<AppState>,
    Json(body): Json<ProbeRequest>,
) -> Result<Json<ProbeResult>, (StatusCode, Json<serde_json::Value>)> {
    let url = body.url.trim().to_string();
    if !valid_url(&url) {
        return Err(err_json(StatusCode::BAD_REQUEST, "URL tidak valid. Harus diawali http:// atau https://"));
    }
    if let Some(reason) = url_block_reason(&state, &url).await {
        return Err(err_json(StatusCode::FORBIDDEN, &reason));
    }
    let user_proxy = match body.proxy.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) if valid_proxy(p) => Some(p.to_string()),
        Some(_) => {
            return Err(err_json(
                StatusCode::BAD_REQUEST,
                "Format proxy tidak valid. Contoh: http://host:port, socks5://user:pass@host:port",
            ))
        }
        None => None,
    };
    let proxy = pick_proxy(&state, &user_proxy).await;
    run_probe(&state, &url, &proxy)
        .await
        .map(Json)
        .map_err(|e| err_json(StatusCode::BAD_GATEWAY, &e))
}

async fn list_jobs(State(state): State<AppState>) -> Json<Vec<Job>> {
    let order = state.order.lock().await;
    let jobs = state.jobs.lock().await;
    Json(order.iter().filter_map(|id| jobs.get(id).cloned()).collect())
}

#[derive(Deserialize)]
struct CreateJob {
    url: String,
    format: String,
    #[serde(default)]
    proxy: Option<String>,
}

async fn create_job(
    State(state): State<AppState>,
    Json(body): Json<CreateJob>,
) -> Result<(StatusCode, Json<Job>), (StatusCode, Json<serde_json::Value>)> {
    let url = body.url.trim().to_string();
    if !valid_url(&url) {
        return Err(err_json(StatusCode::BAD_REQUEST, "URL tidak valid. Harus diawali http:// atau https://"));
    }
    if format_args(&body.format).is_none() {
        return Err(err_json(StatusCode::BAD_REQUEST, "Format tidak dikenal."));
    }
    if let Some(reason) = url_block_reason(&state, &url).await {
        log(&state, "warn", format!("Submit diblokir: {reason}")).await;
        return Err(err_json(StatusCode::FORBIDDEN, &reason));
    }
    let user_proxy = match body.proxy.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) if valid_proxy(p) => Some(p.to_string()),
        Some(_) => {
            return Err(err_json(
                StatusCode::BAD_REQUEST,
                "Format proxy tidak valid. Contoh: http://host:port, socks5://user:pass@host:port",
            ))
        }
        None => None,
    };

    let n = state.counter.fetch_add(1, Ordering::SeqCst) + 1;
    let id = format!("{n}");
    let job = Job {
        id: id.clone(),
        url,
        format: body.format,
        status: JobStatus::Queued,
        progress: 0.0,
        speed: None,
        eta: None,
        title: None,
        thumbnail: None,
        filename: None,
        file_url: None,
        file_size: None,
        estimated_bytes: None,
        size_estimated: false,
        cap_bytes: cap_bytes(&state).await,
        mode: "server".into(),
        raw_urls: Vec::new(),
        error: None,
        created_at: now_secs(),
        expires_at: None,
        user_proxy,
    };
    state.stats.downloads_created.fetch_add(1, Ordering::SeqCst);
    state.jobs.lock().await.insert(id.clone(), job.clone());
    state.order.lock().await.insert(0, id.clone());
    spawn_download(state, id).await;
    Ok((StatusCode::CREATED, Json(job)))
}

async fn delete_job(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    if let Some(handle) = state.handles.lock().await.remove(&id) {
        handle.abort();
    }
    let job = state.jobs.lock().await.remove(&id);
    state.order.lock().await.retain(|x| x != &id);
    match job {
        Some(job) => {
            cleanup_prefix(&state.cfg.download_dir, &id).await;
            if let Some(name) = &job.filename {
                remove_job_file(&state, &id, name).await;
            }
            Ok(StatusCode::NO_CONTENT)
        }
        None => Err(err_json(StatusCode::NOT_FOUND, "Item tidak ditemukan.")),
    }
}

async fn retry_job(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Job>, (StatusCode, Json<serde_json::Value>)> {
    let old_filename: Option<String> = {
        let mut jobs = state.jobs.lock().await;
        match jobs.get_mut(&id) {
            Some(job) => {
                if matches!(job.status, JobStatus::Downloading | JobStatus::Queued | JobStatus::Probing) {
                    return Err(err_json(StatusCode::CONFLICT, "Item masih berjalan, tunggu selesai dulu."));
                }
                job.status = JobStatus::Queued;
                job.progress = 0.0;
                job.speed = None;
                job.eta = None;
                job.error = None;
                let old = job.filename.take();
                job.file_url = None;
                job.file_size = None;
                job.expires_at = None;
                job.raw_urls = Vec::new();
                old
            }
            None => return Err(err_json(StatusCode::NOT_FOUND, "Item tidak ditemukan.")),
        }
    };
    cleanup_prefix(&state.cfg.download_dir, &id).await;
    if let Some(name) = &old_filename {
        remove_job_file(&state, &id, name).await;
    }
    spawn_download(state.clone(), id.clone()).await;
    let job = state.jobs.lock().await.get(&id).cloned().expect("job ada");
    Ok(Json(job))
}

/// Route lama /api/jobs/{id}/file: kompatibilitas saja, redirect ke URL
/// utama /file/<nama judul>.<ext>.
async fn download_file(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> Response {
    let job = state.jobs.lock().await.get(&id).cloned();
    match job {
        Some(j) if j.status == JobStatus::Done => match &j.filename {
            Some(name) => Response::builder()
                .status(StatusCode::FOUND)
                .header(header::LOCATION, file_url(name))
                .body(Body::empty())
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
            None => err_json(StatusCode::NOT_FOUND, "File tidak ada.").into_response(),
        },
        Some(j) if j.status == JobStatus::Expired => {
            err_json(StatusCode::GONE, "File sudah expire, download ulang ya.").into_response()
        }
        Some(_) => err_json(StatusCode::CONFLICT, "File belum siap.").into_response(),
        None => err_json(StatusCode::NOT_FOUND, "Item tidak ditemukan.").into_response(),
    }
}

/// Route utama /file/<nama judul>.<ext> seperti MeTube: file diserve
/// mentah apa adanya dari folder download, tanpa Content-Disposition
/// attachment paksa. Browser menentukan nama simpan dari URL-nya.
async fn serve_file(
    State(state): State<AppState>,
    AxumPath(filename): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    // Hanya basename bersih: tolak traversal (termasuk %2F yang sudah
    // ter-decode axum), backslash, dan file kerja yt-dlp.
    let lower = filename.to_ascii_lowercase();
    if filename.contains('/')
        || filename.contains('\\')
        || filename.contains('\0')
        || lower.ends_with(".part")
        || lower.ends_with(".ytdl")
        || lower.ends_with(".temp")
    {
        return err_json(StatusCode::BAD_REQUEST, "Nama file tidak aman.").into_response();
    }
    let path = match safe_join(&state.cfg.download_dir, &filename) {
        Some(p) => p,
        None => return err_json(StatusCode::BAD_REQUEST, "Nama file tidak aman.").into_response(),
    };
    {
        // File kerja job yang masih jalan ("{id}-<judul>...") jangan
        // diserve; file expire yang tercatat balas 410.
        let jobs = state.jobs.lock().await;
        let mut expired_record = false;
        let mut done_record = false;
        for j in jobs.values() {
            if j.filename.as_deref() == Some(filename.as_str()) {
                match j.status {
                    JobStatus::Done => done_record = true,
                    JobStatus::Expired => expired_record = true,
                    _ => {}
                }
            }
            if !matches!(j.status, JobStatus::Done | JobStatus::Expired)
                && filename.starts_with(&format!("{}-", j.id))
            {
                return err_json(StatusCode::NOT_FOUND, "File tidak ada.").into_response();
            }
        }
        if expired_record && !done_record {
            return err_json(StatusCode::GONE, "File sudah expire, download ulang ya.")
                .into_response();
        }
    }
    let canon_dir = match fs::canonicalize(&state.cfg.download_dir).await {
        Ok(d) => d,
        Err(_) => return err_json(StatusCode::NOT_FOUND, "File tidak ada.").into_response(),
    };
    let canon_file = match fs::canonicalize(&path).await {
        Ok(f) => f,
        Err(_) => return err_json(StatusCode::NOT_FOUND, "File tidak ada.").into_response(),
    };
    if !canon_file.starts_with(&canon_dir) {
        return err_json(StatusCode::BAD_REQUEST, "Nama file tidak aman.").into_response();
    }
    let mut file = match fs::File::open(&canon_file).await {
        Ok(f) => f,
        Err(_) => return err_json(StatusCode::NOT_FOUND, "File tidak ada.").into_response(),
    };
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);

    // Range request (video bisa diputar/seek di browser).
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_range(v, len));
    let (status, start, count) = match range {
        Some(RangeResult::Satisfiable(start, end)) => {
            if file.seek(SeekFrom::Start(start)).await.is_err() {
                return err_json(StatusCode::INTERNAL_SERVER_ERROR, "Tidak bisa membaca file.")
                    .into_response();
            }
            (StatusCode::PARTIAL_CONTENT, start, end - start + 1)
        }
        Some(RangeResult::Unsatisfiable) => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .body(Body::empty())
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        }
        None => (StatusCode::OK, 0, len),
    };

    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type(&filename))
        .header(header::CONTENT_LENGTH, count)
        .header(header::ACCEPT_RANGES, "bytes");
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", start, start + count - 1, len),
        );
    }
    // Sengaja TANPA Content-Disposition: mentahan seperti MeTube.
    builder
        .body(Body::from_stream(ReaderStream::new(file.take(count))))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

enum RangeResult {
    Satisfiable(u64, u64),
    Unsatisfiable,
}

/// Parse header Range satu rentang: bytes=start-end, bytes=start-,
/// bytes=-suffix. Multi-range / format aneh diabaikan (balas 200 penuh).
fn parse_range(value: &str, len: u64) -> Option<RangeResult> {
    let spec = value.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    if len == 0 {
        return Some(RangeResult::Unsatisfiable);
    }
    if a.is_empty() {
        // Suffix: N byte terakhir.
        let n: u64 = b.parse().ok()?;
        if n == 0 {
            return Some(RangeResult::Unsatisfiable);
        }
        let start = len.saturating_sub(n);
        return Some(RangeResult::Satisfiable(start, len - 1));
    }
    let start: u64 = a.parse().ok()?;
    if start >= len {
        return Some(RangeResult::Unsatisfiable);
    }
    let end = if b.is_empty() {
        len - 1
    } else {
        b.parse::<u64>().ok()?.min(len - 1)
    };
    if end < start {
        return Some(RangeResult::Unsatisfiable);
    }
    Some(RangeResult::Satisfiable(start, end))
}

async fn public_info(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "version": VERSION,
        "cap_bytes": cap_bytes(&state).await,
        "file_ttl_secs": effective_ttl_secs(&state).await,
        "formats": FORMATS.iter().map(|(k, l)| serde_json::json!({"key": k, "label": l})).collect::<Vec<_>>(),
    }))
}

// ---------------------------------------------------------------------------
// Handler admin (stealth: tanpa auth = 404)
// ---------------------------------------------------------------------------

async fn adm_root() -> Response {
    not_found()
}

async fn adm_login_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let mut resp = spa_index(&state, &headers);
    resp.headers_mut()
        .insert("x-robots-tag", "noindex, nofollow".parse().unwrap());
    resp
}

#[derive(Deserialize)]
struct LoginBody {
    token: String,
}

async fn adm_login(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> Response {
    let ip = client_ip(&headers, Some(addr));
    let now = now_secs();
    {
        let mut fails = state.login_fails.lock().await;
        let list = fails.entry(ip.clone()).or_default();
        list.retain(|&t| now.saturating_sub(t) < 600);
        if list.len() >= 5 {
            log(&state, "warn", format!("Login admin dibatasi untuk IP {ip}")).await;
            return err_json(StatusCode::TOO_MANY_REQUESTS, "Terlalu banyak percobaan. Coba lagi nanti.")
                .into_response();
        }
    }
    if !constant_time_eq(body.token.trim(), &state.admin_token) {
        state
            .login_fails
            .lock()
            .await
            .entry(ip.clone())
            .or_default()
            .push(now);
        log(&state, "warn", format!("Login admin gagal dari IP {ip}")).await;
        return err_json(StatusCode::UNAUTHORIZED, "Token salah.").into_response();
    }
    state.login_fails.lock().await.remove(&ip);
    let sid = random_hex(32);
    let session_secs = effective_session_hours(&state).await * 3600;
    let expiry = now + session_secs;
    {
        let mut sessions = state.sessions.lock().await;
        sessions.retain(|_, rec| rec.expires_at > now);
        let hash = hash_session_id(&sid);
        sessions.insert(
            hash.clone(),
            SessionRecord {
                hash,
                created_at: now,
                expires_at: expiry,
            },
        );
        // Persist sebelum balas, supaya session langsung selamat restart.
        persist_sessions(&state, &sessions).await;
    }
    log(&state, "info", format!("Login admin sukses dari IP {ip}")).await;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::SET_COOKIE, session_cookie(&state, &headers, &sid, session_secs))
        // Hapus cookie lama Path=/adm (versi sebelum session persist)
        // supaya browser tidak mengirim dua cookie fgsi_adm.
        .header(
            header::SET_COOKIE,
            "fgsi_adm=; HttpOnly; SameSite=Lax; Path=/adm; Max-Age=0",
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{\"ok\":true}"))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn adm_logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_admin(&state, &headers).await {
        return not_found();
    }
    {
        let mut sessions = state.sessions.lock().await;
        for sid in session_ids_from_headers(&headers) {
            sessions.remove(&hash_session_id(&sid));
        }
        // Logout menghapus session dari disk juga, bukan cuma memori.
        persist_sessions(&state, &sessions).await;
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::SET_COOKIE, session_cookie(&state, &headers, "", 0))
        .header(
            header::SET_COOKIE,
            "fgsi_adm=; HttpOnly; SameSite=Lax; Path=/adm; Max-Age=0",
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{\"ok\":true}"))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

macro_rules! require_admin {
    ($state:expr, $headers:expr) => {
        if !is_admin($state, $headers).await {
            return not_found();
        }
    };
}

async fn stored_files(dir: &Path) -> (u64, u64) {
    let (mut count, mut bytes) = (0u64, 0u64);
    if let Ok(mut entries) = fs::read_dir(dir).await {
        while let Ok(Some(e)) = entries.next_entry().await {
            if let Ok(m) = e.metadata().await {
                if m.is_file() {
                    count += 1;
                    bytes += m.len();
                }
            }
        }
    }
    (count, bytes)
}

async fn adm_overview(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(&state, &headers);
    let (queued, active, done, raw, failed_jobs) = {
        let jobs = state.jobs.lock().await;
        let mut q = 0;
        let mut a = 0;
        let mut d = 0;
        let mut r = 0;
        let mut f = 0;
        for j in jobs.values() {
            match j.status {
                JobStatus::Queued => q += 1,
                JobStatus::Probing | JobStatus::Downloading => a += 1,
                JobStatus::Done | JobStatus::Expired => d += 1,
                JobStatus::Raw => r += 1,
                JobStatus::Error => f += 1,
            }
        }
        (q, a, d, r, f)
    };
    let (file_count, file_bytes) = stored_files(&state.cfg.download_dir).await;
    Json(serde_json::json!({
        "version": VERSION,
        "uptime_secs": now_secs().saturating_sub(state.started_at),
        "total_requests": state.stats.total_requests.load(Ordering::SeqCst),
        "unique_ips": state.unique_ips.lock().await.len(),
        "downloads_created": state.stats.downloads_created.load(Ordering::SeqCst),
        "downloads_done": state.stats.downloads_done.load(Ordering::SeqCst),
        "downloads_raw": state.stats.downloads_raw.load(Ordering::SeqCst),
        "downloads_failed": state.stats.downloads_failed.load(Ordering::SeqCst),
        "bytes_downloaded": state.stats.bytes_downloaded.load(Ordering::SeqCst),
        "queued": queued,
        "active": active,
        "jobs_done": done,
        "jobs_raw": raw,
        "jobs_failed": failed_jobs,
        "stored_files": file_count,
        "stored_bytes": file_bytes,
        "cap_bytes": cap_bytes(&state).await,
        "file_ttl_secs": effective_ttl_secs(&state).await,
    }))
    .into_response()
}

async fn adm_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(&state, &headers);
    let (ram_total, ram_avail) = ram_info(state.cfg.ram_total_override);
    let (disk_total, disk_free) = disk_info(&state.cfg.download_dir);
    let load = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_whitespace().take(3).map(|v| v.parse::<f64>().ok()).collect::<Option<Vec<_>>>())
        .unwrap_or_default();
    let active = {
        let jobs = state.jobs.lock().await;
        jobs.values()
            .filter(|j| matches!(j.status, JobStatus::Probing | JobStatus::Downloading))
            .count()
    };
    let ac = state.admin_cfg.lock().await.clone();
    Json(serde_json::json!({
        "version": VERSION,
        "uptime_secs": now_secs().saturating_sub(state.started_at),
        "ram_total": ram_total,
        "ram_used": ram_total.saturating_sub(ram_avail),
        "ram_available": ram_avail,
        "disk_total": disk_total,
        "disk_free": disk_free,
        "loadavg": load,
        "active_workers": active,
        "max_concurrent": state.cfg.max_concurrent,
        "cap_bytes": cap_bytes(&state).await,
        "cap_from_ram_bytes": (ram_total as f64
            * ac.max_file_percent.unwrap_or(state.cfg.max_file_percent).clamp(1.0, 95.0)
            / 100.0) as u64,
        "max_file_percent": ac.max_file_percent.unwrap_or(state.cfg.max_file_percent),
        "max_file_bytes": ac.max_file_bytes.or(state.cfg.max_file_bytes),
        "file_ttl_secs": effective_ttl_secs(&state).await,
        "proxy_pool": ac.proxies.iter().map(|p| redact_proxy(p)).collect::<Vec<_>>(),
        "env_proxy_active": state.cfg.env_proxy.is_some(),
        "session_hours": effective_session_hours(&state).await,
        "download_dir": state.cfg.download_dir.to_string_lossy(),
        "cookies_dir": state.cfg.cookies_dir.to_string_lossy(),
        "platform_cookies": PLATFORMS.iter()
            .filter(|(k, _, _)| cookies_status(&state.cfg, k)["installed"].as_bool().unwrap_or(false))
            .map(|(_, l, _)| *l)
            .collect::<Vec<_>>(),
    }))
    .into_response()
}

async fn adm_logs(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(&state, &headers);
    let logs: Vec<LogEntry> = state.logs.lock().await.iter().rev().cloned().collect();
    Json(logs).into_response()
}

async fn adm_request_logs(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(&state, &headers);
    let logs: Vec<RequestLog> = state.request_logs.lock().await.iter().rev().cloned().collect();
    Json(logs).into_response()
}

async fn adm_get_settings(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(&state, &headers);
    let ac = state.admin_cfg.lock().await.clone();
    Json(serde_json::json!({
        "proxies": ac.proxies,
        "blocked_ips": ac.blocked_ips,
        "blocked_countries": ac.blocked_countries,
        "blocked_domains": ac.blocked_domains,
        "active_platforms": PLATFORMS.iter().filter(|(k, _, _)| platform_active(&ac, k)).map(|(k, _, _)| *k).collect::<Vec<_>>(),
        "allow_other_sites": ac.allow_other_sites.unwrap_or(true),
        "platforms": PLATFORMS.iter().map(|(k, l, _)| serde_json::json!({
            "key": k,
            "label": l,
            "active": platform_active(&ac, k),
            "cookies": cookies_status(&state.cfg, k),
        })).collect::<Vec<_>>(),
        "max_file_percent": ac.max_file_percent,
        "max_file_bytes": ac.max_file_bytes,
        "effective_cap_bytes": cap_bytes(&state).await,
        "file_ttl_mins": ac.file_ttl_mins,
        "effective_file_ttl_secs": effective_ttl_secs(&state).await,
        "session_hours": ac.session_hours,
        "effective_session_hours": effective_session_hours(&state).await,
    }))
    .into_response()
}

fn clean_list(list: Vec<String>, upper: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in list {
        for part in item.split([',', '\n', ';']) {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            let p = if upper { p.to_ascii_uppercase() } else { p.to_string() };
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

async fn adm_save_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut body): Json<AdminConfig>,
) -> Response {
    require_admin!(&state, &headers);
    // Klien lama yang masih mengirim blocked_platforms dimigrasikan di sini.
    migrate_admin_config(&mut body);
    let proxies = clean_list(body.proxies, false);
    for p in &proxies {
        if !valid_proxy(p) {
            return err_json(
                StatusCode::BAD_REQUEST,
                &format!("Proxy tidak valid: {}", redact_proxy(p)),
            )
            .into_response();
        }
    }
    if let Some(p) = body.max_file_percent {
        if !(1.0..=95.0).contains(&p) {
            return err_json(
                StatusCode::BAD_REQUEST,
                "Persen cap harus antara 1 sampai 95%.",
            )
            .into_response();
        }
    }
    if let Some(m) = body.file_ttl_mins {
        if !(1..=10080).contains(&m) {
            return err_json(StatusCode::BAD_REQUEST, "TTL file harus antara 1 sampai 10080 menit (7 hari).")
                .into_response();
        }
    }
    if let Some(h) = body.session_hours {
        if !(1..=720).contains(&h) {
            return err_json(StatusCode::BAD_REQUEST, "Durasi session harus antara 1 sampai 720 jam (30 hari).")
                .into_response();
        }
    }
    let active_platforms: Option<Vec<String>> = body.active_platforms.map(|list| {
        let mut out: Vec<String> = Vec::new();
        for key in list {
            if PLATFORMS.iter().any(|(k, _, _)| *k == key) && !out.contains(&key) {
                out.push(key);
            }
        }
        out
    });
    let new_cfg = AdminConfig {
        proxies,
        blocked_ips: clean_list(body.blocked_ips, false),
        blocked_countries: clean_list(body.blocked_countries, true),
        blocked_domains: clean_list(body.blocked_domains, false)
            .into_iter()
            .map(|d| d.to_ascii_lowercase())
            .collect(),
        blocked_platforms: Vec::new(),
        active_platforms,
        allow_other_sites: body.allow_other_sites,
        max_file_percent: body.max_file_percent,
        max_file_bytes: body.max_file_bytes.filter(|n| *n > 0),
        file_ttl_mins: body.file_ttl_mins,
        session_hours: body.session_hours,
    };
    // Persist dulu, baru terapkan.
    match serde_json::to_string_pretty(&new_cfg) {
        Ok(s) => {
            if let Err(e) = fs::write(&state.cfg.config_file, s).await {
                return err_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("Gagal menyimpan config: {e}"),
                )
                .into_response();
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &state.cfg.config_file,
                    std::fs::Permissions::from_mode(0o600),
                );
            }
        }
        Err(e) => {
            return err_json(StatusCode::INTERNAL_SERVER_ERROR, &format!("Config tidak valid: {e}"))
                .into_response()
        }
    }
    *state.admin_cfg.lock().await = new_cfg;
    log(&state, "info", "Pengaturan admin diperbarui").await;
    Json(serde_json::json!({"ok": true, "effective_cap_bytes": cap_bytes(&state).await}))
        .into_response()
}

#[derive(Deserialize)]
struct CookiesBody {
    content: String,
}

/// Pasang/ganti cookies satu platform. Isi cookies tidak pernah
/// dikembalikan ke UI atau ditulis ke log.
async fn adm_set_platform_cookies(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(key): AxumPath<String>,
    Json(body): Json<CookiesBody>,
) -> Response {
    require_admin!(&state, &headers);
    let Some((key, label)) = PLATFORMS.iter().find(|(k, _, _)| *k == key).map(|(k, l, _)| (*k, *l)) else {
        return not_found();
    };
    let content = body.content.replace("\r\n", "\n");
    let lines = match validate_cookies(&content) {
        Ok(n) => n,
        Err(e) => return err_json(StatusCode::BAD_REQUEST, &e).into_response(),
    };
    if let Err(e) = fs::create_dir_all(&state.cfg.cookies_dir).await {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Tidak bisa membuat folder cookies: {e}"),
        )
        .into_response();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            &state.cfg.cookies_dir,
            std::fs::Permissions::from_mode(0o700),
        );
    }
    let path = platform_cookies_path(&state.cfg, key);
    let tmp = state.cfg.cookies_dir.join(format!(".{key}.cookies.tmp"));
    let mut normalized = content;
    if !normalized.ends_with('\n') {
        normalized.push('\n');
    }
    if let Err(e) = fs::write(&tmp, &normalized).await {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Gagal menyimpan cookies {label}: {e}"),
        )
        .into_response();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    if let Err(e) = fs::rename(&tmp, &path).await {
        let _ = fs::remove_file(&tmp).await;
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Gagal menyimpan cookies {label}: {e}"),
        )
        .into_response();
    }
    log(&state, "info", format!("Cookies platform {label} diperbarui ({lines} baris cookie)")).await;
    Json(serde_json::json!({
        "ok": true,
        "key": key,
        "cookies": cookies_status(&state.cfg, key),
    }))
    .into_response()
}

async fn adm_delete_platform_cookies(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(key): AxumPath<String>,
) -> Response {
    require_admin!(&state, &headers);
    let Some((key, label)) = PLATFORMS.iter().find(|(k, _, _)| *k == key).map(|(k, l, _)| (*k, *l)) else {
        return not_found();
    };
    let path = platform_cookies_path(&state.cfg, key);
    match fs::remove_file(&path).await {
        Ok(()) => {
            log(&state, "info", format!("Cookies platform {label} dihapus")).await;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Gagal menghapus cookies {label}: {e}"),
            )
            .into_response()
        }
    }
    Json(serde_json::json!({
        "ok": true,
        "key": key,
        "cookies": cookies_status(&state.cfg, key),
    }))
    .into_response()
}

async fn adm_jobs(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(&state, &headers);
    list_jobs(State(state)).await.into_response()
}

// ---------------------------------------------------------------------------
// Util kecil
// ---------------------------------------------------------------------------

fn err_json(code: StatusCode, msg: &str) -> (StatusCode, Json<serde_json::Value>) {
    (code, Json(serde_json::json!({ "error": msg })))
}

fn safe_join(dir: &Path, filename: &str) -> Option<PathBuf> {
    let name = Path::new(filename).file_name()?.to_str()?;
    if name != filename || name.is_empty() || name == "." || name == ".." {
        return None;
    }
    Some(dir.join(name))
}

fn content_type(filename: &str) -> &'static str {
    match filename.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "opus" => "audio/opus",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "application/octet-stream",
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

#[tokio::main]
async fn main() {
    let cfg = Config::from_env();
    if let Err(e) = fs::create_dir_all(&cfg.download_dir).await {
        eprintln!("Peringatan: tidak bisa membuat folder download {:?}: {e}", cfg.download_dir);
    }
    let mut admin_cfg: AdminConfig = std::fs::read_to_string(&cfg.config_file)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let migrated_platforms = migrate_admin_config(&mut admin_cfg);
    let admin_token = load_or_generate_token(&cfg);
    let sessions = load_sessions(&cfg);
    let loaded_sessions = sessions.len();

    let state = AppState {
        semaphore: Arc::new(Semaphore::new(cfg.max_concurrent)),
        cfg: cfg.clone(),
        admin_cfg: Arc::new(Mutex::new(admin_cfg)),
        jobs: Arc::new(Mutex::new(HashMap::new())),
        order: Arc::new(Mutex::new(Vec::new())),
        handles: Arc::new(Mutex::new(HashMap::new())),
        counter: Arc::new(AtomicU64::new(0)),
        proxy_rr: Arc::new(AtomicU64::new(0)),
        admin_token: Arc::new(admin_token),
        sessions: Arc::new(Mutex::new(sessions)),
        login_fails: Arc::new(Mutex::new(HashMap::new())),
        stats: Arc::new(Stats::default()),
        unique_ips: Arc::new(Mutex::new(HashSet::new())),
        logs: Arc::new(Mutex::new(VecDeque::new())),
        request_logs: Arc::new(Mutex::new(VecDeque::new())),
        started_at: now_secs(),
    };
    log(&state, "info", format!("FgsiTube v{VERSION} start, cap {} byte, TTL {} detik", cap_bytes(&state).await, cfg.file_ttl_secs)).await;
    if loaded_sessions > 0 {
        log(
            &state,
            "info",
            format!("{loaded_sessions} session admin dimuat dari disk, login tidak perlu diulang"),
        )
        .await;
    }
    if migrated_platforms {
        log(
            &state,
            "warn",
            "Config lama blocked_platforms dimigrasikan ke active_platforms: platform yang dulu diblokir sekarang nonaktif, sisanya aktif. Atur ulang di Pengaturan > Active platform kalau perlu.",
        )
        .await;
    }
    tokio::spawn(sweeper(state.clone()));

    let app = Router::new()
        .route("/", get(index))
        .route("/robots.txt", get(robots))
        .route("/sitemap.xml", get(sitemap))
        .route("/llms.txt", get(llms))
        // Icon/thumbnail stabil di root (file dari frontend/public,
        // ter-embed bersama dist).
        .route("/favicon.svg", get(|| async { asset_response("favicon.svg").unwrap_or_else(not_found) }))
        .route("/favicon.ico", get(|| async { asset_response("favicon.ico").unwrap_or_else(not_found) }))
        .route("/favicon-16x16.png", get(|| async { asset_response("favicon-16x16.png").unwrap_or_else(not_found) }))
        .route("/favicon-32x32.png", get(|| async { asset_response("favicon-32x32.png").unwrap_or_else(not_found) }))
        .route("/apple-touch-icon.png", get(|| async { asset_response("apple-touch-icon.png").unwrap_or_else(not_found) }))
        .route("/icon-192.png", get(|| async { asset_response("icon-192.png").unwrap_or_else(not_found) }))
        .route("/icon-512.png", get(|| async { asset_response("icon-512.png").unwrap_or_else(not_found) }))
        .route("/icon-maskable-512.png", get(|| async { asset_response("icon-maskable-512.png").unwrap_or_else(not_found) }))
        .route("/logo.svg", get(|| async { asset_response("logo.svg").unwrap_or_else(not_found) }))
        .route("/og-image.png", get(|| async { asset_response("og-image.png").unwrap_or_else(not_found) }))
        .route("/site.webmanifest", get(|| async { asset_response("site.webmanifest").unwrap_or_else(not_found) }))
        .route("/api/info", get(public_info))
        .route("/api/probe", post(probe_handler))
        .route("/api/jobs", get(list_jobs).post(create_job))
        .route("/api/jobs/{id}", axum::routing::delete(delete_job))
        .route("/api/jobs/{id}/retry", post(retry_job))
        .route("/api/jobs/{id}/file", get(download_file))
        .route("/file/{filename}", get(serve_file))
        // Admin stealth: /adm = 404, login di /adm/login
        .route("/adm", get(adm_root))
        .route("/adm/login", get(adm_login_page))
        .route("/adm/api/login", post(adm_login))
        .route("/adm/api/logout", post(adm_logout))
        .route("/adm/api/overview", get(adm_overview))
        .route("/adm/api/status", get(adm_status))
        .route("/adm/api/logs", get(adm_logs))
        .route("/adm/api/request-logs", get(adm_request_logs))
        .route("/adm/api/settings", get(adm_get_settings).post(adm_save_settings))
        .route(
            "/adm/api/platforms/{key}/cookies",
            post(adm_set_platform_cookies)
                .delete(adm_delete_platform_cookies)
                .layer(axum::extract::DefaultBodyLimit::max(3_000_000)),
        )
        .route("/adm/api/jobs", get(adm_jobs))
        .route("/assets/{*path}", get(asset_handler))
        .fallback(spa_fallback)
        .layer(middleware::from_fn_with_state(state.clone(), track_middleware))
        .with_state(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], cfg.port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .unwrap_or_else(|e| panic!("Tidak bisa bind {addr}: {e}"));
    println!("FgsiTube v{VERSION} jalan di http://{addr}");
    println!("Folder download: {:?} | TTL file: {} detik", cfg.download_dir, cfg.file_ttl_secs);
    println!("yt-dlp: {} | maks bersamaan: {}", cfg.yt_dlp_path, cfg.max_concurrent);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .expect("server berhenti karena error");
}
