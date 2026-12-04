use crate::domain::parser::normalize_player_identity;
use crate::domain::tactical_advisor::{SpawnScreenObservation, TabScoreboardObservation};
use std::collections::HashSet;
use std::ffi::c_void;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::{CloseHandle, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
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

    /// 2x bilinear upscale with gentle contrast boost so small 13-15px War Thunder HUD fonts
    /// (like "Очки возрождения: 1427") are recognized cleanly by Windows WinRT OCR.
    fn upscale_2x_for_ocr(&self) -> BgraFrame {
        let nw = self.width * 2;
        let nh = self.height * 2;
        let mut out = vec![0u8; nw * nh * 4];
        for ny in 0..nh {
            let sy = (ny as f32) * 0.5;
            let y0 = (sy.floor() as usize).min(self.height - 1);
            let y1 = (y0 + 1).min(self.height - 1);
            let fy = sy - (y0 as f32);

            for nx in 0..nw {
                let sx = (nx as f32) * 0.5;
                let x0 = (sx.floor() as usize).min(self.width - 1);
                let x1 = (x0 + 1).min(self.width - 1);
                let fx = sx - (x0 as f32);

                let idx00 = (y0 * self.width + x0) * 4;
                let idx10 = (y0 * self.width + x1) * 4;
                let idx01 = (y1 * self.width + x0) * 4;
                let idx11 = (y1 * self.width + x1) * 4;
                let dst = (ny * nw + nx) * 4;

                for c in 0..3 {
                    let v00 = self.pixels[idx00 + c] as f32;
                    let v10 = self.pixels[idx10 + c] as f32;
                    let v01 = self.pixels[idx01 + c] as f32;
                    let v11 = self.pixels[idx11 + c] as f32;
                    let top = v00 + (v10 - v00) * fx;
                    let bot = v01 + (v11 - v01) * fx;
                    let v = top + (bot - top) * fy;
                    out[dst + c] = v.round().clamp(0.0, 255.0) as u8;
                }
                out[dst + 3] = 255;
            }
        }
        BgraFrame {
            width: nw,
            height: nh,
            pixels: out,
        }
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

    /// Returns true if War Thunder (`aces.exe`) is focused and Tab is NOT held.
    pub fn is_wt_foreground_without_tab() -> bool {
        let tab_down = unsafe { (GetAsyncKeyState(VK_TAB.0 as i32) as u16 & 0x8000) != 0 };
        if tab_down {
            return false;
        }
        foreground_wt_rect().is_some()
    }

    /// Scans War Thunder's top-right SP counter (`"Очки возрождения: X"` / `"Spawn Points: X"`),
    /// shared by BOTH the Spawn Screen and the `Tab` Scoreboard in Ground RB!
    fn scan_top_right_sp_balance(&mut self, wt_rect: RECT) -> Option<u32> {
        let win_w = (wt_rect.right - wt_rect.left).max(0) as usize;
        let win_h = (wt_rect.bottom - wt_rect.top).max(0) as usize;
        if win_w < 800 || win_h < 600 {
            return None;
        }
        let _ = self.ensure_ocr()?;

        let sp_x = wt_rect.left + ((win_w as f32) * 0.42) as i32;
        let sp_y = wt_rect.top;
        let sp_w = (wt_rect.right - sp_x).max(0) as usize;

        // Progressive vertical strips:
        // 1) 0..4.5%: isolates WT's top-right header cleanly ABOVE any docked overlay widget at y ~ 3%
        // 2) 0..9.0%: standard 1080p/1440p/4K HUD margin
        // 3) 0..15.0%: large UI scale fallback
        for height_frac in [0.045f32, 0.090f32, 0.150f32] {
            let strip_h = ((win_h as f32) * height_frac) as usize;
            if let Some(sp_frame) = capture_screen_roi(sp_x, sp_y, sp_w, strip_h) {
                let upscaled = sp_frame.upscale_2x_for_ocr();
                if let Some(lines) = self.recognize_lines(&upscaled) {
                    if let Some(sp) = parse_sp_balance_from_ocr_lines(&lines) {
                        return Some(sp);
                    }
                }
            }
        }
        None
    }

    /// Scans the War Thunder Spawn Screen (top-right SP balance + orange-framed selected vehicle card
    /// in either the top Spawn Screen slot bar or bottom crew bar + preset text).
    pub fn scan_spawn_screen(&mut self) -> Option<SpawnScreenObservation> {
        let wt_rect = foreground_wt_rect()?;
        let win_w = (wt_rect.right - wt_rect.left).max(0) as usize;
        let win_h = (wt_rect.bottom - wt_rect.top).max(0) as usize;
        if win_w < 800 || win_h < 600 {
            return None;
        }

        let _ = self.ensure_ocr()?;
        let mut obs = SpawnScreenObservation {
            sp_balance: self.scan_top_right_sp_balance(wt_rect),
            ..Default::default()
        };

        // 2. Crew Vehicle Bar ROI: in modern War Thunder Ground RB Spawn Screen, the horizontal
        //    crew slot carousel sits near the top (`y = 3.5%..24%`), while in other layouts/scales
        //    it sits at the bottom (`y = 74%..98%`). Scan both and pick the strongest active orange frame!
        let candidate_bars = [
            (
                wt_rect.left + ((win_w as f32) * 0.01) as i32,
                wt_rect.top + ((win_h as f32) * 0.035) as i32,
                ((win_w as f32) * 0.96) as usize,
                ((win_h as f32) * 0.21) as usize,
            ),
            (
                wt_rect.left + ((win_w as f32) * 0.02) as i32,
                wt_rect.top + ((win_h as f32) * 0.74) as i32,
                ((win_w as f32) * 0.96) as usize,
                ((win_h as f32) * 0.24) as usize,
            ),
        ];

        let mut best_card: Option<(BgraFrame, u32)> = None;
        for (bx, by, bw, bh) in candidate_bars {
            if let Some(bar_frame) = capture_screen_roi(bx, by, bw, bh) {
                if let Some((cx, cy, cw, ch, score)) = detect_active_orange_card(&bar_frame) {
                    if best_card.as_ref().map(|(_, s)| score > *s).unwrap_or(true) {
                        if let Some(card) = bar_frame.crop(cx, cy, cw, ch) {
                            best_card = Some((card, score));
                        }
                    }
                }
            }
        }

        if let Some((card, _)) = best_card {
            let cw = card.width;
            let ch = card.height;
            // Top-left SP cost corner (strictly ignores BR / crew level / K/D overlays)
            if let Some(tl) = card.crop(0, 0, (cw * 52) / 100, (ch * 38) / 100) {
                obs.cost_is_red = has_red_sp_text(&tl);
                let tl_up = tl.upscale_2x_for_ocr();
                if let Some(lines) = self.recognize_lines(&tl_up) {
                    let raw = lines
                        .iter()
                        .map(|l| l.text.as_str())
                        .filter(|t| !is_own_overlay_text(t))
                        .collect::<Vec<_>>()
                        .join(" ");
                    obs.selected_cost_sp = parse_card_sp_cost(&raw);
                }
            }

            // Top-right backup badge corner
            if let Some(tr) = card.crop((cw * 58) / 100, 0, (cw * 42) / 100, (ch * 38) / 100) {
                obs.has_backup_badge = has_backup_badge_pixels(&tr);
            }

            // Bottom vehicle label strip (2x upscaled for crisp Cyrillic/Latin model names)
            if let Some(bot) =
                card.crop(0, (ch * 56) / 100, cw, ch.saturating_sub((ch * 56) / 100))
            {
                let bot_up = bot.upscale_2x_for_ocr();
                if let Some(lines) = self.recognize_lines(&bot_up) {
                    obs.selected_vehicle = extract_vehicle_name_from_card_lines(&lines);
                }
            }
        }

        // 3. Preset selector area (only when we saw a valid SP balance or card)
        if obs.sp_balance.is_some() || obs.selected_vehicle.is_some() {
            let pre_x = wt_rect.left + ((win_w as f32) * 0.04) as i32;
            let pre_y = wt_rect.top + ((win_h as f32) * 0.24) as i32;
            let pre_w = ((win_w as f32) * 0.68) as usize;
            let pre_h = ((win_h as f32) * 0.52) as usize;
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

    /// Scans the Tab scoreboard for top-right SP balance (`Очки возрождения: X`) + left (Allies)
    /// and right (Enemies) columns, classifying dimmed nicknames as eliminated players.
    pub fn scan_tab_scoreboard(&mut self) -> Option<TabScoreboardObservation> {
        let wt_rect = foreground_wt_rect()?;
        let win_w = (wt_rect.right - wt_rect.left).max(0) as usize;
        let win_h = (wt_rect.bottom - wt_rect.top).max(0) as usize;
        if win_w < 800 || win_h < 600 {
            return None;
        }
        let _ = self.ensure_ocr()?;

        let mut obs = TabScoreboardObservation {
            sp_balance: self.scan_top_right_sp_balance(wt_rect),
            ..Default::default()
        };

        // Scoreboard central panel (left half = Allies, right half = Enemies)
        let sx = wt_rect.left + ((win_w as f32) * 0.04) as i32;
        let sy = wt_rect.top + ((win_h as f32) * 0.16) as i32;
        let sw = ((win_w as f32) * 0.92) as usize;
        let sh = ((win_h as f32) * 0.70) as usize;

        let Some(board) = capture_screen_roi(sx, sy, sw, sh) else {
            return obs.sp_balance.map(|_| obs);
        };
        let half_w = board.width / 2;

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

        if saw_any_player_row {
            obs.alive_enemies_seen = Some(obs.alive_enemy_names.len());
            Some(obs)
        } else if obs.sp_balance.is_some() {
            Some(obs)
        } else {
            None
        }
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

/// Checks if foreground window belongs to `aces.exe` (War Thunder) and returns its exact client-area screen RECT.
/// Using `GetClientRect` + `ClientToScreen` ensures windowed-mode title bars and borders never offset OCR ROIs!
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
            || path.ends_with("\\aces_be.exe")
            || path.ends_with("\\aces-be.exe");
        if !is_wt {
            return None;
        }

        let mut client = RECT::default();
        if GetClientRect(fg, &mut client).is_ok() {
            let cw = client.right - client.left;
            let ch = client.bottom - client.top;
            if cw >= 800 && ch >= 600 {
                let mut tl = POINT {
                    x: client.left,
                    y: client.top,
                };
                if ClientToScreen(fg, &mut tl).as_bool() {
                    return Some(RECT {
                        left: tl.x,
                        top: tl.y,
                        right: tl.x + cw,
                        bottom: tl.y + ch,
                    });
                }
            }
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

/// Locates the orange-bordered active vehicle card inside a crew slot bar ROI, returning `(x, y, w, h, score)`.
fn detect_active_orange_card(bar: &BgraFrame) -> Option<(usize, usize, usize, usize, u32)> {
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

    let (x0, x1, score) = best_span?;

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
    Some((x0, y_min, x1 - x0 + 1, y_max - y_min + 1, score))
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

/// Line-by-line parser for `"Очки возрождения: 1427"` / `"Spawn Points: 1427"`.
/// - Sorts OCR boxes in top-to-bottom, left-to-right reading order so split `"Очки возрождения:"` + `"1427"`
///   boxes ALWAYS join in the right sequence.
/// - Strips WT Pulse's own overlay lines (`Баланс ОВ:`, `В бою:`, `Остаток:`, `Списание:`, `ТАКТИКА`, `АВИАУДАР`)
///   without discarding `"Очки возрождения: X"` if OCR grouped an overlay badge onto the end of the same line!
fn parse_sp_balance_from_ocr_lines(lines: &[OcrLineBox]) -> Option<u32> {
    if lines.is_empty() {
        return None;
    }

    let mut ordered: Vec<&OcrLineBox> = lines.iter().collect();
    ordered.sort_by_key(|l| (l.y / 18, l.x));

    // 1. Prefer an individual line containing the official War Thunder SP label
    for line in &ordered {
        if let Some(clean_part) = sanitize_line_for_sp_ocr(&line.text) {
            if let Some(val) = parse_sp_balance_from_ocr(&clean_part) {
                return Some(val);
            }
        }
    }

    // 2. Fallback: join sanitized non-overlay lines in reading order (handles split label + number boxes)
    let mut parts: Vec<String> = Vec::with_capacity(ordered.len());
    for line in &ordered {
        if let Some(clean_part) = sanitize_line_for_sp_ocr(&line.text) {
            parts.push(clean_part);
        }
    }
    if parts.is_empty() {
        return None;
    }
    parse_sp_balance_from_ocr(&parts.join(" "))
}

const OWN_OVERLAY_MARKERS: &[&str] = &[
    "баланс ов",
    "тактика",
    "выбор:",
    "в бою:",
    "класс:",
    "остаток:",
    "активно в бою",
    "списание:",
    "недостаточно",
    "подвесы",
    "модификатор",
    "авиаудар",
    "новый бой",
    "выбывшие",
    "совет:",
];

const WT_SP_ANCHORS: &[&str] = &[
    "очки возрождения",
    "0чки возрождения",
    "очки возрожд",
    "чки возрождения",
    "чки возрожд",
    "возрождения",
    "возрожд",
    "spawn points",
    "spawn point",
];

fn is_own_overlay_text(raw: &str) -> bool {
    let lc = raw.to_lowercase();
    OWN_OVERLAY_MARKERS.iter().any(|m| lc.contains(m))
}

/// Keeps official War Thunder SP text even if an overlay header/badge (`АВИАУДАР` / `ТАКТИКА`)
/// was grouped onto the tail of the same OCR line, while completely dropping pure overlay lines.
fn sanitize_line_for_sp_ocr(raw: &str) -> Option<String> {
    let lc = raw.to_lowercase();
    let first_anchor_pos = WT_SP_ANCHORS.iter().filter_map(|a| lc.find(a)).min();

    if let Some(anchor_pos) = first_anchor_pos {
        let mut cut_end = lc.len();
        for marker in OWN_OVERLAY_MARKERS {
            if let Some(rel) = lc[anchor_pos..].find(marker) {
                cut_end = cut_end.min(anchor_pos + rel);
            }
        }
        let slice = lc[anchor_pos..cut_end].trim();
        if slice.is_empty() {
            None
        } else {
            Some(slice.to_string())
        }
    } else if OWN_OVERLAY_MARKERS.iter().any(|m| lc.contains(m)) {
        None
    } else {
        Some(raw.trim().to_string())
    }
}

/// Parses `"Очки возрождения: 1427"` / `"Spawn Points: 1427"` from top-right OCR text.
/// Intentionally does NOT match bare `"ов:"` / `"sp:"` so WT Pulse's own `"Баланс ОВ:"` or
/// vehicle card `"2500 ОВ"` can NEVER hijack the player's SP balance!
pub fn parse_sp_balance_from_ocr(raw: &str) -> Option<u32> {
    let sanitized = sanitize_line_for_sp_ocr(raw)?;
    let lc = sanitized.to_lowercase();

    for anchor in WT_SP_ANCHORS {
        if let Some(pos) = lc.find(anchor) {
            let after = &lc[pos + anchor.len()..];
            if let Some(val) = extract_sp_balance_integer(after) {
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

/// Extracts the integer immediately following `"Очки возрождения:"` / `"Spawn Points:"`.
/// - Supports `0..=99999` (including `< 40` when the player spent almost all SP).
/// - Merges single-space thousand separators produced by OCR (e.g. `"1 427"` -> `1427`).
/// - Skips decimal numbers like BR (`12.7`).
fn extract_sp_balance_integer(s: &str) -> Option<u32> {
    let tokens: Vec<&str> = s
        .split(|c: char| !c.is_ascii_digit() && c != '.' && c != ',')
        .filter(|t| !t.is_empty())
        .collect();

    for i in 0..tokens.len() {
        let tok = tokens[i];
        if tok.contains('.') || tok.contains(',') {
            continue;
        }
        // Handle OCR space-separated thousands like "1 427" or "2 500"
        if (1..=2).contains(&tok.len()) && i + 1 < tokens.len() {
            let next = tokens[i + 1];
            if next.len() == 3 && next.chars().all(|c| c.is_ascii_digit()) {
                let merged = format!("{}{}", tok, next);
                if let Ok(v) = merged.parse::<u32>() {
                    if v <= 99_999 {
                        return Some(v);
                    }
                }
            }
        }
        if let Ok(v) = tok.parse::<u32>() {
            if v <= 99_999 {
                return Some(v);
            }
        }
    }
    None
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
        if trimmed.chars().count() < 2 || is_own_overlay_text(trimmed) {
            continue;
        }
        // Skip pure numbers or BR decimals like "12.7" / "11.3"
        let has_letter = trimmed.chars().any(|c| c.is_alphabetic());
        if !has_letter {
            continue;
        }
        // Strip trailing BR number or "ОВ"/"SP" cost label if OCR merged them onto one line
        let cleaned = trimmed
            .split_whitespace()
            .filter(|tok| {
                let lc_tok = tok.to_lowercase();
                if lc_tok == "ов" || lc_tok == "sp" {
                    return false;
                }
                let is_br = tok.contains('.')
                    && tok
                        .chars()
                        .all(|c| c.is_ascii_digit() || c == '.');
                !is_br
            })
            .collect::<Vec<_>>()
            .join(" ");
        if cleaned.chars().count() >= 2 && cleaned.chars().any(|c| c.is_alphabetic()) {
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
            parse_sp_balance_from_ocr("Очки возрождения: 1 427"),
            Some(1427)
        );
        assert_eq!(
            parse_sp_balance_from_ocr("Очки возрождения: 0"),
            Some(0)
        );
        assert_eq!(
            parse_sp_balance_from_ocr("Spawn Points: 1240"),
            Some(1240)
        );
        // Must NEVER read WT Pulse's own overlay lines back in a feedback loop!
        assert_eq!(parse_sp_balance_from_ocr("Баланс ОВ: 1229 ОВ"), None);
        assert_eq!(parse_sp_balance_from_ocr("2500 ОВ Jaguar A"), None);

        let mixed_lines = vec![
            OcrLineBox {
                text: "Очки возрождения: 1427".into(),
                x: 0,
                y: 0,
                w: 100,
                h: 16,
            },
            OcrLineBox {
                text: "Баланс ОВ: 1229 ОВ".into(),
                x: 0,
                y: 40,
                w: 100,
                h: 16,
            },
        ];
        assert_eq!(parse_sp_balance_from_ocr_lines(&mixed_lines), Some(1427));

        // Split boxes in unsorted order + adjacent overlay badge on the same row must still read 1427!
        let split_unsorted = vec![
            OcrLineBox {
                text: "1427".into(),
                x: 420,
                y: 8,
                w: 60,
                h: 16,
            },
            OcrLineBox {
                text: "Очки возрождения:".into(),
                x: 240,
                y: 8,
                w: 170,
                h: 16,
            },
            OcrLineBox {
                text: "В бою: Т-80БВМ | Класс: ОБТ".into(),
                x: 200,
                y: 64,
                w: 260,
                h: 16,
            },
        ];
        assert_eq!(parse_sp_balance_from_ocr_lines(&split_unsorted), Some(1427));
        assert_eq!(
            parse_sp_balance_from_ocr("0чки возрождения: 935 АВИАУДАР ТАКТИКА"),
            Some(935)
        );
        assert_eq!(parse_sp_balance_from_ocr("В бою: 2С38 | Класс: Лёгкий танк"), None);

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
