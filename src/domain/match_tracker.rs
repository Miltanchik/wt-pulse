use crate::audio::cues::SoundCueKind;
use crate::config::vehicle_db::{TacticalDatabase, ThreatCategory};
use crate::domain::parser::{normalize_player_identity, ActorUnit, CombatEvent};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const DEAD_ENEMY_RETENTION_SECS: u64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TeamAlignment {
    Friendly,
    Enemy,
    Unknown,
}

/// Weighted Disjoint-Set (Union-Find) with parity bit to solve 2-Coloring IFF over kill-feed interactions.
/// Handles rare friendly-fire teamkills safely: if both players ALREADY belong to confirmed alignments,
/// a teamkill does not invert or corrupt established team assignments.
#[derive(Debug, Default, Clone)]
struct BipartiteTeamGraph {
    parent: HashMap<String, (String, u8)>,
    root_alignment: HashMap<String, TeamAlignment>,
}

impl BipartiteTeamGraph {
    fn clear(&mut self) {
        self.parent.clear();
        self.root_alignment.clear();
    }

    fn ensure_node(&mut self, key: &str) {
        if !self.parent.contains_key(key) {
            self.parent.insert(key.to_string(), (key.to_string(), 0));
            self.root_alignment
                .insert(key.to_string(), TeamAlignment::Unknown);
        }
    }

    fn find(&mut self, key: &str) -> (String, u8) {
        self.ensure_node(key);
        let (p, parity) = self.parent.get(key).cloned().unwrap();
        if p == key {
            return (p, 0);
        }
        let (root, root_parity) = self.find(&p);
        let total_parity = parity ^ root_parity;
        self.parent
            .insert(key.to_string(), (root.clone(), total_parity));
        (root, total_parity)
    }

    fn anchor_player(&mut self, key: &str, alignment: TeamAlignment) {
        if key.is_empty() || alignment == TeamAlignment::Unknown {
            return;
        }
        let (root, parity) = self.find(key);
        // Never overwrite an already-confirmed root alignment unless anchoring the local player themselves
        let existing = self
            .root_alignment
            .get(&root)
            .copied()
            .unwrap_or(TeamAlignment::Unknown);
        if existing != TeamAlignment::Unknown {
            return;
        }
        let root_align = if parity == 0 {
            alignment
        } else {
            flip_alignment(alignment)
        };
        self.root_alignment.insert(root, root_align);
    }

    fn force_anchor_local_player(&mut self, key: &str) {
        if key.is_empty() {
            return;
        }
        let (root, parity) = self.find(key);
        let root_align = if parity == 0 {
            TeamAlignment::Friendly
        } else {
            TeamAlignment::Enemy
        };
        self.root_alignment.insert(root, root_align);
    }

    fn link_opponents(&mut self, a: &str, b: &str) {
        if a.is_empty() || b.is_empty() || a == b {
            return;
        }
        let (root_a, par_a) = self.find(a);
        let (root_b, par_b) = self.find(b);
        if root_a == root_b {
            return;
        }

        let align_a = self.alignment_of(a);
        let align_b = self.alignment_of(b);

        // Guard against rare teamkills: if both are ALREADY confirmed on the same team, ignore edge!
        if align_a != TeamAlignment::Unknown && align_a == align_b {
            return;
        }

        let align_root_a = self
            .root_alignment
            .get(&root_a)
            .copied()
            .unwrap_or(TeamAlignment::Unknown);
        let align_root_b = self
            .root_alignment
            .get(&root_b)
            .copied()
            .unwrap_or(TeamAlignment::Unknown);

        let link_parity = par_a ^ par_b ^ 1;
        self.parent
            .insert(root_b.clone(), (root_a.clone(), link_parity));

        if align_root_a == TeamAlignment::Unknown && align_root_b != TeamAlignment::Unknown {
            let inferred = if link_parity == 0 {
                align_root_b
            } else {
                flip_alignment(align_root_b)
            };
            self.root_alignment.insert(root_a, inferred);
        }
    }

    fn alignment_of(&mut self, key: &str) -> TeamAlignment {
        if !self.parent.contains_key(key) {
            return TeamAlignment::Unknown;
        }
        let (root, parity) = self.find(key);
        let base = self
            .root_alignment
            .get(&root)
            .copied()
            .unwrap_or(TeamAlignment::Unknown);
        if parity == 0 {
            base
        } else {
            flip_alignment(base)
        }
    }
}

fn flip_alignment(a: TeamAlignment) -> TeamAlignment {
    match a {
        TeamAlignment::Friendly => TeamAlignment::Enemy,
        TeamAlignment::Enemy => TeamAlignment::Friendly,
        TeamAlignment::Unknown => TeamAlignment::Unknown,
    }
}

