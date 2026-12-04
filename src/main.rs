#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use arboard::Clipboard;
use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Router,
};
use eframe::egui;
use local_ip_address::local_ip;
use qrcode::{Color, QrCode};
use std::{
    collections::hash_map::RandomState,
    env,
    fs,
    hash::{BuildHasher, Hasher},
    io::{BufRead, BufReader, Read, SeekFrom, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_util::io::ReaderStream;
use windows::Networking::{
    Connectivity::NetworkInformation,
    NetworkOperators::{NetworkOperatorTetheringManager, TetheringOperationalState},
};

const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum NetMode {
    LocalWifi,
    Hotspot,
    Internet,
}

#[derive(Default)]
struct HotspotInfo {
    active: bool,
    starting: bool,
    started_by_us: bool,
    ssid: String,
    passphrase: String,
    ip: String,
    status: String,
}

#[derive(Default)]
struct TunnelInfo {
    running: bool,
    public_url: Option<String>,
    status: String,
    child: Option<Child>,
}

struct AppState {
    token: String,
    port: u16,
    shared_file: Mutex<Option<PathBuf>>,
    clipboard_text: Mutex<String>,
    logs: Mutex<Vec<String>>,
    save_dir: PathBuf,
    hotspot: Mutex<HotspotInfo>,
    tunnel: Mutex<TunnelInfo>,
}

impl AppState {
    fn push_log(&self, msg: impl Into<String>) {
        let mut logs = self.logs.lock().unwrap();
        logs.insert(0, msg.into());
        logs.truncate(5);
    }
}

const MOBILE_HTML: &str = r##"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>QRDrop</title>
<style>
  * { box-sizing: border-box; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; }
  body { margin: 0; padding: 16px; background: #0f1115; color: #f3f4f6; }
  .wrap { max-width: 480px; margin: 0 auto; display: flex; flex-direction: column; gap: 14px; }
  h1 { font-size: 20px; margin: 4px 0; text-align: center; letter-spacing: 0.5px; }
  .card { background: #181b22; border: 1px solid #262b36; border-radius: 14px; padding: 16px; }
  .title { font-size: 13px; color: #9ca3af; text-transform: uppercase; letter-spacing: 0.6px; margin-bottom: 10px; }
  .fname { font-size: 15px; font-weight: 600; word-break: break-all; margin-bottom: 12px; color: #e5e7eb; }
  button, .btn {
    display: block; width: 100%; padding: 13px; border: none; border-radius: 10px;
    background: #3b82f6; color: #fff; font-size: 15px; font-weight: 600;
    text-align: center; text-decoration: none; cursor: pointer;
  }
  button:active, .btn:active { background: #2563eb; }
  .btn-sec { background: #262b36; color: #e5e7eb; margin-top: 8px; }
  input[type=file] { display: none; }
  textarea {
    width: 100%; height: 90px; background: #0f1115; color: #f3f4f6;
    border: 1px solid #2d3340; border-radius: 10px; padding: 10px; font-size: 15px; resize: none;
  }
  .status { font-size: 13px; color: #34d399; margin-top: 8px; min-height: 18px; text-align: center; }
  .bar-bg { width: 100%; height: 6px; background: #262b36; border-radius: 4px; overflow: hidden; margin-top: 10px; display: none; }
  .bar { height: 100%; width: 0%; background: #3b82f6; transition: width 0.1s; }
</style>
</head>
<body>
<div class="wrap">
  <h1>QRDrop</h1>

  <div class="card">
    <div class="title">1. С компьютера на телефон</div>
    <div class="fname" id="pc-file">Файл на ПК не выбран</div>
    <a class="btn" id="dl-btn" href="#" style="display:none;">Скачать файл</a>
  </div>

  <div class="card">
    <div class="title">2. С телефона на компьютер</div>
    <label class="btn" for="picker">Выбрать фото или файлы</label>
    <input id="picker" type="file" multiple onchange="uploadFiles(this.files)">
    <div class="bar-bg" id="bar-bg"><div class="bar" id="bar"></div></div>
    <div class="status" id="up-status"></div>
  </div>

  <div class="card">
    <div class="title">3. Общий буфер обмена</div>
    <textarea id="clip" placeholder="Вставь текст или ссылку..."></textarea>
    <button onclick="sendClip()" style="margin-top:8px;">Отправить в буфер ПК</button>
    <button class="btn-sec" onclick="pullClip()">Забрать текст с ПК</button>
    <div class="status" id="clip-status"></div>
  </div>
</div>

<script>
const BASE = window.location.pathname.replace(/\/$/, '');
document.getElementById('dl-btn').href = BASE + '/download';

async function refreshStatus() {
  try {
    const r = await fetch(BASE + '/api/status');
    const d = await r.json();
    const el = document.getElementById('pc-file');
    const btn = document.getElementById('dl-btn');
    if (d.file) {
      el.textContent = d.file;
      btn.style.display = 'block';
    } else {
      el.textContent = 'Перетащи файл в окно на ПК';
      btn.style.display = 'none';
    }
  } catch (e) {}
}
setInterval(refreshStatus, 2000);
refreshStatus();

function uploadFiles(files) {
  if (!files.length) return;
  const fd = new FormData();
  for (const f of files) fd.append('files', f);
  const xhr = new XMLHttpRequest();
  const barBg = document.getElementById('bar-bg');
  const bar = document.getElementById('bar');
  const st = document.getElementById('up-status');
  barBg.style.display = 'block';
  bar.style.width = '0%';
  st.textContent = 'Отправка...';

  xhr.upload.onprogress = (e) => {
    if (e.lengthComputable) {
      const pct = Math.round((e.loaded / e.total) * 100);
      bar.style.width = pct + '%';
      st.textContent = 'Загружено: ' + pct + '%';
    }
  };
  xhr.onload = () => {
    st.textContent = xhr.status === 200 ? xhr.responseText : 'Ошибка загрузки';
    document.getElementById('picker').value = '';
  };
  xhr.onerror = () => { st.textContent = 'Ошибка соединения'; };
  xhr.open('POST', BASE + '/upload');
  xhr.send(fd);
}

async function sendClip() {
  const text = document.getElementById('clip').value;
  const r = await fetch(BASE + '/api/clip', { method: 'POST', body: text });
  document.getElementById('clip-status').textContent = r.ok ? 'Скопировано в Ctrl+V на ПК' : 'Ошибка';
}

async function pullClip() {
  const r = await fetch(BASE + '/api/status');
  const d = await r.json();
  document.getElementById('clip').value = d.clip || '';
  document.getElementById('clip-status').textContent = 'Текст получен с ПК';
}
</script>
</body>
</html>
"##;

fn generate_token() -> String {
    let mut h1 = RandomState::new().build_hasher();
    h1.write_u8(1);
    let mut h2 = RandomState::new().build_hasher();
    h2.write_u8(2);
    format!("{:016x}{:016x}", h1.finish(), h2.finish())
}

fn encode_rfc5987(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn escape_wifi_qr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | ';' | ',' | ':' | '"') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn parse_range(header_val: &str, total_size: u64) -> Option<(u64, u64)> {
    if total_size == 0 {
        return None;
    }
    let spec = header_val.strip_prefix("bytes=")?;
    let first_range = spec.split(',').next()?.trim();
    let (start_str, end_str) = first_range.split_once('-')?;

    if start_str.is_empty() {
        let suffix_len: u64 = end_str.parse().ok()?;
        if suffix_len == 0 {
            return None;
        }
        let start = total_size.saturating_sub(suffix_len);
        Some((start, total_size - 1))
    } else {
        let start: u64 = start_str.parse().ok()?;
        if start >= total_size {
            return None;
        }
        let end = if end_str.is_empty() {
            total_size - 1
        } else {
            end_str.parse::<u64>().ok()?.min(total_size - 1)
        };
        if start > end {
            return None;
        }
        Some((start, end))
    }
}

async fn index_handler(
    Path(token): Path<String>,
    State(state): State<Arc<AppState>>,
) -> Response {
    if token != state.token {
        return (StatusCode::FORBIDDEN, "Доступ запрещен").into_response();
    }
    Html(MOBILE_HTML).into_response()
}

async fn status_handler(
    Path(token): Path<String>,
    State(state): State<Arc<AppState>>,
) -> Response {
    if token != state.token {
        return (StatusCode::FORBIDDEN, "Доступ запрещен").into_response();
    }
    let file_name = state
        .shared_file
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|s| format!("\"{}\"", json_escape(s)))
        .unwrap_or_else(|| "null".to_string());

    let clip = json_escape(&state.clipboard_text.lock().unwrap());
    let body = format!("{{\"file\":{},\"clip\":\"{}\"}}", file_name, clip);

    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

async fn download_handler(
    Path(token): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if token != state.token {
        return (StatusCode::FORBIDDEN, "Доступ запрещен").into_response();
    }

    let file_path = match state.shared_file.lock().unwrap().clone() {
        Some(p) => p,
        None => return (StatusCode::NOT_FOUND, "Файл не выбран").into_response(),
    };

    let mut file = match File::open(&file_path).await {
        Ok(f) => f,
        Err(_) => return (StatusCode::NOT_FOUND, "Не удалось открыть файл").into_response(),
    };

    let total_size = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let filename = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download.bin");

    let ascii_fallback: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();

    let disposition = format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        ascii_fallback,
        encode_rfc5987(filename)
    );

    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some((start, end)) = parse_range(range_val, total_size) {
            let chunk_len = end - start + 1;
            if file.seek(SeekFrom::Start(start)).await.is_err() {
                return (StatusCode::INTERNAL_SERVER_ERROR, "Ошибка чтения файла").into_response();
            }
            if start == 0 {
                state.push_log(format!("Скачивание с докачкой: {}", filename));
            }
            let stream = ReaderStream::new(file.take(chunk_len));
            return (
                StatusCode::PARTIAL_CONTENT,
                [
                    (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                    (header::CONTENT_DISPOSITION, disposition),
                    (header::ACCEPT_RANGES, "bytes".to_string()),
                    (
                        header::CONTENT_RANGE,
                        format!("bytes {}-{}/{}", start, end, total_size),
                    ),
                    (header::CONTENT_LENGTH, chunk_len.to_string()),
                ],
                Body::from_stream(stream),
            )
                .into_response();
        } else {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{}", total_size))],
            )
                .into_response();
        }
    }

    state.push_log(format!("Скачан на телефон: {}", filename));

    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::ACCEPT_RANGES, "bytes".to_string()),
            (header::CONTENT_LENGTH, total_size.to_string()),
        ],
        Body::from_stream(ReaderStream::new(file)),
    )
        .into_response()
}

async fn upload_handler(
    Path(token): Path<String>,
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> Response {
    if token != state.token {
        return (StatusCode::FORBIDDEN, "Доступ запрещен").into_response();
    }

    let _ = tokio::fs::create_dir_all(&state.save_dir).await;
    let mut count = 0usize;

    while let Ok(Some(mut field)) = multipart.next_field().await {
        let raw_name = field
            .file_name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "file.bin".to_string());

        let safe_name: String = raw_name
            .chars()
            .map(|c| {
                if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                    '_'
                } else {
                    c
                }
            })
            .collect();

        let dest = state.save_dir.join(&safe_name);
        if let Ok(mut file) = File::create(&dest).await {
            while let Ok(Some(chunk)) = field.chunk().await {
                if file.write_all(&chunk).await.is_err() {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "Ошибка записи").into_response();
                }
            }
            count += 1;
            state.push_log(format!("Получено с телефона: {}", safe_name));
        }
    }

    (StatusCode::OK, format!("Сохранено в Загрузки\\QRDrop: {} шт.", count)).into_response()
}

async fn clip_handler(
    Path(token): Path<String>,
    State(state): State<Arc<AppState>>,
    body: String,
) -> Response {
    if token != state.token {
        return (StatusCode::FORBIDDEN, "Доступ запрещен").into_response();
    }
    *state.clipboard_text.lock().unwrap() = body.clone();
    if let Ok(mut cb) = Clipboard::new() {
        let _ = cb.set_text(body);
    }
    state.push_log("Текст скопирован в буфер ПК");
    StatusCode::OK.into_response()
}

fn find_hotspot_ip() -> String {
    if let Ok(ifaces) = local_ip_address::list_afinet_netifas() {
        for (_name, ip) in &ifaces {
            if let std::net::IpAddr::V4(v4) = ip {
                let octets = v4.octets();
                if octets[0] == 192 && octets[1] == 168 && octets[2] == 137 {
                    return v4.to_string();
                }
            }
        }
    }
    "192.168.137.1".to_string()
}

fn get_tethering_manager() -> windows::core::Result<NetworkOperatorTetheringManager> {
    if let Ok(profile) = NetworkInformation::GetInternetConnectionProfile() {
        return NetworkOperatorTetheringManager::CreateFromConnectionProfile(&profile);
    }
    let profiles = NetworkInformation::GetConnectionProfiles()?;
    if profiles.Size()? > 0 {
        let profile = profiles.GetAt(0)?;
        return NetworkOperatorTetheringManager::CreateFromConnectionProfile(&profile);
    }
    Err(windows::core::Error::from_hresult(windows::core::HRESULT(-2147467259)))
}

fn start_hotspot_worker(state: Arc<AppState>) {
    {
        let mut hs = state.hotspot.lock().unwrap();
        if hs.starting || hs.active {
            return;
        }
        hs.starting = true;
        hs.status = "Запуск точки доступа Windows...".to_string();
    }

    std::thread::spawn(move || {
        let result = (|| -> windows::core::Result<(String, String, bool)> {
            let mgr = get_tethering_manager()?;
            let cfg = mgr.GetCurrentAccessPointConfiguration()?;
            let ssid = cfg.Ssid()?.to_string();
            let pass = cfg.Passphrase()?.to_string();

            let already_on = mgr.TetheringOperationalState()? == TetheringOperationalState::On;
            if !already_on {
                mgr.StartTetheringAsync()?.get()?;
            }
            Ok((ssid, pass, !already_on))
        })();

        match result {
            Ok((ssid, pass, started_by_us)) => {
                std::thread::sleep(std::time::Duration::from_millis(600));
                let ip = find_hotspot_ip();
                let mut hs = state.hotspot.lock().unwrap();
                hs.starting = false;
                hs.active = true;
                hs.started_by_us = started_by_us;
                hs.ssid = ssid;
                hs.passphrase = pass;
                hs.ip = ip;
                hs.status = "Прямой Wi-Fi ПК активен".to_string();
                state.push_log("Точка доступа ПК включена");
            }
            Err(_) => {
                let mut hs = state.hotspot.lock().unwrap();
                hs.starting = false;
                hs.active = false;
                hs.status = "Не удалось включить хот-спот (нет Wi-Fi адаптера или активной сети)".to_string();
                state.push_log("Ошибка запуска точки доступа");
            }
        }
    });
}

fn stop_hotspot_if_needed(state: &Arc<AppState>) {
    let should_stop = {
        let mut hs = state.hotspot.lock().unwrap();
        let flag = hs.active && hs.started_by_us;
        hs.active = false;
        hs.started_by_us = false;
        flag
    };
    if should_stop {
        std::thread::spawn(|| {
            if let Ok(mgr) = get_tethering_manager() {
                if let Ok(op) = mgr.StopTetheringAsync() {
                    let _ = op.get();
                }
            }
        });
    }
}

fn extract_trycloudflare_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let rest = &line[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '|')
        .unwrap_or(rest.len());
    let candidate = &rest[..end];
    if candidate.contains(".trycloudflare.com") {
        Some(candidate.trim_end_matches('/').to_string())
    } else {
        None
    }
}

fn start_tunnel_worker(state: Arc<AppState>) {
    {
        let mut tn = state.tunnel.lock().unwrap();
        if tn.running {
            return;
        }
        tn.running = true;
        tn.public_url = None;
        tn.status = "Подготовка защищенного туннеля...".to_string();
    }

    let port = state.port;
    let token = state.token.clone();

    std::thread::spawn(move || {
        let base_dir = env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("QRDrop");
        let _ = fs::create_dir_all(&base_dir);
        let bin_path = base_dir.join("cloudflared.exe");
        let part_path = base_dir.join("cloudflared.exe.part");

        let need_download = fs::metadata(&bin_path)
            .map(|m| m.len() < 10_000_000)
            .unwrap_or(true);

        if need_download {
            state.tunnel.lock().unwrap().status =
                "Скачивание модуля туннеля (один раз, ~35 МБ)...".to_string();
            state.push_log("Загрузка cloudflared...");

            let dl_url = "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-amd64.exe";
            let dl_ok = (|| -> Result<(), Box<dyn std::error::Error>> {
                let mut resp = reqwest::blocking::get(dl_url)?;
                if !resp.status().is_success() {
                    return Err("HTTP error".into());
                }
                let mut out = fs::File::create(&part_path)?;
                let mut buf = [0u8; 65536];
                let mut total: u64 = 0;
                let mut last_report: u64 = 0;

                loop {
                    if !state.tunnel.lock().unwrap().running {
                        return Err("Cancelled".into());
                    }
                    let n = resp.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    out.write_all(&buf[..n])?;
                    total += n as u64;
                    if total - last_report >= 512 * 1024 {
                        last_report = total;
                        let mb = total as f64 / (1024.0 * 1024.0);
                        state.tunnel.lock().unwrap().status =
                            format!("Скачивание модуля туннеля: {:.1} МБ...", mb);
                    }
                }
                out.flush()?;
                drop(out);
                let _ = fs::remove_file(&bin_path);
                fs::rename(&part_path, &bin_path)?;
                Ok(())
            })();

            if dl_ok.is_err() {
                let _ = fs::remove_file(&part_path);
                let mut tn = state.tunnel.lock().unwrap();
                tn.running = false;
                tn.status = "Ошибка загрузки модуля туннеля (проверьте интернет)".to_string();
                state.push_log("Не удалось скачать cloudflared");
                return;
            }
        }

        if !state.tunnel.lock().unwrap().running {
            return;
        }

        state.tunnel.lock().unwrap().status = "Подключение к Cloudflare...".to_string();

        let child_res = Command::new(&bin_path)
            .args([
                "tunnel",
                "--url",
                &format!("http://127.0.0.1:{}", port),
                "--no-autoupdate",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();

        let mut child = match child_res {
            Ok(c) => c,
            Err(_) => {
                let mut tn = state.tunnel.lock().unwrap();
                tn.running = false;
                tn.status = "Не удалось запустить процесс туннеля".to_string();
                return;
            }
        };

        if let Some(stderr) = child.stderr.take() {
            let st = Arc::clone(&state);
            let tk = token.clone();
            std::thread::spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    if let Some(base_url) = extract_trycloudflare_url(&line) {
                        let full = format!("{}/s/{}/", base_url, tk);
                        let mut tn = st.tunnel.lock().unwrap();
                        tn.public_url = Some(full);
                        tn.status = "Туннель активен (доступ по секретному токену)".to_string();
                        st.push_log("Публичная ссылка 4G/5G готова");
                    }
                }
            });
        }

        if let Some(stdout) = child.stdout.take() {
            let st = Arc::clone(&state);
            let tk = token.clone();
            std::thread::spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    if let Some(base_url) = extract_trycloudflare_url(&line) {
                        let full = format!("{}/s/{}/", base_url, tk);
                        let mut tn = st.tunnel.lock().unwrap();
                        tn.public_url = Some(full);
                        tn.status = "Туннель активен (доступ по секретному токену)".to_string();
                        st.push_log("Публичная ссылка 4G/5G готова");
                    }
                }
            });
        }

        state.tunnel.lock().unwrap().child = Some(child);
    });
}

