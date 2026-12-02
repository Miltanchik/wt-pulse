//! Isolated GitHub Releases Auto-Updater Module (modeled after DynamicIsland `UpdateManager`).
//!
//! Architecture & safety guarantees:
//! - Zero external crates added: uses native Windows WinHTTP (TLS 1.2/1.3 + system proxy + redirects)
//!   and a built-in FIPS 180-4 SHA-256 verifier.
//! - Zero FPS impact: automatic check runs strictly ONCE asynchronously after startup (no periodic
//!   polling during gameplay); UI repaints on state updates only when Settings are open.
//! - Data safety: launches `WT-Pulse-Setup.exe`, whose NSIS script uses `SetOverwrite off` for
//!   `%APPDATA%\WTPulse\data\*` & `sounds\*` and never touches `config.json` or `session.json`.

use serde::Deserialize;
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_INTERNET_SCHEME, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_QUERY_CONTENT_LENGTH,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

// ============================================================================
// Single Source of Truth for Repository & Version Configuration
// ============================================================================
pub const APP_REPO_OWNER: &str = "Miltanchik";
pub const APP_REPO_NAME: &str = "wt-pulse";
pub const APP_REPO_SLUG: &str = "Miltanchik/wt-pulse";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Custom Win32 messages posted to the overlay window when updater state changes or restart is needed.
pub const WM_APP_UPDATER_CHANGED: u32 = 0x8010;
pub const WM_APP_UPDATER_RESTART: u32 = 0x8011;

const STARTUP_CHECK_DELAY_MS: u64 = 2500;
const CHECK_CONNECT_TIMEOUT_MS: i32 = 5000;
const CHECK_RECEIVE_TIMEOUT_MS: i32 = 8000;
const DOWNLOAD_CONNECT_TIMEOUT_MS: i32 = 10_000;
const DOWNLOAD_RECEIVE_TIMEOUT_MS: i32 = 30_000;
const MIN_INSTALLER_SIZE_BYTES: u64 = 200 * 1024;
const PROGRESS_NOTIFY_INTERVAL_MS: u64 = 80;
const MAX_API_RESPONSE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateCheckState {
    Idle,
    Checking,
    UpToDate,
    Available,
    NoReleases,
    Error,
    Downloading,
    Installing,
}

#[derive(Debug, Clone)]
pub struct UpdateSnapshot {
    pub state: UpdateCheckState,
    pub current_version: String,
    pub latest_version: String,
    pub release_notes: String,
    pub download_url: String,
    pub expected_sha256: String,
    pub release_page_url: String,
    pub status_text: String,
    pub error_text: String,
    pub download_progress: f32,
    pub has_update: bool,
}

impl Default for UpdateSnapshot {
    fn default() -> Self {
        Self {
            state: UpdateCheckState::Idle,
            current_version: CURRENT_VERSION.to_string(),
            latest_version: CURRENT_VERSION.to_string(),
            release_notes: String::new(),
            download_url: String::new(),
            expected_sha256: String::new(),
            release_page_url: format!("https://github.com/{}/releases/latest", APP_REPO_SLUG),
            status_text: format!("v{} (актуальная)", CURRENT_VERSION),
            error_text: String::new(),
            download_progress: 0.0,
            has_update: false,
        }
    }
}

pub struct UpdateManager {
    hwnd_raw: isize,
    state: Arc<Mutex<UpdateSnapshot>>,
    checking: Arc<AtomicBool>,
    downloading: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    startup_triggered: AtomicBool,
}

impl UpdateManager {
    pub fn new(hwnd_raw: isize) -> Self {
        Self {
            hwnd_raw,
            state: Arc::new(Mutex::new(UpdateSnapshot::default())),
            checking: Arc::new(AtomicBool::new(false)),
            downloading: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
            startup_triggered: AtomicBool::new(false),
        }
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }

