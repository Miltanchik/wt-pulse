use crate::domain::parser::normalize_player_identity;
use crate::domain::tactical_advisor::{SpawnScreenObservation, TabScoreboardObservation};
use std::collections::HashSet;
use std::ffi::c_void;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
};

struct BgraFrame {
    width: usize,
    height: usize,
    pixels: Vec<u8>, // BGRA, 4 bytes per pixel, top-down
}

impl BgraFrame {
    fn crop(&self, x: usize, y: usize, w: usize, h: usize) -> Option<BgraFrame> {
        if w < 8 || h < 8 || x >= self.width || y >= self.height {
            return None;
        }
        let cw = w.min(self.width - x);
        let ch = h.min(self.height - y);
        if cw < 8 || ch < 8 {
            return None;
        }
        let mut out = vec![0u8; cw * ch * 4];
        for row in 0..ch {
            let src_off = ((y + row) * self.width + x) * 4;
            let dst_off = row * cw * 4;
            out[dst_off..dst_off + cw * 4]
                .copy_from_slice(&self.pixels[src_off..src_off + cw * 4]);
        }
        Some(BgraFrame {
            width: cw,
            height: ch,
            pixels: out,
        })
    }

    #[inline]
    fn rgb_at(&self, x: usize, y: usize) -> (u8, u8, u8) {
        let idx = (y * self.width + x) * 4;
        (self.pixels[idx + 2], self.pixels[idx + 1], self.pixels[idx])
    }
}

#[derive(Debug, Clone)]
struct OcrLineBox {
    text: String,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

/// Native, zero-dependency Windows WinRT OCR + GDI ROI reader for War Thunder.
/// Runs strictly on the background telemetry thread and ONLY reads pixels of the
/// active foreground `aces.exe` window (100% legal, no memory access).
pub struct WtScreenReader {
    ocr: Option<OcrEngine>,
    initialized: bool,
}

impl WtScreenReader {
    pub fn new() -> Self {
        Self {
            ocr: None,
            initialized: false,
        }
    }

    fn ensure_ocr(&mut self) -> Option<&OcrEngine> {
        if !self.initialized {
            self.initialized = true;
            self.ocr = create_best_ocr_engine();
        }
        self.ocr.as_ref()
    }

    /// Returns true if the user is currently holding Tab while War Thunder (`aces.exe`) is focused.
    pub fn is_tab_held_in_wt() -> bool {
        let tab_down = unsafe { (GetAsyncKeyState(VK_TAB.0 as i32) as u16 & 0x8000) != 0 };
        if !tab_down {
            return false;
        }
        foreground_wt_rect().is_some()
    }

