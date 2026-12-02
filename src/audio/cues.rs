use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};
use windows::core::{HSTRING, PCWSTR};
use windows::Media::Core::MediaSource;
use windows::Media::Playback::MediaPlayer;
use windows::Storage::StorageFile;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

const EMBED_SPAA_WAV: &[u8] = include_bytes!("../../assets/sounds/spaa_alert.wav");
const EMBED_CAS_WAV: &[u8] = include_bytes!("../../assets/sounds/cas_nuke_alert.wav");
const EMBED_REVENGE_WAV: &[u8] = include_bytes!("../../assets/sounds/revenge_alert.wav");

pub const BUILTIN_SPAA: &str = "builtin:spaa";
pub const BUILTIN_CAS: &str = "builtin:cas";
pub const BUILTIN_REVENGE: &str = "builtin:revenge";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SoundCueKind {
    SpaaDetected,
    CasOrNukeDetected,
    RevengeThreat,
}

impl SoundCueKind {
    fn priority(&self) -> u8 {
        match self {
            SoundCueKind::SpaaDetected => 1,
            SoundCueKind::CasOrNukeDetected => 2,
            SoundCueKind::RevengeThreat => 3,
        }
    }

    pub fn default_builtin_token(&self) -> &'static str {
        match self {
            SoundCueKind::SpaaDetected => BUILTIN_SPAA,
            SoundCueKind::CasOrNukeDetected => BUILTIN_CAS,
            SoundCueKind::RevengeThreat => BUILTIN_REVENGE,
        }
    }
}

/// Human-readable label shown inside the alert's settings drawer.
pub fn sound_display_name(cue: SoundCueKind, sound_path: &str) -> String {
    let trimmed = sound_path.trim();
    if trimmed.is_empty() || trimmed == cue.default_builtin_token() {
        return "Стандартный".to_string();
    }
    match trimmed {
        BUILTIN_SPAA => "Встроенный: ЗСУ".to_string(),
        BUILTIN_CAS => "Встроенный: Авиация".to_string(),
        BUILTIN_REVENGE => "Встроенный: Мститель".to_string(),
        other => {
            let name = Path::new(other)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(other);
            let mut chars = name.chars();
            let short: String = chars.by_ref().take(24).collect();
            if chars.next().is_some() {
                format!("{}…", short)
            } else {
                short
            }
        }
    }
}

/// Cycles between the built-in alert sound presets cleanly.
pub fn next_builtin_sound(cue: SoundCueKind, current: &str) -> String {
    let presets = [BUILTIN_SPAA, BUILTIN_CAS, BUILTIN_REVENGE];
    let normalized = if current.trim().is_empty() {
        cue.default_builtin_token()
    } else {
        current.trim()
    };
    let next = match presets.iter().position(|&p| p == normalized) {
        Some(idx) => presets[(idx + 1) % presets.len()],
        None => presets[0],
    };
    if next == cue.default_builtin_token() {
        String::new()
    } else {
        next.to_string()
    }
}

pub struct SoundEngine {
    raw_spaa: Vec<u8>,
    raw_cas: Vec<u8>,
    raw_revenge: Vec<u8>,
    /// Double-buffered pinned WAV buffers so we never call synchronous `PlaySoundW(NULL)` stop!
    playback_buffers: [Vec<u8>; 2],
    active_slot: usize,
    last_played_at: Option<(Instant, SoundCueKind)>,
    /// Cached custom PCM-16 WAV files `(path -> (mtime, bytes))` to avoid disk I/O on battle triggers.
    custom_wav_cache: HashMap<String, (Option<SystemTime>, Vec<u8>)>,
    /// Reusable WinRT MediaPlayer for custom `.mp3` / `.ogg` / non-PCM16 `.wav` files.
    media_player: Option<MediaPlayer>,
    com_initialized: bool,
}

impl Drop for SoundEngine {
    fn drop(&mut self) {
        self.pause_media_player();
        // Synchronously stop any async PlaySoundW before dropping pinned RAM buffers!
        unsafe {
            let _ = PlaySoundW(PCWSTR::null(), None, SND_ASYNC);
        }
    }
}

impl SoundEngine {
    pub fn new(custom_sounds_dir: Option<&Path>) -> Self {
        let load_or_default = |name: &str, embedded: &[u8]| -> Vec<u8> {
            if let Some(dir) = custom_sounds_dir {
                let candidate = dir.join(name);
                if let Ok(bytes) = fs::read(&candidate) {
                    if is_pcm16_wav(&bytes) {
                        return bytes;
                    }
                }
            }
            embedded.to_vec()
        };

        Self {
            raw_spaa: load_or_default("spaa_alert.wav", EMBED_SPAA_WAV),
            raw_cas: load_or_default("cas_nuke_alert.wav", EMBED_CAS_WAV),
            raw_revenge: load_or_default("revenge_alert.wav", EMBED_REVENGE_WAV),
            playback_buffers: [Vec::with_capacity(32_768), Vec::with_capacity(32_768)],
            active_slot: 0,
            last_played_at: None,
            custom_wav_cache: HashMap::with_capacity(4),
            media_player: None,
            com_initialized: false,
        }
    }