    pub fn snapshot(&self) -> UpdateSnapshot {
        self.state
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Runs strictly ONCE asynchronously after startup (no periodic polling during gameplay).
    pub fn trigger_one_time_startup_check(&self) {
        if self.startup_triggered.swap(true, Ordering::SeqCst) {
            return;
        }
        let state = Arc::clone(&self.state);
        let checking = Arc::clone(&self.checking);
        let downloading = Arc::clone(&self.downloading);
        let shutdown = Arc::clone(&self.shutdown);
        let hwnd_raw = self.hwnd_raw;

        thread::spawn(move || {
            thread::sleep(Duration::from_millis(STARTUP_CHECK_DELAY_MS));
            if shutdown.load(Ordering::SeqCst) || downloading.load(Ordering::SeqCst) {
                return;
            }
            if checking
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            run_check_core(&state, hwnd_raw, &shutdown, false);
            checking.store(false, Ordering::SeqCst);
            notify_ui(hwnd_raw, &shutdown, WM_APP_UPDATER_CHANGED);
        });
    }

    /// Manual check triggered by the user clicking «Проверить обновления».
    pub fn check_for_updates_async(&self) {
        if self.shutdown.load(Ordering::SeqCst) || self.downloading.load(Ordering::SeqCst) {
            return;
        }
        if self
            .checking
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }

        if let Ok(mut g) = self.state.lock() {
            g.state = UpdateCheckState::Checking;
            g.status_text = "Проверка...".to_string();
            g.error_text.clear();
        }
        notify_ui(self.hwnd_raw, &self.shutdown, WM_APP_UPDATER_CHANGED);

        let state = Arc::clone(&self.state);
        let checking = Arc::clone(&self.checking);
        let shutdown = Arc::clone(&self.shutdown);
        let hwnd_raw = self.hwnd_raw;

        thread::spawn(move || {
            run_check_core(&state, hwnd_raw, &shutdown, true);
            checking.store(false, Ordering::SeqCst);
            notify_ui(hwnd_raw, &shutdown, WM_APP_UPDATER_CHANGED);
        });
    }

    /// Downloads the installer with progress updates, validates PE + SHA-256, launches it, and requests clean exit.
    pub fn start_download_and_apply_async(&self) {
        if self.shutdown.load(Ordering::SeqCst) {
            return;
        }
        if self
            .downloading
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }

        let (download_url, expected_sha, version_label) = match self.state.lock() {
            Ok(mut g) => {
                if g.download_url.is_empty() {
                    self.downloading.store(false, Ordering::SeqCst);
                    g.state = UpdateCheckState::Error;
                    g.error_text = "Ссылка на установщик не найдена в релизе.".to_string();
                    g.status_text = g.error_text.clone();
                    notify_ui(self.hwnd_raw, &self.shutdown, WM_APP_UPDATER_CHANGED);
                    return;
                }
                g.state = UpdateCheckState::Downloading;
                g.download_progress = 0.02;
                g.status_text = format!("Загрузка v{}...", g.latest_version);
                g.error_text.clear();
                (
                    g.download_url.clone(),
                    g.expected_sha256.clone(),
                    g.latest_version.clone(),
                )
            }
            Err(_) => {
                self.downloading.store(false, Ordering::SeqCst);
                return;
            }
        };
        notify_ui(self.hwnd_raw, &self.shutdown, WM_APP_UPDATER_CHANGED);

        let state = Arc::clone(&self.state);
        let downloading = Arc::clone(&self.downloading);
        let shutdown = Arc::clone(&self.shutdown);
        let hwnd_raw = self.hwnd_raw;

        thread::spawn(move || {
            let res = download_and_install_core(
                &state,
                hwnd_raw,
                &shutdown,
                &download_url,
                &expected_sha,
                &version_label,
            );
            if let Err(err_msg) = res {
                if let Ok(mut g) = state.lock() {
                    g.state = UpdateCheckState::Error;
                    g.error_text = err_msg.clone();
                    g.status_text = err_msg;
                }
                downloading.store(false, Ordering::SeqCst);
                notify_ui(hwnd_raw, &shutdown, WM_APP_UPDATER_CHANGED);
            }
            // On success, WM_APP_UPDATER_RESTART is posted and the process exits cleanly.
        });
    }
}

fn notify_ui(hwnd_raw: isize, shutdown: &AtomicBool, msg: u32) {
    if hwnd_raw != 0 && !shutdown.load(Ordering::SeqCst) {
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let _ = PostMessageW(hwnd, msg, WPARAM(0), LPARAM(0));
        }
    }
}

// ============================================================================
// GitHub Releases API Schema & Parsing
// ============================================================================
#[derive(Debug, Deserialize)]
struct GithubReleaseDto {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAssetDto>,
}