#[derive(Debug, Clone)]
pub struct TrackedPlayerRecord {
    pub display_name: String,
    pub vehicle: String,
    pub category: ThreatCategory,
    pub alive: bool,
    pub died_at: Option<Instant>,
    pub is_revenge_threat: bool,
    pub alignment: TeamAlignment,
    pub alerted_for_vehicle: Option<String>,
}

#[derive(Debug, Clone)]
struct RevengeWatchEntry {
    killed_at: Instant,
    triggered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EnemyDisplayRow {
    pub display_name: String,
    pub vehicle: String,
    pub category_rank: u8,
    pub category: ThreatCategory,
    pub alive: bool,
    pub is_revenge_threat: bool,
    pub is_ally: bool,
}

pub struct MatchTracker {
    players: HashMap<String, TrackedPlayerRecord>,
    team_graph: BipartiteTeamGraph,
    revenge_watchlist: HashMap<String, RevengeWatchEntry>,
    my_canonical_nick: String,
}

impl MatchTracker {
    pub fn new(player_nickname: &str) -> Self {
        let mut tracker = Self {
            players: HashMap::with_capacity(36),
            team_graph: BipartiteTeamGraph::default(),
            revenge_watchlist: HashMap::with_capacity(16),
            my_canonical_nick: String::new(),
        };
        tracker.set_player_nickname(player_nickname);
        tracker
    }

    pub fn set_player_nickname(&mut self, raw_nick: &str) {
        let norm = normalize_player_identity(raw_nick);
        self.my_canonical_nick = norm.clone();
        if !norm.is_empty() {
            self.team_graph.force_anchor_local_player(&norm);
            self.refresh_all_alignments();
        }
    }

    pub fn reset_match(&mut self) {
        self.players.clear();
        self.team_graph.clear();
        self.revenge_watchlist.clear();
        if !self.my_canonical_nick.is_empty() {
            self.team_graph
                .force_anchor_local_player(&self.my_canonical_nick);
        }
    }

    /// Removes destroyed vehicles strictly once they cross the 15.0-second mark after death.
    /// Returns `true` ONLY at the exact moment one or more expired rows are removed,
    /// avoiding per-second UI redraws.
    pub fn evict_expired_dead(&mut self, now: Instant) -> bool {
        let ttl = Duration::from_secs(DEAD_ENEMY_RETENTION_SECS);
        let before_len = self.players.len();
        self.players.retain(|_, rec| {
            if rec.alive {
                return true;
            }
            match rec.died_at {
                Some(ts) => now.duration_since(ts) < ttl,
                None => false,
            }
        });
        self.players.len() != before_len
    }

    pub fn prune_expired_revenge(&mut self, now: Instant, revenge_max_secs: u64) {
        let max_dur = Duration::from_secs(revenge_max_secs);
        self.revenge_watchlist
            .retain(|_, entry| now.duration_since(entry.killed_at) <= max_dur);
    }

    pub fn ingest_event(
        &mut self,
        event: &CombatEvent,
        db: &TacticalDatabase,
        now: Instant,
        revenge_min_secs: u64,
        revenge_max_secs: u64,
    ) -> Option<SoundCueKind> {
        self.prune_expired_revenge(now, revenge_max_secs);
        let mut pending_cue: Option<SoundCueKind> = None;

        match event {
            CombatEvent::Kill {
                attacker,
                victim,
                api_enemy_flag,
            } => {
                self.update_team_relations(attacker, Some(victim), *api_enemy_flag);

                if !self.my_canonical_nick.is_empty()
                    && attacker.canonical_key == self.my_canonical_nick
                    && victim.canonical_key != self.my_canonical_nick
                {
                    self.revenge_watchlist.insert(
                        victim.canonical_key.clone(),
                        RevengeWatchEntry {
                            killed_at: now,
                            triggered: false,
                        },
                    );
                }

                if let Some(cue) = self.upsert_actor(
                    attacker,
                    true,
                    db,
                    now,
                    revenge_min_secs,
                    revenge_max_secs,
                ) {
                    pending_cue = pick_higher_cue(pending_cue, cue);
                }
                let _ = self.upsert_actor(
                    victim,
                    false,
                    db,
                    now,
                    revenge_min_secs,
                    revenge_max_secs,
                );
            }
            CombatEvent::CriticalOrFire {
                attacker,
                victim,
                api_enemy_flag,
            } => {
                self.update_team_relations(attacker, Some(victim), *api_enemy_flag);

                if let Some(cue) = self.upsert_actor(
                    attacker,
                    true,
                    db,
                    now,
                    revenge_min_secs,
                    revenge_max_secs,
                ) {
                    pending_cue = pick_higher_cue(pending_cue, cue);
                }
                if let Some(cue) = self.upsert_actor(
                    victim,
                    true,
                    db,
                    now,
                    revenge_min_secs,
                    revenge_max_secs,
                ) {
                    pending_cue = pick_higher_cue(pending_cue, cue);
                }
            }
            CombatEvent::DirectAssist {
                assistant, victim, ..
            } => {
                if let (Some(a), Some(v)) = (assistant, victim) {
                    self.update_team_relations(a, Some(v), false);
                }
            }
            CombatEvent::SelfDeath {
                victim,
                api_enemy_flag,
            } => {
                if *api_enemy_flag {
                    self.team_graph
                        .anchor_player(&victim.canonical_key, TeamAlignment::Enemy);
                }
                let _ = self.upsert_actor(
                    victim,
                    false,
                    db,
                    now,
                    revenge_min_secs,
                    revenge_max_secs,
                );
            }
            CombatEvent::ZoneCapture {
                actor: Some(actor),
                api_enemy_flag,
            } => {
                if *api_enemy_flag {
                    self.team_graph
                        .anchor_player(&actor.canonical_key, TeamAlignment::Enemy);
                }
                if let Some(cue) = self.upsert_actor(
                    actor,
                    true,
                    db,
                    now,
                    revenge_min_secs,
                    revenge_max_secs,
                ) {
                    pending_cue = pick_higher_cue(pending_cue, cue);
                }
            }
            CombatEvent::ZoneCapture { actor: None, .. } => {}
        }

        self.refresh_all_alignments();
        pending_cue
    }

