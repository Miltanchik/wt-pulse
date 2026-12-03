use crate::audio::cues::SoundCueKind;
use crate::config::vehicle_db::{
    normalize_vehicle_key, TacticalDatabase, ThreatCategory, VehicleDomainHint,
};
use crate::domain::parser::{normalize_player_identity, ActorUnit, CombatEvent};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

pub const DEAD_ENEMY_RETENTION_SECS: u64 = 15;
const SAME_DEATH_DEDUP_SECS: u64 = 3;
/// Window matching dead-row retention so post-mortem bombs/ATGMs/artillery/awards
/// cannot resurrect a dead enemy in the exact same vehicle.
const STALE_POSTMORTEM_SECS: u64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TeamAlignment {
    Friendly,
    Enemy,
    Unknown,
}

/// Synchronized match-wide counters for the enemy roster header and tactical HUD.
/// Unlike counting only visible UI rows, `destroyed_enemy_vehicles` and `eliminated_enemies`
/// persist accurately across 15s row eviction, enemy respawns, IFF retroactive anchoring,
/// and when `show_dead_enemies == false`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct RosterCounters {
    /// Currently alive confirmed enemy players tracked in active vehicles
    pub alive_enemies: usize,
    /// Total confirmed enemy vehicle destructions/deaths in this match
    pub destroyed_enemy_vehicles: u32,
    /// Distinct confirmed enemy players who have died at least once in this match
    pub dead_enemy_players_seen: usize,
    /// Confirmed enemy players eliminated / disconnected from the match (HUD + Tab synced)
    pub eliminated_enemies: usize,
    /// Confirmed allied players eliminated / disconnected from the match (HUD + Tab synced)
    pub eliminated_allies: usize,
}

/// Weighted Disjoint-Set (Union-Find) with parity bit to solve 2-Coloring IFF over kill-feed interactions.
/// Handles rare friendly-fire teamkills safely: if both players ALREADY belong to confirmed alignments,
/// a teamkill does not invert or corrupt established team assignments.
#[derive(Debug, Default, Clone)]
struct BipartiteTeamGraph {
    parent: HashMap<String, (String, u8)>,
    root_alignment: HashMap<String, TeamAlignment>,
    /// Authoritative team assignments (local player, `/gamechat` Team/Squad, Tab OCR, API enemy flag).
    /// Authoritative anchors ALWAYS win over inferred combat edges if a friendly-fire TK occurred earlier.
    authoritative: HashMap<String, TeamAlignment>,
    /// Recorded opponent kill edges so we can cleanly rebuild components if an authoritative anchor
    /// contradicts an earlier accidental friendly-fire edge.
    combat_edges: Vec<(String, String)>,
}