    /// Triggers an alert sound using its individual `sound_path` and `volume`.
    /// When `is_test == true`, bypasses the 900ms cooldown so pressing «ТЕСТ» always plays immediately.
    pub fn trigger_rule(
        &mut self,
        cue: SoundCueKind,
        sound_path: &str,
        volume: f32,
        is_test: bool,
    ) {
        let vol = volume.clamp(0.0, 1.0);
        if vol <= 0.005 {
            return;
        }

        let now = Instant::now();
        if !is_test {
            if let Some((prev_time, prev_kind)) = self.last_played_at {
                if now.duration_since(prev_time) < Duration::from_millis(900)
                    && cue.priority() <= prev_kind.priority()
                {
                    return;
                }
            }
        }
        self.last_played_at = Some((now, cue));

        let trimmed = sound_path.trim();
        if let Some(builtin_cue) = resolve_builtin_cue(cue, trimmed) {
            self.pause_media_player();
            self.play_builtin_wav(builtin_cue, vol);
            return;
        }

        // Custom file path (`.wav` / `.mp3` / `.ogg`):
        let path = Path::new(trimmed);
        if !path.is_file() {
            // Graceful fallback to built-in cue if user moved/deleted their custom file
            self.pause_media_player();
            self.play_builtin_wav(cue, vol);
            return;
        }

        let is_wav_ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("wav"))
            .unwrap_or(false);

        if is_wav_ext {
            let mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
            let cache_hit = self
                .custom_wav_cache
                .get(trimmed)
                .map(|(cached_mtime, _)| *cached_mtime == mtime)
                .unwrap_or(false);
            if !cache_hit {
                if let Ok(bytes) = fs::read(path) {
                    if is_pcm16_wav(&bytes) {
                        if self.custom_wav_cache.len() >= 8 {
                            self.custom_wav_cache.clear();
                        }
                        self.custom_wav_cache
                            .insert(trimmed.to_string(), (mtime, bytes));
                    }
                }
            }
            if let Some((_, cached_bytes)) = self.custom_wav_cache.get(trimmed).cloned() {
                self.pause_media_player();
                self.play_pcm16_bytes(&cached_bytes, vol);
                return;
            }
        }

        // Play `.mp3` / `.ogg` / non-PCM16 `.wav` via Windows Media Foundation (WinRT MediaPlayer)
        if !self.play_via_media_player(trimmed, vol) {
            self.play_builtin_wav(cue, vol);
        }
    }

    fn play_builtin_wav(&mut self, cue: SoundCueKind, vol: f32) {
        self.active_slot ^= 1;
        let src = match cue {
            SoundCueKind::SpaaDetected => &self.raw_spaa,
            SoundCueKind::CasOrNukeDetected => &self.raw_cas,
            SoundCueKind::RevengeThreat => &self.raw_revenge,
        };
        let out_buf = &mut self.playback_buffers[self.active_slot];
        scale_wav_pcm16(src, vol, out_buf);

        unsafe {
            let ptr = PCWSTR(out_buf.as_ptr() as *const u16);
            let _ = PlaySoundW(ptr, None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
        }
    }

    fn play_pcm16_bytes(&mut self, wav_bytes: &[u8], vol: f32) {
        self.active_slot ^= 1;
        let out_buf = &mut self.playback_buffers[self.active_slot];
        scale_wav_pcm16(wav_bytes, vol, out_buf);

        unsafe {
            let ptr = PCWSTR(out_buf.as_ptr() as *const u16);
            let _ = PlaySoundW(ptr, None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
        }
    }

    fn pause_media_player(&self) {
        if let Some(player) = &self.media_player {
            let _ = player.Pause();
        }
    }

    fn ensure_media_player(&mut self) -> Option<&MediaPlayer> {
        if !self.com_initialized {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            self.com_initialized = true;
        }
        if self.media_player.is_none() {
            if let Ok(player) = MediaPlayer::new() {
                let _ = player.SetAutoPlay(false);
                self.media_player = Some(player);
            }
        }
        self.media_player.as_ref()
    }

    fn play_via_media_player(&mut self, path_str: &str, vol: f32) -> bool {
        // Stop any fading-out PlaySoundW WAV cleanly before starting custom media file
        unsafe {
            let _ = PlaySoundW(PCWSTR::null(), None, SND_ASYNC);
        }

        // WinRT StorageFile::GetFileFromPathAsync strictly requires backslashes on Windows
        let normalized_path = path_str.replace('/', "\\");
        let hpath = HSTRING::from(normalized_path);
        let Ok(op) = StorageFile::GetFileFromPathAsync(&hpath) else {
            return false;
        };
        let Ok(file) = op.get() else {
            return false;
        };
        let Ok(source) = MediaSource::CreateFromStorageFile(&file) else {
            return false;
        };

        let Some(player) = self.ensure_media_player() else {
            return false;
        };
        let _ = player.Pause();
        if player.SetVolume(vol.clamp(0.0, 1.0) as f64).is_err() {
            return false;
        }
        if player.SetSource(&source).is_err() {
            return false;
        }
        player.Play().is_ok()
    }
}

fn resolve_builtin_cue(default_cue: SoundCueKind, sound_path: &str) -> Option<SoundCueKind> {
    if sound_path.is_empty() {
        return Some(default_cue);
    }
    match sound_path {
        BUILTIN_SPAA => Some(SoundCueKind::SpaaDetected),
        BUILTIN_CAS => Some(SoundCueKind::CasOrNukeDetected),
        BUILTIN_REVENGE => Some(SoundCueKind::RevengeThreat),
        _ => None,
    }
}

/// Checks whether `bytes` is a standard uncompressed 16-bit PCM RIFF/WAVE file suitable for fast
/// zero-latency in-memory `PlaySoundW` volume scaling.
pub fn is_pcm16_wav(bytes: &[u8]) -> bool {
    if bytes.len() <= 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return false;
    }
    let mut i = 12usize;
    let mut fmt_ok = false;
    let mut has_data = false;
    while i + 8 <= bytes.len() {
        let chunk_id = &bytes[i..i + 4];
        let chunk_sz =
            u32::from_le_bytes([bytes[i + 4], bytes[i + 5], bytes[i + 6], bytes[i + 7]]) as usize;
        if chunk_id == b"fmt " && i + 24 <= bytes.len() && chunk_sz >= 16 {
            let audio_format = u16::from_le_bytes([bytes[i + 8], bytes[i + 9]]);
            let bits_per_sample = u16::from_le_bytes([bytes[i + 22], bytes[i + 23]]);
            fmt_ok = audio_format == 1 && bits_per_sample == 16;
        } else if chunk_id == b"data" && chunk_sz > 0 {
            has_data = true;
        }
        // Chunks in RIFF are word-aligned (padded to even byte count)
        let padded = chunk_sz + (chunk_sz & 1);
        let next = i.saturating_add(8).saturating_add(padded);
        if next <= i {
            break;
        }
        i = next;
    }
    fmt_ok && has_data
}