#[derive(Debug, Deserialize)]
struct GithubAssetDto {
    #[serde(default)]
    name: String,
    #[serde(default)]
    browser_download_url: String,
}

fn run_check_core(
    state: &Arc<Mutex<UpdateSnapshot>>,
    hwnd_raw: isize,
    shutdown: &AtomicBool,
    is_manual: bool,
) {
    if shutdown.load(Ordering::SeqCst) {
        return;
    }
    let api_url = format!(
        "https://api.github.com/repos/{}/{}/releases/latest",
        APP_REPO_OWNER, APP_REPO_NAME
    );

    let resp = match winhttp_get_bytes(
        &api_url,
        "application/vnd.github+json",
        CHECK_CONNECT_TIMEOUT_MS,
        CHECK_RECEIVE_TIMEOUT_MS,
        MAX_API_RESPONSE_BYTES,
    ) {
        Ok(r) => r,
        Err(e) => {
            // Silent startup errors stay unobtrusive (leave state Idle unless user manually checked)
            if is_manual {
                set_error(state, e.to_user_message());
            }
            return;
        }
    };

    match resp.status_code {
        200 => {}
        404 => {
            if let Ok(mut g) = state.lock() {
                g.has_update = false;
                g.state = UpdateCheckState::NoReleases;
                g.status_text = "Релизы пока не опубликованы".to_string();
                g.error_text = format!("В репозитории {} ещё нет релизов.", APP_REPO_SLUG);
            }
            return;
        }
        403 | 429 => {
            if is_manual {
                set_error(
                    state,
                    "Достигнут лимит GitHub API. Повторите попытку через пару минут.".to_string(),
                );
            }
            return;
        }
        code => {
            if is_manual {
                set_error(state, format!("GitHub вернул ошибку HTTP {}.", code));
            }
            return;
        }
    }

    let release: GithubReleaseDto = match serde_json::from_slice(&resp.body) {
        Ok(r) => r,
        Err(_) => {
            if is_manual {
                set_error(state, "Некорректный ответ GitHub Releases API.".to_string());
            }
            return;
        }
    };

    if release.draft || release.prerelease {
        if let Ok(mut g) = state.lock() {
            g.has_update = false;
            g.state = UpdateCheckState::UpToDate;
            g.status_text = format!("Установлена последняя версия (v{})", CURRENT_VERSION);
        }
        return;
    }

    let raw_tag = if !release.tag_name.trim().is_empty() {
        release.tag_name.trim()
    } else {
        release.name.trim()
    };

    let Some(_latest_ver) = parse_semver(raw_tag) else {
        if is_manual {
            set_error(
                state,
                format!("Не удалось распознать версию релиза: {}", raw_tag),
            );
        }
        return;
    };

    let clean_tag = raw_tag.trim_start_matches(['v', 'V']).to_string();

    if !is_newer_version(raw_tag, CURRENT_VERSION) {
        if let Ok(mut g) = state.lock() {
            g.has_update = false;
            g.latest_version = clean_tag;
            g.state = UpdateCheckState::UpToDate;
            g.status_text = format!("Установлена последняя версия (v{})", CURRENT_VERSION);
            g.error_text.clear();
        }
        return;
    }

    let (setup_asset_name, download_url) = pick_installer_asset(&release.assets)
        .unwrap_or_else(|| (String::new(), String::new()));

    // If a release tag exists before CI finishes uploading the `.exe` installer, do not show a broken Update button
    if download_url.is_empty() {
        if is_manual {
            set_error(
                state,
                format!("Релиз v{} ещё собирается на GitHub. Повторите через минуту.", clean_tag),
            );
        }
        return;
    }

    // Fetch SHA256SUMS.txt if attached to the release — if attached, do NOT silently skip verification on error!
    let mut expected_sha256 = String::new();
    if let Some(sums_url) = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .map(|a| a.browser_download_url.as_str())
    {
        let fetched = winhttp_get_bytes(
            sums_url,
            "text/plain, */*",
            CHECK_CONNECT_TIMEOUT_MS,
            CHECK_RECEIVE_TIMEOUT_MS,
            64 * 1024,
        )
        .ok()
        .filter(|r| r.status_code == 200)
        .and_then(|r| String::from_utf8(r.body).ok())
        .and_then(|txt| extract_sha256_for_file(&txt, &setup_asset_name));

        match fetched {
            Some(hash) => expected_sha256 = hash,
            None => {
                if is_manual {
                    set_error(
                        state,
                        "Не удалось проверить SHA256SUMS.txt релиза. Повторите проверку.".to_string(),
                    );
                }
                return;
            }
        }
    }

    let notes = clean_release_notes(&release.body);
    let page_url = if release.html_url.trim().is_empty() {
        format!("https://github.com/{}/releases/latest", APP_REPO_SLUG)
    } else {
        release.html_url.trim().to_string()
    };

    if let Ok(mut g) = state.lock() {
        g.has_update = true;
        g.latest_version = clean_tag.clone();
        g.release_notes = notes;
        g.download_url = download_url;
        g.expected_sha256 = expected_sha256;
        g.release_page_url = page_url;
        g.state = UpdateCheckState::Available;
        g.status_text = format!("Доступна v{}", clean_tag);
        g.error_text.clear();
    }
    notify_ui(hwnd_raw, shutdown, WM_APP_UPDATER_CHANGED);
}

