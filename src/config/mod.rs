pub mod loadout_db;
pub mod vehicle_db;

use crate::audio::cues::SoundCueKind;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

pub const DEFAULT_SPAA_COLOR: [u8; 3] = [255, 59, 48];
pub const DEFAULT_CAS_NUKE_COLOR: [u8; 3] = [255, 145, 0];
pub const DEFAULT_REVENGE_COLOR: [u8; 3] = [255, 196, 0];

pub const ALERT_COLOR_PALETTE: [[u8; 3]; 7] = [
    [255, 59, 48],  // Red (SPAA default)
    [255, 145, 0],  // Orange (CAS/Nuke default)
    [255, 196, 0],  // Amber (Revenge default)
    [52, 211, 105], // Emerald
    [64, 196, 255], // Cyan
    [180, 110, 255], // Violet
    [255, 90, 165], // Pink
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertRuleConfig {
    /// Master switch for this alert feature (visual highlight/badge in the overlay)
    pub enabled: bool,
    /// Separate sound switch for this alert (dimmed/disabled when `enabled == false`)
    pub sound_enabled: bool,
    /// `""` = default built-in cue for this alert; `"builtin:spaa" | "builtin:cas" | "builtin:revenge"` = built-in preset;
    /// or full path to a custom `.wav` / `.mp3` / `.ogg` file.
    pub sound_path: String,
    /// Individual volume for this alert (0.0 ..= 1.0)
    pub volume: f32,
    /// Highlight accent RGB color `[r, g, b]` in the Enemy Roster widget
    pub color: [u8; 3],
}

impl Default for AlertRuleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            sound_enabled: true,
            sound_path: String::new(),
            volume: 0.70,
            color: DEFAULT_SPAA_COLOR,
        }
    }
}

impl AlertRuleConfig {
    pub fn default_spaa() -> Self {
        Self {
            enabled: true,
            sound_enabled: true,
            sound_path: String::new(),
            volume: 0.70,
            color: DEFAULT_SPAA_COLOR,
        }
    }

    pub fn default_cas_nuke() -> Self {
        Self {
            enabled: true,
            sound_enabled: true,
            sound_path: String::new(),
            volume: 0.75,
            color: DEFAULT_CAS_NUKE_COLOR,
        }
    }