    /// Scans the War Thunder Spawn Screen (top-right SP balance + orange-framed selected vehicle card + preset text).
    pub fn scan_spawn_screen(&mut self) -> Option<SpawnScreenObservation> {
        let wt_rect = foreground_wt_rect()?;
        let win_w = (wt_rect.right - wt_rect.left).max(0) as usize;
        let win_h = (wt_rect.bottom - wt_rect.top).max(0) as usize;
        if win_w < 800 || win_h < 600 {
            return None;
        }

        let _ = self.ensure_ocr()?;
        let mut obs = SpawnScreenObservation::default();

        // 1. Top-Right ROI: "Очки возрождения: X" / "Spawn Points: X"
        let sp_x = wt_rect.left + ((win_w as f32) * 0.66) as i32;
        let sp_y = wt_rect.top;
        let sp_w = ((win_w as f32) * 0.34) as usize;
        let sp_h = ((win_h as f32) * 0.13) as usize;
        if let Some(sp_frame) = capture_screen_roi(sp_x, sp_y, sp_w, sp_h) {
            if let Some(lines) = self.recognize_lines(&sp_frame) {
                let joined = lines
                    .iter()
                    .map(|l| l.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                obs.sp_balance = parse_sp_balance_from_ocr(&joined);
            }
        }

        // 2. Bottom Vehicle Bar ROI: detect orange-framed active card, read top-left SP (white/red),
        //    top-right backup badge, and bottom vehicle name.
        let bar_x = wt_rect.left + ((win_w as f32) * 0.04) as i32;
        let bar_y = wt_rect.top + ((win_h as f32) * 0.74) as i32;
        let bar_w = ((win_w as f32) * 0.92) as usize;
        let bar_h = ((win_h as f32) * 0.24) as usize;

        if let Some(bar_frame) = capture_screen_roi(bar_x, bar_y, bar_w, bar_h) {
            if let Some((cx, cy, cw, ch)) = detect_active_orange_card(&bar_frame) {
                if let Some(card) = bar_frame.crop(cx, cy, cw, ch) {
                    // Top-left SP cost corner (strictly ignores BR / crew level / K/D overlays)
                    if let Some(tl) = card.crop(0, 0, (cw * 48) / 100, (ch * 36) / 100) {
                        obs.cost_is_red = has_red_sp_text(&tl);
                        if let Some(lines) = self.recognize_lines(&tl) {
                            let raw = lines
                                .iter()
                                .map(|l| l.text.as_str())
                                .collect::<Vec<_>>()
                                .join(" ");
                            obs.selected_cost_sp = parse_card_sp_cost(&raw);
                        }
                    }

                    // Top-right backup badge corner
                    if let Some(tr) =
                        card.crop((cw * 60) / 100, 0, (cw * 40) / 100, (ch * 36) / 100)
                    {
                        obs.has_backup_badge = has_backup_badge_pixels(&tr);
                    }

                    // Bottom vehicle label strip
                    if let Some(bot) =
                        card.crop(0, (ch * 60) / 100, cw, ch.saturating_sub((ch * 60) / 100))
                    {
                        if let Some(lines) = self.recognize_lines(&bot) {
                            obs.selected_vehicle = extract_vehicle_name_from_card_lines(&lines);
                        }
                    }
                }
            }
        }

        // 3. Preset selector area above vehicle bar (only when we saw a valid SP balance or card)
        if obs.sp_balance.is_some() || obs.selected_vehicle.is_some() {
            let pre_x = wt_rect.left + ((win_w as f32) * 0.20) as i32;
            let pre_y = wt_rect.top + ((win_h as f32) * 0.56) as i32;
            let pre_w = ((win_w as f32) * 0.60) as usize;
            let pre_h = ((win_h as f32) * 0.20) as usize;
            if let Some(pre_frame) = capture_screen_roi(pre_x, pre_y, pre_w, pre_h) {
                if let Some(lines) = self.recognize_lines(&pre_frame) {
                    obs.detected_preset_text = extract_preset_hint(&lines);
                }
            }
        }

        if obs.sp_balance.is_some()
            || obs.selected_vehicle.is_some()
            || obs.selected_cost_sp.is_some()
        {
            Some(obs)
        } else {
            None
        }
    }

    /// Scans the Tab scoreboard into left (Allies) and right (Enemies) columns,
    /// classifying dark-gray dimmed nicknames without active vehicles as eliminated players.
    pub fn scan_tab_scoreboard(&mut self) -> Option<TabScoreboardObservation> {
        let wt_rect = foreground_wt_rect()?;
        let win_w = (wt_rect.right - wt_rect.left).max(0) as usize;
        let win_h = (wt_rect.bottom - wt_rect.top).max(0) as usize;
        if win_w < 800 || win_h < 600 {
            return None;
        }
        let _ = self.ensure_ocr()?;

        // Scoreboard central panel (left half = Allies, right half = Enemies)
        let sx = wt_rect.left + ((win_w as f32) * 0.04) as i32;
        let sy = wt_rect.top + ((win_h as f32) * 0.16) as i32;
        let sw = ((win_w as f32) * 0.92) as usize;
        let sh = ((win_h as f32) * 0.70) as usize;

        let board = capture_screen_roi(sx, sy, sw, sh)?;
        let half_w = board.width / 2;

        let mut obs = TabScoreboardObservation::default();
        let mut seen_ally_keys: HashSet<String> = HashSet::with_capacity(20);
        let mut seen_enemy_keys: HashSet<String> = HashSet::with_capacity(20);
        let mut saw_any_player_row = false;

        // Left half: Allies (focus on the player-name column ~10%..66% of left half)
        if let Some(ally_col) = board.crop(
            (half_w * 10) / 100,
            0,
            (half_w * 56) / 100,
            board.height,
        ) {
            if let Some(lines) = self.recognize_lines(&ally_col) {
                for line in &lines {
                    if let Some(nick) = filter_scoreboard_nickname(&line.text) {
                        let key = normalize_player_identity(&nick);
                        if key.is_empty() || !seen_ally_keys.insert(key) {
                            continue;
                        }
                        saw_any_player_row = true;
                        if is_dimmed_eliminated_text(&ally_col, line) {
                            obs.eliminated_allies.push(nick);
                        } else {
                            obs.alive_ally_names.push(nick);
                        }
                    }
                }
            }
        }

        // Right half: Enemies (focus on the player-name column ~10%..66% of right half)
        if let Some(enemy_col) = board.crop(
            half_w + (half_w * 10) / 100,
            0,
            (half_w * 56) / 100,
            board.height,
        ) {
            if let Some(lines) = self.recognize_lines(&enemy_col) {
                for line in &lines {
                    if let Some(nick) = filter_scoreboard_nickname(&line.text) {
                        let key = normalize_player_identity(&nick);
                        if key.is_empty() || !seen_enemy_keys.insert(key) {
                            continue;
                        }
                        saw_any_player_row = true;
                        if is_dimmed_eliminated_text(&enemy_col, line) {
                            obs.eliminated_enemies.push(nick);
                        } else {
                            obs.alive_enemy_names.push(nick);
                        }
                    }
                }
            }
        }

        if !saw_any_player_row {
            return None;
        }
        obs.alive_enemies_seen = Some(obs.alive_enemy_names.len());
        Some(obs)
    }

    fn recognize_lines(&mut self, frame: &BgraFrame) -> Option<Vec<OcrLineBox>> {
        let engine = self.ensure_ocr()?;
        let writer = DataWriter::new().ok()?;
        writer.WriteBytes(&frame.pixels).ok()?;
        let buf = writer.DetachBuffer().ok()?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &buf,
            BitmapPixelFormat::Bgra8,
            frame.width as i32,
            frame.height as i32,
        )
        .ok()?;
        let result: OcrResult = engine.RecognizeAsync(&bitmap).ok()?.get().ok()?;
        let lines = result.Lines().ok()?;

        let mut out = Vec::new();
        for line in lines {
            let Ok(text_h) = line.Text() else {
                continue;
            };
            let text = text_h.to_string();
            let mut min_x = f32::MAX;
            let mut min_y = f32::MAX;
            let mut max_x = 0.0f32;
            let mut max_y = 0.0f32;

            if let Ok(words) = line.Words() {
                for word in words {
                    if let Ok(r) = word.BoundingRect() {
                        min_x = min_x.min(r.X);
                        min_y = min_y.min(r.Y);
                        max_x = max_x.max(r.X + r.Width);
                        max_y = max_y.max(r.Y + r.Height);
                    }
                }
            }

            if min_x < max_x && min_y < max_y {
                out.push(OcrLineBox {
                    text,
                    x: (min_x.max(0.0) as usize).min(frame.width.saturating_sub(1)),
                    y: (min_y.max(0.0) as usize).min(frame.height.saturating_sub(1)),
                    w: ((max_x - min_x).ceil() as usize).max(1),
                    h: ((max_y - min_y).ceil() as usize).max(1),
                });
            }
        }
        Some(out)
    }
}

fn create_best_ocr_engine() -> Option<OcrEngine> {
    if let Ok(ru_lang) = Language::CreateLanguage(&HSTRING::from("ru")) {
        if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&ru_lang) {
            return Some(engine);
        }
    }
    OcrEngine::TryCreateFromUserProfileLanguages().ok()
}

