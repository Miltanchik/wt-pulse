use crate::config::loadout_db::{LoadoutDatabase, VehicleLoadoutProfile};
use crate::config::vehicle_db::{normalize_vehicle_key, TacticalDatabase, ThreatCategory};
use crate::domain::parser::normalize_player_identity;
use std::collections::HashSet;

pub const RESET_CONFIRMATION_MSG: &str =
    "Память боя очищена. База пресетов сохранена. Готов к новому матчу.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VehicleClass {
    MbtMedium,
    LightTank,
    Spaa,
    Fighter,
    Attacker,
    Bomber,
    Helicopter,
    Unknown,
}

impl VehicleClass {
    pub fn label_ru(self) -> &'static str {
        match self {
            VehicleClass::MbtMedium => "ОБТ / Средний танк",
            VehicleClass::LightTank => "Лёгкий танк",
            VehicleClass::Spaa => "ЗСУ",
            VehicleClass::Fighter => "Истребитель",
            VehicleClass::Attacker => "Штурмовик",
            VehicleClass::Bomber => "Бомбардировщик",
            VehicleClass::Helicopter => "Ударный вертолёт",
            VehicleClass::Unknown => "Техника",
        }
    }

    /// Scout "Airstrike" SP discount applies to fixed-wing aircraft, NOT helicopters.
    pub fn is_fixed_wing_aircraft(self) -> bool {
        matches!(
            self,
            VehicleClass::Fighter | VehicleClass::Attacker | VehicleClass::Bomber
        )
    }

    pub fn is_helicopter(self) -> bool {
        self == VehicleClass::Helicopter
    }

    pub fn is_air(self) -> bool {
        self.is_fixed_wing_aircraft() || self.is_helicopter()
    }

    /// Separate penalty buckets for ground classes, fighters, attackers/bombers, and helicopters.
    pub fn penalty_bucket(self) -> u8 {
        match self {
            VehicleClass::MbtMedium => 1,
            VehicleClass::LightTank => 2,
            VehicleClass::Spaa => 3,
            VehicleClass::Fighter => 4,
            VehicleClass::Attacker => 5,
            VehicleClass::Bomber => 6,
            VehicleClass::Helicopter => 7,
            VehicleClass::Unknown => 0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SpawnScreenObservation {
    pub sp_balance: Option<u32>,
    pub selected_vehicle: Option<String>,
    pub selected_cost_sp: Option<u32>,
    pub cost_is_red: bool,
    pub has_backup_badge: bool,
    pub detected_preset_text: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TabScoreboardObservation {
    pub eliminated_enemies: Vec<String>,
    pub eliminated_allies: Vec<String>,
    pub alive_enemy_names: Vec<String>,
    pub alive_ally_names: Vec<String>,
    pub alive_enemies_seen: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SpawnLogEntry {
    pub vehicle_name: String,
    pub vehicle_key: String,
    pub class: VehicleClass,
    pub used_backup: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct TacticalSnapshot {
    pub sp_balance: Option<u32>,
    pub selected_vehicle: String,
    pub selected_class: String,
    pub loadout_line: String,
    pub price_modifiers_line: String,
    pub deduction_sp: Option<u32>,
    pub outcome_text: String,
    pub is_insufficient: bool,
    pub tab_seen: bool,
    pub eliminated_enemies: Vec<String>,
    pub eliminated_allies: Vec<String>,
    pub alive_enemies_estimate: Option<usize>,
    pub tactical_advice: String,
    pub scout_airstrike_active: bool,
    pub spawn_count: usize,
}

/// Stateful per-match tactical engine (SP balance, vehicle spawn log, class penalties,
/// backups, LT scouting/Airstrike discount, Tab eliminated players, and permanent loadout advice).
///
/// Critical invariants:
/// - Never overwrites exact screen-read SP costs with calculated multipliers.
/// - Never clears or mutates the permanent `LoadoutDatabase`.
/// - Never wipes match memory mid-battle unless explicitly reset or entering a new match.
pub struct TacticalAdvisor {
    sp_balance: Option<u32>,
    selected_vehicle: Option<String>,
    selected_class: VehicleClass,
    selected_cost_sp: Option<u32>,
    cost_is_red: bool,
    has_backup_badge: bool,
    detected_preset_text: Option<String>,

    /// Tracked price drops per aircraft key to confirm Airstrike discount in real time
    min_seen_aircraft_sp: Option<u32>,
    aircraft_price_dropped_after_scout: bool,

    /// Spawn history for the current match only
    spawn_log: Vec<SpawnLogEntry>,
    last_active_vehicle_key: Option<String>,

    /// Scouting / Airstrike status
    played_scout_lt_or_uav: bool,
    scout_events_count: u32,

    /// Deduplicated Tab eliminated players for the current match
    tab_seen: bool,
    eliminated_enemy_keys: HashSet<String>,
    eliminated_enemies: Vec<String>,
    eliminated_ally_keys: HashSet<String>,
    eliminated_allies: Vec<String>,
    alive_enemies_from_tab: Option<usize>,
}

impl Default for TacticalAdvisor {
    fn default() -> Self {
        Self::new()
    }
}

impl TacticalAdvisor {
    pub fn new() -> Self {
        Self {
            sp_balance: None,
            selected_vehicle: None,
            selected_class: VehicleClass::Unknown,
            selected_cost_sp: None,
            cost_is_red: false,
            has_backup_badge: false,
            detected_preset_text: None,
            min_seen_aircraft_sp: None,
            aircraft_price_dropped_after_scout: false,
            spawn_log: Vec::with_capacity(8),
            last_active_vehicle_key: None,
            played_scout_lt_or_uav: false,
            scout_events_count: 0,
            tab_seen: false,
            eliminated_enemy_keys: HashSet::with_capacity(16),
            eliminated_enemies: Vec::with_capacity(16),
            eliminated_ally_keys: HashSet::with_capacity(16),
            eliminated_allies: Vec::with_capacity(16),
            alive_enemies_from_tab: None,
        }
    }

    /// Manual ("Новый бой" / "Сброс" / "Reset") or new-match reset.
    /// Clears ONLY per-match tactical memory; permanent loadout database is NEVER touched.
    pub fn reset_match_memory(&mut self) -> &'static str {
        self.sp_balance = None;
        self.selected_vehicle = None;
        self.selected_class = VehicleClass::Unknown;
        self.selected_cost_sp = None;
        self.cost_is_red = false;
        self.has_backup_badge = false;
        self.detected_preset_text = None;
        self.min_seen_aircraft_sp = None;
        self.aircraft_price_dropped_after_scout = false;
        self.spawn_log.clear();
        self.last_active_vehicle_key = None;
        self.played_scout_lt_or_uav = false;
        self.scout_events_count = 0;
        self.tab_seen = false;
        self.eliminated_enemy_keys.clear();
        self.eliminated_enemies.clear();
        self.eliminated_ally_keys.clear();
        self.eliminated_allies.clear();
        self.alive_enemies_from_tab = None;
        RESET_CONFIRMATION_MSG
    }

    /// Records a confirmed vehicle spawn from `/indicators` or player kill-feed activity.
    /// Automatically logs backups (same vehicle spawned twice), class usage, and LT scout/Airstrike capability.
    pub fn record_player_spawn(
        &mut self,
        raw_vehicle: &str,
        army_hint: Option<&str>,
        tactical_db: &TacticalDatabase,
        loadout_db: &LoadoutDatabase,
    ) {
        let trimmed = raw_vehicle.trim();
        if trimmed.is_empty() {
            return;
        }
        // When `/indicators` (`army_hint.is_some()`) already recorded our active vehicle for this life,
        // do not let localized `/hudmsg` strings (`army_hint.is_none()`) create a ping-pong duplicate spawn!
        if army_hint.is_none() && self.last_active_vehicle_key.is_some() {
            return;
        }

        let display_name = loadout_db
            .find_vehicle(trimmed)
            .map(|p| p.canonical_name.clone())
            .unwrap_or_else(|| trimmed.to_string());
        let key = normalize_vehicle_key(&display_name);
        if key.is_empty() || self.last_active_vehicle_key.as_deref() == Some(key.as_str()) {
            return;
        }
        let class = classify_vehicle_class(&display_name, army_hint, tactical_db, loadout_db);
        let used_backup = self.spawn_log.iter().any(|e| e.vehicle_key == key);

        if class == VehicleClass::LightTank || is_scout_uav_or_lt(&display_name) {
            self.played_scout_lt_or_uav = true;
        }

        // If we had a known SP balance and matching selected vehicle cost before spawn, deduct accurately
        if let (Some(bal), Some(cost)) = (self.sp_balance, self.selected_cost_sp) {
            if !self.cost_is_red && bal >= cost {
                let sel_matches = self
                    .selected_vehicle
                    .as_deref()
                    .map(|s| normalize_vehicle_key(s) == key)
                    .unwrap_or(false);
                if sel_matches {
                    self.sp_balance = Some(bal - cost);
                }
            }
        }

        self.spawn_log.push(SpawnLogEntry {
            vehicle_name: display_name.clone(),
            vehicle_key: key.clone(),
            class,
            used_backup,
        });
        self.last_active_vehicle_key = Some(key);

        // Keep selected vehicle aligned if screen reader hasn't seen spawn bar yet
        if self.selected_vehicle.is_none() {
            self.selected_vehicle = Some(display_name);
            self.selected_class = class;
        }
    }

    /// Clears the "currently alive in vehicle" marker when the player dies / enters spawn screen
    /// so spawning a backup of the exact same vehicle is detected as a second spawn!
    pub fn mark_returned_to_spawn_screen(&mut self) {
        self.last_active_vehicle_key = None;
    }

    /// Detects scouting / intelligence activity from `/hudmsg` lines strictly for the local player.
    pub fn observe_hud_text_for_scouting(&mut self, raw_msg: &str, my_canonical_nick: &str) {
        let clean = crate::domain::parser::sanitize_hud_text(raw_msg);
        let lc = clean.to_lowercase();
        let is_scout_msg = lc.contains("разведданн")
            || lc.contains("по разведке")
            || lc.contains("intelligence")
            || lc.contains("scouted");

        if !is_scout_msg {
            return;
        }
        if my_canonical_nick.is_empty() || lc.contains(my_canonical_nick) {
            self.played_scout_lt_or_uav = true;
            self.scout_events_count = self.scout_events_count.saturating_add(1);
        }
    }

    /// Updates exact SP balance and selected card values from screen OCR.
    /// NEVER overwrites the exact displayed SP cost with internal multiplier math.
    pub fn apply_spawn_screen_observation(
        &mut self,
        obs: SpawnScreenObservation,
        tactical_db: &TacticalDatabase,
        loadout_db: &LoadoutDatabase,
    ) {
        if let Some(sp) = obs.sp_balance {
            self.sp_balance = Some(sp);
        }

        if let Some(veh) = obs.selected_vehicle {
            let trimmed = veh.trim();
            if !trimmed.is_empty() {
                let canonical = loadout_db
                    .find_vehicle(trimmed)
                    .map(|p| p.canonical_name.clone())
                    .unwrap_or_else(|| trimmed.to_string());
                self.selected_class =
                    classify_vehicle_class(&canonical, None, tactical_db, loadout_db);
                self.selected_vehicle = Some(canonical);
            }
        }

        if let Some(cost) = obs.selected_cost_sp {
            if self.selected_class.is_fixed_wing_aircraft() && self.is_scout_active() {
                if let Some(prev_min) = self.min_seen_aircraft_sp {
                    if cost < prev_min {
                        self.aircraft_price_dropped_after_scout = true;
                    }
                }
                self.min_seen_aircraft_sp = Some(
                    self.min_seen_aircraft_sp
                        .map(|m| m.min(cost))
                        .unwrap_or(cost),
                );
            }
            self.selected_cost_sp = Some(cost);
            self.cost_is_red = obs.cost_is_red;
        }

        self.has_backup_badge = obs.has_backup_badge;
        if obs.detected_preset_text.is_some() {
            self.detected_preset_text = obs.detected_preset_text;
        }
    }

    /// Merges eliminated players scanned from the Tab scoreboard (deduplicated, never wipes mid-match).
    /// Also un-eliminates any player confirmed bright/alive on a newer Tab scan (e.g. respawned after spawn screen).
    pub fn apply_tab_observation(&mut self, obs: TabScoreboardObservation) {
        self.tab_seen = true;

        for alive_e in &obs.alive_enemy_names {
            let key = normalize_player_identity(alive_e);
            if !key.is_empty() {
                self.remove_eliminated_enemy_key(&key);
            }
        }
        for alive_a in &obs.alive_ally_names {
            let key = normalize_player_identity(alive_a);
            if !key.is_empty() {
                self.remove_eliminated_ally_key(&key);
            }
        }

        for enemy in obs.eliminated_enemies {
            let clean = enemy.trim();
            let key = normalize_player_identity(clean);
            if !key.is_empty() && self.eliminated_enemy_keys.insert(key) {
                self.eliminated_enemies.push(clean.to_string());
            }
        }

        for ally in obs.eliminated_allies {
            let clean = ally.trim();
            let key = normalize_player_identity(clean);
            if !key.is_empty() && self.eliminated_ally_keys.insert(key) {
                self.eliminated_allies.push(clean.to_string());
            }
        }

        if let Some(alive) = obs.alive_enemies_seen {
            self.alive_enemies_from_tab = Some(alive);
        }
    }

    /// Synchronizes players confirmed disconnected via `/hudmsg` into the eliminated lists
    /// even if the user hasn't opened the Tab scoreboard yet.
    pub fn sync_disconnected_players(
        &mut self,
        disconnected_enemies: &[String],
        disconnected_allies: &[String],
    ) {
        for enemy in disconnected_enemies {
            let clean = enemy.trim();
            let key = normalize_player_identity(clean);
            if !key.is_empty() && self.eliminated_enemy_keys.insert(key) {
                self.eliminated_enemies.push(clean.to_string());
            }
        }
        for ally in disconnected_allies {
            let clean = ally.trim();
            let key = normalize_player_identity(clean);
            if !key.is_empty() && self.eliminated_ally_keys.insert(key) {
                self.eliminated_allies.push(clean.to_string());
            }
        }
    }

    /// Removes a player from eliminated lists if `/hudmsg` confirms they respawned and acted in combat.
    pub fn mark_player_alive(&mut self, canonical_key: &str) {
        if canonical_key.is_empty() {
            return;
        }
        self.remove_eliminated_enemy_key(canonical_key);
        self.remove_eliminated_ally_key(canonical_key);
    }

    fn remove_eliminated_enemy_key(&mut self, key: &str) {
        if self.eliminated_enemy_keys.remove(key) {
            self.eliminated_enemies
                .retain(|name| normalize_player_identity(name) != key);
        }
    }

    fn remove_eliminated_ally_key(&mut self, key: &str) {
        if self.eliminated_ally_keys.remove(key) {
            self.eliminated_allies
                .retain(|name| normalize_player_identity(name) != key);
        }
    }

    fn is_scout_active(&self) -> bool {
        self.scout_events_count > 0 || self.played_scout_lt_or_uav
    }

    pub fn build_snapshot(&self, loadout_db: &LoadoutDatabase) -> TacticalSnapshot {
        let selected_name = self
            .selected_vehicle
            .clone()
            .unwrap_or_else(|| "—".to_string());
        let selected_key = normalize_vehicle_key(&selected_name);
        let profile = if selected_name != "—" {
            loadout_db.find_vehicle(&selected_name)
        } else {
            None
        };

        let effective_class = if self.selected_class != VehicleClass::Unknown {
            self.selected_class
        } else if let Some(p) = profile {
            if p.is_helicopter() {
                VehicleClass::Helicopter
            } else {
                VehicleClass::Fighter
            }
        } else {
            VehicleClass::Unknown
        };

        // 1. Exact SP calculation using ONLY exact screen-read cost & balance
        let (is_insufficient, outcome_text) = match (self.sp_balance, self.selected_cost_sp) {
            (Some(bal), Some(cost)) => {
                if self.cost_is_red || cost > bal {
                    let deficit = cost.saturating_sub(bal);
                    (
                        true,
                        format!("Недостаточно средств: не хватает {} ОВ", deficit),
                    )
                } else {
                    let rem = bal - cost;
                    (false, format!("Остаток: {} ОВ", rem))
                }
            }
            (Some(bal), None) => (false, format!("Баланс: {} ОВ (выберите технику)", bal)),
            (None, Some(cost)) => {
                if self.cost_is_red {
                    (true, format!("Недостаточно средств (цена {} ОВ)", cost))
                } else {
                    (false, format!("Цена: {} ОВ (ожидание баланса)", cost))
                }
            }
            (None, None) => (false, "Ожидание экрана возрождения".to_string()),
        };

        // 2. Price modifiers explanation (NEVER overwrites exact SP cost)
        let mut modifiers: Vec<&'static str> = Vec::with_capacity(4);
        let is_repeat_same_vehicle = !selected_key.is_empty()
            && self
                .spawn_log
                .iter()
                .any(|e| e.vehicle_key == selected_key);
        let is_same_class_other_vehicle = !is_repeat_same_vehicle
            && effective_class.penalty_bucket() != 0
            && self
                .spawn_log
                .iter()
                .any(|e| e.class.penalty_bucket() == effective_class.penalty_bucket());

        if is_repeat_same_vehicle {
            modifiers.push("Дублёр");
        } else if is_same_class_other_vehicle {
            modifiers.push("Штраф за класс (1.5–2x)");
        } else if self.has_backup_badge {
            modifiers.push("Есть дублёр");
        }

        // Scout Airstrike discount applies to fixed-wing aircraft ONLY, NEVER helicopters!
        let scout_discount_applies = effective_class.is_fixed_wing_aircraft()
            && (self.scout_events_count > 0 || self.aircraft_price_dropped_after_scout);
        if scout_discount_applies {
            modifiers.push("Скидка за разведку (Авиаудар)");
        }

        let detected_preset = profile.and_then(|p| {
            self.detected_preset_text
                .as_deref()
                .and_then(|t| p.match_preset_in_text(t))
        });

        let strike_loadout_expected = match (profile, detected_preset) {
            (_, Some(preset)) => !preset.is_min_sp,
            (Some(p), None) => p.primary_strike_preset().is_some(),
            (None, None) => false,
        };
        if effective_class.is_air() && strike_loadout_expected {
            modifiers.push("Ударные подвесы");
        }

        if modifiers.is_empty() {
            modifiers.push("Базовая цена");
        }

        // 3. Loadout database line & tactical advice
        let loadout_line = format_loadout_line(profile, detected_preset);
        let tactical_advice = build_tactical_advice(
            profile,
            effective_class,
            self.sp_balance,
            self.selected_cost_sp,
            is_insufficient,
            self.spawn_log.len(),
            self.alive_enemies_from_tab,
            scout_discount_applies,
            self.played_scout_lt_or_uav,
        );

        TacticalSnapshot {
            sp_balance: self.sp_balance,
            selected_vehicle: selected_name,
            selected_class: effective_class.label_ru().to_string(),
            loadout_line,
            price_modifiers_line: modifiers.join(" + "),
            deduction_sp: self.selected_cost_sp,
            outcome_text,
            is_insufficient,
            tab_seen: self.tab_seen,
            eliminated_enemies: self.eliminated_enemies.clone(),
            eliminated_allies: self.eliminated_allies.clone(),
            alive_enemies_estimate: self.alive_enemies_from_tab,
            tactical_advice,
            scout_airstrike_active: self.scout_events_count > 0 || self.played_scout_lt_or_uav,
            spawn_count: self.spawn_log.len(),
        }
    }
}

fn format_loadout_line(
    profile: Option<&VehicleLoadoutProfile>,
    detected: Option<&crate::config::loadout_db::LoadoutPreset>,
) -> String {
    let Some(p) = profile else {
        return "Не применимо".to_string();
    };

    let active_part = if let Some(det) = detected {
        format!("{} ({})", det.name, short_role_label(&det.role))
    } else if let Some(primary) = p.primary_strike_preset() {
        format!("Ожид.: {}", primary.name)
    } else {
        "По базе".to_string()
    };

    let alt_part = if let Some(cheap) = p.cheap_preset() {
        format!("Альт.: {}", cheap.name)
    } else {
        "Альт.: снять подвесы вручную (УРВВ)".to_string()
    };

    format!("{} · {}", active_part, alt_part)
}

fn short_role_label(role: &str) -> &'static str {
    match role {
        "pure_air" => "только УРВВ",
        "heavy_strike" => "тяж. ударный",
        "sead" => "ПРР",
        "light_rocket_heli" => "НАР, мин. ОВ",
        "atgm_heli" => "ПТУР",
        _ => "ударный",
    }
}

#[allow(clippy::too_many_arguments)]
fn build_tactical_advice(
    profile: Option<&VehicleLoadoutProfile>,
    class: VehicleClass,
    sp_balance: Option<u32>,
    selected_cost: Option<u32>,
    is_insufficient: bool,
    spawn_count: usize,
    alive_enemies: Option<usize>,
    scout_discount_applies: bool,
    played_scout_lt: bool,
) -> String {
    let few_enemies_left = alive_enemies.map(|n| (1..=2).contains(&n)).unwrap_or(false);

    if let Some(p) = profile {
        // Helicopter (Ка-50)
        if p.is_helicopter() {
            if is_insufficient || (spawn_count == 0 && sp_balance.unwrap_or(450) <= 500) {
                return "Переключитесь на пресет С-8КО х80 для быстрого вылета на НАРах (мин. ОВ).".to_string();
            }
            if few_enemies_left {
                return "У врага осталось 1–2 игрока — берите С-8КО х80 (НАР) для дешёвого вылета.".to_string();
            }
            if let (Some(bal), Some(cost)) = (sp_balance, selected_cost) {
                return format!(
                    "Хватает на 9К127 Вихрь х12 (остаток {} ОВ). Скидка разведки на вертолёт не действует.",
                    bal.saturating_sub(cost)
                );
            }
            return "Ка-50: старт/экономия — С-8КО х80; основная работа по земле — 9К127 Вихрь х12."
                .to_string();
        }

        // Fixed-wing aircraft with pure-air preset (Су-30СМ2, Su-30MKK)
        if p.has_pure_air_preset {
            let pure_name = p.pure_air_preset_name.as_deref().unwrap_or("Набор №1");
            let strike_name = p.primary_strike_preset_name.as_deref().unwrap_or("Набор №5");
            if is_insufficient {
                return format!(
                    "Переключитесь на {} (только УРВВ), чтобы снизить цену вылета.",
                    pure_name
                );
            }
            if few_enemies_left {
                return format!(
                    "У врага осталось 1–2 игрока — берите дешёвый {} (только УРВВ).",
                    pure_name
                );
            }
            if scout_discount_applies {
                return format!(
                    "Активна скидка за разведку (Авиаудар) — выгодно брать {}.",
                    strike_name
                );
            }
            if let (Some(bal), Some(cost)) = (sp_balance, selected_cost) {
                return format!(
                    "Можно вылетать на {} (остаток {} ОВ); для экономии доступен {}.",
                    strike_name,
                    bal.saturating_sub(cost),
                    pure_name
                );
            }
            return format!("Основной штурмовой: {}; минимум ОВ: {}.", strike_name, pure_name);
        }

        // Fixed-wing aircraft WITHOUT pure-air preset (Су-30МК2 AMV, JAS39 / JAS39-5)
        let strike_name = p.primary_strike_preset_name.as_deref().unwrap_or("основной");
        if is_insufficient {
            return p.manual_strip_advice.clone().unwrap_or_else(|| {
                format!(
                    "В избранном только ударные наборы ({}) — вручную снимите подвесы и оставьте только УРВВ.",
                    strike_name
                )
            });
        }
        if few_enemies_left {
            return format!(
                "У врага осталось 1–2 игрока — вручную снимите лишние подвесы ({}) для дешёвого вылета.",
                strike_name
            );
        }
        if scout_discount_applies {
            return format!(
                "Скидка за разведку (Авиаудар) снижает цену вылета — берите {}.",
                strike_name
            );
        }
        if let (Some(bal), Some(cost)) = (sp_balance, selected_cost) {
            return format!(
                "Хватает на {} (остаток {} ОВ). Чистого УРВВ-набора в избранном нет.",
                strike_name,
                bal.saturating_sub(cost)
            );
        }
        return format!("Основной набор: {}; при нехватке ОВ снимайте подвесы вручную.", strike_name);
    }

    // Ground or non-database vehicle advice
    if is_insufficient {
        return "Не хватает ОВ — выберите более дешёвую технику, ЗСУ или снимите подвесы.".to_string();
    }
    if few_enemies_left {
        return "У врага осталось 1–2 игрока — экономьте ОВ (Набор №1 на Су-30 или С-8КО х80 на Ка-50).".to_string();
    }
    if class == VehicleClass::LightTank || played_scout_lt {
        return "Разведка на ЛТ/БПЛА активирует скидку «Авиаудар» для самолётов (не для вертолётов).".to_string();
    }
    if let (Some(bal), Some(cost)) = (sp_balance, selected_cost) {
        let rem = bal.saturating_sub(cost);
        if rem >= 700 {
            return format!("После выезда останется {} ОВ — сохранится запас на вылет авиации.", rem);
        }
        return format!("Останется {} ОВ — следите за ценой следующего вылета.", rem);
    }

    "Откройте экран возрождения или Tab для считывания ОВ и выбывших игроков.".to_string()
}

pub fn classify_vehicle_class(
    vehicle_name: &str,
    army_hint: Option<&str>,
    tactical_db: &TacticalDatabase,
    loadout_db: &LoadoutDatabase,
) -> VehicleClass {
    if let Some(profile) = loadout_db.find_vehicle(vehicle_name) {
        if profile.is_helicopter() {
            return VehicleClass::Helicopter;
        }
        let cls_lc = profile.class.to_lowercase();
        if cls_lc.contains("штурм") || cls_lc.contains("attack") {
            return VehicleClass::Attacker;
        }
        if cls_lc.contains("бомб") || cls_lc.contains("bomb") {
            return VehicleClass::Bomber;
        }
        return VehicleClass::Fighter;
    }

    let key = normalize_vehicle_key(vehicle_name);
    if is_scout_uav_or_lt(&key) {
        return VehicleClass::LightTank;
    }

    match tactical_db.classify(vehicle_name) {
        ThreatCategory::Spaa => VehicleClass::Spaa,
        ThreatCategory::AtgmHeli => VehicleClass::Helicopter,
        ThreatCategory::NukeCarrier => VehicleClass::Bomber,
        ThreatCategory::DangerousCas => {
            if key.contains("су-25") || key.contains("su-25") || key.contains("a-10") || key.contains("су-39") {
                VehicleClass::Attacker
            } else {
                VehicleClass::Fighter
            }
        }
        ThreatCategory::StandardAir => {
            if key.contains("ми-") || key.contains("mi-") || key.contains("ка-") || key.contains("ka-") || key.contains("ah-") || key.contains("uh-") || key.contains("ec-") {
                VehicleClass::Helicopter
            } else {
                VehicleClass::Fighter
            }
        }
        ThreatCategory::Ground => {
            if let Some(army) = army_hint {
                let a = army.to_ascii_lowercase();
                if a == "air" {
                    return VehicleClass::Fighter;
                }
            }
            if key.is_empty() {
                VehicleClass::Unknown
            } else {
                VehicleClass::MbtMedium
            }
        }
    }
}

fn is_scout_uav_or_lt(vehicle_name: &str) -> bool {
    let k = normalize_vehicle_key(vehicle_name);
    const LT_KEYWORDS: &[&str] = &[
        "2с38",
        "2s38",
        "деривац",
        "бмп",
        "bmp",
        "бмд",
        "bmd",
        "спрут",
        "2с25",
        "2s25",
        "hstv",
        "cv90",
        "cv 90",
        "strf 90",
        "m3a3",
        "bradley",
        "puma",
        "begleitpanzer",
        "tam ",
        "tam2",
        "type 16",
        "vcc-80",
        "centauro",
        "wiesel",
        "radkampfwagen",
        "zbd",
        "pt-76",
        "объект 906",
        "object 906",
        "бтр-80",
        "btr-80",
        "бпла",
        "uav",
    ];
    LT_KEYWORDS.iter().any(|kw| k.contains(kw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loadout_recommendations_match_all_five_permanent_profiles() {
        let tdb = TacticalDatabase::load();
        let ldb = LoadoutDatabase::load();

        // 1. Су-30СМ2 insufficient SP -> recommends Набор №1 (pure air)
        let mut adv = TacticalAdvisor::new();
        adv.apply_spawn_screen_observation(
            SpawnScreenObservation {
                sp_balance: Some(610),
                selected_vehicle: Some("Су-30СМ2".to_string()),
                selected_cost_sp: Some(896),
                cost_is_red: true,
                has_backup_badge: false,
                detected_preset_text: Some("Набор №5".to_string()),
            },
            &tdb,
            &ldb,
        );
        let snap = adv.build_snapshot(&ldb);
        assert!(snap.is_insufficient);
        assert_eq!(snap.deduction_sp, Some(896));
        assert_eq!(snap.outcome_text, "Недостаточно средств: не хватает 286 ОВ");
        assert!(snap.tactical_advice.contains("Набор №1"));

        // 2. Су-30МК2 AMV insufficient SP -> manual strip advice (no pure air preset)
        adv.apply_spawn_screen_observation(
            SpawnScreenObservation {
                sp_balance: Some(580),
                selected_vehicle: Some("Су-30МК2 AMV".to_string()),
                selected_cost_sp: Some(850),
                cost_is_red: true,
                has_backup_badge: false,
                detected_preset_text: Some("Набор №4".to_string()),
            },
            &tdb,
            &ldb,
        );
        let snap2 = adv.build_snapshot(&ldb);
        assert!(snap2.tactical_advice.contains("вручную"));
        assert!(snap2.tactical_advice.contains("№4"));

        // 3. JAS39 insufficient SP -> manual strip advice
        adv.apply_spawn_screen_observation(
            SpawnScreenObservation {
                sp_balance: Some(500),
                selected_vehicle: Some("JAS39-5".to_string()),
                selected_cost_sp: Some(780),
                cost_is_red: true,
                has_backup_badge: false,
                detected_preset_text: Some("Набор №2".to_string()),
            },
            &tdb,
            &ldb,
        );
        let snap3 = adv.build_snapshot(&ldb);
        assert!(snap3.tactical_advice.contains("вручную"));
        assert!(snap3.tactical_advice.contains("№2"));

        // 4. Ка-50 insufficient SP / match start -> С-8КО х80, and NO scout discount on heli!
        adv.record_player_spawn("2С38", Some("tank"), &tdb, &ldb);
        adv.observe_hud_text_for_scouting("Miltunya: цель уничтожена по разведданным", "miltunya");
        adv.apply_spawn_screen_observation(
            SpawnScreenObservation {
                sp_balance: Some(450),
                selected_vehicle: Some("Ка-50".to_string()),
                selected_cost_sp: Some(560),
                cost_is_red: true,
                has_backup_badge: false,
                detected_preset_text: Some("9К127 Вихрь х12".to_string()),
            },
            &tdb,
            &ldb,
        );
        let snap4 = adv.build_snapshot(&ldb);
        assert!(snap4.tactical_advice.contains("С-8КО х80"));
        assert!(!snap4.price_modifiers_line.contains("Скидка за разведку"));

        // 5. Su-30MKK WITH scout active -> shows Airstrike discount & exact SP remainder
        adv.apply_spawn_screen_observation(
            SpawnScreenObservation {
                sp_balance: Some(920),
                selected_vehicle: Some("Su-30MKK".to_string()),
                selected_cost_sp: Some(740),
                cost_is_red: false,
                has_backup_badge: false,
                detected_preset_text: Some("Набор №2".to_string()),
            },
            &tdb,
            &ldb,
        );
        let snap5 = adv.build_snapshot(&ldb);
        assert!(!snap5.is_insufficient);
        assert_eq!(snap5.outcome_text, "Остаток: 180 ОВ");
        assert!(snap5.price_modifiers_line.contains("Скидка за разведку (Авиаудар)"));
    }

    #[test]
    fn tab_deduplicates_eliminated_and_manual_reset_preserves_loadout_db() {
        let tdb = TacticalDatabase::load();
        let ldb = LoadoutDatabase::load();
        let mut adv = TacticalAdvisor::new();

        adv.record_player_spawn("Т-80БВМ", Some("tank"), &tdb, &ldb);
        adv.mark_returned_to_spawn_screen();
        // Repeat same vehicle -> Backup modifier
        adv.apply_spawn_screen_observation(
            SpawnScreenObservation {
                sp_balance: Some(400),
                selected_vehicle: Some("Т-80БВМ".to_string()),
                selected_cost_sp: Some(220),
                cost_is_red: false,
                has_backup_badge: true,
                detected_preset_text: None,
            },
            &tdb,
            &ldb,
        );
        let snap_backup = adv.build_snapshot(&ldb);
        assert!(snap_backup.price_modifiers_line.contains("Дублёр"));

        // Different tank of same class -> Class penalty
        adv.apply_spawn_screen_observation(
            SpawnScreenObservation {
                sp_balance: Some(400),
                selected_vehicle: Some("Т-90М".to_string()),
                selected_cost_sp: Some(300),
                cost_is_red: false,
                has_backup_badge: false,
                detected_preset_text: None,
            },
            &tdb,
            &ldb,
        );
        let snap_cls = adv.build_snapshot(&ldb);
        assert!(snap_cls.price_modifiers_line.contains("Штраф за класс"));

        // Tab eliminated deduplication + un-elimination on respawn + HUD disconnect sync
        adv.apply_tab_observation(TabScoreboardObservation {
            eliminated_enemies: vec!["EnemyOne".into(), "enemyone".into(), "EnemyTwo".into()],
            eliminated_allies: vec!["AllyA".into()],
            alive_enemies_seen: Some(2),
            ..Default::default()
        });
        let snap_tab = adv.build_snapshot(&ldb);
        assert!(snap_tab.tab_seen);
        assert_eq!(snap_tab.eliminated_enemies.len(), 2);
        assert_eq!(snap_tab.eliminated_allies.len(), 1);
        assert_eq!(snap_tab.alive_enemies_estimate, Some(2));

        // EnemyOne respawns and appears alive in HUD -> removed from eliminated list
        adv.mark_player_alive("enemyone");
        assert_eq!(adv.build_snapshot(&ldb).eliminated_enemies.len(), 1);

        // Disconnected enemy syncs cleanly without duplicates
        adv.sync_disconnected_players(&["EnemyTwo".into(), "EnemyThree".into()], &[]);
        assert_eq!(adv.build_snapshot(&ldb).eliminated_enemies.len(), 2);

        // Manual reset clears ONLY match memory, NOT loadout_db!
        let msg = adv.reset_match_memory();
        assert_eq!(msg, RESET_CONFIRMATION_MSG);
        let snap_after = adv.build_snapshot(&ldb);
        assert!(!snap_after.tab_seen);
        assert!(snap_after.eliminated_enemies.is_empty());
        assert_eq!(snap_after.spawn_count, 0);
        assert!(ldb.find_vehicle("Су-30СМ2").is_some());
        assert!(ldb.find_vehicle("Ка-50").is_some());
    }
}