fn set_error(state: &Arc<Mutex<UpdateSnapshot>>, message: String) {
    if let Ok(mut g) = state.lock() {
        g.state = UpdateCheckState::Error;
        g.error_text = message.clone();
        g.status_text = message;
    }
}

fn pick_installer_asset(assets: &[GithubAssetDto]) -> Option<(String, String)> {
    let mut best: Option<(u8, String, String)> = None;
    for asset in assets {
        if asset.browser_download_url.is_empty() {
            continue;
        }
        let low = asset.name.to_ascii_lowercase();
        if !low.ends_with(".exe") {
            continue;
        }
        let priority = if low == "wt-pulse-setup.exe" {
            3
        } else if low.contains("setup") || low.contains("installer") {
            2
        } else {
            1
        };
        if best.as_ref().map(|b| priority > b.0).unwrap_or(true) {
            best = Some((priority, asset.name.clone(), asset.browser_download_url.clone()));
        }
    }
    best.map(|(_, name, url)| (name, url))
}

fn download_and_install_core(
    state: &Arc<Mutex<UpdateSnapshot>>,
    hwnd_raw: isize,
    shutdown: &AtomicBool,
    url: &str,
    expected_sha256: &str,
    version_label: &str,
) -> Result<(), String> {
    let upd_dir = std::env::temp_dir().join("WTPulse").join("Update");
    fs::create_dir_all(&upd_dir)
        .map_err(|e| format!("Не удалось создать папку обновлений: {}", e))?;

    let safe_ver: String = version_label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
        .collect();
    let final_file = upd_dir.join(format!("WT-Pulse-Setup-v{}.exe", safe_ver));
    let part_file = upd_dir.join(format!("WT-Pulse-Setup-v{}.exe.part", safe_ver));
    let _ = fs::remove_file(&part_file);

    let mut file = File::create(&part_file)
        .map_err(|e| format!("Ошибка записи временного файла: {}", e))?;

    let mut hasher = Sha256::new();
    let mut last_notify = Instant::now();
    let mut total_written: u64 = 0;

    let dl_result = winhttp_download_stream(
        url,
        DOWNLOAD_CONNECT_TIMEOUT_MS,
        DOWNLOAD_RECEIVE_TIMEOUT_MS,
        |chunk, downloaded, content_len| {
            file.write_all(chunk)
                .map_err(|e| format!("Ошибка записи файла обновления: {}", e))?;
            hasher.update(chunk);
            total_written = downloaded;

            if last_notify.elapsed() >= Duration::from_millis(PROGRESS_NOTIFY_INTERVAL_MS) {
                last_notify = Instant::now();
                let prog = if let Some(total) = content_len.filter(|&t| t > 0) {
                    (downloaded as f32 / total as f32).clamp(0.03, 0.97)
                } else {
                    0.50
                };
                if let Ok(mut g) = state.lock() {
                    g.download_progress = prog;
                    g.status_text = format!(
                        "Загрузка v{}... {}%",
                        version_label,
                        (prog * 100.0).round() as u32
                    );
                }
                notify_ui(hwnd_raw, shutdown, WM_APP_UPDATER_CHANGED);
            }
            Ok(())
        },
    );

    if let Err(err) = dl_result {
        drop(file);
        let _ = fs::remove_file(&part_file);
        return Err(err);
    }

    file.flush()
        .map_err(|e| format!("Ошибка сброса буфера файла: {}", e))?;
    drop(file);

    // 1. Validate size >= 200 KB (matches DynamicIsland)
    if total_written < MIN_INSTALLER_SIZE_BYTES {
        let _ = fs::remove_file(&part_file);
        return Err("Загруженный файл повреждён (слишком маленький размер).".to_string());
    }

    // 2. Validate Windows PE 'MZ' signature (matches DynamicIsland)
    if !has_pe_mz_header(&part_file) {
        let _ = fs::remove_file(&part_file);
        return Err("Загруженный файл не является установщиком Windows.".to_string());
    }

    // 3. Validate SHA-256 if available in SHA256SUMS.txt (matches DynamicIsland)
    if !expected_sha256.is_empty() {
        let actual_hex = hasher.finalize_hex();
        if !actual_hex.eq_ignore_ascii_case(expected_sha256) {
            let _ = fs::remove_file(&part_file);
            return Err(
                "Контрольная сумма SHA-256 не совпала — обновление отменено ради безопасности."
                    .to_string(),
            );
        }
    }

    let _ = fs::remove_file(&final_file);
    fs::rename(&part_file, &final_file)
        .map_err(|e| format!("Ошибка сохранения установщика: {}", e))?;

    if let Ok(mut g) = state.lock() {
        g.download_progress = 1.0;
        g.state = UpdateCheckState::Installing;
        g.status_text = format!("Установка v{} и перезапуск...", version_label);
        g.error_text.clear();
    }
    notify_ui(hwnd_raw, shutdown, WM_APP_UPDATER_CHANGED);

    // Spawn 1-click NSIS installer and IMMEDIATELY post WM_APP_UPDATER_RESTART so WT Pulse
    // cleanly removes its tray icon and exits before NSIS replaces the executable.
    Command::new(&final_file)
        .spawn()
        .map_err(|e| format!("Не удалось запустить установщик: {}", e))?;

    notify_ui(hwnd_raw, shutdown, WM_APP_UPDATER_RESTART);
    Ok(())
}