/// Checks if foreground window belongs to `aces.exe` (War Thunder) and returns its screen RECT.
fn foreground_wt_rect() -> Option<RECT> {
    unsafe {
        let fg: HWND = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase();
        let is_wt = path.ends_with("\\aces.exe")
            || path.ends_with("\\aces-min-cpu.exe")
            || path.ends_with("\\aces-be.exe");
        if !is_wt {
            return None;
        }
        let mut rect = RECT::default();
        GetWindowRect(fg, &mut rect).ok()?;
        Some(rect)
    }
}

fn capture_screen_roi(x: i32, y: i32, w: usize, h: usize) -> Option<BgraFrame> {
    if w < 8 || h < 8 || w > 4096 || h > 2160 {
        return None;
    }
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: core::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut c_void = core::ptr::null_mut();
        let hbmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        let Ok(hbmp) = hbmp else {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return None;
        };
        if bits.is_null() {
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }

        let old_obj = SelectObject(mem_dc, hbmp);
        let blt_ok = BitBlt(mem_dc, 0, 0, w as i32, h as i32, screen_dc, x, y, SRCCOPY).is_ok();

        let frame = if blt_ok {
            let byte_len = w * h * 4;
            let slice = core::slice::from_raw_parts(bits as *const u8, byte_len);
            Some(BgraFrame {
                width: w,
                height: h,
                pixels: slice.to_vec(),
            })
        } else {
            None
        };

        let _ = SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        frame
    }
}