    pub fn default_revenge() -> Self {
        Self {
            enabled: true,
            sound_enabled: true,
            sound_path: String::new(),
            volume: 0.80,
            color: DEFAULT_REVENGE_COLOR,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HotkeyBinding {
    /// Win32 MOD_* flags: MOD_ALT=0x0001, MOD_CONTROL=0x0002, MOD_SHIFT=0x0004
    pub modifiers: u32,
    /// Win32 Virtual-Key code (e.g. VK_F1 = 0x70, VK_F2 = 0x71)
    pub vk: u32,
}

impl HotkeyBinding {
    pub fn format_label(&self) -> String {
        let mut parts = Vec::with_capacity(4);
        if self.modifiers & 0x0002 != 0 {
            parts.push("Ctrl".to_string());
        }
        if self.modifiers & 0x0001 != 0 {
            parts.push("Alt".to_string());
        }
        if self.modifiers & 0x0004 != 0 {
            parts.push("Shift".to_string());
        }
        parts.push(vk_to_name(self.vk));
        parts.join(" + ")
    }
}

pub fn vk_to_name(vk: u32) -> String {
    match vk {
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x30..=0x39 => format!("{}", (vk as u8) as char),
        0x41..=0x5A => format!("{}", (vk as u8) as char),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        0x24 => "Home".to_string(),
        0x23 => "End".to_string(),
        0x21 => "PgUp".to_string(),
        0x22 => "PgDn".to_string(),
        0xC0 => "`".to_string(),
        0xBD => "-".to_string(),
        0xBB => "=".to_string(),
        0xDC => "\\".to_string(),
        0x09 => "Tab".to_string(),
        0x20 => "Space".to_string(),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x6A => "Num*".to_string(),
        0x6B => "Num+".to_string(),
        0x6D => "Num-".to_string(),
        _ => format!("VK_{:02X}", vk),
    }
}

fn legacy_config_schema() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Missing `config_schema` in legacy v1 JSON deserializes as `1` so v1→v2→v3 migrations run cleanly.
    #[serde(default = "legacy_config_schema")]
    pub config_schema: u32,
    pub player_nickname: String,
    /// Background container alpha: `0.0` = 100% pure transparent HUD (default)
    pub opacity: f32,
    pub ui_scale: f32,

    pub show_enemy_roster: bool,
    pub show_dead_enemies: bool,
    pub show_allies_in_roster: bool,
    pub show_kda_hud: bool,
    pub show_session_stats: bool,
    pub show_tactical_hud: bool,
    pub enable_screen_ocr: bool,
    pub auto_hide_in_hangar: bool,

    pub sound_enabled: bool,
    pub sound_spaa: bool,
    pub sound_cas_nuke: bool,
    pub sound_revenge: bool,
    pub sound_volume: f32,

    #[serde(default = "AlertRuleConfig::default_spaa")]
    pub alert_spaa: AlertRuleConfig,
    #[serde(default = "AlertRuleConfig::default_cas_nuke")]
    pub alert_cas_nuke: AlertRuleConfig,
    #[serde(default = "AlertRuleConfig::default_revenge")]
    pub alert_revenge: AlertRuleConfig,

    pub revenge_min_secs: u64,
    pub revenge_max_secs: u64,

    pub hotkey_toggle_visible: HotkeyBinding,
    pub hotkey_toggle_lock: HotkeyBinding,

    pub pos_kda_hud: (f32, f32),
    pub pos_session_stats: (f32, f32),
    pub pos_enemy_roster: (f32, f32),
    pub pos_tactical_hud: (f32, f32),
    pub pos_settings_panel: (f32, f32),
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            config_schema: 3,
            player_nickname: String::new(),
            opacity: 0.0, // Pure transparent frameless background by default
            ui_scale: 1.00,

            show_enemy_roster: true,
            show_dead_enemies: true,
            show_allies_in_roster: false,
            show_kda_hud: true,
            show_session_stats: true,
            show_tactical_hud: true,
            enable_screen_ocr: true,
            auto_hide_in_hangar: false,

            sound_enabled: true,
            sound_spaa: true,
            sound_cas_nuke: true,
            sound_revenge: true,
            sound_volume: 1.00,

            alert_spaa: AlertRuleConfig::default_spaa(),
            alert_cas_nuke: AlertRuleConfig::default_cas_nuke(),
            alert_revenge: AlertRuleConfig::default_revenge(),

            revenge_min_secs: 15,
            revenge_max_secs: 90,

            // Alt + F1: Show/Hide Overlay
            hotkey_toggle_visible: HotkeyBinding {
                modifiers: 0x0001,
                vk: 0x70,
            },
            // Alt + F2: Lock/Unlock Edit Mode & Settings
            hotkey_toggle_lock: HotkeyBinding {
                modifiers: 0x0001,
                vk: 0x71,
            },

            pos_kda_hud: (0.012, 0.045),
            pos_session_stats: (0.012, 0.110),
            pos_enemy_roster: (0.012, 0.178),
            pos_tactical_hud: (0.710, 0.045),
            pos_settings_panel: (0.330, 0.150),
        }
    }
}