    fn update_team_relations(
        &mut self,
        attacker: &ActorUnit,
        victim: Option<&ActorUnit>,
        api_enemy_flag: bool,
    ) {
        if !self.my_canonical_nick.is_empty() {
            self.team_graph
                .force_anchor_local_player(&self.my_canonical_nick);

            // Direct 1-hop IFF anchoring around local player
            if attacker.canonical_key == self.my_canonical_nick {
                if let Some(v) = victim {
                    self.team_graph
                        .anchor_player(&v.canonical_key, TeamAlignment::Enemy);
                }
            } else if let Some(v) = victim {
                if v.canonical_key == self.my_canonical_nick {
                    self.team_graph
                        .anchor_player(&attacker.canonical_key, TeamAlignment::Enemy);
                }
            }
        }

        if api_enemy_flag {
            self.team_graph
                .anchor_player(&attacker.canonical_key, TeamAlignment::Enemy);
        }
        if let Some(v) = victim {
            self.team_graph
                .link_opponents(&attacker.canonical_key, &v.canonical_key);
        }
    }

    fn refresh_all_alignments(&mut self) {
        let keys: Vec<String> = self.players.keys().cloned().collect();
        for k in keys {
            let align = self.team_graph.alignment_of(&k);
            if let Some(rec) = self.players.get_mut(&k) {
                rec.alignment = align;
            }
        }
    }

    fn upsert_actor(
        &mut self,
        actor: &ActorUnit,
        alive: bool,
        db: &TacticalDatabase,
        now: Instant,
        revenge_min_secs: u64,
        revenge_max_secs: u64,
    ) -> Option<SoundCueKind> {
        if !self.my_canonical_nick.is_empty() && actor.canonical_key == self.my_canonical_nick {
            return None;
        }

        let category = db.classify(&actor.vehicle);
        let alignment = self.team_graph.alignment_of(&actor.canonical_key);

        let mut newly_triggered_revenge = false;
        let mut is_revenge = self
            .players
            .get(&actor.canonical_key)
            .map(|r| r.is_revenge_threat && r.vehicle == actor.vehicle && alive)
            .unwrap_or(false);

        if alive && category.is_air() {
            if let Some(watch) = self.revenge_watchlist.get_mut(&actor.canonical_key) {
                let elapsed = now.duration_since(watch.killed_at);
                if elapsed >= Duration::from_secs(revenge_min_secs)
                    && elapsed <= Duration::from_secs(revenge_max_secs)
                {
                    is_revenge = true;
                    if !watch.triggered {
                        watch.triggered = true;
                        newly_triggered_revenge = true;
                    }
                }
            }
        } else if !alive {
            is_revenge = false;
        }

        let prev_rec = self.players.get(&actor.canonical_key);
        let prev_alerted = prev_rec.and_then(|r| r.alerted_for_vehicle.clone());
        let died_at = if alive {
            None
        } else {
            // Preserve original death timestamp if already dead so 15s timer doesn't reset
            prev_rec
                .and_then(|r| if !r.alive { r.died_at } else { None })
                .or(Some(now))
        };

        let is_confirmed_enemy = alignment == TeamAlignment::Enemy
            || (self.my_canonical_nick.is_empty() && alignment != TeamAlignment::Friendly);

        let mut sound_to_fire = None;
        let mut next_alerted_vehicle = prev_alerted.clone();

        if newly_triggered_revenge {
            sound_to_fire = Some(SoundCueKind::RevengeThreat);
            next_alerted_vehicle = Some(actor.vehicle.clone());
        } else if alive
            && is_confirmed_enemy
            && prev_alerted.as_deref() != Some(actor.vehicle.as_str())
        {
            if category == ThreatCategory::Spaa {
                sound_to_fire = Some(SoundCueKind::SpaaDetected);
                next_alerted_vehicle = Some(actor.vehicle.clone());
            } else if category.is_high_priority_cas_or_nuke() {
                sound_to_fire = Some(SoundCueKind::CasOrNukeDetected);
                next_alerted_vehicle = Some(actor.vehicle.clone());
            }
        }

        self.players.insert(
            actor.canonical_key.clone(),
            TrackedPlayerRecord {
                display_name: actor.short_name.clone(),
                vehicle: actor.vehicle.clone(),
                category,
                alive,
                died_at,
                is_revenge_threat: is_revenge,
                alignment,
                alerted_for_vehicle: next_alerted_vehicle,
            },
        );

        sound_to_fire
    }