/// Locates the orange-bordered active vehicle card inside the bottom bar ROI.
fn detect_active_orange_card(bar: &BgraFrame) -> Option<(usize, usize, usize, usize)> {
    let mut col_hits = vec![0u32; bar.width];
    let mut row_hits = vec![0u32; bar.height];

    for y in 0..bar.height {
        for x in 0..bar.width {
            let (r, g, b) = bar.rgb_at(x, y);
            if r >= 195 && (90..=190).contains(&g) && b <= 85 && r.saturating_sub(b) >= 120 {
                col_hits[x] += 1;
                row_hits[y] += 1;
            }
        }
    }

    // Find horizontal span of densest orange border cluster
    let min_col_px = ((bar.height as f32) * 0.14) as u32;
    let mut best_span: Option<(usize, usize, u32)> = None;
    let mut cur_start: Option<usize> = None;
    let mut cur_score = 0u32;
    let mut gap = 0usize;

    for (x, &cnt) in col_hits.iter().enumerate() {
        if cnt >= 2 {
            if cur_start.is_none() {
                cur_start = Some(x);
                cur_score = 0;
            }
            cur_score += cnt;
            gap = 0;
        } else if let Some(s) = cur_start {
            gap += 1;
            if gap > 14 {
                let end = x - gap;
                let span_w = end.saturating_sub(s);
                if span_w >= (bar.width / 22).max(48)
                    && span_w <= (bar.width / 4)
                    && cur_score >= min_col_px * 2
                    && best_span.map(|(_, _, sc)| cur_score > sc).unwrap_or(true)
                {
                    best_span = Some((s, end, cur_score));
                }
                cur_start = None;
                gap = 0;
            }
        }
    }
    if let Some(s) = cur_start {
        let end = bar.width.saturating_sub(1);
        let span_w = end.saturating_sub(s);
        if span_w >= (bar.width / 22).max(48)
            && span_w <= (bar.width / 4)
            && cur_score >= min_col_px * 2
            && best_span.map(|(_, _, sc)| cur_score > sc).unwrap_or(true)
        {
            best_span = Some((s, end, cur_score));
        }
    }

    let (x0, x1, _) = best_span?;

    // Find vertical bounds of the orange border strictly within [x0..=x1]
    let mut y_min = bar.height;
    let mut y_max = 0usize;
    for y in 0..bar.height {
        let mut hits_in_row = 0u32;
        for x in x0..=x1 {
            let (r, g, b) = bar.rgb_at(x, y);
            if r >= 195 && (90..=190).contains(&g) && b <= 85 && r.saturating_sub(b) >= 120 {
                hits_in_row += 1;
            }
        }
        if hits_in_row >= 2 {
            y_min = y_min.min(y);
            y_max = y_max.max(y);
        }
    }

    if y_max <= y_min + 28 {
        return None;
    }
    Some((x0, y_min, x1 - x0 + 1, y_max - y_min + 1))
}