impl AppConfig {
    pub fn app_data_dir() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA") {
            PathBuf::from(appdata).join("WTPulse")
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join("WTPulseData")
        }
    }

    pub fn config_file_path() -> PathBuf {
        Self::app_data_dir().join("config.json")
    }

    pub fn session_file_path() -> PathBuf {
        Self::app_data_dir().join("session.json")
    }

    pub fn alert_rule(&self, cue: SoundCueKind) -> &AlertRuleConfig {
        match cue {
            SoundCueKind::SpaaDetected => &self.alert_spaa,
            SoundCueKind::CasOrNukeDetected => &self.alert_cas_nuke,
            SoundCueKind::RevengeThreat => &self.alert_revenge,
        }
    }

    pub fn alert_rule_mut(&mut self, cue: SoundCueKind) -> &mut AlertRuleConfig {
        match cue {
            SoundCueKind::SpaaDetected => &mut self.alert_spaa,
            SoundCueKind::CasOrNukeDetected => &mut self.alert_cas_nuke,
            SoundCueKind::RevengeThreat => &mut self.alert_revenge,
        }
    }

    pub fn migrate_if_needed(&mut self) -> bool {
        let mut migrated = false;
        // Migrate v1 opaque card default (`0.86`) to v2 pure transparent (`0.0`)
        if self.config_schema < 2 {
            self.config_schema = 2;
            self.opacity = 0.0;
            migrated = true;
        }
        // Migrate v2 flat sound toggles into v3 per-alert rules while preserving user preferences
        if self.config_schema < 3 {
            let legacy_vol = self.sound_volume.clamp(0.0, 1.0);
            self.alert_spaa.enabled = true;
            self.alert_spaa.sound_enabled = self.sound_spaa;
            self.alert_spaa.volume = legacy_vol;

            self.alert_cas_nuke.enabled = true;
            self.alert_cas_nuke.sound_enabled = self.sound_cas_nuke;
            self.alert_cas_nuke.volume = legacy_vol;

            self.alert_revenge.enabled = true;
            self.alert_revenge.sound_enabled = self.sound_revenge;
            self.alert_revenge.volume = legacy_vol;

            // Master volume now acts as global scale (100% by default so individual volumes match legacy level)
            self.sound_volume = 1.0;
            self.config_schema = 3;
            migrated = true;
        }
        migrated
    }

    pub fn load() -> Self {
        let path = Self::config_file_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            match serde_json::from_str::<Self>(&raw) {
                Ok(mut cfg) => {
                    let migrated = cfg.migrate_if_needed();
                    cfg.clamp_values();
                    if migrated {
                        let _ = cfg.save();
                    }
                    return cfg;
                }
                Err(_) if !raw.trim().is_empty() => {
                    let _ = fs::copy(&path, path.with_extension("json.corrupt.bak"));
                }
                Err(_) => {}
            }
        }
        let default_cfg = Self::default();
        let _ = default_cfg.save();
        default_cfg
    }

    pub fn save(&self) -> std::io::Result<()> {
        let dir = Self::app_data_dir();
        fs::create_dir_all(&dir)?;
        let tmp_path = dir.join("config.json.tmp");
        let final_path = dir.join("config.json");
        let serialized = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(&tmp_path, &serialized)?;
        if fs::rename(&tmp_path, &final_path).is_err() {
            fs::write(&final_path, &serialized)?;
            let _ = fs::remove_file(&tmp_path);
        }
        Ok(())
    }

    pub fn clamp_values(&mut self) {
        self.opacity = self.opacity.clamp(0.0, 0.92);
        self.ui_scale = self.ui_scale.clamp(0.75, 1.60);
        self.sound_volume = self.sound_volume.clamp(0.0, 1.0);
        self.alert_spaa.volume = self.alert_spaa.volume.clamp(0.0, 1.0);
        self.alert_cas_nuke.volume = self.alert_cas_nuke.volume.clamp(0.0, 1.0);
        self.alert_revenge.volume = self.alert_revenge.volume.clamp(0.0, 1.0);
        self.sound_spaa = self.alert_spaa.enabled && self.alert_spaa.sound_enabled;
        self.sound_cas_nuke = self.alert_cas_nuke.enabled && self.alert_cas_nuke.sound_enabled;
        self.sound_revenge = self.alert_revenge.enabled && self.alert_revenge.sound_enabled;
        self.revenge_min_secs = self.revenge_min_secs.clamp(5, 45);
        self.revenge_max_secs = self
            .revenge_max_secs
            .clamp(30, 180)
            .max(self.revenge_min_secs + 10);
        self.pos_kda_hud.0 = self.pos_kda_hud.0.clamp(0.0, 0.94);
        self.pos_kda_hud.1 = self.pos_kda_hud.1.clamp(0.0, 0.94);
        self.pos_session_stats.0 = self.pos_session_stats.0.clamp(0.0, 0.94);
        self.pos_session_stats.1 = self.pos_session_stats.1.clamp(0.0, 0.94);
        self.pos_enemy_roster.0 = self.pos_enemy_roster.0.clamp(0.0, 0.94);
        self.pos_enemy_roster.1 = self.pos_enemy_roster.1.clamp(0.0, 0.94);
        self.pos_tactical_hud.0 = self.pos_tactical_hud.0.clamp(0.0, 0.94);
        self.pos_tactical_hud.1 = self.pos_tactical_hud.1.clamp(0.0, 0.94);
        self.pos_settings_panel.0 = self.pos_settings_panel.0.clamp(0.02, 0.85);
        self.pos_settings_panel.1 = self.pos_settings_panel.1.clamp(0.02, 0.85);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_v2_config_to_v3_alert_rules_without_losing_user_settings() {
        let v2_json = r#"{
            "config_schema": 2,
            "player_nickname": "Miltunya",
            "opacity": 0.15,
            "ui_scale": 1.1,
            "sound_enabled": true,
            "sound_spaa": true,
            "sound_cas_nuke": false,
            "sound_revenge": true,
            "sound_volume": 0.48
        }"#;

        let mut cfg: AppConfig = serde_json::from_str(v2_json).expect("v2 parse");
        assert!(cfg.migrate_if_needed());
        cfg.clamp_values();

        assert_eq!(cfg.config_schema, 3);
        assert_eq!(cfg.player_nickname, "Miltunya");
        assert!((cfg.opacity - 0.15).abs() < 1e-5);
        assert!(cfg.alert_spaa.enabled);
        assert!(cfg.alert_spaa.sound_enabled);
        assert!((cfg.alert_spaa.volume - 0.48).abs() < 1e-5);
        assert_eq!(cfg.alert_spaa.color, DEFAULT_SPAA_COLOR);

        assert!(cfg.alert_cas_nuke.enabled);
        assert!(!cfg.alert_cas_nuke.sound_enabled);
        assert!((cfg.alert_cas_nuke.volume - 0.48).abs() < 1e-5);
        assert_eq!(cfg.alert_cas_nuke.color, DEFAULT_CAS_NUKE_COLOR);

        assert!(cfg.alert_revenge.enabled);
        assert!(cfg.alert_revenge.sound_enabled);
        assert_eq!(cfg.alert_revenge.color, DEFAULT_REVENGE_COLOR);
        assert!((cfg.sound_volume - 1.0).abs() < 1e-5);
    }

    #[test]
    fn round_trips_v3_per_alert_settings() {
        let mut cfg = AppConfig::default();
        cfg.alert_spaa.enabled = true;
        cfg.alert_spaa.sound_enabled = false;
        cfg.alert_spaa.sound_path = r"C:\Audio\custom_alarm.mp3".to_string();
        cfg.alert_spaa.volume = 0.85;
        cfg.alert_spaa.color = [64, 196, 255];

        let json = serde_json::to_string_pretty(&cfg).expect("serialize");
        let mut loaded: AppConfig = serde_json::from_str(&json).expect("deserialize");
        assert!(!loaded.migrate_if_needed());
        loaded.clamp_values();

        assert_eq!(loaded.alert_spaa, cfg.alert_spaa);
        assert_eq!(loaded.alert_cas_nuke, cfg.alert_cas_nuke);
        assert_eq!(loaded.alert_revenge, cfg.alert_revenge);
    }
}