fn has_pe_mz_header(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    std::io::Read::read_exact(&mut f, &mut magic).is_ok() && magic == [b'M', b'Z']
}

// ============================================================================
// Version Comparison, SHA256SUMS Parsing & Release Notes Formatting
// ============================================================================
pub fn parse_semver(raw: &str) -> Option<(u32, u32, u32, u32)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    // Stop before pre-release/build suffixes like "-beta" or "+123"
    let core = trimmed
        .split(['-', '+', ' '])
        .next()
        .unwrap_or(trimmed);
    let mut nums = [0u32; 4];
    let mut count = 0usize;
    for part in core.split('.') {
        if count >= 4 {
            break;
        }
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        nums[count] = part.parse::<u32>().ok()?;
        count += 1;
    }
    if count < 2 {
        return None;
    }
    Some((nums[0], nums[1], nums[2], nums[3]))
}

pub fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(new_v), Some(cur_v)) => new_v > cur_v,
        _ => false,
    }
}

pub fn extract_sha256_for_file(sums_text: &str, file_name: &str) -> Option<String> {
    if sums_text.is_empty() || file_name.is_empty() {
        return None;
    }
    let target_lc = file_name.to_ascii_lowercase();
    for raw_line in sums_text.lines() {
        let line = raw_line.trim().trim_start_matches('\u{FEFF}');
        if line.len() < 66 {
            continue;
        }
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let raw_name = parts.next()?;
        if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        // Match the EXACT filename token (strip leading `*` and any path prefix)
        let clean_name = raw_name
            .trim_start_matches('*')
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(raw_name)
            .to_ascii_lowercase();
        if clean_name == target_lc {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

pub fn clean_release_notes(markdown: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for raw in markdown.replace('\r', "").lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Skip boilerplate GitHub "Full Changelog" link lines
        if trimmed.starts_with("**Full Changelog**") || trimmed.starts_with("Full Changelog:") {
            continue;
        }
        let no_hdr = trimmed.trim_start_matches('#').trim_start();
        let bullet = if let Some(rest) = no_hdr
            .strip_prefix("- ")
            .or_else(|| no_hdr.strip_prefix("* "))
        {
            format!("• {}", rest.trim())
        } else {
            no_hdr.to_string()
        };
        let clean = bullet
            .replace("**", "")
            .replace("__", "")
            .replace('`', "");
        if !clean.is_empty() {
            lines.push(clean);
        }
        if lines.len() >= 4 {
            break;
        }
    }
    if lines.is_empty() {
        "Улучшения стабильности и синхронизации.".to_string()
    } else {
        lines.join("  ")
    }
}

// ============================================================================
// Native WinHTTP Client (HTTPS, TLS 1.2+, Automatic Proxy, Redirects)
// ============================================================================
#[derive(Debug)]
enum HttpError {
    Network(#[allow(dead_code)] String),
    HttpStatus(u32),
    TooLarge,
}

impl HttpError {
    fn to_user_message(&self) -> String {
        match self {
            HttpError::Network(_) => {
                "Нет соединения с GitHub. Проверьте подключение к интернету.".to_string()
            }
            HttpError::HttpStatus(403 | 429) => {
                "Достигнут лимит GitHub API. Повторите попытку позже.".to_string()
            }
            HttpError::HttpStatus(code) => format!("GitHub вернул ошибку HTTP {}.", code),
            HttpError::TooLarge => "Ответ сервера слишком большой.".to_string(),
        }
    }
}

struct HttpBytesResponse {
    status_code: u32,
    body: Vec<u8>,
}

struct ParsedUrl {
    host: String,
    port: u16,
    path_and_query: String,
    is_https: bool,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn crack_url(url: &str) -> Result<ParsedUrl, HttpError> {
    let wide = to_wide_null(url);
    let mut host_buf = vec![0u16; 256];
    let mut path_buf = vec![0u16; 2048];
    let mut extra_buf = vec![0u16; 1024];

    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        lpszExtraInfo: PWSTR(extra_buf.as_mut_ptr()),
        dwExtraInfoLength: extra_buf.len() as u32,
        ..Default::default()
    };

    unsafe {
        if WinHttpCrackUrl(&wide[..wide.len() - 1], 0, &mut comps).is_err() {
            return Err(HttpError::Network("Некорректный URL".to_string()));
        }
    }

    let host = String::from_utf16_lossy(&host_buf[..comps.dwHostNameLength as usize]);
    let path = String::from_utf16_lossy(&path_buf[..comps.dwUrlPathLength as usize]);
    let extra = String::from_utf16_lossy(&extra_buf[..comps.dwExtraInfoLength as usize]);
    let mut path_and_query = format!("{}{}", path, extra);
    if path_and_query.is_empty() {
        path_and_query.push('/');
    }
    let is_https = comps.nScheme == WINHTTP_INTERNET_SCHEME(2); // INTERNET_SCHEME_HTTPS == 2
    let port = if comps.nPort != 0 {
        comps.nPort
    } else if is_https {
        443
    } else {
        80
    };

    Ok(ParsedUrl {
        host,
        port,
        path_and_query,
        is_https,
    })
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn open_winhttp_request(
    url: &str,
    accept_header: &str,
    connect_timeout_ms: i32,
    receive_timeout_ms: i32,
) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle, u32, Option<u64>), HttpError> {
    let parsed = crack_url(url)?;
    let ua = to_wide_null(&format!("WTPulse-Updater/{}", CURRENT_VERSION));
    let host_w = to_wide_null(&parsed.host);
    let path_w = to_wide_null(&parsed.path_and_query);
    let method_w = to_wide_null("GET");
    let headers_w = to_wide_null(&format!("Accept: {}\r\n", accept_header));

    unsafe {
        let mut h_session_raw = WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if h_session_raw.is_null() {
            h_session_raw = WinHttpOpen(
                PCWSTR(ua.as_ptr()),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
        }
        if h_session_raw.is_null() {
            return Err(HttpError::Network(format!(
                "WinHttpOpen error {:?}",
                GetLastError()
            )));
        }
        let h_session = WinHttpHandle(h_session_raw);

        let _ = WinHttpSetTimeouts(
            h_session.0,
            connect_timeout_ms,
            connect_timeout_ms,
            receive_timeout_ms,
            receive_timeout_ms,
        );

        let h_connect_raw =
            WinHttpConnect(h_session.0, PCWSTR(host_w.as_ptr()), parsed.port, 0);
        if h_connect_raw.is_null() {
            return Err(HttpError::Network(format!(
                "WinHttpConnect error {:?}",
                GetLastError()
            )));
        }
        let h_connect = WinHttpHandle(h_connect_raw);

        let flags = if parsed.is_https {
            WINHTTP_FLAG_SECURE
        } else {
            Default::default()
        };
        let h_request_raw = WinHttpOpenRequest(
            h_connect.0,
            PCWSTR(method_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if h_request_raw.is_null() {
            return Err(HttpError::Network(format!(
                "WinHttpOpenRequest error {:?}",
                GetLastError()
            )));
        }
        let h_request = WinHttpHandle(h_request_raw);

        // Follow HTTPS redirects while strictly blocking HTTPS → HTTP downgrade!
        let redirect_policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        let policy_bytes = redirect_policy.to_ne_bytes();
        let _ = WinHttpSetOption(
            Some(h_request.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy_bytes),
        );

        let hdr_slice = &headers_w[..headers_w.len() - 1];
        if WinHttpSendRequest(h_request.0, Some(hdr_slice), None, 0, 0, 0).is_err() {
            return Err(HttpError::Network(format!(
                "WinHttpSendRequest error {:?}",
                GetLastError()
            )));
        }

        if WinHttpReceiveResponse(h_request.0, std::ptr::null_mut()).is_err() {
            return Err(HttpError::Network(format!(
                "WinHttpReceiveResponse error {:?}",
                GetLastError()
            )));
        }

        let mut status_code: u32 = 0;
        let mut status_size: u32 = std::mem::size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            h_request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut status_size,
            std::ptr::null_mut(),
        )
        .is_err()
        {
            return Err(HttpError::Network("Failed to query HTTP status".to_string()));
        }

        let mut content_len_u32: u32 = 0;
        let mut len_size: u32 = std::mem::size_of::<u32>() as u32;
        let content_len = if WinHttpQueryHeaders(
            h_request.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut content_len_u32 as *mut u32 as *mut c_void),
            &mut len_size,
            std::ptr::null_mut(),
        )
        .is_ok()
            && content_len_u32 > 0
        {
            Some(content_len_u32 as u64)
        } else {
            None
        };

        Ok((h_session, h_connect, h_request, status_code, content_len))
    }
}

fn winhttp_get_bytes(
    url: &str,
    accept_header: &str,
    connect_timeout_ms: i32,
    receive_timeout_ms: i32,
    max_bytes: usize,
) -> Result<HttpBytesResponse, HttpError> {
    let (_sess, _conn, req, status_code, _) =
        open_winhttp_request(url, accept_header, connect_timeout_ms, receive_timeout_ms)?;

    let mut body = Vec::with_capacity(8192);
    let mut chunk_buf = [0u8; 8192];

    unsafe {
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(req.0, &mut avail).is_err() {
                return Err(HttpError::Network("WinHttpQueryDataAvailable failed".to_string()));
            }
            if avail == 0 {
                break;
            }
            let to_read = (avail as usize).min(chunk_buf.len()) as u32;
            let mut bytes_read: u32 = 0;
            if WinHttpReadData(
                req.0,
                chunk_buf.as_mut_ptr() as *mut c_void,
                to_read,
                &mut bytes_read,
            )
            .is_err()
            {
                return Err(HttpError::Network("WinHttpReadData failed".to_string()));
            }
            if bytes_read == 0 {
                break;
            }
            if body.len() + (bytes_read as usize) > max_bytes {
                return Err(HttpError::TooLarge);
            }
            body.extend_from_slice(&chunk_buf[..bytes_read as usize]);
        }
    }

    Ok(HttpBytesResponse { status_code, body })
}

fn winhttp_download_stream<F>(
    url: &str,
    connect_timeout_ms: i32,
    receive_timeout_ms: i32,
    mut on_chunk: F,
) -> Result<(), String>
where
    F: FnMut(&[u8], u64, Option<u64>) -> Result<(), String>,
{
    let (_sess, _conn, req, status_code, content_len) = open_winhttp_request(
        url,
        "application/octet-stream",
        connect_timeout_ms,
        receive_timeout_ms,
    )
    .map_err(|e| e.to_user_message())?;

    if status_code != 200 {
        return Err(HttpError::HttpStatus(status_code).to_user_message());
    }

    let mut buf = [0u8; 32 * 1024];
    let mut downloaded: u64 = 0;

    unsafe {
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(req.0, &mut avail).is_err() {
                return Err("Соединение прервано во время загрузки обновления.".to_string());
            }
            if avail == 0 {
                break;
            }
            let to_read = (avail as usize).min(buf.len()) as u32;
            let mut bytes_read: u32 = 0;
            if WinHttpReadData(
                req.0,
                buf.as_mut_ptr() as *mut c_void,
                to_read,
                &mut bytes_read,
            )
            .is_err()
            {
                return Err("Ошибка чтения потока загрузки обновления.".to_string());
            }
            if bytes_read == 0 {
                break;
            }
            downloaded += bytes_read as u64;
            on_chunk(&buf[..bytes_read as usize], downloaded, content_len)?;
        }
    }

    if let Some(expected_len) = content_len {
        if downloaded != expected_len {
            return Err(format!(
                "Загрузка оборвалась ({} из {} байт). Повторите попытку.",
                downloaded, expected_len
            ));
        }
    }

    Ok(())
}

// ============================================================================
// Pure-Rust FIPS 180-4 SHA-256 (zero external crate dependencies)
// ============================================================================
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes += data.len() as u64;
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = data.len().min(need);
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn finalize_hex(mut self) -> String {
        let total_bits = self.total_bytes * 8;
        self.update(&[0x80]);
        while self.buf_len != 56 {
            self.update(&[0x00]);
        }
        self.update(&total_bits.to_be_bytes());
        let mut out = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{:08x}", word);
        }
        out
    }
}