fn has_red_sp_text(frame: &BgraFrame) -> bool {
    let mut red_pixels = 0u32;
    for y in 0..frame.height {
        for x in 0..frame.width {
            let (r, g, b) = frame.rgb_at(x, y);
            if r >= 175 && g <= 105 && b <= 105 && r.saturating_sub(g) >= 65 {
                red_pixels += 1;
            }
        }
    }
    red_pixels >= 12
}

fn has_backup_badge_pixels(frame: &BgraFrame) -> bool {
    let mut yellow_green_pixels = 0u32;
    for y in 0..frame.height {
        for x in 0..frame.width {
            let (r, g, b) = frame.rgb_at(x, y);
            if g >= 145 && r >= 120 && b <= 95 {
                yellow_green_pixels += 1;
            }
        }
    }
    yellow_green_pixels >= 18
}

/// Checks if a scoreboard nickname line is drawn in dimmed dark-gray (eliminated / left battle)
/// rather than bright white/blue/red (alive player).
fn is_dimmed_eliminated_text(frame: &BgraFrame, line: &OcrLineBox) -> bool {
    let x1 = (line.x + line.w).min(frame.width);
    let y1 = (line.y + line.h).min(frame.height);
    if x1 <= line.x || y1 <= line.y {
        return false;
    }

    let mut samples: Vec<(u8, u8)> = Vec::with_capacity((x1 - line.x) * (y1 - line.y) / 2);
    for y in line.y..y1 {
        for x in line.x..x1 {
            let (r, g, b) = frame.rgb_at(x, y);
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            let chroma = max_c.saturating_sub(min_c);
            samples.push((max_c, chroma));
        }
    }
    if samples.len() < 8 {
        return false;
    }

    samples.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let top_n = (samples.len() / 8).clamp(4, 24);
    let avg_peak_luma = samples[..top_n].iter().map(|s| s.0 as u32).sum::<u32>() / (top_n as u32);
    let avg_peak_chroma =
        samples[..top_n].iter().map(|s| s.1 as u32).sum::<u32>() / (top_n as u32);

    // Dimmed gray text: peak brightness in 62..=164 and low saturation (< 32)
    (62..=164).contains(&avg_peak_luma) && avg_peak_chroma < 32
}

/// Parses `"Очки возрождения: 850"` / `"Spawn Points: 850"` from top-right OCR text.
pub fn parse_sp_balance_from_ocr(raw: &str) -> Option<u32> {
    let lc = raw.to_lowercase();
    let anchors = [
        "очки возрождения",
        "возрождения",
        "возрожд",
        "spawn points",
        "ов:",
        "sp:",
    ];

    for anchor in anchors {
        if let Some(pos) = lc.find(anchor) {
            let after = &lc[pos + anchor.len()..];
            if let Some(val) = extract_first_sp_integer(after) {
                return Some(val);
            }
        }
    }
    None
}

/// Extracts exact SP cost from the top-left corner of the selected vehicle card.
/// Ignores decimals like Battle Rating (`12.7`) or tiny numbers (`< 40`).
pub fn parse_card_sp_cost(raw: &str) -> Option<u32> {
    extract_first_sp_integer(raw)
}

fn extract_first_sp_integer(s: &str) -> Option<u32> {
    for token in s.split(|c: char| !c.is_ascii_digit() && c != '.' && c != ',') {
        if token.is_empty() || token.contains('.') || token.contains(',') {
            continue;
        }
        if let Ok(v) = token.parse::<u32>() {
            if (40..=9999).contains(&v) {
                return Some(v);
            }
        }
    }
    None
}

