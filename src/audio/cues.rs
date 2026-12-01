use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

const EMBED_SPAA_WAV: &[u8] = include_bytes!("../../assets/sounds/spaa_alert.wav");
const EMBED_CAS_WAV: &[u8] = include_bytes!("../../assets/sounds/cas_nuke_alert.wav");
const EMBED_REVENGE_WAV: &[u8] = include_bytes!("../../assets/sounds/revenge_alert.wav");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
}

pub struct SoundEngine {
    raw_spaa: Vec<u8>,
    raw_cas: Vec<u8>,
    raw_revenge: Vec<u8>,
    /// Double-buffered pinned WAV buffers so we never call synchronous `PlaySoundW(NULL)` stop!
    playback_buffers: [Vec<u8>; 2],
    active_slot: usize,
    last_played_at: Option<(Instant, SoundCueKind)>,
}

impl SoundEngine {
    pub fn new(custom_sounds_dir: Option<&Path>) -> Self {
        let load_or_default = |name: &str, embedded: &[u8]| -> Vec<u8> {
            if let Some(dir) = custom_sounds_dir {
                let candidate = dir.join(name);
                if let Ok(bytes) = fs::read(&candidate) {
                    if bytes.len() > 44 && &bytes[0..4] == b"RIFF" {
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
        }
    }

    pub fn trigger(&mut self, cue: SoundCueKind, volume: f32) {
        let vol = volume.clamp(0.0, 1.0);
        if vol <= 0.01 {
            return;
        }

        let now = Instant::now();
        if let Some((prev_time, prev_kind)) = self.last_played_at {
            if now.duration_since(prev_time) < Duration::from_millis(900)
                && cue.priority() <= prev_kind.priority()
            {
                return;
            }
        }

        let src = match cue {
            SoundCueKind::SpaaDetected => &self.raw_spaa,
            SoundCueKind::CasOrNukeDetected => &self.raw_cas,
            SoundCueKind::RevengeThreat => &self.raw_revenge,
        };

        // Swap to the alternate buffer so any fading-out previous buffer remains untouched in RAM
        self.active_slot ^= 1;
        let out_buf = &mut self.playback_buffers[self.active_slot];
        scale_wav_pcm16(src, vol, out_buf);
        self.last_played_at = Some((now, cue));

        unsafe {
            let ptr = PCWSTR(out_buf.as_ptr() as *const u16);
            let _ = PlaySoundW(ptr, None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
        }
    }
}

fn scale_wav_pcm16(wav: &[u8], volume: f32, out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(wav);
    if out.len() <= 44 || (volume - 1.0).abs() < 0.01 {
        return;
    }

    let mut data_offset = 44usize;
    let mut i = 12usize;
    while i + 8 <= out.len() {
        let chunk_id = &out[i..i + 4];
        let chunk_sz = u32::from_le_bytes([out[i + 4], out[i + 5], out[i + 6], out[i + 7]]) as usize;
        if chunk_id == b"data" {
            data_offset = i + 8;
            break;
        }
        i = i.saturating_add(8).saturating_add(chunk_sz);
    }

    for sample_bytes in out[data_offset..].chunks_exact_mut(2) {
        let s = i16::from_le_bytes([sample_bytes[0], sample_bytes[1]]);
        let scaled = ((s as f32) * volume).clamp(-32767.0, 32767.0) as i16;
        let le = scaled.to_le_bytes();
        sample_bytes[0] = le[0];
        sample_bytes[1] = le[1];
    }
}
