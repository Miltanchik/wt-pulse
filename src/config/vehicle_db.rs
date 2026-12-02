use crate::config::AppConfig;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_SPAA_JSON: &str = include_str!("../../data/spaa_db.json");
const DEFAULT_CAS_NUKE_JSON: &str = include_str!("../../data/cas_nuke_db.json");
const DEFAULT_LOCALE_JSON: &str = include_str!("../../data/locale_patterns.json");
const DEFAULT_SCORING_JSON: &str = include_str!("../../data/scoring_rules.json");

/// Context hint extracted from kill-feed verbs (`сбил` / `shot down` → `Air`, `потопил` / `sunk` → `Naval`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VehicleDomainHint {
    Air,
    Ground,
    Naval,
}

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

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
struct SpaaFileSchema {
    version: String,
    description: String,
    exact_vehicles: Vec<String>,
    substring_keywords: Vec<String>,
}

impl Default for SpaaFileSchema {
    fn default() -> Self {
        Self {
            version: String::new(),
            description: String::new(),
            exact_vehicles: Vec::new(),
            substring_keywords: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
struct CasNukeFileSchema {
    version: String,
    description: String,
    nuke_carriers: Vec<String>,
    dangerous_cas: Vec<String>,
    atgm_helicopters: Vec<String>,
    general_air_keywords: Vec<String>,
}

impl Default for CasNukeFileSchema {
    fn default() -> Self {
        Self {
            version: String::new(),
            description: String::new(),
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
    spaa_keywords: Vec<String>,

    /// Explicit non-`☢` nuke-only vehicle aliases (e.g. `B-29A-BN`).
    /// All `☢`-prefixed carriers are matched deterministically before stripping `☢`.
    nuke_exact: HashSet<String>,
    cas_exact: HashSet<String>,
    heli_exact: HashSet<String>,
    general_air_keywords: Vec<String>,

    pub locale: LocalePatterns,
    pub scoring: ScoringRules,
}

impl TacticalDatabase {
    pub fn data_dir() -> PathBuf {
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

    /// Loads embedded defaults directly without touching disk (ideal for deterministic unit tests).
    #[cfg(test)]
    pub fn load_embedded_defaults() -> Self {
        let spaa_schema: SpaaFileSchema =
            serde_json::from_str(DEFAULT_SPAA_JSON).expect("embedded spaa_db.json valid");
        let cas_schema: CasNukeFileSchema =
            serde_json::from_str(DEFAULT_CAS_NUKE_JSON).expect("embedded cas_nuke_db.json valid");
        let locale = LocalePatterns::default();
        let scoring: ScoringRules =
            serde_json::from_str(DEFAULT_SCORING_JSON).expect("embedded scoring_rules.json valid");
        Self::from_schemas(spaa_schema, cas_schema, locale, scoring)
    }

    pub fn load_from_dir(dir: &Path) -> Self {
        let _ = Self::ensure_seeded(dir);

        let builtin_spaa: SpaaFileSchema =
            serde_json::from_str(DEFAULT_SPAA_JSON).unwrap_or_default();
        let spaa_path = dir.join("spaa_db.json");
        let spaa_schema = load_or_upgrade_spaa(&spaa_path, &builtin_spaa);

        let builtin_cas: CasNukeFileSchema =
            serde_json::from_str(DEFAULT_CAS_NUKE_JSON).unwrap_or_default();
        let cas_path = dir.join("cas_nuke_db.json");
        let cas_schema = load_or_upgrade_cas(&cas_path, &builtin_cas);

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

        Self::from_schemas(spaa_schema, cas_schema, locale, scoring)
    }

    fn from_schemas(
        spaa_schema: SpaaFileSchema,
        cas_schema: CasNukeFileSchema,
        locale: LocalePatterns,
        scoring: ScoringRules,
    ) -> Self {
        let mut spaa_exact = HashSet::with_capacity(spaa_schema.exact_vehicles.len() * 2);
        for raw in &spaa_schema.exact_vehicles {
            insert_dual_keys(&mut spaa_exact, raw);
        }

        let spaa_keywords = collect_safe_keywords(&spaa_schema.substring_keywords, true);

        // CRITICAL: Never strip `☢` from `☢F-16A` / `☢Su-24M` into `nuke_exact`,
        // otherwise ordinary non-nuke CAS aircraft would be misclassified as `NukeCarrier`!
        let mut nuke_exact = HashSet::new();
        for raw in &cas_schema.nuke_carriers {
            if !raw.contains('☢') {
                insert_dual_keys(&mut nuke_exact, raw);
            }
        }

        let mut cas_exact = HashSet::with_capacity(cas_schema.dangerous_cas.len() * 2);
        for raw in &cas_schema.dangerous_cas {
            insert_dual_keys(&mut cas_exact, raw);
        }

        let mut heli_exact = HashSet::with_capacity(cas_schema.atgm_helicopters.len() * 2);
        for raw in &cas_schema.atgm_helicopters {
            insert_dual_keys(&mut heli_exact, raw);
        }

        let general_air_keywords = collect_safe_keywords(&cas_schema.general_air_keywords, false);

        Self {
            spaa_exact,
            spaa_keywords,
            nuke_exact,
            cas_exact,
            heli_exact,
            general_air_keywords,
            locale,
            scoring,
        }
    }

    /// Classifies a vehicle name with no external verb context.
    pub fn classify(&self, vehicle_name: &str) -> ThreatCategory {
        self.classify_with_hint(vehicle_name, None)
    }

    /// Classifies a vehicle name with optional kill-feed verb context (`сбил` / `shot down` → `Air`, etc.).
    ///
    /// Guarantees:
    /// - `hint == Some(VehicleDomainHint::Air)` NEVER returns `Ground` or `Spaa`.
    /// - Soviet SPGs (`СУ-76`, `СУ-85`, `СУ-100`, `СУ-122`, `СУ-152`, `ИСУ-152`, `АСУ-57`, `АСУ-85`)
    ///   and tanks (`Tiger`, `AMX-30`, `Ariete`, `OF-40`, `Sherman Firefly`, `Ka-Mi`, `T-26`) are
    ///   strictly `Ground` unless explicitly in SPAA DB (`AMX-30 DCA`) or proven `Air` by kill verb.
    /// - Aircraft (`AD-2`, `AD-4`, `AM-1`, `F-16C`, `Su-25`, `Ka-52`) NEVER leak into `Spaa`.
    pub fn classify_with_hint(
        &self,
        vehicle_name: &str,
        hint: Option<VehicleDomainHint>,
    ) -> ThreatCategory {
        // 0. Deterministic War Thunder Ground RB nuclear carrier check:
        // Every `_killstreak` nuke plane in `units.csv` contains `☢` (U+2622).
        if vehicle_name.contains('☢') {
            return ThreatCategory::NukeCarrier;
        }

        let key = normalize_vehicle_key(vehicle_name);
        if key.is_empty() {
            return if hint == Some(VehicleDomainHint::Air) {
                ThreatCategory::StandardAir
            } else {
                ThreatCategory::Ground
            };
        }
        let latin = to_latin_folded_key(&key);

        // 1. Explicit non-prefixed nuke-only carrier alias (e.g. `B-29A-BN`)
        if self.nuke_exact.contains(&key) || self.nuke_exact.contains(&latin) {
            return ThreatCategory::NukeCarrier;
        }

        // 2. Kill-feed verb guaranteed AIR (`сбил` / `shot down` / `покинул самолёт` / `разбился`):
        //    NEVER classify as SPAA or Ground! Resolve specific air tier or fallback to StandardAir.
        if hint == Some(VehicleDomainHint::Air) {
            if self.heli_exact.contains(&key) || self.heli_exact.contains(&latin) {
                return ThreatCategory::AtgmHeli;
            }
            if self.cas_exact.contains(&key) || self.cas_exact.contains(&latin) {
                return ThreatCategory::DangerousCas;
            }
            return ThreatCategory::StandardAir;
        }

        // 3. Exact SPAA dictionary (highest precision — handles `AMX-30 DCA`, `M16 MGMC`, `2С6`, `Панцирь-С1`, `ADATS`, `M163`)
        if self.spaa_exact.contains(&key) || self.spaa_exact.contains(&latin) {
            return ThreatCategory::Spaa;
        }

        // 4. Exact ATGM Helicopters (`Ка-52`, `Ka-50`, `AH-64D`, `Ми-28НМ`, etc.)
        if self.heli_exact.contains(&key) || self.heli_exact.contains(&latin) {
            return ThreatCategory::AtgmHeli;
        }

        // 5. Exact Dangerous CAS aircraft (`Су-25`, `Su-25K`, `F-16C`, `A-10C`, `AMX`, etc.)
        if self.cas_exact.contains(&key) || self.cas_exact.contains(&latin) {
            return ThreatCategory::DangerousCas;
        }

        // 6. Strict word-bounded SPAA keywords (never matches aircraft like `AD-4`, `AD-2`, `AM-1`, `F-16C`)
        if hint != Some(VehicleDomainHint::Naval)
            && self
                .spaa_keywords
                .iter()
                .any(|kw| matches_word_bounded(&key, kw) || matches_word_bounded(&latin, kw))
        {
            return ThreatCategory::Spaa;
        }

        // 7. Explicit ground disambiguation guard: known tanks / SPGs / IFVs whose designations
        //    share prefixes with aircraft MUST stay `Ground`.
        if hint == Some(VehicleDomainHint::Ground)
            || hint == Some(VehicleDomainHint::Naval)
            || is_explicit_ground_vehicle(&latin)
        {
            return ThreatCategory::Ground;
        }

        // 8. Strict word-bounded general aircraft/helicopter match (`AD-4`, `Bf 109`, `Su-27`, `MiG-21`, etc.)
        if self
            .general_air_keywords
            .iter()
            .any(|kw| matches_word_bounded(&key, kw) || matches_word_bounded(&latin, kw))
        {
            return ThreatCategory::StandardAir;
        }

        ThreatCategory::Ground
    }
}

/// Inserts both the normalized key and its Cyrillic→Latin folded canonical form into `set`.
fn insert_dual_keys(set: &mut HashSet<String>, raw: &str) {
    let key = normalize_vehicle_key(raw);
    if key.is_empty() {
        return;
    }
    let latin = to_latin_folded_key(&key);
    set.insert(key);
    if !latin.is_empty() {
        set.insert(latin);
    }
}

/// Rejects dangerous short or ambiguous tokens even if loaded from an older custom user JSON.
fn is_forbidden_greedy_keyword(kw_latin: &str, is_spaa: bool) -> bool {
    let char_len = kw_latin.chars().count();
    if char_len < 3 {
        return true;
    }
    if is_spaa {
        matches!(
            kw_latin,
            "ad" | "aa" | "sam" | "m16" | "m42" | "m19" | "2s" | "2c" | "zsu" | "amx"
        )
    } else {
        matches!(
            kw_latin,
            "su-"
                | "su"
                | "ka-"
                | "ka"
                | "mi-"
                | "mi"
                | "la-"
                | "la"
                | "pe-"
                | "pe"
                | "tu-"
                | "tu"
                | "il-"
                | "il"
                | "ki-"
                | "ah-"
                | "uh-"
                | "oh-"
                | "mh-"
                | "t-2"
                | "f-4"
                | "f-5"
                | "a-4"
                | "a-6"
                | "a-7"
                | "amx"
                | "tiger"
                | "ariete"
                | "firefly"
                | "jaguar"
                | "lynx"
        )
    }
}

fn collect_safe_keywords(raw_list: &[String], is_spaa: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(raw_list.len());
    let mut seen = HashSet::with_capacity(raw_list.len());
    for raw in raw_list {
        let key = normalize_vehicle_key(raw);
        let latin = to_latin_folded_key(&key);
        if key.is_empty() || is_forbidden_greedy_keyword(&latin, is_spaa) {
            continue;
        }
        if seen.insert(latin.clone()) {
            out.push(latin);
        }
        if seen.insert(key.clone()) {
            out.push(key);
        }
    }
    out
}

/// Strict boundary-aware token match (prevents `f-4` matching `of-40`, `ad` matching `adats`,
/// `f-1` matching `f-16`, `su-2` matching `su-25`, etc.).
pub fn matches_word_bounded(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }

    let needle_starts_alnum = needle
        .chars()
        .next()
        .map(|c| c.is_alphanumeric())
        .unwrap_or(false);
    let needle_last = needle.chars().next_back();
    let needle_ends_digit = needle_last.map(|c| c.is_ascii_digit()).unwrap_or(false);
    let needle_ends_alpha = needle_last.map(|c| c.is_alphabetic()).unwrap_or(false);

    let mut search_from = 0usize;
    while let Some(rel_idx) = haystack[search_from..].find(needle) {
        let start = search_from + rel_idx;
        let end = start + needle.len();

        let left_ok = if !needle_starts_alnum || start == 0 {
            true
        } else {
            let prev = haystack[..start].chars().next_back().unwrap();
            !prev.is_alphanumeric() && prev != '-' && prev != '/'
        };

        let right_ok = if end == haystack.len() {
            true
        } else {
            let next = haystack[end..].chars().next().unwrap();
            if needle_ends_digit {
                // `su-25` matches `su-25k` / `su-25sm3`, NOT `su-250`; `f-1` does NOT match `f-16`!
                !next.is_ascii_digit()
            } else if needle_ends_alpha {
                // `gepard` matches `gepard 1a2`, `adats` matches `adats (m113)`, NOT `gepardx`
                !next.is_alphanumeric()
            } else {
                true
            }
        };

        if left_ok && right_ok {
            return true;
        }

        // Advance safely by 1 Unicode char from `start`
        let step = haystack[start..]
            .chars()
            .next()
            .map(|c| c.len_utf8())
            .unwrap_or(1);
        search_from = start + step;
    }
    false
}

/// Deterministic ground-vehicle guard for designations that share prefixes/names with aircraft.
fn is_explicit_ground_vehicle(latin: &str) -> bool {
    // 1. Soviet/Russian SPGs & airborne tank destroyers: SU-5/57/76/85/100/122/152, ISU-*, ASU-*
    const GROUND_PREFIXES: &[&str] = &[
        "su-5", "su-57", "su-76", "su-85", "su-100", "su-122", "su-152",
        "isu-", "asu-", "ka-mi", "ka-chi",
        "t-26", "t-28", "t-29", "bt-2", "of-40",
        "amx-10", "amx-13", "amx-30", "amx-32", "amx-40", "amx-50", "amx m4",
        "tiger h1", "tiger e", "tiger ii", "tiger (", "king tiger", "jagdtiger", "sturmtiger",
        "sherman firefly", "firefly ic", "firefly vc",
        "kf41", "ebrc jaguar", "jaguar 1", "jaguar 2",
        "ariete (p)", "ariete pso", "ariete amv", "ariete certo", "c1 ariete",
    ];
    if latin == "ariete" {
        return true;
    }
    GROUND_PREFIXES
        .iter()
        .any(|p| matches_word_bounded(latin, p))
}

fn load_or_upgrade_spaa(path: &Path, builtin: &SpaaFileSchema) -> SpaaFileSchema {
    let raw = match fs::read_to_string(path) {
        Ok(r) => r,
        Err(_) => return builtin.clone(),
    };
    let parsed: SpaaFileSchema = match serde_json::from_str(&raw) {
        Ok(p) => p,
        Err(_) => return builtin.clone(),
    };

    if parsed.version.as_str() < builtin.version.as_str() {
        // Auto-upgrade legacy DB while preserving any custom exact vehicles added by the user
        let _ = fs::write(path.with_extension("json.bak"), &raw);
        let mut upgraded = builtin.clone();
        let builtin_exact_norm: HashSet<String> = upgraded
            .exact_vehicles
            .iter()
            .map(|s| normalize_vehicle_key(s))
            .collect();
        for user_veh in &parsed.exact_vehicles {
            let norm = normalize_vehicle_key(user_veh);
            // Skip known non-SPAA entries removed in 2026.12.1
            if !norm.is_empty()
                && !builtin_exact_norm.contains(&norm)
                && norm != "wiesel 1a4"
                && norm != "luchs a2"
            {
                upgraded.exact_vehicles.push(user_veh.clone());
            }
        }
        if let Ok(json) = serde_json::to_string_pretty(&upgraded) {
            let _ = fs::write(path, json);
        }
        return upgraded;
    }

    parsed
}

fn load_or_upgrade_cas(path: &Path, builtin: &CasNukeFileSchema) -> CasNukeFileSchema {
    let raw = match fs::read_to_string(path) {
        Ok(r) => r,
        Err(_) => return builtin.clone(),
    };
    let parsed: CasNukeFileSchema = match serde_json::from_str(&raw) {
        Ok(p) => p,
        Err(_) => return builtin.clone(),
    };

    if parsed.version.as_str() < builtin.version.as_str() {
        // Auto-upgrade legacy DB (purges greedy broken short keywords like `su-`, `tiger`, `amx`, `ariete`)
        // while keeping any custom user exact CAS / helicopter entries.
        let _ = fs::write(path.with_extension("json.bak"), &raw);
        let mut upgraded = builtin.clone();
        let mut cas_seen: HashSet<String> = upgraded
            .dangerous_cas
            .iter()
            .map(|s| normalize_vehicle_key(s))
            .collect();
        for v in &parsed.dangerous_cas {
            let k = normalize_vehicle_key(v);
            if !k.is_empty() && cas_seen.insert(k) {
                upgraded.dangerous_cas.push(v.clone());
            }
        }
        let mut heli_seen: HashSet<String> = upgraded
            .atgm_helicopters
            .iter()
            .map(|s| normalize_vehicle_key(s))
            .collect();
        for v in &parsed.atgm_helicopters {
            let k = normalize_vehicle_key(v);
            if !k.is_empty() && heli_seen.insert(k) {
                upgraded.atgm_helicopters.push(v.clone());
            }
        }
        if let Ok(json) = serde_json::to_string_pretty(&upgraded) {
            let _ = fs::write(path, json);
        }
        return upgraded;
    }

    parsed
}

#[inline]
fn is_nation_or_format_glyph(c: char) -> bool {
    let code = c as u32;
    c == '☢'
        || matches!(
            code,
            0x00AD
                | 0x061C
                | 0x180E
                | 0x200B..=0x200F
                | 0x202A..=0x202E
                | 0x2060..=0x206F
                | 0x22E0
                | 0x2400..=0x2426
                | 0x2580..=0x25FF
                | 0x2600..=0x27BF
                | 0xE000..=0xF8FF
                | 0xFEFF
        )
}

/// Normalizes a raw War Thunder vehicle label:
/// strips nation subtree symbols (`▀`, `▂`, `▄`, `␗`, `◄`, `◊`, `▅`, `▃`, `◡`, `☢`, PUA glyphs),
/// normalizes dashes/quotes/whitespace, and converts to lowercase.
pub fn normalize_vehicle_key(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for c in raw.chars() {
        if is_nation_or_format_glyph(c) {
            continue;
        }
        match c {
            '\u{00A0}' | '\u{202F}' | '\u{3000}' | '«' | '»' | '"' => cleaned.push(' '),
            '‐' | '‑' | '‒' | '–' | '—' => cleaned.push('-'),
            other => cleaned.push(other),
        }
    }

    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Deterministic Cyrillic → Latin folding for War Thunder vehicle designations so RU and EN
/// client strings (`Су-25К` / `Su-25K`, `2С6` / `2S6`, `Ка-52` / `Ka-52`, `Панцирь-С1` / `Pantsir-S1`,
/// `СУ-100` / `SU-100`, `Т-80БВМ` / `T-80BVM`, `ЗСУ-23-4` / `ZSU-23-4`) match identically.
pub fn to_latin_folded_key(normalized_lc: &str) -> String {
    let mut out = String::with_capacity(normalized_lc.len() + 8);
    let mut chars = normalized_lc.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            'а' => out.push('a'),
            'б' => out.push('b'),
            'в' => out.push('v'),
            'г' => out.push('g'),
            'д' => out.push('d'),
            'е' | 'ё' => out.push('e'),
            'ж' => out.push_str("zh"),
            'з' => out.push('z'),
            'и' | 'й' => out.push('i'),
            'к' => out.push('k'),
            'л' => out.push('l'),
            'м' => out.push('m'),
            'н' => out.push('n'),
            'о' => out.push('o'),
            'п' => out.push('p'),
            'р' => out.push('r'),
            'с' => out.push('s'),
            'т' => out.push('t'),
            'у' => out.push('u'),
            'ф' => out.push('f'),
            'х' => out.push('h'),
            'ц' => out.push_str("ts"),
            'ч' => out.push_str("ch"),
            'ш' => out.push_str("sh"),
            'щ' => out.push_str("shch"),
            'ъ' | 'ь' => {}
            'ы' => out.push('y'),
            'э' => out.push('e'),
            'ю' => out.push_str("yu"),
            'я' => out.push_str("ya"),
            'ö' => out.push('o'),
            'ü' => out.push('u'),
            'ä' => out.push('a'),
            other => out.push(other),
        }
    }
    // Common Russian→English transliteration aliases in WT vehicle names
    out.replace("pantsir", "pantsir")
        .replace("pancyr", "pantsir")
        .replace("enisei", "yenisei")
        .replace("yak-", "yak-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_all_disputed_vehicles_accurately() {
        let db = TacticalDatabase::load_embedded_defaults();

        let cases: &[(&str, ThreatCategory)] = &[
            // Required 14 disputed test cases from technical audit:
            ("СУ-100", ThreatCategory::Ground),
            ("СУ-152", ThreatCategory::Ground),
            ("Су-25", ThreatCategory::DangerousCas),
            ("AD-4", ThreatCategory::StandardAir),
            ("ADATS", ThreatCategory::Spaa),
            ("F-16C", ThreatCategory::DangerousCas),
            ("M16 MGMC", ThreatCategory::Spaa),
            ("M1A2", ThreatCategory::Ground),
            ("Т-80БВМ", ThreatCategory::Ground),
            ("Ка-52", ThreatCategory::AtgmHeli),
            ("2С6", ThreatCategory::Spaa),
            ("Панцирь-С1", ThreatCategory::Spaa),
            ("▂Su-25K", ThreatCategory::DangerousCas),
            ("▀M163", ThreatCategory::Spaa),
            // Additional tricky regressions caught in audit:
            ("СУ-76М", ThreatCategory::Ground),
            ("СУ-85", ThreatCategory::Ground),
            ("СУ-122", ThreatCategory::Ground),
            ("ИСУ-152", ThreatCategory::Ground),
            ("АСУ-57", ThreatCategory::Ground),
            ("АСУ-85", ThreatCategory::Ground),
            ("SU-100P", ThreatCategory::Ground),
            ("Tiger II (H)", ThreatCategory::Ground),
            ("AMX-30", ThreatCategory::Ground),
            ("AMX-30 DCA", ThreatCategory::Spaa),
            ("Ariete PSO", ThreatCategory::Ground),
            ("OF-40 Mk.2A", ThreatCategory::Ground),
            ("Sherman Firefly", ThreatCategory::Ground),
            ("Ka-Mi", ThreatCategory::Ground),
            ("T-26", ThreatCategory::Ground),
            ("KF41 Lynx", ThreatCategory::Ground),
            ("AD-2", ThreatCategory::StandardAir),
            ("AM-1", ThreatCategory::StandardAir),
            ("▂Су-25К", ThreatCategory::DangerousCas),
            ("F-16A", ThreatCategory::DangerousCas),
            ("☢F-16A", ThreatCategory::NukeCarrier),
            ("☢Su-24M", ThreatCategory::NukeCarrier),
            ("Su-24M", ThreatCategory::DangerousCas),
            ("ЗСУ-23-4", ThreatCategory::Spaa),
            ("␗ZSU-23-4", ThreatCategory::Spaa),
            ("◊LAV-AD", ThreatCategory::Spaa),
            ("◄Gepard", ThreatCategory::Spaa),
            ("◡AH-64D", ThreatCategory::AtgmHeli),
        ];

        for &(name, expected) in cases {
            let actual = db.classify(name);
            assert_eq!(
                actual, expected,
                "Misclassified vehicle `{}`: expected {:?}, got {:?} (norm=`{}`, latin=`{}`)",
                name,
                expected,
                actual,
                normalize_vehicle_key(name),
                to_latin_folded_key(&normalize_vehicle_key(name))
            );
        }
    }

    #[test]
    fn air_verb_context_guarantees_aviation_and_never_spaa_or_ground() {
        let db = TacticalDatabase::load_embedded_defaults();

        // Unknown brand-new aircraft shot down (`сбил` / `shot down`) -> guaranteed StandardAir
        assert_eq!(
            db.classify_with_hint("ExperimentalJet-99", Some(VehicleDomainHint::Air)),
            ThreatCategory::StandardAir
        );
        // Even if a vehicle shares a name with SPAA/Ground, `shot down` forces Air!
        assert_eq!(
            db.classify_with_hint("ADATS", Some(VehicleDomainHint::Air)),
            ThreatCategory::StandardAir
        );
        // Known CAS/Heli shot down preserves its high-priority air category
        assert_eq!(
            db.classify_with_hint("Су-25СМ3", Some(VehicleDomainHint::Air)),
            ThreatCategory::DangerousCas
        );
        assert_eq!(
            db.classify_with_hint("Ка-52", Some(VehicleDomainHint::Air)),
            ThreatCategory::AtgmHeli
        );
    }
}
