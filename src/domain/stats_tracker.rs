use crate::config::vehicle_db::{ScoringRules, TacticalDatabase};
use crate::config::AppConfig;
use crate::domain::parser::{normalize_player_identity, CombatEvent};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SESSION_SCHEMA_VERSION: u32 = 1;
/// If the app restarts mid-battle with the exact same map/mission fingerprint within 30 minutes,
/// do not double-count the same battle as a second match.
const MID_MATCH_RESUME_WINDOW_SECS: u64 = 30 * 60;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct MatchPersonalStats {
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    pub estimated_score: u32,
}

impl MatchPersonalStats {
    pub fn kd_ratio(&self) -> f32 {
        if self.deaths == 0 {
            self.kills as f32
        } else {
            (self.kills as f32) / (self.deaths as f32)
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionAggregateStats {
    pub matches_played: u32,
    pub matches_won: u32,
    pub matches_lost: u32,
    pub total_kills: u32,
    pub total_deaths: u32,
    pub total_assists: u32,
}

impl SessionAggregateStats {
    pub fn total_kd(&self) -> f32 {
        if self.total_deaths == 0 {
            self.total_kills as f32
        } else {
            (self.total_kills as f32) / (self.total_deaths as f32)
        }
    }

    pub fn winrate_pct(&self) -> f32 {
        let decided = self.matches_won + self.matches_lost;
        if decided == 0 {
            0.0
        } else {
            (self.matches_won as f32 * 100.0) / (decided as f32)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedSession {
    pub schema_version: u32,
    pub stats: SessionAggregateStats,
    pub active_match_fingerprint: Option<String>,
    pub active_match_started_unix: u64,
    pub updated_at_unix: u64,
}

impl Default for PersistedSession {
    fn default() -> Self {
        Self {
            schema_version: SESSION_SCHEMA_VERSION,
            stats: SessionAggregateStats::default(),
            active_match_fingerprint: None,
            active_match_started_unix: 0,
            updated_at_unix: 0,
        }
    }
}

impl PersistedSession {
    pub fn load_default() -> Self {
        Self::load_from_path(&AppConfig::session_file_path())
    }

    pub fn load_from_path(path: &Path) -> Self {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(mut parsed) = serde_json::from_str::<Self>(&raw) {
                parsed.schema_version = SESSION_SCHEMA_VERSION;
                return parsed;
            }
        }
        Self::default()
    }

    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let serialized = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        let tmp_path = path.with_extension("json.tmp");
        fs::write(&tmp_path, &serialized)?;
        if fs::rename(&tmp_path, path).is_err() {
            // Fallback for Windows edge cases where destination file is momentarily locked
            fs::write(path, &serialized)?;
            let _ = fs::remove_file(&tmp_path);
        }
        Ok(())
    }
}

pub fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchOutcome {
    Victory,
    Defeat,
}

/// Tracks total current-battle K/D/A (across all vehicles used by the player in the match)
/// + real-time persistent Session Stats stored in `session.json`.
/// Session stats NEVER reset automatically on app exit, game restart, or returning to Hangar;
/// they reset exclusively via `reset_session()`.
pub struct StatsTracker {
    my_canonical_nick: String,
    pub current: MatchPersonalStats,
    pub session: SessionAggregateStats,
    /// Enemies critically hit / set afire by player -> timestamp (for fallback Assist attribution)
    damaged_targets: HashMap<String, Instant>,
    active_match_id: Option<String>,
    active_match_fingerprint: Option<String>,
    active_match_started_unix: u64,
    match_counted_in_session: bool,
    outcome_recorded_in_session: bool,
    storage_path: Option<PathBuf>,
}

impl StatsTracker {
    pub fn new_persistent(player_nickname: &str) -> Self {
        Self::with_storage_path(player_nickname, Some(AppConfig::session_file_path()))
    }

    pub fn with_storage_path(player_nickname: &str, storage_path: Option<PathBuf>) -> Self {
        let persisted = storage_path
            .as_deref()
            .map(PersistedSession::load_from_path)
            .unwrap_or_default();

        Self {
            my_canonical_nick: normalize_player_identity(player_nickname),
            current: MatchPersonalStats::default(),
            session: persisted.stats,
            damaged_targets: HashMap::with_capacity(16),
            active_match_id: None,
            active_match_fingerprint: persisted.active_match_fingerprint,
            active_match_started_unix: persisted.active_match_started_unix,
            match_counted_in_session: false,
            outcome_recorded_in_session: false,
            storage_path,
        }
    }

    pub fn set_player_nickname(&mut self, raw_nick: &str) {
        self.my_canonical_nick = normalize_player_identity(raw_nick);
    }

    pub fn persist_now(&self) {
        let Some(path) = self.storage_path.as_deref() else {
            return;
        };
        let payload = PersistedSession {
            schema_version: SESSION_SCHEMA_VERSION,
            stats: self.session,
            active_match_fingerprint: self.active_match_fingerprint.clone(),
            active_match_started_unix: self.active_match_started_unix,
            updated_at_unix: current_unix_secs(),
        };
        let _ = payload.save_to_path(path);
    }

    /// Called strictly ONCE when the match state machine transitions `in_match: false -> true`.
    /// Resets current match K/D/A to 0 while accumulating Session Stats.
    /// Avoids double-counting if WT Pulse restarted in the middle of the exact same battle.
    pub fn begin_new_match(&mut self, match_id: String, fingerprint: String, now_unix: u64) {
        let resuming_same_match = !fingerprint.is_empty()
            && self.active_match_fingerprint.as_deref() == Some(fingerprint.as_str())
            && now_unix.saturating_sub(self.active_match_started_unix)
                <= MID_MATCH_RESUME_WINDOW_SECS;

        self.current = MatchPersonalStats::default();
        self.damaged_targets.clear();
        self.active_match_id = Some(match_id);
        self.outcome_recorded_in_session = false;
        self.match_counted_in_session = true;

        if !resuming_same_match {
            self.session.matches_played = self.session.matches_played.saturating_add(1);
            self.active_match_fingerprint = if fingerprint.is_empty() {
                None
            } else {
                Some(fingerprint)
            };
            self.active_match_started_unix = now_unix;
        }

        self.persist_now();
    }

    /// Called strictly AFTER the debounced exit transition `in_match: true -> false`.
    /// Resets per-match K/D/A to 0 while keeping Session Stats completely intact.
    pub fn end_current_match(&mut self) {
        self.current = MatchPersonalStats::default();
        self.damaged_targets.clear();
        self.active_match_id = None;
        self.active_match_fingerprint = None;
        self.active_match_started_unix = 0;
        self.match_counted_in_session = false;
        self.outcome_recorded_in_session = false;
        self.persist_now();
    }

    pub fn record_match_outcome(&mut self, outcome: MatchOutcome) {
        if self.outcome_recorded_in_session || !self.match_counted_in_session {
            return;
        }
        self.outcome_recorded_in_session = true;
        match outcome {
            MatchOutcome::Victory => {
                self.session.matches_won = self.session.matches_won.saturating_add(1)
            }
            MatchOutcome::Defeat => {
                self.session.matches_lost = self.session.matches_lost.saturating_add(1)
            }
        }
        self.persist_now();
    }

    /// Exclusively triggered by the user clicking «Сбросить сессию».
    /// Zeroes all session counters and immediately syncs to `session.json`.
    pub fn reset_session(&mut self, currently_in_match: bool) {
        self.session = SessionAggregateStats::default();
        // If reset while already mid-match, keep match_counted_in_session=true so the ongoing
        // battle does not spuriously add +1 later, while future kills/deaths/assists still sync.
        self.match_counted_in_session = currently_in_match;
        self.outcome_recorded_in_session = false;
        self.persist_now();
    }

    #[allow(dead_code)]
    pub fn active_match_id(&self) -> Option<&str> {
        self.active_match_id.as_deref()
    }

    fn is_me(&self, canonical_key: &str) -> bool {
        !self.my_canonical_nick.is_empty() && canonical_key == self.my_canonical_nick
    }

    /// Ingests a combat event for the player regardless of vehicle class (tank, plane, heli, SPAA, naval).
    /// Updates both current-match K/D/A and Session Stats synchronously and persists changes to disk.
    pub fn ingest_event(
        &mut self,
        event: &CombatEvent,
        db: &TacticalDatabase,
        now: Instant,
    ) -> bool {
        if self.my_canonical_nick.is_empty() {
            return false;
        }

        let rules: ScoringRules = db.scoring;
        let assist_window = Duration::from_secs(rules.assist_window_secs.clamp(30, 90));
        self.damaged_targets
            .retain(|_, ts| now.duration_since(*ts) <= assist_window);

        let before_current = self.current;
        let before_session = self.session;

        match event {
            CombatEvent::Kill {
                attacker, victim, ..
            } => {
                if self.is_me(&attacker.canonical_key) && !self.is_me(&victim.canonical_key) {
                    self.current.kills = self.current.kills.saturating_add(1);
                    self.session.total_kills = self.session.total_kills.saturating_add(1);
                    self.damaged_targets.remove(&victim.canonical_key);
                    let pts = if db.classify(&victim.vehicle).is_air() {
                        rules.air_kill_points
                    } else {
                        rules.kill_points
                    };
                    self.current.estimated_score = self.current.estimated_score.saturating_add(pts);
                } else if self.is_me(&victim.canonical_key) {
                    self.current.deaths = self.current.deaths.saturating_add(1);
                    self.session.total_deaths = self.session.total_deaths.saturating_add(1);
                    self.current.estimated_score =
                        self.current.estimated_score.saturating_add(rules.death_points);
                } else if self.damaged_targets.remove(&victim.canonical_key).is_some() {
                    // Fallback Assist: ally finished off an enemy we crit/burned within assist window
                    self.current.assists = self.current.assists.saturating_add(1);
                    self.session.total_assists = self.session.total_assists.saturating_add(1);
                    self.current.estimated_score =
                        self.current.estimated_score.saturating_add(rules.assist_points);
                }
            }
            CombatEvent::CriticalOrFire {
                attacker, victim, ..
            } => {
                if self.is_me(&attacker.canonical_key) && !self.is_me(&victim.canonical_key) {
                    let first_hit = !self.damaged_targets.contains_key(&victim.canonical_key);
                    self.damaged_targets
                        .insert(victim.canonical_key.clone(), now);
                    if first_hit {
                        self.current.estimated_score = self
                            .current
                            .estimated_score
                            .saturating_add(rules.crit_hit_points);
                    }
                }
            }
            CombatEvent::DirectAssist {
                assistant,
                victim,
                involves_local_player_hint,
            } => {
                let credited_to_me = match assistant {
                    Some(a) => self.is_me(&a.canonical_key),
                    None => *involves_local_player_hint,
                };
                if credited_to_me {
                    if let Some(v) = victim {
                        self.damaged_targets.remove(&v.canonical_key);
                    }
                    self.current.assists = self.current.assists.saturating_add(1);
                    self.session.total_assists = self.session.total_assists.saturating_add(1);
                    self.current.estimated_score =
                        self.current.estimated_score.saturating_add(rules.assist_points);
                }
            }
            CombatEvent::SelfDeath { victim, .. } => {
                if self.is_me(&victim.canonical_key) {
                    self.current.deaths = self.current.deaths.saturating_add(1);
                    self.session.total_deaths = self.session.total_deaths.saturating_add(1);
                } else if self.damaged_targets.remove(&victim.canonical_key).is_some() {
                    // Enemy crashed/bailed out within window after our critical hit
                    self.current.assists = self.current.assists.saturating_add(1);
                    self.session.total_assists = self.session.total_assists.saturating_add(1);
                    self.current.estimated_score =
                        self.current.estimated_score.saturating_add(rules.assist_points);
                }
            }
            CombatEvent::ZoneCapture {
                actor: Some(actor), ..
            } => {
                if self.is_me(&actor.canonical_key) {
                    self.current.estimated_score = self.current.estimated_score.saturating_add(200);
                }
            }
            CombatEvent::ZoneCapture { actor: None, .. } => {}
        }

        if self.session != before_session {
            self.persist_now();
        }

        self.current != before_current || self.session != before_session
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::parser::parse_hud_message;

    #[test]
    fn kda_aggregates_across_tank_plane_heli_spaa_and_persists_session() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "wt_pulse_stats_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        let session_path = tmp_dir.join("session.json");

        let db = TacticalDatabase::load();
        let t0 = Instant::now();

        {
            let mut tracker = StatsTracker::with_storage_path("Miltunya", Some(session_path.clone()));
            tracker.begin_new_match("gen1@100".to_string(), "gen1:objA".to_string(), 100);
            assert_eq!(tracker.session.matches_played, 1);

            // Kill 1 in MBT
            let ev1 = parse_hud_message(
                "=EREST= Miltunya (Т-80БВМ) уничтожил Enemy1 (Leopard 2A7V)",
                false,
                &db.locale,
            )
            .unwrap();
            tracker.ingest_event(&ev1, &db, t0);

            // Death 1 in MBT -> respawn in CAS plane
            let ev2 = parse_hud_message(
                "Enemy2 (Панцирь-С1) уничтожил Miltunya (Т-80БВМ)",
                true,
                &db.locale,
            )
            .unwrap();
            tracker.ingest_event(&ev2, &db, t0 + Duration::from_secs(5));

            // Kill 2 in CAS plane
            let ev3 = parse_hud_message(
                "Miltunya (Су-25СМ3) уничтожил Enemy2 (Панцирь-С1)",
                false,
                &db.locale,
            )
            .unwrap();
            tracker.ingest_event(&ev3, &db, t0 + Duration::from_secs(10));

            // Crit in Heli -> Ally finishes -> Assist 1
            let ev4 = parse_hud_message(
                "Miltunya (Ка-52) поджёг Enemy3 (M1A2 SEP)",
                false,
                &db.locale,
            )
            .unwrap();
            tracker.ingest_event(&ev4, &db, t0 + Duration::from_secs(15));
            let ev5 = parse_hud_message(
                "Ally1 (Т-90М) уничтожил Enemy3 (M1A2 SEP)",
                false,
                &db.locale,
            )
            .unwrap();
            tracker.ingest_event(&ev5, &db, t0 + Duration::from_secs(20));

            // Kill 3 in SPAA
            let ev6 = parse_hud_message(
                "Miltunya (Панцирь-С1) сбил Enemy4 (F-16C)",
                false,
                &db.locale,
            )
            .unwrap();
            tracker.ingest_event(&ev6, &db, t0 + Duration::from_secs(25));

            assert_eq!(tracker.current.kills, 3);
            assert_eq!(tracker.current.deaths, 1);
            assert_eq!(tracker.current.assists, 1);
            assert_eq!(tracker.session.total_kills, 3);
            assert_eq!(tracker.session.total_deaths, 1);
            assert_eq!(tracker.session.total_assists, 1);
            assert_eq!(tracker.session.matches_played, 1);

            tracker.record_match_outcome(MatchOutcome::Victory);
            tracker.end_current_match();
            assert_eq!(tracker.current, MatchPersonalStats::default());
            assert_eq!(tracker.session.matches_won, 1);
        }

        // Simulate app restart: session MUST survive intact from session.json!
        {
            let mut reloaded =
                StatsTracker::with_storage_path("Miltunya", Some(session_path.clone()));
            assert_eq!(reloaded.session.matches_played, 1);
            assert_eq!(reloaded.session.matches_won, 1);
            assert_eq!(reloaded.session.total_kills, 3);
            assert_eq!(reloaded.session.total_deaths, 1);
            assert_eq!(reloaded.session.total_assists, 1);

            // Second match resets current K/D/A, accumulates session
            reloaded.begin_new_match("gen2@500".to_string(), "gen2:objB".to_string(), 500);
            assert_eq!(reloaded.current, MatchPersonalStats::default());
            assert_eq!(reloaded.session.matches_played, 2);

            // Explicit user reset wipes session to 0 and persists
            reloaded.reset_session(false);
            assert_eq!(reloaded.session, SessionAggregateStats::default());
        }

        // Verify reset persisted to disk
        let after_reset = PersistedSession::load_from_path(&session_path);
        assert_eq!(after_reset.stats, SessionAggregateStats::default());

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn mid_battle_app_restart_does_not_double_count_same_match() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "wt_pulse_resume_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        let session_path = tmp_dir.join("session.json");

        {
            let mut tracker = StatsTracker::with_storage_path("Miltunya", Some(session_path.clone()));
            tracker.begin_new_match("gen5@1000".to_string(), "gen5:abc".to_string(), 1000);
            assert_eq!(tracker.session.matches_played, 1);
            // App closes WITHOUT end_current_match()
        }

        {
            let mut tracker = StatsTracker::with_storage_path("Miltunya", Some(session_path.clone()));
            // App reopens 120 seconds later in the SAME match (same fingerprint)
            tracker.begin_new_match("gen5@1120".to_string(), "gen5:abc".to_string(), 1120);
            assert_eq!(tracker.session.matches_played, 1);

            // Exiting to hangar clears active fingerprint
            tracker.end_current_match();

            // Next match MUST increment to 2
            tracker.begin_new_match("gen6@1500".to_string(), "gen6:def".to_string(), 1500);
            assert_eq!(tracker.session.matches_played, 2);
        }

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