    pub fn reclassify_all(&mut self, db: &TacticalDatabase) {
        for rec in self.players.values_mut() {
            rec.category = db.classify(&rec.vehicle);
        }
    }

    /// Builds sorted roster rows. By default (`show_allies == false`), strictly filters out Friendly
    /// and unconfirmed units once nickname is set, showing ONLY confirmed enemies (plus Nuke carriers).
    pub fn build_enemy_rows(
        &self,
        include_dead: bool,
        show_allies: bool,
    ) -> Vec<EnemyDisplayRow> {
        let has_nick = !self.my_canonical_nick.is_empty();
        let mut rows: Vec<EnemyDisplayRow> = self
            .players
            .values()
            .filter(|rec| {
                if !include_dead && !rec.alive {
                    return false;
                }
                match rec.alignment {
                    TeamAlignment::Enemy => true,
                    TeamAlignment::Friendly => show_allies,
                    TeamAlignment::Unknown => {
                        !has_nick || rec.category == ThreatCategory::NukeCarrier
                    }
                }
            })
            .map(|rec| EnemyDisplayRow {
                display_name: rec.display_name.clone(),
                vehicle: rec.vehicle.clone(),
                category_rank: rec.category.sort_rank(),
                category: rec.category,
                alive: rec.alive,
                is_revenge_threat: rec.is_revenge_threat,
                is_ally: rec.alignment == TeamAlignment::Friendly,
            })
            .collect();

        rows.sort_by(|a, b| {
            b.alive
                .cmp(&a.alive)
                .then_with(|| a.is_ally.cmp(&b.is_ally))
                .then_with(|| b.is_revenge_threat.cmp(&a.is_revenge_threat))
                .then_with(|| a.category_rank.cmp(&b.category_rank))
                .then_with(|| a.display_name.cmp(&b.display_name))
        });

        rows
    }
}

impl std::hash::Hash for ThreatCategory {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.sort_rank().hash(state);
    }
}

fn pick_higher_cue(current: Option<SoundCueKind>, candidate: SoundCueKind) -> Option<SoundCueKind> {
    match current {
        None => Some(candidate),
        Some(prev) => {
            let p_rank = match prev {
                SoundCueKind::SpaaDetected => 1,
                SoundCueKind::CasOrNukeDetected => 2,
                SoundCueKind::RevengeThreat => 3,
            };
            let c_rank = match candidate {
                SoundCueKind::SpaaDetected => 1,
                SoundCueKind::CasOrNukeDetected => 2,
                SoundCueKind::RevengeThreat => 3,
            };
            if c_rank >= p_rank {
                Some(candidate)
            } else {
                Some(prev)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::parser::parse_hud_message;

    #[test]
    fn dead_enemies_auto_evict_after_15_seconds_and_allies_filtered() {
        let db = TacticalDatabase::load();
        let mut tracker = MatchTracker::new("Miltunya");
        let t0 = Instant::now();

        let ev = parse_hud_message(
            "=EREST= \u{2068}Miltunya\u{2069} (Т-80БВМ) уничтожил [FOE] EnemySpaa (Панцирь-С1)",
            false,
            &db.locale,
        )
        .unwrap();
        tracker.ingest_event(&ev, &db, t0, 15, 90);

        // EnemySpaa is dead and visible at t = +14s
        assert!(!tracker.evict_expired_dead(t0 + Duration::from_secs(14)));
        assert_eq!(tracker.build_enemy_rows(true, false).len(), 1);
        assert!(!tracker.build_enemy_rows(true, false)[0].alive);

        // At t = +15s, EnemySpaa is evicted cleanly
        assert!(tracker.evict_expired_dead(t0 + Duration::from_secs(15)));
        assert!(tracker.build_enemy_rows(true, false).is_empty());
    }
}
