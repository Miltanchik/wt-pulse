use crate::config::AppConfig;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_SPAA_JSON: &str = include_str!("../../data/spaa_db.json");
const DEFAULT_CAS_NUKE_JSON: &str = include_str!("../../data/cas_nuke_db.json");
const DEFAULT_LOCALE_JSON: &str = include_str!("../../data/locale_patterns.json");
const DEFAULT_SCORING_JSON: &str = include_str!("../../data/scoring_rules.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ThreatCategory {
    /// Carrier of nuclear ordnance (Highest air priority, Gold/Orange highlight)
    NukeCarrier,
    /// SPAA / SAM anti-air threat (Red highlight)
    Spaa,
    /// Guided-munition CAS aircraft (Orange highlight)
    DangerousCas,
    /// ATGM Attack Helicopter (Orange/Yellow highlight)
    AtgmHeli,
    /// Standard aircraft or helicopter (Used for Revenge Kill air-spawn detection)
    StandardAir,
    /// Ground tank / IFV / naval / unknown vehicle
    Ground,
}

impl ThreatCategory {
    pub fn is_air(&self) -> bool {
        matches!(
            self,
            ThreatCategory::NukeCarrier
                | ThreatCategory::DangerousCas
                | ThreatCategory::AtgmHeli
                | ThreatCategory::StandardAir
        )
    }

    pub fn is_high_priority_cas_or_nuke(&self) -> bool {
        matches!(
            self,
            ThreatCategory::NukeCarrier | ThreatCategory::DangerousCas | ThreatCategory::AtgmHeli
        )
    }

