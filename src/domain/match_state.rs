use crate::domain::parser::CombatEvent;
use crate::domain::state::ConnectionState;
use crate::domain::stats_tracker::MatchOutcome;
use crate::net::endpoints::{MapInfoResponse, MissionResponse};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Minimum continuous duration (seconds) without an active match (in Hangar or API unreachable)
/// required to transition `in_match: true -> false`. Prevents single timeouts, freezes, respawns,
/// or spectator transitions from splitting one battle into two.
pub const EXIT_DEBOUNCE_SECS: u64 = 7;

/// Brief grace period when already in Hangar before switching UI badge to `GameOffline` on a single blip.
const HANGAR_OFFLINE_GRACE_SECS: u64 = 4;

#[derive(Debug, Clone)]
pub enum ApiProbeResult {
    Unavailable,
    Reachable {
        map_info: MapInfoResponse,
        mission: Option<MissionResponse>,
        state_valid: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchTransition {
    None,
    EnteredMatch {
        match_id: String,
        fingerprint: String,
        entered_at_unix: u64,
    },
    /// Rapid transition from one match directly into another (`map_generation` changed without a 7s hangar gap)
    SwitchedMatch {
        prev_outcome: Option<MatchOutcome>,
        match_id: String,
        fingerprint: String,
        entered_at_unix: u64,
    },
    OutcomeRecorded(MatchOutcome),
    ExitedMatch {
        outcome: Option<MatchOutcome>,
    },
}

/// Deterministic Hangar ↔ Battle State Machine.
///
/// Guarantees:
/// - `in_match` transitions `false -> true` strictly ONCE per confirmed real match (+1 match).
/// - Hangar, loading screens, and Test Drive (Пробный выезд) are excluded.
/// - While `in_match == true`, vehicle switches (tank ↔ plane ↔ heli ↔ SPAA), deaths, respawns,
///   spectator mode, `hudmsg` hiccups, and short (< 7s) API timeouts NEVER reset or split the match.
/// - Rapid back-to-back battles with a new `map_generation` cleanly trigger `SwitchedMatch`.
/// - Exiting a match (`in_match: true -> false`) requires `EXIT_DEBOUNCE_SECS` (7s) continuously
///   in Hangar or with API unreachable.
pub struct MatchStateMachine {
    in_match: bool,
    active_match_id: Option<String>,
    active_match_fingerprint: Option<String>,
    active_map_generation: Option<u64>,
    inactive_since: Option<Instant>,
    last_reachable_at: Option<Instant>,
    non_battle_connection: ConnectionState,
    /// Distinct player canonical keys (excluding local player) seen while evaluating a candidate map.
    candidate_other_players: HashSet<String>,
    candidate_has_combat_event: bool,
    outcome_emitted_for_match: bool,
}

impl Default for MatchStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl MatchStateMachine {
    pub fn new() -> Self {
        Self {
            in_match: false,
            active_match_id: None,
            active_match_fingerprint: None,
            active_map_generation: None,
            inactive_since: None,
            last_reachable_at: None,
            non_battle_connection: ConnectionState::GameOffline,
            candidate_other_players: HashSet::with_capacity(16),
            candidate_has_combat_event: false,
            outcome_emitted_for_match: false,
        }
    }

    pub fn in_match(&self) -> bool {
        self.in_match
    }

    #[allow(dead_code)]
    pub fn active_match_id(&self) -> Option<&str> {
        self.active_match_id.as_deref()
    }

    pub fn connection_state(&self) -> ConnectionState {
        if self.in_match {
            ConnectionState::InBattle
        } else {
            self.non_battle_connection
        }
    }

    /// Feeds parsed `/hudmsg` events during candidate confirmation so real multiplayer activity
    /// confirms battle entry (and distinguishes real matches from Test Drive).
    pub fn observe_hud_events(&mut self, events: &[CombatEvent], my_canonical_nick: &str) {
        if self.in_match || events.is_empty() {
            return;
        }
        for ev in events {
            match ev {
                CombatEvent::Kill {
                    attacker, victim, ..
                }
                | CombatEvent::CriticalOrFire {
                    attacker, victim, ..
                } => {
                    self.candidate_has_combat_event = true;
                    self.record_candidate_player(&attacker.canonical_key, my_canonical_nick);
                    self.record_candidate_player(&victim.canonical_key, my_canonical_nick);
                }
                CombatEvent::DirectAssist {
                    assistant, victim, ..
                } => {
                    self.candidate_has_combat_event = true;
                    if let Some(a) = assistant {
                        self.record_candidate_player(&a.canonical_key, my_canonical_nick);
                    }
                    if let Some(v) = victim {
                        self.record_candidate_player(&v.canonical_key, my_canonical_nick);
                    }
                }
                CombatEvent::SelfDeath { victim, .. } => {
                    self.candidate_has_combat_event = true;
                    self.record_candidate_player(&victim.canonical_key, my_canonical_nick);
                }
                CombatEvent::ZoneCapture { actor, .. } => {
                    self.candidate_has_combat_event = true;
                    if let Some(a) = actor {
                        self.record_candidate_player(&a.canonical_key, my_canonical_nick);
                    }
                }
                CombatEvent::PlayerSpottedAlive { actor, .. } => {
                    self.candidate_has_combat_event = true;
                    self.record_candidate_player(&actor.canonical_key, my_canonical_nick);
                }
                CombatEvent::PlayerDisconnected { canonical_key, .. } => {
                    self.candidate_has_combat_event = true;
                    self.record_candidate_player(canonical_key, my_canonical_nick);
                }
            }
        }
    }

    fn record_candidate_player(&mut self, key: &str, my_canonical_nick: &str) {
        if !key.is_empty() && (my_canonical_nick.is_empty() || key != my_canonical_nick) {
            self.candidate_other_players.insert(key.to_string());
        }
    }

    fn clear_candidate(&mut self) {
        self.candidate_other_players.clear();
        self.candidate_has_combat_event = false;
    }

    pub fn update(
        &mut self,
        probe: ApiProbeResult,
        now: Instant,
        now_unix: u64,
    ) -> MatchTransition {
        match probe {
            ApiProbeResult::Unavailable => self.handle_inactive(now, true, None),
            ApiProbeResult::Reachable {
                map_info,
                mission,
                state_valid,
            } => {
                self.last_reachable_at = Some(now);
                let outcome = mission.as_ref().and_then(extract_outcome);

                if !map_info.valid {
                    self.non_battle_connection = ConnectionState::InHangar;
                    return self.handle_inactive(now, false, outcome);
                }

                // `/map_info.json` reports valid=true
                let explicit_test_drive = mission
                    .as_ref()
                    .map(|m| m.is_explicit_test_drive_or_tutorial())
                    .unwrap_or(false);

                if self.in_match {
                    // Already in a confirmed match: cancel any pending exit debounce.
                    // Never break match on vehicle change, respawn, spectator (`state_valid=false`),
                    // or mission finish screen (wait for 7s debounced return to Hangar).
                    // HOWEVER, if `map_generation` genuinely changed to a new valid real battle
                    // (e.g. player queued into a new match faster than 7s), switch cleanly!
                    let new_gen = map_info.map_generation.filter(|&g| g > 0);
                    let gen_changed = match (self.active_map_generation, new_gen) {
                        (Some(old_g), Some(ng)) => old_g != ng,
                        _ => false,
                    };

                    if gen_changed && !explicit_test_drive {
                        let mission_status = mission
                            .as_ref()
                            .map(|m| m.normalized_status())
                            .unwrap_or_default();
                        let has_real_obj = mission
                            .as_ref()
                            .map(|m| m.has_real_objectives())
                            .unwrap_or(false);
                        // Require real mission objectives (never treat objective-less Test Drive as SwitchedMatch!)
                        if mission_status == "running" && has_real_obj {
                            let prev_outcome = None;
                            let fingerprint = build_match_fingerprint(&map_info, mission.as_ref());
                            let match_id = format!("{}@{}", fingerprint, now_unix);
                            self.active_match_id = Some(match_id.clone());
                            self.active_match_fingerprint = Some(fingerprint.clone());
                            self.active_map_generation = new_gen;
                            self.inactive_since = None;
                            self.outcome_emitted_for_match = false;
                            self.clear_candidate();
                            return MatchTransition::SwitchedMatch {
                                prev_outcome,
                                match_id,
                                fingerprint,
                                entered_at_unix: now_unix,
                            };
                        }
                    }

                    self.inactive_since = None;
                    if let Some(out) = outcome {
                        if !self.outcome_emitted_for_match {
                            self.outcome_emitted_for_match = true;
                            return MatchTransition::OutcomeRecorded(out);
                        }
                    }
                    return MatchTransition::None;
                }

                // Currently NOT in match (`in_match == false`): evaluate entry conditions
                self.non_battle_connection = ConnectionState::InHangar;

                if explicit_test_drive {
                    self.clear_candidate();
                    return MatchTransition::None;
                }

                let mission_status = mission
                    .as_ref()
                    .map(|m| m.normalized_status())
                    .unwrap_or_default();
                let mission_running = mission_status == "running";
                let has_real_objectives = mission
                    .as_ref()
                    .map(|m| m.has_real_objectives())
                    .unwrap_or(false);

                // Multiplayer proof via other players in combat log (protects against Test Drive
                // when `/mission.json` has empty objectives, while still allowing objective-less
                // multiplayer battles).
                let has_multiplayer_proof = self.candidate_other_players.len() >= 2;

                // Ensure we are past the loading screen: either player spawned into a vehicle
                // (`/state` valid=true) OR live battle events have already started arriving.
                let past_loading_screen = state_valid || self.candidate_has_combat_event;

                let confirmed_real_match = (has_real_objectives
                    && mission_running
                    && past_loading_screen)
                    || (has_multiplayer_proof && (mission_running || state_valid));

                if confirmed_real_match {
                    let fingerprint = build_match_fingerprint(&map_info, mission.as_ref());
                    let match_id = format!("{}@{}", fingerprint, now_unix);
                    self.in_match = true;
                    self.active_match_id = Some(match_id.clone());
                    self.active_match_fingerprint = Some(fingerprint.clone());
                    self.active_map_generation = map_info.map_generation.filter(|&g| g > 0);
                    self.inactive_since = None;
                    self.outcome_emitted_for_match = false;
                    self.clear_candidate();

                    return MatchTransition::EnteredMatch {
                        match_id,
                        fingerprint,
                        entered_at_unix: now_unix,
                    };
                }

                MatchTransition::None
            }
        }
    }

    fn handle_inactive(
        &mut self,
        now: Instant,
        api_unavailable: bool,
        outcome: Option<MatchOutcome>,
    ) -> MatchTransition {
        if !self.in_match {
            self.clear_candidate();
            if api_unavailable {
                let within_grace = self
                    .last_reachable_at
                    .map(|ts| now.duration_since(ts) < Duration::from_secs(HANGAR_OFFLINE_GRACE_SECS))
                    .unwrap_or(false);
                if !within_grace {
                    self.non_battle_connection = ConnectionState::GameOffline;
                }
            } else {
                self.non_battle_connection = ConnectionState::InHangar;
            }
            return MatchTransition::None;
        }

        // Currently in match: apply strict exit debounce (`EXIT_DEBOUNCE_SECS` = 7s)
        let since = *self.inactive_since.get_or_insert(now);
        let pending_outcome = if let Some(out) = outcome {
            if !self.outcome_emitted_for_match {
                self.outcome_emitted_for_match = true;
                Some(out)
            } else {
                None
            }
        } else {
            None
        };

        if now.duration_since(since) >= Duration::from_secs(EXIT_DEBOUNCE_SECS) {
            self.in_match = false;
            self.active_match_id = None;
            self.active_match_fingerprint = None;
            self.active_map_generation = None;
            self.inactive_since = None;
            self.outcome_emitted_for_match = false;
            self.clear_candidate();
            self.non_battle_connection = if api_unavailable {
                ConnectionState::GameOffline
            } else {
                ConnectionState::InHangar
            };
            return MatchTransition::ExitedMatch {
                outcome: pending_outcome,
            };
        }

        if let Some(out) = pending_outcome {
            MatchTransition::OutcomeRecorded(out)
        } else {
            MatchTransition::None
        }
    }
}

fn extract_outcome(mission: &MissionResponse) -> Option<MatchOutcome> {
    let status = mission.normalized_status();
    if status.contains("success") {
        Some(MatchOutcome::Victory)
    } else if status.contains("fail") {
        Some(MatchOutcome::Defeat)
    } else {
        None
    }
}

/// Builds a match fingerprint that stays invariant across tank/aircraft/heli respawns
/// inside the same battle (uses `map_generation` + `/mission.json` objectives hash,
/// never volatile air-vs-ground map bounds).
fn build_match_fingerprint(map_info: &MapInfoResponse, mission: Option<&MissionResponse>) -> String {
    let gen_part = match map_info.map_generation {
        Some(g) if g > 0 => format!("gen{}", g),
        _ => "gen0".to_string(),
    };
    let grid_part = format!(
        "{}x{}",
        map_info.grid_size[0].round() as i64,
        map_info.grid_size[1].round() as i64
    );
    let mission_part = mission
        .map(|m| m.mission_fingerprint())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "noobj".to_string());
    format!("{}:{}:{}", gen_part, grid_part, mission_part)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::vehicle_db::LocalePatterns;
    use crate::domain::parser::parse_hud_message;
    use crate::net::endpoints::MissionObjective;

    fn real_battle_mission(status: &str) -> MissionResponse {
        MissionResponse {
            status: status.to_string(),
            objectives: vec![MissionObjective {
                primary: true,
                status: "in_progress".to_string(),
                text: "Захватите и удерживайте стратегические точки".to_string(),
            }],
        }
    }

    fn valid_map(map_gen: u64, min: [f64; 2], max: [f64; 2]) -> MapInfoResponse {
        MapInfoResponse {
            valid: true,
            map_generation: Some(map_gen),
            grid_size: [4000.0, 4000.0],
            grid_steps: [400.0, 400.0],
            map_min: min,
            map_max: max,
        }
    }

    #[test]
    fn excludes_hangar_loading_and_test_drive() {
        let mut sm = MatchStateMachine::new();
        let t0 = Instant::now();

        // 1. Hangar -> never enters
        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: MapInfoResponse {
                    valid: false,
                    ..Default::default()
                },
                mission: None,
                state_valid: false,
            },
            t0,
            1000,
        );
        assert_eq!(tr, MatchTransition::None);
        assert!(!sm.in_match());