fn scale_wav_pcm16(wav: &[u8], volume: f32, out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(wav);
    if out.len() <= 44 || (volume - 1.0).abs() < 0.01 {
        return;
    }

    let mut data_offset = 44usize;
    let mut data_end = out.len();
    let mut i = 12usize;
    while i + 8 <= out.len() {
        let chunk_id = &out[i..i + 4];
        let chunk_sz = u32::from_le_bytes([out[i + 4], out[i + 5], out[i + 6], out[i + 7]]) as usize;
        if chunk_id == b"data" {
            data_offset = i + 8;
            data_end = (data_offset.saturating_add(chunk_sz)).min(out.len());
            break;
        }
        let padded = chunk_sz + (chunk_sz & 1);
        let next = i.saturating_add(8).saturating_add(padded);
        if next <= i {
            break;
        }
        i = next;
    }

    if data_offset >= data_end {
        return;
    }

    for sample_bytes in out[data_offset..data_end].chunks_exact_mut(2) {
        let s = i16::from_le_bytes([sample_bytes[0], sample_bytes[1]]);
        let scaled = ((s as f32) * volume).clamp(-32767.0, 32767.0) as i16;
        let le = scaled.to_le_bytes();
        sample_bytes[0] = le[0];
        sample_bytes[1] = le[1];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_wavs_are_valid_pcm16() {
        assert!(is_pcm16_wav(EMBED_SPAA_WAV));
        assert!(is_pcm16_wav(EMBED_CAS_WAV));
        assert!(is_pcm16_wav(EMBED_REVENGE_WAV));
        assert!(!is_pcm16_wav(b"not a wav file"));
    }

    #[test]
    fn builtin_cycling_and_display_names_work() {
        assert_eq!(
            sound_display_name(SoundCueKind::SpaaDetected, ""),
            "Стандартный"
        );
        assert_eq!(
            sound_display_name(SoundCueKind::SpaaDetected, BUILTIN_CAS),
            "Встроенный: Авиация"
        );
        assert_eq!(
            sound_display_name(SoundCueKind::SpaaDetected, r"C:\Sounds\siren.ogg"),
            "siren.ogg"
        );

        let step1 = next_builtin_sound(SoundCueKind::SpaaDetected, "");
        assert_eq!(step1, BUILTIN_CAS);
        let step2 = next_builtin_sound(SoundCueKind::SpaaDetected, &step1);
        assert_eq!(step2, BUILTIN_REVENGE);
        let step3 = next_builtin_sound(SoundCueKind::SpaaDetected, &step2);
        assert_eq!(step3, "");
    }
}