impl BipartiteTeamGraph {
    fn clear(&mut self) {
        self.parent.clear();
        self.root_alignment.clear();
        self.authoritative.clear();
        self.combat_edges.clear();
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

    /// Authoritative anchor from local player, `/gamechat` Team/Squad, or Tab OCR.
    /// If an earlier accidental friendly-fire edge placed `key` on the wrong team, rebuilds
    /// the graph from authoritative anchors first so team inversions are healed immediately!
    fn anchor_authoritative(&mut self, key: &str, alignment: TeamAlignment) {
        if key.is_empty() || alignment == TeamAlignment::Unknown {
            return;
        }
        // Check current inferred/existing alignment BEFORE updating `self.authoritative`
        // so the Union-Find component root always receives the anchor (or rebuilds on contradiction)!
        let prev_inferred = self.alignment_of(key);
        let prev_auth = self.authoritative.insert(key.to_string(), alignment);
        if prev_auth == Some(alignment) && prev_inferred == alignment {
            return;
        }
        if prev_inferred == TeamAlignment::Unknown {
            self.anchor_player(key, alignment);
        } else if prev_inferred != alignment {
            self.rebuild_from_authoritative();
        }
    }

    fn force_anchor_local_player(&mut self, key: &str) {
        self.anchor_authoritative(key, TeamAlignment::Friendly);
    }

    fn rebuild_from_authoritative(&mut self) {
        self.parent.clear();
        self.root_alignment.clear();

        let auth_snapshot: Vec<(String, TeamAlignment)> = self
            .authoritative
            .iter()
            .map(|(k, &v)| (k.clone(), v))
            .collect();
        for (k, align) in auth_snapshot {
            self.ensure_node(&k);
            self.root_alignment.insert(k, align);
        }

        let edges_snapshot = self.combat_edges.clone();
        for (a, b) in edges_snapshot {
            self.link_opponents_internal(&a, &b);
        }
    }

    fn link_opponents(&mut self, a: &str, b: &str) {
        if a.is_empty() || b.is_empty() || a == b {
            return;
        }
        // Reject edge immediately if both are already authoritatively confirmed on the same team
        if let (Some(&aa), Some(&ab)) = (self.authoritative.get(a), self.authoritative.get(b)) {
            if aa == ab {
                return;
            }
        }
        if self.combat_edges.len() < 512 {
            self.combat_edges.push((a.to_string(), b.to_string()));
        }
        self.link_opponents_internal(a, b);
    }

    fn link_opponents_internal(&mut self, a: &str, b: &str) {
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

        // Guard against teamkills: if both are ALREADY confirmed on the same team, ignore edge!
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
        if let Some(&auth) = self.authoritative.get(key) {
            return auth;
        }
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
    /// True when the player's bipartite component hasn't been anchored to a team yet
    /// (shown immediately from Kill #1 and auto-resolved once team chat, Tab, or combat anchors IFF).
    pub is_unconfirmed: bool,
}

pub struct MatchTracker {
    players: HashMap<String, TrackedPlayerRecord>,
    team_graph: BipartiteTeamGraph,
    revenge_watchlist: HashMap<String, RevengeWatchEntry>,
    my_canonical_nick: String,

    /// Persistent match-wide death count per canonical player key.
    /// Never wiped by 15s visual row eviction or respawns; retroactively counted as IFF anchors.
    player_deaths: HashMap<String, u32>,
    /// Recent death dedup (`canonical_key -> (timestamp, normalized_vehicle_key)`) so `SelfDeath` + `Kill`
    /// emitted within 3 seconds for the same vehicle death count once instead of twice.
    last_death_record: HashMap<String, (Instant, String)>,
    /// Players confirmed disconnected from the match via `/hudmsg` (`canonical_key -> short_name`).
    disconnected_players: HashMap<String, String>,
    /// Eliminated players observed on Tab scoreboard (kept synced with `TacticalAdvisor`).
    tab_eliminated_enemies: HashSet<String>,
    tab_eliminated_allies: HashSet<String>,
    /// True when `/indicators` reports `army == "air"` for the local player.
    local_player_in_aircraft: bool,
    /// Becomes permanently `true` for the match as soon as any human player (local or remote)
    /// spawns a ground/SPAA/naval unit — distinguishing Combined Ground RB from Air-only RB / SEAD!
    seen_human_ground_unit: bool,
}

impl MatchTracker {
    pub fn new(player_nickname: &str) -> Self {
        let mut tracker = Self {
            players: HashMap::with_capacity(36),
            team_graph: BipartiteTeamGraph::default(),
            revenge_watchlist: HashMap::with_capacity(16),
            my_canonical_nick: String::new(),
            player_deaths: HashMap::with_capacity(36),
            last_death_record: HashMap::with_capacity(36),
            disconnected_players: HashMap::with_capacity(24),
            tab_eliminated_enemies: HashSet::with_capacity(16),
            tab_eliminated_allies: HashSet::with_capacity(16),
            local_player_in_aircraft: false,
            seen_human_ground_unit: false,
        };
        tracker.set_player_nickname(player_nickname);
        tracker
    }

    pub fn set_player_nickname(&mut self, raw_nick: &str) {
        let norm = normalize_player_identity(raw_nick);
        self.my_canonical_nick = norm.clone();
        if !norm.is_empty() {
            self.team_graph.force_anchor_local_player(&norm);
            let _ = self.refresh_all_alignments();
        }
    }

    pub fn reset_match(&mut self) {
        self.players.clear();
        self.team_graph.clear();
        self.revenge_watchlist.clear();
        self.player_deaths.clear();
        self.last_death_record.clear();
        self.disconnected_players.clear();
        self.tab_eliminated_enemies.clear();
        self.tab_eliminated_allies.clear();
        self.local_player_in_aircraft = false;
        self.seen_human_ground_unit = false;
        if !self.my_canonical_nick.is_empty() {
            self.team_graph
                .force_anchor_local_player(&self.my_canonical_nick);
        }
    }

    /// Updates local player's active army domain from `/indicators` (`"air"`, `"tank"`, `"boat"`).
    /// In pure Air RB / SEAD (where `local_player_in_aircraft == true` and ZERO human players
    /// have spawned any tank/SPAA), anti-tank `CAS` badges & sirens are suppressed to `АВИА`!
    pub fn observe_local_army(&mut self, army: &str) {
        let trimmed = army.trim();
        if trimmed.eq_ignore_ascii_case("air") {
            self.local_player_in_aircraft = true;
        } else if trimmed.eq_ignore_ascii_case("tank") || trimmed.eq_ignore_ascii_case("boat") {
            self.local_player_in_aircraft = false;
            self.seen_human_ground_unit = true;
        }
    }

    /// True when the battle is an Air-only match (Air RB / Air Sim / SEAD event):
    /// the local player is flying an aircraft and zero human ground/SPAA vehicles exist in the match.
    pub fn is_air_only_battle(&self) -> bool {
        self.local_player_in_aircraft && !self.seen_human_ground_unit
    }

    /// Removes destroyed vehicles from the visual roster strictly once they cross the 15.0-second mark after death.
    /// Does NOT decrement match-wide `player_deaths` / `destroyed_enemy_vehicles` counters!
    /// Returns `true` ONLY at the exact moment one or more expired rows are removed.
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

    /// Records a match-wide death for `victim` with 3-second same-vehicle deduplication.
    fn record_player_death(&mut self, victim: &ActorUnit, now: Instant) {
        if victim.canonical_key.is_empty() {
            return;
        }
        let veh_key = normalize_vehicle_key(&victim.vehicle);
        if let Some((prev_ts, prev_veh)) = self.last_death_record.get(&victim.canonical_key) {
            if now.duration_since(*prev_ts) <= Duration::from_secs(SAME_DEATH_DEDUP_SECS)
                && (prev_veh == &veh_key || prev_veh.is_empty() || veh_key.is_empty())
            {
                return;
            }
        }
        self.last_death_record
            .insert(victim.canonical_key.clone(), (now, veh_key));
        let count = self
            .player_deaths
            .entry(victim.canonical_key.clone())
            .or_insert(0);
        *count = count.saturating_add(1);
    }

    pub fn is_confirmed_friendly(&mut self, canonical_key: &str) -> bool {
        self.team_graph.alignment_of(canonical_key) == TeamAlignment::Friendly
    }

    fn is_recently_dead_in_same_vehicle(&self, actor: &ActorUnit, now: Instant) -> bool {
        let Some(rec) = self.players.get(&actor.canonical_key) else {
            return false;
        };
        if rec.alive {
            return false;
        }
        let Some(died_at) = rec.died_at else {
            return false;
        };
        now.duration_since(died_at) <= Duration::from_secs(STALE_POSTMORTEM_SECS)
            && normalize_vehicle_key(&rec.vehicle) == normalize_vehicle_key(&actor.vehicle)
    }

    pub fn ingest_event(
        &mut self,
        event: &CombatEvent,
        db: &TacticalDatabase,
        now: Instant,
        revenge_min_secs: u64,
        revenge_max_secs: u64,
    ) -> Vec<SoundCueKind> {
        self.prune_expired_revenge(now, revenge_max_secs);
        let mut pending_cues: Vec<SoundCueKind> = Vec::new();

        match event {
            CombatEvent::Kill {
                attacker,
                victim,
                api_enemy_flag,
                victim_domain_hint,
            } => {
                self.update_team_relations(attacker, Some(victim), *api_enemy_flag, true);

                let is_self_kill = attacker.canonical_key == victim.canonical_key;

                if !self.my_canonical_nick.is_empty()
                    && attacker.canonical_key == self.my_canonical_nick
                    && victim.canonical_key != self.my_canonical_nick
                    && !self.is_confirmed_friendly(&victim.canonical_key)
                {
                    self.revenge_watchlist.insert(
                        victim.canonical_key.clone(),
                        RevengeWatchEntry {
                            killed_at: now,
                            triggered: false,
                        },
                    );
                }

                if !is_self_kill && !self.is_recently_dead_in_same_vehicle(attacker, now) {
                    // Attacker is confirmed alive -> clear any stale Tab/disconnect elimination
                    self.clear_elimination_on_live_activity(&attacker.canonical_key);
                    self.upsert_actor(
                        attacker,
                        true,
                        None,
                        db,
                        now,
                        revenge_min_secs,
                        revenge_max_secs,
                        &mut pending_cues,
                    );
                }

                self.record_player_death(victim, now);
                self.upsert_actor(
                    victim,
                    false,
                    *victim_domain_hint,
                    db,
                    now,
                    revenge_min_secs,
                    revenge_max_secs,
                    &mut pending_cues,
                );
            }
            CombatEvent::CriticalOrFire {
                attacker,
                victim,
                api_enemy_flag,
            } => {
                // Do NOT weld permanent opponent edges on accidental crits if either player is unanchored
                self.update_team_relations(attacker, Some(victim), *api_enemy_flag, false);

                if !self.is_recently_dead_in_same_vehicle(attacker, now) {
                    self.clear_elimination_on_live_activity(&attacker.canonical_key);
                    self.upsert_actor(
                        attacker,
                        true,
                        None,
                        db,
                        now,
                        revenge_min_secs,
                        revenge_max_secs,
                        &mut pending_cues,
                    );
                }

                // Do NOT resurrect a victim who already died in this exact vehicle recently
                if !self.is_recently_dead_in_same_vehicle(victim, now) {
                    self.upsert_actor(
                        victim,
                        true,
                        None,
                        db,
                        now,
                        revenge_min_secs,
                        revenge_max_secs,
                        &mut pending_cues,
                    );
                }
            }
            CombatEvent::DirectAssist {
                assistant, victim, ..
            } => {
                if let (Some(a), Some(v)) = (assistant, victim) {
                    self.update_team_relations(a, Some(v), false, false);
                }
            }
            CombatEvent::SelfDeath {
                victim,
                api_enemy_flag,
                victim_domain_hint,
            } => {
                if *api_enemy_flag {
                    self.team_graph
                        .anchor_authoritative(&victim.canonical_key, TeamAlignment::Enemy);
                }
                self.record_player_death(victim, now);
                self.upsert_actor(
                    victim,
                    false,
                    *victim_domain_hint,
                    db,
                    now,
                    revenge_min_secs,
                    revenge_max_secs,
                    &mut pending_cues,
                );
            }
            CombatEvent::ZoneCapture {
                actor: Some(actor),
                api_enemy_flag,
            } => {
                if *api_enemy_flag {
                    self.team_graph
                        .anchor_authoritative(&actor.canonical_key, TeamAlignment::Enemy);
                }
                if !self.is_recently_dead_in_same_vehicle(actor, now) {
                    self.clear_elimination_on_live_activity(&actor.canonical_key);
                    self.upsert_actor(
                        actor,
                        true,
                        None,
                        db,
                        now,
                        revenge_min_secs,
                        revenge_max_secs,
                        &mut pending_cues,
                    );
                }
            }
            CombatEvent::ZoneCapture { actor: None, .. } => {}
            CombatEvent::PlayerSpottedAlive {
                actor,
                api_enemy_flag,
            } => {
                if *api_enemy_flag {
                    self.team_graph
                        .anchor_authoritative(&actor.canonical_key, TeamAlignment::Enemy);
                }
                if !self.is_recently_dead_in_same_vehicle(actor, now) {
                    self.clear_elimination_on_live_activity(&actor.canonical_key);
                    self.upsert_actor(
                        actor,
                        true,
                        None,
                        db,
                        now,
                        revenge_min_secs,
                        revenge_max_secs,
                        &mut pending_cues,
                    );
                }
            }
            CombatEvent::PlayerDisconnected {
                short_name,
                canonical_key,
                api_enemy_flag,
                ..
            } => {
                if !canonical_key.is_empty() && canonical_key != &self.my_canonical_nick {
                    if *api_enemy_flag {
                        self.team_graph
                            .anchor_authoritative(canonical_key, TeamAlignment::Enemy);
                    }
                    self.disconnected_players
                        .entry(canonical_key.clone())
                        .or_insert_with(|| short_name.clone());
                    // Mark tracked vehicle as no longer alive so disconnected enemies drop from "Живы"
                    if let Some(rec) = self.players.get_mut(canonical_key) {
                        if rec.alive {
                            rec.alive = false;
                            rec.died_at = Some(now);
                            rec.is_revenge_threat = false;
                            rec.alerted_for_vehicle = None;
                        }
                    }
                }
            }
        }

        self.refresh_all_alignments_into(&mut pending_cues);
        pending_cues
    }

    /// Anchors team IFF authoritatively from `/gamechat` team/squad messages & radio commands.
    pub fn ingest_gamechat_sender(
        &mut self,
        sender: &str,
        mode: &str,
        api_enemy_flag: bool,
    ) -> Vec<SoundCueKind> {
        let key = normalize_player_identity(sender);
        if key.is_empty() {
            return Vec::new();
        }
        if !self.my_canonical_nick.is_empty() && key == self.my_canonical_nick {
            return Vec::new();
        }

        if api_enemy_flag {
            self.team_graph
                .anchor_authoritative(&key, TeamAlignment::Enemy);
        } else {
            let mode_lc = mode.trim().to_lowercase();
            let is_team_only_channel = mode_lc == "team"
                || mode_lc == "squad"
                || mode_lc.contains("команд")
                || mode_lc.contains("отряд");
            if is_team_only_channel {
                self.team_graph
                    .anchor_authoritative(&key, TeamAlignment::Friendly);
            } else {
                return Vec::new();
            }
        }

        let mut cues = Vec::new();
        self.refresh_all_alignments_into(&mut cues);
        cues
    }

    fn clear_elimination_on_live_activity(&mut self, canonical_key: &str) {
        if canonical_key.is_empty() {
            return;
        }
        self.tab_eliminated_enemies.remove(canonical_key);
        self.tab_eliminated_allies.remove(canonical_key);
        self.disconnected_players.remove(canonical_key);
    }

    /// Synchronizes Tab scoreboard OCR results into `MatchTracker`:
    /// - Anchors ally & enemy players into the IFF bipartite graph (resolves Unknown alignments immediately!).
    /// - Marks Tab-eliminated players as `!alive` in the active roster.
    /// - Un-eliminates players confirmed bright/alive on a newer Tab scan.
    pub fn sync_tab_roster(
        &mut self,
        alive_allies: &[String],
        eliminated_allies: &[String],
        alive_enemies: &[String],
        eliminated_enemies: &[String],
        now: Instant,
    ) {
        for raw in alive_allies {
            let key = normalize_player_identity(raw);
            if !key.is_empty() {
                self.team_graph
                    .anchor_authoritative(&key, TeamAlignment::Friendly);
                self.tab_eliminated_allies.remove(&key);
            }
        }

        for raw in alive_enemies {
            let key = normalize_player_identity(raw);
            if !key.is_empty() && key != self.my_canonical_nick {
                self.team_graph
                    .anchor_authoritative(&key, TeamAlignment::Enemy);
                self.tab_eliminated_enemies.remove(&key);
            }
        }

        for raw in eliminated_allies {
            let key = normalize_player_identity(raw);
            if !key.is_empty() && key != self.my_canonical_nick {
                self.team_graph
                    .anchor_authoritative(&key, TeamAlignment::Friendly);
                self.tab_eliminated_allies.insert(key.clone());
                if let Some(rec) = self.players.get_mut(&key) {
                    if rec.alive {
                        rec.alive = false;
                        rec.died_at = Some(now);
                        rec.is_revenge_threat = false;
                        rec.alerted_for_vehicle = None;
                    }
                }
            }
        }

        for raw in eliminated_enemies {
            let key = normalize_player_identity(raw);
            if !key.is_empty() && key != self.my_canonical_nick {
                self.team_graph
                    .anchor_authoritative(&key, TeamAlignment::Enemy);
                self.tab_eliminated_enemies.insert(key.clone());
                if let Some(rec) = self.players.get_mut(&key) {
                    if rec.alive {
                        rec.alive = false;
                        rec.died_at = Some(now);
                        rec.is_revenge_threat = false;
                        rec.alerted_for_vehicle = None;
                    }
                }
            }
        }

        let mut _cues = Vec::new();
        self.refresh_all_alignments_into(&mut _cues);
    }

    /// Returns `(disconnected_enemy_names, disconnected_ally_names)` for all HUD-disconnected players
    /// whose team alignment has been confirmed by the IFF graph.
    pub fn confirmed_disconnected_by_team(&mut self) -> (Vec<String>, Vec<String>) {
        let mut enemies = Vec::new();
        let mut allies = Vec::new();
        let entries: Vec<(String, String)> = self
            .disconnected_players
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (key, name) in entries {
            match self.team_graph.alignment_of(&key) {
                TeamAlignment::Enemy => enemies.push(name),
                TeamAlignment::Friendly => allies.push(name),
                TeamAlignment::Unknown => {}
            }
        }
        (enemies, allies)
    }

    /// Computes accurate, synchronized match-wide counters that update from the VERY FIRST KILL
    /// and never drop to 0 on 15s row eviction, respawn overwrite, or `show_dead_enemies == false`.
    /// Excludes confirmed allies (`TeamAlignment::Friendly`); unanchored early-match players
    /// (`TeamAlignment::Unknown`) are included until IFF anchors their component, at which point
    /// confirmed allies immediately drop out while confirmed enemies remain.
    pub fn build_roster_counters(&mut self) -> RosterCounters {
        let is_visible_hostile_or_unconfirmed = |align: TeamAlignment, key: &str| -> bool {
            if !self.my_canonical_nick.is_empty() && key == self.my_canonical_nick {
                return false;
            }
            align != TeamAlignment::Friendly
        };

        let alive_enemies = self
            .players
            .iter()
            .filter(|(k, rec)| rec.alive && is_visible_hostile_or_unconfirmed(rec.alignment, k))
            .count();

        let mut destroyed_enemy_vehicles: u32 = 0;
        let mut dead_enemy_players_seen: usize = 0;

        let death_entries: Vec<(String, u32)> = self
            .player_deaths
            .iter()
            .map(|(k, &c)| (k.clone(), c))
            .collect();
        for (key, count) in death_entries {
            let align = self.team_graph.alignment_of(&key);
            if is_visible_hostile_or_unconfirmed(align, &key) && count > 0 {
                destroyed_enemy_vehicles = destroyed_enemy_vehicles.saturating_add(count);
                dead_enemy_players_seen += 1;
            }
        }

        let mut elim_enemy_keys = self.tab_eliminated_enemies.clone();
        let mut elim_ally_keys = self.tab_eliminated_allies.clone();

        let disc_keys: Vec<String> = self.disconnected_players.keys().cloned().collect();
        for key in disc_keys {
            match self.team_graph.alignment_of(&key) {
                TeamAlignment::Enemy => {
                    elim_enemy_keys.insert(key);
                }
                TeamAlignment::Friendly => {
                    elim_ally_keys.insert(key);
                }
                TeamAlignment::Unknown => {
                    if self.my_canonical_nick.is_empty() {
                        elim_enemy_keys.insert(key);
                    }
                }
            }
        }

        RosterCounters {
            alive_enemies,
            destroyed_enemy_vehicles,
            dead_enemy_players_seen,
            eliminated_enemies: elim_enemy_keys.len(),
            eliminated_allies: elim_ally_keys.len(),
        }
    }

    fn update_team_relations(
        &mut self,
        attacker: &ActorUnit,
        victim: Option<&ActorUnit>,
        api_enemy_flag: bool,
        is_confirmed_kill: bool,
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
                .anchor_authoritative(&attacker.canonical_key, TeamAlignment::Enemy);
        }
        // Only record opponent graph edges on actual Kills (or when directly involving the local player),
        // preventing accidental friendly-fire crits from permanently welding two allies as opponents!
        if let Some(v) = victim {
            if is_confirmed_kill
                || attacker.canonical_key == self.my_canonical_nick
                || v.canonical_key == self.my_canonical_nick
            {
                self.team_graph
                    .link_opponents(&attacker.canonical_key, &v.canonical_key);
            }
        }
    }

    fn refresh_all_alignments(&mut self) -> Vec<SoundCueKind> {
        let mut cues = Vec::new();
        self.refresh_all_alignments_into(&mut cues);
        cues
    }

    fn refresh_all_alignments_into(&mut self, pending_cues: &mut Vec<SoundCueKind>) {
        let air_only = self.is_air_only_battle();
        let keys: Vec<String> = self.players.keys().cloned().collect();
        for k in keys {
            let align = self.team_graph.alignment_of(&k);
            if let Some(rec) = self.players.get_mut(&k) {
                let became_enemy =
                    rec.alignment != TeamAlignment::Enemy && align == TeamAlignment::Enemy;
                rec.alignment = align;

                let veh_norm = normalize_vehicle_key(&rec.vehicle);
                if became_enemy
                    && rec.alive
                    && rec.alerted_for_vehicle.as_deref() != Some(veh_norm.as_str())
                {
                    if rec.category == ThreatCategory::Spaa {
                        rec.alerted_for_vehicle = Some(veh_norm);
                        push_unique_cue(pending_cues, SoundCueKind::SpaaDetected);
                    } else if rec.category == ThreatCategory::NukeCarrier
                        || (!air_only && rec.category.is_high_priority_cas_or_nuke())
                    {
                        rec.alerted_for_vehicle = Some(veh_norm);
                        push_unique_cue(pending_cues, SoundCueKind::CasOrNukeDetected);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn upsert_actor(
        &mut self,
        actor: &ActorUnit,
        alive: bool,
        domain_hint: Option<VehicleDomainHint>,
        db: &TacticalDatabase,
        now: Instant,
        revenge_min_secs: u64,
        revenge_max_secs: u64,
        pending_cues: &mut Vec<SoundCueKind>,
    ) {
        let veh_norm = normalize_vehicle_key(&actor.vehicle);
        let mut category = db.classify_with_hint(&actor.vehicle, domain_hint);
        // Any human player (including local player) spotted in a tank/SPAA confirms Combined Ground Battle!
        if !category.is_air() {
            self.seen_human_ground_unit = true;
        }

        if !self.my_canonical_nick.is_empty() && actor.canonical_key == self.my_canonical_nick {
            return;
        }

        // Preserve a previously confirmed Air classification on the exact same vehicle when a
        // later event arrives without a verb hint (e.g. Crit or Award after `сбил`)
        if domain_hint.is_none() && category == ThreatCategory::Ground {
            if let Some(prev) = self.players.get(&actor.canonical_key) {
                if normalize_vehicle_key(&prev.vehicle) == veh_norm && prev.category.is_air() {
                    category = prev.category;
                }
            }
        }

        let alignment = self.team_graph.alignment_of(&actor.canonical_key);

        let mut newly_triggered_revenge = false;
        let mut is_revenge = self
            .players
            .get(&actor.canonical_key)
            .map(|r| {
                r.is_revenge_threat && normalize_vehicle_key(&r.vehicle) == veh_norm && alive
            })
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
        let prev_same_vehicle = prev_rec
            .map(|r| normalize_vehicle_key(&r.vehicle) == veh_norm)
            .unwrap_or(false);
        let prev_alerted = prev_rec.and_then(|r| r.alerted_for_vehicle.clone());
        let died_at = if alive {
            None
        } else {
            // Preserve original death timestamp ONLY if already dead in the EXACT same vehicle!
            prev_rec
                .and_then(|r| {
                    if !r.alive && prev_same_vehicle {
                        r.died_at
                    } else {
                        None
                    }
                })
                .or(Some(now))
        };

        let is_confirmed_enemy = alignment == TeamAlignment::Enemy
            || (self.my_canonical_nick.is_empty() && alignment != TeamAlignment::Friendly);

        // Clear `alerted_for_vehicle` upon death so a Backup respawn of the same SPAA/CAS within 15s alerts!
        let mut next_alerted_vehicle = if alive { prev_alerted.clone() } else { None };

        let air_only = self.is_air_only_battle();
        if newly_triggered_revenge && !air_only {
            push_unique_cue(pending_cues, SoundCueKind::RevengeThreat);
        }
        if alive && is_confirmed_enemy && prev_alerted.as_deref() != Some(veh_norm.as_str()) {
            if category == ThreatCategory::Spaa {
                push_unique_cue(pending_cues, SoundCueKind::SpaaDetected);
                next_alerted_vehicle = Some(veh_norm.clone());
            } else if category == ThreatCategory::NukeCarrier
                || (!air_only && category.is_high_priority_cas_or_nuke())
            {
                push_unique_cue(pending_cues, SoundCueKind::CasOrNukeDetected);
                next_alerted_vehicle = Some(veh_norm.clone());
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
    }

    pub fn reclassify_all(&mut self, db: &TacticalDatabase) {
        for rec in self.players.values_mut() {
            rec.category = db.classify(&rec.vehicle);
        }
    }

    /// Builds sorted roster rows visible from the VERY FIRST KILL in the battle.
    /// - Confirmed `Enemy` rows always show first (sorted by threat priority).
    /// - Confirmed `Friendly` rows are hidden unless `show_allies == true`.
    /// - Unanchored `Unknown` rows (before team chat, Tab, or a kill links their IFF component)
    ///   are shown immediately with `is_unconfirmed = true` so the roster is NEVER empty while
    ///   waiting for the local player's first kill/death; as soon as IFF anchors their component,
    ///   allies automatically vanish and confirmed enemies upgrade seamlessly.
    pub fn build_enemy_rows(
        &self,
        include_dead: bool,
        show_allies: bool,
    ) -> Vec<EnemyDisplayRow> {
        let has_nick = !self.my_canonical_nick.is_empty();
        let air_only = self.is_air_only_battle();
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
                    TeamAlignment::Unknown => true,
                }
            })
            .map(|rec| {
                // In pure Air RB / SEAD (zero human ground vehicles), anti-tank CAS/ATGM labels
                // do not apply — render enemy jets cleanly as `АВИА` (`StandardAir`)!
                let display_category = if air_only
                    && matches!(
                        rec.category,
                        ThreatCategory::DangerousCas | ThreatCategory::AtgmHeli
                    ) {
                    ThreatCategory::StandardAir
                } else {
                    rec.category
                };
                EnemyDisplayRow {
                    display_name: rec.display_name.clone(),
                    vehicle: rec.vehicle.clone(),
                    category_rank: display_category.sort_rank(),
                    category: display_category,
                    alive: rec.alive,
                    is_revenge_threat: !air_only && rec.is_revenge_threat,
                    is_ally: rec.alignment == TeamAlignment::Friendly,
                    is_unconfirmed: has_nick && rec.alignment == TeamAlignment::Unknown,
                }
            })
            .collect();

        rows.sort_by(|a, b| {
            b.alive
                .cmp(&a.alive)
                .then_with(|| a.is_ally.cmp(&b.is_ally))
                .then_with(|| a.is_unconfirmed.cmp(&b.is_unconfirmed))
                .then_with(|| {
                    (b.category == ThreatCategory::NukeCarrier)
                        .cmp(&(a.category == ThreatCategory::NukeCarrier))
                })
                .then_with(|| b.is_revenge_threat.cmp(&a.is_revenge_threat))
                .then_with(|| a.category_rank.cmp(&b.category_rank))
                .then_with(|| {
                    a.display_name
                        .to_lowercase()
                        .cmp(&b.display_name.to_lowercase())
                })
        });

        rows
    }
}

impl std::hash::Hash for ThreatCategory {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.sort_rank().hash(state);
    }
}

fn push_unique_cue(cues: &mut Vec<SoundCueKind>, cue: SoundCueKind) {
    if !cues.contains(&cue) {
        cues.push(cue);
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

        let c1 = tracker.build_roster_counters();
        assert_eq!(c1.alive_enemies, 0);
        assert_eq!(c1.destroyed_enemy_vehicles, 1);

        // At t = +15s, EnemySpaa row is evicted cleanly, BUT match-wide death counter MUST STAY 1!
        assert!(tracker.evict_expired_dead(t0 + Duration::from_secs(15)));
        assert!(tracker.build_enemy_rows(true, false).is_empty());

        let c2 = tracker.build_roster_counters();
        assert_eq!(c2.alive_enemies, 0);
        assert_eq!(c2.destroyed_enemy_vehicles, 1);
        assert_eq!(c2.dead_enemy_players_seen, 1);
    }

    #[test]
    fn death_counter_survives_respawns_retroactive_iff_and_deduplicates_double_reports() {
        let db = TacticalDatabase::load();
        let mut tracker = MatchTracker::new("Miltunya");
        let t0 = Instant::now();

        // 1. Early kill BEFORE IFF connects Ally1/Enemy1 to Miltunya
        let early = parse_hud_message(
            "Ally1 (Т-90М) уничтожил Enemy1 (Leopard 2A7V)",
            false,
            &db.locale,
        )
        .unwrap();
        tracker.ingest_event(&early, &db, t0, 15, 90);

        // Same death reported via SelfDeath 1s later -> MUST deduplicate!
        let dup_self = parse_hud_message(
            "Enemy1 (Leopard 2A7V) покинул технику.",
            false,
            &db.locale,
        )
        .unwrap();
        tracker.ingest_event(&dup_self, &db, t0 + Duration::from_secs(1), 15, 90);

        // Out-of-order crit 1s after death MUST NOT resurrect Enemy1!
        let late_crit = parse_hud_message(
            "Ally1 (Т-90М) поджёг Enemy1 (Leopard 2A7V)",
            false,
            &db.locale,
        )
        .unwrap();
        tracker.ingest_event(&late_crit, &db, t0 + Duration::from_secs(2), 15, 90);

        // 2. Now Miltunya kills Enemy1's respawned 2nd vehicle -> anchors Enemy1 as Enemy!
        // Wait: first Enemy1 respawns and gets an award in a new vehicle (F-16C)
        let respawn_award = parse_hud_message(
            "Enemy1 (F-16C) получил \"Спасатель наземной техники\"",
            false,
            &db.locale,
        )
        .unwrap();
        tracker.ingest_event(&respawn_award, &db, t0 + Duration::from_secs(25), 15, 90);

        // Now Miltunya kills Enemy1 (F-16C) -> anchors Enemy1 as Enemy (and retroactively counts death #1 + death #2 = 2!)
        let second_kill = parse_hud_message(
            "Miltunya (Панцирь-С1) сбил Enemy1 (F-16C)",
            false,
            &db.locale,
        )
        .unwrap();
        tracker.ingest_event(&second_kill, &db, t0 + Duration::from_secs(30), 15, 90);

        let counters = tracker.build_roster_counters();
        assert_eq!(counters.alive_enemies, 0);
        assert_eq!(counters.destroyed_enemy_vehicles, 2);
        assert_eq!(counters.dead_enemy_players_seen, 1);

        // 3. Disconnect event marks Enemy1 as eliminated and syncs to TacticalAdvisor
        let disc = parse_hud_message("Enemy1 потерял связь", false, &db.locale).unwrap();
        tracker.ingest_event(&disc, &db, t0 + Duration::from_secs(35), 15, 90);

        let counters_after_disc = tracker.build_roster_counters();
        assert_eq!(counters_after_disc.eliminated_enemies, 1);
        let (disc_enemies, disc_allies) = tracker.confirmed_disconnected_by_team();
        assert_eq!(disc_enemies, vec!["Enemy1".to_string()]);
        assert!(disc_allies.is_empty());
    }

    #[test]
    fn tab_sync_anchors_iff_and_marks_eliminated_enemies_dead() {
        let db = TacticalDatabase::load();
        let mut tracker = MatchTracker::new("Miltunya");
        let t0 = Instant::now();

        // Unanchored player gets an award -> immediately visible as unconfirmed until IFF anchors
        let ev = parse_hud_message(
            "EnemyTab (Панцирь-С1) получил \"Спасатель танков: x1\"",
            false,
            &db.locale,
        )
        .unwrap();
        tracker.ingest_event(&ev, &db, t0, 15, 90);
        let rows_before = tracker.build_enemy_rows(true, false);
        assert_eq!(rows_before.len(), 1);
        assert!(rows_before[0].is_unconfirmed);
        assert_eq!(tracker.build_roster_counters().alive_enemies, 1);

        // Tab scan confirms EnemyTab is on enemy team & alive -> becomes confirmed (`is_unconfirmed = false`)
        tracker.sync_tab_roster(&[], &[], &["EnemyTab".to_string()], &[], t0 + Duration::from_secs(2));
        let rows_confirmed = tracker.build_enemy_rows(true, false);
        assert_eq!(rows_confirmed.len(), 1);
        assert!(!rows_confirmed[0].is_unconfirmed);
        assert_eq!(tracker.build_roster_counters().alive_enemies, 1);

        // Later Tab scan sees EnemyTab eliminated (dimmed gray)
        tracker.sync_tab_roster(&[], &[], &[], &["EnemyTab".to_string()], t0 + Duration::from_secs(10));
        let c = tracker.build_roster_counters();
        assert_eq!(c.alive_enemies, 0);
        assert_eq!(c.eliminated_enemies, 1);
    }

    #[test]
    fn first_kill_shows_vehicles_immediately_before_player_kills_or_dies() {
        let db = TacticalDatabase::load();
        let mut tracker = MatchTracker::new("Miltunya");
        let t0 = Instant::now();

        // First kill in the match involves two OTHER players (Miltunya hasn't killed or died yet!)
        let first_kill = parse_hud_message(
            "PlayerA (Т-80БВМ) уничтожил PlayerB (Leopard 2A7V)",
            false,
            &db.locale,
        )
        .unwrap();
        tracker.ingest_event(&first_kill, &db, t0, 15, 90);

        let rows = tracker.build_enemy_rows(true, false);
        assert_eq!(rows.len(), 2, "must display vehicles from the very first kill");
        assert!(rows.iter().all(|r| r.is_unconfirmed));
        let c = tracker.build_roster_counters();
        assert_eq!(c.alive_enemies, 1);
        assert_eq!(c.destroyed_enemy_vehicles, 1);
    }

    #[test]
    fn gamechat_team_message_anchors_iff_from_first_kill_and_fires_newly_confirmed_alert() {
        let db = TacticalDatabase::load();
        let mut tracker = MatchTracker::new("Miltunya");
        let t0 = Instant::now();

        // 1. Kill #1 happens BEFORE Miltunya ever shoots: EnemySpaa (Панцирь-С1) kills AllyScout (2С38)
        let ev1 = parse_hud_message(
            "EnemySpaa (Панцирь-С1) уничтожил AllyScout (2С38)",
            false,
            &db.locale,
        )
        .unwrap();
        // Still unanchored -> visible immediately, NO premature false-alarm sound yet
        let cue1 = tracker.ingest_event(&ev1, &db, t0, 15, 90);
        assert!(cue1.is_empty());
        assert_eq!(tracker.build_enemy_rows(true, false).len(), 2);

        // 2. AllyScout (or any connected ally) sends a Team radio message in `/gamechat`!
        //    Instantly anchors AllyScout = Friendly (hidden!) and EnemySpaa = Enemy (confirmed + SPAA alert!)
        let cue2 = tracker.ingest_gamechat_sender("AllyScout", "Team", false);
        assert_eq!(cue2, vec![SoundCueKind::SpaaDetected]);

        let rows = tracker.build_enemy_rows(true, false);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].display_name, "EnemySpaa");
        assert_eq!(rows[0].vehicle, "Панцирь-С1");
        assert!(!rows[0].is_unconfirmed);
        assert!(!rows[0].is_ally);

        // Mode "All" with enemy=false must NOT falsely anchor an enemy as friendly
        let _ = tracker.ingest_gamechat_sender("EnemySpaa", "All", false);
        assert_eq!(tracker.build_enemy_rows(true, false).len(), 1);
    }

    #[test]
    fn authoritative_gamechat_heals_accidental_teamkill_iff_inversion() {
        let db = TacticalDatabase::load_embedded_defaults();
        let mut tracker = MatchTracker::new("Miltunya");
        let t0 = Instant::now();

        // Rare early teamkill between two allies BEFORE either was anchored
        let tk = parse_hud_message(
            "AllyOne (Т-80БВМ) уничтожил AllyTwo (2С38)",
            false,
            &db.locale,
        )
        .unwrap();
        tracker.ingest_event(&tk, &db, t0, 15, 90);

        // AllyOne talks in Team chat -> initially makes AllyTwo look Enemy via the TK edge
        let _ = tracker.ingest_gamechat_sender("AllyOne", "Team", false);
        // AllyTwo ALSO talks in Team chat -> authoritative anchor heals inversion immediately!
        let _ = tracker.ingest_gamechat_sender("AllyTwo", "Team", false);

        assert!(tracker.is_confirmed_friendly("allyone"));
        assert!(tracker.is_confirmed_friendly("allytwo"));
        assert!(
            tracker.build_enemy_rows(true, false).is_empty(),
            "neither confirmed ally may leak into enemy roster"
        );
    }

    #[test]
    fn postmortem_kill_does_not_resurrect_dead_enemy_in_same_vehicle() {
        let db = TacticalDatabase::load_embedded_defaults();
        let mut tracker = MatchTracker::new("Miltunya");
        let t0 = Instant::now();

        // Enemy bomber dies to Miltunya
        let kill_bomber = parse_hud_message(
            "Miltunya (Панцирь-С1) сбил EnemyBomber (Су-25)",
            false,
            &db.locale,
        )
        .unwrap();
        tracker.ingest_event(&kill_bomber, &db, t0, 15, 90);

        // 4 seconds later, EnemyBomber's already-dropped bomb kills an ally
        let postmortem_bomb = parse_hud_message(
            "EnemyBomber (Су-25) уничтожил AllyTank (Т-80БВМ)",
            false,
            &db.locale,
        )
        .unwrap();
        tracker.ingest_event(&postmortem_bomb, &db, t0 + Duration::from_secs(4), 15, 90);

        let rows = tracker.build_enemy_rows(true, false);
        assert_eq!(rows.len(), 1);
        assert!(
            !rows[0].alive,
            "post-mortem kill in same vehicle must NOT resurrect dead enemy"
        );
        // And 15s eviction still cleans it up cleanly!
        assert!(tracker.evict_expired_dead(t0 + Duration::from_secs(15)));
        assert!(tracker.build_enemy_rows(true, false).is_empty());
    }

    #[test]
    fn air_only_battle_renders_strike_planes_as_standard_air_while_ground_rb_keeps_cas() {
        let db = TacticalDatabase::load_embedded_defaults();
        let mut tracker = MatchTracker::new("Miltunya");
        let t0 = Instant::now();

        // Local player is flying an aircraft in Air RB / SEAD (`army == "air"`), zero human tanks
        tracker.observe_local_army("air");

        let ev1 = parse_hud_message(
            "Miltunya (Су-39) сбил EnemyStrike (A-10A)",
            false,
            &db.locale,
        )
        .unwrap();
        let ev2 = parse_hud_message(
            "EnemyTornado (◄Tornado IDS) уничтожил weapons/us_aim_9l",
            true,
            &db.locale,
        )
        .unwrap();
        let cues1 = tracker.ingest_event(&ev1, &db, t0, 15, 90);
        let cues2 = tracker.ingest_event(&ev2, &db, t0 + Duration::from_secs(1), 15, 90);

        // No Ground-RB CAS sirens in pure Air RB!
        assert!(cues1.is_empty());
        assert!(cues2.is_empty());

        let rows_air_rb = tracker.build_enemy_rows(true, false);
        assert_eq!(rows_air_rb.len(), 2);
        assert!(
            rows_air_rb
                .iter()
                .all(|r| r.category == ThreatCategory::StandardAir),
            "in Air-only battle all jets must display as АВИА (StandardAir), not CAS"
        );

        // Now a human ground tank appears -> confirms Combined Ground RB!
        let tank_ev = parse_hud_message(
            "AllyTank (Т-80БВМ) уничтожил EnemyTank (M1A2)",
            false,
            &db.locale,
        )
        .unwrap();
        tracker.ingest_event(&tank_ev, &db, t0 + Duration::from_secs(5), 15, 90);

        let rows_grb = tracker.build_enemy_rows(true, false);
        let tornado_row = rows_grb
            .iter()
            .find(|r| r.display_name == "EnemyTornado")
            .expect("tornado present");
        assert_eq!(
            tornado_row.category,
            ThreatCategory::DangerousCas,
            "in Combined Ground RB dedicated strike plane must display as CAS"
        );
    }
}
