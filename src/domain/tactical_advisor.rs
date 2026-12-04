use crate::config::loadout_db::{LoadoutDatabase, VehicleLoadoutProfile};
use crate::config::vehicle_db::{
    normalize_vehicle_key, to_latin_folded_key, TacticalDatabase, ThreatCategory,
};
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
    pub sp_balance: Option<u32>,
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
    pub in_active_vehicle: bool,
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

    /// True while the player is actively spawned and operating a vehicle in battle
    in_active_vehicle: bool,
    /// True only when `selected_cost_sp` came from a fresh Spawn Screen scan prior to spawning
    pending_card_deduction: bool,
    /// Tracks Spawn Screen visibility so leaving Spawn Screen into battle can confirm tank spawns
    saw_spawn_screen_since_death: bool,
    spawn_screen_missing_streak: u8,
    /// Raw `/indicators` `type` of current life and of the last destroyed vehicle (blocks killcam re-deduction)
    last_indicators_raw: Option<String>,
    dead_indicators_raw: Option<String>,
    /// Parent ground vehicle saved while temporarily piloting a Light Tank's Scout Micro-UAV
    active_ground_vehicle_before_uav: Option<(String, String, VehicleClass)>,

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
            in_active_vehicle: false,
            pending_card_deduction: false,
            saw_spawn_screen_since_death: false,
            spawn_screen_missing_streak: 0,
            last_indicators_raw: None,
            dead_indicators_raw: None,
            active_ground_vehicle_before_uav: None,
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

    pub fn is_in_active_vehicle(&self) -> bool {
        self.in_active_vehicle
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
        self.in_active_vehicle = false;
        self.pending_card_deduction = false;
        self.saw_spawn_screen_since_death = false;
        self.spawn_screen_missing_streak = 0;
        self.last_indicators_raw = None;
        self.dead_indicators_raw = None;
        self.active_ground_vehicle_before_uav = None;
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
    /// Always updates `selected_vehicle` and `selected_class` across deaths/respawns,
    /// protects against killcam wreck re-deduction, and handles Scout Micro-UAV camera switches.
    pub fn record_player_spawn(
        &mut self,
        raw_vehicle: &str,
        army_hint: Option<&str>,
        tactical_db: &TacticalDatabase,
        loadout_db: &LoadoutDatabase,
    ) {
        let trimmed = raw_vehicle.trim();

        // If called from `/hudmsg` (`army_hint.is_none()`), delegate to localized HUD observer
        if army_hint.is_none() {
            self.observe_active_hud_vehicle(trimmed, tactical_db, loadout_db);
            return;
        }

        // Ignore lingering `/indicators` telemetry from a burning wreck during killcam!
        if !trimmed.is_empty() && self.dead_indicators_raw.as_deref() == Some(trimmed) {
            return;
        }

        // Handle Scout Micro-UAV camera switch without logging a fake Backup spawn for the parent LT
        if is_scout_uav_only(trimmed) {
            self.played_scout_lt_or_uav = true;
            self.in_active_vehicle = true;
            if self.active_ground_vehicle_before_uav.is_none() {
                if let (Some(prev_name), Some(prev_key)) = (
                    self.selected_vehicle.clone(),
                    self.last_active_vehicle_key.clone(),
                ) {
                    self.active_ground_vehicle_before_uav =
                        Some((prev_name, prev_key, self.selected_class));
                }
            }
            self.last_indicators_raw = Some(trimmed.to_string());
            self.selected_vehicle = Some("Развед. БПЛА".to_string());
            self.selected_class = VehicleClass::LightTank;
            self.selected_cost_sp = None;
            self.cost_is_red = false;
            return;
        }

        // Generic `/indicators` placeholder (e.g. `"tank"`, `"heavy_tank"`, empty while `valid == true`)
        let Some((resolved_name, key)) = resolve_vehicle_display_and_key(trimmed, loadout_db)
        else {
            if !trimmed.is_empty() {
                self.last_indicators_raw = Some(trimmed.to_string());
            }
            self.confirm_pending_spawn_selection(army_hint, tactical_db, loadout_db);
            return;
        };

        self.dead_indicators_raw = None;
        self.last_indicators_raw = Some(trimmed.to_string());

        // Switching camera back from Scout Micro-UAV to the exact same parent Light Tank
        if let Some((parent_name, parent_key, parent_cls)) =
            self.active_ground_vehicle_before_uav.take()
        {
            if vehicles_refer_to_same_unit(&parent_key, &key) {
                self.selected_vehicle = Some(parent_name);
                self.selected_class = parent_cls;
                self.last_active_vehicle_key = Some(parent_key);
                self.in_active_vehicle = true;
                self.selected_cost_sp = None;
                self.cost_is_red = false;
                return;
            }
        }

        if self.in_active_vehicle && self.last_active_vehicle_key.as_deref() == Some(key.as_str()) {
            return;
        }

        // If Spawn Screen OCR already read a clean localized name (e.g. "Т-80БВМ") for this exact unit
        // ("tankModels/ussr_t_80bvm" -> "T-80BVM"), preserve the localized Cyrillic name!
        let preselected_matches = self
            .selected_vehicle
            .as_deref()
            .map(|s| vehicles_refer_to_same_unit(&canonical_vehicle_fold(s), &key))
            .unwrap_or(false);

        let display_name = if preselected_matches {
            let existing = self.selected_vehicle.clone().unwrap_or_else(|| resolved_name.clone());
            if has_cyrillic(&existing) && !has_cyrillic(&resolved_name) {
                existing
            } else {
                resolved_name
            }
        } else {
            resolved_name
        };

        let class = classify_vehicle_class(&display_name, army_hint, tactical_db, loadout_db);
        let used_backup = self
            .spawn_log
            .iter()
            .any(|e| vehicles_refer_to_same_unit(&e.vehicle_key, &key));

        if class == VehicleClass::LightTank || is_scout_uav_or_lt(&display_name) {
            self.played_scout_lt_or_uav = true;
        }

        // Deduct SP strictly once if we had a known SP balance and matching Spawn Screen card cost
        if self.pending_card_deduction {
            if let (Some(bal), Some(cost)) = (self.sp_balance, self.selected_cost_sp) {
                if !self.cost_is_red && bal >= cost && preselected_matches {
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
        self.selected_vehicle = Some(display_name);
        self.selected_class = class;
        self.selected_cost_sp = None;
        self.cost_is_red = false;
        self.pending_card_deduction = false;
        self.in_active_vehicle = true;
        self.saw_spawn_screen_since_death = false;
        self.spawn_screen_missing_streak = 0;
    }

    /// Synchronizes local player's active vehicle from live `/hudmsg` combat events (kills, crits,
    /// zone captures, spots). Upgrades internal `/indicators` names (`"T-80BVM"` -> `"Т-80БВМ"`)
    /// in-place on the same life, and switches `selected_vehicle` immediately on new lives!
    pub fn observe_active_hud_vehicle(
        &mut self,
        raw_vehicle: &str,
        tactical_db: &TacticalDatabase,
        loadout_db: &LoadoutDatabase,
    ) {
        let trimmed = raw_vehicle.trim();
        if trimmed.is_empty() || is_scout_uav_only(trimmed) {
            if is_scout_uav_only(trimmed) {
                self.played_scout_lt_or_uav = true;
            }
            return;
        }
        let Some((display_name, key)) = resolve_vehicle_display_and_key(trimmed, loadout_db) else {
            return;
        };
        let class = classify_vehicle_class(&display_name, None, tactical_db, loadout_db);
        if class == VehicleClass::LightTank || is_scout_uav_or_lt(&display_name) {
            self.played_scout_lt_or_uav = true;
        }

        // Same active vehicle already tracked (e.g. via `/indicators` as "T-80BVM"): upgrade display name!
        if let Some(active_key) = self.last_active_vehicle_key.clone() {
            if vehicles_refer_to_same_unit(&active_key, &key) {
                self.selected_vehicle = Some(display_name.clone());
                self.selected_class = class;
                self.in_active_vehicle = true;
                if let Some(last_entry) = self.spawn_log.last_mut() {
                    if vehicles_refer_to_same_unit(&last_entry.vehicle_key, &key) {
                        last_entry.vehicle_name = display_name;
                        last_entry.class = class;
                    }
                }
                return;
            }

            // If `/indicators` is actively reporting a DIFFERENT live vehicle right now, ignore delayed
            // post-mortem artillery/fire ticks from our previous life's vehicle.
            if self.in_active_vehicle && self.last_indicators_raw.is_some() {
                return;
            }
        }

        // New active vehicle confirmed via HUD (covers tanks where `/indicators` was inactive or skipped)!
        let preselected_matches = self
            .selected_vehicle
            .as_deref()
            .map(|s| vehicles_refer_to_same_unit(&canonical_vehicle_fold(s), &key))
            .unwrap_or(false);

        if self.pending_card_deduction {
            if let (Some(bal), Some(cost)) = (self.sp_balance, self.selected_cost_sp) {
                if !self.cost_is_red && bal >= cost && preselected_matches {
                    self.sp_balance = Some(bal - cost);
                }
            }
        }

        let used_backup = self
            .spawn_log
            .iter()
            .any(|e| vehicles_refer_to_same_unit(&e.vehicle_key, &key));
        self.spawn_log.push(SpawnLogEntry {
            vehicle_name: display_name.clone(),
            vehicle_key: key.clone(),
            class,
            used_backup,
        });
        self.last_active_vehicle_key = Some(key);
        self.selected_vehicle = Some(display_name);
        self.selected_class = class;
        self.selected_cost_sp = None;
        self.cost_is_red = false;
        self.pending_card_deduction = false;
        self.in_active_vehicle = true;
        self.saw_spawn_screen_since_death = false;
        self.spawn_screen_missing_streak = 0;
    }

    /// Called immediately when `/hudmsg` reports the local player's vehicle was destroyed (`Kill` or `SelfDeath`).
    /// Ensures the destroyed vehicle is recorded in `spawn_log`, marks the player out of active combat so the
    /// next vehicle spawn ALWAYS updates `selected_vehicle`, and locks out killcam wreck `/indicators`!
    pub fn mark_player_died_in_hud(
        &mut self,
        victim_vehicle: &str,
        tactical_db: &TacticalDatabase,
        loadout_db: &LoadoutDatabase,
    ) {
        let trimmed = victim_vehicle.trim();
        if !trimmed.is_empty() && !is_scout_uav_only(trimmed) {
            if let Some((display_name, key)) = resolve_vehicle_display_and_key(trimmed, loadout_db)
            {
                let class = classify_vehicle_class(&display_name, None, tactical_db, loadout_db);
                if class == VehicleClass::LightTank || is_scout_uav_or_lt(&display_name) {
                    self.played_scout_lt_or_uav = true;
                }
                let matches_last_logged = self
                    .spawn_log
                    .last()
                    .map(|e| vehicles_refer_to_same_unit(&e.vehicle_key, &key))
                    .unwrap_or(false);

                if matches_last_logged {
                    if let Some(last_entry) = self.spawn_log.last_mut() {
                        last_entry.vehicle_name = display_name.clone();
                        last_entry.class = class;
                    }
                } else if self.last_active_vehicle_key.is_none() && !self.in_active_vehicle {
                    let used_backup = self
                        .spawn_log
                        .iter()
                        .any(|e| vehicles_refer_to_same_unit(&e.vehicle_key, &key));
                    self.spawn_log.push(SpawnLogEntry {
                        vehicle_name: display_name.clone(),
                        vehicle_key: key,
                        class,
                        used_backup,
                    });
                }

                if self.selected_vehicle.is_none() {
                    self.selected_vehicle = Some(display_name);
                    self.selected_class = class;
                }
            }
        } else if is_scout_uav_only(trimmed) {
            // Only the Scout Micro-UAV was shot down — player is STILL alive in their parent Light Tank!
            if let Some((parent_name, parent_key, parent_cls)) =
                self.active_ground_vehicle_before_uav.take()
            {
                self.selected_vehicle = Some(parent_name);
                self.selected_class = parent_cls;
                self.last_active_vehicle_key = Some(parent_key);
                self.in_active_vehicle = true;
            }
            return;
        }

        self.dead_indicators_raw = self.last_indicators_raw.clone();
        self.in_active_vehicle = false;
        self.last_active_vehicle_key = None;
        self.active_ground_vehicle_before_uav = None;
        self.pending_card_deduction = false;
        self.selected_cost_sp = None;
        self.cost_is_red = false;
        self.saw_spawn_screen_since_death = false;
        self.spawn_screen_missing_streak = 0;
    }

    /// Clears the "currently alive in vehicle" marker when `/indicators` reports `valid == false`
    /// so spawning a backup of the exact same vehicle is detected as a second spawn!
    pub fn mark_returned_to_spawn_screen(&mut self) {
        self.dead_indicators_raw = None;
        self.last_indicators_raw = None;
        self.in_active_vehicle = false;
        self.last_active_vehicle_key = None;
        self.active_ground_vehicle_before_uav = None;
    }

    /// Called on ticks where `/indicators` reports `valid == false`.
    /// Always clears `dead_indicators_raw` (proving any killcam wreck telemetry has ended), and if
    /// the current life was tracked via live `/indicators`, transitions to the Spawn Screen state.
    /// If the current life was confirmed via HUD/Spawn-Screen on a unit without `/indicators`, preserves
    /// `in_active_vehicle` until HUD death or a visible Spawn Screen card is observed.
    pub fn on_indicators_invalid(&mut self) {
        self.dead_indicators_raw = None;
        if self.last_indicators_raw.is_some() {
            self.mark_returned_to_spawn_screen();
        }
    }

    fn confirm_pending_spawn_selection(
        &mut self,
        army_hint: Option<&str>,
        tactical_db: &TacticalDatabase,
        loadout_db: &LoadoutDatabase,
    ) {
        if self.in_active_vehicle {
            return;
        }
        if let Some(sel) = self.selected_vehicle.clone() {
            let key = canonical_vehicle_fold(&sel);
            if !key.is_empty() && !self.cost_is_red {
                let class = classify_vehicle_class(&sel, army_hint, tactical_db, loadout_db);
                if class == VehicleClass::LightTank || is_scout_uav_or_lt(&sel) {
                    self.played_scout_lt_or_uav = true;
                }
                if self.pending_card_deduction {
                    if let (Some(bal), Some(cost)) = (self.sp_balance, self.selected_cost_sp) {
                        if bal >= cost {
                            self.sp_balance = Some(bal - cost);
                        }
                    }
                }
                let used_backup = self
                    .spawn_log
                    .iter()
                    .any(|e| vehicles_refer_to_same_unit(&e.vehicle_key, &key));
                self.spawn_log.push(SpawnLogEntry {
                    vehicle_name: sel,
                    vehicle_key: key.clone(),
                    class,
                    used_backup,
                });
                self.selected_class = class;
                self.last_active_vehicle_key = Some(key);
                self.selected_cost_sp = None;
                self.cost_is_red = false;
                self.pending_card_deduction = false;
                self.in_active_vehicle = true;
                self.saw_spawn_screen_since_death = false;
                self.spawn_screen_missing_streak = 0;
            }
        }
    }

    /// Called when War Thunder is focused in battle (`!Tab`) and `scan_spawn_screen()` sees NO spawn screen.
    /// If the player was just on the Spawn Screen with an affordable selected vehicle (and `/indicators` is
    /// inactive for that ground unit), confirms battle deployment after 2 consecutive checks.
    pub fn notify_spawn_screen_closed_in_battle(
        &mut self,
        tactical_db: &TacticalDatabase,
        loadout_db: &LoadoutDatabase,
    ) {
        if self.in_active_vehicle || !self.saw_spawn_screen_since_death {
            return;
        }
        let can_afford = match (self.sp_balance, self.selected_cost_sp) {
            (Some(bal), Some(cost)) => !self.cost_is_red && bal >= cost,
            (Some(_), None) => !self.cost_is_red && self.selected_vehicle.is_some(),
            _ => false,
        };
        if !can_afford {
            return;
        }
        self.spawn_screen_missing_streak = self.spawn_screen_missing_streak.saturating_add(1);
        if self.spawn_screen_missing_streak >= 2 {
            self.confirm_pending_spawn_selection(None, tactical_db, loadout_db);
        }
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
        self.spawn_screen_missing_streak = 0;

        if let Some(sp) = obs.sp_balance {
            self.sp_balance = Some(sp);
            self.saw_spawn_screen_since_death = true;
            // Exact live SP counter from War Thunder supersedes any pending estimate
            self.pending_card_deduction = false;
        }

        if obs.selected_vehicle.is_some() || obs.selected_cost_sp.is_some() {
            // Seeing an active orange-framed spawn card proves the player is on the Spawn Screen
            self.in_active_vehicle = false;
            self.dead_indicators_raw = None;
            self.saw_spawn_screen_since_death = true;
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
            self.pending_card_deduction = !obs.cost_is_red;
        }

        self.has_backup_badge = obs.has_backup_badge;
        if obs.detected_preset_text.is_some() {
            self.detected_preset_text = obs.detected_preset_text;
        }
    }

    /// Merges SP balance & eliminated players scanned from the Tab scoreboard (deduplicated, never wipes mid-match).
    /// Also un-eliminates any player confirmed bright/alive on a newer Tab scan (e.g. respawned after spawn screen).
    pub fn apply_tab_observation(&mut self, obs: TabScoreboardObservation) {
        if let Some(sp) = obs.sp_balance {
            self.sp_balance = Some(sp);
            self.pending_card_deduction = false;
        }
        let has_rows = obs.alive_enemies_seen.is_some()
            || !obs.eliminated_enemies.is_empty()
            || !obs.eliminated_allies.is_empty()
            || !obs.alive_enemy_names.is_empty()
            || !obs.alive_ally_names.is_empty();
        if has_rows {
            self.tab_seen = true;
        }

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
        let selected_key = if selected_name != "—" {
            canonical_vehicle_fold(&selected_name)
        } else {
            String::new()
        };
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
            (Some(bal), None) => {
                if self.in_active_vehicle {
                    (false, format!("Активно в бою · баланс {} ОВ", bal))
                } else {
                    (false, format!("Баланс: {} ОВ (выберите технику)", bal))
                }
            }
            (None, Some(cost)) => {
                if self.cost_is_red {
                    (true, format!("Недостаточно средств (цена {} ОВ)", cost))
                } else {
                    (false, format!("Цена: {} ОВ (ожидание баланса)", cost))
                }
            }
            (None, None) => {
                if self.in_active_vehicle {
                    (false, "Активно в бою (нажмите Tab для ОВ)".to_string())
                } else {
                    (false, "Ожидание экрана возрождения".to_string())
                }
            }
        };

        // 2. Price modifiers explanation (NEVER overwrites exact SP cost)
        let mut modifiers: Vec<&'static str> = Vec::with_capacity(4);
        let is_repeat_same_vehicle = !self.in_active_vehicle
            && !selected_key.is_empty()
            && self
                .spawn_log
                .iter()
                .any(|e| vehicles_refer_to_same_unit(&e.vehicle_key, &selected_key));
        let is_same_class_other_vehicle = !self.in_active_vehicle
            && !is_repeat_same_vehicle
            && effective_class.penalty_bucket() != 0
            && self
                .spawn_log
                .iter()
                .any(|e| e.class.penalty_bucket() == effective_class.penalty_bucket());

        if self.in_active_vehicle {
            if self
                .spawn_log
                .last()
                .map(|e| e.used_backup)
                .unwrap_or(false)
            {
                modifiers.push("Выезд по дублёру");
            }
        } else if is_repeat_same_vehicle {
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
            in_active_vehicle: self.in_active_vehicle,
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

fn has_cyrillic(s: &str) -> bool {
    s.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c))
}

fn is_scout_uav_only(raw: &str) -> bool {
    let lc = raw.trim().to_lowercase();
    lc == "бпла"
        || lc == "uav"
        || lc.contains("развед. бпла")
        || lc.contains("разведывательный бпла")
        || lc.contains("scout uav")
        || lc.contains("micro_uav")
        || lc.contains("uav_quadcopter")
        || lc.contains("recon_micro")
}

/// Converts raw `/indicators` unit identifiers (`"tankModels/ussr_t_80bvm"`, `"tankModels/ussr_pantsyr_s1"`,
/// `"tankModels/sw_cv_90105_tml"`, `"su_25sm3"`) into clean display names (`"T-80BVM"`, `"Pantsir-S1"`,
/// `"CV 90105 TML"`, `"Su-25SM3"`), while rejecting generic category placeholders (`"tank"`, `"dummy_plane"`).
pub fn prettify_internal_vehicle_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lc_check = trimmed.to_ascii_lowercase();
    if matches!(
        lc_check.as_str(),
        "dummy_plane"
            | "tank"
            | "light_tank"
            | "medium_tank"
            | "heavy_tank"
            | "tank_destroyer"
            | "spaa"
            | "air"
            | "aircraft"
            | "helicopter"
            | "fighter"
            | "assault"
            | "bomber"
            | "ship"
            | "boat"
            | "killstreak"
    ) {
        return None;
    }

    // Already a human-readable HUD / OCR vehicle label (contains spaces, Cyrillic, or no blk path/underscores with mixed case)
    let is_internal_id = trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('_')
        || (trimmed
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && trimmed.chars().any(|c| c.is_ascii_lowercase()));

    if !is_internal_id {
        return Some(trimmed.to_string());
    }

    // Strip path segments (`tankModels/ussr_t_80bvm` -> `ussr_t_80bvm`)
    let base = trimmed
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or(trimmed)
        .trim();
    if base.is_empty() {
        return None;
    }

    // Strip nation prefix (`ussr_`, `germ_`, `us_`, `usa_`, `uk_`, `jp_`, `cn_`, `it_`, `fr_`, `sw_`, `swd_`, `il_`, `isr_`)
    let base_lc = base.to_ascii_lowercase();
    let stripped = [
        "ussr_", "germ_", "usa_", "us_", "uk_", "jp_", "cn_", "it_", "fr_", "swd_", "sw_", "isr_",
        "il_",
    ]
    .iter()
    .find_map(|p| base_lc.strip_prefix(p))
    .unwrap_or(base_lc.as_str());

    if stripped.is_empty() {
        return None;
    }

    // Normalize common internal transliteration quirks so TacticalDatabase matches 100%
    let normalized = stripped
        .replace("pantsyr", "pantsir")
        .replace("pancyr", "pantsir");

    let tokens: Vec<&str> = normalized.split('_').filter(|t| !t.is_empty()).collect();
    if tokens.is_empty() {
        return None;
    }

    // Hyphenated military prefix families (`t_80bvm` -> `T-80BVM`, `su_25sm3` -> `Su-25SM3`, `zsu_23_4` -> `ZSU-23-4`)
    let first = tokens[0];
    let hyphen_prefix: Option<&str> = match first {
        "t" => Some("T"),
        "bt" => Some("BT"),
        "is" => Some("IS"),
        "isu" => Some("ISU"),
        "asu" => Some("ASU"),
        "zsu" => Some("ZSU"),
        "bmp" => Some("BMP"),
        "bmd" => Some("BMD"),
        "btr" => Some("BTR"),
        "mt" => Some("MT"),
        "pt" => Some("PT"),
        "it" => Some("IT"),
        "su" => Some("Su"),
        "mig" => Some("MiG"),
        "yak" => Some("Yak"),
        "il" => Some("Il"),
        "tu" => Some("Tu"),
        "la" => Some("La"),
        "pe" => Some("Pe"),
        "ka" => Some("Ka"),
        "mi" => Some("Mi"),
        "f" => Some("F"),
        "a" => Some("A"),
        "b" => Some("B"),
        "ah" => Some("AH"),
        "uh" => Some("UH"),
        "oh" => Some("OH"),
        "av" => Some("AV"),
        "jas" => Some("JAS"),
        "amx" => Some("AMX"),
        "vbci" => Some("VBCI"),
        "pantsir" => Some("Pantsir"),
        "strela" => Some("Strela"),
        "osa" => Some("Osa"),
        "tor" => Some("Tor"),
        _ => None,
    };

    if let Some(pref) = hyphen_prefix {
        if tokens.len() >= 2 && tokens[1].chars().next().map(|c| c.is_ascii_digit() || pref == "Pantsir").unwrap_or(false) {
            let mut out = format!("{}-{}", pref, format_model_token(tokens[1]));
            for &rest in &tokens[2..] {
                if pref == "ZSU" && rest.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    out.push('-');
                    out.push_str(&format_model_token(rest));
                } else {
                    out.push(' ');
                    out.push_str(&format_model_token(rest));
                }
            }
            return Some(out);
        }
    }

    let formatted: Vec<String> = tokens.iter().map(|t| format_model_token(t)).collect();
    Some(formatted.join(" "))
}

fn format_model_token(tok: &str) -> String {
    if tok.is_empty() {
        return String::new();
    }
    match tok {
        "leopard" => return "Leopard".to_string(),
        "gepard" => return "Gepard".to_string(),
        "puma" => return "PUMA".to_string(),
        "wiesel" => return "Wiesel".to_string(),
        "flarakrad" => return "FlaRakRad".to_string(),
        "flarakpz" => return "FlaRakPz".to_string(),
        "bradley" => return "Bradley".to_string(),
        "abrams" => return "Abrams".to_string(),
        "adats" => return "ADATS".to_string(),
        "challenger" => return "Challenger".to_string(),
        "chieftain" => return "Chieftain".to_string(),
        "leclerc" => return "Leclerc".to_string(),
        "ariete" => return "Ariete".to_string(),
        "centauro" => return "Centauro".to_string(),
        "merkava" => return "Merkava".to_string(),
        "strv" => return "Strv".to_string(),
        "strf" => return "Strf".to_string(),
        "lvkv" => return "Lvkv".to_string(),
        "type" => return "Type".to_string(),
        "object" | "obj" => return "Object".to_string(),
        "tunguska" => return "Tunguska".to_string(),
        "shilka" => return "Shilka".to_string(),
        "tornado" => return "Tornado".to_string(),
        "typhoon" => return "Typhoon".to_string(),
        "rafale" => return "Rafale".to_string(),
        "mirage" => return "Mirage".to_string(),
        "harrier" => return "Harrier".to_string(),
        "jaguar" => return "Jaguar".to_string(),
        "phantom" => return "Phantom".to_string(),
        "block" => return "Block".to_string(),
        _ => {}
    }

    // Short alphanumeric model codes (`2s38`, `80bvm`, `90m`, `cv`, `tml`, `sep`, `v2`, `2a7v`) -> UPPERCASE
    if tok.chars().any(|c| c.is_ascii_digit()) || tok.len() <= 4 {
        return tok.to_ascii_uppercase();
    }

    let mut chars = tok.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
}

pub fn canonical_vehicle_fold(raw: &str) -> String {
    let base = prettify_internal_vehicle_id(raw).unwrap_or_else(|| raw.to_string());
    let norm = normalize_vehicle_key(&base);
    let folded = to_latin_folded_key(&norm);
    folded
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn vehicles_refer_to_same_unit(key_a: &str, key_b: &str) -> bool {
    if key_a.is_empty() || key_b.is_empty() {
        return false;
    }
    if key_a == key_b {
        return true;
    }
    // Handle internal suffix variants like `cv90105` (HUD/card) vs `cv90105tml` (`/indicators`),
    // while NEVER conflating distinct numbers like `t80u` vs `t80bvm` or `su25` vs `su25sm3`!
    let (short, long) = if key_a.len() < key_b.len() {
        (key_a, key_b)
    } else {
        (key_b, key_a)
    };
    if short.len() >= 5 && long.starts_with(short) {
        let suffix = &long[short.len()..];
        if matches!(suffix, "tml" | "xc8" | "early" | "late") {
            return true;
        }
    }
    false
}

fn resolve_vehicle_display_and_key(
    raw: &str,
    loadout_db: &LoadoutDatabase,
) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(p) = loadout_db.find_vehicle(trimmed) {
        let key = canonical_vehicle_fold(&p.canonical_name);
        if !key.is_empty() {
            return Some((p.canonical_name.clone(), key));
        }
    }
    let pretty = prettify_internal_vehicle_id(trimmed)?;
    if let Some(p) = loadout_db.find_vehicle(&pretty) {
        let key = canonical_vehicle_fold(&p.canonical_name);
        if !key.is_empty() {
            return Some((p.canonical_name.clone(), key));
        }
    }
    let key = canonical_vehicle_fold(&pretty);
    if key.is_empty() {
        None
    } else {
        Some((pretty, key))
    }
}

pub fn classify_vehicle_class(
    vehicle_name: &str,
    army_hint: Option<&str>,
    tactical_db: &TacticalDatabase,
    loadout_db: &LoadoutDatabase,
) -> VehicleClass {
    let inspect_name = prettify_internal_vehicle_id(vehicle_name)
        .unwrap_or_else(|| vehicle_name.to_string());

    if let Some(profile) = loadout_db
        .find_vehicle(vehicle_name)
        .or_else(|| loadout_db.find_vehicle(&inspect_name))
    {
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

    let key = normalize_vehicle_key(&inspect_name);
    if is_scout_uav_or_lt(&key) {
        return VehicleClass::LightTank;
    }

    match tactical_db.classify(&inspect_name) {
        ThreatCategory::Spaa => VehicleClass::Spaa,
        ThreatCategory::AtgmHeli => VehicleClass::Helicopter,
        ThreatCategory::NukeCarrier => VehicleClass::Bomber,
        ThreatCategory::DangerousCas => {
            if key.contains("су-25") || key.contains("su-25") || key.contains("a-10") || key.contains("су-39") || key.contains("su-39") {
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
                if a == "air" || a == "aircraft" {
                    return VehicleClass::Fighter;
                }
                if a == "heli" || a == "helicopter" {
                    return VehicleClass::Helicopter;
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

    #[test]
    fn ground_rb_sp_and_active_vehicle_sync_across_multiple_deaths_and_respawns() {
        let tdb = TacticalDatabase::load_embedded_defaults();
        let ldb = LoadoutDatabase::load();
        let mut adv = TacticalAdvisor::new();

        // 1. Pre-battle Spawn Screen: 450 SP, selected Т-80БВМ for 150 SP
        adv.apply_spawn_screen_observation(
            SpawnScreenObservation {
                sp_balance: Some(450),
                selected_vehicle: Some("Т-80БВМ".into()),
                selected_cost_sp: Some(150),
                cost_is_red: false,
                has_backup_badge: false,
                detected_preset_text: None,
            },
            &tdb,
            &ldb,
        );
        let pre_snap = adv.build_snapshot(&ldb);
        assert!(!pre_snap.in_active_vehicle);
        assert_eq!(pre_snap.sp_balance, Some(450));
        assert_eq!(pre_snap.deduction_sp, Some(150));
        assert_eq!(pre_snap.outcome_text, "Остаток: 300 ОВ");

        // 2. Life #1 spawn via `/indicators` (`tankModels/ussr_t_80bvm`) -> keeps Cyrillic "Т-80БВМ" & deducts 150 SP!
        adv.record_player_spawn("tankModels/ussr_t_80bvm", Some("tank"), &tdb, &ldb);
        let life1 = adv.build_snapshot(&ldb);
        assert!(life1.in_active_vehicle);
        assert_eq!(life1.selected_vehicle, "Т-80БВМ");
        assert_eq!(life1.selected_class, "ОБТ / Средний танк");
        assert_eq!(life1.sp_balance, Some(300));
        assert_eq!(life1.deduction_sp, None);
        assert_eq!(life1.spawn_count, 1);

        // 3. Player opens Tab scoreboard mid-battle after scoring a kill -> SP balance syncs to 720!
        adv.apply_tab_observation(TabScoreboardObservation {
            sp_balance: Some(720),
            ..Default::default()
        });
        assert_eq!(adv.build_snapshot(&ldb).sp_balance, Some(720));

        // 4. Player dies in HUD -> lingering killcam `/indicators` for burning wreck MUST be ignored!
        adv.mark_player_died_in_hud("Т-80БВМ", &tdb, &ldb);
        assert!(!adv.is_in_active_vehicle());
        adv.record_player_spawn("tankModels/ussr_t_80bvm", Some("tank"), &tdb, &ldb);
        assert!(!adv.is_in_active_vehicle());
        assert_eq!(adv.build_snapshot(&ldb).spawn_count, 1);
        assert_eq!(adv.build_snapshot(&ldb).sp_balance, Some(720));

        // 5. Life #2: Player quickly double-clicks 2С38 (`tankModels/ussr_2s38`) without waiting for card OCR!
        //    `selected_vehicle` and `selected_class` MUST immediately switch to 2S38 / Лёгкий танк!
        adv.on_indicators_invalid();
        adv.record_player_spawn("tankModels/ussr_2s38", Some("tank"), &tdb, &ldb);
        let life2_ind = adv.build_snapshot(&ldb);
        assert!(life2_ind.in_active_vehicle);
        assert_eq!(life2_ind.selected_vehicle, "2S38");
        assert_eq!(life2_ind.selected_class, "Лёгкий танк");
        assert_eq!(life2_ind.spawn_count, 2);

        // 6. HUD kill in 2С38 upgrades "2S38" -> "2С38" WITHOUT adding a duplicate spawn!
        adv.observe_active_hud_vehicle("2С38", &tdb, &ldb);
        let life2_hud = adv.build_snapshot(&ldb);
        assert_eq!(life2_hud.selected_vehicle, "2С38");
        assert_eq!(life2_hud.spawn_count, 2);

        // 7. Scout Micro-UAV camera switch & return to 2С38 MUST NOT log a fake Backup spawn!
        adv.record_player_spawn("uav_quadcopter", Some("air"), &tdb, &ldb);
        assert_eq!(adv.build_snapshot(&ldb).selected_vehicle, "Развед. БПЛА");
        adv.record_player_spawn("tankModels/ussr_2s38", Some("tank"), &tdb, &ldb);
        let after_uav = adv.build_snapshot(&ldb);
        assert_eq!(after_uav.selected_vehicle, "2С38");
        assert_eq!(after_uav.spawn_count, 2);
        assert!(!after_uav.price_modifiers_line.contains("дублёр"));

        // 8. Death #2 -> Life #3 in Pantsir-S1 (`tankModels/ussr_pantsyr_s1`) -> Death #3 -> Life #4 in Су-30СМ2!
        adv.mark_player_died_in_hud("2С38", &tdb, &ldb);
        adv.on_indicators_invalid();
        adv.record_player_spawn("tankModels/ussr_pantsyr_s1", Some("tank"), &tdb, &ldb);
        let life3 = adv.build_snapshot(&ldb);
        assert_eq!(life3.selected_vehicle, "Pantsir-S1");
        assert_eq!(life3.selected_class, "ЗСУ");
        assert_eq!(life3.spawn_count, 3);

        adv.observe_active_hud_vehicle("Панцирь-С1", &tdb, &ldb);
        assert_eq!(adv.build_snapshot(&ldb).selected_vehicle, "Панцирь-С1");
        assert_eq!(adv.build_snapshot(&ldb).spawn_count, 3);

        adv.mark_player_died_in_hud("Панцирь-С1", &tdb, &ldb);
        adv.on_indicators_invalid();
        adv.record_player_spawn("su_30sm2", Some("air"), &tdb, &ldb);
        let life4 = adv.build_snapshot(&ldb);
        assert_eq!(life4.selected_vehicle, "Су-30СМ2");
        assert_eq!(life4.selected_class, "Истребитель");
        assert_eq!(life4.spawn_count, 4);
    }
}
