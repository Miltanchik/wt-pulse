pub mod loadout_db;
pub mod vehicle_db;

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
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
            config_schema: 2,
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
            sound_volume: 0.60,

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

    pub fn load() -> Self {
        let path = Self::config_file_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<Self>(&raw) {
                // Migrate v1 opaque card default (`0.86`) to v2 pure transparent (`0.0`)
                if cfg.config_schema < 2 {
                    cfg.config_schema = 2;
                    cfg.opacity = 0.0;
                    let _ = cfg.save();
                }
                cfg.clamp_values();
                return cfg;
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
        fs::write(&tmp_path, serialized)?;
        fs::rename(&tmp_path, &final_path)?;
        Ok(())
    }

    pub fn clamp_values(&mut self) {
        self.opacity = self.opacity.clamp(0.0, 0.92);
        self.ui_scale = self.ui_scale.clamp(0.75, 1.60);
        self.sound_volume = self.sound_volume.clamp(0.0, 1.0);
        self.revenge_min_secs = self.revenge_min_secs.clamp(5, 45);
        self.revenge_max_secs = self.revenge_max_secs.clamp(30, 180);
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