fn stop_tunnel(state: &Arc<AppState>) {
    let mut tn = state.tunnel.lock().unwrap();
    tn.running = false;
    tn.public_url = None;
    if let Some(mut child) = tn.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn make_qr_texture(ctx: &egui::Context, name: &str, payload: &str) -> egui::TextureHandle {
    let code = QrCode::new(payload.as_bytes()).unwrap();
    let w = code.width();
    let pixels: Vec<egui::Color32> = code
        .to_colors()
        .into_iter()
        .map(|c| match c {
            Color::Dark => egui::Color32::BLACK,
            Color::Light => egui::Color32::WHITE,
        })
        .collect();
    let image = egui::ColorImage {
        size: [w, w],
        pixels,
    };
    ctx.load_texture(name, image, egui::TextureOptions::NEAREST)
}

struct CachedQr {
    payload: String,
    texture: egui::TextureHandle,
}

struct QrDropApp {
    state: Arc<AppState>,
    mode: NetMode,
    local_url: String,
    qr_primary: Option<CachedQr>,
    qr_secondary: Option<CachedQr>,
}

impl QrDropApp {
    fn get_or_build_primary(
        &mut self,
        ctx: &egui::Context,
        payload: &str,
    ) -> egui::TextureHandle {
        if let Some(cached) = &self.qr_primary {
            if cached.payload == payload {
                return cached.texture.clone();
            }
        }
        let texture = make_qr_texture(ctx, "qr_primary", payload);
        self.qr_primary = Some(CachedQr {
            payload: payload.to_string(),
            texture: texture.clone(),
        });
        texture
    }

    fn get_or_build_secondary(
        &mut self,
        ctx: &egui::Context,
        payload: &str,
    ) -> egui::TextureHandle {
        if let Some(cached) = &self.qr_secondary {
            if cached.payload == payload {
                return cached.texture.clone();
            }
        }
        let texture = make_qr_texture(ctx, "qr_secondary", payload);
        self.qr_secondary = Some(CachedQr {
            payload: payload.to_string(),
            texture: texture.clone(),
        });
        texture
    }

    fn switch_mode(&mut self, new_mode: NetMode) {
        if self.mode == new_mode {
            return;
        }
        if self.mode == NetMode::Hotspot {
            stop_hotspot_if_needed(&self.state);
        }
        if self.mode == NetMode::Internet {
            stop_tunnel(&self.state);
        }
        self.mode = new_mode;
        match new_mode {
            NetMode::LocalWifi => {}
            NetMode::Hotspot => start_hotspot_worker(Arc::clone(&self.state)),
            NetMode::Internet => start_tunnel_worker(Arc::clone(&self.state)),
        }
    }
}

impl Drop for QrDropApp {
    fn drop(&mut self) {
        stop_tunnel(&self.state);
        stop_hotspot_if_needed(&self.state);
    }
}

impl eframe::App for QrDropApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.input(|i| {
            if let Some(dropped) = i.raw.dropped_files.first() {
                if let Some(path) = &dropped.path {
                    if path.is_file() {
                        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                            self.state.push_log(format!("Готов к отправке: {}", name));
                        }
                        *self.state.shared_file.lock().unwrap() = Some(path.clone());
                    }
                }
            }
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(6.0);
                ui.heading("QRDrop");
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    if ui
                        .selectable_label(self.mode == NetMode::LocalWifi, "  Локальный Wi-Fi  ")
                        .clicked()
                    {
                        self.switch_mode(NetMode::LocalWifi);
                    }
                    if ui
                        .selectable_label(
                            self.mode == NetMode::Hotspot,
                            "  Прямой Wi-Fi (Хот-спот ПК)  ",
                        )
                        .clicked()
                    {
                        self.switch_mode(NetMode::Hotspot);
                    }
                    if ui
                        .selectable_label(
                            self.mode == NetMode::Internet,
                            "  Через интернет (4G/5G)  ",
                        )
                        .clicked()
                    {
                        self.switch_mode(NetMode::Internet);
                    }
                });

                ui.add_space(10.0);

                match self.mode {
                    NetMode::LocalWifi => {
                        ui.label("ПК и телефон должны быть в одной сети Wi-Fi");
                        ui.add_space(8.0);
                        let url = self.local_url.clone();
                        let tex = self.get_or_build_primary(ctx, &url);
                        egui::Frame::none()
                            .fill(egui::Color32::WHITE)
                            .inner_margin(10.0)
                            .rounding(10.0)
                            .show(ui, |ui| {
                                ui.image((tex.id(), egui::vec2(200.0, 200.0)));
                            });
                        ui.add_space(6.0);
                        ui.monospace(&url);
                        if ui.button("Копировать ссылку").clicked() {
                            if let Ok(mut cb) = Clipboard::new() {
                                let _ = cb.set_text(url);
                                self.state.push_log("Ссылка скопирована в буфер");
                            }
                        }
                    }

                    NetMode::Hotspot => {
                        let (active, starting, ssid, pass, ip, status) = {
                            let hs = self.state.hotspot.lock().unwrap();
                            (
                                hs.active,
                                hs.starting,
                                hs.ssid.clone(),
                                hs.passphrase.clone(),
                                hs.ip.clone(),
                                hs.status.clone(),
                            )
                        };

                        ui.label(&status);
                        ui.add_space(8.0);

                        if active {
                            let wifi_payload = if pass.is_empty() {
                                format!("WIFI:T:nopass;S:{};;", escape_wifi_qr(&ssid))
                            } else {
                                format!(
                                    "WIFI:T:WPA;S:{};P:{};;",
                                    escape_wifi_qr(&ssid),
                                    escape_wifi_qr(&pass)
                                )
                            };
                            let drop_url =
                                format!("http://{}:{}/s/{}/", ip, self.state.port, self.state.token);

                            let tex_wifi = self.get_or_build_primary(ctx, &wifi_payload);
                            let tex_drop = self.get_or_build_secondary(ctx, &drop_url);

                            ui.columns(2, |cols| {
                                cols[0].vertical_centered(|ui| {
                                    ui.strong("Шаг 1: Подключить Wi-Fi");
                                    ui.add_space(4.0);
                                    egui::Frame::none()
                                        .fill(egui::Color32::WHITE)
                                        .inner_margin(8.0)
                                        .rounding(8.0)
                                        .show(ui, |ui| {
                                            ui.image((tex_wifi.id(), egui::vec2(165.0, 165.0)));
                                        });
                                    ui.add_space(4.0);
                                    ui.small(format!("Сеть: {}", ssid));
                                    ui.small(format!("Пароль: {}", pass));
                                });

                                cols[1].vertical_centered(|ui| {
                                    ui.strong("Шаг 2: Открыть QRDrop");
                                    ui.add_space(4.0);
                                    egui::Frame::none()
                                        .fill(egui::Color32::WHITE)
                                        .inner_margin(8.0)
                                        .rounding(8.0)
                                        .show(ui, |ui| {
                                            ui.image((tex_drop.id(), egui::vec2(165.0, 165.0)));
                                        });
                                    ui.add_space(4.0);
                                    ui.small(format!("{}:{}", ip, self.state.port));
                                    ui.small("Максимальная скорость");
                                });
                            });
                        } else if !starting {
                            if ui.button("Повторить запуск хот-спота").clicked() {
                                start_hotspot_worker(Arc::clone(&self.state));
                            }
                        }
                    }

                    NetMode::Internet => {
                        let (running, public_url, status) = {
                            let tn = self.state.tunnel.lock().unwrap();
                            (tn.running, tn.public_url.clone(), tn.status.clone())
                        };

                        ui.label(&status);
                        ui.add_space(8.0);

                        if let Some(url) = public_url {
                            let tex = self.get_or_build_primary(ctx, &url);
                            egui::Frame::none()
                                .fill(egui::Color32::WHITE)
                                .inner_margin(10.0)
                                .rounding(10.0)
                                .show(ui, |ui| {
                                    ui.image((tex.id(), egui::vec2(200.0, 200.0)));
                                });
                            ui.add_space(6.0);
                            ui.monospace(&url);
                            if ui.button("Копировать ссылку").clicked() {
                                if let Ok(mut cb) = Clipboard::new() {
                                    let _ = cb.set_text(url);
                                    self.state.push_log("Публичная ссылка скопирована");
                                }
                            }
                        } else if !running {
                            if ui.button("Повторить запуск туннеля").clicked() {
                                start_tunnel_worker(Arc::clone(&self.state));
                            }
                        }
                    }
                }

                ui.add_space(12.0);

                let current_file = self
                    .state
                    .shared_file
                    .lock()
                    .unwrap()
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "Перетащи файл сюда или нажми кнопку".to_string());

                ui.group(|ui| {
                    ui.set_width(450.0);
                    ui.label(format!("Файл для телефона: {}", current_file));
                    ui.add_space(6.0);
                    if ui.button("Выбрать файл на ПК...").clicked() {
                        if let Some(path) = rfd::FileDialog::new().pick_file() {
                            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                                self.state.push_log(format!("Готов к отправке: {}", name));
                            }
                            *self.state.shared_file.lock().unwrap() = Some(path);
                        }
                    }
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(30.0);
                    if ui.button("Отправить буфер ПК на телефон").clicked() {
                        if let Ok(mut cb) = Clipboard::new() {
                            if let Ok(text) = cb.get_text() {
                                *self.state.clipboard_text.lock().unwrap() = text;
                                self.state.push_log("Буфер ПК доступен телефону");
                            }
                        }
                    }
                    if ui.button("Открыть папку принятых файлов").clicked() {
                        let _ = fs::create_dir_all(&self.state.save_dir);
                        let _ = Command::new("explorer")
                            .arg(&self.state.save_dir)
                            .spawn();
                    }
                });
            });

            ui.add_space(10.0);
            ui.separator();
            ui.label("События:");
            for line in self.state.logs.lock().unwrap().iter() {
                ui.label(format!("- {}", line));
            }
        });

        ctx.request_repaint_after(std::time::Duration::from_millis(400));
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let initial_file = env::args().nth(1).map(PathBuf::from).filter(|p| p.is_file());
    let save_dir = env::var("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("Downloads")
        .join("QRDrop");

    let ip = local_ip()?;
    let std_listener = std::net::TcpListener::bind("0.0.0.0:0")?;
    std_listener.set_nonblocking(true)?;
    let port = std_listener.local_addr()?.port();
    let token = generate_token();
    let local_url = format!("http://{}:{}/s/{}/", ip, port, token);

    let state = Arc::new(AppState {
        token,
        port,
        shared_file: Mutex::new(initial_file),
        clipboard_text: Mutex::new(String::new()),
        logs: Mutex::new(vec!["Сервер запущен и ждёт телефон".to_string()]),
        save_dir,
        hotspot: Mutex::new(HotspotInfo::default()),
        tunnel: Mutex::new(TunnelInfo::default()),
    });

    let server_state = Arc::clone(&state);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let listener = TcpListener::from_std(std_listener).unwrap();
            let app = Router::new()
                .route("/s/:token", get(index_handler))
                .route("/s/:token/", get(index_handler))
                .route("/s/:token/api/status", get(status_handler))
                .route("/s/:token/download", get(download_handler))
                .route("/s/:token/upload", post(upload_handler))
                .route("/s/:token/api/clip", post(clip_handler))
                .layer(DefaultBodyLimit::disable())
                .with_state(server_state);
            let _ = axum::serve(listener, app).await;
        });
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([520.0, 640.0])
            .with_resizable(false),
        ..Default::default()
    };

    eframe::run_native(
        "QRDrop",
        options,
        Box::new(move |cc| {
            if let Ok(font_data) = fs::read("C:\\Windows\\Fonts\\segoeui.ttf") {
                let mut fonts = egui::FontDefinitions::default();
                fonts
                    .font_data
                    .insert("segoe".to_owned(), egui::FontData::from_owned(font_data));
                fonts
                    .families
                    .entry(egui::FontFamily::Proportional)
                    .or_default()
                    .insert(0, "segoe".to_owned());
                cc.egui_ctx.set_fonts(fonts);
            }
            Ok(Box::new(QrDropApp {
                state,
                mode: NetMode::LocalWifi,
                local_url,
                qr_primary: None,
                qr_secondary: None,
            }))
        }),
    )?;

    Ok(())
}