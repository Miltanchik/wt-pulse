use crate::config::vehicle_db::{normalize_vehicle_key, TacticalDatabase};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

const DEFAULT_LOADOUT_PRESETS_JSON: &str = include_str!("../../data/loadout_presets.json");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoadoutPreset {
    pub name: String,
    pub role: String,
    pub is_primary_strike: bool,
    pub is_min_sp: bool,
    pub available_at_match_start: bool,
    pub summary: String,
}

impl Default for LoadoutPreset {
    fn default() -> Self {
        Self {
            name: String::new(),
            role: String::new(),
            is_primary_strike: false,
            is_min_sp: false,
            available_at_match_start: false,
            summary: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VehicleLoadoutProfile {
    pub canonical_name: String,
    pub class: String,
    pub aliases: Vec<String>,
    pub has_pure_air_preset: bool,
    pub pure_air_preset_name: Option<String>,
    pub primary_strike_preset_name: Option<String>,
    pub manual_strip_advice: Option<String>,
    pub presets: Vec<LoadoutPreset>,
}

impl Default for VehicleLoadoutProfile {
    fn default() -> Self {
        Self {
            canonical_name: String::new(),
            class: String::new(),
            aliases: Vec::new(),
            has_pure_air_preset: false,
            pure_air_preset_name: None,
            primary_strike_preset_name: None,
            manual_strip_advice: None,
            presets: Vec::new(),
        }
    }
}

impl VehicleLoadoutProfile {
    pub fn cheap_preset(&self) -> Option<&LoadoutPreset> {
        self.presets.iter().find(|p| p.is_min_sp)
    }

    pub fn primary_strike_preset(&self) -> Option<&LoadoutPreset> {
        self.presets.iter().find(|p| p.is_primary_strike)
    }

    pub fn is_helicopter(&self) -> bool {
        let cls = self.class.to_lowercase();
        cls.contains("вертол") || cls.contains("heli")
    }

    /// Detects a specific preset mentioned in OCR text (e.g. "Набор №1", "С-8КО", "Вихрь", "Х-31П").
    pub fn match_preset_in_text(&self, raw_text: &str) -> Option<&LoadoutPreset> {
        let norm = normalize_match_text(raw_text);
        if norm.is_empty() {
            return None;
        }
        // Check specific weapon keywords first so "Х-31П", "Вихрь", "С-8КО" match reliably
        for preset in &self.presets {
            let p_norm = normalize_match_text(&preset.name);
            if !p_norm.is_empty() && norm.contains(&p_norm) {
                return Some(preset);
            }
            if p_norm.contains("вихрь") && (norm.contains("вихр") || norm.contains("9к127") || norm.contains("vikhr")) {
                return Some(preset);
            }
            if p_norm.contains("с-8ко") && (norm.contains("с-8") || norm.contains("s-8") || norm.contains("с8ко")) {
                return Some(preset);
            }
            if p_norm.contains("х-31п") && (norm.contains("х-31") || norm.contains("kh-31") || norm.contains("л-112")) {
                return Some(preset);
            }
            // Match "набор №N" / "набор N" / "preset N"
            if let Some(num) = extract_preset_number(&p_norm) {
                let ru_a = format!("набор №{}", num);
                let ru_b = format!("набор {}", num);
                let ru_c = format!("№{}", num);
                let en_a = format!("preset {}", num);
                if norm.contains(&ru_a) || norm.contains(&ru_b) || norm.contains(&ru_c) || norm.contains(&en_a) {
                    return Some(preset);
                }
            }
        }
        None
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct LoadoutFileSchema {
    vehicles: Vec<VehicleLoadoutProfile>,
}

/// Permanent user loadout presets database (never wiped by match reset commands).
#[derive(Debug, Clone)]
pub struct LoadoutDatabase {
    pub profiles: Vec<VehicleLoadoutProfile>,
}

impl LoadoutDatabase {
    pub fn load() -> Self {
        let dir = TacticalDatabase::data_dir();
        Self::load_from_dir(&dir)
    }

    pub fn load_from_dir(dir: &Path) -> Self {
        let target = dir.join("loadout_presets.json");
        if !target.exists() {
            let _ = fs::create_dir_all(dir);
            let _ = fs::write(&target, DEFAULT_LOADOUT_PRESETS_JSON);
        }

        let raw = fs::read_to_string(&target)
            .unwrap_or_else(|_| DEFAULT_LOADOUT_PRESETS_JSON.to_string());
        let mut parsed: LoadoutFileSchema = serde_json::from_str(&raw)
            .or_else(|_| serde_json::from_str(DEFAULT_LOADOUT_PRESETS_JSON))
            .unwrap_or_default();

        // Always guarantee built-in permanent profiles remain intact even if user file is partial
        let defaults: LoadoutFileSchema = serde_json::from_str(DEFAULT_LOADOUT_PRESETS_JSON)
            .expect("embedded loadout_presets.json must be valid");
        for def in defaults.vehicles {
            let def_key = normalize_vehicle_key(&def.canonical_name);
            if !parsed
                .vehicles
                .iter()
                .any(|v| normalize_vehicle_key(&v.canonical_name) == def_key)
            {
                parsed.vehicles.push(def);
            }
        }

        Self {
            profiles: parsed.vehicles,
        }
    }

    /// Finds a matching user vehicle profile from either an in-game name, OCR string, or `/indicators` internal ID.
    /// Orders checks from most specific alias to least specific so `Су-30МК2 AMV`, `Su-30MKK`, and `Су-30СМ2` never collide.
    pub fn find_vehicle(&self, raw_vehicle_name: &str) -> Option<&VehicleLoadoutProfile> {
        let key = normalize_vehicle_key(raw_vehicle_name);
        if key.is_empty() {
            return None;
        }
        let compact = compact_alnum(&key);

        let mut best: Option<(usize, &VehicleLoadoutProfile)> = None;
        for profile in &self.profiles {
            let canon_key = normalize_vehicle_key(&profile.canonical_name);
            if key == canon_key || compact == compact_alnum(&canon_key) {
                return Some(profile);
            }
            for alias in &profile.aliases {
                let a_key = normalize_vehicle_key(alias);
                if a_key.is_empty() {
                    continue;
                }
                let a_compact = compact_alnum(&a_key);
                if key == a_key || compact == a_compact {
                    return Some(profile);
                }
                if key.contains(&a_key) || (!a_compact.is_empty() && compact.contains(&a_compact)) {
                    let score = a_compact.len();
                    if best.map(|(s, _)| score > s).unwrap_or(true) {
                        best = Some((score, profile));
                    }
                }
            }
        }

        best.map(|(_, p)| p)
    }
}

fn normalize_match_text(s: &str) -> String {
    s.to_lowercase()
        .replace('ё', "е")
        .replace('#', "№")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn compact_alnum(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn extract_preset_number(norm: &str) -> Option<u32> {
    if let Some(idx) = norm.find('№') {
        let digits: String = norm[idx + '№'.len_utf8()..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        return digits.parse::<u32>().ok();
    }
    None
}