/// Helper kept for future fallback path inspection if needed.
#[allow(dead_code)]
pub fn update_temp_dir() -> PathBuf {
    std::env::temp_dir().join("WTPulse").join("Update")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_comparison_match_dynamic_island_rules() {
        assert_eq!(parse_semver("v1.2.0"), Some((1, 2, 0, 0)));
        assert_eq!(parse_semver("1.1.1"), Some((1, 1, 1, 0)));
        assert_eq!(parse_semver("V3.6.4.1"), Some((3, 6, 4, 1)));
        assert_eq!(parse_semver("v2.0.0-rc1"), Some((2, 0, 0, 0)));
        assert_eq!(parse_semver("invalid"), None);

        assert!(is_newer_version("v1.2.0", "1.1.1"));
        assert!(is_newer_version("1.1.2", "1.1.1"));
        assert!(!is_newer_version("v1.1.1", "1.1.1"));
        assert!(!is_newer_version("v1.1.0", "1.1.1"));
    }

    #[test]
    fn extracts_sha256_and_verifies_known_vectors() {
        let sums = "\u{FEFF}ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  WT-Pulse-Setup.exe\n\
                    aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  wt-pulse.exe\n";
        assert_eq!(
            extract_sha256_for_file(sums, "WT-Pulse-Setup.exe"),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_string())
        );

        let mut hasher = Sha256::new();
        hasher.update(b"abc");
        assert_eq!(
            hasher.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn picks_installer_asset_over_portable_exe_and_cleans_notes() {
        let assets = vec![
            GithubAssetDto {
                name: "SHA256SUMS.txt".into(),
                browser_download_url: "https://example.com/SHA256SUMS.txt".into(),
            },
            GithubAssetDto {
                name: "wt-pulse.exe".into(),
                browser_download_url: "https://example.com/wt-pulse.exe".into(),
            },
            GithubAssetDto {
                name: "WT-Pulse-Setup.exe".into(),
                browser_download_url: "https://example.com/WT-Pulse-Setup.exe".into(),
            },
        ];
        let picked = pick_installer_asset(&assets).unwrap();
        assert_eq!(picked.0, "WT-Pulse-Setup.exe");

        let notes = clean_release_notes("## What's Changed\n- **Auto-updater** added\n**Full Changelog**: https://github.com/a/b");
        assert!(notes.contains("• Auto-updater added"));
        assert!(!notes.contains("Full Changelog"));
    }
}