    pub fn sort_rank(&self) -> u8 {
        match self {
            ThreatCategory::NukeCarrier => 0,
            ThreatCategory::Spaa => 1,
            ThreatCategory::DangerousCas => 2,
            ThreatCategory::AtgmHeli => 3,
            ThreatCategory::StandardAir => 4,
            ThreatCategory::Ground => 5,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
struct SpaaFileSchema {
    exact_vehicles: Vec<String>,
    substring_keywords: Vec<String>,
}

impl Default for SpaaFileSchema {
    fn default() -> Self {
        Self {
            exact_vehicles: Vec::new(),
            substring_keywords: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
struct CasNukeFileSchema {
    nuke_carriers: Vec<String>,
    dangerous_cas: Vec<String>,
    atgm_helicopters: Vec<String>,
    general_air_keywords: Vec<String>,
}

impl Default for CasNukeFileSchema {
    fn default() -> Self {
        Self {
            nuke_carriers: Vec::new(),
            dangerous_cas: Vec::new(),
            atgm_helicopters: Vec::new(),
            general_air_keywords: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalePatterns {
    #[serde(default)]
    pub kill_verbs: Vec<String>,
    #[serde(default)]
    pub direct_assist_keywords: Vec<String>,
    #[serde(default)]
    pub damage_assist_verbs: Vec<String>,
    #[serde(default)]
    pub self_death_suffixes: Vec<String>,
    #[serde(default)]
    pub ai_killed_prefixes: Vec<String>,
    #[serde(default)]
    pub capture_keywords: Vec<String>,
    #[serde(default)]
    pub disconnect_suffixes: Vec<String>,
    #[serde(default)]
    pub award_verbs: Vec<String>,
}

impl Default for LocalePatterns {
    fn default() -> Self {
        serde_json::from_str(DEFAULT_LOCALE_JSON).expect("embedded locale_patterns.json valid")
    }
}

impl LocalePatterns {
    /// Merges any newly added built-in verbs into an older user `locale_patterns.json`.
    pub fn merge_missing_defaults(&mut self) {
        let builtin = Self::default();
        merge_vec(&mut self.kill_verbs, &builtin.kill_verbs);
        merge_vec(&mut self.direct_assist_keywords, &builtin.direct_assist_keywords);
        merge_vec(&mut self.damage_assist_verbs, &builtin.damage_assist_verbs);
        merge_vec(&mut self.self_death_suffixes, &builtin.self_death_suffixes);
        merge_vec(&mut self.ai_killed_prefixes, &builtin.ai_killed_prefixes);
        merge_vec(&mut self.capture_keywords, &builtin.capture_keywords);
        merge_vec(&mut self.disconnect_suffixes, &builtin.disconnect_suffixes);
        merge_vec(&mut self.award_verbs, &builtin.award_verbs);
    }
}

fn merge_vec(target: &mut Vec<String>, defaults: &[String]) {
    for item in defaults {
        if !target.iter().any(|x| x == item) {
            target.push(item.clone());
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct ScoringRules {
    pub kill_points: u32,
    pub air_kill_points: u32,
    pub assist_points: u32,
    pub crit_hit_points: u32,
    pub death_points: u32,
    pub assist_window_secs: u64,
}

impl Default for ScoringRules {
    fn default() -> Self {
        Self {
            kill_points: 200,
            air_kill_points: 240,
            assist_points: 90,
            crit_hit_points: 45,
            death_points: 30,
            assist_window_secs: 90,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TacticalDatabase {
    spaa_exact: HashSet<String>,
    spaa_substrings: Vec<String>,

    nuke_exact: HashSet<String>,
    cas_exact: HashSet<String>,
    heli_exact: HashSet<String>,
    general_air_substrings: Vec<String>,

    pub locale: LocalePatterns,
    pub scoring: ScoringRules,
}

impl TacticalDatabase {
    pub fn data_dir() -> PathBuf {
        // Prefer portable `./data` next to executable if writable/present, else `%APPDATA%\WTPulse\data`
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(exe_dir) = exe_path.parent() {
                let local_data = exe_dir.join("data");
                if local_data.join("spaa_db.json").exists() {
                    // Ensure AppData copy also exists for user customization across updates
                    let appdata_data = AppConfig::app_data_dir().join("data");
                    let _ = Self::ensure_seeded(&appdata_data);
                    return appdata_data;
                }
            }
        }
        let appdata_data = AppConfig::app_data_dir().join("data");
        let _ = Self::ensure_seeded(&appdata_data);
        appdata_data
    }

    pub fn ensure_seeded(dir: &Path) -> std::io::Result<()> {
        fs::create_dir_all(dir)?;
        let files = [
            ("spaa_db.json", DEFAULT_SPAA_JSON),
            ("cas_nuke_db.json", DEFAULT_CAS_NUKE_JSON),
            ("locale_patterns.json", DEFAULT_LOCALE_JSON),
            ("scoring_rules.json", DEFAULT_SCORING_JSON),
        ];
        for (filename, content) in files {
            let target = dir.join(filename);
            if !target.exists() {
                fs::write(target, content)?;
            }
        }
        Ok(())
    }

    pub fn load() -> Self {
        let dir = Self::data_dir();
        Self::load_from_dir(&dir)
    }

    pub fn load_from_dir(dir: &Path) -> Self {
        let _ = Self::ensure_seeded(dir);

        let spaa_raw = fs::read_to_string(dir.join("spaa_db.json"))
            .unwrap_or_else(|_| DEFAULT_SPAA_JSON.to_string());
        let spaa_schema: SpaaFileSchema = serde_json::from_str(&spaa_raw)
            .or_else(|_| serde_json::from_str(DEFAULT_SPAA_JSON))
            .unwrap_or_default();

        let cas_raw = fs::read_to_string(dir.join("cas_nuke_db.json"))
            .unwrap_or_else(|_| DEFAULT_CAS_NUKE_JSON.to_string());
        let cas_schema: CasNukeFileSchema = serde_json::from_str(&cas_raw)
            .or_else(|_| serde_json::from_str(DEFAULT_CAS_NUKE_JSON))
            .unwrap_or_default();

        let locale_raw = fs::read_to_string(dir.join("locale_patterns.json"))
            .unwrap_or_else(|_| DEFAULT_LOCALE_JSON.to_string());
        let mut locale: LocalePatterns = serde_json::from_str(&locale_raw)
            .or_else(|_| serde_json::from_str(DEFAULT_LOCALE_JSON))
            .unwrap_or_default();
        locale.merge_missing_defaults();

        let scoring_raw = fs::read_to_string(dir.join("scoring_rules.json"))
            .unwrap_or_else(|_| DEFAULT_SCORING_JSON.to_string());
        let scoring: ScoringRules = serde_json::from_str(&scoring_raw)
            .or_else(|_| serde_json::from_str(DEFAULT_SCORING_JSON))
            .unwrap_or_default();

        let norm = |s: &str| normalize_vehicle_key(s);

        Self {
            spaa_exact: spaa_schema.exact_vehicles.iter().map(|s| norm(s)).collect(),
            spaa_substrings: spaa_schema
                .substring_keywords
                .iter()
                .map(|s| norm(s))
                .filter(|s| !s.is_empty())
                .collect(),
            nuke_exact: cas_schema.nuke_carriers.iter().map(|s| norm(s)).collect(),
            cas_exact: cas_schema.dangerous_cas.iter().map(|s| norm(s)).collect(),
            heli_exact: cas_schema
                .atgm_helicopters
                .iter()
                .map(|s| norm(s))
                .collect(),
            general_air_substrings: cas_schema
                .general_air_keywords
                .iter()
                .map(|s| norm(s))
                .filter(|s| !s.is_empty())
                .collect(),
            locale,
            scoring,
        }
    }

    pub fn classify(&self, vehicle_name: &str) -> ThreatCategory {
        // 0. Deterministic War Thunder Ground RB nuclear carrier check:
        // Every `_killstreak` nuke plane in `units.csv` begins with `☢` (U+2622).
        if vehicle_name.contains('☢') {
            return ThreatCategory::NukeCarrier;
        }

        let key = normalize_vehicle_key(vehicle_name);
        if key.is_empty() {
            return ThreatCategory::Ground;
        }

        // 1. SPAA exact or substring
        if self.spaa_exact.contains(&key)
            || self.spaa_substrings.iter().any(|kw| key.contains(kw))
        {
            return ThreatCategory::Spaa;
        }

        // 2. Explicit non-prefixed nuke carrier aliases (e.g. B-29A-BN)
        if self.nuke_exact.contains(&key) {
            return ThreatCategory::NukeCarrier;
        }

        // 3. ATGM Helicopters
        if self.heli_exact.contains(&key) {
            return ThreatCategory::AtgmHeli;
        }

        // 4. High-threat CAS aircraft
        if self.cas_exact.contains(&key) {
            return ThreatCategory::DangerousCas;
        }

        // 5. Any other fixed-wing aircraft or helicopter (for Revenge Alert tracking)
        if self
            .general_air_substrings
            .iter()
            .any(|kw| key.contains(kw))
        {
            return ThreatCategory::StandardAir;
        }

        ThreatCategory::Ground
    }
}

pub fn normalize_vehicle_key(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_start_matches(|c: char| {
            // Strip War Thunder nation subtree roundel glyphs & radiation prefix after checking it
            c == '☢'
                || matches!(
                    c as u32,
                    0x22E0
                        | 0x2417
                        | 0x2419
                        | 0x2420
                        | 0x2580..=0x2588
                        | 0x25C4
                        | 0x25C6
                        | 0x25CA..=0x25D8
                        | 0x25E1..=0x25E5
                        | 0xF000..=0xF8FF
                )
        });

    trimmed
        .chars()
        .map(|c| match c {
            '\u{00A0}' | '«' | '»' | '"' => ' ',
            '‐' | '‑' | '‒' | '–' | '—' => '-',
            other => other,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