        // 2. Test Drive (map_info valid + state valid, empty objectives, 0 other players) -> excluded!
        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: valid_map(1, [-2000.0, -2000.0], [2000.0, 2000.0]),
                mission: Some(MissionResponse {
                    status: "running".to_string(),
                    objectives: vec![],
                }),
                state_valid: true,
            },
            t0 + Duration::from_secs(2),
            1002,
        );
        assert_eq!(tr, MatchTransition::None);
        assert!(!sm.in_match());

        // 3. Explicit tutorial objective -> excluded even with state valid!
        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: valid_map(2, [-2000.0, -2000.0], [2000.0, 2000.0]),
                mission: Some(MissionResponse {
                    status: "running".to_string(),
                    objectives: vec![MissionObjective {
                        primary: true,
                        status: "in_progress".to_string(),
                        text: "Пробный выезд: уничтожьте мишени".to_string(),
                    }],
                }),
                state_valid: true,
            },
            t0 + Duration::from_secs(4),
            1004,
        );
        assert_eq!(tr, MatchTransition::None);
        assert!(!sm.in_match());

        // 4. Loading screen (map valid + objectives present, but state_valid=false and no events yet) -> waits!
        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: valid_map(3, [-2000.0, -2000.0], [2000.0, 2000.0]),
                mission: Some(real_battle_mission("running")),
                state_valid: false,
            },
            t0 + Duration::from_secs(6),
            1006,
        );
        assert_eq!(tr, MatchTransition::None);
        assert!(!sm.in_match());

        // 5. Player spawns (state_valid=true) -> enters strictly ONCE!
        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: valid_map(3, [-2000.0, -2000.0], [2000.0, 2000.0]),
                mission: Some(real_battle_mission("running")),
                state_valid: true,
            },
            t0 + Duration::from_secs(8),
            1008,
        );
        assert!(matches!(tr, MatchTransition::EnteredMatch { .. }));
        assert!(sm.in_match());
    }

    #[test]
    fn survives_timeouts_vehicle_switches_spectator_and_debounces_exit() {
        let mut sm = MatchStateMachine::new();
        let t0 = Instant::now();

        // Enter match
        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: valid_map(10, [-2000.0, -2000.0], [2000.0, 2000.0]),
                mission: Some(real_battle_mission("running")),
                state_valid: true,
            },
            t0,
            2000,
        );
        assert!(matches!(tr, MatchTransition::EnteredMatch { .. }));
        let initial_id = sm.active_match_id().unwrap().to_string();

        // Switch from tank to aircraft (map_min/map_max change drastically!) -> MUST NOT split match!
        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: valid_map(10, [-32000.0, -32000.0], [32000.0, 32000.0]),
                mission: Some(real_battle_mission("running")),
                state_valid: true,
            },
            t0 + Duration::from_secs(20),
            2020,
        );
        assert_eq!(tr, MatchTransition::None);
        assert_eq!(sm.active_match_id(), Some(initial_id.as_str()));

        // Death / Spectator mode (`state_valid = false`) -> MUST NOT exit or split!
        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: valid_map(10, [-2000.0, -2000.0], [2000.0, 2000.0]),
                mission: Some(real_battle_mission("running")),
                state_valid: false,
            },
            t0 + Duration::from_secs(30),
            2030,
        );
        assert_eq!(tr, MatchTransition::None);
        assert!(sm.in_match());

        // Short 4-second API timeout -> MUST NOT exit or split!
        assert_eq!(
            sm.update(ApiProbeResult::Unavailable, t0 + Duration::from_secs(40), 2040),
            MatchTransition::None
        );
        assert_eq!(
            sm.update(ApiProbeResult::Unavailable, t0 + Duration::from_secs(44), 2044),
            MatchTransition::None
        );
        assert!(sm.in_match());

        // API recovers at +45s -> still the EXACT SAME match, zero extra count!
        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: valid_map(10, [-2000.0, -2000.0], [2000.0, 2000.0]),
                mission: Some(real_battle_mission("running")),
                state_valid: true,
            },
            t0 + Duration::from_secs(45),
            2045,
        );
        assert_eq!(tr, MatchTransition::None);
        assert_eq!(sm.active_match_id(), Some(initial_id.as_str()));

        // Return to Hangar: must wait full EXIT_DEBOUNCE_SECS (7s) before exiting!
        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: MapInfoResponse {
                    valid: false,
                    ..Default::default()
                },
                mission: Some(real_battle_mission("success")),
                state_valid: false,
            },
            t0 + Duration::from_secs(100),
            2100,
        );
        assert_eq!(tr, MatchTransition::OutcomeRecorded(MatchOutcome::Victory));
        assert!(sm.in_match());

        // Still < 7s -> still in_match
        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: MapInfoResponse {
                    valid: false,
                    ..Default::default()
                },
                mission: None,
                state_valid: false,
            },
            t0 + Duration::from_secs(106),
            2106,
        );
        assert_eq!(tr, MatchTransition::None);
        assert!(sm.in_match());

        // At +7s continuously in Hangar -> cleanly exits!
        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: MapInfoResponse {
                    valid: false,
                    ..Default::default()
                },
                mission: None,
                state_valid: false,
            },
            t0 + Duration::from_secs(107),
            2107,
        );
        assert!(matches!(tr, MatchTransition::ExitedMatch { .. }));
        assert!(!sm.in_match());
        assert_eq!(sm.connection_state(), ConnectionState::InHangar);
    }

    #[test]
    fn objective_less_multiplayer_match_confirmed_by_other_players_in_hud() {
        let mut sm = MatchStateMachine::new();
        let locale = LocalePatterns::default();
        let t0 = Instant::now();

        let ev = parse_hud_message(
            "PlayerA (Т-80БВМ) уничтожил PlayerB (Leopard 2A7V)",
            false,
            &locale,
        )
        .unwrap();
        sm.observe_hud_events(&[ev], "miltunya");

        let tr = sm.update(
            ApiProbeResult::Reachable {
                map_info: valid_map(12, [-2000.0, -2000.0], [2000.0, 2000.0]),
                mission: Some(MissionResponse {
                    status: "running".to_string(),
                    objectives: vec![],
                }),
                state_valid: true,
            },
            t0,
            3000,
        );
        assert!(matches!(tr, MatchTransition::EnteredMatch { .. }));
        assert!(sm.in_match());
    }

    #[test]
    fn detects_rapid_back_to_back_match_switch_on_new_map_generation() {
        let mut sm = MatchStateMachine::new();
        let t0 = Instant::now();

        let tr1 = sm.update(
            ApiProbeResult::Reachable {
                map_info: valid_map(20, [-2000.0, -2000.0], [2000.0, 2000.0]),
                mission: Some(real_battle_mission("running")),
                state_valid: true,
            },
            t0,
            4000,
        );
        assert!(matches!(tr1, MatchTransition::EnteredMatch { .. }));

        // Brief 2-second hangar visit (< 7s debounce), then immediately into map_generation 21
        let _ = sm.update(
            ApiProbeResult::Reachable {
                map_info: MapInfoResponse {
                    valid: false,
                    ..Default::default()
                },
                mission: None,
                state_valid: false,
            },
            t0 + Duration::from_secs(60),
            4060,
        );

        let tr2 = sm.update(
            ApiProbeResult::Reachable {
                map_info: valid_map(21, [-2000.0, -2000.0], [2000.0, 2000.0]),
                mission: Some(real_battle_mission("running")),
                state_valid: true,
            },
            t0 + Duration::from_secs(62),
            4062,
        );
        assert!(matches!(tr2, MatchTransition::SwitchedMatch { .. }));
        assert!(sm.in_match());
    }
}