fn extract_vehicle_name_from_card_lines(lines: &[OcrLineBox]) -> Option<String> {
    for line in lines {
        let trimmed = line.text.trim();
        if trimmed.chars().count() < 2 {
            continue;
        }
        // Skip pure numbers or BR decimals like "12.7" / "11.3"
        let has_letter = trimmed.chars().any(|c| c.is_alphabetic());
        if !has_letter {
            continue;
        }
        // Strip trailing BR number if OCR merged them onto one line
        let cleaned = trimmed
            .split_whitespace()
            .filter(|tok| {
                let is_br = tok.contains('.')
                    && tok
                        .chars()
                        .all(|c| c.is_ascii_digit() || c == '.');
                !is_br
            })
            .collect::<Vec<_>>()
            .join(" ");
        if cleaned.chars().count() >= 2 {
            return Some(cleaned);
        }
    }
    None
}

fn extract_preset_hint(lines: &[OcrLineBox]) -> Option<String> {
    for line in lines {
        let lc = line.text.to_lowercase();
        if lc.contains("набор")
            || lc.contains("№")
            || lc.contains("вихр")
            || lc.contains("с-8")
            || lc.contains("s-8")
            || lc.contains("х-31")
            || lc.contains("kh-31")
        {
            return Some(line.text.trim().to_string());
        }
    }
    None
}

fn filter_scoreboard_nickname(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.chars().count() < 2 || trimmed.chars().count() > 36 {
        return None;
    }
    if !trimmed.chars().any(|c| c.is_alphabetic()) {
        return None;
    }
    let lc = trimmed.to_lowercase();
    const HEADER_WORDS: &[&str] = &[
        "игрок",
        "счёт",
        "счет",
        "техника",
        "очки",
        "помощь",
        "смерти",
        "союзники",
        "противники",
        "команда",
        "player",
        "score",
        "vehicle",
        "assists",
        "deaths",
        "allies",
        "enemies",
        "team",
        "миссия",
        "mission",
    ];
    const HEADER_PHRASES: &[&str] = &[
        "очки миссии",
        "очки возрождения",
        "боевой рейтинг",
        "время боя",
        "выход в ангар",
        "battle rating",
        "mission score",
        "spawn points",
        "return to hangar",
    ];
    if HEADER_WORDS.iter().any(|h| lc == *h)
        || HEADER_PHRASES.iter().any(|p| lc.contains(p))
    {
        return None;
    }
    Some(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sp_balance_and_ignores_br_decimals() {
        assert_eq!(
            parse_sp_balance_from_ocr("Очки возрождения: 850  FPS: 144"),
            Some(850)
        );
        assert_eq!(
            parse_sp_balance_from_ocr("Spawn Points: 1240"),
            Some(1240)
        );
        assert_eq!(parse_card_sp_cost("12.7  896"), Some(896));
        assert_eq!(parse_card_sp_cost("11.7"), None);
        assert_eq!(parse_card_sp_cost("150"), Some(150));
    }

    #[test]
    fn distinguishes_dimmed_gray_eliminated_vs_bright_alive_pixels() {
        // Dimmed gray text on dark scoreboard background -> eliminated
        let mut dim_pixels = vec![0u8; 20 * 10 * 4];
        for px in dim_pixels.chunks_exact_mut(4) {
            px[0] = 115; // B
            px[1] = 118; // G
            px[2] = 120; // R
            px[3] = 255;
        }
        let dim_frame = BgraFrame {
            width: 20,
            height: 10,
            pixels: dim_pixels,
        };
        let box_rect = OcrLineBox {
            text: "DeadPlayer".into(),
            x: 0,
            y: 0,
            w: 20,
            h: 10,
        };
        assert!(is_dimmed_eliminated_text(&dim_frame, &box_rect));

        // Bright white text -> alive
        let mut bright_pixels = vec![0u8; 20 * 10 * 4];
        for px in bright_pixels.chunks_exact_mut(4) {
            px[0] = 235;
            px[1] = 240;
            px[2] = 245;
            px[3] = 255;
        }
        let bright_frame = BgraFrame {
            width: 20,
            height: 10,
            pixels: bright_pixels,
        };
        assert!(!is_dimmed_eliminated_text(&bright_frame, &box_rect));
    }
}
